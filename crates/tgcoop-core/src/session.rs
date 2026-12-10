//! Session ordering, as pure state machines: no game, no sockets. The agent feeds them
//! events (a local entry was made, a message arrived) and carries out the effects they
//! return (apply this entry to the game, roll these back, send this message).
//!
//! The host's order is the session's history, and every game must replay exactly that
//! order: the game panics on an entry applied out of order (observed 2026-12-10:
//! "Duplicate wall id: WallId(27)" when two copies' walls met).
//!
//! Optimistic concurrency with rejection:
//! - The host's own entries are ordered at once.
//! - A client's entry is already in its game; it is proposed with `based_on`, the number
//!   of entries the client expects the host to have ordered before it (all it has seen,
//!   plus its own proposals still in flight). The host accepts it only if that matches;
//!   then it applies it and broadcasts it, and the author recognizes its own entry.
//! - If the host ordered something else first, the proposal is stale: the host rejects it,
//!   and keeps rejecting that client's proposals until the client reports it has rolled
//!   back (`RolledBack`), because later proposals were made on top of the rejected one.
//! - A client that receives someone else's entry while it has proposals in flight knows
//!   they will be rejected: it rolls them back in its own game (newest first, each with
//!   its inverse), cuts the redo future, then applies the host's entry.
//!
//! A stroke that loses such a race disappears from its author's screen; no game ever holds
//! entries in an order the host does not have.
//!
//! Joining: the host keeps every entry it ordered. A client joins with a copy of the
//! host's glade taken when the order stood at some `base_seq`; [`Host::admit`] welcomes
//! it at that point and replays everything ordered since, so the copy catches up exactly.

use std::collections::{HashMap, VecDeque};

use crate::proto::{Entry, HistoryAction, Msg, PlayerId, Resume};

/// What the caller must do.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Apply another player's entry to the local game.
    Apply(Entry),
    /// Undo local entries the session will not have: run these history actions in order,
    /// then (if `cut_future`) drop the redo future, so no rolled-back step can be redone.
    Rollback { actions: Vec<HistoryAction>, cut_future: bool },
    /// Send to one peer (host: a client id; client: always the host, 0).
    Send(PlayerId, Msg),
    /// Send to every connected client (host only).
    Broadcast(Msg),
    /// The local game's history no longer matches the session order.
    Diverged(String),
}

/// The inverse that rolls back one local entry.
fn inverse(entry: &Entry) -> HistoryAction {
    match entry {
        Entry::Step { .. } => HistoryAction::Undo,
        Entry::Action { action: HistoryAction::Undo } => HistoryAction::Redo,
        Entry::Action { action: HistoryAction::Redo } => HistoryAction::Undo,
    }
}

/// The host's side.
#[derive(Debug)]
pub struct Host {
    /// Names this session: a glade copy from another session cannot resume here.
    id: String,
    next_seq: u64,
    local_seq: u64,
    /// Clients whose proposals are refused until they report a rollback.
    blocked: HashMap<PlayerId, bool>,
    /// Every entry ordered so far, as broadcast; index = seq.
    log: Vec<Msg>,
}

impl Host {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            next_seq: 0,
            local_seq: 0,
            blocked: HashMap::new(),
            log: Vec::new(),
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// Admits a client whose glade holds the order up to `resume.next_seq`: its Welcome,
    /// then every entry ordered from that point on. The caller sends these before any
    /// later broadcast reaches the client (same lock), so nothing is missed or repeated.
    pub fn admit(&mut self, player: PlayerId, resume: &Resume, host_name: &str) -> Result<Vec<Msg>, String> {
        if resume.session != self.id {
            return Err("this glade copy comes from another session (the host restarted the game): join again".into());
        }
        if resume.next_seq > self.next_seq {
            return Err(format!("the glade copy claims entry {} but the host is at {}", resume.next_seq, self.next_seq));
        }
        self.blocked.insert(player, false);
        let mut out = vec![Msg::Welcome {
            player,
            next_seq: resume.next_seq,
            session: self.id.clone(),
            host_name: host_name.to_owned(),
        }];
        out.extend(self.log[resume.next_seq as usize..].iter().cloned());
        Ok(out)
    }

    /// The host's player made an entry (it is already in the host's game).
    pub fn local(&mut self, entry: Entry) -> Vec<Effect> {
        self.local_seq += 1;
        vec![Effect::Broadcast(self.order(0, self.local_seq, entry))]
    }

    /// A client proposed an entry.
    pub fn proposed(&mut self, from: PlayerId, local_seq: u64, based_on: u64, entry: Entry) -> Vec<Effect> {
        let blocked = self.blocked.get(&from).copied().unwrap_or(false);
        if blocked || based_on != self.next_seq {
            self.blocked.insert(from, true);
            return vec![Effect::Send(from, Msg::Rejected { local_seq })];
        }
        let ordered = self.order(from, local_seq, entry.clone());
        vec![Effect::Apply(entry), Effect::Broadcast(ordered)]
    }

    /// A client rolled back everything it had in flight.
    pub fn rolled_back(&mut self, from: PlayerId) {
        self.blocked.insert(from, false);
    }

    /// A player left (or came back as a new player: their game restarted).
    pub fn leave(&mut self, player: PlayerId) {
        self.blocked.remove(&player);
    }

    fn order(&mut self, origin: PlayerId, origin_seq: u64, entry: Entry) -> Msg {
        let seq = self.next_seq;
        self.next_seq += 1;
        let msg = Msg::Ordered { seq, origin, origin_seq, entry };
        self.log.push(msg.clone());
        msg
    }
}

/// A client's side.
#[derive(Debug, Default)]
pub struct Client {
    me: Option<PlayerId>,
    local_seq: u64,
    /// Proposed, not yet ordered: (local_seq, entry), oldest first.
    in_flight: VecDeque<(u64, Entry)>,
    expected_seq: u64,
    diverged: bool,
    rolled_back: u64,
}

impl Client {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn player(&self) -> Option<PlayerId> {
        self.me
    }

    pub fn diverged(&self) -> bool {
        self.diverged
    }

    pub fn in_flight(&self) -> usize {
        self.in_flight.len()
    }

    /// Local entries rolled back so far (strokes that lost a race).
    pub fn rolled_back(&self) -> u64 {
        self.rolled_back
    }

    /// The client's player made an entry (it is already in the client's game).
    pub fn local(&mut self, entry: Entry) -> Vec<Effect> {
        if self.diverged || self.me.is_none() {
            return Vec::new();
        }
        self.local_seq += 1;
        let based_on = self.expected_seq + self.in_flight.len() as u64;
        self.in_flight.push_back((self.local_seq, entry.clone()));
        vec![Effect::Send(0, Msg::Propose { local_seq: self.local_seq, based_on, entry })]
    }

    /// A message from the host.
    pub fn received(&mut self, msg: Msg) -> Vec<Effect> {
        match msg {
            Msg::Welcome { player, next_seq, .. } => {
                self.me = Some(player);
                self.expected_seq = next_seq;
                Vec::new()
            }
            Msg::Ordered { seq, origin, origin_seq, entry } => self.ordered(seq, origin, origin_seq, entry),
            Msg::Rejected { local_seq } => {
                // Normally already rolled back when the competing entry arrived; if not,
                // everything from this one on is doomed.
                if self.in_flight.iter().any(|(s, _)| *s == local_seq) {
                    self.roll_back_all()
                } else {
                    Vec::new()
                }
            }
            Msg::Ping => vec![Effect::Send(0, Msg::Pong)],
            _ => Vec::new(),
        }
    }

    fn ordered(&mut self, seq: u64, origin: PlayerId, origin_seq: u64, entry: Entry) -> Vec<Effect> {
        if self.diverged {
            return Vec::new();
        }
        // Before the Welcome nothing is ours: the host sends the Welcome and the backlog
        // after it together, so an entry ahead of them was broadcast to this player's
        // earlier membership (its game crashed or restarted, and the host did not know yet).
        if self.me.is_none() {
            return Vec::new();
        }
        if seq != self.expected_seq {
            return self.diverge(format!("entry {seq} arrived, {} was expected", self.expected_seq));
        }
        self.expected_seq += 1;
        if Some(origin) == self.me {
            // Our own entry came back in order: the oldest in flight.
            return match self.in_flight.pop_front() {
                Some((s, _)) if s == origin_seq => Vec::new(),
                other => self.diverge(format!("own entry {origin_seq} ordered, expected {:?}", other.map(|o| o.0))),
            };
        }
        // Someone else's entry: any proposal of ours in flight was based on a state
        // without it and will be rejected. Roll ours back first, then apply theirs.
        let mut effects = if self.in_flight.is_empty() { Vec::new() } else { self.roll_back_all() };
        effects.push(Effect::Apply(entry));
        effects
    }

    fn roll_back_all(&mut self) -> Vec<Effect> {
        let doomed: Vec<(u64, Entry)> = self.in_flight.drain(..).collect();
        let Some(&(last, _)) = doomed.last() else {
            return Vec::new();
        };
        self.rolled_back += doomed.len() as u64;
        let cut_future = doomed.iter().any(|(_, e)| matches!(e, Entry::Step { .. }));
        let actions = doomed.iter().rev().map(|(_, e)| inverse(e)).collect();
        vec![
            Effect::Rollback { actions, cut_future },
            Effect::Send(0, Msg::RolledBack { through: last }),
        ]
    }

    fn diverge(&mut self, why: String) -> Vec<Effect> {
        self.diverged = true;
        vec![Effect::Diverged(why)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::value::RawValue;

    fn step(n: u32) -> Entry {
        Entry::Step { step: RawValue::from_string(format!(r#"{{"edits":[{n}]}}"#)).unwrap() }
    }
    fn undo() -> Entry {
        Entry::Action { action: HistoryAction::Undo }
    }

    fn welcomed(player: PlayerId, next_seq: u64) -> Client {
        let mut c = Client::new();
        c.received(Msg::Welcome { player, next_seq, session: "s".into(), host_name: String::new() });
        c
    }

    fn resume(next_seq: u64) -> Resume {
        Resume { session: "s".into(), next_seq }
    }

    fn applied(fx: &[Effect]) -> Vec<Entry> {
        fx.iter().filter_map(|e| if let Effect::Apply(x) = e { Some(x.clone()) } else { None }).collect()
    }

    fn broadcasts(fx: &[Effect]) -> Vec<Msg> {
        fx.iter().filter_map(|e| if let Effect::Broadcast(m) = e { Some(m.clone()) } else { None }).collect()
    }

    fn deliver(c: &mut Client, fx: &[Effect]) -> Vec<Effect> {
        broadcasts(fx).into_iter().flat_map(|m| c.received(m)).collect()
    }

    /// The Propose message of a client's local entry, unpacked for the host.
    fn propose(c: &mut Client, e: Entry) -> (u64, u64, Entry) {
        match c.local(e).remove(0) {
            Effect::Send(0, Msg::Propose { local_seq, based_on, entry }) => (local_seq, based_on, entry),
            other => panic!("expected a proposal, got {other:?}"),
        }
    }

    #[test]
    fn host_entries_reach_clients_in_order() {
        let mut host = Host::new("s");
        let mut c = welcomed(1, host.next_seq());
        assert_eq!(deliver(&mut c, &host.local(step(1))), vec![Effect::Apply(step(1))]);
        assert_eq!(deliver(&mut c, &host.local(undo())), vec![Effect::Apply(undo())]);
    }

    #[test]
    fn a_client_entry_is_applied_by_the_host_and_others_but_not_twice_by_its_author() {
        let mut host = Host::new("s");
        let mut a = welcomed(1, host.next_seq());
        let mut b = welcomed(2, host.next_seq());
        let (ls, based, e) = propose(&mut a, step(7));
        let fx = host.proposed(1, ls, based, e);
        assert_eq!(fx[0], Effect::Apply(step(7)), "the host applies it");
        assert_eq!(deliver(&mut a, &fx), vec![], "its author already has it");
        assert_eq!(a.in_flight(), 0);
        assert_eq!(deliver(&mut b, &fx), vec![Effect::Apply(step(7))]);
    }

    #[test]
    fn several_proposals_in_flight_are_all_accepted_when_nothing_crosses() {
        let mut host = Host::new("s");
        let mut a = welcomed(1, host.next_seq());
        let p1 = propose(&mut a, step(1));
        let p2 = propose(&mut a, step(2));
        assert_eq!((p1.1, p2.1), (0, 1), "the second is based on the first");
        let fx1 = host.proposed(1, p1.0, p1.1, p1.2);
        let fx2 = host.proposed(1, p2.0, p2.1, p2.2);
        assert!(matches!(fx2[0], Effect::Apply(_)), "accepted: {fx2:?}");
        assert!(deliver(&mut a, &fx1).is_empty() && deliver(&mut a, &fx2).is_empty());
        assert_eq!(a.in_flight(), 0);
    }

    #[test]
    fn a_crossing_entry_rolls_back_the_client_and_the_host_rejects_its_proposals() {
        let mut host = Host::new("s");
        let mut a = welcomed(1, host.next_seq());
        // The client makes two strokes; meanwhile the host's own stroke is ordered first.
        let p1 = propose(&mut a, step(1));
        let p2 = propose(&mut a, undo());
        let host_fx = host.local(step(9));
        // Client side: the host's entry arrives while two of ours are in flight.
        let out = deliver(&mut a, &host_fx);
        assert_eq!(
            out,
            vec![
                Effect::Rollback { actions: vec![HistoryAction::Redo, HistoryAction::Undo], cut_future: true },
                Effect::Send(0, Msg::RolledBack { through: 2 }),
                Effect::Apply(step(9)),
            ],
            "newest first, each with its inverse, then the host's entry"
        );
        // Host side: both stale proposals are rejected, none applied anywhere.
        let r1 = host.proposed(1, p1.0, p1.1, p1.2);
        let r2 = host.proposed(1, p2.0, p2.1, p2.2);
        assert_eq!(r1, vec![Effect::Send(1, Msg::Rejected { local_seq: 1 })]);
        assert_eq!(r2, vec![Effect::Send(1, Msg::Rejected { local_seq: 2 })], "blocked after the first");
        // The rejections arrive after the client already rolled back: nothing more to do.
        assert!(a.received(Msg::Rejected { local_seq: 1 }).is_empty());
        // After the rollback report, the client's new strokes are accepted again.
        host.rolled_back(1);
        let p3 = propose(&mut a, step(3));
        let fx = host.proposed(1, p3.0, p3.1, p3.2);
        assert!(matches!(fx[0], Effect::Apply(_)), "{fx:?}");
        assert!(deliver(&mut a, &fx).is_empty());
        assert!(!a.diverged());
    }

    #[test]
    fn the_last_proposal_stays_blocked_even_if_its_number_would_fit() {
        // p2 is based on p1; p1 is rejected; p2's based_on then equals the host's next
        // sequence number, but it was made on top of the rejected p1 and must not apply.
        let mut host = Host::new("s");
        let mut a = welcomed(1, host.next_seq());
        let p1 = propose(&mut a, step(1));
        let p2 = propose(&mut a, step(2));
        let _ = host.local(step(9)); // seq 0 taken by the host
        assert_eq!(host.proposed(1, p1.0, p1.1, p1.2), vec![Effect::Send(1, Msg::Rejected { local_seq: 1 })]);
        assert_eq!(p2.1, host.next_seq(), "p2's based_on happens to match");
        assert_eq!(host.proposed(1, p2.0, p2.1, p2.2), vec![Effect::Send(1, Msg::Rejected { local_seq: 2 })]);
    }

    #[test]
    fn a_gap_in_the_order_is_divergence() {
        let mut host = Host::new("s");
        let mut c = welcomed(1, host.next_seq());
        let _lost = host.local(step(1));
        let out = deliver(&mut c, &host.local(step(2)));
        assert!(matches!(out.as_slice(), [Effect::Diverged(_)]), "{out:?}");
    }

    #[test]
    fn nothing_is_proposed_before_the_welcome() {
        let mut c = Client::new();
        assert!(c.local(step(1)).is_empty(), "entries made before joining are not sent");
    }

    #[test]
    fn a_joining_glade_copy_catches_up_with_everything_ordered_since_it_was_taken() {
        let mut host = Host::new("s");
        let mut a = welcomed(1, host.next_seq());
        let fx = host.local(step(1));
        deliver(&mut a, &fx);
        let base = host.next_seq(); // the copy is taken here: it holds step 1
        let p = propose(&mut a, step(2));
        assert!(matches!(host.proposed(1, p.0, p.1, p.2)[0], Effect::Apply(_)), "a's step is accepted");
        let _ = host.local(undo());
        // The joiner restarts into its copy, then resumes from `base`.
        let mut late = Client::new();
        let msgs = host.admit(2, &resume(base), "h").unwrap();
        let fx: Vec<Effect> = msgs.into_iter().flat_map(|m| late.received(m)).collect();
        assert_eq!(applied(&fx), vec![step(2), undo()], "exactly the entries after the copy, in order");
        // Later entries continue the same order for everyone.
        let next = host.local(step(3));
        assert_eq!(applied(&deliver(&mut late, &next)), vec![step(3)]);
        assert!(!late.diverged());
        // Control: a copy from the very start gets every entry.
        let mut fresh = Client::new();
        let all: Vec<Effect> =
            host.admit(3, &resume(0), "h").unwrap().into_iter().flat_map(|m| fresh.received(m)).collect();
        assert_eq!(applied(&all), vec![step(1), step(2), undo(), step(3)]);
    }

    #[test]
    fn entries_meant_for_an_earlier_membership_are_ignored_until_the_welcome() {
        // The player's game crashed; the host still broadcasts to its old membership, and
        // the restarted game hears those entries before it is welcomed again.
        let mut host = Host::new("s");
        let mut old = welcomed(1, host.next_seq());
        for i in 1..=6 {
            deliver(&mut old, &host.local(step(i)));
        }
        let mut again = Client::new();
        let stale = host.local(step(7));
        assert!(applied(&deliver(&mut again, &stale)).is_empty(), "not ours yet");
        assert!(!again.diverged(), "an entry before the Welcome is not a divergence");
        host.leave(1);
        let msgs = host.admit(2, &resume(host.next_seq()), "h").unwrap();
        let fx: Vec<Effect> = msgs.into_iter().flat_map(|m| again.received(m)).collect();
        assert!(applied(&fx).is_empty());
        assert_eq!(applied(&deliver(&mut again, &host.local(step(8)))), vec![step(8)]);
        assert!(!again.diverged());
        // Control: after the Welcome a gap still is a divergence.
        let _ = host.local(step(9));
        let skipped = host.local(step(10));
        let _ = deliver(&mut again, &skipped);
        assert!(again.diverged(), "entry 9 was never delivered");
    }

    #[test]
    fn a_copy_from_another_session_or_from_the_future_is_refused() {
        let mut host = Host::new("s");
        let _ = host.local(step(1));
        assert!(host.admit(1, &Resume { session: "old".into(), next_seq: 0 }, "h").is_err());
        assert!(host.admit(1, &resume(2), "h").is_err(), "the host only ordered one entry");
        assert!(host.admit(1, &resume(1), "h").is_ok());
    }

    #[test]
    fn client_answers_pings() {
        let mut c = welcomed(1, 0);
        assert_eq!(c.received(Msg::Ping), vec![Effect::Send(0, Msg::Pong)]);
    }
}

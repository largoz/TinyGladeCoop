//! The wire protocol between players' agents. Versioned: a peer with another
//! [`PROTOCOL`] is refused in the handshake rather than half understood.
//!
//! Transport-neutral: messages are serialized to one JSON line each, whatever carries
//! them (TCP, or one Steam networking message each). Steps travel as the game's own JSON.
//!
//! Joining (see `session`): a client without the host's glade says so in its `Hello`;
//! the host sends the glade as `GladePart`s and a `GladeDone` naming the session and
//! the first entry the glade does not contain. The client installs the glade, restarts
//! its game into it and says `Hello` again with a `Resume`; the host answers `Welcome`
//! and every entry from that point on.

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

/// Bumped on any incompatible change to [`Msg`].
pub const PROTOCOL: u32 = 4;

/// Largest piece of a glade file in one [`Msg::GladePart`] (before base64): keeps every
/// message well under Steam's 512 KiB limit for one reliable message.
pub const GLADE_PART_BYTES: usize = 256 * 1024;

/// A client that already holds the host's glade, picking up the session's order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resume {
    /// The host's session the glade came from.
    pub session: String,
    /// The first entry of the session's order the glade does not contain.
    pub next_seq: u64,
}

/// A player in a session; the host is always 0.
pub type PlayerId = u32;

/// Someone in a session, as the host tells the players ([`Msg::Players`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub player: PlayerId,
    pub name: String,
    /// Still receiving the glade (no player number yet: `player` is 0).
    #[serde(default)]
    pub joining: bool,
}

/// Commands that are synchronized like steps (they change the shared history).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HistoryAction {
    Undo,
    Redo,
}

/// One entry of the host's order: a step or a history command.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")] // externally tagged: RawValue cannot pass through serde's buffered (internally tagged) form
pub enum Entry {
    /// A step, as the game's JSON for one `MultiEdit`.
    Step { step: Box<RawValue> },
    Action { action: HistoryAction },
}

/// Steps compare by their exact JSON text.
impl PartialEq for Entry {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Entry::Step { step: a }, Entry::Step { step: b }) => a.get() == b.get(),
            (Entry::Action { action: a }, Entry::Action { action: b }) => a == b,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")] // externally tagged, see Entry
pub enum Msg {
    /// Client → host, first message.
    Hello {
        protocol: u32,
        agent: String,
        /// Identity of the game build: Steam's build id of the game when known (the same
        /// on every platform), else the executable's own build id.
        build: String,
        name: String,
        /// `None`: the client does not have the host's glade and asks for it.
        #[serde(default)]
        resume: Option<Resume>,
    },
    /// Host → client: accepted. `next_seq` is the sequence number of the next entry the
    /// client will receive (the host sends every entry from the client's resume point).
    Welcome {
        player: PlayerId,
        next_seq: u64,
        #[serde(default)]
        session: String,
        /// The host player's name.
        #[serde(default)]
        host_name: String,
    },
    /// Host → client: refused, with the reason; the host closes the connection.
    Reject { reason: String },
    /// Client → host: an entry the client's player made, numbered by the client.
    /// `based_on`: how many entries the client expects the host to have ordered before
    /// this one (all it has seen plus its own proposals in flight).
    Propose { local_seq: u64, based_on: u64, entry: Entry },
    /// Host → client: that proposal (and any later one, until `RolledBack`) is refused.
    Rejected { local_seq: u64 },
    /// Client → host: every proposal up to `through` was rolled back in the client's game.
    RolledBack { through: u64 },
    /// Host → everyone: the next entry in the session's order.
    Ordered {
        seq: u64,
        origin: PlayerId,
        /// The origin's `local_seq` of this entry (lets the origin recognize its own).
        origin_seq: u64,
        entry: Entry,
    },
    /// Host → a joining client: a piece of one file of the host's glade folder.
    GladePart {
        /// File name inside the glade folder (`history.json`, `meta.json`, ...).
        path: String,
        offset: u64,
        /// The bytes, base64.
        data: String,
    },
    /// Host → a joining client: the glade is complete.
    GladeDone {
        session: String,
        /// The first entry of the session's order the glade does not contain.
        base_seq: u64,
        /// Total bytes of all parts, to check nothing was lost.
        bytes: u64,
        /// The edit chain the glade holds (length, current index), to check the load.
        chain_len: u64,
        chain_index: i64,
        host_name: String,
    },
    /// Host → every player: the host opened another glade. Each player's game keeps the
    /// glade they were in (it is saved), receives a copy of the new one (GladePart,
    /// GladeDone, as when joining) and restarts into it.
    Moving { host_name: String },
    /// Client → host: this player left the session (opened another glade); a new invite
    /// brings them back.
    Bye,
    /// Client → host: this player is inviting friends into the session (their invites
    /// name the host): for a while the host accepts players who are not its own friends.
    /// An older host ignores it (an unknown message).
    Inviting,
    Ping,
    Pong,
    /// Host → every player: who else is in the session (the host itself is not listed),
    /// sent whenever that changes. An older player ignores it (an unknown message).
    Players { members: Vec<Member> },
}

impl Msg {
    pub fn to_line(&self) -> String {
        let mut s = serde_json::to_string(self).expect("Msg serializes");
        s.push('\n');
        s
    }

    pub fn from_line(line: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(line.trim_end())
    }
}

/// Checks a client's hello against the host's identity.
pub fn check_hello(protocol: u32, build: &str, host_build: &str) -> Result<(), String> {
    if protocol != PROTOCOL {
        return Err(format!("protocol {protocol}, host speaks {PROTOCOL}: update TinyGladeCoop"));
    }
    if build != host_build {
        return Err("different game build than the host: update Tiny Glade on both sides".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(json: &str) -> Entry {
        Entry::Step {
            step: RawValue::from_string(json.to_owned()).unwrap(),
        }
    }

    #[test]
    fn messages_round_trip_through_one_line() {
        let msgs = [
            Msg::Hello { protocol: PROTOCOL, agent: "0.1.0".into(), build: "abc".into(), name: "b".into(), resume: None },
            Msg::Hello {
                protocol: PROTOCOL,
                agent: "0.1.0".into(),
                build: "abc".into(),
                name: "b".into(),
                resume: Some(Resume { session: "s1".into(), next_seq: 4 }),
            },
            Msg::Welcome { player: 1, next_seq: 7, session: "s1".into(), host_name: "h".into() },
            Msg::GladePart { path: "history.json".into(), offset: 0, data: "e30=".into() },
            Msg::GladeDone {
                session: "s1".into(),
                base_seq: 3,
                bytes: 2,
                chain_len: 14,
                chain_index: 11,
                host_name: "h".into(),
            },
            Msg::Reject { reason: "no".into() },
            Msg::Propose { local_seq: 3, based_on: 5, entry: step(r#"{"edits":[{"Tree":{"Place":{"index":1}}}]}"#) },
            Msg::Rejected { local_seq: 3 },
            Msg::RolledBack { through: 3 },
            Msg::Ordered { seq: 8, origin: 1, origin_seq: 3, entry: Entry::Action { action: HistoryAction::Undo } },
            Msg::Moving { host_name: "h".into() },
            Msg::Bye,
            Msg::Inviting,
            Msg::Ping,
            Msg::Players {
                members: vec![
                    Member { player: 1, name: "a".into(), joining: false },
                    Member { player: 0, name: "b".into(), joining: true },
                ],
            },
        ];
        for m in msgs {
            let line = m.to_line();
            assert_eq!(line.matches('\n').count(), 1, "exactly one line: {line}");
            assert_eq!(Msg::from_line(&line).unwrap(), m);
        }
    }

    #[test]
    fn step_json_is_carried_byte_for_byte() {
        // The game's JSON must arrive unchanged: no re-formatting of numbers or key order.
        let raw = r#"{"edits":[{"Tree":{"Place":{"tree":{"scale":0.887458,"id":397},"index":100258}}}]}"#;
        let line = Msg::Propose { local_seq: 1, based_on: 0, entry: step(raw) }.to_line();
        match Msg::from_line(&line).unwrap() {
            Msg::Propose { entry: Entry::Step { step }, .. } => assert_eq!(step.get(), raw),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn hello_check_refuses_other_protocols_and_builds() {
        assert!(check_hello(PROTOCOL, "b1", "b1").is_ok());
        assert!(check_hello(PROTOCOL + 1, "b1", "b1").is_err());
        assert!(check_hello(PROTOCOL, "b2", "b1").is_err());
    }
}

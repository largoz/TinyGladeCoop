//! `tgcoop`: the command line of TinyGladeCoop.
//!
//! Every command prints readable text, or with `--json` one JSON envelope (see
//! [`output`]). Exit codes: 0 success, 1 error, 2 the command ran and its check failed.

mod agent;
mod build_guard;
mod commands;
#[cfg(windows)]
mod inject_windows;
mod launch;
mod output;
mod testbed;

use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "tgcoop",
    version,
    about = "TinyGladeCoop: build the same Tiny Glade together with friends",
    long_about = "TinyGladeCoop adds online co-op to Tiny Glade: every edit a player commits \
                  is sent to the others and replayed by their game.\n\n\
                  Unofficial fan project, not affiliated with Pounce Light."
)]
struct Cli {
    /// Print one JSON envelope instead of text (for scripts and agents)
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Find the game, identify its build and check that the mod can hook it
    Doctor {
        /// Check this game folder instead of searching the Steam libraries
        #[arg(long)]
        game_dir: Option<PathBuf>,
    },
    /// Analyze a game executable (used to support new game builds)
    #[command(subcommand)]
    Analyze(AnalyzeCommand),
    /// Isolated copies of the game for development and tests
    #[command(subcommand)]
    Testbed(TestbedCommand),
    /// Start a testbed's game with the agent loaded
    Launch {
        /// Testbed name
        #[arg(long)]
        testbed: String,
        /// Testbed root folder (default: $TGCOOP_TESTBED_ROOT, else the user data folder)
        #[arg(long)]
        root: Option<PathBuf>,
        /// Agent library (default: $TGCOOP_AGENT, else next to tgcoop)
        #[arg(long)]
        agent: Option<PathBuf>,
        /// Start the game without the agent (to compare against vanilla behaviour)
        #[arg(long)]
        no_agent: bool,
        /// Wait for the game to exit and report its exit code
        #[arg(long)]
        wait: bool,
        /// Host a session on this TCP port (direct IP: LAN, VPN or an open port)
        #[arg(long, conflicts_with = "join")]
        host: Option<u16>,
        /// Join the session at host:port
        #[arg(long)]
        join: Option<String>,
        /// Player name shown to the others
        #[arg(long)]
        name: Option<String>,
        /// Extra environment for the game, KEY=VALUE (repeatable)
        #[arg(long = "env", value_parser = parse_env)]
        env: Vec<(String, String)>,
        /// Arguments passed to the game
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Play: start the real game with the agent (your own saves), hosting or joining
    Play {
        /// Game folder (default: the install Steam knows)
        #[arg(long)]
        game_dir: Option<PathBuf>,
        /// Agent library (default: $TGCOOP_AGENT, else next to tgcoop)
        #[arg(long)]
        agent: Option<PathBuf>,
        /// Host a session on this TCP port (direct IP: LAN, VPN or an open port)
        #[arg(long, conflicts_with = "join")]
        host: Option<u16>,
        /// Join the session at host:port
        #[arg(long)]
        join: Option<String>,
        /// Player name shown to the others
        #[arg(long)]
        name: Option<String>,
        /// Join this player's game through Steam (their Steam id; normally an invite does it)
        #[arg(long, conflicts_with_all = ["host", "join"])]
        join_steam: Option<String>,
        /// Start the game and return at once (no restart into a host's glade after an invite)
        #[arg(long)]
        detach: bool,
        /// Wait for Enter before exiting (for a launcher that opens a terminal window)
        #[arg(long)]
        hold: bool,
        /// Arguments passed to the game
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Started by Steam: put `"<path to tgcoop>" steam %command%` in Tiny Glade's launch
    /// options (Steam > Tiny Glade > Properties), and Steam's Play button and accepted
    /// invites start the game with the mod
    Steam {
        /// The command Steam gives (%command%): the game and its arguments
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        command: Vec<String>,
    },
    /// Stop the game a testbed (or `tgcoop play`) started
    Stop {
        #[arg(long, required_unless_present = "play")]
        testbed: Option<String>,
        /// Stop the game `tgcoop play` started
        #[arg(long)]
        play: bool,
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// Talk to the agent inside the running game (`tgcoop play`'s, or a testbed's)
    Agent {
        /// A testbed's game instead of the one `tgcoop play` started
        #[arg(long)]
        testbed: Option<String>,
        #[arg(long)]
        root: Option<PathBuf>,
        #[command(subcommand)]
        action: AgentAction,
    },
}

#[derive(Subcommand)]
enum AgentAction {
    /// Agent state: frames, self-test, edit chain, captured and applied steps
    Status,
    /// Ask the game to undo one step
    Undo {
        /// As the player would (tests): the agent's history tracker must notice it
        #[arg(long)]
        as_player: bool,
    },
    /// Ask the game to redo one step
    Redo {
        #[arg(long)]
        as_player: bool,
    },
    /// Apply a step (the game's JSON for one MultiEdit) as if it came from a peer
    Apply {
        /// File with the step's JSON, or a captured.jsonl line ({"step": ...})
        #[arg(long)]
        file: PathBuf,
        /// Treat it as the local player's stroke: also send it to the session
        #[arg(long)]
        as_local: bool,
        /// As the player would draw it (tests): the history tracker must notice and send it
        #[arg(long, conflicts_with = "as_local")]
        as_player: bool,
    },
    /// Join a friend's game through Steam, by their Steam id (64-bit number)
    Join { steam_id: String },
    /// Open Steam's invite dialog in the game (Steam overlay)
    Invite,
    /// Tests: press a key in the game (escape, z, x)
    Key { key: String },
    /// Tests: left-click the game window at x, y (window coordinates)
    Click {
        x: i32,
        y: i32,
        /// The right button instead
        #[arg(long)]
        right: bool,
    },
    /// Tests: press the left button at x1, y1, move to x2, y2 and release there
    Drag {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        /// Keep the button down this many milliseconds at the end
        #[arg(long, default_value_t = 0)]
        hold_ms: u64,
    },
    /// Open a glade (its folder name) without restarting the game
    Load { glade: String },
    /// Tests: move the mouse to x, y without a button
    Hover { x: i32, y: i32 },
}

#[derive(Subcommand)]
enum TestbedCommand {
    /// Make a testbed: a linked copy of the game with its own data folder
    Create {
        name: String,
        /// Game folder to copy (default: the install Steam knows)
        #[arg(long)]
        game_dir: Option<PathBuf>,
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// List testbeds
    List {
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// Delete a testbed (refused while its game runs)
    Remove {
        name: String,
        #[arg(long)]
        root: Option<PathBuf>,
    },
}

fn parse_env(s: &str) -> Result<(String, String), String> {
    s.split_once('=')
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .ok_or_else(|| format!("`{s}` is not KEY=VALUE"))
}

#[derive(Subcommand)]
enum AnalyzeCommand {
    /// Resolve every hook point of data/hooks.toml in an executable
    Hooks {
        /// Path to the game executable
        exe: PathBuf,
    },
    /// List symbols whose demangled name contains a text
    Symbols {
        exe: PathBuf,
        /// Text to search for (case-sensitive)
        pattern: String,
        /// Maximum number of results
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    /// List every call site that reaches a function (direct, through the GOT, tail jump)
    Callers {
        exe: PathBuf,
        /// Exact demangled name of the function, or its address (0x...)
        function: String,
    },
    /// List the calls a function makes, with their targets named
    Calls {
        exe: PathBuf,
        /// Exact demangled name of the function
        function: String,
        /// Which symbol to use when several share the name (0-based, by address)
        #[arg(long, default_value_t = 0)]
        index: usize,
    },
    /// The field a function increments in place, as a counter (load, +1, store back)
    Counter {
        exe: PathBuf,
        /// Exact demangled name of the function
        function: String,
    },
}

fn main() {
    // Started without arguments on Windows (a double-click in Explorer): play, and keep
    // the window open at the end so its last lines can be read.
    let double_clicked = cfg!(windows) && std::env::args_os().len() == 1;
    let cli = if double_clicked { Cli::parse_from(["tgcoop", "play"]) } else { Cli::parse() };
    let mut hold_at_end = double_clicked;
    let (schema, outcome) = match cli.command {
        Command::Doctor { game_dir } => ("tgcoop.doctor.v1", commands::doctor(game_dir.as_deref())),
        Command::Analyze(AnalyzeCommand::Hooks { exe }) => {
            ("tgcoop.analyze.hooks.v1", commands::analyze_hooks(&exe))
        }
        Command::Analyze(AnalyzeCommand::Symbols { exe, pattern, limit }) => (
            "tgcoop.analyze.symbols.v1",
            commands::analyze_symbols(&exe, &pattern, limit),
        ),
        Command::Analyze(AnalyzeCommand::Callers { exe, function }) => (
            "tgcoop.analyze.callers.v1",
            commands::analyze_callers(&exe, &function),
        ),
        Command::Analyze(AnalyzeCommand::Calls { exe, function, index }) => (
            "tgcoop.analyze.calls.v1",
            commands::analyze_calls(&exe, &function, index),
        ),
        Command::Analyze(AnalyzeCommand::Counter { exe, function }) => (
            "tgcoop.analyze.counter.v1",
            commands::analyze_counter(&exe, &function),
        ),
        Command::Testbed(TestbedCommand::Create { name, game_dir, root }) => (
            "tgcoop.testbed.create.v1",
            commands::testbed_create(root.as_deref(), &name, game_dir.as_deref()),
        ),
        Command::Testbed(TestbedCommand::List { root }) => {
            ("tgcoop.testbed.list.v1", commands::testbed_list(root.as_deref()))
        }
        Command::Testbed(TestbedCommand::Remove { name, root }) => (
            "tgcoop.testbed.remove.v1",
            commands::testbed_remove(root.as_deref(), &name),
        ),
        Command::Launch {
            testbed,
            root,
            agent,
            no_agent,
            wait,
            host,
            join,
            name,
            mut env,
            args,
        } => {
            if let Some(port) = host {
                env.push(("TGCOOP_NET".into(), format!("host:{port}")));
            }
            if let Some(addr) = join {
                env.push(("TGCOOP_NET".into(), format!("join:{addr}")));
            }
            if let Some(n) = name {
                env.push(("TGCOOP_NAME".into(), n));
            }
            (
            "tgcoop.launch.v1",
            commands::launch(
                root.as_deref(),
                &testbed,
                launch::LaunchOptions {
                    agent: agent.as_deref(),
                    no_agent,
                    wait,
                    extra_env: env,
                    args,
                    notify: !cli.json,
                },
            ),
        )
        }
        Command::Stop { testbed, play, root } => (
            "tgcoop.stop.v1",
            if play { commands::stop_play() } else { commands::stop(root.as_deref(), &testbed.unwrap_or_default()) },
        ),
        Command::Play { game_dir, agent, host, join, name, join_steam, detach, hold, args } => {
            hold_at_end = hold;
            let mut env = Vec::new();
            if let Some(port) = host {
                env.push(("TGCOOP_NET".into(), format!("host:{port}")));
            }
            if let Some(addr) = join {
                env.push(("TGCOOP_NET".into(), format!("join:{addr}")));
            }
            if let Some(n) = name {
                env.push(("TGCOOP_NAME".into(), n));
            }
            if let Some(id) = join_steam {
                env.push(("TGCOOP_JOIN_STEAM".into(), id));
            }
            (
                "tgcoop.play.v1",
                commands::play(
                    game_dir.as_deref(),
                    launch::LaunchOptions {
                        agent: agent.as_deref(),
                        no_agent: false,
                        wait: !detach,
                        extra_env: env,
                        args,
                        notify: !cli.json,
                    },
                ),
            )
        }
        Command::Steam { command } => ("tgcoop.play.v1", commands::steam(&command)),
        Command::Agent { testbed, root, action } => {
            let mut extra = serde_json::Value::Null;
            let (cmd, file, as_local, as_player, steam_id) = match action {
                AgentAction::Status => ("status", None, false, false, None),
                AgentAction::Undo { as_player } => ("undo", None, true, as_player, None),
                AgentAction::Redo { as_player } => ("redo", None, true, as_player, None),
                AgentAction::Apply { file, as_local, as_player } => ("apply", Some(file), as_local, as_player, None),
                AgentAction::Join { steam_id } => ("join", None, false, false, Some(steam_id)),
                AgentAction::Invite => ("invite", None, false, false, None),
                AgentAction::Key { key } => {
                    extra = serde_json::json!({ "key": key });
                    ("key", None, false, false, None)
                }
                AgentAction::Click { x, y, right } => {
                    extra = serde_json::json!({ "x": x, "y": y, "right": right });
                    ("click", None, false, false, None)
                }
                AgentAction::Hover { x, y } => {
                    extra = serde_json::json!({ "x": x, "y": y });
                    ("hover", None, false, false, None)
                }
                AgentAction::Load { glade } => {
                    extra = serde_json::json!({ "glade": glade });
                    ("load", None, false, false, None)
                }
                AgentAction::Drag { x1, y1, x2, y2, hold_ms } => {
                    extra = serde_json::json!({ "x1": x1, "y1": y1, "x2": x2, "y2": y2, "hold_ms": hold_ms });
                    ("drag", None, false, false, None)
                }
            };
            (
                "tgcoop.agent.v1",
                commands::agent(
                    root.as_deref(),
                    testbed.as_deref(),
                    cmd,
                    file.as_deref(),
                    as_local,
                    as_player,
                    steam_id.as_deref(),
                    extra,
                ),
            )
        }
    };
    let code = output::emit(cli.json, schema, outcome);
    if hold_at_end {
        eprintln!("\nPress Enter to close this window / Натисни Enter, щоб закрити це вікно");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
    std::process::exit(code);
}

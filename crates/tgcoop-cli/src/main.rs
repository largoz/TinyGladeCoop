//! `tgcoop`: the command line of TinyGladeCoop.
//!
//! Every command prints readable text, or with `--json` one JSON envelope (see
//! [`output`]). Exit codes: 0 success, 1 error, 2 the command ran and its check failed.

mod agent;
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
        /// Wait for the game to exit
        #[arg(long)]
        wait: bool,
        /// Arguments passed to the game
        #[arg(last = true)]
        args: Vec<String>,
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
    /// Drive the agent inside a running testbed game
    Agent {
        #[arg(long)]
        testbed: String,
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
    Undo,
    /// Ask the game to redo one step
    Redo,
    /// Apply a step (the game's JSON for one MultiEdit) as if it came from a peer
    Apply {
        /// File with the step's JSON, or a captured.jsonl line ({"step": ...})
        #[arg(long)]
        file: PathBuf,
        /// Treat it as the local player's stroke: also send it to the session
        #[arg(long)]
        as_local: bool,
    },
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
}

fn main() {
    let cli = Cli::parse();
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
                },
            ),
        )
        }
        Command::Stop { testbed, play, root } => (
            "tgcoop.stop.v1",
            if play { commands::stop_play() } else { commands::stop(root.as_deref(), &testbed.unwrap_or_default()) },
        ),
        Command::Play { game_dir, agent, host, join, name, wait, args } => {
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
            (
                "tgcoop.play.v1",
                commands::play(
                    game_dir.as_deref(),
                    launch::LaunchOptions { agent: agent.as_deref(), no_agent: false, wait, extra_env: env, args },
                ),
            )
        }
        Command::Agent { testbed, root, action } => {
            let (cmd, file, as_local) = match action {
                AgentAction::Status => ("status", None, false),
                AgentAction::Undo => ("undo", None, false),
                AgentAction::Redo => ("redo", None, false),
                AgentAction::Apply { file, as_local } => ("apply", Some(file), as_local),
            };
            ("tgcoop.agent.v1", commands::agent(root.as_deref(), &testbed, cmd, file.as_deref(), as_local))
        }
    };
    std::process::exit(output::emit(cli.json, schema, outcome));
}

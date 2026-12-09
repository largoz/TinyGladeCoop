//! `tgcoop`: the command line of TinyGladeCoop.
//!
//! Every command prints readable text, or with `--json` one JSON envelope (see
//! [`output`]). Exit codes: 0 success, 1 error, 2 the command ran and its check failed.

mod commands;
mod output;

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
        Command::Analyze(AnalyzeCommand::Calls { exe, function, index }) => (
            "tgcoop.analyze.calls.v1",
            commands::analyze_calls(&exe, &function, index),
        ),
    };
    std::process::exit(output::emit(cli.json, schema, outcome));
}

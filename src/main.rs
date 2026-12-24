//! The `mcpm` command-line application: a single entry point that parses the
//! CLI, dispatches to the lifecycle commands (`ls`, `up`, `down`, `logs`),
//! and turns any error into a clean one-line message on stderr with exit
//! code 1 — never a panic, never a traceback.

mod commands;
mod config;
mod state;

use anyhow::Result;
use clap::{CommandFactory, Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "mcpm",
    about = "Manage local MCP (Model Context Protocol) servers."
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// List all configured servers with transport, status and PID.
    Ls,
    /// Start a server detached, logging to ~/.mcpm/logs/<name>.log.
    ///
    /// Parameters given after the server name (mcpm up <name> <param>) are
    /// passed to the process for this run only; they are not written to the
    /// config.
    Up {
        /// Server to start.
        name: Option<String>,
        /// Runtime parameters appended to the server's arguments for this
        /// run only; never stored in the config.
        params: Vec<String>,
        /// Start every server.
        #[arg(long)]
        all: bool,
    },
    /// Stop a server (SIGTERM, then SIGKILL after 5s) and drop its state.
    Down {
        /// Server to stop.
        name: Option<String>,
        /// Stop every server.
        #[arg(long)]
        all: bool,
    },
    /// List a server's tools (name + description).
    Tools {
        /// Server to inspect.
        name: String,
    },
    /// Print the last 50 lines of a server's log.
    Logs {
        /// Server to show.
        name: String,
    },
    /// Register the MCP server project in the current folder.
    ///
    /// With --opencode/--claude/--claudecode, the server is also written into
    /// that app's MCP config (~/.config/opencode/opencode.json,
    /// ~/Library/Application Support/Claude/claude_desktop_config.json, or
    /// ~/.claude.json). From a folder that is not a server project,
    /// `mcpm add NAME --opencode` copies an already-configured server into
    /// the app config(s) only.
    Add {
        /// Server name (defaults to the folder name).
        name: Option<String>,
        /// Skip the confirmation prompt.
        #[arg(short = 'y', long)]
        yes: bool,
        /// Also write the server into OpenCode's config.
        #[arg(long)]
        opencode: bool,
        /// Also write the server into Claude Desktop's config.
        #[arg(long)]
        claude: bool,
        /// Also write the server into Claude Code's user config.
        #[arg(long)]
        claudecode: bool,
    },
    /// Edit the config in your editor.
    Edit,
}

fn main() {
    let cli = Cli::parse();
    // Python's typer app is built with `no_args_is_help=True`: a bare `mcpm`
    // prints the help text to stdout and exits 0, not with a usage error.
    let Some(command) = cli.command else {
        let _ = Cli::command().print_help();
        std::process::exit(0);
    };
    if let Err(err) = run(command) {
        eprintln!("Error: {err:#}");
        std::process::exit(1);
    }
}

fn run(command: Command) -> Result<()> {
    match command {
        Command::Ls => commands::ls::run(),
        Command::Up { name, params, all } => commands::up::run(name, params, all),
        Command::Down { name, all } => commands::down::run(name, all),
        Command::Logs { name } => commands::logs::run(&name),
        Command::Tools { name } => commands::tools::run(&name),
        Command::Add {
            name,
            yes,
            opencode,
            claude,
            claudecode,
        } => commands::add::run(name, yes, opencode, claude, claudecode),
        Command::Edit => commands::edit::run(),
    }
}

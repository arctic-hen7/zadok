mod client;
mod commands;
mod render;
mod session;

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};

/// Manage the sessions of the local Codex daemon.
///
/// Sessions are named by the short ID that `ls` prints, or by their full ID.
#[derive(Parser)]
#[command(
    version,
    after_help = "\
Messages are read from stdin when they are not given as arguments:
  zadok send ID <<'EOF'

Exit codes: 0 finished, 1 error, 2 bad usage; `wait` adds 3 needs input, 4 failed or
interrupted, 124 timed out.

Uses the daemon of ZADOK_CODEX_HOME, else CODEX_HOME, else ~/.codex."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List sessions, those needing input first
    Ls(ListArgs),
    /// Show a session's latest messages, activity and pending requests
    Show(ShowArgs),
    /// Wait until a session stops working or needs input
    Wait(WaitArgs),
    /// Start a session and print its ID, without waiting for it
    New(NewArgs),
    /// Send a message: starts a turn, or steers the one in progress
    Send(SendArgs),
    /// Answer an approval request or a question
    Answer(AnswerArgs),
    /// Interrupt the turn in progress
    Stop {
        /// Session
        id: String,
    },
    /// Call any app-server method and print the JSON result
    Rpc {
        /// Method, such as thread/archive
        method: String,
        /// Parameters as JSON, or - to read them from stdin; threadId can be a short ID
        #[arg(default_value = "{}")]
        params: String,
    },
}

#[derive(Args)]
pub struct ListArgs {
    /// Only sessions whose title contains this text
    query: Vec<String>,
    /// Only sessions that are working or need input
    #[arg(long, conflicts_with_all = ["working", "needs_input"])]
    active: bool,
    /// Only sessions that are working
    #[arg(long, conflicts_with = "needs_input")]
    working: bool,
    /// Only sessions that need input
    #[arg(long)]
    needs_input: bool,
    /// Only sessions in this directory or below it
    #[arg(long, value_name = "DIR")]
    cwd: Option<PathBuf>,
    /// Only sessions updated within this time, such as 30m, 12h, 2d or 1w
    #[arg(long, value_name = "AGE", value_parser = render::parse_age)]
    since: Option<i64>,
    /// Only sessions whose conversation contains this text
    #[arg(long, value_name = "TEXT")]
    grep: Option<String>,
    /// Most sessions to list
    #[arg(short = 'n', long, default_value_t = 20)]
    limit: usize,
}

#[derive(Args)]
pub struct ShowArgs {
    /// Session
    id: String,
    /// How many of the latest turns to show
    #[arg(short = 'n', long, default_value_t = 1, value_name = "TURNS")]
    turns: usize,
    /// Only what came after this item, as printed on the "last:" line
    #[arg(long, value_name = "ITEM", conflicts_with = "turns")]
    after: Option<String>,
    /// Include all command output and diffs (can be very large)
    #[arg(long)]
    full: bool,
}

#[derive(Args)]
pub struct WaitArgs {
    /// Sessions; returns when any of them stops working
    #[arg(required = true)]
    ids: Vec<String>,
    /// Also return when the session reports progress (one session only)
    #[arg(long)]
    progress: bool,
    /// Report progress after this item, as printed on the "last:" line
    #[arg(long, value_name = "ITEM", requires = "progress")]
    after: Option<String>,
    /// Seconds to wait
    #[arg(short, long, default_value_t = 240, value_name = "SECS")]
    timeout: u64,
}

#[derive(Args)]
pub struct NewArgs {
    /// Directory to work in
    dir: PathBuf,
    /// Message (default: read from stdin)
    message: Vec<String>,
    /// Model (default: from the Codex configuration)
    #[arg(short, long)]
    model: Option<String>,
    /// Title
    #[arg(long)]
    name: Option<String>,
    /// Let it write to the directory, even if Codex does not trust the directory yet
    #[arg(long)]
    write: bool,
}

#[derive(Args)]
pub struct SendArgs {
    /// Session
    id: String,
    /// Message (default: read from stdin)
    message: Vec<String>,
    /// Deliver after the turn in progress, instead of steering it
    #[arg(long)]
    queue: bool,
}

#[derive(Args)]
pub struct AnswerArgs {
    /// Session
    id: String,
    /// Request number, as printed by `show`
    request: String,
    /// yes, no, or the answer to a question; for several questions, one line each
    /// (default: read from stdin)
    reply: Vec<String>,
}

fn main() -> ExitCode {
    let mut out = String::new();
    let result = match Cli::parse().command {
        Command::Ls(args) => commands::ls(args, &mut out),
        Command::Show(args) => commands::show(args, &mut out),
        Command::Wait(args) => commands::wait(args, &mut out),
        Command::New(args) => commands::new(args, &mut out),
        Command::Send(args) => commands::send(args, &mut out),
        Command::Answer(args) => commands::answer(args, &mut out),
        Command::Stop { id } => commands::stop(&id, &mut out),
        Command::Rpc { method, params } => commands::rpc(&method, params, &mut out),
    };
    if let Err(error) = io::stdout().write_all(out.as_bytes())
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        eprintln!("zadok: {error}");
        return ExitCode::FAILURE;
    }
    match result {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("zadok: {error}");
            ExitCode::FAILURE
        }
    }
}

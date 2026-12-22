//! `mcpm up` — start a server detached, logging to `~/.mcpm/logs/<name>.log`.

use std::io::{Read, Seek, SeekFrom};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

use crate::config::{self, Server};
use crate::state::{self, State};

/// `up` gives a freshly spawned process this long to get going before it
/// returns. The window keeps `down` from racing a target that is still
/// starting up, so the documented SIGTERM-then-SIGKILL grace period is
/// honoured. It ends early if the process has already finished — one-shot
/// commands must not make `up` wait out the window.
const SETTLE: Duration = Duration::from_millis(500);
const SETTLE_POLL: Duration = Duration::from_millis(20);

pub fn run(name: Option<String>, params: Vec<String>, all: bool) -> Result<()> {
    if name.is_none() && !all {
        bail!("Provide a server name or --all.");
    }
    if all && !params.is_empty() {
        bail!("Runtime parameters are only allowed with a single server name, not with --all.");
    }
    let servers = config::load_config()?;
    if let Some(name) = name.as_deref() {
        config::get_server(&servers, name)?;
    }
    state::ensure_dirs()?;
    let mut live = state::prune_stale(&state::load_state());

    let names: Vec<String> = if all {
        servers.keys().cloned().collect()
    } else {
        vec![name.clone().expect("checked above")]
    };
    // Runtime parameters are passed to the spawned process but never stored
    // in the config or state; they are only allowed for a single server.
    let extra_args: Vec<String> = if all { Vec::new() } else { params };

    let mut failures: Vec<String> = Vec::new();
    for server_name in &names {
        if let Err(message) = start_one(server_name, &servers[server_name], &mut live, &extra_args)
        {
            failures.push(message);
        }
    }
    // Save state even on partial failure.
    state::save_state(&live)?;
    if let Some(message) = failures.into_iter().next() {
        bail!("{message}");
    }
    Ok(())
}

/// Start one server (skipping it if already running); return an error message
/// on failure, `Ok(())` on success.
fn start_one(
    name: &str,
    server: &Server,
    live: &mut State,
    extra_args: &[String],
) -> Result<(), String> {
    if let Some(pid) = state::pid_of(live.get(name)) {
        if state::is_alive(pid) {
            println!("{name} is already running (pid {pid}).");
            return Ok(());
        }
    }
    let pid = spawn(server, extra_args).map_err(|err| format!("cannot start '{name}': {err}"))?;
    // A process that dies within the settle window is a failed start: do not
    // record it as running. Exit status 0 is the documented one-shot case
    // (see `SETTLE`) and still counts as started.
    match settle(pid) {
        Settle::Alive => {}
        Settle::Exited(Some(0)) => {}
        Settle::Exited(status) => return Err(crash_message(name, status)),
    }
    live.insert(name.to_string(), state::new_entry(name, pid));
    let log_path = state::log_path_for(name);
    println!(
        "Started {name} (pid {pid}); logging to {}",
        log_path.display()
    );
    if server.transport == "stdio" {
        // Four lines, matching cli.py's message layout.
        println!(
            "Warning: '{name}' uses the stdio transport, and a\n\
             stdio server cannot stay alive without an MCP client. To keep one\n\
             running, wrap it in an http bridge: set command to mcp-proxy or\n\
             supergateway (e.g. command: npx, args: [-y, mcp-proxy, <stdio-url>])."
        );
    }
    Ok(())
}

/// Start `server` detached in a new session; return its pid.
///
/// stdout/stderr are appended to `~/.mcpm/logs/<name>.log`; `cwd` and `env`
/// from the config are applied. `extra_args` are runtime-only parameters
/// appended to the command line for this launch. Never uses a shell.
fn spawn(server: &Server, extra_args: &[String]) -> std::io::Result<u32> {
    let log_path = state::log_path_for(&server.name);
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)?;
    let log_for_stderr = log.try_clone()?;

    let mut command = Command::new(&server.command);
    command.args(&server.args).args(extra_args);
    if let Some(cwd) = &server.cwd {
        command.current_dir(cwd);
    }
    for (key, value) in &server.env {
        command.env(key, value);
    }
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(log))
        .stderr(std::process::Stdio::from(log_for_stderr));
    // SAFETY: the closure runs in the forked child between fork() and exec();
    // it only calls setsid(), which is async-signal-safe. The enclosing
    // unsafe block is the unsafe context for the call below.
    unsafe {
        command.pre_exec(|| {
            let rc = libc::setsid();
            if rc == -1 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    Ok(command.spawn()?.id())
}

/// The fate of a freshly spawned process within the settle window.
enum Settle {
    /// Still running when the window elapsed: the server got going.
    Alive,
    /// Exited within the window; the raw waitpid status, or `None` when the
    /// process vanished before it could be reaped.
    Exited(Option<i32>),
}

/// Block until the freshly spawned `pid` has demonstrably gotten going.
///
/// Returns [`Settle::Alive`] if it is still running when the window elapses.
/// A child that exits within the window is reaped and reported as
/// [`Settle::Exited`] with its raw status, so one-shot commands (which exit
/// 0) do not make `up` wait out the whole window — while a crash is no
/// longer mistaken for a successful start.
fn settle(pid: u32) -> Settle {
    let deadline = Instant::now() + SETTLE;
    while Instant::now() < deadline {
        let mut status: libc::c_int = 0;
        // SAFETY: `pid` is a direct child of this process; waitpid with
        // WNOHANG never blocks.
        let rc = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, libc::WNOHANG) };
        if rc == pid as libc::pid_t {
            return Settle::Exited(Some(status)); // exited (and reaped)
        }
        if rc < 0 && !state::is_alive(pid as i64) {
            // Waitpid cannot hand us a status (the child vanished between
            // spawn and reap); report it as gone rather than recording a
            // dead pid as running.
            return Settle::Exited(None);
        }
        std::thread::sleep(SETTLE_POLL);
    }
    Settle::Alive
}

/// Error message for a server that died within the settle window: the name,
/// the exact exit status, the log path, and the last few non-empty lines of
/// the log (the server's own complaint is usually there).
fn crash_message(name: &str, status: Option<i32>) -> String {
    let log_path = state::log_path_for(name);
    let mut message = format!(
        "'{name}' exited before staying up ({}); log: {}",
        describe_exit(status),
        log_path.display()
    );
    match log_tail(&log_path) {
        Some(tail) => {
            message.push_str("\nLast log lines:");
            for line in tail {
                message.push_str(&format!("\n  {line}"));
            }
        }
        None => message.push_str("\n(the log is empty)"),
    }
    message
}

/// The human-readable fate behind a raw waitpid status.
fn describe_exit(status: Option<i32>) -> String {
    match status {
        Some(status) if libc::WIFEXITED(status) => {
            format!("exit code {}", libc::WEXITSTATUS(status))
        }
        Some(status) if libc::WIFSIGNALED(status) => {
            format!("killed by signal {}", libc::WTERMSIG(status))
        }
        _ => "unknown exit status".to_string(),
    }
}

/// How much of a server's log to read when building a crash message, and how
/// many non-empty lines of it to include.
const LOG_TAIL_BYTES: u64 = 8 * 1024;
const LOG_TAIL_LINES: usize = 5;

/// The last [`LOG_TAIL_LINES`] non-empty lines of the log at `path`, for
/// crash messages. Reads only the tail of the file (logs can be huge);
/// `None` when the log is empty or unreadable.
fn log_tail(path: &Path) -> Option<Vec<String>> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(LOG_TAIL_BYTES);
    if start > 0 {
        file.seek(SeekFrom::Start(start)).ok()?;
    }
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    let mut lines: Vec<String> = String::from_utf8_lossy(&buf)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if start > 0 && !lines.is_empty() {
        // `start` may land mid-line; drop the fragment.
        lines.remove(0);
    }
    if lines.is_empty() {
        return None;
    }
    let from = lines.len().saturating_sub(LOG_TAIL_LINES);
    Some(lines.split_off(from))
}

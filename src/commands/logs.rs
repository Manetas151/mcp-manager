//! `mcpm logs` — print the last 50 lines of a server's log.

use anyhow::Result;

use crate::{config, state};

/// `logs` shows exactly the tail of the log file.
const LOG_TAIL_LINES: usize = 50;

pub fn run(name: &str) -> Result<()> {
    let servers = config::load_config()?;
    config::get_server(&servers, name)?;
    let log_path = state::log_path_for(name);
    if !log_path.is_file() {
        println!("No log file for '{name}' yet. Start it with: mcpm up {name}");
        return Ok(());
    }
    // Lossy UTF-8: replacement characters instead of failing on bad bytes.
    let bytes = std::fs::read(&log_path)?;
    let text = String::from_utf8_lossy(&bytes);
    // Python splitlines(): both '\n' and '\r' end a line, and a CRLF pair is
    // a single break — normalise it to '\n' first so it is not split twice.
    let normalized = text.replace("\r\n", "\n");
    let mut lines: Vec<&str> = normalized
        .split(|ch| ch == '\n' || ch == '\r')
        .collect();
    // A trailing newline does not start a new line (Python splitlines semantics).
    if lines.last() == Some(&"") {
        lines.pop();
    }
    for line in lines.iter().rev().take(LOG_TAIL_LINES).rev() {
        println!("{line}");
    }
    Ok(())
}
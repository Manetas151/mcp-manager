//! State handling for `mcpm`.
//!
//! Owns everything under `~/.mcpm`:
//!
//! * `~/.mcpm/state.json` — maps a server name to its runtime record:
//!   `{"alpha": {"pid": 4711, "started_at": "...", "log_path": "/abs/log/path"}}`
//! * `~/.mcpm/logs/` — per-server log files written by `up`.
//!
//! All paths are resolved at call time from the current `$HOME` so the CLI
//! obeys whatever home directory is in effect. [`is_alive`] checks recorded
//! PIDs, which lets `ls` prune stale entries.

use std::path::PathBuf;

use anyhow::Result;
use serde_json::Value;

use crate::config::home_dir;

/// The state mapping: server name -> runtime record. Insertion order is
/// preserved (serde_json is built with `preserve_order`).
pub type State = serde_json::Map<String, Value>;

/// `~/.mcpm` with `~` expanded at call time.
pub fn mcpm_dir() -> PathBuf {
    home_dir().join(".mcpm")
}

/// `~/.mcpm/state.json`.
pub fn state_path() -> PathBuf {
    mcpm_dir().join("state.json")
}

/// `~/.mcpm/logs` — where `up` redirects server output.
pub fn logs_dir() -> PathBuf {
    mcpm_dir().join("logs")
}

/// Absolute `~/.mcpm/logs/<name>.log` for a server (`~` expanded).
pub fn log_path_for(name: &str) -> PathBuf {
    logs_dir().join(format!("{name}.log"))
}

/// Create `~/.mcpm` and `~/.mcpm/logs` if they are missing.
pub fn ensure_dirs() -> Result<()> {
    std::fs::create_dir_all(mcpm_dir())?;
    std::fs::create_dir_all(logs_dir())?;
    Ok(())
}

/// Return the state mapping; empty when the file is absent, unreadable,
/// invalid JSON, or not a JSON object.
pub fn load_state() -> State {
    let path = state_path();
    let Ok(text) = std::fs::read_to_string(path) else {
        return State::new();
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) else {
        return State::new();
    };
    map
}

/// Persist `state` to `~/.mcpm/state.json` (write a temp file, then rename).
pub fn save_state(state: &State) -> Result<()> {
    let path = state_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temp_path = path.with_file_name("state.json.tmp");
    let mut document = serde_json::to_string_pretty(state)?;
    document.push('\n');
    std::fs::write(&temp_path, document)?;
    std::fs::rename(&temp_path, &path)?;
    Ok(())
}

/// Build the state record for a server that was just started.
pub fn new_entry(name: &str, pid: u32) -> Value {
    serde_json::json!({
        "pid": pid,
        "started_at": chrono::Utc::now()
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
        "log_path": log_path_for(name).display().to_string(),
    })
}

/// Best-effort PID from a state record; `None` when malformed. Unlike
/// Python's `int()` coercion, float and bool pids are rejected here.
pub fn pid_of(entry: Option<&Value>) -> Option<i64> {
    match entry?.get("pid") {
        Some(Value::Number(number)) => number.as_i64(),
        Some(Value::String(text)) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// A process snapshot for zombie checks: one `sysinfo::System` refresh covers
/// every pid, so callers that check many pids (prune, ls) share one instead
/// of building a fresh `System` per pid. `None` when the snapshot cannot be
/// built (callers then treat pids as non-zombies).
pub fn process_snapshot() -> Option<sysinfo::System> {
    sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing()
            .with_processes(sysinfo::ProcessRefreshKind::nothing()),
    )
    .ok()
}

/// `true` when `pid` refers to a live, non-zombie process. Single-pid check:
/// builds its own process snapshot. Use [`is_alive_in`] with a shared
/// [`process_snapshot`] when checking many pids in one pass.
pub fn is_alive(pid: i64) -> bool {
    if pid <= 0 {
        return false;
    }
    // SAFETY: kill() with signal 0 only probes for existence; it sends no signal.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return !is_zombie(pid, process_snapshot().as_ref());
    }
    match std::io::Error::last_os_error().raw_os_error() {
        // Exists but belongs to another user: better to call it alive.
        Some(libc::EPERM) => true,
        // ESRCH (or anything else): the process is gone.
        _ => false,
    }
}

/// [`is_alive`] reusing a [`process_snapshot`] instead of building a fresh
/// one per call.
pub fn is_alive_in(pid: i64, system: Option<&sysinfo::System>) -> bool {
    if pid <= 0 {
        return false;
    }
    // SAFETY: kill() with signal 0 only probes for existence; it sends no signal.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return !is_zombie(pid, system);
    }
    match std::io::Error::last_os_error().raw_os_error() {
        // Exists but belongs to another user: better to call it alive.
        Some(libc::EPERM) => true,
        // ESRCH (or anything else): the process is gone.
        _ => false,
    }
}

/// Best-effort zombie detection (matches Python's psutil-based check).
fn is_zombie(pid: i64, system: Option<&sysinfo::System>) -> bool {
    let Some(system) = system else {
        return false;
    };
    if pid > u32::MAX as i64 {
        return false;
    }
    match system.process(sysinfo::Pid::from_u32(pid as u32)) {
        Some(process) => matches!(process.status(), sysinfo::ProcessStatus::Zombie),
        None => false,
    }
}

/// Return `state` without entries whose recorded PID is no longer alive,
/// sharing one [`process_snapshot`] across all entries.
pub fn prune_stale_with(state: &State, system: Option<&sysinfo::System>) -> State {
    state
        .iter()
        .filter(|(_, entry)| {
            pid_of(Some(*entry)).is_some_and(|pid| is_alive_in(pid, system))
        })
        .map(|(name, entry)| (name.clone(), entry.clone()))
        .collect()
}

/// [`prune_stale_with`] with its own process snapshot.
pub fn prune_stale(state: &State) -> State {
    let system = process_snapshot();
    prune_stale_with(state, system.as_ref())
}
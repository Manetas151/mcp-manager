//! Shared helpers for the mcpm integration tests.
//!
//! Everything is black-box against the documented contract: the `mcpm`
//! binary, `~/.mcpm/servers.yaml` configuration, `~/.mcpm/state.json` state,
//! and the CLI behaviour of `ls`/`up`/`down`/`logs`.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

/// An isolated fake `$HOME` so tests never touch the real `~/.mcpm`.
///
/// On drop, any process recorded in `state.json` is SIGKILLed — the Rust
/// counterpart of the Python suite's autouse cleanup fixture.
pub struct TestHome {
    dir: TempDir,
}

impl TestHome {
    pub fn new() -> Self {
        Self {
            dir: TempDir::new().expect("create temp home"),
        }
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    /// A `mcpm` command bound to this fake home.
    pub fn cmd(&self) -> Command {
        let mut cmd = Command::cargo_bin("mcpm").expect("mcpm binary");
        cmd.env("HOME", self.dir.path());
        cmd
    }

    /// Write `~/.mcpm/servers.yaml` from a raw YAML string.
    pub fn write_config(&self, raw: &str) {
        let path = self.config_path();
        std::fs::create_dir_all(path.parent().expect("config has a parent")).unwrap();
        std::fs::write(path, raw).unwrap();
    }

    pub fn config_path(&self) -> PathBuf {
        self.dir.path().join(".mcpm").join("servers.yaml")
    }

    pub fn state_path(&self) -> PathBuf {
        self.dir.path().join(".mcpm").join("state.json")
    }

    pub fn log_path(&self, name: &str) -> PathBuf {
        self.dir
            .path()
            .join(".mcpm")
            .join("logs")
            .join(format!("{name}.log"))
    }

    /// Parse `~/.mcpm/state.json`; panics when absent or invalid (tests call
    /// this only after something has written state).
    pub fn read_state(&self) -> Value {
        let text =
            std::fs::read_to_string(self.state_path()).expect("state.json exists");
        serde_json::from_str(&text).expect("state.json is valid JSON")
    }
}

impl Drop for TestHome {
    fn drop(&mut self) {
        let Ok(text) = std::fs::read_to_string(self.state_path()) else {
            return;
        };
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) else {
            return;
        };
        for entry in map.values() {
            if let Some(pid) = entry.get("pid").and_then(Value::as_i64) {
                // SAFETY: kill() only signals recorded pids; errors ignored.
                unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
            }
        }
    }
}

/// Write `~/.mcpm/state.json` with the given JSON value.
pub fn write_state(home: &TestHome, value: &Value) {
    let path = home.state_path();
    std::fs::create_dir_all(path.parent().expect("state has a parent")).unwrap();
    std::fs::write(path, serde_json::to_string(value).unwrap()).unwrap();
}

/// stdout+stderr of a finished command, for substring assertions.
pub fn output_text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// The command failed (non-zero) with a clear, traceback-free message that
/// mentions at least one of `needles` (case-insensitive).
pub fn assert_clean_failure(output: &Output, needles: &[&str]) {
    let text = output_text(output);
    assert!(
        !output.status.success(),
        "expected failure, got exit {ok}\n{text}",
        ok = output.status.success()
    );
    assert!(!text.contains("Traceback"), "unhandled traceback:\n{text}");
    assert!(!text.contains("panicked"), "unhandled panic:\n{text}");
    let lowered = text.to_lowercase();
    assert!(
        needles
            .iter()
            .any(|needle| lowered.contains(&needle.to_lowercase())),
        "none of {needles:?} mentioned in output:\n{text}"
    );
}

/// A pid that is (for practical purposes) guaranteed dead: spawn `true`,
/// reap it, and the pid no longer refers to a live process.
pub fn dead_pid() -> i32 {
    let mut child = std::process::Command::new("/usr/bin/true")
        .spawn()
        .expect("spawn /usr/bin/true");
    let pid = child.id() as i32;
    child.wait().expect("reap /usr/bin/true");
    pid
}

/// True while `pid` refers to a process this machine can signal.
pub fn pid_alive(pid: i32) -> bool {
    // SAFETY: kill() with signal 0 only probes for existence.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// Wait until the process is gone (or unreachable), or fail after 10s.
pub fn wait_dead(pid: i32) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        // SAFETY: kill() with signal 0 only probes for existence.
        let rc = unsafe { libc::kill(pid, 0) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::EPERM) {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("process {pid} still alive after 10s");
}

/// Poll `~/.mcpm/logs/<name>.log` until it contains `needle`; return its text.
pub fn wait_for_log(home: &TestHome, name: &str, needle: &str) -> String {
    let path = home.log_path(name);
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if path.exists() {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            if text.contains(needle) {
                return text;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("log {} never contained {needle:?}", path.display());
}

/// A transport-http config entry (indented for `servers:`) whose command is
/// safe to spawn and kill.
pub fn http_server_yaml(name: &str) -> String {
    format!(
        "  {name}:\n    command: sleep\n    args: [\"300\"]\n    transport: http\n    url: http://127.0.0.1:9/mcp\n"
    )
}
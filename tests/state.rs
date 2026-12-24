//! State-specific edge cases: corruption recovery, per-server removal, and
//! entry shape beyond the happy path.
//!
//! Ported from the Python suite's `test_state.py`.

mod common;

use common::{TestHome, dead_pid, http_server_yaml, output_text, wait_dead, write_state};

fn mcpm(home: &TestHome, args: &[&str]) -> std::process::Output {
    home.cmd().args(args).output().expect("run mcpm")
}

fn two_server_config(home: &TestHome) {
    home.write_config(&format!(
        "servers:\n{}{}",
        http_server_yaml("alpha"),
        http_server_yaml("beta"),
    ));
}

#[test]
fn down_removes_only_the_named_server_from_state() {
    let home = TestHome::new();
    two_server_config(&home);
    assert!(mcpm(&home, &["up", "--all"]).status.success());

    let state = home.read_state();
    let alpha_pid = state["alpha"]["pid"].as_i64().expect("alpha pid") as i32;
    let beta_pid = state["beta"]["pid"].as_i64().expect("beta pid") as i32;

    let output = mcpm(&home, &["down", "alpha"]);
    assert!(output.status.success(), "{}", output_text(&output));

    let state = home.read_state();
    assert!(state.get("alpha").is_none());
    assert!(
        state.get("beta").is_some(),
        "down <name> must leave other servers' state intact"
    );
    assert_eq!(
        state["beta"]["pid"].as_i64(),
        Some(beta_pid as i64),
        "beta must not have been restarted"
    );
    assert!(common::pid_alive(beta_pid), "beta must still be alive");
    wait_dead(alpha_pid);
}

#[test]
fn up_replaces_a_stale_state_entry() {
    // State naming a server that is no longer running must not block `up`.
    let home = TestHome::new();
    home.write_config(&format!("servers:\n{}", http_server_yaml("alpha")));
    // Simulate leftover state pointing at a dead process.
    let ghost = dead_pid();
    write_state(
        &home,
        &serde_json::json!({
            "alpha": {
                "pid": ghost,
                "started_at": "2020-01-01T00:00:00",
                "log_path": home.log_path("alpha").display().to_string(),
            }
        }),
    );

    let output = mcpm(&home, &["up", "alpha"]);
    assert!(output.status.success(), "{}", output_text(&output));
    let pid = home.read_state()["alpha"]["pid"].as_i64().expect("pid");
    assert_ne!(
        pid, ghost as i64,
        "up must replace the stale entry with a live pid"
    );
    assert!(common::pid_alive(pid as i32));
}

#[test]
fn corrupted_state_json_does_not_crash_ls() {
    // A hand-edited/garbage state.json must produce a clean failure or be
    // ignored — never a traceback.
    let home = TestHome::new();
    home.write_config(&format!("servers:\n{}", http_server_yaml("alpha")));
    std::fs::create_dir_all(home.path().join(".mcpm")).unwrap();
    std::fs::write(home.state_path(), "{ this is not json").unwrap();

    let output = mcpm(&home, &["ls"]);
    let text = output_text(&output);
    assert!(!text.contains("Traceback"), "unhandled traceback:\n{text}");
    assert!(
        output
            .status
            .code()
            .is_some_and(|code| (0..=2).contains(&code)),
        "unexpected exit code: {text}"
    );
}

#[test]
fn state_entry_log_path_is_expanded() {
    // log_path in state must be an absolute, existing path under the home.
    let home = TestHome::new();
    home.write_config(&format!("servers:\n{}", http_server_yaml("alpha")));
    let output = mcpm(&home, &["up", "alpha"]);
    assert!(output.status.success(), "{}", output_text(&output));

    let log_path = home.read_state()["alpha"]["log_path"]
        .as_str()
        .expect("log_path")
        .to_string();
    let path = std::path::Path::new(&log_path);
    assert!(path.is_absolute(), "log_path not expanded: {log_path}");
    assert!(path.is_file(), "log file missing at {log_path}");
    assert!(log_path.contains(&home.path().display().to_string()));
}

#[test]
fn missing_servers_key_is_handled() {
    // servers.yaml without a top-level `servers:` key must not crash.
    let home = TestHome::new();
    home.write_config("unrelated_key: 42\n");
    let output = mcpm(&home, &["ls"]);
    let text = output_text(&output);
    assert!(!text.contains("Traceback"), "unhandled traceback:\n{text}");
    assert!(
        output
            .status
            .code()
            .is_some_and(|code| (0..=2).contains(&code)),
        "unexpected exit code: {text}"
    );
}

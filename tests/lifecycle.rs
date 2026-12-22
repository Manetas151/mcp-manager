//! `ls`, `up`, `down` lifecycle: state, PIDs, logs directory, --all, errors.
//!
//! Ported from the Python suite's `test_lifecycle.py`. Deviations: the
//! `["tools", UNKNOWN_NAME]` parameter case of the unknown-name test is
//! covered in tests/tools.rs (`tools` is fully implemented); the tree test
//! uses `python3` (like the original) instead of a generated parent script.

mod common;

use common::{
    TestHome, assert_clean_failure, dead_pid, http_server_yaml, output_text, wait_dead,
    wait_for_log, write_state,
};

const UNKNOWN_NAME: &str = "no-such-server";

fn mcpm(home: &TestHome, args: &[&str]) -> std::process::Output {
    home.cmd().args(args).output().expect("run mcpm")
}

fn state_pid(home: &TestHome, name: &str) -> i64 {
    home.read_state()[name]["pid"]
        .as_i64()
        .expect("pid in state")
}

/// Two healthy http servers (sleep 300): safe to spawn and kill.
fn two_server_config(home: &TestHome) {
    home.write_config(&format!(
        "servers:\n{}{}",
        http_server_yaml("alpha"),
        http_server_yaml("beta"),
    ));
}

#[test]
fn ls_lists_all_servers_as_stopped() {
    let home = TestHome::new();
    two_server_config(&home);
    let output = mcpm(&home, &["ls"]);
    let text = output_text(&output).to_lowercase();
    assert!(output.status.success(), "{text}");
    assert!(text.contains("alpha") && text.contains("beta"), "{text}");
    assert!(text.contains("stopped"), "{text}");
    // No state file, or an empty one.
    assert!(
        !home.state_path().exists()
            || home
                .read_state()
                .as_object()
                .is_some_and(|map| map.is_empty())
    );
}

#[test]
fn ls_shows_running_status_and_pid() {
    let home = TestHome::new();
    home.write_config(&format!("servers:\n{}", http_server_yaml("alpha")));
    let up = mcpm(&home, &["up", "alpha"]);
    assert!(up.status.success(), "{}", output_text(&up));
    let pid = state_pid(&home, "alpha");
    let output = mcpm(&home, &["ls"]);
    let text = output_text(&output).to_lowercase();
    assert!(output.status.success(), "{text}");
    assert!(text.contains("alpha"), "{text}");
    assert!(text.contains("running"), "{text}");
    assert!(text.contains(&pid.to_string()), "{text}");
}

#[test]
fn up_starts_process_saves_state_and_creates_log() {
    let home = TestHome::new();
    home.write_config(&format!("servers:\n{}", http_server_yaml("alpha")));
    let output = mcpm(&home, &["up", "alpha"]);
    assert!(output.status.success(), "{}", output_text(&output));

    let state = home.read_state();
    let entry = &state["alpha"];
    let obj = entry.as_object().expect("state entry is an object");
    for key in ["pid", "started_at", "log_path"] {
        assert!(obj.contains_key(key), "state entry missing {key}: {entry}");
    }
    let pid = entry["pid"].as_i64().expect("pid");
    assert!(common::pid_alive(pid as i32), "process {pid} must be alive");

    let log_dir = home.path().join(".mcpm").join("logs");
    assert!(log_dir.is_dir(), "~/.mcpm/logs must be created");
    let log_path = log_dir.join("alpha.log");
    assert!(
        log_path.is_file(),
        "expected log file at {}",
        log_path.display()
    );
    assert_eq!(
        std::path::Path::new(entry["log_path"].as_str().expect("log_path")),
        log_path,
        "log_path should be ~/.mcpm/logs/<name>.log with ~ expanded"
    );
    assert!(
        entry["log_path"]
            .as_str()
            .expect("log_path")
            .starts_with('/')
    );
}

#[test]
fn up_fails_when_the_server_crashes_immediately() {
    // A server whose command dies non-zero within the settle window (like a
    // missing required runtime parameter) must fail `up` clearly: non-zero
    // exit, no bogus running state, and the log tail in the message.
    let home = TestHome::new();
    home.write_config(
        "servers:\n  crashy:\n    command: sh\n    args: [\"-c\", \"echo 'Error: missing required argument' >&2; exit 2\"]\n    transport: http\n    url: http://127.0.0.1:9/mcp\n",
    );
    let output = mcpm(&home, &["up", "crashy"]);
    let text = output_text(&output);
    assert!(
        !output.status.success(),
        "`up` must fail for a server that exits non-zero immediately:\n{text}"
    );
    assert!(
        text.contains("crashy"),
        "message must name the server:\n{text}"
    );
    assert!(
        text.contains("exit code 2"),
        "message must report the exact exit status:\n{text}"
    );
    assert!(
        text.contains("missing required argument"),
        "message must quote the log tail:\n{text}"
    );
    assert!(
        home.read_state().get("crashy").is_none(),
        "a crashed server must not be recorded as running: {:?}",
        home.read_state()
    );
    // `ls` must show it stopped, not running.
    let ls = mcpm(&home, &["ls"]);
    let ls_text = output_text(&ls).to_lowercase();
    assert!(ls.status.success(), "{}", output_text(&ls));
    assert!(ls_text.contains("crashy"), "{ls_text}");
    assert!(ls_text.contains("stopped"), "{ls_text}");
    // The log file exists and holds the server's own error text.
    let log = std::fs::read_to_string(home.log_path("crashy")).expect("log file exists");
    assert!(log.contains("missing required argument"), "{log}");
}

#[test]
fn up_fails_when_the_server_is_killed_by_a_signal() {
    // Signal death within the settle window is a failure too, reported with
    // the killing signal.
    let home = TestHome::new();
    home.write_config(
        "servers:\n  suicidal:\n    command: sh\n    args: [\"-c\", \"kill -9 $$\"]\n    transport: http\n    url: http://127.0.0.1:9/mcp\n",
    );
    let output = mcpm(&home, &["up", "suicidal"]);
    let text = output_text(&output);
    assert!(
        !output.status.success(),
        "`up` must fail for a server killed by a signal:\n{text}"
    );
    assert!(
        text.contains("suicidal") && text.contains("killed by signal 9"),
        "message must name the server and the signal:\n{text}"
    );
    assert!(
        home.read_state().get("suicidal").is_none(),
        "a killed server must not be recorded as running: {:?}",
        home.read_state()
    );
}

#[test]
fn up_succeeds_for_a_one_shot_command() {
    // One-shot commands (exit 0 within the settle window) are explicitly
    // supported: `up` must still succeed.
    let home = TestHome::new();
    home.write_config(
        "servers:\n  oneshot:\n    command: sh\n    args: [\"-c\", \"exit 0\"]\n    transport: http\n    url: http://127.0.0.1:9/mcp\n",
    );
    let output = mcpm(&home, &["up", "oneshot"]);
    let text = output_text(&output);
    assert!(
        output.status.success(),
        "`up` must succeed for a one-shot command:\n{text}"
    );
    assert!(text.contains("Started oneshot"), "{text}");
}

#[test]
fn up_is_idempotent_when_already_running() {
    let home = TestHome::new();
    home.write_config(&format!("servers:\n{}", http_server_yaml("alpha")));
    let first = mcpm(&home, &["up", "alpha"]);
    assert!(first.status.success(), "{}", output_text(&first));
    let pid_before = state_pid(&home, "alpha");

    let second = mcpm(&home, &["up", "alpha"]);
    let text = output_text(&second);
    assert!(second.status.success(), "{text}");
    assert_eq!(
        state_pid(&home, "alpha"),
        pid_before,
        "second `up` must not restart a running server"
    );
}

#[test]
fn up_all_starts_every_server() {
    let home = TestHome::new();
    two_server_config(&home);
    let output = mcpm(&home, &["up", "--all"]);
    assert!(output.status.success(), "{}", output_text(&output));
    let state = home.read_state();
    let obj = state.as_object().expect("state is an object");
    assert!(
        obj.contains_key("alpha") && obj.contains_key("beta"),
        "{state}"
    );
    for entry in obj.values() {
        let pid = entry["pid"].as_i64().expect("pid") as i32;
        assert!(common::pid_alive(pid), "process {pid} must be alive");
    }
}

#[test]
fn down_terminates_process_and_removes_state() {
    let home = TestHome::new();
    home.write_config(&format!("servers:\n{}", http_server_yaml("alpha")));
    let up = mcpm(&home, &["up", "alpha"]);
    assert!(up.status.success(), "{}", output_text(&up));
    let pid = state_pid(&home, "alpha") as i32;

    let output = mcpm(&home, &["down", "alpha"]);
    assert!(output.status.success(), "{}", output_text(&output));
    wait_dead(pid);
    assert!(
        home.read_state().get("alpha").is_none(),
        "down must remove the state entry"
    );
}

#[test]
fn down_escalates_to_sigkill_after_grace_period() {
    // SIGTERM is ignored by the target, so down must SIGKILL after ~5s.
    let home = TestHome::new();
    home.write_config(
        "servers:\n  stubborn:\n    command: python3\n    args:\n      - -c\n      - \"import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(120)\"\n    transport: http\n    url: http://127.0.0.1:9/mcp\n",
    );
    let up = mcpm(&home, &["up", "stubborn"]);
    assert!(up.status.success(), "{}", output_text(&up));
    let pid = state_pid(&home, "stubborn") as i32;

    let start = std::time::Instant::now();
    let output = mcpm(&home, &["down", "stubborn"]);
    let elapsed = start.elapsed();

    assert!(output.status.success(), "{}", output_text(&output));
    wait_dead(pid);
    assert!(home.read_state().get("stubborn").is_none());
    assert!(
        elapsed >= std::time::Duration::from_secs(4),
        "down returned after {:.1}s; SIGKILL should only follow a ~5s grace \
         period when SIGTERM is ignored",
        elapsed.as_secs_f64()
    );
    assert!(
        elapsed < std::time::Duration::from_secs(60),
        "down took unreasonably long: {:.1}s",
        elapsed.as_secs_f64()
    );
}

#[test]
fn down_all_terminates_every_server() {
    let home = TestHome::new();
    two_server_config(&home);
    let up = mcpm(&home, &["up", "--all"]);
    assert!(up.status.success(), "{}", output_text(&up));
    let state = home.read_state();
    let obj = state.as_object().expect("state is an object");
    let pids: Vec<i32> = obj
        .values()
        .map(|entry| entry["pid"].as_i64().expect("pid") as i32)
        .collect();
    assert_eq!(pids.len(), 2);

    let output = mcpm(&home, &["down", "--all"]);
    assert!(output.status.success(), "{}", output_text(&output));
    for pid in pids {
        wait_dead(pid);
    }
    let state = home.read_state();
    assert!(
        state.get("alpha").is_none() && state.get("beta").is_none(),
        "{state}"
    );
}

#[test]
fn ls_cleans_stale_state_entries() {
    let home = TestHome::new();
    home.write_config(&format!("servers:\n{}", http_server_yaml("alpha")));
    let ghost = dead_pid();
    write_state(
        &home,
        &serde_json::json!({
            "ghost": {
                "pid": ghost,
                "started_at": "2026-01-01T00:00:00",
                "log_path": home.log_path("ghost").display().to_string(),
            }
        }),
    );
    let output = mcpm(&home, &["ls"]);
    let text = output_text(&output);
    assert!(output.status.success(), "{text}");
    assert!(
        !text.to_lowercase().contains("ghost"),
        "stale entry must not be listed as running"
    );
    assert!(
        home.read_state().get("ghost").is_none(),
        "ls must clean stale state entries"
    );
}

#[test]
fn up_on_stdio_warns_about_http_bridge() {
    let home = TestHome::new();
    home.write_config(
        "servers:\n  stdio-svc:\n    command: sleep\n    args: [\"15\"]\n    transport: stdio\n",
    );
    let output = mcpm(&home, &["up", "stdio-svc"]);
    let text = output_text(&output).to_lowercase();
    assert!(output.status.success(), "{text}");
    assert!(text.contains("stdio"), "expected a stdio warning:\n{text}");
    assert!(
        text.contains("mcp-proxy") || text.contains("supergateway"),
        "warning should suggest an http bridge such as mcp-proxy or supergateway:\n{text}"
    );
}

#[test]
fn up_requires_a_name_or_all_flag() {
    let home = TestHome::new();
    home.write_config(&format!("servers:\n{}", http_server_yaml("alpha")));
    let output = mcpm(&home, &["up"]);
    let text = output_text(&output);
    assert!(
        !output.status.success(),
        "`up` with neither name nor --all succeeded:\n{text}"
    );
    assert!(!text.contains("Traceback"));
}

#[test]
fn unknown_server_name_is_a_clear_error() {
    // The Python suite also parametrizes over `tools`; `tools` is fully
    // implemented and its unknown-name case lives in tests/tools.rs.
    for args in [
        vec!["up", UNKNOWN_NAME],
        vec!["down", UNKNOWN_NAME],
        vec!["logs", UNKNOWN_NAME],
    ] {
        let home = TestHome::new();
        home.write_config(&format!("servers:\n{}", http_server_yaml("alpha")));
        let output = mcpm(&home, &args);
        assert_clean_failure(&output, &[UNKNOWN_NAME, "unknown", "not found"]);
    }
}

#[test]
fn ls_shows_transport_per_server() {
    let home = TestHome::new();
    home.write_config(&format!(
        "servers:\n  stdio-one:\n    command: sleep\n    args: [\"300\"]\n    transport: stdio\n{}",
        http_server_yaml("http-one"),
    ));

    let output = mcpm(&home, &["ls"]);
    let text = output_text(&output).to_lowercase();
    assert!(output.status.success(), "{text}");
    assert!(
        text.contains("stdio") && text.contains("http"),
        "ls table should show each server's transport:\n{text}"
    );
}

#[test]
fn up_detaches_the_process_into_a_new_session() {
    // Task: `up` starts the process detached (new session).
    let home = TestHome::new();
    home.write_config(&format!("servers:\n{}", http_server_yaml("alpha")));
    let output = mcpm(&home, &["up", "alpha"]);
    assert!(output.status.success(), "{}", output_text(&output));
    let pid = state_pid(&home, "alpha");
    // SAFETY: getsid() only reads the session id of an existing process.
    let sid = unsafe { libc::getsid(pid as libc::pid_t) };
    assert_eq!(
        sid, pid as libc::pid_t,
        "up must start the process in its own session (session leader)"
    );
}

#[test]
fn down_terminates_the_whole_process_tree() {
    // Task: `down` terminates the process *tree*, not just the pid.
    let home = TestHome::new();
    home.write_config(
        "servers:\n  tree:\n    command: python3\n    args:\n      - -c\n      - \"import subprocess, sys, time; child = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(120)']); print('CHILD=' + str(child.pid), flush=True); time.sleep(120)\"\n    transport: http\n    url: http://127.0.0.1:9/mcp\n",
    );
    let up = mcpm(&home, &["up", "tree"]);
    assert!(up.status.success(), "{}", output_text(&up));

    let log_text = wait_for_log(&home, "tree", "CHILD=");
    let child_line = log_text
        .lines()
        .find(|line| line.starts_with("CHILD="))
        .expect("CHILD= line in log");
    let child_pid: i32 = child_line
        .split('=')
        .nth(1)
        .and_then(|pid| pid.trim().parse().ok())
        .expect("child pid");

    // Avoid leaking the child if an assertion below fails.
    let _guard = ChildGuard(child_pid);

    let down = mcpm(&home, &["down", "tree"]);
    assert!(down.status.success(), "{}", output_text(&down));
    wait_dead(child_pid); // the child must die with the tree
    assert!(home.read_state().get("tree").is_none());
}

/// SIGKILLs a leaked child pid when the test ends (mirrors the Python
/// suite's `finally: os.kill(child_pid, SIGKILL)`).
struct ChildGuard(i32);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        // SAFETY: kill() only signals the recorded pid; errors ignored.
        unsafe { libc::kill(self.0, libc::SIGKILL) };
    }
}

#[test]
fn down_on_a_configured_but_stopped_server_is_clean() {
    let home = TestHome::new();
    home.write_config(&format!("servers:\n{}", http_server_yaml("alpha")));
    let output = mcpm(&home, &["down", "alpha"]);
    let text = output_text(&output);
    assert!(!text.contains("Traceback"), "unhandled traceback:\n{text}");
    assert!(
        output
            .status
            .code()
            .is_some_and(|code| (0..=1).contains(&code)),
        "unexpected exit code {text}"
    );
}

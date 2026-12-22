//! `logs`: last 50 lines of the server log.
//!
//! Ported from the Python suite's `test_logs.py`.

mod common;

use common::{TestHome, http_server_yaml, output_text, wait_for_log};

fn mcpm(home: &TestHome, args: &[&str]) -> std::process::Output {
    home.cmd().args(args).output().expect("run mcpm")
}

fn alpha_config() -> String {
    format!("servers:\n{}", http_server_yaml("alpha"))
}

#[test]
fn logs_shows_only_the_last_50_lines() {
    let home = TestHome::new();
    home.write_config(&alpha_config());
    let up = mcpm(&home, &["up", "alpha"]);
    assert!(up.status.success(), "{}", output_text(&up));

    let lines: Vec<String> = (0..120).map(|i| format!("line-{i:03}")).collect();
    std::fs::write(home.log_path("alpha"), lines.join("\n") + "\n").unwrap();

    let output = mcpm(&home, &["logs", "alpha"]);
    let text = output_text(&output);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("line-119"), "newest line must be shown");
    assert!(
        text.contains("line-070"),
        "line 71 of 120 is the first of the last 50"
    );
    assert!(!text.contains("line-069"), "older lines must be cut off");
}

#[test]
fn logs_of_short_log_shows_everything() {
    let home = TestHome::new();
    home.write_config(&alpha_config());
    let up = mcpm(&home, &["up", "alpha"]);
    assert!(up.status.success(), "{}", output_text(&up));

    std::fs::write(home.log_path("alpha"), "only\nlines\n").unwrap();

    let output = mcpm(&home, &["logs", "alpha"]);
    let text = output_text(&output);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("only") && text.contains("lines"), "{text}");
}

#[test]
fn logs_splits_crlf_lines_like_python_splitlines() {
    // Python splitlines() treats CRLF as a single line break: a CRLF log
    // must not produce stray empty lines.
    let home = TestHome::new();
    home.write_config(&alpha_config());
    let up = mcpm(&home, &["up", "alpha"]);
    assert!(up.status.success(), "{}", output_text(&up));

    std::fs::write(home.log_path("alpha"), "one\r\ntwo\r\nthree\r\n").unwrap();

    let output = mcpm(&home, &["logs", "alpha"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{}", output_text(&output));
    assert!(
        !stdout.contains('\r'),
        "CRLF must split into clean lines, got {stdout:?}"
    );
    assert_eq!(stdout, "one\ntwo\nthree\n", "unexpected log output");
}

#[test]
fn logs_reads_the_live_log_of_a_running_server() {
    // `logs` must surface what the running process actually writes.
    let home = TestHome::new();
    home.write_config(
        "servers:\n  alpha:\n    command: python3\n    args:\n      - -c\n      - \"import time; print('HELLO-LOGS', flush=True); time.sleep(60)\"\n    transport: http\n    url: http://127.0.0.1:9/mcp\n",
    );
    let up = mcpm(&home, &["up", "alpha"]);
    assert!(up.status.success(), "{}", output_text(&up));

    wait_for_log(&home, "alpha", "HELLO-LOGS");

    let output = mcpm(&home, &["logs", "alpha"]);
    let text = output_text(&output);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("HELLO-LOGS"), "`logs` did not show the live log:\n{text}");
}
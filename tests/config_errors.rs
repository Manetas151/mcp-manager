//! Clear errors for bad configuration: parse failures, missing fields.
//!
//! Ported from the Python suite's `test_config_errors.py`. Every malformed
//! config must fail with a clear, actionable message — never a traceback or
//! an unhandled exception. The needles are the behavioural contract: the
//! exact wording may evolve, these substrings may not disappear.

mod common;

use common::{TestHome, assert_clean_failure, output_text, wait_for_log};

fn mcpm(home: &TestHome, args: &[&str]) -> std::process::Output {
    home.cmd().args(args).output().expect("run mcpm")
}

/// A clean failure: non-zero exit, no traceback/panic, and at least one of
/// the case-insensitive needles in the output.
fn expect_clean_failure(home: &TestHome, args: &[&str], needles: &[&str]) {
    let output = mcpm(home, args);
    assert_clean_failure(&output, needles);
}

#[test]
fn malformed_yaml_produces_a_clear_error() {
    let home = TestHome::new();
    home.write_config("servers: [unclosed\n");
    expect_clean_failure(&home, &["ls"], &["yaml", "parse", "config", "invalid", "error"]);
    // The message names the config path.
    assert!(output_text(&mcpm(&home, &["ls"])).contains(".mcpm/servers.yaml"));
}

#[test]
fn yaml_that_is_not_a_mapping_produces_a_clear_error() {
    let home = TestHome::new();
    home.write_config("- just\n- a\n- list\n");
    expect_clean_failure(&home, &["ls"], &["yaml", "parse", "config", "invalid", "schema", "error"]);
}

#[test]
fn server_missing_command_is_a_clear_error() {
    let home = TestHome::new();
    home.write_config(
        "servers:\n  alpha:\n    args: [x]\n    transport: http\n    url: http://127.0.0.1:9/mcp\n",
    );
    expect_clean_failure(&home, &["up", "alpha"], &["command"]);
}

#[test]
fn stdio_server_missing_command_is_a_clear_error() {
    // The `tools`-routed variant of this check lives in tests/tools.rs.
    let home = TestHome::new();
    home.write_config("servers:\n  alpha:\n    args: [x]\n    transport: stdio\n");
    expect_clean_failure(&home, &["up", "alpha"], &["command"]);
}

#[test]
fn invalid_transport_value_is_a_clear_error() {
    let home = TestHome::new();
    home.write_config(
        "servers:\n  alpha:\n    command: sleep\n    args: [\"300\"]\n    transport: carrier-pigeon\n",
    );
    expect_clean_failure(&home, &["up", "alpha"], &["transport"]);
}

#[test]
fn http_transport_without_url_is_a_clear_error() {
    // The `tools`-routed variant of this check lives in tests/tools.rs.
    let home = TestHome::new();
    home.write_config("servers:\n  alpha:\n    command: sleep\n    args: [\"300\"]\n    transport: http\n");
    expect_clean_failure(&home, &["up", "alpha"], &["url"]);
}

#[test]
fn server_entry_that_is_not_a_mapping_is_a_clear_error() {
    let home = TestHome::new();
    home.write_config("servers:\n  alpha: just-a-string\n");
    expect_clean_failure(&home, &["ls"], &["alpha", "command"]);
}

#[test]
fn args_that_is_not_a_list_is_a_clear_error() {
    let home = TestHome::new();
    home.write_config(
        "servers:\n  alpha:\n    command: sleep\n    args: \"300\"\n    transport: http\n    url: http://127.0.0.1:9/mcp\n",
    );
    expect_clean_failure(&home, &["up", "alpha"], &["args"]);
}

#[test]
fn missing_config_file_does_not_crash() {
    // No servers.yaml at all: no traceback, and a sane exit code.
    let home = TestHome::new();
    let output = mcpm(&home, &["ls"]);
    let text = output_text(&output);
    assert!(!text.contains("Traceback"), "unhandled traceback:\n{text}");
    assert!(
        output.status.code().is_some_and(|code| (0..=2).contains(&code)),
        "unexpected exit code: {text}"
    );
}

#[test]
fn empty_config_lists_nothing_but_succeeds() {
    let home = TestHome::new();
    home.write_config("servers: {}\n");
    let output = mcpm(&home, &["ls"]);
    assert!(output.status.success(), "{}", output_text(&output));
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
        output.status.code().is_some_and(|code| (0..=2).contains(&code)),
        "unexpected exit code: {text}"
    );
}

#[test]
fn non_string_server_key_is_coerced_not_rejected() {
    // Python accepts any hashable key under `servers:`; a non-string key is
    // coerced to its Python-str-like text instead of aborting the load.
    let home = TestHome::new();
    home.write_config(
        "servers:\n  alpha:\n    command: sleep\n    args: [\"300\"]\n    transport: http\n    url: http://127.0.0.1:9/mcp\n  2:\n    command: sleep\n    args: [\"300\"]\n    transport: http\n    url: http://127.0.0.1:9/mcp\n",
    );
    // The int key `2` is reachable as the server named "2": `logs` finds it
    // (and reports the missing log) instead of failing with unknown-name.
    let output = mcpm(&home, &["logs", "2"]);
    let text = output_text(&output);
    assert!(output.status.success(), "config load must not abort:\n{text}");
    assert!(
        text.contains("No log file for '2'"),
        "server '2' must be reachable:\n{text}"
    );
}

#[test]
fn container_values_in_args_are_coerced_python_style() {
    // Python's str() renders lists/dicts Python-style ("[1, 2]", "{'a': 1}");
    // the spawned process must receive exactly that text.
    let home = TestHome::new();
    home.write_config(
        "servers:\n  alpha:\n    command: python3\n    args:\n      - -c\n      - \"import sys, time; print('ARGS:', ' '.join(sys.argv[1:]), flush=True); time.sleep(3)\"\n      - 42\n      - [1, 2]\n      - {a: 1}\n",
    );
    let up = mcpm(&home, &["up", "alpha"]);
    assert!(up.status.success(), "{}", output_text(&up));
    let log = wait_for_log(&home, "alpha", "ARGS:");
    assert!(
        log.contains("[1, 2]"),
        "list arg must be Python-style:\n{log}"
    );
    assert!(
        log.contains("{'a': 1}"),
        "mapping arg must be Python-style:\n{log}"
    );
}
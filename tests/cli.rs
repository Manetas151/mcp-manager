//! CLI surface: help and unknown-command handling.
//! Ported from the Python suite's `test_cli.py`.

mod common;

use common::{TestHome, output_text};

#[test]
fn help_lists_every_documented_command() {
    let home = TestHome::new();
    let output = home.cmd().arg("--help").output().expect("run mcpm --help");
    let text = output_text(&output).to_lowercase();
    assert!(output.status.success(), "{text}");
    for command in ["ls", "up", "down", "tools", "logs", "add", "edit"] {
        assert!(text.contains(command), "`{command}` missing from help output:\n{text}");
    }
}

#[test]
fn bare_mcpm_prints_help_and_exits_zero() {
    // Python parity: the typer app is built with `no_args_is_help=True`, so
    // a bare `mcpm` prints help to stdout and exits 0 (no usage error).
    let home = TestHome::new();
    let output = home.cmd().output().expect("run mcpm");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "bare mcpm must exit 0:\n{}",
        output_text(&output)
    );
    for command in ["ls", "up", "down", "tools", "logs", "add", "edit"] {
        assert!(
            stdout.contains(command),
            "`{command}` missing from bare-mcpm help:\n{stdout}"
        );
    }
}

#[test]
fn unknown_command_is_rejected() {
    let home = TestHome::new();
    let output = home
        .cmd()
        .arg("definitely-not-a-command")
        .output()
        .expect("run mcpm");
    assert!(!output.status.success());
    assert!(!output_text(&output).contains("Traceback"));
}
//! `tools`: listing tools over stdio (the happy path) and the http failure
//! paths (connection refusal, and a stub server proving the configured URL
//! is actually dialed), plus the config-error cases Python routes through
//! `tools`.
//!
//! Ported from the Python suite's `test_tools.py` and the `tools`-routed
//! cases of `test_config_errors.py`. As in Python, the http happy path is
//! deliberately not exercised: a stub answering 405 proves the dial without
//! depending on a version-stable MCP-over-http client exchange.
mod common;

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{TestHome, assert_clean_failure, output_text};

fn mcpm(home: &TestHome, args: &[&str]) -> std::process::Output {
    home.cmd().args(args).output().expect("run mcpm")
}

/// The built `mcpm_test_server` binary, as the command for a stdio config.
fn test_server_path() -> String {
    assert_cmd::cargo::cargo_bin("mcpm_test_server")
        .display()
        .to_string()
}

#[test]
fn tools_lists_tools_for_a_stdio_server() {
    let home = TestHome::new();
    home.write_config(&format!(
        "servers:\n  demo:\n    command: \"{}\"\n    transport: stdio\n",
        test_server_path()
    ));
    let output = mcpm(&home, &["tools", "demo"]);
    let text = output_text(&output);
    assert!(
        output.status.success(),
        "expected exit 0, got {ok}\n{text}",
        ok = output.status.success()
    );
    for needle in ["echo", "add", "Echoes input", "Adds numbers"] {
        assert!(text.contains(needle), "missing {needle:?}:\n{text}");
    }
}

#[test]
fn tools_http_connection_refusal_is_a_clear_error() {
    let home = TestHome::new();
    home.write_config(
        "servers:\n  remote:\n    command: sleep\n    args: [\"300\"]\n    transport: http\n    url: http://127.0.0.1:9/mcp\n",
    );
    let output = mcpm(&home, &["tools", "remote"]);
    assert_clean_failure(&output, &["connect", "refus", "fail", "unreachable", "error"]);
}

#[test]
fn tools_stdio_spawn_failure_is_a_clear_error() {
    let home = TestHome::new();
    home.write_config(
        "servers:\n  broken:\n    command: definitely-not-a-command\n    args: []\n    transport: stdio\n",
    );
    let output = mcpm(&home, &["tools", "broken"]);
    let text = output_text(&output);
    assert_clean_failure(&output, &["definitely-not-a-command", "fail", "error", "not found"]);
    // The message names the command that could not be started.
    assert!(
        text.contains("definitely-not-a-command"),
        "command name missing:\n{text}"
    );
}

/// A tiny stub HTTP server: answers 405 to every request and records the
/// request paths it saw. Proves `tools` dials the configured URL even
/// though the exchange cannot succeed (no MCP-over-http happy path needed).
struct StubHttpServer {
    port: u16,
    paths: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl StubHttpServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub server");
        let port = listener.local_addr().expect("stub port").port();
        listener
            .set_nonblocking(true)
            .expect("stub listener nonblocking");
        let paths = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            // The loop works on its own clones; the server keeps the
            // originals so it can inspect the recorded paths and stop it.
            let (loop_paths, loop_stop) = (paths.clone(), stop.clone());
            std::thread::spawn(move || {
                while !loop_stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let mut buf = [0u8; 4096];
                            let read = stream.read(&mut buf).unwrap_or(0);
                            let head = String::from_utf8_lossy(&buf[..read]);
                            if let Some(path) = head
                                .lines()
                                .next()
                                .and_then(|line| line.split_whitespace().nth(1))
                            {
                                loop_paths
                                    .lock()
                                    .expect("stub paths")
                                    .push(path.to_string());
                            }
                            let _ = stream.write_all(
                                b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            );
                            let _ = stream.flush();
                        }
                        Err(err) if err.kind() == ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        Err(_) => break,
                    }
                }
            })
        };
        Self {
            port,
            paths,
            stop,
            thread: Some(thread),
        }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.port)
    }

    fn received_paths(&self) -> Vec<String> {
        self.paths.lock().expect("stub paths").clone()
    }
}

impl Drop for StubHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // One connection unblocks the accept() loop immediately.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[test]
fn tools_http_dials_the_configured_url() {
    let home = TestHome::new();
    let stub = StubHttpServer::start();
    home.write_config(&format!(
        "servers:\n  remote:\n    command: sleep\n    args: [\"300\"]\n    transport: http\n    url: {}\n",
        stub.url()
    ));
    // The command's own 30s timeout bounds the run; the stub answers 405,
    // so the exchange must fail cleanly — after actually dialing the URL.
    let output = mcpm(&home, &["tools", "remote"]);
    assert_clean_failure(&output, &["connect", "fail", "error"]);
    let paths = stub.received_paths();
    assert!(
        paths.iter().any(|path| path == "/mcp"),
        "no HTTP request ever reached the configured url; saw {paths:?}\n{}",
        output_text(&output)
    );
}

#[test]
fn tools_unknown_server_is_a_clear_error() {
    let home = TestHome::new();
    home.write_config("servers: {}\n");
    let output = mcpm(&home, &["tools", "nosuch"]);
    assert_clean_failure(&output, &["unknown", "nosuch"]);
}

#[test]
fn tools_http_without_url_is_a_clear_error() {
    // Python drives this config check through `tools alpha`.
    let home = TestHome::new();
    home.write_config(
        "servers:\n  alpha:\n    command: sleep\n    args: [\"300\"]\n    transport: http\n",
    );
    let output = mcpm(&home, &["tools", "alpha"]);
    assert_clean_failure(&output, &["url"]);
}

#[test]
fn tools_stdio_missing_command_is_a_clear_error() {
    // Python drives this config check through `tools alpha`.
    let home = TestHome::new();
    home.write_config("servers:\n  alpha:\n    args: [x]\n    transport: stdio\n");
    let output = mcpm(&home, &["tools", "alpha"]);
    assert_clean_failure(&output, &["command"]);
}
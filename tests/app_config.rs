//! `mcpm add --opencode` / `--claude` / `--claudecode`: mirroring the
//! servers.yaml entry into the app config files (OpenCode, Claude Desktop,
//! Claude Code), plus the from-any-folder usage (`add NAME --flag` with an
//! existing entry).
//!
//! Everything runs against a fake `$HOME` (TestHome), so neither the real
//! `~/.mcpm` nor the real app configs are ever touched.
mod common;
use common::{TestHome, assert_clean_failure, output_text};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Output;

fn mcpm(home: &TestHome, cwd: &Path, args: &[&str]) -> Output {
    home.cmd()
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("run mcpm")
}

fn mcpm_with_stdin(home: &TestHome, cwd: &Path, args: &[&str], stdin: &str) -> Output {
    home.cmd()
        .current_dir(cwd)
        .args(args)
        .write_stdin(stdin)
        .output()
        .expect("run mcpm")
}

/// A minimal uv-style Python MCP server project in its own folder.
fn python_project(root: &Path, name: &str, deps: &str) -> PathBuf {
    let project = root.join(name);
    std::fs::create_dir(&project).unwrap();
    std::fs::write(
        project.join("pyproject.toml"),
        format!(
            "[project]\nname = \"{name}\"\ndependencies = [{deps}]\n\n\
             [project.scripts]\n{name} = \"{module}:main\"\n",
            module = name.replace('-', "_"),
        ),
    )
    .unwrap();
    std::fs::write(
        project.join(format!("{}.py", name.replace('-', "_"))),
        "def main() -> None:\n    pass\n",
    )
    .unwrap();
    std::fs::canonicalize(&project).unwrap()
}

fn opencode_path(home: &TestHome) -> PathBuf {
    home.path()
        .join(".config")
        .join("opencode")
        .join("opencode.json")
}

fn claude_path(home: &TestHome) -> PathBuf {
    home.path()
        .join("Library")
        .join("Application Support")
        .join("Claude")
        .join("claude_desktop_config.json")
}

/// Claude Code's user-scope config: `~/.claude.json`.
fn claude_code_path(home: &TestHome) -> PathBuf {
    home.path().join(".claude.json")
}

/// Read and parse a JSON file, panicking with its contents when invalid.
fn read_json(path: &Path) -> Value {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|err| panic!("{} cannot be read: {err}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|err| panic!("{} is not valid JSON: {err}\n{text}", path.display()))
}

/// One server entry under the nested container `path` (e.g.
/// `["mcp", "servers"]` for OpenCode or `["mcpServers"]` for Claude).
fn entry<'a>(document: &'a Value, path: &[&str], name: &str) -> &'a Value {
    let mut node = document;
    for &key in path {
        node = node
            .get(key)
            .unwrap_or_else(|| panic!("no '{key}' object in {document:#}"));
    }
    node.get(name).unwrap_or_else(|| {
        panic!(
            "no '{name}' entry under '{}' in {document:#}",
            path.join(".")
        )
    })
}

/// Usage 1: `--opencode` writes servers.yaml AND the OpenCode config, with
/// the native cwd field and no `enabled` key; Claude is untouched.
#[test]
fn add_opencode_flag_writes_servers_yaml_and_opencode_config() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");
    let output = mcpm(&home, &project, &["add", "--yes", "--opencode"]);
    let text = output_text(&output);
    assert!(output.status.success(), "{text}");

    // servers.yaml still gets the normal entry...
    let yaml = std::fs::read_to_string(home.config_path()).expect("servers.yaml exists");
    assert!(yaml.contains("email-mcp:"), "{yaml}");
    // ...and the confirmation lists the app config write.
    assert!(
        text.contains("This will also add 'email-mcp' to:"),
        "{text}"
    );
    assert!(
        text.contains("Added 'email-mcp' to opencode config (~/.config/opencode/opencode.json)"),
        "{text}"
    );

    let document = read_json(&opencode_path(&home));
    let entry = entry(&document, &["mcp", "servers"], "email-mcp");
    assert_eq!(entry.get("type").and_then(Value::as_str), Some("local"));
    let command: Vec<&str> = entry
        .get("command")
        .expect("command")
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(command, ["uv", "run", "email-mcp"]);
    assert_eq!(
        entry.get("cwd").and_then(Value::as_str),
        Some(project.to_str().unwrap()),
        "OpenCode local servers support a native cwd field"
    );
    assert!(entry.get("environment").is_none(), "empty env is omitted");
    assert!(
        entry.get("enabled").is_none(),
        "no enabled field in OpenCode"
    );
    // Pretty-printed with 2-space indent and a trailing newline.
    let raw = std::fs::read_to_string(opencode_path(&home)).unwrap();
    assert!(raw.ends_with("}\n"), "trailing newline expected:\n{raw}");
    assert!(
        raw.contains("\n  \"mcp\""),
        "2-space indent expected:\n{raw}"
    );
    assert!(
        !claude_path(&home).exists(),
        "Claude config must not be written without --claude"
    );
}

/// Usage 1 with `--claude`: no native cwd, so the launch is wrapped in
/// `sh -c "cd '<cwd>' && exec '<command>' ..."` with single-quote escaping.
#[test]
fn add_claude_flag_wraps_cwd_in_sh_launch() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");
    let output = mcpm(&home, &project, &["add", "--yes", "--claude"]);
    let text = output_text(&output);
    assert!(output.status.success(), "{text}");
    assert!(
        home.config_path().is_file(),
        "servers.yaml is still written"
    );

    let document = read_json(&claude_path(&home));
    let entry = entry(&document, &["mcpServers"], "email-mcp");
    assert_eq!(entry.get("command").and_then(Value::as_str), Some("sh"));
    let args = entry.get("args").expect("args").as_array().unwrap();
    assert_eq!(args.len(), 2);
    assert_eq!(args[0].as_str(), Some("-c"));
    let expected_script = format!("cd '{}' && exec 'uv' 'run' 'email-mcp'", project.display());
    assert_eq!(
        args[1].as_str(),
        Some(expected_script.as_str()),
        "{entry:#}"
    );
    assert!(entry.get("env").is_none(), "empty env is omitted");
    assert!(
        !opencode_path(&home).exists(),
        "OpenCode config must not be written without --opencode"
    );
    assert!(
        text.contains("Added 'email-mcp' to Claude Desktop config (~/Library/Application Support/Claude/claude_desktop_config.json)"),
        "{text}"
    );
}

/// Both flags together write both configs (after the servers.yaml write).
#[test]
fn add_both_flags_write_both_configs() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");
    let output = mcpm(&home, &project, &["add", "--yes", "--opencode", "--claude"]);
    let text = output_text(&output);
    assert!(output.status.success(), "{text}");

    let opencode_document = read_json(&opencode_path(&home));
    let opencode_entry = entry(&opencode_document, &["mcp", "servers"], "email-mcp");
    assert_eq!(
        opencode_entry.get("type").and_then(Value::as_str),
        Some("local")
    );
    let claude_document = read_json(&claude_path(&home));
    let claude_entry = entry(&claude_document, &["mcpServers"], "email-mcp");
    assert_eq!(
        claude_entry.get("command").and_then(Value::as_str),
        Some("sh")
    );
    assert!(
        text.contains("Added 'email-mcp' to opencode config"),
        "{text}"
    );
    assert!(
        text.contains("Added 'email-mcp' to Claude Desktop config"),
        "{text}"
    );
}

/// Regression guard: `mcpm add` without the app flags behaves exactly as
/// before — no app config is created.
#[test]
fn add_without_flags_writes_no_app_configs() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");
    let output = mcpm(&home, &project, &["add", "--yes"]);
    let text = output_text(&output);
    assert!(output.status.success(), "{text}");
    assert!(home.config_path().is_file());
    assert!(!opencode_path(&home).exists());
    assert!(!claude_path(&home).exists());
    assert!(!claude_code_path(&home).exists());
    assert!(!text.contains("opencode config"), "{text}");
    assert!(!text.contains("Claude Desktop config"), "{text}");
    assert!(!text.contains("claude code config"), "{text}");
}

/// Usage 2: `add NAME --opencode` from a folder that is not a server
/// project copies the existing entry into the app config only;
/// servers.yaml is byte-for-byte untouched.
#[test]
fn add_name_opencode_from_unrelated_folder_writes_only_app_config() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let elsewhere = root.path().join("elsewhere");
    home.write_config(&format!(
        "servers:\n  email-mcp:\n    command: uv\n    args: [\"run\", \"email-mcp\"]\n    cwd: \"{}\"\n    transport: stdio\n",
        elsewhere.display()
    ));
    let before = std::fs::read_to_string(home.config_path()).unwrap();

    let output = mcpm(&home, root.path(), &["add", "email-mcp", "--opencode"]);
    let text = output_text(&output);
    assert!(output.status.success(), "{text}");
    assert_eq!(
        std::fs::read_to_string(home.config_path()).unwrap(),
        before,
        "servers.yaml must be untouched in usage 2"
    );

    let document = read_json(&opencode_path(&home));
    let entry = entry(&document, &["mcp", "servers"], "email-mcp");
    assert_eq!(entry.get("type").and_then(Value::as_str), Some("local"));
    assert_eq!(
        entry.get("cwd").and_then(Value::as_str),
        Some(elsewhere.to_str().unwrap())
    );
    assert!(!claude_path(&home).exists());
    assert!(
        text.contains("Added 'email-mcp' to opencode config (~/.config/opencode/opencode.json)"),
        "{text}"
    );
}

/// Unknown name + app flag fails cleanly (the entry does not exist).
#[test]
fn add_name_unknown_with_flag_fails_cleanly() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    home.write_config("servers:\n  alpha:\n    command: alpha-cmd\n    transport: stdio\n");
    let output = mcpm(&home, root.path(), &["add", "beta", "--opencode"]);
    assert_clean_failure(&output, &["unknown server 'beta'"]);
    assert!(!opencode_path(&home).exists(), "nothing was written");
}

/// No name + app flag in a non-project folder keeps the existing
/// detection error.
#[test]
fn add_flag_without_name_and_no_project_fails_cleanly() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let output = mcpm(&home, root.path(), &["add", "--opencode"]);
    assert_clean_failure(
        &output,
        &[
            "no mcp server project detected",
            "cd into the server's folder",
        ],
    );
    assert!(!opencode_path(&home).exists());
}

/// When project detection succeeds, the normal usage-1 flow wins: the
/// collision handling stays as-is and usage 2 does not kick in.
#[test]
fn add_project_detection_wins_over_app_config_usage() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");
    home.write_config("servers:\n  email-mcp:\n    command: old-cmd\n    transport: stdio\n");
    let output = mcpm(&home, &project, &["add", "--yes", "--opencode"]);
    assert_clean_failure(&output, &["already configured"]);
    assert!(!opencode_path(&home).exists(), "nothing was written");
}

/// Merging: an existing same-name entry is overwritten while unrelated
/// keys and entries survive in both app configs.
#[test]
fn existing_app_config_entries_are_merged_not_replaced() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");

    std::fs::create_dir_all(opencode_path(&home).parent().unwrap()).unwrap();
    std::fs::write(
        opencode_path(&home),
        json!({
            "theme": "dark",
            "mcp": {
                "servers": {
                    "other": { "type": "remote", "url": "https://other.example/mcp" },
                    "email-mcp": { "type": "local", "command": ["old-cmd"] },
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    std::fs::create_dir_all(claude_path(&home).parent().unwrap()).unwrap();
    std::fs::write(
        claude_path(&home),
        json!({
            "preferences": { "theme": "light" },
            "mcpServers": {
                "old-server": { "command": "old" },
                "email-mcp": { "command": "stale-cmd" },
            }
        })
        .to_string(),
    )
    .unwrap();

    let output = mcpm(&home, &project, &["add", "--yes", "--opencode", "--claude"]);
    assert!(output.status.success(), "{}", output_text(&output));

    let document = read_json(&opencode_path(&home));
    assert_eq!(document.get("theme").and_then(Value::as_str), Some("dark"));
    assert_eq!(
        entry(&document, &["mcp", "servers"], "other")
            .get("url")
            .and_then(Value::as_str),
        Some("https://other.example/mcp"),
        "unrelated entries survive"
    );
    let email = entry(&document, &["mcp", "servers"], "email-mcp");
    let command: Vec<&str> = email
        .get("command")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(
        command,
        ["uv", "run", "email-mcp"],
        "same name is overwritten"
    );

    let document = read_json(&claude_path(&home));
    assert!(
        document.get("preferences").is_some(),
        "unrelated keys survive"
    );
    assert!(entry(&document, &["mcpServers"], "old-server").is_object());
    let email = entry(&document, &["mcpServers"], "email-mcp");
    assert_eq!(email.get("command").and_then(Value::as_str), Some("sh"));
}

/// A corrupt app config fails cleanly (mentioning the path) and is not
/// clobbered; servers.yaml may already be written, which is fine.
#[test]
fn corrupt_app_config_fails_cleanly_without_clobbering() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");

    std::fs::create_dir_all(opencode_path(&home).parent().unwrap()).unwrap();
    std::fs::write(opencode_path(&home), "{ not json").unwrap();
    let output = mcpm(&home, &project, &["add", "--yes", "--opencode"]);
    assert_clean_failure(
        &output,
        &["not valid json", ".config/opencode/opencode.json"],
    );
    assert_eq!(
        std::fs::read_to_string(opencode_path(&home)).unwrap(),
        "{ not json",
        "the corrupt file must be left alone"
    );
    // The documented partial-write window: servers.yaml was written before
    // the app-config write failed.
    let yaml = std::fs::read_to_string(home.config_path()).expect("servers.yaml exists");
    assert!(yaml.contains("email-mcp:"), "{yaml}");

    // A fresh home for the Claude part: the run above already wrote
    // servers.yaml (the app-config write happens after it), and a second
    // `add` for the same name would hit the overwrite prompt instead.
    let home = TestHome::new();
    std::fs::create_dir_all(claude_path(&home).parent().unwrap()).unwrap();
    std::fs::write(claude_path(&home), "nonsense").unwrap();
    let output = mcpm(&home, &project, &["add", "--yes", "--claude"]);
    assert_clean_failure(&output, &["not valid json", "claude_desktop_config.json"]);
    assert_eq!(
        std::fs::read_to_string(claude_path(&home)).unwrap(),
        "nonsense"
    );
}

/// A non-object top level in an app config fails cleanly too.
#[test]
fn app_config_non_object_top_level_fails_cleanly() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");
    std::fs::create_dir_all(opencode_path(&home).parent().unwrap()).unwrap();
    std::fs::write(opencode_path(&home), "[1, 2]").unwrap();
    let output = mcpm(&home, &project, &["add", "--yes", "--opencode"]);
    assert_clean_failure(&output, &["top level is not a json object"]);
    assert_eq!(
        std::fs::read_to_string(opencode_path(&home)).unwrap(),
        "[1, 2]"
    );
}

/// A non-object intermediate container fails cleanly and is left alone:
/// `mcp` as a string (OpenCode), `mcpServers` as an array (Claude).
#[test]
fn non_object_container_fails_cleanly() {
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");

    // OpenCode: `mcp` must be an object, not a string.
    let home = TestHome::new();
    std::fs::create_dir_all(opencode_path(&home).parent().unwrap()).unwrap();
    std::fs::write(opencode_path(&home), json!({ "mcp": "str" }).to_string()).unwrap();
    let output = mcpm(&home, &project, &["add", "--yes", "--opencode"]);
    assert_clean_failure(
        &output,
        &["not a json object", ".config/opencode/opencode.json"],
    );
    assert_eq!(
        std::fs::read_to_string(opencode_path(&home)).unwrap(),
        json!({ "mcp": "str" }).to_string(),
        "the file must be left alone"
    );

    // Claude: `mcpServers` must be an object, not an array.
    let home = TestHome::new();
    std::fs::create_dir_all(claude_path(&home).parent().unwrap()).unwrap();
    std::fs::write(claude_path(&home), json!({ "mcpServers": [] }).to_string()).unwrap();
    let output = mcpm(&home, &project, &["add", "--yes", "--claude"]);
    assert_clean_failure(
        &output,
        &["not a json object", "claude_desktop_config.json"],
    );
    assert_eq!(
        std::fs::read_to_string(claude_path(&home)).unwrap(),
        json!({ "mcpServers": [] }).to_string()
    );
}

/// Both flags with a corrupt Claude config: clean failure after the
/// opencode write already happened — the error says so, and the opencode
/// file (and servers.yaml) are on disk.
#[test]
fn both_flags_partial_failure_reports_what_was_written() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");

    std::fs::create_dir_all(claude_path(&home).parent().unwrap()).unwrap();
    std::fs::write(claude_path(&home), "{ not json").unwrap();

    let output = mcpm(&home, &project, &["add", "--yes", "--opencode", "--claude"]);
    assert_clean_failure(&output, &["already written", "claude_desktop_config.json"]);

    // The opencode config was written before the Claude failure...
    let document = read_json(&opencode_path(&home));
    let entry = entry(&document, &["mcp", "servers"], "email-mcp");
    assert_eq!(entry.get("type").and_then(Value::as_str), Some("local"));
    // ...and so was servers.yaml (the documented partial-write window).
    let yaml = std::fs::read_to_string(home.config_path()).expect("servers.yaml exists");
    assert!(yaml.contains("email-mcp:"), "{yaml}");
}

/// A missing app config file is created (with its parent directories) from
/// an empty base; an empty file counts as an empty document.
#[test]
fn missing_and_empty_app_config_files_are_created() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");

    // Missing entirely: parents are created from scratch.
    let output = mcpm(&home, &project, &["add", "--yes", "--opencode"]);
    assert!(output.status.success(), "{}", output_text(&output));
    assert!(
        entry(
            &read_json(&opencode_path(&home)),
            &["mcp", "servers"],
            "email-mcp"
        )
        .is_object()
    );

    // Empty placeholder: treated as an empty document. (Fresh home: the
    // run above already wrote servers.yaml, so a re-add would hit the
    // overwrite prompt instead.)
    let home = TestHome::new();
    std::fs::create_dir_all(opencode_path(&home).parent().unwrap()).unwrap();
    std::fs::write(opencode_path(&home), "").unwrap();
    let output = mcpm(&home, &project, &["add", "--yes", "--opencode"]);
    assert!(output.status.success(), "{}", output_text(&output));
    assert!(
        entry(
            &read_json(&opencode_path(&home)),
            &["mcp", "servers"],
            "email-mcp"
        )
        .is_object()
    );
}

/// http entries become remote entries where the app supports them:
/// OpenCode `{"type": "remote", ...}` and Claude Code `{"type": "http", ...}`
/// — no launch command involved. (Claude Desktop is stdio-only and rejects
/// remote servers — see `claude_desktop_rejects_remote_server_*` below.)
#[test]
fn http_server_is_written_as_remote_entry() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    home.write_config(
        "servers:\n  my-api:\n    command: python\n    args: [\"server.py\"]\n    transport: http\n    url: http://127.0.0.1:8123/mcp\n",
    );
    let output = mcpm(
        &home,
        root.path(),
        &["add", "my-api", "--opencode", "--claudecode"],
    );
    assert!(output.status.success(), "{}", output_text(&output));

    let opencode_document = read_json(&opencode_path(&home));
    let opencode_entry = entry(&opencode_document, &["mcp", "servers"], "my-api");
    assert_eq!(
        opencode_entry.get("type").and_then(Value::as_str),
        Some("remote")
    );
    assert_eq!(
        opencode_entry.get("url").and_then(Value::as_str),
        Some("http://127.0.0.1:8123/mcp")
    );
    assert!(
        opencode_entry.get("command").is_none(),
        "remote entries have no command"
    );

    let claude_code_document = read_json(&claude_code_path(&home));
    let claude_code_entry = entry(&claude_code_document, &["mcpServers"], "my-api");
    assert_eq!(
        claude_code_entry.get("type").and_then(Value::as_str),
        Some("http")
    );
    assert_eq!(
        claude_code_entry.get("url").and_then(Value::as_str),
        Some("http://127.0.0.1:8123/mcp")
    );
    assert!(claude_code_entry.get("command").is_none());
}

/// Claude Desktop's config file is stdio-only: `--claude` with a remote
/// server fails cleanly and writes nothing (usage 2).
#[test]
fn claude_desktop_rejects_remote_server_usage_two() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    home.write_config(
        "servers:\n  my-api:\n    command: python\n    args: [\"server.py\"]\n    transport: http\n    url: http://127.0.0.1:8123/mcp\n",
    );
    let before = std::fs::read_to_string(home.config_path()).unwrap();

    let output = mcpm(&home, root.path(), &["add", "my-api", "--claude"]);
    assert_clean_failure(
        &output,
        &[
            "does not support remote",
            "claude_desktop_config.json",
            "connectors",
        ],
    );
    assert_eq!(
        std::fs::read_to_string(home.config_path()).unwrap(),
        before,
        "servers.yaml must be untouched"
    );
    assert!(!claude_path(&home).exists(), "no config was written");
    assert!(!opencode_path(&home).exists());
    assert!(!claude_code_path(&home).exists());
}

/// Combined flags with a remote server: the --claude rejection fires
/// before any write, so neither config is created (usage 2).
#[test]
fn combined_flags_with_remote_server_write_nothing() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    home.write_config(
        "servers:\n  my-api:\n    command: python\n    args: [\"server.py\"]\n    transport: http\n    url: http://127.0.0.1:8123/mcp\n",
    );
    let before = std::fs::read_to_string(home.config_path()).unwrap();

    let output = mcpm(
        &home,
        root.path(),
        &["add", "my-api", "--opencode", "--claude"],
    );
    assert_clean_failure(&output, &["does not support remote", "connectors"]);
    assert_eq!(
        std::fs::read_to_string(home.config_path()).unwrap(),
        before,
        "servers.yaml must be untouched"
    );
    assert!(!opencode_path(&home).exists(), "nothing was written");
    assert!(!claude_path(&home).exists());
    assert!(!claude_code_path(&home).exists());
}

/// Usage 1 with --claude and a detected http server: the rejection fires
/// before the servers.yaml upsert — servers.yaml and every app config stay
/// untouched (no partial states, even with --opencode combined).
#[test]
fn usage_one_remote_server_with_claude_fails_before_any_write() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    // A python project whose script target speaks streamable-http.
    let project = root.path().join("remote-api");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(
        project.join("pyproject.toml"),
        "[project]\nname = \"remote-api\"\ndependencies = [\"mcp\"]\n\n\
         [project.scripts]\nremote-api = \"remote_api:main\"\n",
    )
    .unwrap();
    std::fs::write(
        project.join("remote_api.py"),
        "import mcp\n\ndef main() -> None:\n    mcp.run(transport=\"streamable-http\", port=9000)\n",
    )
    .unwrap();

    let output = mcpm(&home, &project, &["add", "--yes", "--opencode", "--claude"]);
    assert_clean_failure(&output, &["does not support remote", "connectors"]);
    assert!(
        !home.config_path().exists(),
        "servers.yaml must not be written"
    );
    assert!(!opencode_path(&home).exists());
    assert!(!claude_path(&home).exists());
    assert!(!claude_code_path(&home).exists());
}

/// A non-empty env is written to both apps (`environment` / `env`), and a
/// server without cwd keeps the plain launch command.
#[test]
fn env_is_written_and_cwd_less_entries_stay_plain() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    home.write_config(
        "servers:\n  keyed:\n    command: python\n    transport: stdio\n    env: { API_KEY: \"abc\", OTHER: \"xyz\" }\n",
    );
    let output = mcpm(
        &home,
        root.path(),
        &["add", "keyed", "--opencode", "--claude"],
    );
    assert!(output.status.success(), "{}", output_text(&output));

    let opencode_document = read_json(&opencode_path(&home));
    let opencode_entry = entry(&opencode_document, &["mcp", "servers"], "keyed");
    assert_eq!(
        opencode_entry.get("environment"),
        Some(&json!({ "API_KEY": "abc", "OTHER": "xyz" })),
    );
    assert!(
        opencode_entry.get("cwd").is_none(),
        "no cwd means no cwd field"
    );

    let claude_document = read_json(&claude_path(&home));
    let claude_entry = entry(&claude_document, &["mcpServers"], "keyed");
    assert_eq!(
        claude_entry.get("command").and_then(Value::as_str),
        Some("python")
    );
    assert_eq!(
        claude_entry
            .get("args")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0)
    );
    assert_eq!(
        claude_entry.get("env"),
        Some(&json!({ "API_KEY": "abc", "OTHER": "xyz" })),
    );
}

/// The `sh -c` wrapper escapes single quotes in the cwd POSIX-style
/// (`'` becomes `'\''`).
#[test]
fn claude_cwd_with_single_quote_is_escaped() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    home.write_config(
        "servers:\n  quoted:\n    command: uv\n    cwd: \"/Users/me/it's\"\n    transport: stdio\n",
    );
    let output = mcpm(&home, root.path(), &["add", "quoted", "--claude"]);
    assert!(output.status.success(), "{}", output_text(&output));

    let document = read_json(&claude_path(&home));
    let entry = entry(&document, &["mcpServers"], "quoted");
    assert_eq!(entry.get("command").and_then(Value::as_str), Some("sh"));
    let args = entry.get("args").expect("args").as_array().unwrap();
    assert_eq!(
        args[1].as_str(),
        Some("cd '/Users/me/it'\\''s' && exec 'uv'"),
        "{entry:#}"
    );
}

/// Answering "n" at the confirmation cancels before anything is written —
/// including the app config the flag would have produced.
#[test]
fn add_opencode_confirmation_cancel_writes_nothing() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");
    let output = mcpm_with_stdin(&home, &project, &["add", "--opencode"], "n\n");
    let text = output_text(&output);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("Cancelled; nothing was changed."), "{text}");
    assert!(
        text.contains("This will also add 'email-mcp' to:"),
        "the preview must mention the app config write:\n{text}"
    );
    assert!(
        text.contains("opencode (~/.config/opencode/opencode.json)"),
        "{text}"
    );
    assert!(!home.path().join(".mcpm").exists(), "nothing was written");
    assert!(!opencode_path(&home).exists());
}

/// Usage 1: `--claudecode` writes servers.yaml AND `~/.claude.json` under
/// the top-level `mcpServers`; the cwd is sh-wrapped like Claude Desktop's.
#[test]
fn add_claudecode_flag_writes_servers_yaml_and_claude_code_config() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");
    let output = mcpm(&home, &project, &["add", "--yes", "--claudecode"]);
    let text = output_text(&output);
    assert!(output.status.success(), "{text}");

    // servers.yaml still gets the normal entry...
    let yaml = std::fs::read_to_string(home.config_path()).expect("servers.yaml exists");
    assert!(yaml.contains("email-mcp:"), "{yaml}");
    // ...and the confirmation lists the app config write.
    assert!(
        text.contains("This will also add 'email-mcp' to:"),
        "{text}"
    );
    assert!(
        text.contains("claude code (~/.claude.json)"),
        "preview line missing:\n{text}"
    );
    assert!(
        text.contains("Added 'email-mcp' to claude code config (~/.claude.json)"),
        "{text}"
    );

    let document = read_json(&claude_code_path(&home));
    let entry = entry(&document, &["mcpServers"], "email-mcp");
    assert_eq!(entry.get("command").and_then(Value::as_str), Some("sh"));
    let args = entry.get("args").expect("args").as_array().unwrap();
    assert_eq!(args.len(), 2);
    assert_eq!(args[0].as_str(), Some("-c"));
    let expected_script =
        format!("cd '{}' && exec 'uv' 'run' 'email-mcp'", project.display());
    assert_eq!(
        args[1].as_str(),
        Some(expected_script.as_str()),
        "{entry:#}"
    );
    assert!(entry.get("env").is_none(), "empty env is omitted");
    // Pretty-printed with 2-space indent and a trailing newline.
    let raw = std::fs::read_to_string(claude_code_path(&home)).unwrap();
    assert!(raw.ends_with("}\n"), "trailing newline expected:\n{raw}");
    assert!(
        raw.contains("\n  \"mcpServers\""),
        "2-space indent expected:\n{raw}"
    );
    assert!(
        !opencode_path(&home).exists() && !claude_path(&home).exists(),
        "the other app configs must not be written"
    );
}

/// Usage 2: `add NAME --claudecode` from a folder that is not a server
/// project copies the existing entry into `~/.claude.json` only;
/// servers.yaml is byte-for-byte untouched.
#[test]
fn add_claudecode_from_unrelated_folder_writes_only_app_config() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let elsewhere = root.path().join("elsewhere");
    home.write_config(&format!(
        "servers:\n  email-mcp:\n    command: uv\n    args: [\"run\", \"email-mcp\"]\n    cwd: \"{}\"\n    transport: stdio\n",
        elsewhere.display()
    ));
    let before = std::fs::read_to_string(home.config_path()).unwrap();

    let output = mcpm(&home, root.path(), &["add", "email-mcp", "--claudecode"]);
    let text = output_text(&output);
    assert!(output.status.success(), "{text}");
    assert_eq!(
        std::fs::read_to_string(home.config_path()).unwrap(),
        before,
        "servers.yaml must be untouched in usage 2"
    );

    let document = read_json(&claude_code_path(&home));
    let entry = entry(&document, &["mcpServers"], "email-mcp");
    assert_eq!(entry.get("command").and_then(Value::as_str), Some("sh"));
    assert!(
        !opencode_path(&home).exists() && !claude_path(&home).exists(),
        "the other app configs must not be written"
    );
    assert!(
        text.contains("Added 'email-mcp' to claude code config (~/.claude.json)"),
        "{text}"
    );
}

/// All three flags together write all three configs (after the
/// servers.yaml write).
#[test]
fn add_all_flags_write_all_three_configs() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");
    let output = mcpm(
        &home,
        &project,
        &["add", "--yes", "--opencode", "--claude", "--claudecode"],
    );
    let text = output_text(&output);
    assert!(output.status.success(), "{text}");

    let opencode_document = read_json(&opencode_path(&home));
    let opencode_entry = entry(&opencode_document, &["mcp", "servers"], "email-mcp");
    assert_eq!(
        opencode_entry.get("type").and_then(Value::as_str),
        Some("local"),
        "OpenCode keeps its native cwd shape"
    );
    let claude_document = read_json(&claude_path(&home));
    let claude_entry = entry(&claude_document, &["mcpServers"], "email-mcp");
    assert_eq!(claude_entry.get("command").and_then(Value::as_str), Some("sh"));
    let claude_code_document = read_json(&claude_code_path(&home));
    let claude_code_entry = entry(&claude_code_document, &["mcpServers"], "email-mcp");
    assert_eq!(
        claude_code_entry.get("command").and_then(Value::as_str),
        Some("sh")
    );
    assert!(text.contains("Added 'email-mcp' to opencode config"), "{text}");
    assert!(
        text.contains("Added 'email-mcp' to Claude Desktop config"),
        "{text}"
    );
    assert!(
        text.contains("Added 'email-mcp' to claude code config"),
        "{text}"
    );
}

/// Merging: `~/.claude.json` holds a lot of other Claude Code state —
/// unrelated top-level keys and existing `mcpServers` entries survive,
/// while a same-name entry is overwritten.
#[test]
fn claude_code_config_merges_with_existing_claude_state() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");

    std::fs::write(
        claude_code_path(&home),
        json!({
            "numStartups": 42,
            "installMethod": "global",
            "projects": { "/somewhere": { "allowedTools": [] } },
            "mcpServers": {
                "old-server": { "command": "old" },
                "email-mcp": { "command": "stale-cmd" },
            }
        })
        .to_string(),
    )
    .unwrap();

    let output = mcpm(&home, &project, &["add", "--yes", "--claudecode"]);
    assert!(output.status.success(), "{}", output_text(&output));

    let document = read_json(&claude_code_path(&home));
    assert_eq!(document.get("numStartups"), Some(&json!(42)));
    assert_eq!(
        document.get("installMethod").and_then(Value::as_str),
        Some("global")
    );
    assert!(document.get("projects").is_some(), "projects state survives");
    assert!(
        entry(&document, &["mcpServers"], "old-server").is_object(),
        "unrelated mcpServers entries survive"
    );
    let email = entry(&document, &["mcpServers"], "email-mcp");
    assert_eq!(
        email.get("command").and_then(Value::as_str),
        Some("sh"),
        "same name is overwritten"
    );
}

/// A corrupt `~/.claude.json` fails cleanly (mentioning the path) and is
/// not clobbered; servers.yaml was already written, which is fine.
#[test]
fn corrupt_claude_code_config_fails_cleanly_without_clobbering() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");

    std::fs::write(claude_code_path(&home), "{ not json").unwrap();
    let output = mcpm(&home, &project, &["add", "--yes", "--claudecode"]);
    assert_clean_failure(&output, &["not valid json", ".claude.json"]);
    assert_eq!(
        std::fs::read_to_string(claude_code_path(&home)).unwrap(),
        "{ not json",
        "the corrupt file must be left alone"
    );
    // The documented partial-write window: servers.yaml was written before
    // the app-config write failed.
    let yaml = std::fs::read_to_string(home.config_path()).expect("servers.yaml exists");
    assert!(yaml.contains("email-mcp:"), "{yaml}");
}

/// A non-object `mcpServers` in `~/.claude.json` fails cleanly and is left
/// alone.
#[test]
fn claude_code_non_object_container_fails_cleanly() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");

    std::fs::write(
        claude_code_path(&home),
        json!({ "mcpServers": [] }).to_string(),
    )
    .unwrap();
    let output = mcpm(&home, &project, &["add", "--yes", "--claudecode"]);
    assert_clean_failure(&output, &["not a json object", ".claude.json"]);
    assert_eq!(
        std::fs::read_to_string(claude_code_path(&home)).unwrap(),
        json!({ "mcpServers": [] }).to_string(),
        "the file must be left alone"
    );
}

/// All three flags with a corrupt `~/.claude.json`: clean failure after
/// the opencode and Claude Desktop writes already happened — the error
/// names both, and those files (and servers.yaml) are on disk.
#[test]
fn three_flags_partial_failure_reports_what_was_written() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");

    std::fs::write(claude_code_path(&home), "{ not json").unwrap();

    let output = mcpm(
        &home,
        &project,
        &["add", "--yes", "--opencode", "--claude", "--claudecode"],
    );
    assert_clean_failure(&output, &["already written", "claude code failed"]);

    // The opencode and Claude Desktop configs were written before the
    // claude code failure...
    let opencode_document = read_json(&opencode_path(&home));
    let opencode_entry = entry(&opencode_document, &["mcp", "servers"], "email-mcp");
    assert_eq!(
        opencode_entry.get("type").and_then(Value::as_str),
        Some("local")
    );
    let claude_document = read_json(&claude_path(&home));
    let claude_entry = entry(&claude_document, &["mcpServers"], "email-mcp");
    assert_eq!(claude_entry.get("command").and_then(Value::as_str), Some("sh"));
    // ...and so was servers.yaml (the documented partial-write window).
    let yaml = std::fs::read_to_string(home.config_path()).expect("servers.yaml exists");
    assert!(yaml.contains("email-mcp:"), "{yaml}");
}

/// http entries become `{"type": "http", "url": ...}` in Claude Code's
/// `mcpServers` — no launch command involved.
#[test]
fn claude_code_http_entry_is_remote() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    home.write_config(
        "servers:\n  my-api:\n    command: python\n    args: [\"server.py\"]\n    transport: http\n    url: http://127.0.0.1:8123/mcp\n",
    );
    let output = mcpm(&home, root.path(), &["add", "my-api", "--claudecode"]);
    assert!(output.status.success(), "{}", output_text(&output));

    let document = read_json(&claude_code_path(&home));
    let entry = entry(&document, &["mcpServers"], "my-api");
    assert_eq!(
        entry,
        &json!({ "type": "http", "url": "http://127.0.0.1:8123/mcp" }),
        "{entry:#}"
    );
}

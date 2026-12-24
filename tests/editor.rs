//! `mcpm add` / `mcpm edit`: project detection, entry registration, the
//! confirmation flows, and the editor hand-off.
//!
//! Ported from the Python suite's `test_editor.py` (register a uv-style
//! Python project, fresh-home seeding, `$EDITOR` receives the config path)
//! plus the collision, cancel, http-detection and scalar-quoting flows of
//! `add` documented in the CLI.
mod common;
use common::{TestHome, assert_clean_failure, http_server_yaml, output_text};
use serde_yaml_ng::Value;
use std::path::{Path, PathBuf};
use std::process::Output;

fn mcpm(home: &TestHome, cwd: &Path, args: &[&str]) -> Output {
    home.cmd()
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("run mcpm")
}

fn mcpm_with_stdin(
    home: &TestHome,
    cwd: &Path,
    args: &[&str],
    stdin: &str,
) -> Output {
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

/// A Python project whose top-level file runs an http transport; no
/// `[project.scripts]`, so the file itself is the only candidate.
fn http_project(root: &Path, name: &str, run_call: &str) -> PathBuf {
    let project = root.join(name);
    std::fs::create_dir(&project).unwrap();
    std::fs::write(
        project.join("pyproject.toml"),
        format!(
            "[project]\nname = \"{name}\"\ndependencies = [\"mcp>=2.0\"]\n"
        ),
    )
    .unwrap();
    std::fs::write(
        project.join("server.py"),
        format!(
            "import mcp\n\n\
             if __name__ == \"__main__\":\n    mcp.run({run_call})\n"
        ),
    )
    .unwrap();
    std::fs::canonicalize(&project).unwrap()
}

fn servers_of(home: &TestHome) -> serde_yaml_ng::Mapping {
    let text = std::fs::read_to_string(home.config_path()).expect("servers.yaml exists");
    let parsed: Value = serde_yaml_ng::from_str(&text).expect("config parses");
    parsed
        .get("servers")
        .cloned()
        .and_then(|value| value.as_mapping().cloned())
        .expect("servers mapping")
}

fn config_text(home: &TestHome) -> String {
    std::fs::read_to_string(home.config_path()).expect("servers.yaml exists")
}

/// An `$EDITOR` stand-in that records its arguments to `$MCPM_TEST_RECORD`.
fn install_fake_editor(root: &Path, body: &str) -> (PathBuf, PathBuf) {
    let record = root.join("editor-args.txt");
    let editor = root.join("fake-editor.sh");
    std::fs::write(&editor, format!("#!/bin/sh\n{body}\n")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = std::fs::metadata(&editor).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&editor, permissions).unwrap();
    (editor, record)
}

fn editor_env<'a>(
    cmd: &'a mut assert_cmd::Command,
    editor: &Path,
    record: &Path,
) -> &'a mut assert_cmd::Command {
    cmd.env("EDITOR", editor).env("MCPM_TEST_RECORD", record)
}

/// `mcpm add` in a uv-style project: the entry lands in the config with the
/// script's launch command, and the seeded template survives.
#[test]
fn add_registers_python_project_in_current_folder() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");
    let output = mcpm(&home, &project, &["add", "--yes"]);
    let text = output_text(&output);
    assert!(output.status.success(), "{text}");
    assert!(
        text.contains("Detected python MCP server project"),
        "{text}"
    );
    assert!(text.contains("Proposed entry for ~/.mcpm/servers.yaml:"), "{text}");
    assert!(
        text.contains(&format!(
            "Added 'email-mcp' to {}",
            home.config_path().display()
        )),
        "{text}"
    );
    let servers = servers_of(&home);
    let entry = servers.get("email-mcp").expect("email-mcp entry");
    assert_eq!(entry.get("command").and_then(Value::as_str), Some("uv"));
    let args = entry.get("args").expect("args").as_sequence().unwrap();
    let args: Vec<&str> = args.iter().filter_map(Value::as_str).collect();
    assert_eq!(args, ["run", "email-mcp"]);
    assert_eq!(
        entry.get("cwd").and_then(Value::as_str),
        Some(project.to_str().unwrap())
    );
    assert_eq!(entry.get("transport").and_then(Value::as_str), Some("stdio"));
    assert!(entry.get("url").is_none(), "stdio entry has no url");
    // The byte-preserving upsert keeps the seeded template's comments.
    assert!(config_text(&home).starts_with("# mcpm server configuration"));
}

/// A fresh home must work: `~/.mcpm/` is created when missing.
#[test]
fn add_creates_mcpm_dir_when_missing() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");
    assert!(!home.path().join(".mcpm").exists());
    let output = mcpm(&home, &project, &["add", "--yes"]);
    assert!(output.status.success(), "{}", output_text(&output));
    assert!(
        home.path().join(".mcpm").is_dir(),
        "~/.mcpm must be created when missing"
    );
    assert!(home.config_path().is_file());
}

/// `mcpm edit` hands the expanded config path to `$EDITOR`.
#[test]
fn edit_opens_editor_with_config_path() {
    let home = TestHome::new();
    home.write_config(&format!("servers:\n{}", http_server_yaml("alpha")));
    let root = tempfile::tempdir().unwrap();
    let (editor, record) =
        install_fake_editor(root.path(), "printf \"%s\\n\" \"$@\" > \"$MCPM_TEST_RECORD\"");
    let mut cmd = home.cmd();
    let output = editor_env(&mut cmd, &editor, &record)
        .args(["edit"])
        .output()
        .expect("run mcpm");
    assert!(output.status.success(), "{}", output_text(&output));
    let args_text = std::fs::read_to_string(&record).expect("$EDITOR was never invoked");
    let expected = home.config_path();
    assert!(
        args_text.contains(&expected.display().to_string()),
        "$EDITOR should receive the expanded config path {expected:?}, got: {args_text:?}"
    );
}

/// `add --yes` on a name that is already configured fails cleanly.
#[test]
fn add_yes_twice_fails_cleanly_on_collision() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");
    let first = mcpm(&home, &project, &["add", "--yes"]);
    assert!(first.status.success(), "{}", output_text(&first));
    let second = mcpm(&home, &project, &["add", "--yes"]);
    assert_clean_failure(&second, &["already configured", "rerun without --yes"]);
}

/// Overwriting replaces the existing entry instead of appending a duplicate.
#[test]
fn add_collision_overwrite_replaces_existing_entry() {
    let home = TestHome::new();
    home.write_config(
        "servers:\n  email-mcp:\n    command: old-cmd\n    transport: stdio\n",
    );
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");
    // "o" overwrites, then an empty answer takes the default "yes".
    let output = mcpm_with_stdin(&home, &project, &["add"], "o\n\n");
    assert!(output.status.success(), "{}", output_text(&output));
    let servers = servers_of(&home);
    let entry = servers.get("email-mcp").expect("email-mcp entry");
    assert_eq!(
        entry.get("command").and_then(Value::as_str),
        Some("uv"),
        "the old entry must be replaced, not kept"
    );
    assert_eq!(servers.len(), 1, "exactly one servers entry");
}

/// Renaming on collision adds the project under the new name.
#[test]
fn add_collision_rename_adds_under_new_name() {
    let home = TestHome::new();
    home.write_config(
        "servers:\n  email-mcp:\n    command: old-cmd\n    transport: stdio\n",
    );
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");
    // "r" renames, "fresh-name" is the new name, empty confirms.
    let output = mcpm_with_stdin(&home, &project, &["add"], "r\nfresh-name\n\n");
    assert!(output.status.success(), "{}", output_text(&output));
    let servers = servers_of(&home);
    let entry = servers.get("fresh-name").expect("fresh-name entry");
    assert_eq!(entry.get("command").and_then(Value::as_str), Some("uv"));
    assert!(
        servers.get("email-mcp").is_some(),
        "the existing entry stays untouched"
    );
}

/// Cancelling the collision prompt changes nothing.
#[test]
fn add_collision_cancel_changes_nothing() {
    let home = TestHome::new();
    let before = "servers:\n  email-mcp:\n    command: old-cmd\n    transport: stdio\n";
    home.write_config(before);
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");
    // Empty answer takes the default "c" (cancel).
    let output = mcpm_with_stdin(&home, &project, &["add"], "\n");
    assert!(output.status.success(), "{}", output_text(&output));
    assert!(output_text(&output).contains("Cancelled; nothing was changed."));
    assert_eq!(config_text(&home), before, "the config must be untouched");
}

/// Answering "n" at the confirmation cancels before anything is written.
#[test]
fn add_no_answer_cancels_before_writing() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");
    let output = mcpm_with_stdin(&home, &project, &["add"], "n\n");
    assert!(output.status.success(), "{}", output_text(&output));
    assert!(output_text(&output).contains("Cancelled; nothing was changed."));
    assert!(!home.path().join(".mcpm").exists(), "nothing was written");
}

/// An http transport in the server file yields transport http + a url.
#[test]
fn add_detects_http_transport() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let streamable = http_project(root.path(), "http-mcp", "transport=\"streamable-http\", port=9123");
    let sse = http_project(root.path(), "sse-mcp", "transport=\"sse\"");
    for project in [&streamable, &sse] {
        let output = mcpm(&home, project, &["add", "--yes"]);
        assert!(output.status.success(), "{}", output_text(&output));
    }
    let servers = servers_of(&home);
    let entry = servers.get("http-mcp").expect("http-mcp entry");
    assert_eq!(entry.get("transport").and_then(Value::as_str), Some("http"));
    assert_eq!(
        entry.get("url").and_then(Value::as_str),
        Some("http://127.0.0.1:9123/mcp")
    );
    let entry = servers.get("sse-mcp").expect("sse-mcp entry");
    assert_eq!(
        entry.get("url").and_then(Value::as_str),
        Some("http://127.0.0.1:8000/sse"),
        "sse defaults to port 8000 and the /sse path"
    );
}

/// An empty folder has no project to register.
#[test]
fn add_without_project_fails_cleanly() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let output = mcpm(&home, root.path(), &["add", "--yes"]);
    assert_clean_failure(
        &output,
        &["no mcp server project detected", "cd into the server's folder"],
    );
}

/// A project without an mcp/fastmcp dependency still registers, but warns.
#[test]
fn add_warns_without_mcp_dependency() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "plain-mcp", "\"requests\"");
    let output = mcpm(&home, &project, &["add", "--yes"]);
    let text = output_text(&output);
    assert!(output.status.success(), "{text}");
    assert!(
        text.contains("Warning: no mcp/fastmcp dependency found"),
        "{text}"
    );
}

/// With --yes and several launch candidates (no http marker), fail cleanly.
#[test]
fn add_yes_ambiguous_launch_fails_cleanly() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("multi-mcp");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(
        project.join("pyproject.toml"),
        "[project]\nname = \"multi-mcp\"\ndependencies = [\"mcp>=2.0\"]\n",
    )
    .unwrap();
    for name in ["alpha.py", "beta.py"] {
        std::fs::write(
            project.join(name),
            "if __name__ == \"__main__\":\n    pass\n",
        )
        .unwrap();
    }
    let project = std::fs::canonicalize(&project).unwrap();
    let output = mcpm(&home, &project, &["add", "--yes"]);
    assert_clean_failure(
        &output,
        &[
            "ambiguous launch command",
            "uv run python alpha.py",
            "uv run python beta.py",
            "rerun without --yes to choose",
        ],
    );
}

/// Without --yes the user picks a candidate by number.
#[test]
fn add_ambiguous_launch_choice_by_number() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("multi-mcp");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(
        project.join("pyproject.toml"),
        "[project]\nname = \"multi-mcp\"\ndependencies = [\"mcp>=2.0\"]\n",
    )
    .unwrap();
    for name in ["alpha.py", "beta.py"] {
        std::fs::write(
            project.join(name),
            "if __name__ == \"__main__\":\n    pass\n",
        )
        .unwrap();
    }
    let project = std::fs::canonicalize(&project).unwrap();
    // "2" picks beta.py, then an empty answer confirms.
    let output = mcpm_with_stdin(&home, &project, &["add"], "2\n\n");
    let text = output_text(&output);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("Several launch commands are possible:"), "{text}");
    let servers = servers_of(&home);
    let entry = servers.get("multi-mcp").expect("multi-mcp entry");
    let args = entry.get("args").expect("args").as_sequence().unwrap();
    let args: Vec<&str> = args.iter().filter_map(Value::as_str).collect();
    assert_eq!(args, ["run", "python", "beta.py"]);
}

/// With no candidates, the user types the launch command.
#[test]
fn add_typed_command_when_none_found() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("bare-mcp");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(
        project.join("pyproject.toml"),
        "[project]\nname = \"bare-mcp\"\ndependencies = [\"mcp>=2.0\"]\n",
    )
    .unwrap();
    let project = std::fs::canonicalize(&project).unwrap();
    // Type the command, then an empty answer confirms.
    let output = mcpm_with_stdin(&home, &project, &["add"], "my-cmd --flag\n\n");
    let text = output_text(&output);
    assert!(output.status.success(), "{text}");
    assert!(
        text.contains("No launch command found. What command starts the server?"),
        "{text}"
    );
    let servers = servers_of(&home);
    let entry = servers.get("bare-mcp").expect("bare-mcp entry");
    assert_eq!(entry.get("command").and_then(Value::as_str), Some("my-cmd"));
    let args = entry.get("args").expect("args").as_sequence().unwrap();
    let args: Vec<&str> = args.iter().filter_map(Value::as_str).collect();
    assert_eq!(args, ["--flag"]);
}

/// A typed command with unbalanced quotes fails with the shlex error.
#[test]
fn add_typed_command_rejects_unbalanced_quotes() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("bare-mcp");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(
        project.join("pyproject.toml"),
        "[project]\nname = \"bare-mcp\"\ndependencies = [\"mcp>=2.0\"]\n",
    )
    .unwrap();
    let project = std::fs::canonicalize(&project).unwrap();
    let output = mcpm_with_stdin(&home, &project, &["add"], "it's\n");
    assert_clean_failure(&output, &["invalid command", "no closing quotation"]);
}

/// With --yes and no candidates, fail cleanly instead of hanging.
#[test]
fn add_yes_without_launch_command_fails_cleanly() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("bare-mcp");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(
        project.join("pyproject.toml"),
        "[project]\nname = \"bare-mcp\"\ndependencies = [\"mcp>=2.0\"]\n",
    )
    .unwrap();
    let project = std::fs::canonicalize(&project).unwrap();
    let output = mcpm(&home, &project, &["add", "--yes"]);
    assert_clean_failure(
        &output,
        &["no launch command found", "rerun without --yes to enter one"],
    );
}

/// A name that a plain scalar would not survive is quoted as a YAML key.
#[test]
fn add_quotes_numeric_server_name() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");
    let output = mcpm(&home, &project, &["add", "--yes", "123"]);
    let text = output_text(&output);
    assert!(output.status.success(), "{text}");
    assert!(
        config_text(&home).contains("\"123\":"),
        "the key must be quoted: {}",
        config_text(&home)
    );
    let servers = servers_of(&home);
    let entry = servers.get("123").expect("quoted \"123\" key");
    assert_eq!(entry.get("command").and_then(Value::as_str), Some("uv"));
}

/// A typed command starting with `#` is single-quoted, like PyYAML.
#[test]
fn add_typed_command_scalar_is_quoted_like_pyyaml() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("bare-mcp");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(
        project.join("pyproject.toml"),
        "[project]\nname = \"bare-mcp\"\ndependencies = [\"mcp>=2.0\"]\n",
    )
    .unwrap();
    let project = std::fs::canonicalize(&project).unwrap();
    // '#tag' stays one token thanks to the quotes, then empty confirms.
    let output = mcpm_with_stdin(&home, &project, &["add"], "'#tag'\n\n");
    assert!(output.status.success(), "{}", output_text(&output));
    assert!(
        config_text(&home).contains("command: '#tag'"),
        "the comment-looking command must be single-quoted: {}",
        config_text(&home)
    );
    let servers = servers_of(&home);
    let entry = servers.get("bare-mcp").expect("bare-mcp entry");
    assert_eq!(entry.get("command").and_then(Value::as_str), Some("#tag"));
}

/// An `$EDITOR` that cannot be split fails cleanly.
#[test]
fn edit_invalid_editor_fails_cleanly() {
    let home = TestHome::new();
    let output = home.cmd().env("EDITOR", "it's").args(["edit"]).output().expect("run mcpm");
    assert_clean_failure(&output, &["invalid editor", "no closing quotation"]);
}

/// A failing editor surfaces its exit status.
#[test]
fn edit_reports_editor_exit_status() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let (editor, _record) = install_fake_editor(root.path(), "exit 3");
    let output = home.cmd().env("EDITOR", &editor).args(["edit"]).output().expect("run mcpm");
    assert_clean_failure(&output, &["exited with status 3"]);
}

/// Answering "e" at the confirmation opens the editor after the write.
#[test]
fn add_edit_answer_opens_editor_after_write() {
    let home = TestHome::new();
    let root = tempfile::tempdir().unwrap();
    let project = python_project(root.path(), "email-mcp", "\"mcp>=2.0\"");
    let (editor, record) =
        install_fake_editor(root.path(), "printf \"%s\\n\" \"$@\" > \"$MCPM_TEST_RECORD\"");
    // Empty-ish flow: "e" edits afterwards, no confirmation needed after.
    let mut cmd = home.cmd();
    let output = editor_env(&mut cmd, &editor, &record)
        .current_dir(&project)
        .args(["add"])
        .write_stdin("e\n")
        .output()
        .expect("run mcpm");
    assert!(output.status.success(), "{}", output_text(&output));
    let args_text = std::fs::read_to_string(&record).expect("$EDITOR was never invoked");
    assert!(
        args_text.contains(&home.config_path().display().to_string()),
        "$EDITOR should receive the config path, got: {args_text:?}"
    );
    assert!(servers_of(&home).get("email-mcp").is_some());
}
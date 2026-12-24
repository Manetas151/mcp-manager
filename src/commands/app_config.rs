//! Writing a server definition into the MCP config files of other apps —
//! OpenCode, Claude Desktop, and Claude Code — used by `mcpm add` with
//! `--opencode` / `--claude` / `--claudecode`.
//!
//! All files are merged, never regenerated: the existing JSON is parsed
//! (a clean error mentioning the path when the file is not valid JSON),
//! the entry for this server name is set or overwritten, and every other
//! key and entry is preserved. The result is pretty-printed with a
//! 2-space indent and a trailing newline.
//!
//! Shapes (verified against the current app docs):
//!
//! - OpenCode (`~/.config/opencode/opencode.json`): servers live under
//!   `mcp.servers.<name>`. Local servers carry a `command` argv array and
//!   support a native `cwd` field; `environment` carries env vars. There
//!   is no `enabled` field — servers connect unless `disabled: true` is
//!   set. Remote servers are `{"type": "remote", "url": ...}`.
//! - Claude Desktop (`~/Library/Application Support/Claude/claude_desktop_config.json`):
//!   servers live under `mcpServers.<name>`. The file is stdio-only:
//!   entries are `{"command", "args", "env"}` with no cwd field, so a
//!   server cwd is folded into an `sh -c` launch to survive. Remote
//!   (http) servers are rejected before any write — they belong in
//!   Claude Desktop's Connectors UI (`ensure_claude_desktop_supported`).
//! - Claude Code (`~/.claude.json`, the user-scope file `claude mcp add
//!   --scope user` writes to): servers live under the top-level
//!   `mcpServers.<name>` — the same entry shape as Claude Desktop (this
//!   file holds a lot of other Claude Code state, which is preserved).

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use serde_json::{Map, Value, json};

use crate::config::{self, Server};

/// OpenCode's global config file: `~/.config/opencode/opencode.json`.
pub fn opencode_config_path() -> PathBuf {
    config::home_dir()
        .join(".config")
        .join("opencode")
        .join("opencode.json")
}

/// Claude Desktop's config file (macOS):
/// `~/Library/Application Support/Claude/claude_desktop_config.json`.
pub fn claude_config_path() -> PathBuf {
    config::home_dir()
        .join("Library")
        .join("Application Support")
        .join("Claude")
        .join("claude_desktop_config.json")
}

/// Claude Code's user-scope config file: `~/.claude.json` (the file
/// `claude mcp add --scope user` writes to).
pub fn claude_code_config_path() -> PathBuf {
    config::home_dir().join(".claude.json")
}

/// `$HOME`-relative display of `path` (`~/...` under the home folder).
pub(crate) fn home_relative(path: &Path) -> String {
    match path.strip_prefix(config::home_dir()) {
        Ok(rest) if !rest.as_os_str().is_empty() => format!("~/{}", rest.display()),
        _ => path.display().to_string(),
    }
}

/// Write `server` into OpenCode's global config, merging with the file.
pub fn write_opencode(server: &Server) -> Result<()> {
    let path = opencode_config_path();
    set_entry(&path, &["mcp", "servers"], &server.name, opencode_entry(server))?;
    println!(
        "Added '{}' to opencode config ({})",
        server.name,
        home_relative(&path)
    );
    Ok(())
}

/// Write `server` into Claude Desktop's config, merging with the file.
pub fn write_claude(server: &Server) -> Result<()> {
    let path = claude_config_path();
    set_entry(&path, &["mcpServers"], &server.name, claude_entry(server))?;
    println!(
        "Added '{}' to Claude Desktop config ({})",
        server.name,
        home_relative(&path)
    );
    Ok(())
}

/// Claude Desktop's config file is stdio-only: remote (http) servers are
/// rejected there with a clean, actionable error — remote servers live in
/// Claude Desktop's Connectors UI, which mcpm cannot write. Called before
/// any write in both `mcpm add` usages that pass `--claude`.
pub fn ensure_claude_desktop_supported(server: &Server) -> Result<()> {
    if server.transport == "http" {
        bail!(
            "Claude Desktop does not support remote (http) MCP servers in {}; \
add them via Connectors in Claude Desktop, or use a stdio server",
            home_relative(&claude_config_path())
        );
    }
    Ok(())
}

/// Write `server` into Claude Code's user config (`~/.claude.json`),
/// merging with the file. The entry shape matches Claude Desktop's (same
/// `claude_entry` builder), so the cwd sh-wrap is shared.
pub fn write_claude_code(server: &Server) -> Result<()> {
    let path = claude_code_config_path();
    set_entry(&path, &["mcpServers"], &server.name, claude_entry(server))?;
    println!(
        "Added '{}' to claude code config ({})",
        server.name,
        home_relative(&path)
    );
    Ok(())
}

/// The OpenCode `mcp.servers` entry for a server.
fn opencode_entry(server: &Server) -> Value {
    if server.transport == "http" {
        return remote_entry(server, "remote");
    }
    let (command, args, cwd) = launch_spec(server, true);
    let mut argv = vec![command];
    argv.extend(args);
    let mut entry = Map::new();
    entry.insert("type".to_string(), json!("local"));
    entry.insert("command".to_string(), json!(argv));
    if let Some(cwd) = cwd {
        entry.insert("cwd".to_string(), json!(cwd));
    }
    if !server.env.is_empty() {
        entry.insert("environment".to_string(), env_object(&server.env));
    }
    Value::Object(entry)
}

/// The Claude Desktop / Claude Code `mcpServers` entry for a server (the
/// two apps share this shape).
fn claude_entry(server: &Server) -> Value {
    if server.transport == "http" {
        return remote_entry(server, "http");
    }
    let (command, args, _cwd) = launch_spec(server, false);
    let mut entry = Map::new();
    entry.insert("command".to_string(), json!(command));
    entry.insert("args".to_string(), json!(args));
    if !server.env.is_empty() {
        entry.insert("env".to_string(), env_object(&server.env));
    }
    Value::Object(entry)
}

/// The remote (http transport) entry, with the app's own `type` value.
fn remote_entry(server: &Server, kind: &str) -> Value {
    // config validation guarantees a url for transport http.
    json!({ "type": kind, "url": server.url.clone().unwrap_or_default() })
}

/// The launch command for a stdio server, with the cwd strategy applied.
///
/// Returns `(command, args, cwd)`. When the target app supports a native
/// `cwd` field (OpenCode), the cwd passes through untouched; otherwise
/// (Claude Desktop and Claude Code) it is folded into a shell launch —
/// `sh -c "cd '<cwd>' && exec '<command>' '<arg>' ..."` with POSIX
/// single-quote escaping — so the working directory survives.
fn launch_spec(server: &Server, native_cwd: bool) -> (String, Vec<String>, Option<String>) {
    let Some(cwd) = server.cwd.as_deref() else {
        return (server.command.clone(), server.args.clone(), None);
    };
    if native_cwd {
        return (server.command.clone(), server.args.clone(), Some(cwd.to_string()));
    }
    let script = format!(
        "cd {} && exec {}",
        sh_single_quoted(cwd),
        std::iter::once(server.command.as_str())
            .chain(server.args.iter().map(String::as_str))
            .map(sh_single_quoted)
            .collect::<Vec<String>>()
            .join(" ")
    );
    ("sh".to_string(), vec!["-c".to_string(), script], None)
}

/// POSIX single-quoting of one word: `'...'` with embedded `'` written as
/// `'\''`.
fn sh_single_quoted(word: &str) -> String {
    format!("'{}'", word.replace('\'', "'\\''"))
}

/// The env mapping as a JSON object, keeping the config's key order.
fn env_object(env: &indexmap::IndexMap<String, String>) -> Value {
    Value::Object(
        env.iter()
            .map(|(key, value)| (key.clone(), json!(value)))
            .collect(),
    )
}

/// The JSON document at `path`: `{}` when missing (or empty), a clean
/// error mentioning the path when it is not valid JSON.
fn load_document(path: &Path) -> Result<Value> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(json!({})),
        Err(err) => bail!("cannot read {}: {}", path.display(), err),
    };
    if text.trim().is_empty() {
        // An empty placeholder file counts as an empty document.
        return Ok(json!({}));
    }
    serde_json::from_str(&text).map_err(|err| {
        anyhow!(
            "{} is not valid JSON ({err}); fix the file first",
            path.display()
        )
    })
}

/// Set `name` under the nested object `keys` in the JSON document at
/// `path`, creating missing containers and preserving everything else.
fn set_entry(path: &Path, keys: &[&str], name: &str, entry: Value) -> Result<()> {
    let mut document = load_document(path)?;
    let mut node = document.as_object_mut().ok_or_else(|| {
        anyhow!(
            "{}: the top level is not a JSON object; fix the file first",
            path.display()
        )
    })?;
    for &key in keys {
        if node.get(key).is_some_and(|value| !value.is_object() && !value.is_null()) {
            let found = json_type_name(node.get(key).expect("just checked"));
            bail!(
                "{}: '{key}' is not a JSON object (found {found}); fix the file first",
                path.display()
            );
        }
        if !matches!(node.get(key), Some(Value::Object(_))) {
            node.insert(key.to_string(), Value::Object(Map::new()));
        }
        node = node
            .get_mut(key)
            .and_then(Value::as_object_mut)
            .expect("container is an object");
    }
    node.insert(name.to_string(), entry);
    save_document(path, &document)
}

/// Write `document` to `path` (creating parent directories), pretty-printed
/// with 2-space indent and a trailing newline.
fn save_document(path: &Path, document: &Value) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    let mut text =
        serde_json::to_string_pretty(document).context("cannot serialize the config")?;
    text.push('\n');
    std::fs::write(path, text).with_context(|| format!("cannot write {}", path.display()))
}

/// `serde_json` value type name for error messages.
fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}
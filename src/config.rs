//! Loading and validation of `~/.mcpm/servers.yaml`.
//!
//! The YAML configuration maps server names to their definitions:
//!
//! ```yaml
//! servers:
//!   filesystem:
//!     command: npx
//!     args: ["-y", "@modelcontextprotocol/server-filesystem", "/Users/me"]
//!     transport: stdio
//!   my-api:
//!     command: python
//!     args: ["server.py", "--port", "8123"]
//!     cwd: /Users/me/code/my-api
//!     env: { API_KEY: "abc" }
//!     transport: http
//!     url: http://localhost:8123/mcp
//! ```
//!
//! [`load_config`] turns that document into [`Server`] objects and returns a
//! clear, actionable error for every malformed case the spec calls out:
//! unparseable YAML, a non-mapping document, a server entry that is not a
//! mapping, a missing `command`, a non-list `args`, an unknown `transport`
//! value, or an `http` server without a `url`. An absent config file simply
//! yields no servers.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use indexmap::IndexMap;
use serde_yaml_ng::Value;

pub const VALID_TRANSPORTS: [&str; 2] = ["stdio", "http"];
pub const DEFAULT_TRANSPORT: &str = "stdio";

/// One server entry from `servers.yaml`.
///
/// `cwd` has `~` expanded at load time; `args`/`env` default to empty.
/// `url` is only meaningful when `transport == "http"`.
#[derive(Debug, Clone)]
pub struct Server {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: IndexMap<String, String>,
    pub transport: String,
    pub url: Option<String>,
}

/// `~/.mcpm/servers.yaml` with `~` expanded at call time.
pub fn config_path() -> PathBuf {
    home_dir().join(".mcpm").join("servers.yaml")
}

/// `$HOME` (empty string when unset — tests always set it).
pub fn home_dir() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default())
}

/// Load and validate the server configuration.
///
/// Returns entries in the order they appear in the file. A missing file is
/// not an error (it yields an empty map); anything malformed is an error.
pub fn load_config() -> Result<IndexMap<String, Server>> {
    load_config_at(&config_path())
}

fn load_config_at(path: &Path) -> Result<IndexMap<String, Server>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(IndexMap::new());
        }
        Err(err) => {
            bail!("Cannot read config file {}: {}", path.display(), err);
        }
    };
    let document: Value = serde_yaml_ng::from_str(&text).map_err(|err| {
        anyhow::anyhow!(
            "Invalid config: failed to parse YAML in {}: {}",
            path.display(),
            err
        )
    })?;
    let raw_servers = extract_servers(&document, path)?;
    let mut servers = IndexMap::new();
    for (name, entry) in raw_servers {
        let server = parse_server(&name, entry)?;
        servers.insert(name, server);
    }
    Ok(servers)
}

/// Return the named server, or a clear unknown-name error.
pub fn get_server<'a>(
    servers: &'a IndexMap<String, Server>,
    name: &str,
) -> Result<&'a Server> {
    servers.get(name).ok_or_else(|| {
        let known = if servers.is_empty() {
            "none".to_string()
        } else {
            let mut names: Vec<&str> = servers.keys().map(String::as_str).collect();
            names.sort();
            names.join(", ")
        };
        anyhow::anyhow!(
            "Unknown server '{name}'. Configured servers: {known}."
        )
    })
}

/// Pull the `servers` mapping out of the top-level document, preserving the
/// file's entry order.
fn extract_servers<'a>(
    document: &'a Value,
    path: &Path,
) -> Result<Vec<(String, &'a Value)>> {
    match document {
        Value::Null => Ok(Vec::new()),
        Value::Mapping(map) => {
            let servers = map
                .iter()
                .find(|(key, _)| key.as_str() == Some("servers"))
                .map(|(_, value)| value);
            match servers {
                None | Some(Value::Null) => Ok(Vec::new()),
                // Python accepts any hashable key (its `servers` dict keeps
                // the original key type, so e.g. an int key is simply not
                // found by a string lookup); a non-string key is therefore
                // coerced to its Python-str-like text instead of failing.
                Some(Value::Mapping(inner)) => Ok(inner
                    .iter()
                    .map(|(key, value)| (stringify(key), value))
                    .collect()),
                Some(other) => bail!(
                    "Invalid config schema: 'servers' in {} must be a mapping, got {}.",
                    path.display(),
                    type_name(other)
                ),
            }
        }
        other => bail!(
            "Invalid config schema: {} must contain a top-level mapping, got {}.",
            path.display(),
            type_name(other)
        ),
    }
}

/// Validate one server entry and build its [`Server`].
fn parse_server(name: &str, entry: &Value) -> Result<Server> {
    let map = match entry {
        Value::Mapping(map) => map,
        other => bail!(
            "Server '{name}' must be a mapping with a 'command' field, got {}.",
            type_name(other)
        ),
    };
    let get = |key: &str| map.iter().find(|(k, _)| k.as_str() == Some(key)).map(|(_, v)| v);

    let command = match get("command") {
        Some(Value::String(command)) if !command.is_empty() => command.clone(),
        _ => bail!("Server '{name}' is missing required field 'command'."),
    };
    let transport = parse_transport(name, get("transport").unwrap_or(&Value::String(
        DEFAULT_TRANSPORT.to_string(),
    )))?;
    let url = parse_url(name, get("url").unwrap_or(&Value::Null), &transport)?;
    Ok(Server {
        name: name.to_string(),
        command,
        args: parse_args(name, get("args").unwrap_or(&Value::Null))?,
        cwd: parse_cwd(name, get("cwd").unwrap_or(&Value::Null))?,
        env: parse_env(name, get("env").unwrap_or(&Value::Null))?,
        transport,
        url,
    })
}

fn parse_args(name: &str, raw: &Value) -> Result<Vec<String>> {
    match raw {
        Value::Null => Ok(Vec::new()),
        Value::Sequence(items) => Ok(items
            .iter()
            .map(|item| stringify(item))
            .collect()),
        other => bail!(
            "Server '{name}' has invalid 'args': expected a list, got {}.",
            type_name(other)
        ),
    }
}

fn parse_cwd(name: &str, raw: &Value) -> Result<Option<String>> {
    match raw {
        Value::Null => Ok(None),
        Value::String(raw) if !raw.is_empty() => Ok(Some(expanduser(raw))),
        _ => bail!("Server '{name}' has invalid 'cwd': expected a path string."),
    }
}

fn parse_env(name: &str, raw: &Value) -> Result<IndexMap<String, String>> {
    match raw {
        Value::Null => Ok(IndexMap::new()),
        Value::Mapping(map) => {
            let mut env = IndexMap::new();
            for (key, value) in map.iter() {
                env.insert(stringify(key), stringify(value));
            }
            Ok(env)
        }
        _ => bail!("Server '{name}' has invalid 'env': expected a mapping."),
    }
}

fn parse_transport(name: &str, raw: &Value) -> Result<String> {
    match raw {
        Value::String(raw) if VALID_TRANSPORTS.contains(&raw.as_str()) => Ok(raw.clone()),
        other => bail!(
            "Server '{name}' has invalid transport {}: expected one of {}.",
            py_repr(other),
            VALID_TRANSPORTS.join(", ")
        ),
    }
}

fn parse_url(name: &str, raw: &Value, transport: &str) -> Result<Option<String>> {
    if transport == "http" && !matches!(raw, Value::String(url) if !url.is_empty()) {
        bail!("Server '{name}' uses transport 'http' but is missing 'url'.");
    }
    match raw {
        Value::String(url) => Ok(Some(url.clone())),
        _ => Ok(None),
    }
}

/// Expand a leading `~` to `$HOME` (matching `os.path.expanduser`); unlike
/// Python, a `~user` form is not resolved to that user's home.
fn expanduser(raw: &str) -> String {
    let home = home_dir();
    if raw == "~" {
        return home.display().to_string();
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return format!("{}/{}", home.display(), rest);
    }
    raw.to_string()
}

/// Best-effort `str(item)` coercion of a YAML value, matching Python.
fn stringify(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => {
            match number.as_i64() {
                Some(int) => int.to_string(),
                None => number.as_f64().map(format_float).unwrap_or_default(),
            }
        }
        Value::String(text) => text.clone(),
        Value::Sequence(items) => {
            let inner: Vec<String> = items.iter().map(py_repr).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Mapping(map) => {
            let inner: Vec<String> = map
                .iter()
                .map(|(key, value)| format!("{}: {}", py_repr(key), py_repr(value)))
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
        // Python's safe_load never yields tagged values; render the tagged
        // value as if its tag were not there.
        Value::Tagged(tagged) => stringify(&tagged.value),
    }
}

/// Python-ish `repr(value)`: what `str()` shows for container elements
/// (Python reprs the strings inside containers, quoted).
fn py_repr(value: &Value) -> String {
    match value {
        Value::String(text) => py_str_repr(text),
        other => stringify(other),
    }
}

/// Python's `repr()` for a string: single quotes, or double quotes when the
/// text holds a single quote but no double quote.
fn py_str_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c == '\u{7f}' => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

fn format_float(value: f64) -> String {
    // Python's str() keeps a ".0" for whole floats.
    if value == value.trunc() && value.is_finite() {
        format!("{value:.1}")
    } else {
        format!("{value}")
    }
}

/// Python-ish `type(value).__name__` for YAML values.
fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) => {
            if number.is_i64() || number.is_u64() {
                "int"
            } else {
                "float"
            }
        }
        Value::String(_) => "str",
        Value::Sequence(_) => "list",
        Value::Mapping(_) => "dict",
        Value::Tagged(_) => "tag",
    }
}
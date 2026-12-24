//! `mcpm add` — detect the MCP server project in the current folder,
//! propose a `servers.yaml` entry, and (after confirmation) write it with a
//! byte-preserving text upsert.
//!
//! With `--opencode`/`--claude`/`--claudecode` the same server definition is
//! additionally written into that app's MCP config (see
//! [`crate::commands::app_config`]); from a folder that is not a server
//! project, `mcpm add NAME --opencode` copies an already-configured server
//! into the app config(s) only.
//!
//! Ported from the Python CLI's `add` command (cli.py): project detection
//! (`pyproject.toml` / `package.json`), launch-candidate ranking, http
//! transport detection, name sanitization with collision handling, the
//! PyYAML-compatible entry rendering, and the targeted upsert that keeps
//! comments and the user's formatting alive. Also owns the shared helpers
//! `mcpm edit` needs: the config seeding, `$EDITOR` handling, and the
//! shlex-compatible splitter.
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use regex::Regex;

use crate::commands::app_config;
use crate::config;

/// Marker files `add` inspects in the current folder.
const PYPROJECT_MARKER: &str = "pyproject.toml";
const PACKAGE_MARKER: &str = "package.json";
/// Python packages whose presence marks a pyproject.toml as an MCP server.
const MCP_PYTHON_PACKAGES: [&str; 2] = ["mcp", "fastmcp"];
/// Used only on non-macOS systems when `$EDITOR` is unset.
pub(crate) const DEFAULT_EDITOR: &str = "vi";

/// Seed text for `add`/`edit` when the config file does not exist yet.
/// Everything is commented out, so it parses as an empty document (no
/// servers). Copied byte-for-byte from the Python CLI's `_CONFIG_TEMPLATE`.
const CONFIG_TEMPLATE: &str = "\
# mcpm server configuration (~/.mcpm/servers.yaml).
#
# servers:
#   filesystem:
#     command: npx
#     args: [\"-y\", \"@modelcontextprotocol/server-filesystem\", \"/Users/me/projects\"]
#     transport: stdio
#   my-api:
#     command: python
#     args: [\"server.py\", \"--port\", \"8123\"]
#     cwd: ~/code/my-api
#     env: { API_KEY: \"abc\" }
#     transport: http
#     url: http://localhost:8123/mcp
";

/// Transports that make a Python server speak http, mapped to the default
/// url path of the mcp Python SDK.
fn http_transport_path(transport: &str) -> Option<&'static str> {
    match transport {
        "streamable-http" | "http" => Some("/mcp"),
        "sse" => Some("/sse"),
        _ => None,
    }
}

/// Normalize a requirement string like `mcp>=2.3` to `mcp`.
fn package_name(raw: &str) -> String {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]*").expect("valid regex"));
    re.captures(raw.trim())
        .map(|captured| captured[0].to_lowercase().replace('_', "-"))
        .unwrap_or_default()
}

/// True when the pyproject declares the mcp/fastmcp SDK as a dependency.
fn python_mcp_dependency(pyproject: &toml::Value) -> bool {
    let mut raw: Vec<String> = Vec::new();
    if let Some(project) = pyproject.as_table().and_then(|table| table.get("project")) {
        if let Some(project) = project.as_table() {
            if let Some(deps) = project.get("dependencies").and_then(|value| value.as_array()) {
                raw.extend(string_items(deps));
            }
            if let Some(optional) = project
                .get("optional-dependencies")
                .and_then(|value| value.as_table())
            {
                for values in optional.values() {
                    if let Some(list) = values.as_array() {
                        raw.extend(string_items(list));
                    }
                }
            }
        }
    }
    if let Some(groups) = pyproject
        .as_table()
        .and_then(|table| table.get("dependency-groups"))
        .and_then(|value| value.as_table())
    {
        for values in groups.values() {
            if let Some(list) = values.as_array() {
                raw.extend(string_items(list));
            }
        }
    }
    raw.iter()
        .any(|dep| MCP_PYTHON_PACKAGES.contains(&package_name(dep).as_str()))
}

/// String elements of a TOML array (non-strings are skipped, matching the
/// Python `str(dep)` coercion which can never equal `mcp`/`fastmcp`).
fn string_items(list: &[toml::Value]) -> Vec<String> {
    list.iter()
        .filter_map(|value| value.as_str().map(String::from))
        .collect()
}

/// Find an `mcp.run(transport=..., port=...)` call in the given files.
///
/// Returns `(transport, port)` for the first http-style transport found
/// (`streamable-http`, `http` or `sse`); the port defaults to 8000 when the
/// call does not pass one. The port stays the matched digit string — it is
/// only ever formatted into the url, and Python's `int()` is unbounded.
fn scan_http_endpoint(paths: &[PathBuf]) -> Option<(String, String)> {
    static TRANSPORT_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static PORT_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let transport_re = TRANSPORT_RE.get_or_init(|| {
        Regex::new(r#"transport\s*=\s*["']([A-Za-z0-9_-]+)["]"#).expect("valid regex")
    });
    let port_re = PORT_RE.get_or_init(|| Regex::new(r"port\s*=\s*(\d+)").expect("valid regex"));
    for path in paths {
        // Python reads with errors="replace"; from_utf8_lossy matches that.
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        for captured in transport_re.captures_iter(&text) {
            let transport = &captured[1];
            if http_transport_path(transport).is_none() {
                continue;
            }
            // A ±300-character window around the transport match, exactly
            // like the Python slice `text[start-300:end+300]`.
            let chars: Vec<char> = text.chars().collect();
            let match_start = text[..captured.get(0)?.start()].chars().count();
            let match_end = text[..captured.get(0)?.end()].chars().count();
            let window_start = match_start.saturating_sub(300);
            let window_end = (match_end + 300).min(chars.len());
            let window: String = chars[window_start..window_end].iter().collect();
            let port = port_re
                .captures(&window)
                .map_or_else(|| "8000".to_string(), |captured| captured[1].to_string());
            return Some((transport.to_string(), port));
        }
    }
    None
}

/// Source files a `module:function` script target can point at.
fn script_module_paths(project_dir: &Path, target: &str) -> Vec<PathBuf> {
    let module = target.split(':').next().unwrap_or("").trim();
    if module.is_empty() {
        return Vec::new();
    }
    let relative = module.replace('.', "/");
    let paths = [
        project_dir.join(format!("{relative}.py")),
        project_dir.join(&relative).join("__init__.py"),
        project_dir.join("src").join(format!("{relative}.py")),
        project_dir.join("src").join(relative).join("__init__.py"),
    ];
    paths.into_iter().filter(|path| path.is_file()).collect()
}

/// Launch candidates for a Python MCP server project, best guess first.
///
/// Each candidate is `(argv, source files)`: the source files are the ones
/// most likely to hold the server's `mcp.run(...)` call, so the caller can
/// detect an http transport. Top-level files that actually run a server come
/// first — `[project.scripts]` can be a bare `uv init` stub — and among them
/// the ones with an http transport marker lead.
fn python_launch_candidates(
    project_dir: &Path,
    pyproject: &toml::Value,
) -> Vec<(Vec<String>, Vec<PathBuf>)> {
    let mut candidates: Vec<(Vec<String>, Vec<PathBuf>)> = Vec::new();
    let mut seen: Vec<String> = Vec::new();

    let remember = |candidates: &mut Vec<(Vec<String>, Vec<PathBuf>)>,
                        seen: &mut Vec<String>,
                        argv: Vec<String>,
                        files: Vec<PathBuf>| {
        let key = argv.join("\u{0}");
        if !seen.contains(&key) {
            seen.push(key);
            candidates.push((argv, files));
        }
    };

    let mut main_files: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(project_dir) {
        let mut py_files: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "py"))
            .collect();
        py_files.sort();
        for path in &py_files {
            let Ok(bytes) = std::fs::read(path) else {
                continue;
            };
            let text = String::from_utf8_lossy(&bytes);
            if text.contains("__main__") {
                main_files.push(path.clone());
            }
        }
    }

    let http_files: Vec<&PathBuf> = main_files
        .iter()
        .filter(|path| scan_http_endpoint(&[(*path).clone()]).is_some())
        .collect();
    for path in &http_files {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        remember(
            &mut candidates,
            &mut seen,
            vec!["uv".into(), "run".into(), "python".into(), name],
            vec![(*path).clone()],
        );
    }
    for path in &main_files {
        if http_files.iter().any(|http| *http == path) {
            continue;
        }
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        remember(
            &mut candidates,
            &mut seen,
            vec!["uv".into(), "run".into(), "python".into(), name],
            vec![path.clone()],
        );
    }

    if let Some(project) = pyproject
        .as_table()
        .and_then(|table| table.get("project"))
        .and_then(|value| value.as_table())
    {
        if let Some(scripts) = project.get("scripts").and_then(|value| value.as_table()) {
            // `toml` tables are sorted by key, matching `sorted(scripts)`.
            for (script, target) in scripts {
                let mut files = Vec::new();
                if let Some(target) = target.as_str() {
                    files = script_module_paths(project_dir, target);
                }
                remember(
                    &mut candidates,
                    &mut seen,
                    vec!["uv".into(), "run".into(), script.clone()],
                    files,
                );
            }
        }
    }
    candidates
}

/// True when package.json depends on an @modelcontextprotocol/* package.
fn node_mcp_dependency(package: &serde_json::Value) -> bool {
    for field in [
        "dependencies",
        "devDependencies",
        "optionalDependencies",
        "peerDependencies",
    ] {
        if let Some(deps) = package.get(field).and_then(|value| value.as_object()) {
            if deps.keys().any(|name| name.starts_with("@modelcontextprotocol/")) {
                return true;
            }
        }
    }
    false
}

/// Absolute path for a package.json path field, resolving symlinks like
/// Python's `Path.resolve()` (falls back to a normalized join when the
/// target does not exist).
fn resolved_project_path(project_dir: &Path, rel: &str) -> String {
    let joined = project_dir.join(rel);
    if let Ok(canonical) = joined.canonicalize() {
        return canonical.display().to_string();
    }
    let mut normalized = PathBuf::new();
    for component in joined.components() {
        match component {
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other),
        }
    }
    normalized.display().to_string()
}

/// Launch commands for a Node MCP server project, best guess first.
fn node_launch_candidates(project_dir: &Path, package: &serde_json::Value) -> Vec<Vec<String>> {
    let mut commands: Vec<Vec<String>> = Vec::new();
    let remember = |commands: &mut Vec<Vec<String>>, argv: Vec<String>| {
        if !commands.contains(&argv) {
            commands.push(argv);
        }
    };

    let mut declared: Vec<String> = Vec::new();
    match package.get("bin") {
        Some(serde_json::Value::String(bin)) => declared.push(bin.clone()),
        Some(serde_json::Value::Object(map)) => {
            declared.extend(
                map.values()
                    .filter_map(|value| value.as_str().map(String::from)),
            );
        }
        _ => {}
    }
    for rel in &declared {
        let rel = rel.trim();
        if !rel.is_empty() {
            remember(
                &mut commands,
                vec!["node".into(), resolved_project_path(project_dir, rel)],
            );
        }
    }
    if let Some(main) = package.get("main").and_then(|value| value.as_str()) {
        let main = main.trim();
        if !main.is_empty() && project_dir.join(main).is_file() {
            remember(
                &mut commands,
                vec!["node".into(), resolved_project_path(project_dir, main)],
            );
        }
    }
    for rel in ["dist/index.js", "index.js", "build/index.js"] {
        if project_dir.join(rel).is_file() {
            remember(&mut commands, vec!["node".into(), rel.into()]);
        }
    }
    if project_dir.join("src").join("index.ts").is_file() {
        remember(
            &mut commands,
            vec!["npx".into(), "tsx".into(), "src/index.ts".into()],
        );
    }
    if let Some(scripts) = package.get("scripts").and_then(|value| value.as_object()) {
        if let Some(start) = scripts.get("start") {
            if !is_json_falsy(start) {
                remember(&mut commands, vec!["npm".into(), "start".into()]);
            }
        }
    }
    commands
}

/// Python-truthiness for a JSON value (null/false/0/"" are falsy).
fn is_json_falsy(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Null => true,
        serde_json::Value::Bool(flag) => !*flag,
        serde_json::Value::Number(number) => number.as_f64() == Some(0.0),
        serde_json::Value::String(text) => text.is_empty(),
        _ => false,
    }
}

/// What `add` found in the current folder.
struct Detection {
    /// `""`, `"python"` or `"node"`.
    kind: &'static str,
    /// Launch candidates, best guess first: `(argv, source files)`.
    candidates: Vec<(Vec<String>, Vec<PathBuf>)>,
    /// Whether an mcp/fastmcp (python) or @modelcontextprotocol/* (node)
    /// dependency was declared.
    has_mcp_dep: bool,
}

/// Detect the MCP server project in `project_dir`.
///
/// A marker file that cannot be parsed yields the known kind but zero
/// launch candidates; the caller then asks for a launch command instead of
/// guessing.
fn detect_project(project_dir: &Path) -> Detection {
    let pyproject_file = project_dir.join(PYPROJECT_MARKER);
    if pyproject_file.is_file() {
        let parsed = std::fs::read(&pyproject_file)
            .ok()
            .map(|bytes| toml::from_str::<toml::Value>(&String::from_utf8_lossy(&bytes)));
        if let Some(Ok(pyproject)) = parsed {
            let candidates = python_launch_candidates(project_dir, &pyproject);
            return Detection {
                kind: "python",
                candidates,
                has_mcp_dep: python_mcp_dependency(&pyproject),
            };
        }
        return Detection {
            kind: "python",
            candidates: Vec::new(),
            has_mcp_dep: false,
        };
    }
    let package_file = project_dir.join(PACKAGE_MARKER);
    if package_file.is_file() {
        let parsed = std::fs::read(&package_file)
            .ok()
            .map(|bytes| serde_json::from_str::<serde_json::Value>(&String::from_utf8_lossy(&bytes)));
        if let Some(Ok(package)) = parsed {
            if package.as_object().is_some() {
                let candidates = node_launch_candidates(project_dir, &package)
                    .into_iter()
                    .map(|argv| (argv, Vec::new()))
                    .collect();
                return Detection {
                    kind: "node",
                    candidates,
                    has_mcp_dep: node_mcp_dependency(&package),
                };
            }
            // JSON that parses but is not an object is not a project.
            return Detection {
                kind: "",
                candidates: Vec::new(),
                has_mcp_dep: false,
            };
        }
        return Detection {
            kind: "node",
            candidates: Vec::new(),
            has_mcp_dep: false,
        };
    }
    Detection {
        kind: "",
        candidates: Vec::new(),
        has_mcp_dep: false,
    }
}

/// Turn a folder name into a safe, lowercase YAML server name.
fn sanitize_name(name: &str) -> String {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"[^A-Za-z0-9_-]+").expect("valid regex"));
    let cleaned = re.replace_all(name.trim(), "-").trim_matches('-').to_lowercase();
    if cleaned.is_empty() {
        "server".to_string()
    } else {
        cleaned
    }
}

/// Quote a server name only when a plain scalar would not survive.
fn yaml_key(name: &str) -> String {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"\A[A-Za-z_][A-Za-z0-9_-]*\z").expect("valid regex")
    });
    if re.is_match(name) {
        name.to_string()
    } else {
        json_quote(name)
    }
}

/// JSON-style quoting (like Python's `json.dumps`, ensure_ascii on).
fn json_quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{0c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch if (ch as u32) < 0x80 => out.push(ch),
            ch => {
                let code = ch as u32;
                if code <= 0xFFFF {
                    out.push_str(&format!("\\u{:04x}", code));
                } else {
                    let code = code - 0x10000;
                    let high = 0xD800 + (code >> 10);
                    let low = 0xDC00 + (code & 0x3FF);
                    out.push_str(&format!("\\u{:04x}\\u{:04x}", high, low));
                }
            }
        }
    }
    out.push('"');
    out
}

/// Python-ish `repr()` of a string (for `{value!r}` error messages):
/// backslash-escaped, with the quote style Python picks.
pub(crate) fn py_repr_str(text: &str) -> String {
    let mut body = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => body.push_str("\\\\"),
            '\n' => body.push_str("\\n"),
            '\r' => body.push_str("\\r"),
            '\t' => body.push_str("\\t"),
            ch if ch < '\u{20}' || ch == '\u{7f}' => {
                body.push_str(&format!("\\x{:02x}", ch as u32));
            }
            ch => body.push(ch),
        }
    }
    if text.contains('\'') && !text.contains('"') {
        format!("\"{body}\"")
    } else {
        format!("'{body}'")
    }
}

/// PyYAML's implicit resolvers: values matching any of these would load as
/// something other than a string, so they must be quoted.
fn resolves_non_string(value: &str) -> bool {
    static RESOLVERS: std::sync::OnceLock<Vec<Regex>> = std::sync::OnceLock::new();
    let resolvers = RESOLVERS.get_or_init(|| {
        [
            // bool
            r"\A(?:yes|Yes|YES|no|No|NO|true|True|TRUE|false|False|FALSE|on|On|ON|off|Off|OFF)\z",
            // float
            r"\A(?:[-+]?(?:[0-9][0-9_]*)\.[0-9_]*(?:[eE][-+][0-9]+)?|\.[0-9][0-9_]*(?:[eE][-+][0-9]+)?|[-+]?[0-9][0-9_]*(?::[0-5]?[0-9])+\.[0-9_]*|[-+]?\.(?:inf|Inf|INF)|\.(?:nan|NaN|NAN))\z",
            // int
            r"\A(?:[-+]?0b[0-1_]+|[-+]?0[0-7_]+|[-+]?(?:0|[1-9][0-9_]*)|[-+]?0x[0-9a-fA-F_]+|[-+]?[1-9][0-9_]*(?::[0-5]?[0-9])+)\z",
            // merge / value / yaml
            r"\A<<\z",
            r"\A=\z",
            r"\A[!&*]\z",
            // null (the empty value is handled separately)
            r"\A(?:~|null|Null|NULL)\z",
            // timestamp
            r"\A(?:[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]|[0-9][0-9][0-9][0-9]-[0-9]?[0-9]?-[0-9]?[0-9]?(?:[Tt]|[ \t]+)[0-9]?[0-9]:[0-9][0-9]:[0-9][0-9](?:\.[0-9]*)?(?:[ \t]*(?:Z|[-+][0-9][0-9]?(?::[0-9][0-9])?))?)\z",
        ]
        .iter()
        .map(|pattern| Regex::new(pattern).expect("valid regex"))
        .collect()
    });
    if value.is_empty() {
        return true;
    }
    resolvers.iter().any(|re| re.is_match(value))
}

/// PyYAML's `analyze_scalar`, ported (allow_unicode = false): which quoting
/// styles may represent `scalar`, in block and in flow context.
struct ScalarAnalysis {
    plain_block: bool,
    // Kept for parity with PyYAML's analyze_scalar; cli.py always dumps in
    // block context, so the flow-context result is never consumed.
    #[allow(dead_code)]
    plain_flow: bool,
    single_quoted: bool,
    line_breaks: bool,
}

fn is_yaml_space(ch: char) -> bool {
    matches!(ch, '\0' | ' ' | '\t' | '\r' | '\n' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

fn analyze_scalar(scalar: &str) -> ScalarAnalysis {
    if scalar.is_empty() {
        // PyYAML's empty-scalar case: plain is allowed in block context but
        // never in flow; the resolver tags it null, so callers never emit
        // it plain anyway.
        return ScalarAnalysis {
            plain_block: true,
            plain_flow: false,
            single_quoted: true,
            line_breaks: false,
        };
    }
    let chars: Vec<char> = scalar.chars().collect();
    let len = chars.len();
    let mut block_indicators = false;
    let mut flow_indicators = false;
    let mut line_breaks = false;
    let mut special_characters = false;
    let mut leading_space = false;
    let mut leading_break = false;
    let mut trailing_space = false;
    let mut trailing_break = false;
    let mut break_space = false;
    let mut space_break = false;
    // Document indicators.
    if scalar.starts_with("---") || scalar.starts_with("...") {
        block_indicators = true;
        flow_indicators = true;
    }
    let mut preceded_by_whitespace = true;
    let mut followed_by_whitespace = len == 1 || is_yaml_space(chars[1]);
    let mut previous_space = false;
    let mut previous_break = false;
    for (index, &ch) in chars.iter().enumerate() {
        if index == 0 {
            // Leading indicators are special characters.
            if "#,[]{}&*!|>'\"%@`".contains(ch) {
                flow_indicators = true;
                block_indicators = true;
            }
            if ch == '?' || ch == ':' {
                flow_indicators = true;
                if followed_by_whitespace {
                    block_indicators = true;
                }
            }
            if ch == '-' && followed_by_whitespace {
                flow_indicators = true;
                block_indicators = true;
            }
        } else {
            // Some indicators cannot appear within a scalar as well.
            if ",?[]{}".contains(ch) {
                flow_indicators = true;
            }
            if ch == ':' {
                flow_indicators = true;
                if followed_by_whitespace {
                    block_indicators = true;
                }
            }
            if ch == '#' && preceded_by_whitespace {
                flow_indicators = true;
                block_indicators = true;
            }
        }
        // Line breaks and special (non-printable-ascii) characters.
        if matches!(ch, '\n' | '\u{85}' | '\u{2028}' | '\u{2029}') {
            line_breaks = true;
        }
        if ch != '\n' && !('\u{20}' <= ch && ch <= '\u{7E}') {
            special_characters = true;
        }
        // Important whitespace combinations.
        if ch == ' ' {
            if index == 0 {
                leading_space = true;
            }
            if index + 1 == len {
                trailing_space = true;
            }
            if previous_break {
                break_space = true;
            }
            previous_space = true;
            previous_break = false;
        } else if matches!(ch, '\n' | '\u{85}' | '\u{2028}' | '\u{2029}') {
            if index == 0 {
                leading_break = true;
            }
            if index + 1 == len {
                trailing_break = true;
            }
            if previous_space {
                space_break = true;
            }
            previous_space = false;
            previous_break = true;
        } else {
            previous_space = false;
            previous_break = false;
        }
        // Prepare for the next character.
        preceded_by_whitespace = is_yaml_space(ch);
        followed_by_whitespace = index + 2 >= len || is_yaml_space(chars[index + 2]);
    }
    // Which styles are allowed.
    let mut plain_base = true;
    if leading_space || leading_break || trailing_space || trailing_break {
        plain_base = false;
    }
    if break_space || space_break || special_characters {
        plain_base = false;
    }
    if line_breaks {
        plain_base = false;
    }
    ScalarAnalysis {
        plain_block: plain_base && !block_indicators,
        plain_flow: plain_base && !flow_indicators,
        single_quoted: !(break_space || space_break || special_characters),
        line_breaks,
    }
}

/// PyYAML's double-quoted style (no splitting: the renderer dumps with
/// width=inf), with allow_unicode = false.
fn double_quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\0' => out.push_str("\\0"),
            '\u{07}' => out.push_str("\\a"),
            '\u{08}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{0b}' => out.push_str("\\v"),
            '\u{0c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            '\u{1b}' => out.push_str("\\e"),
            '\u{85}' => out.push_str("\\N"),
            '\u{a0}' => out.push_str("\\_"),
            '\u{2028}' => out.push_str("\\L"),
            '\u{2029}' => out.push_str("\\P"),
            ch if (ch as u32) <= 0xFF => out.push_str(&format!("\\x{:02X}", ch as u32)),
            ch if (ch as u32) <= 0xFFFF => out.push_str(&format!("\\u{:04X}", ch as u32)),
            ch => out.push_str(&format!("\\U{:08X}", ch as u32)),
        }
    }
    out.push('"');
    out
}

/// Render one value as a YAML scalar, using PyYAML's own quoting rules.
///
/// cli.py dumps every value through a one-key mapping, so the block-context
/// plain rules always apply — even for `args:` list members, which cli.py
/// then hand-wraps in `[...]`.
fn yaml_scalar(value: &str) -> String {
    let analysis = analyze_scalar(value);
    let implicit_plain = !resolves_non_string(value);
    if implicit_plain && analysis.plain_block {
        return value.to_string();
    }
    // Deviation from PyYAML: a value with line breaks would be emitted as a
    // multi-line single-quoted scalar, which cli.py's one-line extraction
    // cannot represent inside an entry; double-quote it instead (the
    // reloaded value is identical).
    if analysis.single_quoted && !analysis.line_breaks {
        format!("'{}'", value.replace('\'', "''"))
    } else {
        double_quoted(value)
    }
}

/// One value of a proposed `servers:` entry.
enum EntryValue {
    Str(String),
    List(Vec<String>),
}

/// Render one `servers:` entry as indented YAML lines (with newlines).
fn render_entry_block(name: &str, entry: &[(String, EntryValue)]) -> Vec<String> {
    let mut lines = vec![format!("  {}:\n", yaml_key(name))];
    for (key, value) in entry {
        match value {
            EntryValue::List(items) => {
                let rendered: Vec<String> = items.iter().map(|item| yaml_scalar(item)).collect();
                lines.push(format!("    {key}: [{}]\n", rendered.join(", ")));
            }
            EntryValue::Str(text) => {
                lines.push(format!("    {key}: {}\n", yaml_scalar(text)));
            }
        }
    }
    lines
}

/// Line-index bounds `(start, end)` of the top-level `servers:` mapping.
fn servers_block_bounds(lines: &[String]) -> Option<(usize, usize)> {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^servers\s*:").expect("valid regex"));
    let start = lines
        .iter()
        .position(|line| re.is_match(line))
        .map(|index| index + 1)?;
    let mut end = start;
    while end < lines.len() {
        let raw = &lines[end];
        let stripped = raw.trim();
        if !stripped.is_empty() && !stripped.starts_with('#') && !raw.starts_with(char::is_whitespace)
        {
            break; // next top-level key: the mapping ends here
        }
        end += 1;
    }
    Some((start, end))
}

/// End of the entry block beginning at `start` (next key at indent < 4).
fn entry_block_end(lines: &[String], start: usize, limit: usize) -> usize {
    let mut index = start + 1;
    while index < limit {
        let raw = &lines[index];
        let stripped = raw.trim();
        if stripped.is_empty() || stripped.starts_with('#') {
            index += 1;
            continue;
        }
        let indent = raw.chars().count() - raw.trim_start().chars().count();
        if indent < 4 {
            break;
        }
        index += 1;
    }
    index
}

/// Insert/replace `name` in the config text, preserving all other bytes.
///
/// This is a targeted text edit (no load-and-redump) so comments and the
/// user's formatting survive. Callers validate the result by parsing it.
fn upsert_server_entry(existing: &str, name: &str, entry: &[(String, EntryValue)]) -> String {
    let block = render_entry_block(name, entry);
    let lines: Vec<String> = existing.split_inclusive('\n').map(String::from).collect();
    let Some((start, end)) = servers_block_bounds(&lines) else {
        let separator = if existing.is_empty() || existing.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        let mut out = String::from(existing);
        out.push_str(separator);
        out.push_str("servers:\n");
        out.extend(block);
        return out;
    };
    // Replace an existing entry when the name is already configured.
    // (cli.py checks `lines[index].lstrip().startswith("  {name}:")`, whose
    // leading spaces can never survive lstrip, so it silently appends a
    // duplicate instead; this port replaces per the spec — and a duplicate
    // would not even re-parse under serde_yaml_ng's stricter mapping rules.)
    let bare = format!("{name}:");
    let quoted = format!("{}:", yaml_key(name));
    for index in start..end {
        let stripped = lines[index].trim_start();
        if stripped.starts_with(&bare) || stripped.starts_with(&quoted) {
            let stop = entry_block_end(&lines, index, end);
            let mut out: String = lines[..index].concat();
            out.extend(block.iter().cloned());
            out.push_str(&lines[stop..].concat());
            return out;
        }
    }
    // Not present yet: append at the end of the servers mapping.
    let mut out: String = lines[..end].concat();
    out.extend(block);
    out.push_str(&lines[end..].concat());
    out
}

/// Create ~/.mcpm (and a commented seed file) if missing; return the path.
pub(crate) fn ensure_config_file() -> Result<PathBuf> {
    let config_file = config::config_path();
    if let Some(parent) = config_file.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    if !config_file.exists() {
        std::fs::write(&config_file, CONFIG_TEMPLATE)
            .with_context(|| format!("cannot write {}", config_file.display()))?;
    }
    Ok(config_file)
}

/// The `servers:` mapping of the current config text (empty when absent).
fn existing_server_names(existing: &str) -> Result<Vec<String>> {
    if existing.trim().is_empty() {
        return Ok(Vec::new());
    }
    let parsed: serde_yaml_ng::Value = serde_yaml_ng::from_str(existing).map_err(|err| {
        anyhow!(
            "existing config could not be parsed ({err}); fix it with 'mcpm edit' first"
        )
    })?;
    let servers = match &parsed {
        serde_yaml_ng::Value::Mapping(map) => map
            .iter()
            .find(|(key, _)| key.as_str() == Some("servers"))
            .map(|(_, value)| value),
        _ => None,
    };
    match servers {
        Some(serde_yaml_ng::Value::Mapping(map)) => Ok(map
            .keys()
            .filter_map(|key| key.as_str().map(String::from))
            .collect()),
        _ => Ok(Vec::new()),
    }
}

/// Split a user-typed command line into argv, POSIX-shlex style (quotes and
/// backslash escapes, no shell interpretation). `Err` carries the
/// Python-style `ValueError` message.
pub(crate) fn shlex_split(raw: &str) -> Result<Vec<String>, String> {
    #[derive(PartialEq)]
    enum State {
        Normal,
        Single,
        Double,
        Escaped,
    }
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut state = State::Normal;
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match state {
            State::Normal => {
                if ch.is_whitespace() {
                    if in_token {
                        tokens.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                } else if ch == '\\' {
                    state = State::Escaped;
                    in_token = true;
                } else if ch == '\'' {
                    state = State::Single;
                    in_token = true;
                } else if ch == '"' {
                    state = State::Double;
                    in_token = true;
                } else {
                    current.push(ch);
                    in_token = true;
                }
            }
            State::Escaped => {
                current.push(ch);
                state = State::Normal;
            }
            State::Single => {
                if ch == '\'' {
                    state = State::Normal;
                } else {
                    current.push(ch);
                }
            }
            State::Double => {
                if ch == '\\' {
                    // Inside double quotes a backslash escapes only $ ` " \
                    // and a line continuation; anything else stays literal.
                    match chars.peek() {
                        Some(&next) if matches!(next, '$' | '`' | '"' | '\\') => {
                            chars.next();
                            current.push(next);
                        }
                        Some('\n') => {
                            chars.next();
                        }
                        // Not an escape sequence: keep the backslash
                        // literally (the next character is handled by the
                        // following loop iteration).
                        _ => current.push('\\'),
                    }
                } else if ch == '"' {
                    state = State::Normal;
                } else {
                    current.push(ch);
                }
            }
        }
    }
    match state {
        State::Escaped => return Err("No escaped character".to_string()),
        State::Single | State::Double => return Err("No closing quotation".to_string()),
        State::Normal => {}
    }
    if in_token {
        tokens.push(current);
    }
    Ok(tokens)
}

/// `shlex.quote` for one word (used by `shlex.join` below).
fn shlex_quote(word: &str) -> String {
    if word.is_empty() {
        return "''".to_string();
    }
    let safe = word.chars().all(|ch| {
        ch.is_ascii_alphanumeric() || matches!(ch, '_' | '@' | '%' | '+' | '=' | ':' | ',' | '.' | '/' | '-')
    });
    if safe {
        return word.to_string();
    }
    format!("'{}'", word.replace('\'', "''"))
}

/// `shlex.join`: a command line that re-splits into the same argv.
fn shlex_join(words: &[String]) -> String {
    words
        .iter()
        .map(|word| shlex_quote(word))
        .collect::<Vec<String>>()
        .join(" ")
}

/// Split a user-typed command line into argv, with a clean error.
fn shlex_or_fail(raw: &str) -> Result<Vec<String>> {
    let argv = shlex_split(raw)
        .map_err(|exc| anyhow!("invalid command {}: {exc}", py_repr_str(raw)))?;
    if argv.is_empty() {
        bail!("empty command; nothing to run");
    }
    Ok(argv)
}

/// Prompt the user (click-style `[default]` rendering) and read the answer;
/// an empty answer takes the default. EOF aborts like click's prompt does.
fn prompt(text: &str, default: Option<&str>) -> Result<String> {
    let mut question = String::from(text);
    match default {
        Some(default) => question.push_str(&format!(" [{default}]: ")),
        None => question.push_str(": "),
    }
    print!("{question}");
    std::io::stdout()
        .flush()
        .context("cannot write to stdout")?;
    let mut line = String::new();
    let read = std::io::stdin()
        .lock()
        .read_line(&mut line)
        .context("cannot read from stdin")?;
    if read == 0 {
        // click raises Abort on EOF; surface it as a clean failure.
        bail!("Aborted!");
    }
    let answer = line.trim();
    if answer.is_empty() {
        return Ok(default.unwrap_or("").to_string());
    }
    Ok(answer.to_string())
}

/// Pick the launch command: the only candidate, an interactive choice, or
/// an error. Returns the chosen `(argv, source files)` pair.
fn resolve_launch_command(
    candidates: &[(Vec<String>, Vec<PathBuf>)],
    yes: bool,
) -> Result<(Vec<String>, Vec<PathBuf>)> {
    if candidates.len() == 1 {
        return Ok(candidates[0].clone());
    }
    if !candidates.is_empty() {
        if yes {
            // With --yes the strongest signal wins: if exactly one candidate
            // carries an mcp.run(transport=http/...) call, that's the server.
            let http_picks: Vec<&(Vec<String>, Vec<PathBuf>)> = candidates
                .iter()
                .filter(|(_, files)| scan_http_endpoint(files).is_some())
                .collect();
            if http_picks.len() == 1 {
                return Ok(http_picks[0].clone());
            }
            let options: Vec<String> = candidates
                .iter()
                .map(|(argv, _)| shlex_join(argv))
                .collect();
            bail!(
                "ambiguous launch command ({}); rerun without --yes to choose",
                options.join("; ")
            );
        }
        println!("Several launch commands are possible:");
        for (number, (argv, files)) in candidates.iter().enumerate() {
            let http = if scan_http_endpoint(files).is_some() {
                " (http)"
            } else {
                ""
            };
            println!("  {}. {}{}", number + 1, shlex_join(argv), http);
        }
        loop {
            let raw = prompt("Use which? (a number, or type a command)", None)?;
            let raw = raw.trim();
            if !raw.is_empty()
                && raw.chars().all(|ch| ch.is_ascii_digit())
                && raw.parse::<usize>().ok().is_some_and(|number| (1..=candidates.len()).contains(&number))
            {
                let number: usize = raw.parse().expect("checked above");
                return Ok(candidates[number - 1].clone());
            }
            if !raw.is_empty() {
                return Ok((shlex_or_fail(raw)?, Vec::new()));
            }
            println!("Type a number or a command.");
        }
    }
    if yes {
        bail!("no launch command found; rerun without --yes to enter one");
    }
    let raw = prompt(
        "No launch command found. What command starts the server?",
        None,
    )?;
    Ok((shlex_or_fail(raw.trim())?, Vec::new()))
}

/// `mcpm add [NAME] [--yes] [--opencode] [--claude] [--claudecode]` —
/// register the MCP server project in the current folder.
pub fn run(
    name: Option<String>,
    yes: bool,
    opencode: bool,
    claude: bool,
    claudecode: bool,
) -> Result<()> {
    let project_dir = std::env::current_dir().context("cannot determine the current directory")?;
    let detection = detect_project(&project_dir);
    if detection.kind.is_empty() {
        // Usage 2: from a folder that is not a server project,
        // `add NAME --opencode/--claude/--claudecode` copies an
        // already-configured server into the app config(s) without touching
        // servers.yaml.
        if opencode || claude || claudecode {
            if let Some(name) = name.as_deref().filter(|name| !name.is_empty()) {
                return register_existing_server(name, opencode, claude, claudecode);
            }
        }
        bail!(
            "no MCP server project detected in {} (expected {} or {}); \
cd into the server's folder, or use 'mcpm edit' to add manually",
            project_dir.display(),
            PYPROJECT_MARKER,
            PACKAGE_MARKER
        );
    }

    let config_file = config::config_path();
    let existing = std::fs::read_to_string(&config_file).unwrap_or_default();
    let servers_now = existing_server_names(&existing)?;

    // An explicitly empty name falls back to the folder name, like Python's
    // `name if name else project_dir.name`.
    let folder_name = project_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let given_name = name.filter(|name| !name.is_empty());
    let mut server_name = sanitize_name(given_name.as_deref().unwrap_or(&folder_name));
    if servers_now.iter().any(|known| *known == server_name) {
        if yes {
            bail!(
                "'{server_name}' is already configured; \
rerun without --yes to overwrite or rename it"
            );
        }
        loop {
            let choice = prompt(
                &format!(
                    "'{server_name}' is already configured. \
Overwrite (o), rename (r), or cancel (c)?"
                ),
                Some("c"),
            )?
            .to_lowercase();
            if choice == "o" || choice == "overwrite" {
                break;
            }
            if choice == "r" || choice == "rename" {
                loop {
                    let candidate = sanitize_name(
                        &prompt("New name", Some(&format!("{server_name}-2")))?.trim(),
                    );
                    if !candidate.is_empty() && !servers_now.contains(&candidate) {
                        server_name = candidate;
                        break;
                    }
                    println!("That name is taken or empty; pick another.");
                }
                break;
            }
            if choice == "c" || choice == "cancel" || choice.is_empty() {
                println!("Cancelled; nothing was changed.");
                return Ok(());
            }
            println!("Type o, r, or c.");
        }
    }

    let (command, sources) = resolve_launch_command(&detection.candidates, yes)?;
    let endpoint = scan_http_endpoint(&sources);
    let mut entry: Vec<(String, EntryValue)> =
        vec![("command".to_string(), EntryValue::Str(command[0].clone()))];
    if command.len() > 1 {
        entry.push((
            "args".to_string(),
            EntryValue::List(command[1..].to_vec()),
        ));
    }
    entry.push((
        "cwd".to_string(),
        EntryValue::Str(project_dir.display().to_string()),
    ));
    if let Some((transport, port)) = &endpoint {
        entry.push(("transport".to_string(), EntryValue::Str("http".to_string())));
        // 127.0.0.1 rather than localhost: on macOS `localhost` can resolve
        // to ::1 first, where ControlCenter/AirPlay may hold the same port.
        entry.push((
            "url".to_string(),
            EntryValue::Str(format!(
                "http://127.0.0.1:{port}{}",
                http_transport_path(transport).expect("http transport")
            )),
        ));
    } else {
        entry.push(("transport".to_string(), EntryValue::Str("stdio".to_string())));
    }

    println!(
        "Detected {} MCP server project {}",
        detection.kind,
        project_dir.display()
    );
    if !detection.has_mcp_dep {
        println!(
            "Warning: no mcp/fastmcp dependency found — \
make sure this really is an MCP server."
        );
    }
    println!("Proposed entry for ~/.mcpm/servers.yaml:");
    for line in render_entry_block(&server_name, &entry) {
        print!("{line}");
    }
    // Claude Desktop's config file is stdio-only: bail cleanly before any
    // write when --claude is combined with a remote server, so
    // servers.yaml and every app config stay untouched. This is a plain
    // early failure — no partial-write context wrapping applies here.
    if claude {
        let server = server_from_entry(&server_name, &entry);
        app_config::ensure_claude_desktop_supported(&server)?;
    }
    // Make the confirmation cover every write that --opencode/--claude/
    // --claudecode add.
    if opencode || claude || claudecode {
        println!("This will also add '{server_name}' to:");
        if opencode {
            println!(
                "  opencode ({})",
                app_config::home_relative(&app_config::opencode_config_path())
            );
        }
        if claude {
            println!(
                "  Claude Desktop ({})",
                app_config::home_relative(&app_config::claude_config_path())
            );
        }
        if claudecode {
            println!(
                "  claude code ({})",
                app_config::home_relative(&app_config::claude_code_config_path())
            );
        }
    }

    let mut edit_after = false;
    if !yes {
        loop {
            let answer = prompt(
                &format!("Add '{server_name}'? [y]es / [n]o / [e]dit in editor afterwards"),
                Some("y"),
            )?
            .to_lowercase();
            if answer == "y" || answer == "yes" || answer.is_empty() {
                break;
            }
            if answer == "e" || answer == "edit" {
                edit_after = true;
                break;
            }
            if answer == "n" || answer == "no" {
                println!("Cancelled; nothing was changed.");
                return Ok(());
            }
            println!("Type y, n, or e.");
        }
    }

    // Write: seed ~/.mcpm (and the commented template) if needed, then make
    // a targeted text edit so comments and formatting survive; validate, and
    // restore the previous bytes if anything looks wrong.
    if let Some(parent) = config_file.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    if !config_file.exists() {
        std::fs::write(&config_file, CONFIG_TEMPLATE)
            .with_context(|| format!("cannot write {}", config_file.display()))?;
    }
    let existing = std::fs::read_to_string(&config_file)
        .with_context(|| format!("cannot read {}", config_file.display()))?;
    let new_text = upsert_server_entry(&existing, &server_name, &entry);
    std::fs::write(&config_file, &new_text)
        .with_context(|| format!("cannot write {}", config_file.display()))?;
    let reparsed: serde_yaml_ng::Value = match serde_yaml_ng::from_str(&new_text) {
        Ok(value) => value,
        Err(err) => {
            let _ = std::fs::write(&config_file, existing);
            bail!("the new entry did not parse ({err}); the config was left unchanged");
        }
    };
    let servers_after = match &reparsed {
        serde_yaml_ng::Value::Mapping(map) => map
            .iter()
            .find(|(key, _)| key.as_str() == Some("servers"))
            .map(|(_, value)| value),
        _ => None,
    };
    let entry_present = matches!(
        servers_after,
        Some(serde_yaml_ng::Value::Mapping(map))
            if map.keys().any(|key| key.as_str() == Some(server_name.as_str()))
    );
    if !entry_present {
        let _ = std::fs::write(&config_file, existing);
        bail!(
            "internal error: the new entry is missing after the write; \
the config was left unchanged"
        );
    }

    println!("Added '{server_name}' to {}", config_file.display());
    // --opencode/--claude/--claudecode: mirror the proposed entry into the
    // app config(s). The entry comes from the definition this add built (the
    // same data written to servers.yaml), not from re-loading the config:
    // full schema validation there would let an unrelated invalid sibling
    // entry fail the add after servers.yaml was already written. A failure
    // here still leaves servers.yaml written, and the error says so.
    if opencode || claude || claudecode {
        let server = server_from_entry(&server_name, &entry);
        write_app_configs(&server, opencode, claude, claudecode)
            .with_context(|| "servers.yaml was already updated".to_string())?;
    }
    if endpoint.is_some() {
        println!(
            "Registered as an http server — Next: mcpm up {server_name} · \
mcpm tools {server_name}"
        );
    } else {
        println!(
            "Next: mcpm up {server_name} · mcpm tools {server_name} · \
adjust with mcpm edit (http servers need transport: http and a url)"
        );
    }
    if edit_after {
        crate::commands::edit::open_config_in_editor()?;
    }
    Ok(())
}

/// `mcpm add NAME --opencode/--claude/--claudecode` from a folder that is
/// not a server project: copy the configured server into the app config(s)
/// only, with no servers.yaml write.
fn register_existing_server(
    name: &str,
    opencode: bool,
    claude: bool,
    claudecode: bool,
) -> Result<()> {
    let servers = config::load_config()?;
    let server = config::get_server(&servers, name)?;
    // Claude Desktop is stdio-only: bail cleanly before writing any app
    // config (nothing has been written yet at this point).
    if claude {
        app_config::ensure_claude_desktop_supported(server)?;
    }
    write_app_configs(server, opencode, claude, claudecode)
}

/// Write the server into each requested app's config in a fixed order:
/// opencode, Claude Desktop, claude code. When a later app fails after
/// earlier ones were written, the error carries a context line naming the
/// configs already written, so the user knows about the partial state.
fn write_app_configs(
    server: &config::Server,
    opencode: bool,
    claude: bool,
    claudecode: bool,
) -> Result<()> {
    let mut written: Vec<&str> = Vec::new();
    if opencode {
        with_written_context(app_config::write_opencode(server), &written, "opencode")?;
        written.push("opencode");
    }
    if claude {
        with_written_context(app_config::write_claude(server), &written, "Claude Desktop")?;
        written.push("Claude Desktop");
    }
    if claudecode {
        with_written_context(app_config::write_claude_code(server), &written, "claude code")?;
    }
    Ok(())
}

/// Wrap `result` so a failure mentions the app configs that were already
/// written (no context line when none were yet).
fn with_written_context(result: Result<()>, written: &[&str], app: &str) -> Result<()> {
    if written.is_empty() {
        return result;
    }
    let context = written
        .iter()
        .map(|name| format!("{name} config was already written"))
        .chain(std::iter::once(format!("{app} failed")))
        .collect::<Vec<String>>()
        .join("; ");
    result.with_context(|| context)
}

/// Build the [`config::Server`] for the entry this `add` proposed — the same
/// data written to servers.yaml — so the app-config writers don't need to
/// re-load and re-validate the whole config (where an unrelated invalid
/// sibling entry would fail the add after the servers.yaml write).
///
/// The proposed entry only ever carries command/args/cwd/transport/url, and
/// its `cwd` comes from `current_dir()` (absolute, never `~`-prefixed), so
/// this mirrors what `config::load_config` would produce for it.
fn server_from_entry(server_name: &str, entry: &[(String, EntryValue)]) -> config::Server {
    let field = |key: &str| entry.iter().find(|(k, _)| k == key).map(|(_, v)| v);
    let command = match field("command") {
        Some(EntryValue::Str(command)) => command.clone(),
        _ => unreachable!("the proposed entry always carries a command"),
    };
    let args = match field("args") {
        Some(EntryValue::List(args)) => args.clone(),
        _ => Vec::new(),
    };
    let cwd = match field("cwd") {
        Some(EntryValue::Str(cwd)) if !cwd.is_empty() => Some(cwd.clone()),
        _ => None,
    };
    let transport = match field("transport") {
        Some(EntryValue::Str(transport)) => transport.clone(),
        _ => config::DEFAULT_TRANSPORT.to_string(),
    };
    let url = match field("url") {
        Some(EntryValue::Str(url)) if !url.is_empty() => Some(url.clone()),
        _ => None,
    };
    config::Server {
        name: server_name.to_string(),
        command,
        args,
        cwd,
        // The proposed entry never carries env vars.
        env: indexmap::IndexMap::new(),
        transport,
        url,
    }
}
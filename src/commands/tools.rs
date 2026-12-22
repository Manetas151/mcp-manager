//! `mcpm tools NAME` — list a server's tools over a temporary MCP session.
//!
//! Port of the Python `tools` command: a throwaway client session is opened
//! per invocation (http servers are dialed at their configured `url`; stdio
//! servers are spawned as child processes with the same no-shell semantics
//! as `up`), the tool list is printed as a comfy-table, and any transport
//! failure becomes a clean one-line error. The whole exchange — connect,
//! initialize and list — is bounded by a 30-second budget.
use std::time::Duration;

use anyhow::{Result, bail};
use comfy_table::Table;
use rmcp::{
    ServiceExt,
    transport::{StreamableHttpClientTransport, TokioChildProcess},
};
use crate::config::{self, Server};

/// How long `tools` waits for the server to answer before giving up.
const TOOLS_TIMEOUT: Duration = Duration::from_secs(30);

pub fn run(name: &str) -> Result<()> {
    let servers = config::load_config()?;
    let server = config::get_server(&servers, name)?;
    // The MCP client is async (rmcp); everything else in the CLI stays
    // synchronous, so this command owns a runtime for the session only.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let tools = match runtime.block_on(async {
        tokio::time::timeout(TOOLS_TIMEOUT, list_tools(name, server)).await
    }) {
        Ok(result) => result?,
        Err(_elapsed) => bail!("timed out after 30s talking to '{name}'"),
    };
    print_tools_table(name, &tools);
    Ok(())
}

/// Open a temporary MCP session, list the server's tools, and close the
/// session again. Stdio servers are spawned as child processes for the
/// duration of the call; dropping (or cancelling) the session reaps them.
async fn list_tools(name: &str, server: &Server) -> Result<Vec<(String, Option<String>)>> {
    let service = if server.transport == "http" {
        // load_config guarantees `url` for http servers.
        let url = match &server.url {
            Some(url) => url.as_str(),
            None => bail!(
                "Server '{name}' uses transport 'http' but is missing 'url'."
            ),
        };
        ().serve(StreamableHttpClientTransport::from_uri(url))
            .await
            .map_err(|err| connect_failure(name, url, &err))?
    } else {
        let transport = stdio_transport(server)
            .map_err(|err| spawn_failure(name, &server.command, &err))?;
        ().serve(transport)
            .await
            .map_err(|err| spawn_failure(name, &server.command, &err))?
    };
    let result = service
        .peer()
        .list_tools(None)
        .await
        .map_err(|err| transport_failure(name, server, &err))?;
    // Close the session explicitly: for stdio this runs the graceful
    // shutdown (close stdin, SIGTERM, kill) so no child process is left
    // behind when the command finishes.
    let _ = service.cancel().await;
    Ok(result
        .tools
        .iter()
        .map(|tool| {
            (
                tool.name.to_string(),
                tool.description.as_deref().map(str::to_string),
            )
        })
        .collect())
}

/// Build the stdio child-process transport for `server`: command + args are
/// exec'd directly (never through a shell), with `cwd` and the config `env`
/// overlaid on the parent environment, matching `up`'s spawn semantics.
fn stdio_transport(server: &Server) -> std::io::Result<TokioChildProcess> {
    let mut command = tokio::process::Command::new(&server.command);
    command.args(&server.args);
    if let Some(cwd) = &server.cwd {
        command.current_dir(cwd);
    }
    for (key, value) in &server.env {
        command.env(key, value);
    }
    TokioChildProcess::new(command)
}

/// Render the tool list as a table, or say so when the server has none.
fn print_tools_table(name: &str, tools: &[(String, Option<String>)]) {
    if tools.is_empty() {
        println!("'{name}' exposes no tools.");
        return;
    }
    let mut table = Table::new();
    table.set_header(["Tool", "Description"]);
    for (tool_name, description) in tools {
        table.add_row([tool_name.as_str(), description.as_deref().unwrap_or("")]);
    }
    // comfy-table 8 has no table-title API; render the title as a heading.
    println!("Tools of '{name}'");
    println!("{table}");
}

/// The Python `_describe_tools_failure` detail: the leaf exceptions joined
/// as `Type: msg` with "; ". In Rust the error chain (each `source()`) plays
/// that role, so the underlying cause stays visible in the one-line message;
/// the head leaf carries its concrete type name (sources are type-erased
/// behind `dyn Error` and contribute their message alone).
fn error_detail<E>(err: &E) -> String
where
    E: std::error::Error + 'static,
{
    let mut parts = vec![format!("{}: {err}", short_type_name::<E>())];
    let mut source = err.source();
    while let Some(err) = source {
        parts.push(err.to_string());
        source = err.source();
    }
    parts.join("; ")
}

/// Last path segment of a type path: `std::io::Error` -> `Error`.
fn short_type_name<E>() -> &'static str {
    let full = std::any::type_name::<E>();
    match full.rfind("::") {
        Some(idx) if idx + 2 < full.len() => &full[idx + 2..],
        _ => full,
    }
}

/// http failure: the configured URL could not be reached (or the exchange
/// failed); the underlying error details are appended.
fn connect_failure<E>(name: &str, url: &str, err: &E) -> anyhow::Error
where
    E: std::error::Error + 'static,
{
    anyhow::anyhow!(
        "could not connect to '{url}' for '{name}' (connection refused, unreachable or failed: {})",
        error_detail(err)
    )
}

/// stdio failure: the command could not be started, or the spawned server
/// failed the session.
fn spawn_failure<E>(name: &str, command: &str, err: &E) -> anyhow::Error
where
    E: std::error::Error + 'static,
{
    anyhow::anyhow!(
        "failed to start '{command}' for '{name}': command not found or failed to run ({})",
        error_detail(err)
    )
}

/// Any other session failure (initialize, list, transport), reported the
/// same way as the transport-specific ones.
fn transport_failure<E>(name: &str, server: &Server, err: &E) -> anyhow::Error
where
    E: std::error::Error + 'static,
{
    if server.transport == "http" {
        let url = server.url.as_deref().unwrap_or_default();
        connect_failure(name, url, err)
    } else {
        spawn_failure(name, &server.command, err)
    }
}
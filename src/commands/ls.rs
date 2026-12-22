//! `mcpm ls` — list all configured servers with transport, status and PID.

use anyhow::Result;
use comfy_table::Table;

use crate::{config, state};

pub fn run() -> Result<()> {
    let servers = config::load_config()?;
    let raw = state::load_state();
    // One process snapshot is shared by the prune below and the per-server
    // liveness checks — no fresh sysinfo::System per pid.
    let system = state::process_snapshot();
    let live = state::prune_stale_with(&raw, system.as_ref());
    if live.len() != raw.len() {
        // ls cleans stale entries.
        state::save_state(&live)?;
    }

    if servers.is_empty() {
        println!("No servers configured. Add some in ~/.mcpm/servers.yaml (mcpm add / mcpm edit).");
        return Ok(());
    }

    let mut table = Table::new();
    table.set_header(["Name", "Transport", "Status", "PID"]);
    for (name, server) in &servers {
        let pid = state::pid_of(live.get(name));
        let (status, pid_cell) = match pid {
            Some(pid) if state::is_alive_in(pid, system.as_ref()) => ("running", pid.to_string()),
            _ => ("stopped", "-".to_string()),
        };
        table.add_row([
            name.as_str(),
            server.transport.as_str(),
            status,
            pid_cell.as_str(),
        ]);
    }
    // comfy-table 8 has no table-title API; render the title as a heading.
    println!("mcpm servers");
    println!("{table}");
    Ok(())
}

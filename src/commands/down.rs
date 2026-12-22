//! `mcpm down` — stop a server (SIGTERM, then SIGKILL after 5s) and drop
//! its state.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use sysinfo::Pid;

use crate::{config, state};

/// `down` sends SIGTERM first and escalates to SIGKILL only after this many
/// seconds.
const KILL_GRACE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(50);

pub fn run(name: Option<String>, all: bool) -> Result<()> {
    if name.is_none() && !all {
        bail!("Provide a server name or --all.");
    }
    let servers = config::load_config()?;

    if all {
        let live = state::prune_stale(&state::load_state());
        for (server_name, entry) in &live {
            if let Some(pid) = state::pid_of(Some(entry)) {
                terminate_tree(pid);
            }
            println!("Stopped {server_name}");
        }
        state::save_state(&state::State::new())?;
        return Ok(());
    }

    let name = name.expect("checked above");
    config::get_server(&servers, &name)?;
    let mut live = state::load_state();
    let entry = live.get(&name).cloned();
    let pid = state::pid_of(entry.as_ref());
    match pid {
        Some(pid) if state::is_alive(pid) => {
            terminate_tree(pid);
            live.remove(&name);
            state::save_state(&live)?;
            println!("Stopped {name} (pid {pid})");
        }
        _ => {
            if entry.is_some() {
                live.remove(&name);
                state::save_state(&live)?;
            }
            println!("{name} is not running.");
        }
    }
    Ok(())
}

/// SIGTERM the whole process tree; SIGKILL survivors after the grace period.
fn terminate_tree(root: i64) {
    let processes = tree_pids(root);
    if processes.is_empty() {
        return;
    }
    for pid in &processes {
        signal_quietly(*pid, libc::SIGTERM);
    }
    wait_gone(&processes);
    let stubborn: Vec<i64> = processes
        .iter()
        .copied()
        .filter(|pid| process_exists(*pid))
        .collect();
    for pid in &stubborn {
        signal_quietly(*pid, libc::SIGKILL);
    }
    wait_gone(&stubborn);
}

/// `root` plus all of its descendants — children first, root last — via a
/// parent map built from a single sysinfo process-list refresh. Python
/// signals descendants before the root, so that a child is never orphaned
/// mid-grace; keep the same order here.
fn tree_pids(root: i64) -> Vec<i64> {
    let Ok(system) = sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing()
            .with_processes(sysinfo::ProcessRefreshKind::nothing()),
    ) else {
        return Vec::new();
    };
    let root_pid = Pid::from_u32(root as u32);
    if system.process(root_pid).is_none() {
        return Vec::new();
    }
    let mut children_of: HashMap<Pid, Vec<Pid>> = HashMap::new();
    for process in system.processes().values() {
        if let Some(parent) = process.parent() {
            children_of.entry(parent).or_default().push(process.pid());
        }
    }
    let mut tree = Vec::new();
    let mut seen = HashSet::from([root_pid]);
    let mut stack = vec![root_pid];
    while let Some(pid) = stack.pop() {
        if let Some(children) = children_of.get(&pid) {
            for child in children {
                if seen.insert(*child) {
                    tree.push(child.as_u32() as i64);
                    stack.push(*child);
                }
            }
        }
    }
    tree.push(root);
    tree
}

fn signal_quietly(pid: i64, signal: libc::c_int) {
    // SAFETY: kill() only signals the given pid; errors (no such process,
    // not permitted, zombie) are intentionally ignored, matching Python.
    unsafe { libc::kill(pid as libc::pid_t, signal) };
}

/// True while the process still exists (zombies included: they linger only
/// until their parent reaps them, and these are not our children).
fn process_exists(pid: i64) -> bool {
    // SAFETY: kill() with signal 0 only probes for existence.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

fn wait_gone(pids: &[i64]) {
    let deadline = Instant::now() + KILL_GRACE;
    while Instant::now() < deadline {
        if pids.iter().all(|pid| !process_exists(*pid)) {
            return;
        }
        std::thread::sleep(POLL);
    }
}
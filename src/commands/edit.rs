//! `mcpm edit` — open ~/.mcpm/servers.yaml in an editor.
//!
//! `$EDITOR` wins when set (it may carry arguments, e.g. `code -w`). Without
//! it, macOS opens the file in the TextEdit GUI instead of dropping the
//! user into a terminal editor; elsewhere we fall back to `vi`. Also hosts
//! the editor helpers `mcpm add ... e` (edit afterwards) reuses.
use std::path::Path;

use anyhow::{Context as _, Result, anyhow, bail};

use crate::commands::add::{ensure_config_file, py_repr_str, shlex_split};

/// Open the config in the user's editor of choice (see module docs).
pub(crate) fn open_config_in_editor() -> Result<()> {
    let config_file = ensure_config_file()?;
    let editor = std::env::var("EDITOR").ok().filter(|editor| !editor.is_empty());
    if let Some(editor) = editor {
        run_editor(&editor, &config_file)?;
        return Ok(());
    }
    if cfg!(target_os = "macos") {
        // `open` launches the TextEdit GUI and returns immediately.
        let status = std::process::Command::new("open")
            .args(["-a", "TextEdit"])
            .arg(&config_file)
            .status()
            .context("cannot run `open`")?;
        if !status.success() {
            bail!("could not open the config in TextEdit");
        }
        println!(
            "Opened {} in TextEdit — save (Cmd+S) to apply changes.",
            config_file.display()
        );
        return Ok(());
    }
    run_editor(crate::commands::add::DEFAULT_EDITOR, &config_file)
}

/// Run a terminal editor (possibly with arguments) on the config file.
fn run_editor(editor: &str, config_file: &Path) -> Result<()> {
    let argv = shlex_split(editor)
        .map_err(|exc| anyhow!("invalid editor {}: {exc}", py_repr_str(editor)))?;
    if argv.is_empty() {
        bail!("empty editor command; e.g. export EDITOR=vim");
    }
    // No shell involved: the editor and the path are passed as separate args.
    let status = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .arg(config_file)
        .status()
        .with_context(|| format!("cannot run editor {}", py_repr_str(editor)))?;
    if !status.success() {
        bail!("'{}' exited with status {}", editor, status.code().unwrap_or(-1));
    }
    Ok(())
}

pub fn run() -> Result<()> {
    open_config_in_editor()
}
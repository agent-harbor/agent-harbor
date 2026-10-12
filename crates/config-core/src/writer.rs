// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Writing single keys into a configuration file.
//!
//! Shared by `ah config set`, the resident-mode commands and the background
//! process (`ah-background`), which records the always-on voice toggle from
//! its tray menu.

use anyhow::Result;

/// Persist one dotted key into a TOML config file, leaving every other key
/// alone.
///
/// Typed rather than string-only, because a boolean key written as the string
/// `"true"` reads back as a non-boolean and every consumer that pointer-reads it
/// falls through to its default — a setting that reports success and does
/// nothing. `ah server remote-tasks` writes `daemon.accept-remote-tasks` through
/// here for exactly that reason.
///
/// The write is atomic (temp file in the same directory, then rename), so an
/// interrupted run cannot leave the user with a truncated config. Replacing a
/// file by rename replaces its metadata too, so an existing file's mode is
/// carried onto the replacement: an operator who tightened `config.toml` to
/// `0600` must not have `ah config set` silently widen it back to the umask
/// default.
pub fn write_config_key(path: &std::path::Path, key: &str, value: toml::Value) -> Result<()> {
    let mut document = if path.exists() {
        let content = std::fs::read_to_string(path)
            .map_err(|err| anyhow::anyhow!("failed to read config '{}': {err}", path.display()))?;
        if content.trim().is_empty() {
            toml::Value::Table(Default::default())
        } else {
            content.parse::<toml::Value>().map_err(|err| {
                anyhow::anyhow!("failed to parse config '{}': {err}", path.display())
            })?
        }
    } else {
        toml::Value::Table(Default::default())
    };

    insert_toml_dotted(&mut document, key, value)?;
    let rendered = toml::to_string_pretty(&document)
        .map_err(|err| anyhow::anyhow!("failed to serialize config '{}': {err}", path.display()))?;
    write_text_atomically(path, &rendered)
}

/// Replace `path` with `rendered` by writing a sibling temporary file and
/// renaming it over the original, carrying the original's permissions.
///
/// See [`write_config_key`] for why each step is there; the workspace-file
/// import writes through this too, so neither writer can leave a truncated
/// configuration file behind.
pub fn write_text_atomically(path: &std::path::Path, rendered: &str) -> Result<()> {
    let parent = path.parent().ok_or_else(|| {
        anyhow::anyhow!("config path '{}' has no parent directory", path.display())
    })?;
    std::fs::create_dir_all(parent).map_err(|err| {
        anyhow::anyhow!(
            "failed to create config directory '{}': {err}",
            parent.display()
        )
    })?;

    let temp = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|name| name.to_str()).unwrap_or("config.toml"),
        std::process::id()
    ));
    std::fs::write(&temp, rendered)
        .map_err(|err| anyhow::anyhow!("failed to write config '{}': {err}", temp.display()))?;
    #[cfg(unix)]
    if let Ok(existing) = std::fs::metadata(path) {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = existing.permissions().mode();
        if let Err(err) =
            std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(mode & 0o7777))
        {
            let _ = std::fs::remove_file(&temp);
            return Err(anyhow::anyhow!(
                "failed to carry the permissions of config '{}' onto its replacement: {err}",
                path.display()
            ));
        }
    }
    std::fs::rename(&temp, path).map_err(|err| {
        let _ = std::fs::remove_file(&temp);
        anyhow::anyhow!("failed to replace config '{}': {err}", path.display())
    })?;
    Ok(())
}

pub fn insert_toml_dotted(root: &mut toml::Value, dotted: &str, value: toml::Value) -> Result<()> {
    let parts: Vec<&str> = dotted.split('.').collect();
    if parts.iter().any(|part| part.is_empty()) {
        anyhow::bail!("configuration key '{}' is invalid", dotted);
    }

    let mut current = root;
    for part in &parts[..parts.len() - 1] {
        if !current.is_table() {
            *current = toml::Value::Table(Default::default());
        }
        let table = current
            .as_table_mut()
            .ok_or_else(|| anyhow::anyhow!("configuration key '{}' is invalid", dotted))?;
        current = table
            .entry((*part).to_string())
            .or_insert_with(|| toml::Value::Table(Default::default()));
    }

    let table = current
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("configuration key '{}' is invalid", dotted))?;
    table.insert(parts[parts.len() - 1].to_string(), value);
    Ok(())
}

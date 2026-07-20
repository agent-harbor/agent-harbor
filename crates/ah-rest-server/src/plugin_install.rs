// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The experimental **production install activation** flow (Plugin-Framework X8c):
//! the call-site that makes installing a marketplace extra actually take effect in
//! a DEPLOYED `ah-rest-server` — end to end.
//!
//! X6 packages an extra (`ah-extra.json`), X7d lands its bundled agent skills, and
//! X8a spawns + supervises the ONE plugin host that auto-feeds the WebUI + TUI.
//! X8c closes the loop: installing an extra
//!
//!   1. **lands its bundled agent skills** into `ah-agents`
//!      ([`ah_agents::install_extra_agent_skills`], X7d) — real on-disk
//!      `SKILL.md` files for each skill-capable coding agent, AND
//!   2. **makes its plugin LIVE** in the already-running host: the extra's plugin
//!      package is copied into the supervised host's `plugins_dir` and the
//!      supervisor is [`reloaded`](PluginHostSupervisor::reload), so `serve.ts`
//!      re-discovers the full plugin set and the new plugin's workers start
//!      streaming frames / inbox into the shared [`PluginFrameHub`]. Its
//!      panel/inbox therefore appear over the existing live feed with no restart
//!      the caller pre-seeded.
//!
//! Disable/uninstall reverses BOTH halves: the landed skills are reconciled away
//! ([`ah_agents::uninstall_extra_agent_skills`]) and the plugin package is removed
//! from `plugins_dir` before a reload, so the host drops it and its frames stop.
//!
//! Everything is gated on `experimental.plugins`: with the flag off,
//! [`install_extra`] is a strict no-op (returns `None`) — nothing is copied,
//! nothing lands, and the host is never reloaded — so the default product is
//! unaffected.

use std::path::{Path, PathBuf};

use ah_agents::{LandedAgentSkill, install_extra_agent_skills, uninstall_extra_agent_skills};
use ah_domain_types::AgentSoftware;
use ah_plugin_protocol::gate::plugins_enabled;
use ah_plugin_protocol::marketplace::ExtraBundle;
use serde_json::Value;
use tracing::info;

use crate::plugin_host_supervisor::PluginHostSupervisor;

/// What an [`install_extra`] activation produced — the exact plugin package
/// directories written into the host `plugins_dir` and the exact skills landed
/// into `ah-agents`. Handed back to [`disable_extra`] to reconcile both halves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledExtra {
    /// The extra bundle id that was installed.
    pub extra: String,
    /// The plugin package directories copied into the host `plugins_dir` (one per
    /// `parts.plugins` entry), removed again on disable.
    pub plugin_dirs: Vec<PathBuf>,
    /// The agent skills landed by X7d (removed again on disable).
    pub landed_skills: Vec<LandedAgentSkill>,
}

/// Why an install activation failed.
#[derive(Debug, thiserror::Error)]
pub enum InstallActivationError {
    /// Copying a plugin package into the host `plugins_dir` failed.
    #[error("failed to stage plugin package {path:?} for extra '{extra}': {source}")]
    StagePlugin {
        /// The path that failed.
        path: PathBuf,
        /// The extra being installed.
        extra: String,
        /// The underlying IO error.
        #[source]
        source: std::io::Error,
    },
    /// Landing (or reconciling) the extra's bundled agent skills failed.
    #[error("failed to land agent skills for extra: {0}")]
    Skills(#[from] ah_agents::extras_translate::TranslationError),
}

/// Install an extra into a DEPLOYED, running server (X8c): land its agent skills
/// AND make its plugin live in the supervised host.
///
/// * `supervisor` — the live host supervisor (X8a) to reload once the plugin is
///   staged; when `None`, the plugin package is still staged + skills landed, but
///   no running host is reloaded (e.g. an install performed before the host is up).
/// * `config` — the resolved config JSON; the whole flow is gated on
///   `experimental.plugins` (off → returns `Ok(None)`, a strict no-op).
/// * `plugins_dir` — the supervised host's plugin package directory (the same
///   `AH_PLUGIN_HOST_PLUGINS_DIR` the host discovers from).
/// * `extra_dir` — where the extra's `ah-extra.json` and payload live.
/// * `bundle` — the parsed extra bundle (its `parts.plugins` drive the staging and
///   `parts.agentSkills` drive the X7d landing).
/// * `agents` / `agents_root` — the skill-capable agents to land for and the
///   isolated agent HOME/project root their skill trees hang off (X7d).
pub async fn install_extra(
    supervisor: Option<&PluginHostSupervisor>,
    config: &Value,
    plugins_dir: &Path,
    extra_dir: &Path,
    bundle: &ExtraBundle,
    agents: &[AgentSoftware],
    agents_root: &Path,
) -> Result<Option<InstalledExtra>, InstallActivationError> {
    // Gate: the whole framework is inert unless `experimental.plugins` is on. With
    // the flag off nothing is staged, nothing lands, and the host is not reloaded.
    if !plugins_enabled(config) {
        return Ok(None);
    }

    // (2) Stage each bundled plugin package into the host `plugins_dir` under a
    // directory named for its manifest id (so the host discovers it by id).
    let mut plugin_dirs = Vec::new();
    for rel in &bundle.plugins {
        let src = extra_dir.join(rel);
        let dest_name = plugin_package_name(&src).unwrap_or_else(|| bundle.id.clone());
        let dest = plugins_dir.join(&dest_name);
        copy_tree(&src, &dest).map_err(|source| InstallActivationError::StagePlugin {
            path: src.clone(),
            extra: bundle.id.clone(),
            source,
        })?;
        plugin_dirs.push(dest);
    }

    // (1) Land the extra's bundled agent skills into ah-agents (X7d).
    let landed_skills = install_extra_agent_skills(config, extra_dir, bundle, agents, agents_root)?;

    // Reload the running host so `serve.ts` re-discovers the plugin set and the
    // newly-staged plugin's workers start streaming into the shared hub — the
    // "goes LIVE without a caller-seeded restart" half.
    if let Some(sup) = supervisor {
        info!(extra = %bundle.id, "activating installed extra: reloading plugin host");
        sup.reload().await;
    }

    Ok(Some(InstalledExtra {
        extra: bundle.id.clone(),
        plugin_dirs,
        landed_skills,
    }))
}

/// Disable/uninstall a previously [`install_extra`]ed extra (X8c): reconcile the
/// landed agent skills AND drop the plugin from the running host.
///
/// Removes exactly the landed skill files (X7d reconciliation) and the staged
/// plugin package directories, then reloads the host so it no longer discovers the
/// plugin — its frames stop. Idempotent and best-effort on already-removed paths.
pub async fn disable_extra(
    supervisor: Option<&PluginHostSupervisor>,
    installed: &InstalledExtra,
) -> Result<(), InstallActivationError> {
    // Reconcile the landed agent skills (X7d): remove exactly what was landed.
    uninstall_extra_agent_skills(&installed.landed_skills)?;

    // Drop the plugin package(s) from the host `plugins_dir` so a reload no longer
    // discovers them.
    for dir in &installed.plugin_dirs {
        if dir.exists() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    // Reload the host so it re-discovers the (now-smaller) plugin set — the
    // disabled plugin's frames stop.
    if let Some(sup) = supervisor {
        info!(extra = %installed.extra, "disabling extra: reloading plugin host");
        sup.reload().await;
    }
    Ok(())
}

/// Read a plugin package's manifest `id` from `<dir>/ah-plugin.json`, used to name
/// the staged directory so the host discovers the plugin by its id.
fn plugin_package_name(dir: &Path) -> Option<String> {
    let manifest = std::fs::read_to_string(dir.join("ah-plugin.json")).ok()?;
    let value: Value = serde_json::from_str(&manifest).ok()?;
    value.get("id").and_then(Value::as_str).map(str::to_string)
}

/// Recursively copy a directory tree (files + subdirs) from `src` to `dest`,
/// creating `dest` and any parents. Used to stage a plugin package into the host
/// `plugins_dir`.
fn copy_tree(src: &Path, dest: &Path) -> std::io::Result<()> {
    if src.is_file() {
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(src, dest)?;
        return Ok(());
    }
    std::fs::create_dir_all(dest)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let from = entry.path();
        let to = dest.join(entry.file_name());
        if from.is_dir() {
            copy_tree(&from, &to)?;
        } else {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

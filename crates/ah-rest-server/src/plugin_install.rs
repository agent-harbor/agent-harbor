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

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, RwLock, Weak};

use ah_agents::{
    LandedAgentSkill, install_extra_agent_skills, skill_capable_agents,
    uninstall_extra_agent_skills,
};
use ah_domain_types::AgentSoftware;
use ah_plugin_protocol::gate::plugins_enabled;
use ah_plugin_protocol::marketplace::ExtraBundle;
use axum::{
    Json, Router,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::{info, warn};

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

// ---------------------------------------------------------------------------
// X8d — the flag-gated production HTTP endpoint that drives the X8c activation
// flow against the RUNNING supervised host.
//
// X8c built + proved `install_extra`/`disable_extra` as the server-owned
// activation primitive, but nothing on the deployed server invoked it, so a real
// API install did not activate a plugin. X8d closes that gap: it mounts
// `POST /api/v1/plugin/extras/{install,disable}` (under the existing
// `/api/v1/plugin/*` family, distinct from the LEGACY env-setup
// `/api/v1/extras/install` installer, which is untouched). The install handler
// resolves the extra bundle, stages + activates it against the same shared
// `PluginFrameHub` + supervised host the deployed server runs, and returns the
// landed skills + activated plugin id; disable reverses it. Both 404 when
// `experimental.plugins` is off.
// ---------------------------------------------------------------------------

/// Process-wide handle to the ONE supervised plugin host (X8a), registered by the
/// server (or a test) right after it spawns the host, so the flag-gated install /
/// disable HTTP handlers (X8d) can reach the RUNNING host to activate / deactivate
/// a plugin over the existing live feed. Stored as a [`Weak`] so registration never
/// keeps the child alive past the supervisor's own `Drop` — the server's teardown
/// still terminates the host with no orphan.
static HOST_SUPERVISOR: RwLock<Option<Weak<PluginHostSupervisor>>> = RwLock::new(None);

/// The extras activated through the endpoint, kept in memory so `disable` can
/// reverse EXACTLY what `install` staged + landed (the plugin dirs + skill files).
static INSTALLED: LazyLock<Mutex<HashMap<String, InstalledExtra>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Register the running plugin-host supervisor so the install / disable HTTP
/// endpoints can reach it. Called by the server after `spawn_if_enabled` (and by
/// the X8d test after it spawns the host).
pub fn register_host_supervisor(supervisor: &Arc<PluginHostSupervisor>) {
    *HOST_SUPERVISOR.write().expect("host supervisor registry") = Some(Arc::downgrade(supervisor));
}

/// Upgrade the registered supervisor handle, if a host is currently up.
pub(crate) fn current_supervisor() -> Option<Arc<PluginHostSupervisor>> {
    HOST_SUPERVISOR.read().ok()?.as_ref()?.upgrade()
}

/// `POST /api/v1/plugin/extras/install` body: an extra reference the server can
/// resolve to an [`ExtraBundle`], plus where to land its bundled agent skills.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallExtraRequest {
    /// The extra's directory (holds `ah-extra.json` + its plugin / skill payload).
    pub extra_dir: PathBuf,
    /// Where to land the extra's bundled agent skills (X7d). Falls back to
    /// `AH_PLUGIN_EXTRAS_AGENTS_ROOT` when omitted.
    #[serde(default)]
    pub agents_root: Option<PathBuf>,
}

/// `POST /api/v1/plugin/extras/disable` body: the extra id to deactivate.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisableExtraRequest {
    /// The extra bundle id previously installed via the install endpoint.
    pub extra: String,
}

/// The install endpoint's success result: the activated plugin id + the landed
/// skills, so a caller can confirm the plugin went live and its skills materialized.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallExtraResponse {
    /// The activated extra bundle id.
    pub extra: String,
    /// Whether the plugin was activated in the running host (always true on the
    /// success path — an inert/no-op flag-off install never reaches here).
    pub activated: bool,
    /// The plugin package directories staged into the host `plugins_dir`.
    pub plugin_dirs: Vec<String>,
    /// The `SKILL.md` paths landed into `ah-agents` (X7d).
    pub landed_skills: Vec<String>,
}

impl InstallExtraResponse {
    fn from_installed(installed: &InstalledExtra) -> Self {
        Self {
            extra: installed.extra.clone(),
            activated: true,
            plugin_dirs: installed.plugin_dirs.iter().map(|p| p.display().to_string()).collect(),
            landed_skills: installed
                .landed_skills
                .iter()
                .map(|s| s.path.display().to_string())
                .collect(),
        }
    }
}

/// Resolve the supervised host `plugins_dir` the deployed server discovers from —
/// the same `AH_PLUGIN_HOST_PLUGINS_DIR` [`PluginHostConfig::from_env`] reads.
fn host_plugins_dir() -> Option<PathBuf> {
    std::env::var_os("AH_PLUGIN_HOST_PLUGINS_DIR").map(PathBuf::from)
}

/// Parse an extra bundle from `<extra_dir>/ah-extra.json`.
fn load_bundle(extra_dir: &Path) -> Result<ExtraBundle, String> {
    let text = std::fs::read_to_string(extra_dir.join("ah-extra.json"))
        .map_err(|e| format!("failed to read ah-extra.json: {e}"))?;
    let value: Value =
        serde_json::from_str(&text).map_err(|e| format!("invalid ah-extra.json: {e}"))?;
    ExtraBundle::parse(&value)
        .ok_or_else(|| "ah-extra.json is not a valid extra bundle".to_string())
}

/// `POST /api/v1/plugin/extras/install` — resolve the referenced extra, stage +
/// activate its plugin in the RUNNING supervised host, and land its agent skills.
/// `404` when `experimental.plugins` is off. Distinct from the legacy
/// `/api/v1/extras/install` env-setup installer, which this does not touch.
pub async fn post_install_extra(Json(req): Json<InstallExtraRequest>) -> Response {
    if !crate::plugin_frames::plugin_frames_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(plugins_dir) = host_plugins_dir() else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "plugin host plugins dir is not configured (AH_PLUGIN_HOST_PLUGINS_DIR)",
        )
            .into_response();
    };
    let agents_root = req
        .agents_root
        .clone()
        .or_else(|| std::env::var_os("AH_PLUGIN_EXTRAS_AGENTS_ROOT").map(PathBuf::from));
    let Some(agents_root) = agents_root else {
        return (
            StatusCode::BAD_REQUEST,
            "agentsRoot must be provided (body or AH_PLUGIN_EXTRAS_AGENTS_ROOT)",
        )
            .into_response();
    };
    let bundle = match load_bundle(&req.extra_dir) {
        Ok(b) => b,
        Err(msg) => return (StatusCode::BAD_REQUEST, msg).into_response(),
    };

    // The HTTP gate already passed, so drive the X8c flow with the plugins gate on.
    let config = json!({ "experimental": { "plugins": true } });
    let supervisor = current_supervisor();
    match install_extra(
        supervisor.as_deref(),
        &config,
        &plugins_dir,
        &req.extra_dir,
        &bundle,
        skill_capable_agents(),
        &agents_root,
    )
    .await
    {
        Ok(Some(installed)) => {
            let body = InstallExtraResponse::from_installed(&installed);
            INSTALLED
                .lock()
                .expect("installed-extras registry")
                .insert(installed.extra.clone(), installed);
            (StatusCode::OK, Json(body)).into_response()
        }
        // The gate flipped off between the HTTP check and the flow: no activation.
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(err) => {
            warn!(error = %err, "plugin extra install failed");
            (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response()
        }
    }
}

/// `POST /api/v1/plugin/extras/disable` — reverse a prior install: reconcile the
/// landed skills, drop the plugin from the running host, and reload so its frames
/// stop. `404` when the framework is off or the extra was never installed here.
pub async fn post_disable_extra(Json(req): Json<DisableExtraRequest>) -> Response {
    if !crate::plugin_frames::plugin_frames_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let installed = INSTALLED.lock().expect("installed-extras registry").remove(&req.extra);
    let Some(installed) = installed else {
        return (
            StatusCode::NOT_FOUND,
            format!(
                "extra '{}' is not installed via the plugin endpoint",
                req.extra
            ),
        )
            .into_response();
    };
    let supervisor = current_supervisor();
    match disable_extra(supervisor.as_deref(), &installed).await {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({ "extra": installed.extra, "disabled": true })),
        )
            .into_response(),
        Err(err) => {
            // Re-park the record so a retry can reconcile it.
            INSTALLED
                .lock()
                .expect("installed-extras registry")
                .insert(installed.extra.clone(), installed);
            warn!(error = %err, "plugin extra disable failed");
            (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response()
        }
    }
}

/// The X8d plugin install / disable routes, mounted under `/api/v1` by the main
/// router (and by the X8d test) alongside [`crate::plugin_frames::routes`].
pub fn routes<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/plugin/extras/install", post(post_install_extra))
        .route("/plugin/extras/disable", post(post_disable_extra))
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

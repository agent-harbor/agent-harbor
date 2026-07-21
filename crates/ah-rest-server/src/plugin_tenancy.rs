// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The experimental **per-tenant plugin enablement** control plane
//! (Plugin-Framework X9b-2): the deployed answer to "enabling a plugin for one
//! tenant must NOT enable it for another" (Q1).
//!
//! Enablement is keyed by `(tenant, plugin)`. This module owns the process-wide
//! enablement registry the deployed server mutates, serializes it to the
//! `AH_PLUGIN_HOST_ENABLEMENT_FILE` the supervised host reads on (re)spawn, and
//! drives a host [`reload`](crate::plugin_host_supervisor::PluginHostSupervisor::reload)
//! so the change goes LIVE:
//!
//!   - **enable** `(tenant, plugin)` → add the row, rewrite the file, reload. The
//!     host now runs the plugin's tenant-tier work for THAT tenant (and its
//!     shared-tier work once, fanned to the enabled tenants), so the plugin's
//!     frames appear on that tenant's SSE feed — and on no other tenant's.
//!   - **disable** `(tenant, plugin)` → drop the row, rewrite, reload. The host no
//!     longer runs the plugin for that tenant, so its frames stop there while
//!     continuing for every other tenant that still has it enabled.
//!
//! Everything is gated on `experimental.plugins`: the HTTP endpoints 404 with the
//! flag off, and no enablement file is consulted on the default product (the host
//! is never spawned there).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

use axum::{
    Json, Router,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::info;

/// The process-wide per-tenant enablement registry: `tenant → { plugin ids }`.
/// This is the source of truth the enablement file is serialized from.
static ENABLEMENT: LazyLock<Mutex<BTreeMap<String, BTreeSet<String>>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

/// The on-disk shape the supervised host reads (`serve.ts` `loadEnablement`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct EnablementFile {
    tenants: BTreeMap<String, Vec<String>>,
}

/// Resolve the enablement file the host reads from (`AH_PLUGIN_HOST_ENABLEMENT_FILE`).
fn enablement_file_path() -> Option<PathBuf> {
    std::env::var_os("AH_PLUGIN_HOST_ENABLEMENT_FILE").map(PathBuf::from)
}

/// Serialize the current registry to the host enablement file (if one is
/// configured), so the next host (re)spawn discovers the up-to-date enablement.
pub fn sync_to_host_file() -> std::io::Result<()> {
    let Some(path) = enablement_file_path() else {
        return Ok(());
    };
    let file = {
        let map = ENABLEMENT.lock().expect("plugin enablement registry");
        EnablementFile {
            tenants: map
                .iter()
                .map(|(t, plugins)| (t.clone(), plugins.iter().cloned().collect()))
                .collect(),
        }
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(&file).expect("serialize enablement"),
    )
}

/// Enable `plugin` for `tenant` in the registry (idempotent). Does not itself
/// rewrite the file or reload — callers pair this with [`sync_to_host_file`] +
/// [`reload_host`].
pub fn enable(tenant: &str, plugin: &str) {
    ENABLEMENT
        .lock()
        .expect("plugin enablement registry")
        .entry(tenant.to_string())
        .or_default()
        .insert(plugin.to_string());
}

/// Disable `plugin` for `tenant` in the registry (idempotent). Returns whether a
/// row was actually removed.
pub fn disable(tenant: &str, plugin: &str) -> bool {
    let mut map = ENABLEMENT.lock().expect("plugin enablement registry");
    let removed = map.get_mut(tenant).map(|s| s.remove(plugin)).unwrap_or(false);
    if let Some(set) = map.get(tenant) {
        if set.is_empty() {
            map.remove(tenant);
        }
    }
    removed
}

/// Whether `plugin` is enabled for `tenant` (structural per-`(tenant, plugin)`
/// presence — the deployed analog of the broker's `is_enabled`).
pub fn is_enabled(tenant: &str, plugin: &str) -> bool {
    ENABLEMENT
        .lock()
        .expect("plugin enablement registry")
        .get(tenant)
        .map(|s| s.contains(plugin))
        .unwrap_or(false)
}

/// Clear the registry and rewrite the (now-empty) host enablement file. Used to
/// start a deployment (or a test) from a known clean enablement.
pub fn reset() -> std::io::Result<()> {
    ENABLEMENT.lock().expect("plugin enablement registry").clear();
    sync_to_host_file()
}

/// Reload the running supervised host so it re-reads the enablement file and
/// re-plans its per-tenant executions. Awaits until a fresh host is observed up, so
/// on return the new enablement is LIVE. No-op when no host is registered.
pub async fn reload_host() {
    if let Some(sup) = crate::plugin_install::current_supervisor() {
        sup.reload().await;
    }
}

/// Apply an enablement change end to end: rewrite the host file, then reload the
/// host and await the fresh child — so on return the change is streaming live.
async fn apply_and_reload() -> std::io::Result<()> {
    sync_to_host_file()?;
    reload_host().await;
    Ok(())
}

/// `POST /api/v1/plugin/enable` / `disable` body: the `(tenant, plugin)` pair.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnablementRequest {
    /// The tenant to (de)scope the plugin for.
    pub tenant: String,
    /// The plugin id (its manifest `id`).
    pub plugin: String,
}

/// `POST /api/v1/plugin/enable` — enable `(tenant, plugin)` on the RUNNING host:
/// record it, rewrite the host enablement file, and reload so the plugin goes live
/// for that tenant (and only that tenant). `404` when `experimental.plugins` is off.
pub async fn post_enable(Json(req): Json<EnablementRequest>) -> Response {
    if !crate::plugin_frames::plugin_frames_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    enable(&req.tenant, &req.plugin);
    info!(tenant = %req.tenant, plugin = %req.plugin, "enabling plugin for tenant; reloading host");
    if let Err(err) = apply_and_reload().await {
        return (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response();
    }
    (
        StatusCode::OK,
        Json(json!({ "tenant": req.tenant, "plugin": req.plugin, "enabled": true })),
    )
        .into_response()
}

/// `POST /api/v1/plugin/disable` — disable `(tenant, plugin)` on the RUNNING host:
/// drop the row, rewrite the file, reload. The plugin's frames stop for that tenant
/// while continuing for every other tenant that still has it enabled. `404` when
/// the framework is off.
pub async fn post_disable(Json(req): Json<EnablementRequest>) -> Response {
    if !crate::plugin_frames::plugin_frames_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let removed = disable(&req.tenant, &req.plugin);
    info!(tenant = %req.tenant, plugin = %req.plugin, "disabling plugin for tenant; reloading host");
    if let Err(err) = apply_and_reload().await {
        return (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response();
    }
    (
        StatusCode::OK,
        Json(json!({ "tenant": req.tenant, "plugin": req.plugin, "disabled": removed })),
    )
        .into_response()
}

/// The X9b-2 per-tenant enablement routes, mounted under `/api/v1` by the main
/// router alongside the other plugin routes.
pub fn routes<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/plugin/enable", post(post_enable))
        .route("/plugin/disable", post(post_disable))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enable_disable_is_per_tenant_and_serializes() {
        // Isolated to this process (nextest runs each test in its own process), so
        // the shared registry is clean here.
        let tmp = std::env::temp_dir().join(format!("ah-enablement-{}.json", std::process::id()));
        std::env::set_var("AH_PLUGIN_HOST_ENABLEMENT_FILE", &tmp);

        enable("tenant-a", "beacon");
        assert!(is_enabled("tenant-a", "beacon"));
        // Enabling for A did NOT enable for B (Q1, at the registry level).
        assert!(!is_enabled("tenant-b", "beacon"));

        sync_to_host_file().unwrap();
        let written: EnablementFile =
            serde_json::from_slice(&std::fs::read(&tmp).unwrap()).unwrap();
        assert_eq!(
            written.tenants.get("tenant-a").unwrap(),
            &vec!["beacon".to_string()]
        );
        assert!(!written.tenants.contains_key("tenant-b"));

        enable("tenant-b", "beacon");
        assert!(is_enabled("tenant-b", "beacon"));
        assert!(disable("tenant-a", "beacon"));
        assert!(!is_enabled("tenant-a", "beacon"));
        // B remains enabled after A is disabled.
        assert!(is_enabled("tenant-b", "beacon"));

        let _ = std::fs::remove_file(&tmp);
    }
}

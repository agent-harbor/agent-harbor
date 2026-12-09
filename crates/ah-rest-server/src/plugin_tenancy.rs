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
//!
//! **EX11 — the enablement file is a configuration projection.** The in-memory
//! registry below is ephemeral (not rehydrated on boot). EX11 makes the durable
//! source of truth the org's `extras` named config fragment: enabling a plugin
//! sets `extensions.<plugin>.enabled` ([`set_plugin_enabled_in_config`]) and, on
//! reload, the host file is regenerated FROM the merged configuration
//! ([`regenerate_host_file_from_config`]), so enablement survives restart.
//!
//! **Plugin options (protocol 1.2, PMON-M2).** The projection also carries each
//! enabled plugin's configured option values, `extensions.<plugin>.options`,
//! per tenant: the file gains `options: { <tenant>: { <plugin>: { <key>: <value> } } }`
//! beside `tenants`, which the host resolves against the plugin's declared
//! options at every (re)spawn. A configuration reload re-projects them
//! ([`reload_plugin_options`]) and, for each `(tenant, plugin)` whose values
//! changed, sends the running host a `plugin/options` notification instead of
//! reloading it (a reload restarts every worker and loses every plugin's state).
//! The values are projected unresolved: the host is their one interpreter
//! (`js-libs/plugin-host/src/plugin-options.ts`), checking them against the
//! manifest, filling in defaults and reporting `plugin_option_invalid` /
//! `plugin_option_missing`. A plugin's secrets never travel here: they stay in
//! the `secrets` capability.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, RwLock, Weak};

use ah_local_db::{ConfigFragmentsStore, Database, FragmentScope, NewConfigFragment};
use ah_plugin_protocol::messages::PluginOptionsParams;
use axum::{
    Extension, Json, Router,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tracing::info;

/// The process-wide per-tenant enablement registry: `tenant → { plugin ids }`.
/// This is the source of truth the enablement file is serialized from.
static ENABLEMENT: LazyLock<Mutex<BTreeMap<String, BTreeSet<String>>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

/// Process-wide handle to the server's [`Database`], registered by the server at
/// startup ([`register_plugin_db`]) so the LIVE `POST /api/v1/plugin/{enable,
/// disable}` handlers can persist enablement to the durable `extras` config
/// fragment (EX11) and regenerate the host-file projection FROM configuration —
/// rather than only mutating the ephemeral in-memory [`ENABLEMENT`] registry.
/// Stored as a [`Weak`] so registration never keeps the database alive past the
/// server's own teardown. When no database is registered (a pure unit / isolation
/// context that mounts [`routes`] without a server), the handlers fall back to
/// the ephemeral in-memory registry projected via [`sync_to_host_file`].
static PLUGIN_DB: RwLock<Option<Weak<Database>>> = RwLock::new(None);

/// Register the server's database so the enablement handlers persist to (and
/// project from) the durable `extensions` fragment. Called by the server once at
/// startup with `AppState.db`.
pub fn register_plugin_db(db: &Arc<Database>) {
    *PLUGIN_DB.write().expect("plugin db registry") = Some(Arc::downgrade(db));
}

/// Upgrade the registered database handle, if a server registered one.
pub(crate) fn current_plugin_db() -> Option<Arc<Database>> {
    PLUGIN_DB.read().ok()?.as_ref()?.upgrade()
}

/// One tenant's configured option values: `plugin -> { key -> value }`.
pub type TenantPluginOptions = BTreeMap<String, Map<String, Value>>;

/// The on-disk shape the supervised host reads (`serve.ts` `loadEnablement`).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
struct EnablementFile {
    tenants: BTreeMap<String, Vec<String>>,
    /// Protocol 1.2: each tenant's configured option values for its enabled
    /// plugins (`extensions.<plugin>.options`), unresolved. Omitted when empty,
    /// so a file without options is byte-identical to the pre-1.2 one.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    options: BTreeMap<String, TenantPluginOptions>,
}

/// Serializes every read-modify-write of the host enablement file, so a
/// configuration reload and an enablement change never interleave and lose
/// each other's half.
static HOST_FILE_LOCK: Mutex<()> = Mutex::new(());

/// Read the host enablement file at `path`; absent or unreadable is empty.
fn read_host_file(path: &std::path::Path) -> EnablementFile {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Read-modify-write the host enablement file under [`HOST_FILE_LOCK`]: `edit`
/// sees the file as it is on disk (what the running host last read, plus every
/// `plugin/options` already sent) and returns a value handed back to the
/// caller. A no-op without a configured file.
fn update_host_file<T>(edit: impl FnOnce(&mut EnablementFile) -> T) -> std::io::Result<Option<T>> {
    let Some(path) = enablement_file_path() else {
        return Ok(None);
    };
    let _guard = HOST_FILE_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut file = read_host_file(&path);
    let out = edit(&mut file);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(&file).expect("serialize enablement"),
    )?;
    Ok(Some(out))
}

/// Resolve the enablement file the host reads from (`AH_PLUGIN_HOST_ENABLEMENT_FILE`).
fn enablement_file_path() -> Option<PathBuf> {
    std::env::var_os("AH_PLUGIN_HOST_ENABLEMENT_FILE").map(PathBuf::from)
}

/// The option values the host enablement file holds for `plugin` of
/// `tenant`: what the supervised host last read (its projection of
/// `extensions.<plugin>.options`, plus every `plugin/options` sent since),
/// unresolved; `None` without a configured file, or when the file names no
/// options for that pair (the plugin then has only its declared defaults).
/// `repositories.read` checks a plugin's interest against these
/// (`crate::plugin_repositories`).
pub fn host_file_options(tenant: &str, plugin: &str) -> Option<Map<String, Value>> {
    let path = enablement_file_path()?;
    let _guard = HOST_FILE_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    read_host_file(&path).options.get(tenant)?.get(plugin).cloned()
}

/// Serialize the current registry to the host enablement file (if one is
/// configured), so the next host (re)spawn discovers the up-to-date enablement.
///
/// The configured option values already in the file are kept (the in-memory
/// registry holds enablement only); a tenant no longer enabled anywhere loses
/// its entry.
pub fn sync_to_host_file() -> std::io::Result<()> {
    let tenants: BTreeMap<String, Vec<String>> = {
        let map = ENABLEMENT.lock().expect("plugin enablement registry");
        map.iter()
            .map(|(t, plugins)| (t.clone(), plugins.iter().cloned().collect()))
            .collect()
    };
    update_host_file(|file| {
        file.options.retain(|tenant, _| tenants.contains_key(tenant));
        file.tenants = tenants;
    })
    .map(|_| ())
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
    if let Some(sup) = crate::plugin_host_supervisor::current_supervisor() {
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

/// Persist an enablement change to the durable `extensions` config fragment (EX11)
/// and regenerate the host-file projection FROM configuration, then reload the
/// host so the change goes live. This is the config-backed path the LIVE
/// `POST /api/v1/plugin/{enable,disable}` handlers take when a server has
/// registered its [`Database`]: the fragment is the source of truth and the
/// host file is a read-only projection, so enablement survives restart.
///
/// The request path updates only its authenticated org and then serializes the
/// already-hydrated in-memory projection. Cross-org enumeration is an internal
/// worker/startup operation and is deliberately unreachable from HTTP request
/// state.
async fn persist_and_reload(db: &Database, org: &str, plugin: &str, enabled: bool) -> Response {
    if let Err(err) = set_plugin_enabled_in_config(db, org, plugin, enabled).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to persist plugin enablement to config fragment: {err}"),
        )
            .into_response();
    }

    // Rehydrate only the authenticated org over its signed request
    // transaction. This preserves restart recovery for the touched org without
    // exposing the worker-only cross-org enumeration primitive to HTTP state.
    let org_ids = [org.to_string()];
    let (projected, projected_options) = match project_config(db, &org_ids).await {
        Ok(projected) => projected,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to project authenticated org enablement: {err}"),
            )
                .into_response();
        }
    };
    {
        let mut enablement = ENABLEMENT.lock().expect("plugin enablement registry");
        enablement.remove(org);
        if let Some(enabled) = projected.get(org) {
            enablement.insert(org.to_string(), enabled.iter().cloned().collect());
        }
    }
    // The host this reload spawns reads the org's option values from the file
    // too, so they are re-projected with its enablement.
    if let Err(err) = update_host_file(|file| {
        file.options.remove(org);
        if let Some(options) = projected_options.get(org) {
            file.options.insert(org.to_string(), options.clone());
        }
    }) {
        return (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response();
    }

    if let Err(err) = apply_and_reload().await {
        return (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response();
    }
    StatusCode::OK.into_response()
}

// =============================================================================
// EX11: the enablement file is a projection of the merged `extensions` fragment
// =============================================================================
//
// The in-memory [`ENABLEMENT`] registry above is ephemeral — it is not
// rehydrated on boot, so a restart used to lose every enablement. EX11 replaces
// it with **configuration**: enabling a plugin sets `extensions.<plugin>.enabled`
// in the org's `extensions` named fragment (CFG3 `config_fragments`), and the host
// enablement file is REGENERATED from the merged configuration on reload. The
// file is a read-only projection; the durable source of truth is the fragment,
// so enablement survives restart.

/// Read-modify-write the org's `extensions` fragment so `extensions.<plugin>.enabled`
/// is set to `enabled`, preserving every other Extra's keys and the fragment's
/// pins. This is the durable write the host enablement file projects from — the
/// deployed analog of `POST /api/v1/plugin/{enable,disable}` persisting to
/// configuration rather than to the ephemeral in-memory registry.
pub async fn set_plugin_enabled_in_config(
    db: &Database,
    org_id: &str,
    plugin: &str,
    enabled: bool,
) -> ah_local_db::Result<()> {
    let store = ConfigFragmentsStore::for_database(db);
    let existing = store
        .get_fragment(
            org_id,
            FragmentScope::Org,
            "",
            ah_extensions::fragment::FRAGMENT_NAME,
        )
        .await?;
    let (mut document, enforced) = existing
        .map(|f| (f.document, f.enforced))
        .unwrap_or_else(|| (json!({ "extensions": {} }), Vec::new()));
    set_enabled_in_document(&mut document, plugin, enabled);
    store
        .upsert_fragment(
            org_id,
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: ah_extensions::fragment::FRAGMENT_NAME.to_string(),
                document,
                enforced,
                updated_by: None,
            },
        )
        .await
}

/// Set `extensions.<plugin>.enabled = enabled` inside an `extras`-rooted fragment
/// document, creating the intermediate objects as needed and leaving every other
/// key untouched.
fn set_enabled_in_document(document: &mut serde_json::Value, plugin: &str, enabled: bool) {
    let root = document.as_object_mut().expect("extras fragment document is an object");
    root.entry("extensions".to_string())
        .or_insert_with(|| serde_json::Value::Object(Default::default()))
        .as_object_mut()
        .expect("extras subtree is an object")
        .entry(plugin.to_string())
        .or_insert_with(|| serde_json::Value::Object(Default::default()))
        .as_object_mut()
        .expect("per-extra entry is an object")
        .insert("enabled".to_string(), serde_json::Value::Bool(enabled));
}

/// Project the merged configuration for each org into the `tenant → { plugins }`
/// enablement map the host file carries: for every org, resolve the `extras`
/// fragment across scopes through the general engine and collect the effective
/// enabled set (`extensions.<name>.enabled = true`, minus any admin-disabled Extra).
///
/// This is the rehydration path — it reads ONLY from configuration, so it is
/// independent of the ephemeral in-memory [`ENABLEMENT`] registry.
pub async fn projected_enablement(
    db: &Database,
    org_ids: &[String],
) -> anyhow::Result<BTreeMap<String, Vec<String>>> {
    Ok(project_config(db, org_ids).await?.0)
}

/// Project each org's configured option values for its enabled plugins: the
/// `extensions.<plugin>.options` object of every plugin in the org's
/// [`projected_enablement`] set that has one, unresolved (the host checks them
/// against the manifest). An org with none is absent.
pub async fn projected_options(
    db: &Database,
    org_ids: &[String],
) -> anyhow::Result<BTreeMap<String, TenantPluginOptions>> {
    Ok(project_config(db, org_ids).await?.1)
}

/// Resolve each org's merged configuration once and project both halves of
/// the host file from it: the enabled plugins and their configured options.
async fn project_config(
    db: &Database,
    org_ids: &[String],
) -> anyhow::Result<(
    BTreeMap<String, Vec<String>>,
    BTreeMap<String, TenantPluginOptions>,
)> {
    // Only the database `extensions` fragment layers feed this projection; point the
    // file layers at non-existent paths so no stray on-disk config participates.
    let paths = config_core::paths::Paths {
        system: PathBuf::from("/nonexistent/ah-plugin-projection-system.toml"),
        user: PathBuf::from("/nonexistent/ah-plugin-projection-user.toml"),
        repo: None,
        repo_user: None,
        cli_config: None,
    };
    let mut out = BTreeMap::new();
    let mut options_out = BTreeMap::new();
    for org_id in org_ids {
        let selectors = crate::config::DbLayerSelectors {
            org_id,
            team_key: None,
            workspace_key: None,
            repo_key: None,
        };
        let resolved = crate::config::resolve_session_config(db, &selectors, &paths, None).await?;
        let enabled: Vec<String> = ah_extensions::fragment::effective_enabled_set(&resolved.json)
            .into_iter()
            .collect();
        let options = plugin_options_of(&resolved.json, &enabled);
        if !options.is_empty() {
            options_out.insert(org_id.clone(), options);
        }
        if !enabled.is_empty() {
            out.insert(org_id.clone(), enabled);
        }
    }
    Ok((out, options_out))
}

/// The `extensions.<plugin>.options` objects of the `enabled` plugins in a
/// merged configuration. A plugin with no options table (or an empty one, or a
/// value that is not a table) contributes nothing.
fn plugin_options_of(merged: &Value, enabled: &[String]) -> TenantPluginOptions {
    enabled
        .iter()
        .filter_map(|plugin| {
            let options = merged
                .get("extensions")?
                .get(plugin)?
                .get("options")?
                .as_object()
                .filter(|o| !o.is_empty())?;
            Some((plugin.clone(), options.clone()))
        })
        .collect()
}

/// Apply a configuration reload to the running plugins' options (protocol 1.2,
/// `specs/Plugin-Framework.md` § Plugin Options): re-project each org's
/// configured option values, and for every plugin the host runs for that org
/// (the file's `tenants`) whose values changed, send the host one
/// `plugin/options` notification, instead of reloading it. The host file is
/// updated in the same step, so a later (re)spawn reads the same values and the
/// next reload diffs against what the host now has. A reload that changes
/// nothing sends nothing. Enablement changes are not applied here: they take
/// the enablement endpoints' reload path.
///
/// Returns the notifications sent (to the registered supervisor, when one is
/// up; with none, only the file is updated).
pub async fn reload_plugin_options(
    db: &Database,
    org_ids: &[String],
) -> anyhow::Result<Vec<PluginOptionsParams>> {
    let (_, projected) = project_config(db, org_ids).await?;
    let changes = update_host_file(|file| {
        let mut changes = Vec::new();
        for org in org_ids {
            let new = projected.get(org).cloned().unwrap_or_default();
            let old = file.options.remove(org).unwrap_or_default();
            let running = file.tenants.get(org).cloned().unwrap_or_default();
            for plugin in running {
                let before = old.get(&plugin);
                let after = new.get(&plugin);
                if before != after {
                    changes.push(PluginOptionsParams {
                        plugin: plugin.clone(),
                        tenant: org.clone(),
                        options: after.cloned().unwrap_or_default(),
                        extra: Map::new(),
                    });
                }
            }
            if !new.is_empty() {
                file.options.insert(org.clone(), new);
            }
        }
        changes
    })?
    .unwrap_or_default();
    if !changes.is_empty() {
        // RSF-M3: a plugin's interests follow its options; release those the
        // new options no longer name (`crate::plugin_repositories`).
        tokio::spawn(crate::plugin_repositories::reconcile_plugin_interests());
    }
    if let Some(sup) = crate::plugin_host_supervisor::current_supervisor() {
        for change in &changes {
            info!(
                tenant = %change.tenant,
                plugin = %change.plugin,
                "plugin options changed; notifying the plugin host"
            );
            sup.send_plugin_options(change);
        }
    }
    Ok(changes)
}

/// Regenerate the host enablement file (`AH_PLUGIN_HOST_ENABLEMENT_FILE`) FROM
/// the merged configuration (see [`projected_enablement`] and
/// [`projected_options`]). Called on host
/// reload so the file the supervised host reads is always a fresh projection of
/// the durable `extensions` fragment — enablement therefore survives restart even
/// though the in-memory [`ENABLEMENT`] registry does not.
pub async fn regenerate_host_file_from_config(
    db: &Database,
    org_ids: &[String],
) -> anyhow::Result<()> {
    if enablement_file_path().is_none() {
        return Ok(());
    }
    let (tenants, options) = project_config(db, org_ids).await?;
    update_host_file(|file| *file = EnablementFile { tenants, options })?;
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
pub async fn post_enable(
    Extension(tenant): Extension<ah_local_db::TenantContext>,
    Json(req): Json<EnablementRequest>,
) -> Response {
    if !crate::plugin_frames::plugin_frames_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let authenticated_org = tenant.org_id().as_str();
    if req.tenant != authenticated_org {
        return StatusCode::FORBIDDEN.into_response();
    }
    // The in-memory registry remains an ephemeral cache; the durable source of
    // truth is the `extensions` fragment when a database is registered (EX11).
    enable(authenticated_org, &req.plugin);
    info!(tenant = %authenticated_org, plugin = %req.plugin, "enabling plugin for tenant; reloading host");
    match current_plugin_db() {
        Some(db) => {
            let resp = persist_and_reload(&db, authenticated_org, &req.plugin, true).await;
            if resp.status() != StatusCode::OK {
                return resp;
            }
        }
        None => {
            if let Err(err) = apply_and_reload().await {
                return (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response();
            }
        }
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
pub async fn post_disable(
    Extension(tenant): Extension<ah_local_db::TenantContext>,
    Json(req): Json<EnablementRequest>,
) -> Response {
    if !crate::plugin_frames::plugin_frames_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let authenticated_org = tenant.org_id().as_str();
    if req.tenant != authenticated_org {
        return StatusCode::FORBIDDEN.into_response();
    }
    let removed = disable(authenticated_org, &req.plugin);
    info!(tenant = %authenticated_org, plugin = %req.plugin, "disabling plugin for tenant; reloading host");
    match current_plugin_db() {
        Some(db) => {
            // Persist `extensions.<plugin>.enabled = false` and reproject; the fragment
            // (source of truth) records the disablement so it survives restart.
            let resp = persist_and_reload(&db, authenticated_org, &req.plugin, false).await;
            if resp.status() != StatusCode::OK {
                return resp;
            }
        }
        None => {
            if let Err(err) = apply_and_reload().await {
                return (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response();
            }
        }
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
    #[serial_test::serial(env)]
    fn enable_disable_is_per_tenant_and_serializes() {
        let _env = crate::test_env::EnvSnapshot::take();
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

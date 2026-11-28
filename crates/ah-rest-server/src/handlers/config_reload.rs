// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The general, admin-gated server-configuration reload
//! (`POST /api/v1/config/reload`, EX15).
//!
//! This is the ONE admin-gated reload that refreshes server configuration
//! WITHOUT a restart and reports per-subsystem effects. It dispatches per
//! subsystem — the `marketplace` subsystem is one plug-in among (eventually)
//! many, NOT a bespoke marketplace RPC. Designing the endpoint around
//! per-subsystem dispatch lets other subsystems join later by populating their
//! own optional effect field on [`ConfigReloadSubsystemEffect`].
//!
//! The `marketplace` subsystem re-scans the signed filesystem registry
//! (`--marketplace <DIR>` / `AH_EXTRAS_MARKETPLACE`, EX6) plus the
//! admin-managed offered set and diffs the resulting catalog against the
//! previous snapshot held in [`crate::state::MarketplaceCatalogState`],
//! returning `added` / `removed`. Each `removed` entry drives the EX16 removal →
//! disabled transition: it sets and PINS `extensions.<name>.disabled` in the org's
//! `extensions` config fragment (leaving the enabling `extensions.<name>.enabled` key
//! untouched — the pinned disabled marker shadows it as the fail-safe), reported
//! in the same reload result.
//!
//! See `specs/REST-Service/API.md` §"Config Reload",
//! `specs/CLI.md` §"`ah config reload`", and `specs/Extras.md`
//! §"Catalog management via the general config reload".

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use crate::state::MarketplaceCatalogSnapshot;
use ah_extensions::Registry;
use ah_local_db::{
    ConfigFragmentsStore, Database, FragmentScope, NewConfigFragment, TenantContext,
};
use ah_rest_api_contract::{
    ConfigReloadCatalogEntry, ConfigReloadDiff, ConfigReloadDiffEntry, ConfigReloadDisabledEntry,
    ConfigReloadRequest, ConfigReloadResponse, ConfigReloadSubsystemEffect,
};
use axum::{Extension, Json, extract::State};

use crate::DeploymentMode;
use crate::error::{ServerError, ServerResult};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::security_audit::SecurityAuditLogger;
use crate::state::AppState;

/// The stable subsystem name for the Marketplace catalog.
const MARKETPLACE_SUBSYSTEM: &str = "marketplace";

/// The stable subsystem name for the connected-servers catalog (Remote-Mode M3).
///
/// `ah servers add|remove` signal `POST /api/v1/config/reload {"subsystems":
/// ["servers"]}` after mutating `[servers.<name>]` so the running daemon
/// re-reads the catalog without a restart.
const SERVERS_SUBSYSTEM: &str = "servers";

/// Whether the authenticated principal may run the admin-gated config reload.
/// Mirrors the executor-management gate posture: an org owner / admin (or a
/// platform admin) is authorized; every other role — and an unauthenticated
/// caller carrying no role — is refused.
pub(crate) fn principal_is_admin(principal: &AuthenticatedTenantPrincipal) -> bool {
    principal.role.as_deref().is_some_and(|role| {
        matches!(role, "owner" | "admin" | "platform_admin")
            || ah_platform_api::middleware::role_grants(
                role,
                ah_platform_api::middleware::Permission::ManageExecutors,
            )
    })
}

/// Resolve the signed Marketplace registry directory the reload re-scans:
/// `AH_EXTRAS_MARKETPLACE` when set (the server's `--marketplace <DIR>`), else
/// the workspace's org-internal `.ah/org/extensions` set relative to the server's
/// working directory (the same default the browse endpoint uses).
fn marketplace_registry_dir() -> ServerResult<PathBuf> {
    if let Some(dir) = std::env::var_os("AH_EXTRAS_MARKETPLACE") {
        return Ok(PathBuf::from(dir));
    }
    let cwd = std::env::current_dir()
        .map_err(|err| ServerError::Internal(format!("failed to resolve workspace root: {err}")))?;
    Ok(cwd.join(".ah/org/extensions"))
}

/// The `servers` subsystem's reload: re-read the `[servers.<name>]` catalog from
/// the config file (without a restart) and report the resulting entries.
///
/// The daemon uses the refreshed catalog to (re)establish its connections to the
/// enabled servers (Federated-Remote-Daemon M1: its upstream connection pool,
/// told through [`crate::connected_servers::ServersCatalogObserver`]). The
/// reported `catalog` carries each server name with its URL in `title`.
fn reload_servers(
    subscriber: Option<&std::sync::Arc<crate::tray_metrics::MultiServerSubscriber>>,
    observer: Option<&std::sync::Arc<dyn crate::connected_servers::ServersCatalogObserver>>,
) -> ServerResult<ConfigReloadSubsystemEffect> {
    let path = crate::connected_servers::servers_config_path();
    let catalog = if path.exists() {
        let body = std::fs::read_to_string(&path).map_err(|err| {
            ServerError::Internal(format!(
                "failed to read servers config '{}': {err}",
                path.display()
            ))
        })?;
        ah_config_types::server::parse_servers_catalog(&body).map_err(ServerError::BadRequest)?
    } else {
        Default::default()
    };

    // Validate every entry as part of the reload so a malformed catalog is a
    // loud reload failure rather than a silently-skipped server.
    for (name, entry) in &catalog {
        entry
            .validate()
            .map_err(|err| ServerError::BadRequest(format!("server '{name}': {err}")))?;
        // A referenced `api_key_file` that cannot be read is the same class of
        // failure as a missing inline key: surface it now, not as a server that
        // silently never authenticates.
        entry
            .resolve_api_key()
            .map_err(|err| ServerError::BadRequest(format!("server '{name}': {err}")))?;
    }

    // Remote-Mode M4: re-point the workstation daemon's multi-server tray
    // aggregator at the refreshed catalog. Reconcile spawns subscriptions for
    // newly-added servers and tears them down for removed ones, so `ah servers
    // add|remove` (which triggers this reload) re-subscribes the tray without a
    // restart. Only meaningful on the resident daemon; a plain server carries no
    // subscriber and this is a no-op.
    //
    // Federated-Remote-Daemon M1: a daemon with an upstream connection pool
    // installs it as the observer. The pool owns the one connection per server
    // and feeds the tray aggregator itself, so the subscriber must not open a
    // second, independent subscription of its own.
    match (observer, subscriber) {
        (Some(observer), _) => observer.servers_catalog_changed(&catalog),
        (None, Some(subscriber)) => subscriber.reconcile(&catalog),
        (None, None) => {}
    }

    let entries: Vec<ConfigReloadCatalogEntry> = catalog
        .into_iter()
        .filter(|(_, entry)| entry.enabled)
        .map(|(name, entry)| ConfigReloadCatalogEntry {
            name,
            version: String::new(),
            title: Some(entry.url),
        })
        .collect();

    Ok(ConfigReloadSubsystemEffect {
        registry: Some(path.display().to_string()),
        catalog: entries,
        ..Default::default()
    })
}

/// `POST /api/v1/config/reload`
///
/// The general admin-gated server-configuration reload. Reloads configuration
/// without a restart and reports per-subsystem effects. Select subsystems with
/// `subsystems`; when omitted, only `"marketplace"` is reloaded.
///
/// Admin-gated: a non-admin (or unauthenticated) caller is refused with `403`
/// and the denial is audit-logged. Only an admin-gated request re-runs the
/// reload / re-scans the registry + offered set. The host's `servers` catalog
/// requires a platform administrator in multi-tenant deployments.
#[utoipa::path(
    post,
    path = "/api/v1/config/reload",
    request_body = ConfigReloadRequest,
    responses(
        (status = 200, description = "Per-subsystem reload effects", body = ConfigReloadResponse),
        (status = 400, description = "Unknown subsystem or a subsystem reload failure"),
        (status = 403, description = "Caller is not an administrator")
    ),
    tag = "extras"
)]
pub async fn config_reload(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Json(req): Json<ConfigReloadRequest>,
) -> ServerResult<Json<ConfigReloadResponse>> {
    let requested = req.subsystems.unwrap_or_else(|| vec![MARKETPLACE_SUBSYSTEM.to_string()]);

    // Authorize the entire request before dispatching any subsystem. The
    // servers catalog belongs to the host operator, not to the requesting org:
    // its paths, upstream URLs, and authenticated subscriptions must not become
    // available to an organization administrator in a multi-tenant deployment.
    let denial = if !principal_is_admin(&principal) {
        Some("config reload requires an administrator")
    } else if state.config.deployment_mode == DeploymentMode::MultiTenant
        && requested.iter().any(|name| name == SERVERS_SUBSYSTEM)
        && principal.role.as_deref() != Some("platform_admin")
    {
        Some("servers config reload requires a platform administrator")
    } else {
        None
    };
    if let Some(reason) = denial {
        // Audit-log the refusal (mirrors the publication.approve denial posture)
        // before returning 403, so a non-admin reload attempt is durably
        // recorded for security review.
        let subject = principal.user_id.as_deref().unwrap_or("anonymous");
        let logger = SecurityAuditLogger::new(&state.db, &tenant_ctx);
        let _ = logger
            .log_authz_failure(
                "unknown",
                subject,
                "/api/v1/config/reload",
                "config.reload",
                reason,
            )
            .await;
        return Err(ServerError::Forbidden(reason.to_string()));
    }

    // Per-subsystem dispatch. `marketplace` is one subsystem; new subsystems
    // plug in here by populating their own effect. When `subsystems` is omitted,
    // only the marketplace is reloaded.

    let mut subsystems = BTreeMap::new();
    for name in requested {
        match name.as_str() {
            MARKETPLACE_SUBSYSTEM => {
                let effect = reload_marketplace(&state, &tenant_ctx).await?;
                subsystems.insert(MARKETPLACE_SUBSYSTEM.to_string(), effect);
            }
            SERVERS_SUBSYSTEM => {
                let effect = reload_servers(
                    state.multi_server_tray.as_ref(),
                    state.servers_catalog_observer.as_ref(),
                )?;
                subsystems.insert(SERVERS_SUBSYSTEM.to_string(), effect);
            }
            other => {
                return Err(ServerError::BadRequest(format!(
                    "unknown config subsystem '{other}'"
                )));
            }
        }
    }

    // A configuration reload: the practice-owned resources of the
    // organization follow it (Enabled-Practices EP5).
    state.practice_resources.request(tenant_ctx.org_id().as_str());

    // And so do the option values of the plugins the organization runs
    // (protocol 1.2, `specs/Plugin-Framework.md` § Plugin Options): a changed
    // `extensions.<plugin>.options` reaches the running plugin as a
    // `plugin/options` notification, without reloading the host. Inert unless
    // `experimental.plugins` is on; a failure here does not fail the reload.
    if crate::plugin_frames::plugin_frames_enabled() {
        let org = [tenant_ctx.org_id().as_str().to_string()];
        if let Err(error) = crate::plugin_tenancy::reload_plugin_options(&state.db, &org).await {
            tracing::warn!(%error, "config reload: re-projecting plugin options failed");
        }
    }
    Ok(Json(ConfigReloadResponse { subsystems }))
}

/// The `marketplace` subsystem's reload: re-scan the signed registry, union the
/// admin-managed offered set, diff against the previous snapshot, drive each
/// removal into the disabled transition, and persist the new snapshot.
async fn reload_marketplace(
    state: &AppState,
    tenant_ctx: &TenantContext,
) -> ServerResult<ConfigReloadSubsystemEffect> {
    let org_id = tenant_ctx.org_id().as_str().to_string();
    let registry_dir = marketplace_registry_dir()?;

    // Re-scan the signed registry (EX6): the published catalog, name → (version,
    // title).
    let registry = Registry::new(&registry_dir);
    let published = registry
        .list_published()
        .map_err(|err| ServerError::BadRequest(err.to_string()))?;

    // The effective catalog is the published set UNIONed with the admin-managed
    // offered set (an admin "add" that is not a registry publish). Registry
    // entries carry a version + title; an offered-only entry carries neither.
    let mut catalog: BTreeMap<String, ConfigReloadCatalogEntry> = BTreeMap::new();
    for extra in published {
        let title = (!extra.info.description.is_empty()).then(|| extra.info.description.clone());
        catalog.insert(
            extra.name.clone(),
            ConfigReloadCatalogEntry {
                name: extra.name,
                version: extra.latest_version,
                title,
            },
        );
    }
    for name in state.marketplace_catalog.offered_for(&org_id) {
        catalog.entry(name.clone()).or_insert_with(|| ConfigReloadCatalogEntry {
            name,
            version: String::new(),
            title: None,
        });
    }

    // The name → version snapshot the diff is computed against.
    let new_snapshot: MarketplaceCatalogSnapshot = catalog
        .iter()
        .map(|(name, entry)| (name.clone(), entry.version.clone()))
        .collect();

    // Diff against the previous snapshot. The FIRST reload has no prior snapshot,
    // so it establishes the baseline (everything currently offered is `added`).
    let previous = state.marketplace_catalog.snapshot_for(&org_id);
    let (previous, has_previous) = match previous {
        Some(prev) => (prev, true),
        None => (MarketplaceCatalogSnapshot::new(), false),
    };
    let previous_names: BTreeSet<&String> = previous.keys().collect();
    let new_names: BTreeSet<&String> = new_snapshot.keys().collect();

    let added: Vec<ConfigReloadDiffEntry> = if has_previous {
        new_names
            .difference(&previous_names)
            .map(|name| ConfigReloadDiffEntry {
                name: (*name).clone(),
                version: new_snapshot[*name].clone(),
            })
            .collect()
    } else {
        new_snapshot
            .iter()
            .map(|(name, version)| ConfigReloadDiffEntry {
                name: name.clone(),
                version: version.clone(),
            })
            .collect()
    };
    let removed: Vec<ConfigReloadDiffEntry> = previous_names
        .difference(&new_names)
        .map(|name| ConfigReloadDiffEntry {
            name: (*name).clone(),
            version: previous[*name].clone(),
        })
        .collect();

    // Wire each `removed` entry into the removal → disabled flow (EX16): if an
    // org/team had the Extra enabled, transition it to the pinned disabled state
    // rather than dropping the enablement key.
    let mut disabled = Vec::new();
    for entry in &removed {
        if let Some(disabled_entry) =
            transition_removed_to_disabled(&state.db, &org_id, &entry.name).await?
        {
            disabled.push(disabled_entry);
        }
    }

    // Wire each `added` entry into the EX16 re-add transition: a re-appearing
    // Extra clears any pinned disabled state it previously carried, so the
    // retained `extensions.<name>.enabled` key resumes governing enablement.
    for entry in &added {
        transition_added_clears_disabled(&state.db, &org_id, &entry.name).await?;
    }

    // Persist the just-scanned catalog as the new snapshot for the next reload.
    state.marketplace_catalog.set_snapshot(&org_id, new_snapshot);

    Ok(ConfigReloadSubsystemEffect {
        registry: Some(registry_dir.display().to_string()),
        catalog: catalog.into_values().collect(),
        diff: ConfigReloadDiff { added, removed },
        disabled,
    })
}

/// Read-modify-write the org's `extensions` fragment so a REMOVED offered Extra is
/// transitioned to the pinned disabled state (EX16): set `extensions.<name>.disabled
/// = true` and pin `extensions.<name>.disabled` in the fragment's `enforced` array,
/// leaving the enabling `extensions.<name>.enabled` key untouched (the pinned
/// disabled marker shadows it — the fail-safe). Returns the reported disabled
/// entry when a transition was applied (i.e. the Extra had an enablement row
/// worth disabling), else `None`.
///
/// Mirrors [`crate::plugin_tenancy::set_plugin_enabled_in_config`]: the durable
/// source of truth is the CFG3 `config_fragments` store reached over the pool.
async fn transition_removed_to_disabled(
    db: &Database,
    org_id: &str,
    name: &str,
) -> ServerResult<Option<ConfigReloadDisabledEntry>> {
    const REMOVED_REASON: &str = "removed-from-catalog";

    let store = ConfigFragmentsStore::for_database(db);
    let existing = store
        .get_fragment(
            org_id,
            FragmentScope::Org,
            "",
            ah_extensions::fragment::FRAGMENT_NAME,
        )
        .await
        .map_err(|err| ServerError::Internal(format!("failed to read extras fragment: {err}")))?;

    // Only orgs that actually enabled the Extra need the fail-safe transition;
    // if there is no fragment yet, or no enablement row for this Extra, there is
    // nothing dependent to disable.
    let Some(fragment) = existing else {
        return Ok(None);
    };
    let (mut document, mut enforced) = (fragment.document, fragment.enforced);
    if !ah_extensions::has_enabled_key(&document, name) {
        return Ok(None);
    }

    // Any admin-supplied remediation the fragment already carries (EX16) is
    // preserved and reported alongside the disabled entry; EX15 supplies only the
    // reason (and never overwrites a reason an admin already set).
    let existing_str = |document: &serde_json::Value, key: &str| -> Option<String> {
        document
            .get("extensions")
            .and_then(|e| e.get(name))
            .and_then(|entry| entry.get(key))
            .and_then(|v| v.as_str())
            .map(str::to_string)
    };
    let remediation = existing_str(&document, "remediation");
    let remediation_file = existing_str(&document, "remediation-file");

    // Set + pin `extensions.<name>.disabled` via the shared EX16 state-machine helper,
    // leaving the enabling key untouched.
    ah_extensions::apply_removed_disabled(
        &mut document,
        &mut enforced,
        name,
        &ah_extensions::RemovalRemediation {
            reason: Some(REMOVED_REASON.to_string()),
            remediation: remediation.clone(),
            remediation_file: remediation_file.clone(),
            markdown: None,
        },
    );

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
        .map_err(|err| ServerError::Internal(format!("failed to write extras fragment: {err}")))?;
    Ok(Some(ConfigReloadDisabledEntry {
        name: name.to_string(),
        reason: Some(REMOVED_REASON.to_string()),
        remediation,
        remediation_file,
    }))
}

/// Read-modify-write the org's `extensions` fragment so a RE-ADDED offered Extra
/// clears any pinned disabled state it previously carried (EX16 re-add
/// transition): remove `extensions.<name>.disabled` (and its pin) plus the remediation
/// keys, so the retained `extensions.<name>.enabled` key resumes governing
/// enablement. A no-op when the org has no fragment, or the Extra is not currently
/// disabled there.
async fn transition_added_clears_disabled(
    db: &Database,
    org_id: &str,
    name: &str,
) -> ServerResult<()> {
    let store = ConfigFragmentsStore::for_database(db);
    let existing = store
        .get_fragment(
            org_id,
            FragmentScope::Org,
            "",
            ah_extensions::fragment::FRAGMENT_NAME,
        )
        .await
        .map_err(|err| ServerError::Internal(format!("failed to read extras fragment: {err}")))?;

    let Some(fragment) = existing else {
        return Ok(());
    };
    let (mut document, mut enforced) = (fragment.document, fragment.enforced);
    // Nothing to clear unless the Extra is currently disabled here.
    if document
        .get("extensions")
        .and_then(|e| e.get(name))
        .and_then(|entry| entry.get("disabled"))
        .is_none()
    {
        return Ok(());
    }

    ah_extensions::clear_disabled(&mut document, &mut enforced, name);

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
        .map_err(|err| ServerError::Internal(format!("failed to write extras fragment: {err}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `servers` subsystem reload re-reads the `[servers.<name>]` catalog
    /// from the config file (pointed at via `AH_SERVERS_CONFIG`) and reports the
    /// enabled entries — no restart, no `400 unknown subsystem`.
    #[test]
    #[serial_test::serial(env)]
    fn test_servers_subsystem_reload_reads_catalog() {
        let _env = crate::test_env::EnvSnapshot::take();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
ui = "tui"

[servers.dev]
url = "https://dev.harbor.corp"
auth_mode = "api_key"
api_key = "secret"
enabled = true

[servers.old]
url = "https://old.harbor.corp"
auth_mode = "header"
enabled = false
"#,
        )
        .unwrap();

        std::env::set_var("AH_SERVERS_CONFIG", &path);
        let effect = reload_servers(None, None).expect("servers reload succeeds");
        std::env::remove_var("AH_SERVERS_CONFIG");

        // Only the enabled server is reported; the disabled one is filtered out.
        assert_eq!(effect.catalog.len(), 1);
        let dev = &effect.catalog[0];
        assert_eq!(dev.name, "dev");
        assert_eq!(dev.title.as_deref(), Some("https://dev.harbor.corp"));
    }

    /// Federated-Remote-Daemon M1: the reload tells an installed observer (the
    /// daemon's upstream connection pool) the whole validated catalog,
    /// disabled entries included, so the pool can drop what was disabled.
    #[test]
    #[serial_test::serial(env)]
    fn test_servers_subsystem_reload_notifies_the_catalog_observer() {
        use std::sync::{Arc, Mutex};
        struct Recorder(Mutex<Vec<Vec<(String, bool)>>>);
        impl crate::connected_servers::ServersCatalogObserver for Recorder {
            fn servers_catalog_changed(
                &self,
                catalog: &std::collections::BTreeMap<String, ah_config_types::server::ServerEntry>,
            ) {
                self.0.lock().unwrap().push(
                    catalog.iter().map(|(name, entry)| (name.clone(), entry.enabled)).collect(),
                );
            }
        }
        let _env = crate::test_env::EnvSnapshot::take();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[servers.a]\nurl = \"http://127.0.0.1:1\"\nauth_mode = \"header\"\n\n[servers.b]\nurl = \"http://127.0.0.1:2\"\nauth_mode = \"header\"\nenabled = false\n",
        )
        .unwrap();
        std::env::set_var("AH_SERVERS_CONFIG", &path);
        let recorder = Arc::new(Recorder(Mutex::new(Vec::new())));
        let observer: Arc<dyn crate::connected_servers::ServersCatalogObserver> = recorder.clone();
        let effect = reload_servers(None, Some(&observer)).expect("servers reload succeeds");
        std::env::remove_var("AH_SERVERS_CONFIG");
        assert_eq!(effect.catalog.len(), 1);
        let calls = recorder.0.lock().unwrap();
        assert_eq!(
            *calls,
            vec![vec![("a".to_string(), true), ("b".to_string(), false)]]
        );
    }

    /// A missing catalog file is a clean empty reload, not an error.
    #[test]
    #[serial_test::serial(env)]
    fn test_servers_subsystem_reload_missing_file_is_empty() {
        let _env = crate::test_env::EnvSnapshot::take();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("does-not-exist.toml");
        std::env::set_var("AH_SERVERS_CONFIG", &path);
        let effect = reload_servers(None, None).expect("missing catalog is empty, not an error");
        std::env::remove_var("AH_SERVERS_CONFIG");
        assert!(effect.catalog.is_empty());
    }
}

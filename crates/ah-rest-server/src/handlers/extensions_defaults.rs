// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-scope Extensions-defaults editor surface (EX17) —
//! `GET/PUT /api/v1/extensions/defaults`.
//!
//! This is the server side of the WebUI per-scope defaults editors + the launch
//! dialog's offered-extras fetch. Both read/write the **EX11 `extras` named
//! config fragment** (CFG3 `config_fragments`, per `(org_id, scope, scope_key,
//! "extensions")`) — the SAME subtree the resolver reads and the same write seam the
//! per-tenant plugin enablement control plane
//! ([`crate::plugin_tenancy::set_plugin_enabled_in_config`]) and the EX16 config
//! reload ([`crate::handlers::config_reload`]) use. No bespoke extras store is
//! invented here.
//!
//! - **GET** reads the enabled set AT the requested scope (`extensions.<name>.enabled
//!   = true`, each entry carrying its `extensions.<name>.options.<key>` overrides and
//!   the EX16 `extensions.<name>.disabled` fail-safe state) from the single scope
//!   fragment, plus the computed effective UNION resolved across the scopes via
//!   [`crate::config::resolve_session_config`].
//! - **PUT** read-modify-writes the scope fragment: `add` sets
//!   `extensions.<name>.enabled = true` (+ any option overrides), `remove` sets
//!   `extensions.<name>.enabled = false` (removals win), preserving every unrelated
//!   key and the fragment's `enforced` pins — so a pinned-disabled Extension (EX16)
//!   is never resurrected by a higher-scope enable. It then re-reads and returns
//!   the updated view.
//!
//! See `specs/Extensions.md` §"Configuration-Backed Enablement" and
//! `specs/REST-Service/API.md` §"Extensions".

use std::collections::BTreeMap;

use ah_extensions::fragment::{self, FRAGMENT_NAME};
use ah_local_db::{ConfigFragmentsStore, Database, FragmentScope, NewConfigFragment, TeamContext};
use ah_rest_api_contract::{
    ExtensionDefaultsResponse, ExtensionEnablementEntry, ExtensionEnablementState,
    ExtensionOptionsScope, SetExtensionDefaultsRequest,
};
use axum::extract::{Query, State};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::config::{DbLayerSelectors, resolve_session_config};
use crate::error::{ServerError, ServerResult};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::security_audit::SecurityAuditLogger;
use crate::state::AppState;

/// Query parameters for `GET /api/v1/extensions/defaults`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionDefaultsQuery {
    /// The scope to read (`org` | `team` | `workspace` | `repo`).
    pub scope: String,
    /// The workspace identity (`ws_<ULID>`), when the scope is `workspace`.
    pub workspace_id: Option<String>,
    /// The repo id, when the scope is `repo`.
    pub repo_id: Option<i64>,
}

/// Parse a scope token into the typed contract enum, returning a `400` for an
/// unknown value.
fn parse_scope(token: &str) -> ServerResult<ExtensionOptionsScope> {
    ExtensionOptionsScope::parse(token)
        .ok_or_else(|| ServerError::BadRequest(format!("unknown extras-defaults scope '{token}'")))
}

/// Whether the authenticated principal may write the per-scope Extensions defaults.
/// Mirrors the config-reload gate posture (EX15): an org owner / admin (or a
/// platform admin) is authorized; every other role — and an unauthenticated
/// caller carrying no role — is refused.
fn principal_is_admin(principal: &AuthenticatedTenantPrincipal) -> bool {
    principal.role.as_deref().is_some_and(|role| {
        matches!(role, "owner" | "admin" | "platform_admin")
            || ah_platform_api::middleware::role_grants(
                role,
                ah_platform_api::middleware::Permission::ManageExecutors,
            )
    })
}

/// Map a contract scope + the `workspaceId` / `repoId` selectors onto the CFG3
/// fragment scope + scope_key. The org scope key is empty; the team scope key is
/// the caller's active team (from the OT2 [`TeamContext`], `None` ⇒ org-level);
/// the workspace key is the workspace's `ws_<ULID>` catalog identity, which must
/// name a workspace of the caller's team (`404` otherwise — the DB workspace
/// scope is keyed by identity, never by the catalog's internal integer id); the
/// repo key is the numeric repo id stringified.
async fn resolve_scope(
    state: &AppState,
    scope: ExtensionOptionsScope,
    team_ctx: &TeamContext,
    workspace_id: Option<&str>,
    repo_id: Option<i64>,
) -> ServerResult<(FragmentScope, String)> {
    match scope {
        ExtensionOptionsScope::Org => Ok((FragmentScope::Org, String::new())),
        ExtensionOptionsScope::Team => Ok((
            FragmentScope::Team,
            team_ctx.team().map(|t| t.as_str().to_string()).unwrap_or_default(),
        )),
        ExtensionOptionsScope::Workspace => {
            let uid = workspace_id.ok_or_else(|| {
                ServerError::BadRequest("scope=workspace requires workspaceId".to_string())
            })?;
            let workspace =
                crate::handlers::workspaces::workspace_in_caller_scope(state, team_ctx, uid)
                    .await?;
            Ok((FragmentScope::Workspace, workspace.uid))
        }
        ExtensionOptionsScope::Repo => {
            let id = repo_id
                .ok_or_else(|| ServerError::BadRequest("scope=repo requires repoId".to_string()))?;
            Ok((FragmentScope::Repo, id.to_string()))
        }
    }
}

/// Read an optional string field off one Extension's per-extra object.
fn str_field(entry: &Value, key: &str) -> Option<String> {
    entry.get(key).and_then(|v| v.as_str()).map(str::to_string)
}

/// Extract the `extensions.<name>.options.<key>` overrides as a `key → stringified
/// value` map, or `None` when the Extension carries no options.
fn options_map(entry: &Value) -> Option<BTreeMap<String, String>> {
    let opts = entry.get("options")?.as_object()?;
    if opts.is_empty() {
        return None;
    }
    let mut out = BTreeMap::new();
    for (key, value) in opts {
        let stringified = match value {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        out.insert(key.clone(), stringified);
    }
    Some(out)
}

/// Build one enablement entry from an Extension's per-extra object in an
/// `extras`-rooted document. A `disabled = true` marker (EX16) surfaces the
/// remediation the WebUI renders as a disabled card.
fn entry_from_value(name: &str, entry: &Value) -> ExtensionEnablementEntry {
    let disabled = entry.get("disabled").and_then(|d| d.as_bool()).unwrap_or(false);
    ExtensionEnablementEntry {
        name: name.to_string(),
        // Title / affects_sessions are catalog-manifest facts, not config keys;
        // they are surfaced by the enablement-list endpoint, not the fragment.
        title: str_field(entry, "title"),
        affects_sessions: None,
        state: if disabled {
            ExtensionEnablementState::Disabled
        } else {
            ExtensionEnablementState::Enabled
        },
        disabled_reason: str_field(entry, "disabled-reason"),
        remediation: str_field(entry, "remediation"),
        remediation_file: str_field(entry, "remediation-file"),
        remediation_markdown: str_field(entry, "disabled-md"),
        options: options_map(entry),
    }
}

/// The enablement entries carried by an `extras`-rooted document: every Extension
/// with `enabled = true` (the enabled set) plus every `disabled = true` marker
/// (EX16 — never silently omitted). Works on a single scope fragment (the
/// at-scope set) and on the merged document (the effective UNION) alike.
fn document_entries(document: &Value) -> Vec<ExtensionEnablementEntry> {
    let mut out = Vec::new();
    if let Some(obj) = document.get("extensions").and_then(|e| e.as_object()) {
        for (name, entry) in obj {
            let enabled = entry.get("enabled").and_then(|e| e.as_bool()).unwrap_or(false);
            let disabled = entry.get("disabled").and_then(|d| d.as_bool()).unwrap_or(false);
            if enabled || disabled {
                out.push(entry_from_value(name, entry));
            }
        }
    }
    out
}

/// Point the file/env/CLI config layers at non-existent paths so the effective
/// UNION reflects ONLY the database `extensions` fragments (the editable per-scope
/// defaults) — the same DB-only projection the plugin-enablement rehydration
/// uses.
fn db_only_paths() -> config_core::paths::Paths {
    config_core::paths::Paths {
        system: std::path::PathBuf::from("/nonexistent/ah-extras-defaults-system.toml"),
        user: std::path::PathBuf::from("/nonexistent/ah-extras-defaults-user.toml"),
        repo: None,
        repo_user: None,
        cli_config: None,
    }
}

/// Assemble the [`ExtensionDefaultsResponse`] for a scope: the at-scope enabled set
/// (from the single scope fragment) + the computed effective UNION (from the
/// merged database configuration). Shared by GET (read) and PUT (re-read).
async fn build_defaults_response(
    state: &AppState,
    team_ctx: &TeamContext,
    scope: ExtensionOptionsScope,
    workspace_id: Option<&str>,
    repo_id: Option<i64>,
) -> ServerResult<ExtensionDefaultsResponse> {
    let db: &Database = state.db.as_ref();
    let org_id = team_ctx.org_id().as_str().to_string();
    let (frag_scope, scope_key) =
        resolve_scope(state, scope, team_ctx, workspace_id, repo_id).await?;

    // The enabled set AT this scope: the single scope fragment, read directly.
    let store = ConfigFragmentsStore::for_database(db);
    let at_scope_doc = store
        .get_fragment(&org_id, frag_scope, &scope_key, FRAGMENT_NAME)
        .await
        .map_err(|err| ServerError::Internal(format!("failed to read extras fragment: {err}")))?
        .map(|f| f.document)
        .unwrap_or_else(|| json!({ "extensions": {} }));
    let enabled = document_entries(&at_scope_doc);

    // The effective UNION across org/team/workspace/repo: merge the database
    // fragment layers for the selectors in play (org always; team/workspace/repo
    // when selected) and read the merged `extras` subtree by construction.
    let paths = db_only_paths();
    // The workspace layer applies only when the scope read is the workspace's:
    // `scope_key` is then its validated identity.
    let workspace_key =
        matches!(scope, ExtensionOptionsScope::Workspace).then_some(scope_key.as_str());
    let repo_key = repo_id.map(|id| id.to_string());
    let selectors = DbLayerSelectors {
        org_id: &org_id,
        team_key: team_ctx.team().map(|t| t.as_str()),
        workspace_key,
        repo_key: repo_key.as_deref(),
    };
    let resolved = resolve_session_config(db, &selectors, &paths, None).await.map_err(|err| {
        ServerError::Internal(format!("failed to resolve effective config: {err}"))
    })?;
    let effective = document_entries(&resolved.json);

    Ok(ExtensionDefaultsResponse {
        scope,
        workspace_id: matches!(scope, ExtensionOptionsScope::Workspace).then(|| scope_key.clone()),
        repo_id: matches!(scope, ExtensionOptionsScope::Repo).then_some(repo_id).flatten(),
        enabled,
        effective: Some(effective),
    })
}

/// `GET /api/v1/extensions/defaults?scope=org|team|workspace|repo[&workspaceId=…|&repoId=…]`
///
/// Read a scope's enabled Extension set (each entry carrying its per-scope option
/// overrides + EX16 disabled state) plus the computed effective UNION across
/// scopes. Backed by the EX11 `extensions` config fragment.
#[utoipa::path(
    get,
    path = "/api/v1/extensions/defaults",
    params(
        ("scope" = String, Query, description = "The scope to read: org | team | workspace | repo"),
        ("workspaceId" = Option<String>, Query, description = "The workspace identity (`ws_<ULID>`), when scope=workspace"),
        ("repoId" = Option<i64>, Query, description = "The repo id, when scope=repo")
    ),
    responses(
        (status = 200, description = "The scope's enabled set + the effective union", body = ExtensionDefaultsResponse),
        (status = 400, description = "Unknown scope or a missing required selector")
    ),
    tag = "extras"
)]
pub async fn get_extra_defaults(
    Extension(team_ctx): Extension<TeamContext>,
    State(state): State<AppState>,
    Query(query): Query<ExtensionDefaultsQuery>,
) -> ServerResult<Json<ExtensionDefaultsResponse>> {
    let scope = parse_scope(&query.scope)?;
    let resp = build_defaults_response(
        &state,
        &team_ctx,
        scope,
        query.workspace_id.as_deref(),
        query.repo_id,
    )
    .await?;
    Ok(Json(resp))
}

/// `PUT /api/v1/extensions/defaults`
///
/// Add/remove Extensions from a scope's enabled set (removals win) — writing the
/// `extensions.<name>.enabled` (+ `extensions.<name>.options.<key>`) keys of the EX11
/// `extensions` config fragment at the chosen scope (read-modify-write, preserving
/// unrelated keys + pins), then re-read and return the updated view.
///
/// Admin-gated (consistent with the EX15 config reload): a non-admin (or
/// unauthenticated) caller is refused with `403` and the denial is audit-logged.
#[utoipa::path(
    put,
    path = "/api/v1/extensions/defaults",
    request_body = SetExtensionDefaultsRequest,
    responses(
        (status = 200, description = "The updated scope set + effective union", body = ExtensionDefaultsResponse),
        (status = 400, description = "Unknown scope or a missing required selector"),
        (status = 403, description = "Caller is not an administrator")
    ),
    tag = "extras"
)]
pub async fn set_extra_defaults(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Json(req): Json<SetExtensionDefaultsRequest>,
) -> ServerResult<Json<ExtensionDefaultsResponse>> {
    if !principal_is_admin(&principal) {
        // Audit-log the refusal (mirrors the config-reload denial posture)
        // before returning 403, so a non-admin write attempt is durably recorded.
        let subject = principal.user_id.as_deref().unwrap_or("anonymous");
        let logger = SecurityAuditLogger::new(&state.db, team_ctx.tenant());
        let _ = logger
            .log_authz_failure(
                "unknown",
                subject,
                "/api/v1/extensions/defaults",
                "extras.defaults.write",
                "caller is not an administrator",
            )
            .await;
        return Err(ServerError::Forbidden(
            "writing extras defaults requires an administrator".to_string(),
        ));
    }

    let org_id = team_ctx.org_id().as_str().to_string();
    let (frag_scope, scope_key) = resolve_scope(
        &state,
        req.scope,
        &team_ctx,
        req.workspace_id.as_deref(),
        req.repo_id,
    )
    .await?;

    // Read-modify-write the scope fragment: start from the existing document +
    // pins (or an empty `extras` document), mutate only the touched per-extra
    // keys, and upsert. This is the same seam the plugin-enablement control plane
    // and the EX16 reload use — no second extras store.
    let store = ConfigFragmentsStore::for_database(state.db.as_ref());
    let existing = store
        .get_fragment(&org_id, frag_scope, &scope_key, FRAGMENT_NAME)
        .await
        .map_err(|err| ServerError::Internal(format!("failed to read extras fragment: {err}")))?;
    let (mut document, enforced) = existing
        .map(|f| (f.document, f.enforced))
        .unwrap_or_else(|| (json!({ "extensions": {} }), Vec::new()));

    // Apply adds first, then removes — so a name that is both added and removed is
    // left disabled (removals win).
    for add in &req.add {
        let entry = fragment::per_extra_entry(&mut document, &add.name);
        entry.insert("enabled".to_string(), Value::Bool(true));
        if let Some(options) = &add.options {
            if !options.is_empty() {
                let opts = entry
                    .entry("options".to_string())
                    .or_insert_with(|| Value::Object(Default::default()))
                    .as_object_mut()
                    .expect("options subtree is an object");
                for (key, value) in options {
                    opts.insert(key.clone(), Value::String(value.clone()));
                }
            }
        }
    }
    for name in &req.remove {
        let entry = fragment::per_extra_entry(&mut document, name);
        entry.insert("enabled".to_string(), Value::Bool(false));
    }

    store
        .upsert_fragment(
            &org_id,
            &NewConfigFragment {
                scope: frag_scope,
                scope_key: scope_key.clone(),
                fragment_name: FRAGMENT_NAME.to_string(),
                document,
                enforced,
                updated_by: principal.user_id.clone(),
            },
        )
        .await
        .map_err(|err| ServerError::Internal(format!("failed to write extras fragment: {err}")))?;
    // A configuration-fragment write: the practice-owned resources of the
    // organization follow it (Enabled-Practices EP5).
    state.practice_resources.request(team_ctx.org_id().as_str());

    let resp = build_defaults_response(
        &state,
        &team_ctx,
        req.scope,
        req.workspace_id.as_deref(),
        req.repo_id,
    )
    .await?;
    Ok(Json(resp))
}

/// `GET /api/v1/extensions` without a category: each offered Extension (the
/// server's installed store and built-ins), and each one the organization's
/// configuration names, with its enablement for the caller's organization and
/// team (REST-Service/API.md § Extensions), plus the server's own effective
/// default set and installed store.
pub(crate) async fn extension_listing(
    state: &AppState,
    team_ctx: &TeamContext,
) -> ServerResult<ah_rest_api_contract::ExtensionsListResponse> {
    use ah_extensions::store::ExtensionStore as _;

    let db: &Database = state.db.as_ref();
    let org_id = team_ctx.org_id().as_str().to_string();
    let team_key = team_ctx.team().map(|t| t.as_str().to_string());
    let store = ConfigFragmentsStore::for_database(db);
    let read = |scope: FragmentScope, key: String| {
        let store = store.clone();
        let org_id = org_id.clone();
        async move {
            store
                .get_fragment(&org_id, scope, &key, FRAGMENT_NAME)
                .await
                .map_err(|err| {
                    ServerError::Internal(format!("failed to read extensions fragment: {err}"))
                })
                .map(|fragment| {
                    fragment.map(|f| f.document).unwrap_or_else(|| json!({ "extensions": {} }))
                })
        }
    };
    let org_doc = read(FragmentScope::Org, String::new()).await?;
    let team_doc = match &team_key {
        Some(team) => Some(read(FragmentScope::Team, team.clone()).await?),
        None => None,
    };
    let selectors = DbLayerSelectors {
        org_id: &org_id,
        team_key: team_key.as_deref(),
        workspace_key: None,
        repo_key: None,
    };
    let resolved =
        resolve_session_config(db, &selectors, &db_only_paths(), None)
            .await
            .map_err(|err| {
                ServerError::Internal(format!("failed to resolve effective config: {err}"))
            })?;
    let effective: BTreeMap<String, ExtensionEnablementEntry> = document_entries(&resolved.json)
        .into_iter()
        .map(|entry| (entry.name.clone(), entry))
        .collect();
    let enables =
        |doc: &Value, name: &str| doc["extensions"][name]["enabled"].as_bool().unwrap_or(false);

    let paths = super::extensions::host_paths();
    let provenance = config_core::load_all(&paths, None)
        .map_err(|err| ServerError::Internal(format!("failed to load configuration: {err}")))?
        .provenance;
    let host = ah_extensions::manage::effective_default(&provenance);
    let installed = ah_extensions::manage::installed_extensions();

    // The manifests: the installed store and the built-ins (blocking reads).
    let manifests = tokio::task::spawn_blocking(|| {
        let store = super::connector_catalog::served_extension_store();
        let mut names: std::collections::BTreeSet<String> =
            ah_extensions::manage::installed_extensions().into_iter().collect();
        names.extend(store.builtins().entries().map(|entry| entry.name.clone()));
        names
            .into_iter()
            .filter_map(|name| {
                let dir = store.extension_dir(&name)?;
                let extra = ah_extensions::load_extension(&dir).ok()?;
                Some((name, extra))
            })
            .collect::<BTreeMap<_, _>>()
    })
    .await
    .map_err(|err| ServerError::Internal(format!("listing extensions failed: {err}")))?;

    let mut names: std::collections::BTreeSet<String> = manifests.keys().cloned().collect();
    names.extend(effective.keys().cloned());
    let extensions = names
        .into_iter()
        .map(|name| {
            let manifest = manifests.get(&name).map(|extra| &extra.manifest);
            let entry = effective.get(&name);
            let mut scopes = Vec::new();
            if enables(&org_doc, &name) {
                scopes.push("tenant".to_string());
            }
            if team_doc.as_ref().is_some_and(|doc| enables(doc, &name)) {
                scopes.push("team".to_string());
            }
            let host_enabled = host.effective.contains(&name);
            if host_enabled {
                scopes.push("host".to_string());
            }
            let state = match entry.map(|entry| entry.state) {
                Some(ExtensionEnablementState::Disabled) => "disabled",
                Some(ExtensionEnablementState::Enabled) => "enabled",
                None if host_enabled => "enabled",
                None => "available",
            };
            ah_rest_api_contract::ExtensionListing {
                title: manifest
                    .and_then(|m| m.title.clone())
                    .or_else(|| entry.and_then(|e| e.title.clone())),
                version: manifest.map(|m| m.version.clone()),
                description: manifest.map(|m| m.description.clone()),
                affects_sessions: manifests
                    .get(&name)
                    .is_some_and(|extra| extra.manifest.affects_sessions()),
                state: state.to_string(),
                scopes,
                options: entry
                    .and_then(|entry| entry.options.clone())
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(key, value)| (key, Value::String(value)))
                    .collect(),
                disabled_reason: entry.and_then(|e| e.disabled_reason.clone()),
                remediation: entry.and_then(|e| e.remediation.clone()),
                remediation_file: entry.and_then(|e| e.remediation_file.clone()),
                name,
            }
        })
        .collect();
    Ok(ah_rest_api_contract::ExtensionsListResponse {
        extensions,
        default: host.effective,
        installed,
        clamped: host.clamped,
    })
}

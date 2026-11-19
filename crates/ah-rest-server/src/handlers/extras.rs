// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Extras management REST endpoints (`/api/v1/extras`) — the list/info/add/
//! remove/install/publish surface used by the CLI, GUI, and (later) the
//! Marketplace. See `specs/Extras.md` §"REST surface".
//!
//! The handlers delegate to the SHARED service ([`ah_extras::manage`]) that the
//! `ah extras` CLI uses, so the REST surface and the CLI never diverge:
//! `add --from` / `install --from` reduce to the add-from-file primitive
//! ([`ah_extras::load_extra`]), edits land in the `[extensions] default` set at the
//! chosen config scope, and the EX3 monotonic policy floor composes the
//! effective set. The Marketplace fetch (`install` without `from`) and `publish`
//! are honestly deferred to EX6.

use axum::extract::{Path, Query, State};
use axum::{Extension, Json};

use crate::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use crate::sdk_auth::SdkAuthContext;
use crate::state::AppState;
use ah_local_db::TenantContext;
use serde::Deserialize;

use crate::error::{ServerError, ServerResult};
use ah_extras::audit::JsonlAuditSink;
use ah_extras::manage::{self, ExtrasScope, PublishRequest, PublishTarget, TrustPolicy};
use ah_extras::market::PublishedExtra;
use ah_extras::{OrgContext, PublisherIdentity, Registry};
use ah_rest_api_contract::{
    AddExtraRequest, ExtraCredentialInfo, ExtraInfo, ExtraMcpServerInfo, ExtrasListResponse,
    ExtrasMutationResponse, MarketplaceBrowseResponse, MarketplaceExtraSummary,
    PublishExtraRequest, PublishExtraResponse,
};
use config_core::paths::Paths;
use config_core::provenance::Provenance;

/// Resolve the host's config file paths (the layers `ah` itself merges).
fn host_paths() -> Paths {
    config_core::paths::discover_paths(None)
}

/// Resolve the host's config provenance (the per-scope `[extensions] default`
/// history the floor composes).
fn host_provenance(paths: &Paths) -> ServerResult<Provenance> {
    Ok(config_core::load_all(paths, None)
        .map_err(|err| ServerError::Internal(format!("failed to load configuration: {err}")))?
        .provenance)
}

/// Resolve the host's install-time trust policy from the merged
/// `[extensions.trust]` config (EX7). A load hiccup falls back to the engine
/// default (`warn` on unsigned, no signature requirement).
fn host_trust_policy(paths: &Paths) -> TrustPolicy {
    let json = config_core::load_all(paths, None)
        .map(|r| r.json)
        .unwrap_or(serde_json::Value::Null);
    let trust = json.get("extensions").and_then(|e| e.get("trust"));
    let unsigned = trust.and_then(|t| t.get("unsigned")).and_then(|v| v.as_str());
    let require_signature =
        trust.and_then(|t| t.get("require-signature")).and_then(|v| v.as_bool());
    TrustPolicy::from_tokens(unsigned, require_signature)
}

/// Map a scope token from the request into the typed [`ExtrasScope`].
fn parse_scope(scope: Option<&str>) -> ServerResult<ExtrasScope> {
    match scope {
        None => Ok(ExtrasScope::User),
        Some(token) => {
            ExtrasScope::parse(token).map_err(|err| ServerError::BadRequest(err.to_string()))
        }
    }
}

/// Convert the service's manifest summary into the REST contract type.
fn to_contract_info(info: manage::ExtraInfoData) -> ExtraInfo {
    ExtraInfo {
        name: info.name,
        version: info.version,
        description: info.description,
        privileged: info.privileged,
        content_address: info.content_address,
        skills: info.skills,
        mcp_servers: info
            .mcp_servers
            .into_iter()
            .map(|m| ExtraMcpServerInfo {
                name: m.name,
                transport: m.transport,
                url: m.url,
                command: m.command,
            })
            .collect(),
        credentials: info
            .credentials
            .into_iter()
            .map(|c| ExtraCredentialInfo {
                name: c.name,
                kind: c.kind,
                scopes: c.scopes,
                inject_as: Some(c.inject_as),
            })
            .collect(),
        plugins: info.plugins,
        ui_plugins: info.ui_plugins,
        active_proxy_plugins: info.active_proxy_plugins,
        affects_sessions: info.affects_sessions,
    }
}

/// Convert one enumerated published Extra into the browse contract summary,
/// carrying the latest version's capability-audit surface (MCP hosts, credential
/// scopes, plugins) so a reviewer can inspect it before install.
fn to_marketplace_summary(published: PublishedExtra) -> MarketplaceExtraSummary {
    let PublishedExtra {
        name,
        versions,
        latest_version,
        publisher_id,
        info,
    } = published;
    MarketplaceExtraSummary {
        name,
        versions,
        latest_version,
        publisher_id,
        description: info.description,
        privileged: info.privileged,
        content_address: info.content_address,
        skills: info.skills,
        mcp_servers: info
            .mcp_servers
            .into_iter()
            .map(|m| ExtraMcpServerInfo {
                name: m.name,
                transport: m.transport,
                url: m.url,
                command: m.command,
            })
            .collect(),
        credentials: info
            .credentials
            .into_iter()
            .map(|c| ExtraCredentialInfo {
                name: c.name,
                kind: c.kind,
                scopes: c.scopes,
                inject_as: Some(c.inject_as),
            })
            .collect(),
        plugins: info.plugins,
        ui_plugins: info.ui_plugins,
        active_proxy_plugins: info.active_proxy_plugins,
        affects_sessions: info.affects_sessions,
    }
}

/// Query parameters for `GET /api/v1/marketplace/extras`.
#[derive(Debug, Default, Deserialize)]
pub struct MarketplaceBrowseQuery {
    /// The registry root to browse (an outward Marketplace mirror or a
    /// `.ah/org/extras` directory). When omitted, the workspace's org-internal
    /// `.ah/org/extras` set (relative to the server's working directory) is used.
    pub registry: Option<String>,
    /// An optional case-insensitive search term matched against each Extra's
    /// name and description.
    pub q: Option<String>,
}

/// Browse the Extras PUBLISHED in a Marketplace registry — the registry-catalog
/// counterpart to `GET /api/v1/extras` (which lists the local store). Enumerates
/// each published Extra with its versions, publisher id, and the latest
/// version's declared-capability audit surface (MCP hosts, credential scopes,
/// plugins) so the surface can be reviewed before install. Filters by `q`
/// (matched against name + description) when provided.
#[utoipa::path(
    get,
    path = "/api/v1/marketplace/extras",
    params(
        ("registry" = Option<String>, Query, description = "Registry root to browse; defaults to the workspace .ah/org/extras"),
        ("q" = Option<String>, Query, description = "Case-insensitive search over name + description")
    ),
    responses(
        (status = 200, description = "The published-Extra catalog", body = MarketplaceBrowseResponse),
        (status = 400, description = "The registry root could not be enumerated")
    ),
    tag = "extras"
)]
pub async fn browse_marketplace(
    Query(query): Query<MarketplaceBrowseQuery>,
) -> ServerResult<Json<MarketplaceBrowseResponse>> {
    let root = match query.registry.clone() {
        Some(root) => std::path::PathBuf::from(root),
        None => {
            let cwd = std::env::current_dir().map_err(|err| {
                ServerError::Internal(format!("failed to resolve workspace root: {err}"))
            })?;
            cwd.join(".ah/org/extras")
        }
    };
    let registry = Registry::new(&root);
    let published = registry
        .list_published()
        .map_err(|err| ServerError::BadRequest(err.to_string()))?;

    let needle = query.q.as_deref().map(str::to_lowercase);
    let extras = published
        .into_iter()
        .filter(|p| match &needle {
            Some(needle) => {
                p.name.to_lowercase().contains(needle)
                    || p.info.description.to_lowercase().contains(needle)
            }
            None => true,
        })
        .map(to_marketplace_summary)
        .collect();

    Ok(Json(MarketplaceBrowseResponse {
        registry: root.display().to_string(),
        extras,
    }))
}

/// List Extras: the effective default set (after the policy floor) and the
/// Extra names installed in the local store.
#[utoipa::path(
    get,
    path = "/api/v1/extras",
    responses(
        (status = 200, description = "The effective default set + installed store", body = ExtrasListResponse),
        (status = 500, description = "Internal server error")
    ),
    tag = "extras"
)]
pub async fn list_extras() -> ServerResult<Json<ExtrasListResponse>> {
    let paths = host_paths();
    let provenance = host_provenance(&paths)?;
    let set = manage::effective_default(&provenance);
    let installed = manage::installed_extras();
    Ok(Json(ExtrasListResponse {
        default: set.effective,
        installed,
        clamped: set.clamped,
    }))
}

/// Show an installed Extra's parsed manifest.
#[utoipa::path(
    get,
    path = "/api/v1/extras/{name}",
    params(("name" = String, Path, description = "The Extra name as stored in the local store")),
    responses(
        (status = 200, description = "The Extra manifest summary", body = ExtraInfo),
        (status = 404, description = "Extra not installed")
    ),
    tag = "extras"
)]
pub async fn get_extra(Path(name): Path<String>) -> ServerResult<Json<ExtraInfo>> {
    let info = manage::extra_info(&name).map_err(|err| ServerError::NotFound(err.to_string()))?;
    Ok(Json(to_contract_info(info)))
}

/// Add an Extra to the `[extensions] default` set at the chosen scope. `from`
/// add-from-files a local source into the store first (the primitive the
/// Marketplace install reduces to).
#[utoipa::path(
    post,
    path = "/api/v1/extras",
    request_body = AddExtraRequest,
    responses(
        (status = 200, description = "The Extra was added to the default set", body = ExtrasMutationResponse),
        (status = 400, description = "Invalid request or add-from-file failure")
    ),
    tag = "extras"
)]
pub async fn add_extra(
    State(state): State<AppState>,
    Json(req): Json<AddExtraRequest>,
) -> ServerResult<Json<ExtrasMutationResponse>> {
    let paths = host_paths();
    let scope = parse_scope(req.scope.as_deref())?;
    let from = req.from.as_ref().map(std::path::PathBuf::from);
    let policy = host_trust_policy(&paths);
    let outcome = manage::add_extra(&paths, &req.name, from.as_deref(), scope, &policy)
        .map_err(|err| ServerError::BadRequest(err.to_string()))?;
    // An Extension install, update or removal in the server's store, which
    // every organization resolves: their practice-owned resources follow it
    // (Enabled-Practices EP5).
    state.practice_resources.request_all();
    Ok(Json(ExtrasMutationResponse {
        scope: scope.as_str().to_string(),
        reference: req.name,
        default: outcome.default,
        floor_warning: outcome.floor_warning,
    }))
}

/// Query parameters for `DELETE /api/v1/extras/{name}`.
#[derive(Debug, Default, Deserialize)]
pub struct RemoveExtraQuery {
    /// The config scope to edit (`user` | `repo` | `repo-user`); default `user`.
    pub scope: Option<String>,
    /// Also delete the Extra's files from the local store.
    #[serde(default)]
    pub purge: bool,
}

/// Remove an Extra from the `[extensions] default` set at the chosen scope.
#[utoipa::path(
    delete,
    path = "/api/v1/extras/{name}",
    params(
        ("name" = String, Path, description = "The Extra name to remove"),
        ("scope" = Option<String>, Query, description = "Config scope: user (default), repo, repo-user"),
        ("purge" = Option<bool>, Query, description = "Also delete the Extra's files from the store")
    ),
    responses(
        (status = 200, description = "The Extra was removed from the default set", body = ExtrasMutationResponse),
        (status = 400, description = "Invalid request")
    ),
    tag = "extras"
)]
pub async fn remove_extra(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Query(query): Query<RemoveExtraQuery>,
) -> ServerResult<Json<ExtrasMutationResponse>> {
    let paths = host_paths();
    let scope = parse_scope(query.scope.as_deref())?;
    let default = manage::remove_extra(&paths, &name, scope, query.purge)
        .map_err(|err| ServerError::BadRequest(err.to_string()))?;
    // An Extension install, update or removal in the server's store, which
    // every organization resolves: their practice-owned resources follow it
    // (Enabled-Practices EP5).
    state.practice_resources.request_all();
    Ok(Json(ExtrasMutationResponse {
        scope: scope.as_str().to_string(),
        reference: name,
        default,
        floor_warning: None,
    }))
}

/// Install an Extra (`name[@version]`). With `from`, install reduces to the
/// add-from-file primitive; with `marketplace`, the signed, versioned artifact
/// is fetched and its Ed25519 signature verified against the registry trust
/// anchor before it reduces to the same add-from-file path.
#[utoipa::path(
    post,
    path = "/api/v1/extras/install",
    request_body = AddExtraRequest,
    responses(
        (status = 200, description = "The Extra was installed and added to the default set", body = ExtrasMutationResponse),
        (status = 400, description = "Invalid request, verification failure, or no install source")
    ),
    tag = "extras"
)]
pub async fn install_extra(
    State(state): State<AppState>,
    Json(req): Json<AddExtraRequest>,
) -> ServerResult<Json<ExtrasMutationResponse>> {
    let paths = host_paths();
    let scope = parse_scope(req.scope.as_deref())?;
    let from = req.from.as_ref().map(std::path::PathBuf::from);
    let marketplace = req.marketplace.as_ref().map(std::path::PathBuf::from);
    let policy = host_trust_policy(&paths);
    let outcome = manage::install_extra(
        &paths,
        &req.name,
        from.as_deref(),
        scope,
        marketplace.as_deref(),
        &policy,
    )
    .map_err(|err| ServerError::BadRequest(err.to_string()))?;
    // An Extension install, update or removal in the server's store, which
    // every organization resolves: their practice-owned resources follow it
    // (Enabled-Practices EP5).
    state.practice_resources.request_all();
    Ok(Json(ExtrasMutationResponse {
        scope: scope.as_str().to_string(),
        reference: req.name,
        default: outcome.default,
        floor_warning: outcome.floor_warning,
    }))
}

/// Publish an Extra: sign + version + content-address it and write the artifact
/// to a registry. An outward publish is gated by the `publication.approve`
/// grant (resolved from the workspace `.ah/org/org.toml`); `orgInternal`
/// publishes to `.ah/org/extras` without it. A denied publish is audit-logged
/// and returns `403`.
///
/// An Extension that declares site packs takes neither path: it is promoted
/// to `.ah/org/extras` (`orgInternal`) or published to `marketplace` only
/// once a person approved each pack's exact version for it (`org.change`
/// for the organization's set; for the Marketplace, that promotion first and
/// then `publication.approve`; `specs/Extensions.md` § "Promotion and
/// publication"). Until then the call raises the approval requests, writes
/// nothing and returns `403` naming them (`SITE_PACK_UNAPPROVED`,
/// `SITE_PACK_UNREVIEWED`); calling again after the approval publishes.
#[utoipa::path(
    post,
    path = "/api/v1/extras/publish",
    request_body = PublishExtraRequest,
    responses(
        (status = 200, description = "The Extra was published", body = PublishExtraResponse),
        (status = 400, description = "Invalid request or publish failure"),
        (status = 403, description = "Requester lacks the publication.approve grant, or a site pack's exact version waits for a person's approval")
    ),
    tag = "extras"
)]
#[allow(clippy::too_many_arguments)]
pub async fn publish_extra(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Json(req): Json<PublishExtraRequest>,
) -> ServerResult<Json<PublishExtraResponse>> {
    let repo_root = std::env::current_dir()
        .map_err(|err| ServerError::Internal(format!("failed to resolve workspace root: {err}")))?;
    let path = std::path::PathBuf::from(&req.path);
    if ah_extras::load_extra(&path).is_ok_and(|extra| !extra.manifest.site_packs.is_empty()) {
        let caller = super::approvals::resolve_caller(
            &principal,
            &tenant_principal,
            sdk.as_ref().map(|sdk| &sdk.0),
        );
        return publish_site_pack_extension(&state, &tenant, &caller.id, &repo_root, &req)
            .await
            .map(Json);
    }
    let org = OrgContext::load(&repo_root)
        .map_err(|err| ServerError::Internal(format!("failed to load org context: {err}")))?;
    let publisher =
        PublisherIdentity::load_or_create(&ah_extras::extras_store_root(), req.requester.clone())
            .map_err(|err| {
            ServerError::Internal(format!("failed to load publisher identity: {err}"))
        })?;

    let (target, registry_root) = if req.org_internal {
        (PublishTarget::OrgInternal, repo_root.join(".ah/org/extras"))
    } else {
        let root = req.marketplace.as_ref().map(std::path::PathBuf::from).ok_or_else(|| {
            ServerError::BadRequest(
                "outward publish requires `marketplace` (or set `orgInternal`)".to_string(),
            )
        })?;
        (PublishTarget::Outward, root)
    };

    let audit = JsonlAuditSink::new(ah_extras::extras_store_root().join("publish-audit.jsonl"));
    let outcome = manage::publish_extra(
        PublishRequest {
            path: &path,
            registry_root: &registry_root,
            target,
            requester: &req.requester,
            org: &org,
            publisher: &publisher,
        },
        &audit,
    )
    .map_err(publish_error_to_server)?;

    Ok(Json(PublishExtraResponse {
        target: outcome.target.to_string(),
        version_identity: outcome.version_identity.to_string(),
        artifact_dir: outcome.artifact_dir.display().to_string(),
    }))
}

/// The site-pack path of `POST /api/v1/extras/publish` (see
/// [`publish_extra`]): the gates of `handlers/site_pack_approvals.rs` over the
/// server's database, with the caller as the requester.
async fn publish_site_pack_extension(
    state: &AppState,
    tenant: &TenantContext,
    requested_by: &str,
    repo_root: &std::path::Path,
    req: &PublishExtraRequest,
) -> ServerResult<PublishExtraResponse> {
    use super::site_pack_approvals::{SitePackChange, promote_site_packs, publish_site_packs};
    use ah_extras::site_pack_promotion::{CapturedSitePacks, OrgSitePackSet, RegistryPublisher};

    let captured = CapturedSitePacks::capture(std::path::Path::new(&req.path))
        .map_err(|error| ServerError::BadRequest(error.to_string()))?;
    let org_set = OrgSitePackSet::for_workspace(repo_root);
    let publisher = || {
        PublisherIdentity::load_or_create(&ah_extras::extras_store_root(), req.requester.clone())
            .map_err(|err| {
                ServerError::Internal(format!("failed to load publisher identity: {err}"))
            })
    };
    if req.org_internal {
        let change = promote_site_packs(
            state.db.as_ref(),
            tenant,
            &captured,
            &org_set,
            &publisher()?,
            requested_by,
        )
        .await?;
        return match change {
            SitePackChange::Done(promotion) => Ok(PublishExtraResponse {
                target: "org-internal".to_string(),
                version_identity: promotion.version_identity.to_string(),
                artifact_dir: promotion.artifact_dir.display().to_string(),
            }),
            SitePackChange::Refused(refusal) => Err(ServerError::Forbidden(refusal.to_string())),
        };
    }
    let root = req.marketplace.as_ref().map(std::path::PathBuf::from).ok_or_else(|| {
        ServerError::BadRequest(
            "outward publish requires `marketplace` (or set `orgInternal`)".to_string(),
        )
    })?;
    let target = RegistryPublisher::new(root, publisher()?);
    match publish_site_packs(
        state.db.as_ref(),
        tenant,
        &captured,
        &org_set,
        &target,
        requested_by,
    )
    .await?
    {
        SitePackChange::Done(publication) => Ok(PublishExtraResponse {
            target: "outward".to_string(),
            version_identity: publication.version_identity,
            artifact_dir: publication.location.unwrap_or_default(),
        }),
        SitePackChange::Refused(refusal) => Err(ServerError::Forbidden(refusal.to_string())),
    }
}

/// Map a publish failure to an HTTP error: an authorization denial becomes
/// `403 Forbidden`; every other failure is a `400 Bad Request`.
fn publish_error_to_server(err: anyhow::Error) -> ServerError {
    if err.downcast_ref::<manage::PublishError>().is_some() {
        ServerError::Forbidden(err.to_string())
    } else {
        ServerError::BadRequest(err.to_string())
    }
}

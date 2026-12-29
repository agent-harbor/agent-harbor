// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Extensions management REST endpoints (`/api/v1/extensions`) — the list/info/add/
//! remove/install/publish surface used by the CLI, GUI, and (later) the
//! Marketplace. See `specs/Extensions.md` §"REST surface".
//!
//! The handlers delegate to the SHARED service ([`ah_extensions::manage`]) that the
//! `ah extensions` CLI uses, so the REST surface and the CLI never diverge:
//! `add --from` / `install --from` reduce to the add-from-file primitive
//! ([`ah_extensions::load_extension`]), edits land in the `[extensions] default` set at the
//! chosen config scope, and the EX3 monotonic policy floor composes the
//! effective set. The Marketplace fetch (`install` without `from`) and `publish`
//! are honestly deferred to EX6.

use axum::extract::{Path, Query, State};
use axum::{Extension, Json};

use super::extension_install::require_org_admin;
use crate::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use crate::sdk_auth::SdkAuthContext;
use crate::state::AppState;
use ah_local_db::TenantContext;
use serde::Deserialize;

use crate::error::{ServerError, ServerResult};
use ah_extensions::audit::JsonlAuditSink;
use ah_extensions::manage::{self, ExtensionsScope, PublishRequest, PublishTarget, TrustPolicy};
use ah_extensions::market::PublishedExtension;
use ah_extensions::site_pack_promotion::CapturedSitePacks;
use ah_extensions::{OrgContext, PublisherIdentity, Registry};
use ah_rest_api_contract::{
    AddExtensionRequest, ExtensionCredentialInfo, ExtensionInfo, ExtensionMcpServerInfo,
    ExtensionsMutationResponse, MarketplaceBrowseResponse, MarketplaceExtensionSummary,
    PublishExtensionRequest, PublishExtensionResponse,
};
use config_core::paths::Paths;

/// Resolve the host's config file paths (the layers `ah` itself merges).
pub(crate) fn host_paths() -> Paths {
    config_core::paths::discover_paths(None)
}

/// Resolve the host's install-time trust policy from the merged
/// `[extensions.trust]` config (EX7). A load hiccup falls back to the engine
/// default (`warn` on unsigned, no signature requirement).
pub(crate) fn host_trust_policy(paths: &Paths) -> TrustPolicy {
    let json = config_core::load_all(paths, None)
        .map(|r| r.json)
        .unwrap_or(serde_json::Value::Null);
    let trust = json.get("extensions").and_then(|e| e.get("trust"));
    let unsigned = trust.and_then(|t| t.get("unsigned")).and_then(|v| v.as_str());
    let require_signature =
        trust.and_then(|t| t.get("require-signature")).and_then(|v| v.as_bool());
    TrustPolicy::from_tokens(unsigned, require_signature)
}

/// Map a scope token from the request into the typed [`ExtensionsScope`].
pub(crate) fn parse_scope(scope: Option<&str>) -> ServerResult<ExtensionsScope> {
    match scope {
        None => Ok(ExtensionsScope::User),
        Some(token) => {
            ExtensionsScope::parse(token).map_err(|err| ServerError::BadRequest(err.to_string()))
        }
    }
}

/// Convert the service's manifest summary into the REST contract type.
fn to_contract_info(info: manage::ExtensionInfoData) -> ExtensionInfo {
    ExtensionInfo {
        name: info.name,
        version: info.version,
        description: info.description,
        privileged: info.privileged,
        content_address: info.content_address,
        skills: info.skills,
        mcp_servers: info
            .mcp_servers
            .into_iter()
            .map(|m| ExtensionMcpServerInfo {
                name: m.name,
                transport: m.transport,
                url: m.url,
                command: m.command,
            })
            .collect(),
        credentials: info
            .credentials
            .into_iter()
            .map(|c| ExtensionCredentialInfo {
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

/// Convert one enumerated published Extension into the browse contract summary,
/// carrying the latest version's capability-audit surface (MCP hosts, credential
/// scopes, plugins) so a reviewer can inspect it before install.
fn to_marketplace_summary(published: PublishedExtension) -> MarketplaceExtensionSummary {
    let PublishedExtension {
        name,
        versions,
        latest_version,
        publisher_id,
        info,
    } = published;
    MarketplaceExtensionSummary {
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
            .map(|m| ExtensionMcpServerInfo {
                name: m.name,
                transport: m.transport,
                url: m.url,
                command: m.command,
            })
            .collect(),
        credentials: info
            .credentials
            .into_iter()
            .map(|c| ExtensionCredentialInfo {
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

/// Query parameters for `GET /api/v1/marketplace/extensions`.
#[derive(Debug, Default, Deserialize)]
pub struct MarketplaceBrowseQuery {
    /// The registry root to browse (an outward Marketplace mirror or a
    /// `.ah/org/extensions` directory). When omitted, the workspace's org-internal
    /// `.ah/org/extensions` set (relative to the server's working directory) is used.
    pub registry: Option<String>,
    /// An optional case-insensitive search term matched against each Extension's
    /// name and description.
    pub q: Option<String>,
}

/// Browse the Extensions PUBLISHED in a Marketplace registry — the registry-catalog
/// counterpart to `GET /api/v1/extensions` (which lists the local store). Enumerates
/// each published Extension with its versions, publisher id, and the latest
/// version's declared-capability audit surface (MCP hosts, credential scopes,
/// plugins) so the surface can be reviewed before install. Filters by `q`
/// (matched against name + description) when provided.
#[utoipa::path(
    get,
    path = "/api/v1/marketplace/extensions",
    params(
        ("registry" = Option<String>, Query, description = "Registry root to browse; defaults to the workspace .ah/org/extensions"),
        ("q" = Option<String>, Query, description = "Case-insensitive search over name + description")
    ),
    responses(
        (status = 200, description = "The published-Extension catalog", body = MarketplaceBrowseResponse),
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
            cwd.join(".ah/org/extensions")
        }
    };
    let registry = Registry::new(&root);
    let published = registry
        .list_published()
        .map_err(|err| ServerError::BadRequest(err.to_string()))?;

    let needle = query.q.as_deref().map(str::to_lowercase);
    let catalog = published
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

    Ok(Json(MarketplaceBrowseResponse::new(
        root.display().to_string(),
        catalog,
    )))
}

/// Show an installed Extension's parsed manifest.
#[utoipa::path(
    get,
    path = "/api/v1/extensions/{name}",
    params(("name" = String, Path, description = "The Extension name as stored in the local store")),
    responses(
        (status = 200, description = "The Extension manifest summary", body = ExtensionInfo),
        (status = 404, description = "Extension not installed")
    ),
    tag = "extras"
)]
pub async fn get_extra(Path(name): Path<String>) -> ServerResult<Json<ExtensionInfo>> {
    let info =
        manage::extension_info(&name).map_err(|err| ServerError::NotFound(err.to_string()))?;
    Ok(Json(to_contract_info(info)))
}

/// What [`require_org_admin`] refuses on [`add_extra`] and [`remove_extra`].
const ADD_OR_REMOVE: &str = "adding or removing an Extension over REST";

/// Add an Extension to the `[extensions] default` set at the chosen scope. `from`
/// add-from-files a local source into the store first (the primitive the
/// Marketplace install reduces to). Organization owner or operator only.
#[utoipa::path(
    post,
    path = "/api/v1/extensions",
    request_body = AddExtensionRequest,
    responses(
        (status = 200, description = "The Extension was added to the default set", body = ExtensionsMutationResponse),
        (status = 400, description = "Invalid request or add-from-file failure"),
        (status = 403, description = "The caller is not an organization owner or operator")
    ),
    tag = "extras"
)]
pub async fn add_extra(
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Json(req): Json<AddExtensionRequest>,
) -> ServerResult<Json<ExtensionsMutationResponse>> {
    require_org_admin(&principal, ADD_OR_REMOVE)?;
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
    Ok(Json(ExtensionsMutationResponse {
        scope: scope.as_str().to_string(),
        reference: req.name,
        default: outcome.default,
        floor_warning: outcome.floor_warning,
    }))
}

/// Query parameters for `DELETE /api/v1/extensions/{name}`.
#[derive(Debug, Default, Deserialize)]
pub struct RemoveExtensionQuery {
    /// The config scope to edit (`user` | `repo` | `repo-user`); default `user`.
    pub scope: Option<String>,
    /// Also delete the Extension's files from the local store.
    #[serde(default)]
    pub purge: bool,
}

/// Remove an Extension from the `[extensions] default` set at the chosen scope.
/// Organization owner or operator only.
#[utoipa::path(
    delete,
    path = "/api/v1/extensions/{name}",
    params(
        ("name" = String, Path, description = "The Extension name to remove"),
        ("scope" = Option<String>, Query, description = "Config scope: user (default), repo, repo-user"),
        ("purge" = Option<bool>, Query, description = "Also delete the Extension's files from the store")
    ),
    responses(
        (status = 200, description = "The Extension was removed from the default set", body = ExtensionsMutationResponse),
        (status = 400, description = "Invalid request"),
        (status = 403, description = "The caller is not an organization owner or operator")
    ),
    tag = "extras"
)]
pub async fn remove_extra(
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(name): Path<String>,
    Query(query): Query<RemoveExtensionQuery>,
) -> ServerResult<Json<ExtensionsMutationResponse>> {
    require_org_admin(&principal, ADD_OR_REMOVE)?;
    let paths = host_paths();
    let scope = parse_scope(query.scope.as_deref())?;
    let default = manage::remove_extra(&paths, &name, scope, query.purge)
        .map_err(|err| ServerError::BadRequest(err.to_string()))?;
    // An Extension install, update or removal in the server's store, which
    // every organization resolves: their practice-owned resources follow it
    // (Enabled-Practices EP5).
    state.practice_resources.request_all();
    Ok(Json(ExtensionsMutationResponse {
        scope: scope.as_str().to_string(),
        reference: name,
        default,
        floor_warning: None,
    }))
}

/// What [`require_org_admin`] refuses on [`publish_extra`].
const PUBLISH: &str = "publishing an Extension";

/// Publish an Extension: sign + version + content-address it and write the artifact
/// to a registry. Organization owner or operator only. An outward publish is
/// gated by the `publication.approve` grant as well (resolved from the
/// workspace `.ah/org/org.toml`); `orgInternal` publishes to
/// `.ah/org/extensions` without it. A denied publish is audit-logged and
/// returns `403`.
///
/// An Extension that declares site packs takes neither path: it is promoted
/// to `.ah/org/extensions` (`orgInternal`) or published to `marketplace` only
/// once a person approved each pack's exact version for it (`org.change`
/// for the organization's set; for the Marketplace, that promotion first and
/// then `publication.approve`; `specs/Extensions.md` § "Promotion and
/// publication"). Until then the call raises the approval requests, writes
/// nothing and returns `403` naming them (`SITE_PACK_UNAPPROVED`,
/// `SITE_PACK_UNREVIEWED`); calling again after the approval publishes.
#[utoipa::path(
    post,
    path = "/api/v1/extensions/publish",
    request_body = PublishExtensionRequest,
    responses(
        (status = 200, description = "The Extension was published", body = PublishExtensionResponse),
        (status = 400, description = "Invalid request or publish failure"),
        (status = 403, description = "Caller is not an organization owner or operator, requester lacks the publication.approve grant, or a site pack's exact version waits for a person's approval")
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
    Json(req): Json<PublishExtensionRequest>,
) -> ServerResult<Json<PublishExtensionResponse>> {
    let repo_root = std::env::current_dir()
        .map_err(|err| ServerError::Internal(format!("failed to resolve workspace root: {err}")))?;
    let path = std::path::PathBuf::from(&req.path);
    // An Extension that declares site packs is captured once: the role
    // decision below and the gates of the site-pack path work on these bytes,
    // and the write refuses any other bytes (`Registry::publish`).
    if let Ok(captured) = CapturedSitePacks::capture(&path) {
        // A person approves each pack there, and the request shows the packs,
        // not the rest of the Extension, so an Extension that carries anything
        // besides its site packs needs the owner or operator role as well.
        if !carries_only_site_packs(&captured) {
            require_org_admin(&tenant_principal, PUBLISH)?;
        }
        let caller = super::approvals::resolve_caller(
            &principal,
            &tenant_principal,
            sdk.as_ref().map(|sdk| &sdk.0),
        );
        return publish_site_pack_extension(
            &state, &tenant, &caller.id, &repo_root, &req, &captured,
        )
        .await
        .map(Json);
    }
    // Signing an Extension with the server's publisher identity and writing
    // it to a registry needs the organization owner or operator role, before
    // anything is loaded or written.
    require_org_admin(&tenant_principal, PUBLISH)?;
    let org = OrgContext::load(&repo_root)
        .map_err(|err| ServerError::Internal(format!("failed to load org context: {err}")))?;
    let publisher = PublisherIdentity::load_or_create(
        &ah_extensions::extensions_store_root(),
        req.requester.clone(),
    )
    .map_err(|err| ServerError::Internal(format!("failed to load publisher identity: {err}")))?;

    let (target, registry_root) = if req.org_internal {
        (
            PublishTarget::OrgInternal,
            repo_root.join(".ah/org/extensions"),
        )
    } else {
        let root = req.marketplace.as_ref().map(std::path::PathBuf::from).ok_or_else(|| {
            ServerError::BadRequest(
                "outward publish requires `marketplace` (or set `orgInternal`)".to_string(),
            )
        })?;
        (PublishTarget::Outward, root)
    };

    let audit =
        JsonlAuditSink::new(ah_extensions::extensions_store_root().join("publish-audit.jsonl"));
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

    Ok(Json(PublishExtensionResponse {
        target: outcome.target.to_string(),
        version_identity: outcome.version_identity.to_string(),
        artifact_dir: outcome.artifact_dir.display().to_string(),
    }))
}

/// The manifest keys an Extension may carry and still take the site-pack path
/// of [`publish_extra`] without the owner or operator role: its description
/// and its site packs.
const SITE_PACK_ONLY_KEYS: &[&str] = &[
    "name",
    "title",
    "version",
    "description",
    "readme",
    "site_packs",
];

/// Whether `captured` carries nothing but its site packs: its manifest has no
/// key outside [`SITE_PACK_ONLY_KEYS`], and every payload file is its readme
/// or a path one of its packs declares (a fixture directory covers the files
/// below it). Anything else (skills, hooks, tools, MCP servers, plugins, any
/// key a later manifest adds) counts as more; so does a manifest that does not
/// parse.
fn carries_only_site_packs(captured: &CapturedSitePacks) -> bool {
    let extension = captured.extension();
    let Ok(manifest) = extension.raw_manifest().parse::<toml::Table>() else {
        return false;
    };
    if manifest.keys().any(|key| !SITE_PACK_ONLY_KEYS.contains(&key.as_str())) {
        return false;
    }
    let readme = extension.manifest.readme.as_deref();
    let declared: Vec<&str> = extension
        .manifest
        .site_packs
        .iter()
        .flat_map(ah_extensions::site_pack::declared_paths)
        .collect();
    captured.files().keys().all(|file| {
        Some(file.as_str()) == readme
            || declared.iter().any(|path| {
                file == path || file.strip_prefix(path).is_some_and(|rest| rest.starts_with('/'))
            })
    })
}

/// The site-pack path of `POST /api/v1/extensions/publish` (see
/// [`publish_extra`]): the gates of `handlers/site_pack_approvals.rs` over the
/// server's database, with the caller as the requester.
async fn publish_site_pack_extension(
    state: &AppState,
    tenant: &TenantContext,
    requested_by: &str,
    repo_root: &std::path::Path,
    req: &PublishExtensionRequest,
    captured: &CapturedSitePacks,
) -> ServerResult<PublishExtensionResponse> {
    use super::site_pack_approvals::{SitePackChange, promote_site_packs, publish_site_packs};
    use ah_extensions::site_pack_promotion::{OrgSitePackSet, RegistryPublisher};

    let org_set = OrgSitePackSet::for_workspace(repo_root);
    let publisher = || {
        PublisherIdentity::load_or_create(
            &ah_extensions::extensions_store_root(),
            req.requester.clone(),
        )
        .map_err(|err| ServerError::Internal(format!("failed to load publisher identity: {err}")))
    };
    if req.org_internal {
        let change = promote_site_packs(
            state.db.as_ref(),
            tenant,
            captured,
            &org_set,
            &publisher()?,
            requested_by,
        )
        .await?;
        return match change {
            SitePackChange::Done(promotion) => Ok(PublishExtensionResponse {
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
        captured,
        &org_set,
        &target,
        requested_by,
    )
    .await?
    {
        SitePackChange::Done(publication) => Ok(PublishExtensionResponse {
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

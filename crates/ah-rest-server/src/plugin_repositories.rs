// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The core side of the plugin `repositories.read` capability (protocol 1.7,
//! milestone RSF-M3, and its 1.8 extension, RSF-M4;
//! `specs/Repository-State-Fetcher.md` § "Promotion monitor (plugin capability
//! `repositories.read`, RSF-M3)" and § "Promotion monitor, part two: prefixes,
//! comparisons and change notices (RSF-M4)", `specs/Plugin-Framework.md` §
//! Host Capabilities, "Repositories read").
//!
//! A plugin granted `repositories.read` names a repository by forge URL; its
//! host writes a `repositories/query` line on its stdout, tagged with the
//! tenant of the worker that asked, and the supervisor
//! ([`crate::plugin_host_supervisor`]) answers with one `repositories/result`
//! line on the host's stdin. This module decides and answers each query, as
//! [`crate::plugin_sessions`] does for `sessions.read`:
//!
//!   - a query from a **shared-tier** execution is refused (`shared-tier`);
//!   - a plugin that the host's `hello` for that tenant did not name with
//!     `capabilities.repositories: ["read"]` is refused (`not-granted`): the
//!     grant is the explicit manifest declaration, checked here as well as in
//!     the host, and nothing else implies it; a plugin the tenant has not
//!     enabled is absent from that tenant's `hello`, so it is refused too;
//!   - a malformed query is refused (`invalid`): no `requestId` or `plugin`,
//!     a URL longer than [`REPOSITORY_URL_MAX_BYTES`] or without a canonical
//!     form (`ah_git_remote_identity::canonicalize_remote`: a local path or
//!     `file://` URL names no forge repository), more than
//!     [`REPOSITORY_RELATIONS_MAX`] relations, or a relation of an unknown
//!     kind or without its two revisions;
//!   - otherwise the canonical form is answered from the registered fetcher's
//!     model of the tenant's organization ([`answer`]): `unavailable` when no
//!     fetcher runs here, `failed` when a read fails.
//!
//! **Tenant.** A plugin tenant is an organization, and the single-tenant
//! default tenant `t1` is tenant zero ([`crate::plugin_sessions::org_of_tenant`]).
//! The fetcher keys every read by organization (`RepositoryFetcher::state`,
//! `RepositoryFetcher::mirror_reader`), so another organization's model and
//! mirrors are never read for a query.
//!
//! **What is exposed.** For each remote of the canonical form: its state,
//! its last error with the user info of every URL in it removed, when a round
//! last succeeded, its default branch and tip, and its branches; and for each
//! relation asked, the counts of `MirrorReader::ahead_behind` or the answer of
//! `MirrorReader::contains`. A relation's revision reaches Git only as a
//! branch's tip read from the model or as a full commit id
//! ([`is_full_commit_id`]); anything else (an unknown branch, a revision
//! expression) answers unknown. No object content, diff or other Git command
//! is reachable, and nothing is fetched: the relations never fetch lazily.
//!
//! **Interest.** A granted plugin may also register interest in a repository
//! by forge URL (`repositories/register`, [`decide_register`], [`register`]),
//! but only in one its current, validated options for that tenant name in a
//! field marked `format: repository-url` ([`named_repositories`]; both
//! decided 2026-11-30 by the operator): the URL is registered with the
//! fetcher and the interest held under the consumer `plugin-<id>`, keyed by
//! the canonical form, so the repository joins the set and is fetched in the
//! next pass. At most [`REPOSITORY_INTERESTS_MAX`] per plugin per tenant (the
//! tenant's organization's live interests of that consumer are counted); the
//! next is refused as `limit`. [`reconcile_plugin_interests`] renews the
//! interests the options still name and releases the others, every
//! [`INTEREST_RENEWAL`] and after a configuration reload changes a plugin's
//! options.
//!
//! **Protocol 1.8.** A query may name a `branchPrefix` (only the branches
//! whose names start with it are listed). `repositories/compare`
//! ([`decide_compare`], [`answer_compare`]) compares a base revision with a
//! list of heads or with the branches of a prefix, per remote, through
//! `MirrorReader::compare`, with only model tips or full commit ids reaching
//! Git. And [`spawn_change_notices`] turns each `RepositoryEvent` of the
//! fetcher into one `repositories/changed` notice per plugin holding a live
//! interest in that canonical form for that tenant ([`change_notices`]),
//! handed to the running host, which writes it only to a generation whose
//! `hello` granted that plugin `repositories.read` for that tenant. Notices are
//! not durable.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, RwLock, Weak};

use ah_local_db::RemoteRecord;
use ah_plugin_protocol::messages::HelloParams;
use ah_plugin_protocol::plugin_options::{
    PluginOptionDecl, check_option_value, declared_options, repository_url_values,
};
use ah_plugin_protocol::repositories::{
    ChangedBranch, CompareHead, CompareRemote, RELATION_CONTAINS, REPOSITORIES_CHANGED_METHOD,
    REPOSITORIES_COMPARE_RESULT_METHOD, REPOSITORIES_ERROR_FAILED, REPOSITORIES_ERROR_INVALID,
    REPOSITORIES_ERROR_LIMIT, REPOSITORIES_ERROR_NOT_GRANTED, REPOSITORIES_ERROR_NOT_NAMED,
    REPOSITORIES_ERROR_SHARED_TIER, REPOSITORIES_ERROR_UNAVAILABLE,
    REPOSITORIES_REGISTER_RESULT_METHOD, REPOSITORIES_RESULT_METHOD, REPOSITORY_BRANCHES_MAX,
    REPOSITORY_INTERESTS_MAX, REPOSITORY_RELATIONS_MAX, REPOSITORY_URL_MAX_BYTES, RelationAnswer,
    RelationQuery, RepositoriesChangedParams, RepositoriesCompareParams,
    RepositoriesCompareResultParams, RepositoriesQueryParams, RepositoriesRegisterParams,
    RepositoriesRegisterResultParams, RepositoriesResultParams, RepositoryRemote,
    check_branch_prefix, is_full_commit_id,
};
use ah_repository_fetcher::{
    FetcherService, HeadComparison, MirrorReader, RemoteKey, RepositoryEvent, RepositoryFetcher,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tracing::{debug, warn};

use crate::plugin_frames::DEFAULT_TENANT;
use crate::plugin_sessions::{org_of_tenant, plugins_declaring, tenant_of_org};

/// How many `repositories/query` reads the supervisor runs at once for one
/// host generation; further queries wait for one to finish.
pub const MAX_CONCURRENT_REPOSITORY_READS: usize = 4;

/// The fetcher service registered by the server
/// ([`register_plugin_repositories_service`]), held weakly.
static SERVICE: RwLock<Option<Weak<FetcherService>>> = RwLock::new(None);

/// Register the fetcher service the supervisor answers `repositories/query`
/// from and registers plugins' interests with. Called by the server when it
/// starts its repository state fetcher (and by tests); a later call replaces
/// it. Held weakly, so registering it never keeps the fetcher alive past the
/// server's own teardown.
pub fn register_plugin_repositories_service(service: &Arc<FetcherService>) {
    *SERVICE.write().unwrap_or_else(|poisoned| poisoned.into_inner()) =
        Some(Arc::downgrade(service));
}

/// The registered fetcher service, if one is registered and still running.
pub fn current_plugin_repositories_service() -> Option<Arc<FetcherService>> {
    SERVICE
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .and_then(Weak::upgrade)
}

/// The registered service's fetcher, whose model answers the queries.
pub fn current_plugin_repositories_fetcher() -> Option<Arc<RepositoryFetcher>> {
    current_plugin_repositories_service().map(|service| Arc::clone(service.fetcher()))
}

/// The plugins granted `repositories.read` per tenant, as one host
/// generation's `hello` lines declared them. The supervisor's stdout pump
/// keeps one per child, so a reload (an enablement change) starts from the
/// new `hello`s.
#[derive(Debug, Default, Clone)]
pub struct RepositoriesGrants {
    granted: HashMap<String, BTreeSet<String>>,
    /// The option declarations of each `(tenant, plugin)` granted, as its
    /// manifest in that `hello` declared them (an invalid declaration
    /// declares none: the host refused it at install).
    declared: HashMap<(String, String), Vec<PluginOptionDecl>>,
}

impl RepositoriesGrants {
    /// Record a tenant's `hello`: exactly the plugins whose manifest declares
    /// `capabilities.repositories: ["read"]` are granted for it (a later
    /// `hello` for the same tenant replaces the earlier one).
    pub fn record_hello(&mut self, tenant: &str, hello: &HelloParams) {
        let granted = plugins_declaring(hello, |grants| grants.repositories_read);
        self.declared.retain(|(t, _), _| t != tenant);
        for manifest in hello.plugins.iter().filter(|m| granted.contains(&m.id)) {
            let options = manifest
                .extra
                .get("options")
                .map(|options| serde_json::json!({ "options": options }))
                .unwrap_or_default();
            let decls = declared_options(&manifest.id, &options).unwrap_or_default();
            self.declared.insert((tenant.to_string(), manifest.id.clone()), decls);
        }
        self.granted.insert(tenant.to_string(), granted);
    }

    /// The option declarations of a granted `(tenant, plugin)`.
    pub fn declared(&self, tenant: &str, plugin: &str) -> Vec<PluginOptionDecl> {
        self.declared
            .get(&(tenant.to_string(), plugin.to_string()))
            .cloned()
            .unwrap_or_default()
    }

    /// Whether `plugin` is granted `repositories.read` for `tenant`.
    pub fn allows(&self, tenant: &str, plugin: &str) -> bool {
        self.granted.get(tenant).is_some_and(|plugins| plugins.contains(plugin))
    }
}

/// What to do with one `repositories/query` line.
#[derive(Debug, Clone, PartialEq)]
pub enum RepositoriesDecision {
    /// Answer `query` about the repository of form `canonical` from `org`'s
    /// model.
    Read {
        tenant: String,
        org: String,
        canonical: String,
        query: RepositoriesQueryParams,
    },
    /// Answer at once with this refusal.
    Refuse {
        tenant: Option<String>,
        result: RepositoriesResultParams,
    },
    /// Nothing can be answered: the line names no request id to answer to.
    Drop,
}

/// The canonical form of the forge URL a plugin named, or why it names no
/// forge repository: longer than [`REPOSITORY_URL_MAX_BYTES`], or without a
/// canonical form (a local path or `file://` URL, or malformed).
fn canonical_of(plugin: &str, url: &str) -> Result<String, String> {
    if url.len() > REPOSITORY_URL_MAX_BYTES {
        return Err(format!(
            "plugin {plugin} named a repository URL longer than {REPOSITORY_URL_MAX_BYTES} bytes"
        ));
    }
    ah_git_remote_identity::canonicalize_remote(url).ok_or_else(|| {
        format!(
            "plugin {plugin} named a repository URL that is not a forge URL (a local path or \
             file:// URL, or malformed)"
        )
    })
}

/// The outcome of the checks every `repositories.read` request shares
/// ([`decide_request`]).
enum Decided<P> {
    /// Go ahead: `request` names the repository of form `canonical`, for
    /// `tenant` (organization `org`).
    Go {
        tenant: String,
        org: String,
        canonical: String,
        request: P,
    },
    /// Refuse with `code`, answering `request_id` of `plugin`.
    Refuse {
        tenant: Option<String>,
        request_id: String,
        plugin: String,
        code: &'static str,
        message: String,
    },
    /// Nothing can be answered: the line names no request id to answer to.
    Drop,
}

/// A request of the `repositories.read` capability as [`decide_request`]
/// checks it: its plugin, the URL it names, and its own shape.
trait CapabilityRequest: DeserializeOwned {
    /// The method, for messages.
    const METHOD: &'static str;
    /// What the plugin did, for the shared-tier refusal ("asked for
    /// repository state").
    const ACTION: &'static str;
    fn plugin(&self) -> &str;
    fn url(&self) -> &str;
    /// Why the request is malformed beyond its URL, if it is.
    fn check(&self) -> Result<(), String>;
}

impl CapabilityRequest for RepositoriesQueryParams {
    const METHOD: &'static str = "repositories/query";
    const ACTION: &'static str = "asked for repository state";
    fn plugin(&self) -> &str {
        &self.plugin
    }
    fn url(&self) -> &str {
        &self.url
    }
    fn check(&self) -> Result<(), String> {
        if self.relations.len() > REPOSITORY_RELATIONS_MAX {
            return Err(format!(
                "asked for {} relations; at most {REPOSITORY_RELATIONS_MAX} are answered per query",
                self.relations.len()
            ));
        }
        if let Some(why) = self.relations.iter().find_map(|r| r.revisions().err()) {
            return Err(format!("asked for a malformed relation: {why}"));
        }
        self.branch_prefix.as_deref().map_or(Ok(()), check_branch_prefix)
    }
}

impl CapabilityRequest for RepositoriesCompareParams {
    const METHOD: &'static str = "repositories/compare";
    const ACTION: &'static str = "asked for a comparison";
    fn plugin(&self) -> &str {
        &self.plugin
    }
    fn url(&self) -> &str {
        &self.url
    }
    fn check(&self) -> Result<(), String> {
        RepositoriesCompareParams::check(self)
    }
}

impl CapabilityRequest for RepositoriesRegisterParams {
    const METHOD: &'static str = "repositories/register";
    const ACTION: &'static str = "registered interest";
    fn plugin(&self) -> &str {
        &self.plugin
    }
    fn url(&self) -> &str {
        &self.url
    }
    fn check(&self) -> Result<(), String> {
        match interest_consumer(&self.plugin) {
            Some(_) => Ok(()),
            None => Err(format!(
                "plugin id {:?} cannot name a fetcher consumer",
                self.plugin
            )),
        }
    }
}

/// The checks every `repositories.read` request shares, in order: a request
/// id to answer (else dropped), not the shared tier (`shared-tier`), a
/// well-formed request naming its plugin and a forge URL (`invalid`), and the
/// grant in the tenant's `hello` (`not-granted`). Pure.
fn decide_request<P: CapabilityRequest>(
    scope: Option<&str>,
    tenant: Option<&str>,
    params: &Value,
    grants: &RepositoriesGrants,
) -> Decided<P> {
    let request_id = params.get("requestId").and_then(Value::as_str).filter(|s| !s.is_empty());
    let plugin = params.get("plugin").and_then(Value::as_str).unwrap_or("");
    let Some(request_id) = request_id else {
        warn!(
            plugin,
            method = P::METHOD,
            "plugin-host: a repositories.read request without a requestId; dropped"
        );
        return Decided::Drop;
    };
    let refuse = |code: &'static str, message: String| Decided::Refuse {
        tenant: tenant.map(str::to_string),
        request_id: request_id.to_string(),
        plugin: plugin.to_string(),
        code,
        message,
    };
    if scope == Some("shared") {
        return refuse(
            REPOSITORIES_ERROR_SHARED_TIER,
            format!(
                "plugin {plugin} {} from its shared-tier execution, which has no tenant whose \
                 repositories it could read",
                P::ACTION
            ),
        );
    }
    let request: P = match serde_json::from_value(params.clone()) {
        Ok(request) => request,
        Err(err) => {
            return refuse(
                REPOSITORIES_ERROR_INVALID,
                format!("plugin {plugin} sent a malformed {}: {err}", P::METHOD),
            );
        }
    };
    if request.plugin().is_empty() {
        return refuse(
            REPOSITORIES_ERROR_INVALID,
            format!("a {} must name its plugin", P::METHOD),
        );
    }
    if let Err(why) = request.check() {
        return refuse(
            REPOSITORIES_ERROR_INVALID,
            format!("plugin {plugin}: {why}"),
        );
    }
    let canonical = match canonical_of(plugin, request.url()) {
        Ok(canonical) => canonical,
        Err(why) => return refuse(REPOSITORIES_ERROR_INVALID, why),
    };
    let tenant = tenant.unwrap_or(DEFAULT_TENANT).to_string();
    if !grants.allows(&tenant, request.plugin()) {
        return refuse(
            REPOSITORIES_ERROR_NOT_GRANTED,
            format!(
                "plugin {plugin} was not granted repositories.read for tenant {tenant} (its \
                 manifest must declare \"repositories\": [\"read\"] and the plugin must be \
                 enabled for the tenant)"
            ),
        );
    }
    Decided::Go {
        org: org_of_tenant(&tenant).to_string(),
        tenant,
        canonical,
        request,
    }
}

/// Decide a `repositories/query` line from its routing tag (`scope`,
/// `tenant`) and params, against the grants the tenant's `hello` declared.
/// Pure: the read itself is [`answer`].
pub fn decide(
    scope: Option<&str>,
    tenant: Option<&str>,
    params: &Value,
    grants: &RepositoriesGrants,
) -> RepositoriesDecision {
    match decide_request::<RepositoriesQueryParams>(scope, tenant, params, grants) {
        Decided::Go {
            tenant,
            org,
            canonical,
            request,
        } => RepositoriesDecision::Read {
            tenant,
            org,
            canonical,
            query: request,
        },
        Decided::Refuse {
            tenant,
            request_id,
            plugin,
            code,
            message,
        } => RepositoriesDecision::Refuse {
            tenant,
            result: RepositoriesResultParams::refused(&request_id, &plugin, code, message),
        },
        Decided::Drop => RepositoriesDecision::Drop,
    }
}

/// Answer a decided query from `fetcher`'s model of organization `org`: the
/// remotes of form `canonical` (`RepositoryState::by_canonical`), each with
/// its branches and the query's relations; `fetched` false when none has been
/// fetched yet. `unavailable` without a fetcher; `failed` (the reason in the
/// server log only, as it may name internals) when a read fails.
pub async fn answer(
    fetcher: Option<Arc<RepositoryFetcher>>,
    org: &str,
    canonical: &str,
    query: &RepositoriesQueryParams,
) -> RepositoriesResultParams {
    let Some(fetcher) = fetcher else {
        return RepositoriesResultParams::refused(
            &query.request_id,
            &query.plugin,
            REPOSITORIES_ERROR_UNAVAILABLE,
            "no repository state fetcher runs on this server, so repository state is unavailable",
        );
    };
    match read(&fetcher, org, canonical, query).await {
        Ok(remotes) => RepositoriesResultParams::answered(query, canonical, remotes),
        Err(err) => {
            warn!(plugin = %query.plugin, org, canonical, error = %format!("{err:#}"), "plugin repositories read failed");
            RepositoriesResultParams::refused(
                &query.request_id,
                &query.plugin,
                REPOSITORIES_ERROR_FAILED,
                "reading the repository state failed",
            )
        }
    }
}

/// The remotes of `canonical` in `org`'s model, as the capability shows them.
async fn read(
    fetcher: &Arc<RepositoryFetcher>,
    org: &str,
    canonical: &str,
    query: &RepositoriesQueryParams,
) -> anyhow::Result<Vec<RepositoryRemote>> {
    let state = fetcher.state(org);
    let mut remotes = Vec::new();
    for record in state.by_canonical(canonical).await? {
        let branches = state.branches(&record.remote_id).await?;
        // Protocol 1.8: a prefix lists only the matching branches; the
        // relations still resolve against every branch of the model.
        let listed = match query.branch_prefix.as_deref() {
            Some(prefix) => with_prefix(&branches, prefix),
            None => branches.clone(),
        };
        let relations = if query.relations.is_empty() {
            Vec::new()
        } else if record.confirmed_at.is_none() {
            // Never fetched: there is no mirror to relate anything in.
            query.relations.iter().map(RelationAnswer::unknown).collect()
        } else {
            let (fetcher, org, remote_id) = (
                Arc::clone(fetcher),
                org.to_string(),
                record.remote_id.clone(),
            );
            let (relations, tips) = (query.relations.clone(), branches.clone());
            tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<RelationAnswer>> {
                let reader = fetcher.mirror_reader(&org, &remote_id)?;
                relations.iter().map(|relation| relate(&reader, &tips, relation)).collect()
            })
            .await
            .map_err(|error| anyhow::anyhow!("git worker failed: {error}"))??
        };
        remotes.push(remote_of(&record, listed, relations));
    }
    Ok(remotes)
}

/// The branches whose names start with `prefix` (byte-wise, as Git compares
/// ref names), in name order.
fn with_prefix(branches: &BTreeMap<String, String>, prefix: &str) -> BTreeMap<String, String> {
    branches
        .range(prefix.to_string()..)
        .take_while(|(name, _)| name.starts_with(prefix))
        .map(|(name, tip)| (name.clone(), tip.clone()))
        .collect()
}

/// The commit a relation's revision names in a remote: a branch's tip from
/// the model, else the revision itself when it is a full commit id
/// (lowercased), else nothing (unknown).
fn resolve(tips: &BTreeMap<String, String>, revision: &str) -> Option<String> {
    tips.get(revision)
        .cloned()
        .or_else(|| is_full_commit_id(revision).then(|| revision.to_ascii_lowercase()))
}

/// Answer one relation in a remote's mirror (blocking: runs Git).
fn relate(
    reader: &MirrorReader,
    tips: &BTreeMap<String, String>,
    relation: &RelationQuery,
) -> anyhow::Result<RelationAnswer> {
    // `decide` refused a relation without its two revisions.
    let (first, second) = relation.revisions().map_err(anyhow::Error::msg)?;
    let (Some(first), Some(second)) = (resolve(tips, first), resolve(tips, second)) else {
        return Ok(RelationAnswer::unknown(relation));
    };
    Ok(if relation.kind == RELATION_CONTAINS {
        match reader.contains(&first, &second)? {
            Some(contains) => RelationAnswer::contains(relation, contains),
            None => RelationAnswer::unknown(relation),
        }
    } else {
        match reader.ahead_behind(&first, &second)? {
            Some((ahead, behind)) => RelationAnswer::ahead_behind(relation, ahead, behind),
            None => RelationAnswer::unknown(relation),
        }
    })
}

/// A remote as `repositories.read` shows it: the model's facts, the error
/// with the user info of every URL in it removed, at most
/// [`REPOSITORY_BRANCHES_MAX`] branches by name. Never its URLs, mirror kind
/// or anything of the mirror.
pub fn remote_of(
    record: &RemoteRecord,
    branches: BTreeMap<String, String>,
    relations: Vec<RelationAnswer>,
) -> RepositoryRemote {
    let branches_truncated = branches.len() > REPOSITORY_BRANCHES_MAX;
    RepositoryRemote {
        state: record.state.as_str().to_string(),
        error: record
            .last_error
            .as_deref()
            .map(ah_git_remote_identity::redact_user_info_in_text),
        default_branch: record.default_branch.clone(),
        default_tip: record.default_tip.clone(),
        confirmed_at: record.confirmed_at.clone(),
        branches: branches.into_iter().take(REPOSITORY_BRANCHES_MAX).collect(),
        branches_truncated,
        relations,
        extra: serde_json::Map::new(),
    }
}

/// One Core→Host line of the capability, tagged with `tenant` like every
/// routed line.
fn line(method: &str, tenant: Option<&str>, params: &impl Serialize) -> String {
    serde_json::json!({
        "method": method,
        "tenant": tenant,
        "params": params,
    })
    .to_string()
}

/// The `repositories/result` line written to the host's stdin, tagged with
/// the tenant the query came from like every routed line.
pub fn result_line(tenant: Option<&str>, result: &RepositoriesResultParams) -> String {
    line(REPOSITORIES_RESULT_METHOD, tenant, result)
}

// ---------------------------------------------------------------------------
// Interest registration by forge URL (decided 2026-11-30 by the operator: the
// option fields marked `format: repository-url`, and the cap per tenant).
// ---------------------------------------------------------------------------

/// How long a plugin's interest lives unless renewed; renewal
/// ([`reconcile_plugin_interests`]) runs every [`INTEREST_RENEWAL`], well
/// within it, so an interest the options still name never lapses while the
/// server runs, and one left behind by a stopped server lapses within this.
pub const INTEREST_TTL: std::time::Duration = std::time::Duration::from_secs(60 * 60);
/// How often the server renews the interests the options still name and
/// releases the others ([`spawn_interest_renewal`]).
pub const INTEREST_RENEWAL: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// The fetcher consumer a plugin's interests are held under: `plugin-<id>`.
/// `None` when the id cannot make a consumer name (1 to 64 lowercase letters,
/// digits, `-` and `_`, the fetcher's rule).
pub fn interest_consumer(plugin: &str) -> Option<String> {
    let consumer = format!("plugin-{plugin}");
    let valid = consumer.len() <= 64
        && consumer
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    valid.then_some(consumer)
}

/// The canonical forms of the repositories a plugin's options name: for each
/// declared option, its configured value when [`check_option_value`] accepts
/// it (else its default, as the host resolves it), and in it the strings the
/// declaration marks `format: repository-url` ([`repository_url_values`])
/// that have a canonical form.
pub fn named_repositories(
    decls: &[PluginOptionDecl],
    options: Option<&serde_json::Map<String, Value>>,
) -> BTreeSet<String> {
    let mut named = BTreeSet::new();
    for decl in decls {
        let configured = options
            .and_then(|options| options.get(&decl.key))
            .and_then(|value| check_option_value(decl, value).ok());
        let Some(value) = configured.or_else(|| decl.default.clone()) else {
            continue;
        };
        named.extend(
            repository_url_values(decl, &value)
                .iter()
                .filter_map(|url| ah_git_remote_identity::canonicalize_remote(url)),
        );
    }
    named
}

/// What to do with one `repositories/register` line.
#[derive(Debug, Clone, PartialEq)]
pub enum RegisterDecision {
    /// Register `request`'s repository (form `canonical`) for `tenant`
    /// (organization `org`), checking it against the plugin's options,
    /// declared as `decls`.
    Register {
        tenant: String,
        org: String,
        canonical: String,
        request: RepositoriesRegisterParams,
        decls: Vec<PluginOptionDecl>,
    },
    /// Answer at once with this refusal.
    Refuse {
        tenant: Option<String>,
        result: RepositoriesRegisterResultParams,
    },
    /// Nothing can be answered: the line names no request id to answer to.
    Drop,
}

/// Decide a `repositories/register` line as [`decide`] decides a query: the
/// shared tier, a malformed request or URL (or a plugin id that cannot name a
/// fetcher consumer) and a missing grant are refused here; the options and
/// the cap are checked by [`register`].
pub fn decide_register(
    scope: Option<&str>,
    tenant: Option<&str>,
    params: &Value,
    grants: &RepositoriesGrants,
) -> RegisterDecision {
    match decide_request::<RepositoriesRegisterParams>(scope, tenant, params, grants) {
        Decided::Go {
            tenant,
            org,
            canonical,
            request,
        } => RegisterDecision::Register {
            decls: grants.declared(&tenant, &request.plugin),
            tenant,
            org,
            canonical,
            request,
        },
        Decided::Refuse {
            tenant,
            request_id,
            plugin,
            code,
            message,
        } => RegisterDecision::Refuse {
            tenant,
            result: RepositoriesRegisterResultParams::refused(&request_id, &plugin, code, message),
        },
        Decided::Drop => RegisterDecision::Drop,
    }
}

/// One plugin's interests for one tenant, as this server registered them:
/// what renewal and release work from.
#[derive(Debug, Clone)]
struct PluginInterests {
    org: String,
    decls: Vec<PluginOptionDecl>,
    /// Canonical form → remote id.
    remotes: BTreeMap<String, String>,
}

/// Every `(tenant, plugin)`'s interests. A `tokio` mutex, held across the
/// count and the registration, so two registrations cannot both pass the
/// cap. Not durable: after a restart the interests stored by the previous
/// run lapse within [`INTEREST_TTL`] unless the plugin registers them again.
static INTERESTS: std::sync::LazyLock<
    tokio::sync::Mutex<BTreeMap<(String, String), PluginInterests>>,
> = std::sync::LazyLock::new(|| tokio::sync::Mutex::new(BTreeMap::new()));

/// Register a decided interest: only when the plugin's current options for
/// the tenant ([`crate::plugin_tenancy::host_file_options`], validated
/// against `decls`) name the repository (`not-named` otherwise), and only
/// while the plugin holds fewer than [`REPOSITORY_INTERESTS_MAX`] live
/// interests in the tenant's organization (`limit`; renewing one it holds
/// is not a new one). Then `register_url`, and
/// `FetcherService::register_interest` under `plugin-<id>`, keyed by the
/// canonical form, for [`INTEREST_TTL`]: the repository joins the set at
/// once, active, and is fetched in the next pass.
pub async fn register(
    service: Option<Arc<FetcherService>>,
    tenant: &str,
    org: &str,
    canonical: &str,
    request: &RepositoriesRegisterParams,
    decls: &[PluginOptionDecl],
) -> RepositoriesRegisterResultParams {
    let refuse = |code: &str, message: String| {
        RepositoriesRegisterResultParams::refused(
            &request.request_id,
            &request.plugin,
            code,
            message,
        )
    };
    let plugin = request.plugin.as_str();
    let Some(service) = service else {
        return refuse(
            REPOSITORIES_ERROR_UNAVAILABLE,
            "no repository state fetcher runs on this server".to_string(),
        );
    };
    let options = crate::plugin_tenancy::host_file_options(tenant, plugin);
    if !named_repositories(decls, options.as_ref()).contains(canonical) {
        return refuse(
            REPOSITORIES_ERROR_NOT_NAMED,
            format!(
                "plugin {plugin} may register interest only in a repository its options for \
                 tenant {tenant} name in a field marked format: repository-url, and they do not \
                 name {canonical}"
            ),
        );
    }
    let Some(consumer) = interest_consumer(plugin) else {
        return refuse(
            REPOSITORIES_ERROR_INVALID,
            format!("plugin id {plugin:?} cannot name a fetcher consumer"),
        );
    };
    let remote_id = RemoteKey::Canonical(canonical.to_string()).remote_id();
    let mut interests = INTERESTS.lock().await;
    let outcome: anyhow::Result<Option<RepositoriesRegisterResultParams>> = async {
        let held = service.fetcher().live_interests_of(org, &consumer).await?;
        let others = held.iter().filter(|i| i.remote_id != remote_id).count();
        if others >= REPOSITORY_INTERESTS_MAX {
            return Ok(Some(refuse(
                REPOSITORIES_ERROR_LIMIT,
                format!(
                    "plugin {plugin} already holds interest in {REPOSITORY_INTERESTS_MAX} \
                     repositories for tenant {tenant}, the most a plugin may hold per tenant"
                ),
            )));
        }
        service
            .fetcher()
            .register_url(
                org,
                RemoteKey::Canonical(canonical.to_string()),
                &request.url,
            )
            .await?;
        service
            .register_interest(org, &remote_id, &consumer, canonical, INTEREST_TTL)
            .await?;
        Ok(None)
    }
    .await;
    match outcome {
        Ok(Some(refusal)) => refusal,
        Ok(None) => {
            let entry =
                interests.entry((tenant.to_string(), plugin.to_string())).or_insert_with(|| {
                    PluginInterests {
                        org: org.to_string(),
                        decls: Vec::new(),
                        remotes: BTreeMap::new(),
                    }
                });
            entry.decls = decls.to_vec();
            entry.remotes.insert(canonical.to_string(), remote_id);
            RepositoriesRegisterResultParams::registered(request, canonical)
        }
        Err(err) => {
            warn!(plugin, org, canonical, error = %format!("{err:#}"), "plugin interest registration failed");
            refuse(
                REPOSITORIES_ERROR_FAILED,
                "registering the interest failed".to_string(),
            )
        }
    }
}

/// What one [`reconcile_plugin_interests`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct InterestsReconciled {
    /// Interests renewed: the options still name the repository.
    pub renewed: usize,
    /// Interests released: the options stopped naming it (or the plugin's
    /// options are gone).
    pub released: usize,
}

/// Renew every plugin interest whose repository the plugin's current options
/// for that tenant still name, and release the others. Run every
/// [`INTEREST_RENEWAL`] ([`spawn_interest_renewal`]) and after a
/// configuration reload changes a plugin's options
/// (`crate::plugin_tenancy::reload_plugin_options`). A failed renewal or
/// release is logged and retried at the next run.
pub async fn reconcile_plugin_interests() -> InterestsReconciled {
    let mut done = InterestsReconciled::default();
    let Some(service) = current_plugin_repositories_service() else {
        return done;
    };
    let mut interests = INTERESTS.lock().await;
    for ((tenant, plugin), held) in interests.iter_mut() {
        let Some(consumer) = interest_consumer(plugin) else {
            continue;
        };
        let options = crate::plugin_tenancy::host_file_options(tenant, plugin);
        let named = named_repositories(&held.decls, options.as_ref());
        let mut released = Vec::new();
        for (canonical, remote_id) in &held.remotes {
            let outcome = if named.contains(canonical) {
                service
                    .register_interest(&held.org, remote_id, &consumer, canonical, INTEREST_TTL)
                    .await
                    .map(|_| false)
            } else {
                service
                    .release_interest(&held.org, remote_id, &consumer, canonical)
                    .await
                    .map(|_| true)
            };
            match outcome {
                Ok(false) => done.renewed += 1,
                Ok(true) => {
                    done.released += 1;
                    released.push(canonical.clone());
                }
                Err(err) => {
                    warn!(%plugin, %tenant, %canonical, error = %format!("{err:#}"), "plugin interest renewal failed");
                }
            }
        }
        for canonical in released {
            held.remotes.remove(&canonical);
        }
    }
    interests.retain(|_, held| !held.remotes.is_empty());
    done
}

/// Renew and release plugin interests every [`INTEREST_RENEWAL`] while the
/// server runs (started beside the fetcher, `crate::server`).
pub fn spawn_interest_renewal() -> tokio::task::JoinHandle<()> {
    tokio::spawn(async {
        let mut tick = tokio::time::interval(INTEREST_RENEWAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await;
        loop {
            tick.tick().await;
            reconcile_plugin_interests().await;
        }
    })
}

/// The `repositories/register-result` line written to the host's stdin,
/// tagged with the tenant the request came from.
pub fn register_result_line(
    tenant: Option<&str>,
    result: &RepositoriesRegisterResultParams,
) -> String {
    line(REPOSITORIES_REGISTER_RESULT_METHOD, tenant, result)
}

// ---------------------------------------------------------------------------
// Protocol 1.8 (RSF-M4): comparisons.
// ---------------------------------------------------------------------------

/// What to do with one `repositories/compare` line.
#[derive(Debug, Clone, PartialEq)]
pub enum CompareDecision {
    /// Answer `request` about the repository of form `canonical` from
    /// `org`'s model.
    Compare {
        tenant: String,
        org: String,
        canonical: String,
        request: RepositoriesCompareParams,
    },
    /// Answer at once with this refusal.
    Refuse {
        tenant: Option<String>,
        result: RepositoriesCompareResultParams,
    },
    /// Nothing can be answered: the line names no request id to answer to.
    Drop,
}

/// Decide a `repositories/compare` line as [`decide`] decides a query; a
/// comparison with both or neither of `heads` and `branchPrefix`, more than
/// 64 heads or a prefix over 255 bytes is `invalid`.
pub fn decide_compare(
    scope: Option<&str>,
    tenant: Option<&str>,
    params: &Value,
    grants: &RepositoriesGrants,
) -> CompareDecision {
    match decide_request::<RepositoriesCompareParams>(scope, tenant, params, grants) {
        Decided::Go {
            tenant,
            org,
            canonical,
            request,
        } => CompareDecision::Compare {
            tenant,
            org,
            canonical,
            request,
        },
        Decided::Refuse {
            tenant,
            request_id,
            plugin,
            code,
            message,
        } => CompareDecision::Refuse {
            tenant,
            result: RepositoriesCompareResultParams::refused(&request_id, &plugin, code, message),
        },
        Decided::Drop => CompareDecision::Drop,
    }
}

/// Answer a decided comparison from `fetcher`'s model of organization `org`:
/// for each remote of form `canonical`, the base resolved as a relation's
/// revision is, and each head (the listed ones in order, or the branches of
/// the prefix by name, at most [`REPOSITORY_BRANCHES_MAX`]) compared with it
/// through `MirrorReader::compare`. `unavailable` without a fetcher; `failed`
/// (the reason in the server log only) when a read fails.
pub async fn answer_compare(
    fetcher: Option<Arc<RepositoryFetcher>>,
    org: &str,
    canonical: &str,
    request: &RepositoriesCompareParams,
) -> RepositoriesCompareResultParams {
    let Some(fetcher) = fetcher else {
        return RepositoriesCompareResultParams::refused(
            &request.request_id,
            &request.plugin,
            REPOSITORIES_ERROR_UNAVAILABLE,
            "no repository state fetcher runs on this server, so repository state is unavailable",
        );
    };
    match compare(&fetcher, org, canonical, request).await {
        Ok((fetched, remotes)) => {
            RepositoriesCompareResultParams::answered(request, canonical, fetched, remotes)
        }
        Err(err) => {
            warn!(plugin = %request.plugin, org, canonical, error = %format!("{err:#}"), "plugin repositories comparison failed");
            RepositoriesCompareResultParams::refused(
                &request.request_id,
                &request.plugin,
                REPOSITORIES_ERROR_FAILED,
                "comparing in the repository failed",
            )
        }
    }
}

/// The remotes of `canonical` in `org`'s model, compared; and whether any
/// of them has been fetched.
async fn compare(
    fetcher: &Arc<RepositoryFetcher>,
    org: &str,
    canonical: &str,
    request: &RepositoriesCompareParams,
) -> anyhow::Result<(bool, Vec<CompareRemote>)> {
    let state = fetcher.state(org);
    let mut fetched = false;
    let mut remotes = Vec::new();
    for record in state.by_canonical(canonical).await? {
        fetched |= record.confirmed_at.is_some();
        let tips = state.branches(&record.remote_id).await?;
        let (heads, truncated): (Vec<String>, bool) = match (&request.heads, &request.branch_prefix)
        {
            (Some(heads), _) => (heads.clone(), false),
            (None, Some(prefix)) => {
                let matching = with_prefix(&tips, prefix);
                let truncated = matching.len() > REPOSITORY_BRANCHES_MAX;
                (
                    matching.into_keys().take(REPOSITORY_BRANCHES_MAX).collect(),
                    truncated,
                )
            }
            // `decide_compare` refused a comparison naming neither.
            (None, None) => (Vec::new(), false),
        };
        let base_tip = resolve(&tips, &request.base);
        let resolved: Vec<Option<String>> = heads.iter().map(|head| resolve(&tips, head)).collect();
        let answers = match &base_tip {
            // Never fetched (no mirror to compare in), or a base the model
            // does not name: every head is unknown, and Git is not run.
            Some(base) if record.confirmed_at.is_some() => {
                let (fetcher, org, remote_id) = (
                    Arc::clone(fetcher),
                    org.to_string(),
                    record.remote_id.clone(),
                );
                let (base, resolved) = (base.clone(), resolved.clone());
                tokio::task::spawn_blocking(
                    move || -> anyhow::Result<Vec<Option<HeadComparison>>> {
                        let reader = fetcher.mirror_reader(&org, &remote_id)?;
                        // Only model tips and full commit ids reach Git; the
                        // answers come back in the order of `known`, so each
                        // resolved head takes the next one.
                        let known: Vec<&str> =
                            resolved.iter().flatten().map(String::as_str).collect();
                        let mut compared = reader.compare(&base, &known)?.into_iter();
                        Ok(resolved
                            .iter()
                            .map(|tip| tip.as_ref().and_then(|_| compared.next().flatten()))
                            .collect())
                    },
                )
                .await
                .map_err(|error| anyhow::anyhow!("git worker failed: {error}"))??
            }
            _ => vec![None; heads.len()],
        };
        remotes.push(CompareRemote {
            base_tip,
            heads: heads
                .into_iter()
                .zip(answers)
                .map(|(head, answer)| match answer {
                    Some(c) => CompareHead::known(head, c.ahead, c.behind, c.committed_at),
                    None => CompareHead::unknown(head),
                })
                .collect(),
            truncated,
            extra: serde_json::Map::new(),
        });
    }
    Ok((fetched, remotes))
}

/// The `repositories/compare-result` line written to the host's stdin,
/// tagged with the tenant the request came from.
pub fn compare_result_line(
    tenant: Option<&str>,
    result: &RepositoriesCompareResultParams,
) -> String {
    line(REPOSITORIES_COMPARE_RESULT_METHOD, tenant, result)
}

// ---------------------------------------------------------------------------
// Protocol 1.8 (RSF-M4): change notices.
// ---------------------------------------------------------------------------

/// The plugins whose interests are held under a consumer name: the consumer
/// `plugin-<id>` is plugin `<id>`.
fn plugin_of_consumer(consumer: &str) -> Option<&str> {
    consumer.strip_prefix("plugin-").filter(|id| !id.is_empty())
}

/// The notice params of `event` for `plugin`, of a remote of form
/// `canonical` whose model is at `generation` (a state change carries no
/// generation of its own).
pub fn changed_params(
    event: &RepositoryEvent,
    plugin: &str,
    canonical: &str,
    generation: i64,
) -> RepositoriesChangedParams {
    let mut params = RepositoriesChangedParams {
        plugin: plugin.to_string(),
        canonical: canonical.to_string(),
        generation,
        branches: Vec::new(),
        default_changed: false,
        state: None,
        extra: serde_json::Map::new(),
    };
    match event {
        RepositoryEvent::RemoteChanged(changed) => {
            params.generation = changed.generation;
            let mut branches: Vec<ChangedBranch> = changed
                .branches
                .iter()
                .map(|change| ChangedBranch {
                    name: change.branch.clone(),
                    old: change.old.clone(),
                    new: change.new.clone(),
                    extra: serde_json::Map::new(),
                })
                .collect();
            branches.sort_by(|a, b| a.name.cmp(&b.name));
            params.branches = branches;
            params.default_changed = changed.default_branch.old != changed.default_branch.new
                || changed.default_tip.old != changed.default_tip.new;
        }
        RepositoryEvent::RemoteStatusChanged(changed) => {
            params.state = Some(changed.new.as_str().to_string());
        }
    }
    params
}

/// The notices one fetcher event makes: one per plugin holding a live
/// interest (consumer `plugin-<id>`) in the changed remote's canonical form
/// in that organization, each for the tenant of that organization. None for
/// a remote without a canonical form (a local path) or that no plugin is
/// interested in.
pub async fn change_notices(
    fetcher: &RepositoryFetcher,
    event: &RepositoryEvent,
) -> anyhow::Result<Vec<(String, RepositoriesChangedParams)>> {
    let (org, remote_id) = match event {
        RepositoryEvent::RemoteChanged(changed) => (&changed.org_id, &changed.remote_id),
        RepositoryEvent::RemoteStatusChanged(changed) => (&changed.org_id, &changed.remote_id),
    };
    let interests = fetcher.live_interests_in(org).await?;
    let interested =
        || interests.iter().filter_map(|i| plugin_of_consumer(&i.consumer).map(|p| (p, i)));
    if interested().next().is_none() {
        return Ok(Vec::new());
    }
    let Some(record) = fetcher.state(org).remote(remote_id).await? else {
        return Ok(Vec::new());
    };
    let Some(canonical) = record.canonical_remote.as_deref() else {
        return Ok(Vec::new());
    };
    let plugins: BTreeSet<&str> = interested()
        .filter(|(_, interest)| interest.interest_key == canonical)
        .map(|(plugin, _)| plugin)
        .collect();
    let tenant = tenant_of_org(org);
    Ok(plugins
        .into_iter()
        .map(|plugin| {
            (
                tenant.to_string(),
                changed_params(event, plugin, canonical, record.generation),
            )
        })
        .collect())
}

/// The `repositories/changed` line written to the host's stdin, tagged with
/// the tenant whose model changed.
pub fn changed_line(tenant: &str, params: &RepositoriesChangedParams) -> String {
    line(REPOSITORIES_CHANGED_METHOD, Some(tenant), params)
}

/// Forward the fetcher's change events as `repositories/changed` notices to
/// the running plugin host (the one registered with
/// `crate::plugin_host_supervisor::register_host_supervisor`), while the
/// task runs. Subscribes before returning, so no event after this call is
/// missed; an event the subscription lagged past, or with no host running,
/// is not delivered (notices are not durable). Started beside the fetcher
/// (`crate::server`).
pub fn spawn_change_notices(fetcher: &Arc<RepositoryFetcher>) -> tokio::task::JoinHandle<()> {
    let mut events = fetcher.subscribe();
    let fetcher = Arc::clone(fetcher);
    tokio::spawn(async move {
        loop {
            let event = match events.recv().await {
                Ok(event) => event,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => {
                    debug!(
                        missed,
                        "plugin repository notices lagged; those are not delivered"
                    );
                    continue;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            };
            let notices = match change_notices(&fetcher, &event).await {
                Ok(notices) => notices,
                Err(err) => {
                    warn!(error = %format!("{err:#}"), "plugin repository notices: reading the interests failed");
                    continue;
                }
            };
            if notices.is_empty() {
                continue;
            }
            let Some(host) = crate::plugin_host_supervisor::current_supervisor() else {
                continue;
            };
            for (tenant, params) in &notices {
                host.send_repositories_changed(tenant, params);
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::{MirrorKind, RemoteState, RemoteTier};
    use serde_json::json;

    fn hello(plugins: Value) -> HelloParams {
        serde_json::from_value(json!({ "protocol": "1.7", "plugins": plugins })).unwrap()
    }

    fn grants() -> RepositoriesGrants {
        let mut g = RepositoriesGrants::default();
        g.record_hello(
            "org-a",
            &hello(json!([
                { "id": "reader", "version": "1", "capabilities": { "repositories": ["read"] } },
                { "id": "sessions-only", "version": "1", "capabilities": { "sessions": ["read"] } },
            ])),
        );
        g
    }

    fn query(plugin: &str, url: &str) -> Value {
        json!({ "requestId": "r1", "plugin": plugin, "url": url })
    }

    fn refusal_code(d: &RepositoriesDecision) -> Option<&str> {
        match d {
            RepositoriesDecision::Refuse { result, .. } => {
                result.error.as_ref().map(|e| e.code.as_str())
            }
            _ => None,
        }
    }

    #[test]
    fn a_granted_query_reads_the_canonical_form_of_its_tenants_org() {
        let d = decide(
            Some("tenant"),
            Some("org-a"),
            &query("reader", "git@GitHub.com:Org/Repo.git"),
            &grants(),
        );
        match d {
            RepositoriesDecision::Read {
                tenant,
                org,
                canonical,
                ..
            } => {
                assert_eq!((tenant.as_str(), org.as_str()), ("org-a", "org-a"));
                assert_eq!(canonical, "github.com/org/repo");
            }
            other => panic!("expected a read, got {other:?}"),
        }
    }

    #[test]
    fn refusals_name_their_code() {
        let g = grants();
        let decide_a = |params: Value| decide(Some("tenant"), Some("org-a"), &params, &g);
        let url = "https://github.com/o/r";
        assert_eq!(
            refusal_code(&decide_a(query("sessions-only", url))),
            Some(REPOSITORIES_ERROR_NOT_GRANTED),
            "sessions.read does not imply repositories.read"
        );
        assert_eq!(
            refusal_code(&decide(
                Some("tenant"),
                Some("org-b"),
                &query("reader", url),
                &g
            )),
            Some(REPOSITORIES_ERROR_NOT_GRANTED),
            "granted for org A only"
        );
        assert_eq!(
            refusal_code(&decide(Some("shared"), None, &query("reader", url), &g)),
            Some(REPOSITORIES_ERROR_SHARED_TIER)
        );
        for bad in [
            query("reader", "/srv/git/repo.git"),
            query("reader", "file:///srv/git/repo.git"),
            query(
                "reader",
                &format!("https://github.com/o/{}", "r".repeat(2048)),
            ),
            json!({ "requestId": "r1", "plugin": "reader" }),
            json!({ "requestId": "r1", "plugin": "", "url": url }),
            json!({ "requestId": "r1", "plugin": "reader", "url": url,
                    "relations": [{ "kind": "contains", "tip": "main" }] }),
            json!({ "requestId": "r1", "plugin": "reader", "url": url,
                    "relations": [{ "kind": "diff", "a": "main", "b": "dev" }] }),
            json!({ "requestId": "r1", "plugin": "reader", "url": url,
                    "relations": vec![json!({ "kind": "contains", "tip": "a", "commit": "b" }); 65] }),
        ] {
            assert_eq!(
                refusal_code(&decide_a(bad.clone())),
                Some(REPOSITORIES_ERROR_INVALID),
                "{bad}"
            );
        }
        assert_eq!(
            decide_a(json!({ "plugin": "reader", "url": url })),
            RepositoriesDecision::Drop
        );
    }

    #[test]
    fn a_later_hello_replaces_the_tenants_grants() {
        let mut g = grants();
        g.record_hello("org-a", &hello(json!([{ "id": "other", "version": "1" }])));
        assert!(!g.allows("org-a", "reader"));
    }

    #[test]
    fn only_a_branch_of_the_model_or_a_full_commit_id_is_resolved() {
        let tips = BTreeMap::from([("main".to_string(), "c".repeat(40))]);
        assert_eq!(resolve(&tips, "main"), Some("c".repeat(40)));
        assert_eq!(resolve(&tips, &"AB".repeat(20)), Some("ab".repeat(20)));
        for unknown in ["dev", "main~1", "HEAD", "--all", "abc123"] {
            assert_eq!(resolve(&tips, unknown), None, "{unknown}");
        }
    }

    /// A remote shows the model's facts only, its error without user info
    /// (a second line of defence: a round stores its error redacted), and at
    /// most 1000 branches by name.
    #[test]
    fn a_remote_shows_its_facts_without_user_info() {
        let record = RemoteRecord {
            org_id: "org-a".to_string(),
            remote_id: "0".repeat(32),
            canonical_remote: Some("example.com/r".to_string()),
            display_url: "https://example.com/r.git".to_string(),
            fetch_urls: vec!["https://example.com/r.git".to_string()],
            last_fetch_url: None,
            mirror_kind: MirrorKind::Daemon,
            default_branch: Some("main".to_string()),
            default_tip: Some("a".repeat(40)),
            generation: 1,
            state: RemoteState::Unreachable,
            last_error: Some(
                "fatal: unable to access 'https://owner:s3cret@example.com/r.git/': 403"
                    .to_string(),
            ),
            last_attempt_at: None,
            confirmed_at: Some("2026-11-30T00:00:00Z".to_string()),
            changed_at: None,
            consecutive_failures: 1,
            next_due_at: None,
            tier: RemoteTier::Active,
        };
        let branches: BTreeMap<String, String> =
            (0..1001).map(|i| (format!("b{i:04}"), "a".repeat(40))).collect();
        let remote = remote_of(&record, branches, Vec::new());
        let value = serde_json::to_value(&remote).unwrap();
        assert_eq!(value["state"], "unreachable");
        assert_eq!(
            value["error"],
            "fatal: unable to access 'https://example.com/r.git/': 403"
        );
        assert_eq!(remote.branches.len(), 1000);
        assert!(remote.branches.contains_key("b0999") && !remote.branches.contains_key("b1000"));
        assert_eq!(value["branchesTruncated"], true);
        let keys: BTreeSet<&str> = value.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            BTreeSet::from([
                "branches",
                "branchesTruncated",
                "confirmedAt",
                "defaultBranch",
                "defaultTip",
                "error",
                "state"
            ])
        );
    }

    #[test]
    fn a_prefix_lists_only_the_branches_starting_with_it() {
        let tip = "a".repeat(40);
        let branches: BTreeMap<String, String> = [
            "agents",
            "agents-to-dev-a",
            "agents-to-dev-b",
            "agentsx",
            "main",
            "release/1",
        ]
        .iter()
        .map(|b| (b.to_string(), tip.clone()))
        .collect();
        let names =
            |prefix: &str| -> Vec<String> { with_prefix(&branches, prefix).into_keys().collect() };
        assert_eq!(
            names("agents-to-dev-"),
            ["agents-to-dev-a", "agents-to-dev-b"]
        );
        assert_eq!(
            names("agents"),
            ["agents", "agents-to-dev-a", "agents-to-dev-b", "agentsx"]
        );
        assert!(names("zzz").is_empty());
        assert_eq!(
            names("").len(),
            branches.len(),
            "the empty prefix lists every branch"
        );
        // Over 1000 matching: the first 1000 by name, truncated.
        let many: BTreeMap<String, String> =
            (0..1001).map(|i| (format!("p-{i:04}"), tip.clone())).collect();
        let remote = remote_of(
            &RemoteRecord {
                org_id: "o".into(),
                remote_id: "0".repeat(32),
                canonical_remote: None,
                display_url: String::new(),
                fetch_urls: Vec::new(),
                last_fetch_url: None,
                mirror_kind: MirrorKind::Daemon,
                default_branch: None,
                default_tip: None,
                generation: 1,
                state: RemoteState::Ok,
                last_error: None,
                last_attempt_at: None,
                confirmed_at: None,
                changed_at: None,
                consecutive_failures: 0,
                next_due_at: None,
                tier: RemoteTier::Active,
            },
            with_prefix(&many, "p-"),
            Vec::new(),
        );
        assert_eq!(remote.branches.len(), 1000);
        assert!(remote.branches_truncated);
    }

    #[test]
    fn a_comparison_names_heads_or_a_prefix_and_is_refused_otherwise() {
        let g = grants();
        let url = "https://github.com/o/r";
        let compare = |extra: Value| {
            let mut params =
                json!({ "requestId": "r1", "plugin": "reader", "url": url, "base": "main" });
            params.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            decide_compare(Some("tenant"), Some("org-a"), &params, &g)
        };
        let code = |d: CompareDecision| match d {
            CompareDecision::Refuse { result, .. } => result.error.map(|e| e.code),
            other => panic!("expected a refusal, got {other:?}"),
        };
        assert!(matches!(
            compare(json!({ "branchPrefix": "agents-to-dev-" })),
            CompareDecision::Compare { .. }
        ));
        assert!(matches!(
            compare(json!({ "heads": ["a", "b"] })),
            CompareDecision::Compare { .. }
        ));
        for bad in [
            json!({}),
            json!({ "heads": ["a"], "branchPrefix": "a" }),
            json!({ "heads": vec!["a"; 65] }),
            json!({ "heads": [""] }),
            json!({ "branchPrefix": "a".repeat(256) }),
            json!({ "base": "", "heads": ["a"] }),
        ] {
            assert_eq!(
                code(compare(bad.clone())),
                Some(REPOSITORIES_ERROR_INVALID.into()),
                "{bad}"
            );
        }
        assert_eq!(
            code(decide_compare(
                Some("tenant"),
                Some("org-a"),
                &json!({ "requestId": "r", "plugin": "sessions-only", "url": url, "base": "main", "heads": [] }),
                &g
            )),
            Some(REPOSITORIES_ERROR_NOT_GRANTED.into())
        );
        // A query's prefix is checked the same way.
        assert_eq!(
            refusal_code(&decide(
                Some("tenant"),
                Some("org-a"),
                &json!({ "requestId": "r", "plugin": "reader", "url": url, "branchPrefix": "a".repeat(256) }),
                &g
            )),
            Some(REPOSITORIES_ERROR_INVALID)
        );
    }

    #[test]
    fn a_notice_names_the_moved_branches_or_the_new_state() {
        use ah_repository_fetcher::{BranchChange, Change, RemoteChanged, RemoteStatusChanged};
        let (a, b) = ("a".repeat(40), "b".repeat(40));
        let moved = RepositoryEvent::RemoteChanged(RemoteChanged {
            org_id: "o".into(),
            remote_id: "r".into(),
            generation: 5,
            default_branch: Change {
                old: Some("main".into()),
                new: Some("main".into()),
            },
            default_tip: Change {
                old: Some(a.clone()),
                new: Some(a.clone()),
            },
            branches: vec![
                BranchChange {
                    branch: "topic".into(),
                    old: Some(a.clone()),
                    new: None,
                },
                BranchChange {
                    branch: "feature".into(),
                    old: None,
                    new: Some(b.clone()),
                },
            ],
        });
        let params = changed_params(&moved, "watcher", "forge.test/acme/widget", 0);
        assert_eq!(
            serde_json::to_value(&params).unwrap(),
            json!({ "plugin": "watcher", "canonical": "forge.test/acme/widget", "generation": 5,
                    "branches": [{ "name": "feature", "new": b }, { "name": "topic", "old": a }] }),
            "a created and a deleted branch, by name; the default branch did not change"
        );
        let state = RepositoryEvent::RemoteStatusChanged(RemoteStatusChanged {
            org_id: "o".into(),
            remote_id: "r".into(),
            old: RemoteState::Ok,
            new: RemoteState::Unreachable,
            error: Some("fatal: https://user:pw@h/r".into()),
        });
        assert_eq!(
            serde_json::to_value(changed_params(&state, "watcher", "h/r", 7)).unwrap(),
            json!({ "plugin": "watcher", "canonical": "h/r", "generation": 7, "state": "unreachable" }),
            "only the new state: no error text, no URL"
        );
        assert_eq!(plugin_of_consumer("plugin-watcher"), Some("watcher"));
        assert_eq!(plugin_of_consumer("badges"), None);
        assert_eq!(plugin_of_consumer("plugin-"), None);
    }
}

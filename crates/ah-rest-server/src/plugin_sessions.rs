// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The core side of the plugin `sessions.read` capability (protocol 1.3,
//! `specs/Plugin-Framework.md` § Host Capabilities, "Sessions read"; operator
//! decision of 2026-11-22, milestones/2026-11-04-Promotion-Monitor.milestones.org
//! PMON-M3).
//!
//! A plugin granted `sessions.read` asks, through its host, for the sessions of
//! the tenant it runs for: the supervised host writes a `sessions/query` line
//! on its stdout, tagged with that tenant, and the supervisor
//! ([`crate::plugin_host_supervisor`]) answers with one `sessions/result` line
//! on the host's stdin. This module decides each query:
//!
//!   - a query from a **shared-tier** execution is refused (`shared-tier`): it
//!     has no tenant whose sessions it could read;
//!   - a plugin that the host's `hello` for that tenant did not name with
//!     `capabilities.sessions: ["read"]` is refused (`not-granted`): the grant
//!     is the explicit manifest declaration, checked here as well as in the
//!     host, and never implied by `data.read`; a plugin the tenant has not
//!     enabled is absent from that tenant's `hello`, so it is refused too;
//!   - a malformed query (no `requestId` or `plugin`, a status filter that is
//!     not a status word) is refused (`invalid`);
//!   - otherwise the tenant's sessions are read from the registered
//!     [`PluginSessionsSource`] (`unavailable` when none is registered,
//!     `failed` when the read fails) and returned as [`PluginSession`]s: id,
//!     description, status, whether it awaits input, when it last changed and
//!     its workspace host, never its prompt, events or logs.
//!
//! **Tenant.** A plugin tenant is an organization (`specs/Plugin-Framework.md`
//! § Shared and Tenant Tiers: "an org IS a tenant"). The single-tenant default
//! tenant `t1` ([`DEFAULT_TENANT`]) is the organization of the single-user
//! server, tenant zero ([`ah_local_db::DEFAULT_TENANT_ID`]), as the plugin
//! routes already treat a tenant-zero viewer as `t1`. The read goes through
//! [`SessionStore::list_sessions_for_tenant`] with that organization, and its
//! result is filtered by the same tenant rule again before it leaves, so
//! another organization's session never reaches the plugin.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, RwLock, Weak};

use ah_local_db::Database;
use ah_plugin_protocol::capabilities::CapabilityGrants;
use ah_plugin_protocol::messages::{
    HelloParams, PluginSession, SESSIONS_ERROR_FAILED, SESSIONS_ERROR_INVALID,
    SESSIONS_ERROR_NOT_GRANTED, SESSIONS_ERROR_SHARED_TIER, SESSIONS_ERROR_UNAVAILABLE,
    SESSIONS_QUERY_MAX, SESSIONS_RESULT_METHOD, SessionsQueryParams, SessionsResultParams,
    is_status_word,
};
use ah_rest_api_contract::{FilterQuery, Session};
use serde_json::Value;
use tracing::warn;

use crate::models::{SessionStore, session_matches_tenant};
use crate::plugin_frames::DEFAULT_TENANT;

/// Where the core reads a tenant's sessions from for `sessions.read`.
#[async_trait::async_trait]
pub trait PluginSessionsSource: Send + Sync {
    /// The sessions of organization `org_id`, only those in `status` when it
    /// is given. Implementations must not return another organization's
    /// sessions; the caller filters again regardless.
    async fn list(&self, org_id: &str, status: Option<&str>) -> anyhow::Result<Vec<Session>>;

    /// Whether this source lists unscoped (legacy single-user) sessions with
    /// every organization's: the server's `allow_unscoped_sessions`, which the
    /// caller's second tenant filter must apply the same way.
    fn allow_unscoped(&self) -> bool;
}

/// The production source: the server's session store, with each session's
/// wait state copied from its persisted row (as `GET /api/v1/sessions` does),
/// so `awaitingInput` agrees with the session list and the inbox.
///
/// It holds the store and the database weakly, so registering it never keeps
/// them alive past the server's own teardown.
pub struct StoreSessionsSource {
    store: Weak<dyn SessionStore>,
    db: Option<Weak<Database>>,
    allow_unscoped: bool,
}

impl StoreSessionsSource {
    /// A source over `store`. `wait_rows_db`, when given, is the database
    /// whose wait-state rows are copied into each session (the server passes
    /// it when it keeps those rows: `crate::wait_state::rows_kept`).
    pub fn new(
        store: &Arc<dyn SessionStore>,
        wait_rows_db: Option<&Arc<Database>>,
        allow_unscoped: bool,
    ) -> Self {
        Self {
            store: Arc::downgrade(store),
            db: wait_rows_db.map(Arc::downgrade),
            allow_unscoped,
        }
    }
}

#[async_trait::async_trait]
impl PluginSessionsSource for StoreSessionsSource {
    async fn list(&self, org_id: &str, status: Option<&str>) -> anyhow::Result<Vec<Session>> {
        let store = self
            .store
            .upgrade()
            .ok_or_else(|| anyhow::anyhow!("the session store is gone"))?;
        let filters = FilterQuery {
            status: status.map(str::to_string),
            ..FilterQuery::default()
        };
        let mut sessions =
            store.list_sessions_for_tenant(&filters, org_id, self.allow_unscoped).await?;
        if let Some(db) = self.db.as_ref().and_then(Weak::upgrade) {
            crate::wait_state::copy_rows_from_pool_into(db.pool(), sessions.iter_mut()).await;
        }
        Ok(sessions)
    }

    fn allow_unscoped(&self) -> bool {
        self.allow_unscoped
    }
}

/// How many `sessions/query` reads the supervisor runs at once for one host
/// generation; further queries wait for one to finish.
pub const MAX_CONCURRENT_SESSION_READS: usize = 4;

/// The source registered by the server ([`register_plugin_sessions_source`]).
static SOURCE: RwLock<Option<Arc<dyn PluginSessionsSource>>> = RwLock::new(None);

/// Register the source the supervisor answers `sessions/query` from. Called by
/// the server at startup (and by tests); a later call replaces it.
pub fn register_plugin_sessions_source(source: Arc<dyn PluginSessionsSource>) {
    *SOURCE.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(source);
}

/// The registered source, if any.
pub fn current_plugin_sessions_source() -> Option<Arc<dyn PluginSessionsSource>> {
    SOURCE.read().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
}

/// The organization whose sessions a plugin tenant reads: the tenant itself,
/// except the single-tenant default `t1`, which is tenant zero.
pub fn org_of_tenant(tenant: &str) -> &str {
    if tenant == DEFAULT_TENANT {
        ah_local_db::DEFAULT_TENANT_ID
    } else {
        tenant
    }
}

/// The plugin tenant of an organization, the inverse of [`org_of_tenant`]:
/// the organization itself, except tenant zero, which is the single-tenant
/// default tenant `t1`. A core-initiated line (a `repositories/changed`
/// notice) is tagged with it.
pub fn tenant_of_org(org: &str) -> &str {
    if org == ah_local_db::DEFAULT_TENANT_ID {
        DEFAULT_TENANT
    } else {
        org
    }
}

/// The plugins of a tenant's `hello` whose manifest's `capabilities` grant
/// what `declares` asks for ([`CapabilityGrants::from_manifest`]): the plugins
/// that tenant has enabled and that declared the capability. A plugin absent
/// from the `hello` (not enabled for that tenant) is never among them.
pub fn plugins_declaring(
    hello: &HelloParams,
    declares: impl Fn(&CapabilityGrants) -> bool,
) -> BTreeSet<String> {
    hello
        .plugins
        .iter()
        .filter(|manifest| {
            manifest
                .extra
                .get("capabilities")
                .is_some_and(|caps| declares(&CapabilityGrants::from_manifest(caps)))
        })
        .map(|manifest| manifest.id.clone())
        .collect()
}

/// The plugins granted `sessions.read` per tenant, as one host generation's
/// `hello` lines declared them. The supervisor's stdout pump keeps one per
/// child, so a reload (an enablement change) starts from the new `hello`s.
#[derive(Debug, Default, Clone)]
pub struct SessionsGrants {
    granted: HashMap<String, BTreeSet<String>>,
}

impl SessionsGrants {
    /// Record a tenant's `hello`: exactly the plugins whose manifest declares
    /// `capabilities.sessions: ["read"]` are granted for it (a later `hello`
    /// for the same tenant replaces the earlier one).
    pub fn record_hello(&mut self, tenant: &str, hello: &HelloParams) {
        let granted = plugins_declaring(hello, |grants| grants.sessions_read);
        self.granted.insert(tenant.to_string(), granted);
    }

    /// Whether `plugin` is granted `sessions.read` for `tenant`.
    pub fn allows(&self, tenant: &str, plugin: &str) -> bool {
        self.granted.get(tenant).is_some_and(|plugins| plugins.contains(plugin))
    }
}

/// What to do with one `sessions/query` line.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionsDecision {
    /// Read `org`'s sessions (in `status`, when given) and answer `query`.
    Read {
        tenant: String,
        org: String,
        query: SessionsQueryParams,
    },
    /// Answer at once with this refusal.
    Refuse {
        tenant: Option<String>,
        result: SessionsResultParams,
    },
    /// Nothing can be answered: the line names no request id to answer to.
    Drop,
}

/// Decide a `sessions/query` line from its routing tag (`scope`, `tenant`)
/// and params, against the grants the tenant's `hello` declared. Pure: the
/// read itself is [`answer`].
pub fn decide(
    scope: Option<&str>,
    tenant: Option<&str>,
    params: &Value,
    grants: &SessionsGrants,
) -> SessionsDecision {
    let request_id = params.get("requestId").and_then(Value::as_str).filter(|s| !s.is_empty());
    let plugin = params.get("plugin").and_then(Value::as_str).unwrap_or("");
    let Some(request_id) = request_id else {
        warn!(
            plugin,
            "plugin-host: a sessions/query without a requestId; dropped"
        );
        return SessionsDecision::Drop;
    };
    let tenant_tag = tenant.map(str::to_string);
    let refuse = |code: &str, message: String| SessionsDecision::Refuse {
        tenant: tenant_tag.clone(),
        result: SessionsResultParams::refused(request_id, plugin, code, message),
    };
    if scope == Some("shared") {
        return refuse(
            SESSIONS_ERROR_SHARED_TIER,
            format!(
                "plugin {plugin} asked for sessions from its shared-tier execution, which has no \
                 tenant whose sessions it could read"
            ),
        );
    }
    let query: SessionsQueryParams = match serde_json::from_value(params.clone()) {
        Ok(query) => query,
        Err(err) => {
            return refuse(
                SESSIONS_ERROR_INVALID,
                format!("plugin {plugin} sent a malformed sessions/query: {err}"),
            );
        }
    };
    if query.plugin.is_empty() {
        return refuse(
            SESSIONS_ERROR_INVALID,
            "a sessions/query must name its plugin".to_string(),
        );
    }
    if let Some(status) = query.status.as_deref() {
        if !is_status_word(status) {
            return refuse(
                SESSIONS_ERROR_INVALID,
                format!("plugin {plugin} asked for sessions in a status that is not a status word"),
            );
        }
    }
    let tenant = tenant.unwrap_or(DEFAULT_TENANT).to_string();
    if !grants.allows(&tenant, &query.plugin) {
        return refuse(
            SESSIONS_ERROR_NOT_GRANTED,
            format!(
                "plugin {plugin} was not granted sessions.read for tenant {tenant} (its manifest \
                 must declare \"sessions\": [\"read\"] and the plugin must be enabled for the \
                 tenant)"
            ),
        );
    }
    SessionsDecision::Read {
        org: org_of_tenant(&tenant).to_string(),
        tenant,
        query,
    }
}

/// Read and answer a decided query: the tenant's sessions, filtered by the
/// tenant rule and the status again, most recently updated first (ties by
/// id), at most [`SESSIONS_QUERY_MAX`].
pub async fn answer(
    source: Option<Arc<dyn PluginSessionsSource>>,
    org: &str,
    query: &SessionsQueryParams,
) -> SessionsResultParams {
    let Some(source) = source else {
        return SessionsResultParams::refused(
            &query.request_id,
            &query.plugin,
            SESSIONS_ERROR_UNAVAILABLE,
            "this server has no session source for plugins",
        );
    };
    let status = query.status.as_deref();
    let sessions = match source.list(org, status).await {
        Ok(sessions) => sessions,
        Err(err) => {
            // The reason stays in the server log: it may name internals.
            warn!(plugin = %query.plugin, org, error = %format!("{err:#}"), "plugin sessions read failed");
            return SessionsResultParams::refused(
                &query.request_id,
                &query.plugin,
                SESSIONS_ERROR_FAILED,
                "reading the sessions failed",
            );
        }
    };
    let allow_unscoped = source.allow_unscoped();
    let mut visible: Vec<Session> = sessions
        .into_iter()
        .filter(|s| session_matches_tenant(s, org, allow_unscoped))
        .filter(|s| status.is_none_or(|want| s.status.to_string().eq_ignore_ascii_case(want)))
        .collect();
    visible.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)));
    let truncated = visible.len() > SESSIONS_QUERY_MAX;
    visible.truncate(SESSIONS_QUERY_MAX);
    SessionsResultParams::answered(
        query,
        visible.iter().map(plugin_session).collect(),
        truncated,
    )
}

/// A session as `sessions.read` shows it: no prompt, events, logs or other
/// content.
pub fn plugin_session(session: &Session) -> PluginSession {
    PluginSession {
        id: session.id.clone(),
        description: session.description.clone().filter(|d| !d.is_empty()),
        status: session.status.to_string(),
        awaiting_input: session.activity.awaiting_input,
        updated_at: session.updated_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        host: session.workspace.host.clone().filter(|h| !h.is_empty()),
        extra: serde_json::Map::new(),
    }
}

/// The `sessions/result` line written to the host's stdin, tagged with the
/// tenant the query came from like every routed line.
pub fn result_line(tenant: Option<&str>, result: &SessionsResultParams) -> String {
    serde_json::json!({
        "method": SESSIONS_RESULT_METHOD,
        "tenant": tenant,
        "params": result,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn hello(plugins: Value) -> HelloParams {
        serde_json::from_value(json!({ "protocol": "1.3", "plugins": plugins })).unwrap()
    }

    fn grants() -> SessionsGrants {
        let mut g = SessionsGrants::default();
        g.record_hello(
            "org-a",
            &hello(json!([
                { "id": "reader", "version": "1", "capabilities": { "sessions": ["read"] } },
                { "id": "data-only", "version": "1", "capabilities": { "data": ["read"] } },
            ])),
        );
        g
    }

    fn query(plugin: &str) -> Value {
        json!({ "requestId": "r1", "plugin": plugin, "status": "running" })
    }

    fn refusal_code(d: &SessionsDecision) -> Option<&str> {
        match d {
            SessionsDecision::Refuse { result, .. } => {
                result.error.as_ref().map(|e| e.code.as_str())
            }
            _ => None,
        }
    }

    #[test]
    fn a_granted_tenant_query_reads_that_tenants_org() {
        let d = decide(Some("tenant"), Some("org-a"), &query("reader"), &grants());
        match d {
            SessionsDecision::Read { tenant, org, query } => {
                assert_eq!((tenant.as_str(), org.as_str()), ("org-a", "org-a"));
                assert_eq!(query.status.as_deref(), Some("running"));
            }
            other => panic!("expected a read, got {other:?}"),
        }
    }

    #[test]
    fn refusals_name_their_code() {
        let g = grants();
        // data.read does not imply sessions.read.
        assert_eq!(
            refusal_code(&decide(
                Some("tenant"),
                Some("org-a"),
                &query("data-only"),
                &g
            )),
            Some(SESSIONS_ERROR_NOT_GRANTED)
        );
        // Granted for org A only: org B's worker of the same plugin is refused.
        assert_eq!(
            refusal_code(&decide(Some("tenant"), Some("org-b"), &query("reader"), &g)),
            Some(SESSIONS_ERROR_NOT_GRANTED)
        );
        // The shared tier, whatever its grants.
        assert_eq!(
            refusal_code(&decide(Some("shared"), None, &query("reader"), &g)),
            Some(SESSIONS_ERROR_SHARED_TIER)
        );
        // Not a status word.
        let bad = json!({ "requestId": "r1", "plugin": "reader", "status": "running' OR 1" });
        assert_eq!(
            refusal_code(&decide(Some("tenant"), Some("org-a"), &bad, &g)),
            Some(SESSIONS_ERROR_INVALID)
        );
        // No request id: nothing to answer to.
        assert_eq!(
            decide(
                Some("tenant"),
                Some("org-a"),
                &json!({ "plugin": "reader" }),
                &g
            ),
            SessionsDecision::Drop
        );
    }

    #[test]
    fn a_later_hello_replaces_the_tenants_grants() {
        let mut g = grants();
        g.record_hello("org-a", &hello(json!([{ "id": "other", "version": "1" }])));
        assert!(!g.allows("org-a", "reader"));
    }

    #[test]
    fn the_default_tenant_reads_tenant_zero() {
        assert_eq!(
            org_of_tenant(DEFAULT_TENANT),
            ah_local_db::DEFAULT_TENANT_ID
        );
        assert_eq!(org_of_tenant("org-a"), "org-a");
    }
}

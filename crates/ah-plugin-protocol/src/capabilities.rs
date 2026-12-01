// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Host capabilities: the resource-access layer (X2).
//!
//! Capabilities are the "trusted-ish still means _scoped_" contract of the
//! Plugin Framework (`specs/Plugin-Framework.md` §"Host Capabilities" and
//! §"Trust and Security Model"). A plugin declares the capabilities it needs in
//! its manifest; the host **grants** them at install and **re-checks** them at
//! call time. Nothing here is reachable unless `experimental.plugins` is on (the
//! [`crate::gate`] choke point) — the capability broker is only ever constructed
//! behind that gate.
//!
//! The single most important property this module enforces is **tenant
//! isolation** (Testing Strategy T4): a plugin enabled for tenant A is never
//! loaded, fetched, or rendered for tenant B, and `data.read` / `timeseries`
//! reads are denied across tenants with no cross-tenant bytes in any packet. The
//! broker keys every install by `(tenant, plugin)`, so a call context for tenant
//! B can never resolve an install made for tenant A: cross-tenant access is not
//! merely rejected by a check, it is **structurally absent** from the lookup.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// A tenant identifier. Deliberately a lightweight newtype (not the heavy
/// `ah-local-db` `TenantId`, which drags in the whole DB layer) so the fast
/// protocol crate stays dependency-light; it carries the same isolation
/// semantics — two distinct tenants never share capability grants or data.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TenantId(pub String);

impl TenantId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for TenantId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A plugin identifier (the manifest `id`).
pub type PluginId = String;

/// The data scope a `data.read` / `timeseries` call targets — the container's
/// current scope tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScopeKind {
    Session,
    Project,
    Global,
}

impl ScopeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ScopeKind::Session => "session",
            ScopeKind::Project => "project",
            ScopeKind::Global => "global",
        }
    }

    /// Parse a scope string (`session`/`project`/`global`).
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "session" => Some(ScopeKind::Session),
            "project" => Some(ScopeKind::Project),
            "global" => Some(ScopeKind::Global),
            _ => None,
        }
    }
}

/// The **tenancy tier** a contribution or service declares it runs in (X9b — the
/// hybrid multi-tenant execution/state model, `Plugin-Framework.md` §"Shared and
/// Tenant Tiers").
///
/// - [`TenancyScope::Tenant`] (the default, safest) — work that touches tenant
///   secrets/data/config. It runs with a per-tenant [`CallContext`] and its state
///   is tenant-namespaced (the X2 `(tenant, plugin, …)` keying). Its output
///   belongs to that tenant only.
/// - [`TenancyScope::Shared`] — tenant-agnostic work (a forge's public-metadata
///   cache, connection/rate pools, static compute). It runs **once**, in a shared
///   execution with **no tenant `CallContext`**, so it structurally cannot be
///   granted or read tenant secrets/data. Its output is reusable across every
///   tenant.
///
/// Absent or unrecognized `scope` defaults to `Tenant` — the additive, safe
/// default that preserves the frozen-v1 contract.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(rename_all = "lowercase")]
pub enum TenancyScope {
    /// Tenant-agnostic; runs once with no tenant context; output shared.
    Shared,
    /// Tenant-scoped (default); runs per tenant with a tenant context.
    #[default]
    Tenant,
}

impl TenancyScope {
    pub fn as_str(self) -> &'static str {
        match self {
            TenancyScope::Shared => "shared",
            TenancyScope::Tenant => "tenant",
        }
    }

    /// Parse a scope string (`shared`/`tenant`).
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "shared" => Some(TenancyScope::Shared),
            "tenant" => Some(TenancyScope::Tenant),
            _ => None,
        }
    }

    /// Read an optional `scope` field from a manifest contribution/service entry.
    /// Missing or unrecognized ⇒ [`TenancyScope::Tenant`] (the safe default), so a
    /// plugin that never declares `scope` behaves exactly as it did pre-X9b.
    pub fn from_manifest(entry: &Value) -> Self {
        entry
            .get("scope")
            .and_then(Value::as_str)
            .and_then(Self::parse)
            .unwrap_or_default()
    }

    pub fn is_shared(self) -> bool {
        matches!(self, TenancyScope::Shared)
    }
}

/// The namespace host-owned state is stored under, derived from a [`CallContext`].
///
/// Shared-tier state lives under [`StateNamespace::Shared`] — **not** tenant-keyed,
/// so one shared computation's output is common to every tenant. Tenant-tier state
/// lives under [`StateNamespace::Tenant`] — the X2 per-tenant keying, so tenant A's
/// state is structurally invisible to tenant B.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StateNamespace {
    /// The shared, tenant-agnostic namespace (one, common to all tenants).
    Shared,
    /// A single tenant's namespace.
    Tenant(TenantId),
}

/// The capability grants a plugin was installed with, parsed from its manifest
/// `capabilities` object. This is the immutable snapshot the broker took **at
/// install**; every call-time check re-validates against it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityGrants {
    /// `capabilities.data` contains `"read"` — scoped analytics reads.
    pub data_read: bool,
    /// The data scopes this plugin may read. Defaults to all three when
    /// `data.read` is granted without an explicit `scopes` narrowing, matching
    /// the container's scope tabs (session/project/global).
    pub scopes: BTreeSet<ScopeKind>,
    /// `capabilities.timeseries` is `true` — a plugin-namespaced series store.
    pub timeseries: bool,
    /// `capabilities.secrets` — the named secrets this plugin may read.
    pub secrets: BTreeSet<String>,
    /// `capabilities.network` — the allow-listed egress hosts.
    pub network: BTreeSet<String>,
    /// `capabilities.webhook` is `true` — an inbound signature-verified route.
    pub webhook: bool,
    /// `capabilities.poll` is `true` — a managed poll scheduler with cursors.
    pub poll: bool,
    /// `capabilities.sessions` contains `"read"` — read-only visibility of the
    /// tenant's sessions (protocol 1.3, `sessions.read`). Granted only by that
    /// explicit declaration: `data.read` never implies it.
    #[serde(default)]
    pub sessions_read: bool,
    /// `capabilities.repositories` contains `"read"` — read-only, Git-visible
    /// facts of the tenant's repositories from the repository state fetcher's
    /// model (protocol 1.7, `repositories.read`). Granted only by that
    /// explicit declaration: nothing else implies it.
    #[serde(default)]
    pub repositories_read: bool,
}

impl CapabilityGrants {
    /// Parse grants from a manifest `capabilities` JSON object. Unknown keys are
    /// ignored (forward-compatible); missing keys mean "not granted".
    pub fn from_manifest(caps: &Value) -> Self {
        let mut g = CapabilityGrants::default();
        let Some(obj) = caps.as_object() else {
            return g;
        };

        // data: ["read"] (+ optional "scopes": ["session", ...])
        if let Some(data) = obj.get("data") {
            let reads = data
                .as_array()
                .map(|a| a.iter().any(|v| v.as_str() == Some("read")))
                .unwrap_or(false);
            g.data_read = reads;
            if reads {
                // Narrow to declared scopes if present; otherwise grant all tabs.
                let declared: BTreeSet<ScopeKind> = obj
                    .get("scopes")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter().filter_map(|v| v.as_str()).filter_map(ScopeKind::parse).collect()
                    })
                    .unwrap_or_default();
                g.scopes = if declared.is_empty() {
                    [ScopeKind::Session, ScopeKind::Project, ScopeKind::Global]
                        .into_iter()
                        .collect()
                } else {
                    declared
                };
            }
        }

        // sessions: ["read"] — its own capability, never implied by `data`.
        g.sessions_read = obj
            .get("sessions")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|v| v.as_str() == Some("read")));

        // repositories: ["read"] — its own capability, never implied.
        g.repositories_read = obj
            .get("repositories")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|v| v.as_str() == Some("read")));

        g.timeseries = obj.get("timeseries").and_then(Value::as_bool).unwrap_or(false);
        g.webhook = obj.get("webhook").and_then(Value::as_bool).unwrap_or(false);
        g.poll = obj.get("poll").and_then(Value::as_bool).unwrap_or(false);

        if let Some(secrets) = obj.get("secrets").and_then(Value::as_array) {
            g.secrets = secrets.iter().filter_map(|v| v.as_str()).map(str::to_string).collect();
        }
        if let Some(network) = obj.get("network").and_then(Value::as_array) {
            g.network = network.iter().filter_map(|v| v.as_str()).map(str::to_string).collect();
        }

        g
    }
}

/// The concrete capability a call is exercising, checked against the install's
/// [`CapabilityGrants`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Capability {
    /// A scoped analytics read at the given scope tab.
    DataRead(ScopeKind),
    /// A plugin-namespaced timeseries append or query.
    Timeseries,
    /// A named secret read.
    Secret(String),
    /// Egress to a named host.
    Network(String),
    /// An inbound webhook delivery.
    Webhook,
    /// A managed poll tick.
    Poll,
    /// A read of the tenant's sessions (protocol 1.3, `sessions.read`).
    SessionsRead,
    /// A read of the tenant's repository state (protocol 1.7,
    /// `repositories.read`).
    RepositoriesRead,
}

impl Capability {
    /// Whether this capability's backing resource is **tenant-keyed** — i.e. it
    /// resolves `(tenant, plugin, …)` state and therefore requires a tenant to
    /// key by. Every capability is tenant-scoped except [`Capability::Network`]
    /// (allow-listed egress carries no tenant credential, so a shared, tenant-
    /// agnostic execution may still reach public hosts).
    ///
    /// A shared-tier [`CallContext`] has no tenant, so the broker denies it every
    /// tenant-scoped capability structurally: there is simply nothing to key by.
    pub fn is_tenant_scoped(&self) -> bool {
        !matches!(self, Capability::Network(_))
    }

    /// A stable grant-prompt / diagnostic label for this capability.
    pub fn label(&self) -> String {
        match self {
            Capability::DataRead(scope) => format!("data.read:{}", scope.as_str()),
            Capability::Timeseries => "timeseries".to_string(),
            Capability::Secret(name) => format!("secrets:{name}"),
            Capability::Network(host) => format!("network:{host}"),
            Capability::Webhook => "webhook".to_string(),
            Capability::Poll => "poll".to_string(),
            Capability::SessionsRead => "sessions.read".to_string(),
            Capability::RepositoriesRead => "repositories.read".to_string(),
        }
    }
}

/// Why a capability check was denied.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CapabilityError {
    /// No install exists for this `(tenant, plugin)` — the plugin is not enabled
    /// for the calling tenant. This is the tenant-isolation denial: a plugin
    /// enabled only for tenant A produces this for any tenant-B context.
    #[error("plugin `{plugin}` is not enabled for tenant `{tenant}`")]
    NotEnabledForTenant { tenant: TenantId, plugin: PluginId },
    /// The plugin is installed but was not granted this capability.
    #[error("plugin `{plugin}` was not granted capability `{capability}`")]
    NotGranted {
        plugin: PluginId,
        capability: String,
    },
    /// The plugin holds the capability but not for the requested scope.
    #[error("plugin `{plugin}` is not granted scope `{scope}`")]
    ScopeNotGranted {
        plugin: PluginId,
        scope: &'static str,
    },
    /// A **shared-tier** context tried to reach a tenant-scoped resource. A shared
    /// execution has no tenant, so it cannot resolve tenant-keyed state — the
    /// denial is structural (X9b), not a policy that could be forgotten. This is
    /// what guarantees a shared tier can never be granted or read tenant
    /// secrets/data/tenant-timeseries.
    #[error(
        "shared-tier plugin `{plugin}` cannot access tenant-scoped resource `{capability}` \
         (a shared execution has no tenant to key by)"
    )]
    SharedContextDeniedTenantResource {
        plugin: PluginId,
        capability: String,
    },
    /// No shared install exists for this plugin — it is not enabled in the shared
    /// tier. The shared-tier analog of [`CapabilityError::NotEnabledForTenant`].
    #[error("plugin `{plugin}` is not enabled in the shared tier")]
    SharedPluginNotEnabled { plugin: PluginId },
}

/// A resolved call context binding a request to a **tier** and a plugin. Every
/// capability-backed operation takes one of these.
///
/// There are two tiers (X9b):
///
/// - **Tenant tier** ([`CallContext::new`]) — bound to one tenant. This is the X2
///   context: it can resolve that tenant's grants and tenant-namespaced state.
/// - **Shared tier** ([`CallContext::shared`]) — bound to **no** tenant. A shared
///   context structurally cannot resolve tenant-keyed state, so the broker denies
///   it every tenant-scoped capability. It exists to run tenant-agnostic work once
///   and reuse the result across all tenants.
///
/// The `tenant` is private precisely so that "shared has no tenant" is a fact of
/// the type, not a convention: there is no tenant field to read on a shared
/// context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallContext {
    tenant: Option<TenantId>,
    pub plugin: PluginId,
}

impl CallContext {
    /// A **tenant-tier** context bound to `tenant` (the X2 constructor).
    pub fn new(tenant: TenantId, plugin: impl Into<PluginId>) -> Self {
        Self {
            tenant: Some(tenant),
            plugin: plugin.into(),
        }
    }

    /// A **shared-tier** context with **no** tenant. The broker denies it every
    /// tenant-scoped resource (secrets, `data.read`, tenant timeseries, …) because
    /// there is no tenant to key by; only tenant-agnostic egress (`network`) and
    /// shared-namespaced state are reachable.
    pub fn shared(plugin: impl Into<PluginId>) -> Self {
        Self {
            tenant: None,
            plugin: plugin.into(),
        }
    }

    /// The bound tenant, or `None` for a shared-tier context.
    pub fn tenant(&self) -> Option<&TenantId> {
        self.tenant.as_ref()
    }

    /// Whether this is a shared-tier (tenant-agnostic) context.
    pub fn is_shared(&self) -> bool {
        self.tenant.is_none()
    }

    /// The state namespace this context reads/writes: the shared namespace for a
    /// shared context, or the bound tenant's namespace for a tenant context.
    pub fn namespace(&self) -> StateNamespace {
        match &self.tenant {
            Some(t) => StateNamespace::Tenant(t.clone()),
            None => StateNamespace::Shared,
        }
    }
}

/// The capability broker: the host's per-tenant record of which plugins are
/// installed and with which grants, plus the single `authorize` choke point every
/// capability-backed operation calls.
///
/// Installs are keyed by `(tenant, plugin)`. There is no global "plugin X is
/// installed" state — enablement is always per tenant. That is what makes cross-
/// tenant access structurally impossible rather than merely policed.
#[derive(Debug, Default, Clone)]
pub struct CapabilityBroker {
    installs: BTreeMap<(TenantId, PluginId), CapabilityGrants>,
    /// Shared-tier installs, keyed by plugin **only** — there is no tenant in the
    /// shared tier, so a shared install is common to the one shared execution and
    /// never resolves any tenant's state (X9b).
    shared_installs: BTreeMap<PluginId, CapabilityGrants>,
}

impl CapabilityBroker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Install a plugin for a tenant with the grants parsed from its manifest.
    /// This is the "granted at install" half of the contract; the returned grants
    /// are the immutable snapshot every later call re-checks against.
    pub fn install(
        &mut self,
        tenant: TenantId,
        plugin: impl Into<PluginId>,
        grants: CapabilityGrants,
    ) {
        self.installs.insert((tenant, plugin.into()), grants);
    }

    /// Convenience: install straight from a manifest `capabilities` object.
    pub fn install_from_manifest(
        &mut self,
        tenant: TenantId,
        plugin: impl Into<PluginId>,
        capabilities: &Value,
    ) {
        self.install(
            tenant,
            plugin,
            CapabilityGrants::from_manifest(capabilities),
        );
    }

    /// Install a plugin's **shared-tier** grants (keyed by plugin only, no
    /// tenant). Even a shared install carrying `secrets`/`data` grants can never
    /// exercise them: [`Self::authorize`] denies every tenant-scoped capability to
    /// a shared context regardless of what its grants say — the shared tier's
    /// tenant-blindness is structural, not grant-driven.
    pub fn install_shared(&mut self, plugin: impl Into<PluginId>, grants: CapabilityGrants) {
        self.shared_installs.insert(plugin.into(), grants);
    }

    /// Convenience: install shared-tier grants straight from a manifest
    /// `capabilities` object.
    pub fn install_shared_from_manifest(
        &mut self,
        plugin: impl Into<PluginId>,
        capabilities: &Value,
    ) {
        self.install_shared(plugin, CapabilityGrants::from_manifest(capabilities));
    }

    /// Whether `plugin` is enabled in the shared tier.
    pub fn is_shared_enabled(&self, plugin: &str) -> bool {
        self.shared_installs.contains_key(plugin)
    }

    /// Uninstall a plugin's shared-tier install. Returns whether a row was removed.
    pub fn remove_shared(&mut self, plugin: &str) -> bool {
        self.shared_installs.remove(plugin).is_some()
    }

    /// Whether `plugin` is enabled (installed) for `tenant`.
    pub fn is_enabled(&self, tenant: &TenantId, plugin: &str) -> bool {
        self.installs.contains_key(&(tenant.clone(), plugin.to_string()))
    }

    /// Disable (uninstall) a plugin for a tenant by dropping its install row.
    /// Once removed the plugin can no longer authorize any capability — enable
    /// and disable are just the presence/absence of this per-`(tenant, plugin)`
    /// row. Returns whether a row was actually removed.
    pub fn remove(&mut self, tenant: &TenantId, plugin: &str) -> bool {
        self.installs.remove(&(tenant.clone(), plugin.to_string())).is_some()
    }

    /// The set of plugins enabled for a tenant, in stable order. Used by the
    /// render/fetch path to iterate only the plugins that belong to this tenant —
    /// so a plugin enabled for another tenant is never even considered.
    pub fn enabled_plugins(&self, tenant: &TenantId) -> Vec<PluginId> {
        self.installs
            .keys()
            .filter(|(t, _)| t == tenant)
            .map(|(_, p)| p.clone())
            .collect()
    }

    /// Look up the grants for a context. For a tenant context this is the
    /// `(tenant, plugin)` install; for a shared context it is the shared install
    /// keyed by plugin only. `None` when the plugin is not enabled in that tier.
    pub fn grants(&self, ctx: &CallContext) -> Option<&CapabilityGrants> {
        match ctx.tenant() {
            Some(tenant) => self.installs.get(&(tenant.clone(), ctx.plugin.clone())),
            None => self.shared_installs.get(&ctx.plugin),
        }
    }

    /// The single authorization choke point: re-check a capability at call time
    /// against the install's grants. Returns the resolved grants on success so a
    /// caller can proceed without a second lookup.
    ///
    /// **Shared-tier structural denial (X9b):** a shared context (no tenant) is
    /// refused every tenant-scoped capability *before* any grant is consulted —
    /// there is no tenant to key the resource by. Only tenant-agnostic egress
    /// (`network`) is reachable from a shared context. A tenant context keeps the
    /// exact X2 behavior.
    pub fn authorize(
        &self,
        ctx: &CallContext,
        capability: &Capability,
    ) -> Result<&CapabilityGrants, CapabilityError> {
        if ctx.is_shared() && capability.is_tenant_scoped() {
            return Err(CapabilityError::SharedContextDeniedTenantResource {
                plugin: ctx.plugin.clone(),
                capability: capability.label(),
            });
        }

        let grants = self.grants(ctx).ok_or_else(|| match ctx.tenant() {
            Some(tenant) => CapabilityError::NotEnabledForTenant {
                tenant: tenant.clone(),
                plugin: ctx.plugin.clone(),
            },
            None => CapabilityError::SharedPluginNotEnabled {
                plugin: ctx.plugin.clone(),
            },
        })?;

        match capability {
            Capability::DataRead(scope) => {
                if !grants.data_read {
                    return Err(CapabilityError::NotGranted {
                        plugin: ctx.plugin.clone(),
                        capability: "data.read".to_string(),
                    });
                }
                if !grants.scopes.contains(scope) {
                    return Err(CapabilityError::ScopeNotGranted {
                        plugin: ctx.plugin.clone(),
                        scope: scope.as_str(),
                    });
                }
            }
            Capability::Timeseries => {
                if !grants.timeseries {
                    return Err(CapabilityError::NotGranted {
                        plugin: ctx.plugin.clone(),
                        capability: "timeseries".to_string(),
                    });
                }
            }
            Capability::Secret(name) => {
                if !grants.secrets.contains(name) {
                    return Err(CapabilityError::NotGranted {
                        plugin: ctx.plugin.clone(),
                        capability: format!("secrets:{name}"),
                    });
                }
            }
            Capability::Network(host) => {
                if !grants.network.contains(host) {
                    return Err(CapabilityError::NotGranted {
                        plugin: ctx.plugin.clone(),
                        capability: format!("network:{host}"),
                    });
                }
            }
            Capability::Webhook => {
                if !grants.webhook {
                    return Err(CapabilityError::NotGranted {
                        plugin: ctx.plugin.clone(),
                        capability: "webhook".to_string(),
                    });
                }
            }
            Capability::Poll => {
                if !grants.poll {
                    return Err(CapabilityError::NotGranted {
                        plugin: ctx.plugin.clone(),
                        capability: "poll".to_string(),
                    });
                }
            }
            Capability::SessionsRead => {
                if !grants.sessions_read {
                    return Err(CapabilityError::NotGranted {
                        plugin: ctx.plugin.clone(),
                        capability: "sessions.read".to_string(),
                    });
                }
            }
            Capability::RepositoriesRead => {
                if !grants.repositories_read {
                    return Err(CapabilityError::NotGranted {
                        plugin: ctx.plugin.clone(),
                        capability: "repositories.read".to_string(),
                    });
                }
            }
        }
        Ok(grants)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn caps() -> Value {
        json!({
            "data": ["read"],
            "scopes": ["session", "project"],
            "timeseries": true,
            "secrets": ["github_token"],
            "network": ["api.github.com"],
            "webhook": true,
            "poll": true
        })
    }

    #[test]
    fn parses_manifest_grants() {
        let g = CapabilityGrants::from_manifest(&caps());
        assert!(g.data_read);
        assert!(g.scopes.contains(&ScopeKind::Session));
        assert!(g.scopes.contains(&ScopeKind::Project));
        assert!(!g.scopes.contains(&ScopeKind::Global));
        assert!(g.timeseries);
        assert!(g.secrets.contains("github_token"));
        assert!(g.network.contains("api.github.com"));
        assert!(g.webhook);
        assert!(g.poll);
    }

    #[test]
    fn network_egress_grant_is_allow_listed_at_the_broker() {
        // The `network` capability ships in X2 as allow-list GRANT enforcement at
        // the broker (the live egress-proxy transport is deferred to X5). A plugin
        // may only reach a host it was granted; any other host — or a plugin with
        // no network grant, or a cross-tenant context — is denied at `authorize`.
        let mut b = CapabilityBroker::new();
        b.install_from_manifest(TenantId::new("t1"), "p", &caps());
        b.install_from_manifest(TenantId::new("t1"), "nonet", &json!({ "data": ["read"] }));
        let ctx = CallContext::new(TenantId::new("t1"), "p");

        // Granted host is permitted.
        assert!(b.authorize(&ctx, &Capability::Network("api.github.com".into())).is_ok());
        // A host NOT on the allow-list is refused even for a network-granted plugin.
        assert_eq!(
            b.authorize(&ctx, &Capability::Network("evil.example.com".into())),
            Err(CapabilityError::NotGranted {
                plugin: "p".into(),
                capability: "network:evil.example.com".into(),
            })
        );
        // A plugin with no network grant is refused for any host.
        let nonet = CallContext::new(TenantId::new("t1"), "nonet");
        assert!(matches!(
            b.authorize(&nonet, &Capability::Network("api.github.com".into())),
            Err(CapabilityError::NotGranted { .. })
        ));
        // Cross-tenant: the same plugin id under another tenant has no install.
        let cross = CallContext::new(TenantId::new("t2"), "p");
        assert!(matches!(
            b.authorize(&cross, &Capability::Network("api.github.com".into())),
            Err(CapabilityError::NotEnabledForTenant { .. })
        ));
    }

    /// Protocol 1.3: `sessions.read` is granted only by `"sessions": ["read"]`;
    /// `data.read` (with every scope) does not imply it, a shared-tier context
    /// is denied it even when granted, and another tenant has no install.
    #[test]
    fn sessions_read_is_its_own_explicit_grant() {
        assert!(!CapabilityGrants::from_manifest(&caps()).sessions_read);
        assert!(CapabilityGrants::from_manifest(&json!({ "sessions": ["read"] })).sessions_read);
        // Not a boolean, not another verb.
        assert!(!CapabilityGrants::from_manifest(&json!({ "sessions": true })).sessions_read);
        assert!(!CapabilityGrants::from_manifest(&json!({ "sessions": ["write"] })).sessions_read);

        let mut b = CapabilityBroker::new();
        b.install_from_manifest(TenantId::new("t1"), "data-only", &caps());
        b.install_from_manifest(
            TenantId::new("t1"),
            "reader",
            &json!({ "sessions": ["read"] }),
        );
        b.install_shared_from_manifest("reader", &json!({ "sessions": ["read"] }));
        assert_eq!(
            b.authorize(
                &CallContext::new(TenantId::new("t1"), "data-only"),
                &Capability::SessionsRead
            ),
            Err(CapabilityError::NotGranted {
                plugin: "data-only".into(),
                capability: "sessions.read".into(),
            })
        );
        assert!(
            b.authorize(
                &CallContext::new(TenantId::new("t1"), "reader"),
                &Capability::SessionsRead
            )
            .is_ok()
        );
        assert!(matches!(
            b.authorize(&CallContext::shared("reader"), &Capability::SessionsRead),
            Err(CapabilityError::SharedContextDeniedTenantResource { .. })
        ));
        assert!(matches!(
            b.authorize(
                &CallContext::new(TenantId::new("t2"), "reader"),
                &Capability::SessionsRead
            ),
            Err(CapabilityError::NotEnabledForTenant { .. })
        ));
    }

    #[test]
    fn data_read_without_scopes_grants_all_tabs() {
        let g = CapabilityGrants::from_manifest(&json!({ "data": ["read"] }));
        assert!(g.scopes.contains(&ScopeKind::Global));
        assert_eq!(g.scopes.len(), 3);
    }

    #[test]
    fn authorize_respects_scope_narrowing() {
        let mut b = CapabilityBroker::new();
        b.install_from_manifest(TenantId::new("t1"), "p", &caps());
        let ctx = CallContext::new(TenantId::new("t1"), "p");
        assert!(b.authorize(&ctx, &Capability::DataRead(ScopeKind::Session)).is_ok());
        assert_eq!(
            b.authorize(&ctx, &Capability::DataRead(ScopeKind::Global)),
            Err(CapabilityError::ScopeNotGranted {
                plugin: "p".into(),
                scope: "global"
            })
        );
    }

    #[test]
    fn cross_tenant_is_structurally_denied() {
        let mut b = CapabilityBroker::new();
        b.install_from_manifest(TenantId::new("tenant-a"), "p", &caps());
        // The exact same plugin id, but tenant B never installed it.
        let ctx_b = CallContext::new(TenantId::new("tenant-b"), "p");
        assert!(!b.is_enabled(&TenantId::new("tenant-b"), "p"));
        assert_eq!(
            b.authorize(&ctx_b, &Capability::DataRead(ScopeKind::Session)),
            Err(CapabilityError::NotEnabledForTenant {
                tenant: TenantId::new("tenant-b"),
                plugin: "p".into()
            })
        );
    }
}

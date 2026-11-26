// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Services & composition: `provides` / `consumes`, the host-brokered service
//! registry, and cross-plugin calls (X4).
//!
//! Plugins compose through versioned **service interfaces** (Plugin-Framework.md
//! §"Services and Composition"). A plugin **`provides`** an implementation of a
//! named, versioned interface (e.g. `forge.provider@1.2`); another plugin
//! **`consumes`** one or more implementations, declared with a **cardinality**
//! (one/many). At load, the host resolves each consumer to the registered
//! providers of the interface and hands the consumer a **registry handle** —
//! `forges.detect(repo) → [provider…]` — exactly the "registry of typed provider
//! adapters with runtime detection" idiom the Rust core already uses in
//! [`cloud_providers::ProviderRegistry`] (`with_defaults`/`register`/`detect`),
//! lifted into the plugin layer.
//!
//! The two security properties this buys, both enforced **at the host boundary**:
//!
//! - **Host-brokering.** Cross-plugin calls route through the host
//!   ([`ServiceHost::invoke`] / the [`RegistryHandle`]), never peer-to-peer. The
//!   only way a consumer reaches provider behavior is a brokered
//!   `service/invoke` → `service/result` round-trip that is **capability-checked
//!   and rate-limited** before dispatch. A [`ProviderRef`] handed to a consumer
//!   carries only identity (plugin id, negotiated interface, impl name) — never a
//!   callable, so there is structurally no peer-to-peer path.
//! - **Credential ownership.** The provider handler runs in the **provider's**
//!   [`CallContext`], so it — and only it — can read the provider's secrets
//!   through the X2 [`crate::secrets::SecretStore`] / [`CapabilityBroker`]. The
//!   consumer receives only the normalized return value; it never holds the
//!   provider's token and, lacking the grant, cannot read it even by name. This
//!   is AMPA's tenant-safety property applied *between* plugins.
//!
//! Interfaces are versioned with the same discipline as the host protocol
//! ([`crate::messages::negotiate`]): additive minor, and **unknown fields are
//! preserved** on the `service/invoke` / `service/result` wire structs rather than
//! rejected, so a provider built against a newer minor keeps working.

use crate::capabilities::{CallContext, CapabilityBroker, PluginId, TenancyScope, TenantId};
use crate::secrets::SecretStore;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------
// Versioned interfaces + negotiation (additive-minor discipline).
// ---------------------------------------------------------------------------

/// A service interface version — `major.minor`. Minor versions are additive;
/// unknown fields are preserved on the wire, so a newer-minor peer negotiates
/// transparently down to an older peer's minor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct InterfaceVersion {
    pub major: u32,
    pub minor: u32,
}

impl InterfaceVersion {
    pub fn new(major: u32, minor: u32) -> Self {
        Self { major, minor }
    }

    /// Parse a `major[.minor]` string; a bare major (`"1"`) means minor 0.
    pub fn parse(s: &str) -> Option<Self> {
        let mut it = s.trim().split('.');
        let major = it.next()?.trim().parse::<u32>().ok()?;
        let minor = match it.next() {
            Some(m) => m.trim().parse::<u32>().ok()?,
            None => 0,
        };
        Some(Self { major, minor })
    }
}

impl std::fmt::Display for InterfaceVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// A named, versioned service interface, e.g. `forge.provider@1.2`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceInterface {
    pub name: String,
    pub version: InterfaceVersion,
}

impl ServiceInterface {
    pub fn new(name: impl Into<String>, version: InterfaceVersion) -> Self {
        Self {
            name: name.into(),
            version,
        }
    }

    /// Parse `name@major[.minor]` (e.g. `forge.provider@1.2`). A bare `name`
    /// (no `@version`) defaults to `1.0`.
    pub fn parse(s: &str) -> Option<Self> {
        match s.split_once('@') {
            Some((name, ver)) => Some(Self {
                name: name.trim().to_string(),
                version: InterfaceVersion::parse(ver)?,
            }),
            None => Some(Self {
                name: s.trim().to_string(),
                version: InterfaceVersion::new(1, 0),
            }),
        }
    }

    /// Render as `name@major.minor`.
    pub fn as_string(&self) -> String {
        format!("{}@{}", self.name, self.version)
    }
}

/// A consumer's version requirement for an interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionReq {
    /// `^N` — any minor of major `N` (the consumer accepts whatever minor a
    /// provider advertises; newer-minor fields are preserved).
    Caret(u32),
    /// `N.M` — major `N`, minor at least `M` (the consumer understands up to `M`).
    AtLeast { major: u32, minor: u32 },
}

impl VersionReq {
    /// Parse a requirement string (`^1`, `1`, `1.2`).
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if let Some(rest) = s.strip_prefix('^') {
            let v = InterfaceVersion::parse(rest)?;
            return Some(VersionReq::Caret(v.major));
        }
        let v = InterfaceVersion::parse(s)?;
        Some(VersionReq::AtLeast {
            major: v.major,
            minor: v.minor,
        })
    }

    /// The major version this requirement targets.
    pub fn major(&self) -> u32 {
        match self {
            VersionReq::Caret(m) => *m,
            VersionReq::AtLeast { major, .. } => *major,
        }
    }

    /// Whether a provider advertising `provided` satisfies this requirement.
    pub fn matches(&self, provided: InterfaceVersion) -> bool {
        match self {
            VersionReq::Caret(major) => provided.major == *major,
            VersionReq::AtLeast { major, minor } => {
                provided.major == *major && provided.minor >= *minor
            }
        }
    }
}

/// Negotiate the interface version a bound consumer/provider pair speaks.
///
/// Same discipline as [`crate::messages::negotiate`]: same-major is required
/// (breaking changes bump the major), and the agreed minor is the **lower** of
/// what each side understands, so a newer-minor provider negotiates down to the
/// consumer's minor while its extra fields are preserved, not rejected. Returns
/// `None` when the majors are incompatible.
pub fn negotiate(req: &VersionReq, provided: InterfaceVersion) -> Option<InterfaceVersion> {
    if !req.matches(provided) {
        return None;
    }
    let minor = match req {
        // The consumer accepts any minor → speak the provider's minor.
        VersionReq::Caret(_) => provided.minor,
        // The consumer understands up to `minor` → agree on the lower of the two.
        VersionReq::AtLeast { minor, .. } => provided.minor.min(*minor),
    };
    Some(InterfaceVersion::new(provided.major, minor))
}

/// How many providers of an interface a consumer binds to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cardinality {
    /// Exactly one provider (the host still hands a handle; the consumer picks the
    /// single element).
    One,
    /// All registered providers of the interface.
    Many,
}

impl Cardinality {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "one" => Some(Cardinality::One),
            "many" => Some(Cardinality::Many),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Manifest `provides` / `consumes` parsing.
// ---------------------------------------------------------------------------

/// A `consumes` requirement parsed from a manifest entry
/// `{ interface, version, cardinality }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumeRequirement {
    pub interface: String,
    pub req: VersionReq,
    pub cardinality: Cardinality,
}

/// A `provides` declaration parsed from a manifest entry
/// `{ interface, version, impl }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvideDeclaration {
    pub interface: ServiceInterface,
    pub impl_name: String,
}

/// Parse a manifest's `consumes` array. Malformed entries are skipped
/// (forward-compatible). Cardinality defaults to `many` when unspecified.
pub fn parse_consumes(manifest: &Value) -> Vec<ConsumeRequirement> {
    let Some(arr) = manifest.get("consumes").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|e| {
            let interface = e.get("interface")?.as_str()?.to_string();
            let req = VersionReq::parse(e.get("version").and_then(Value::as_str).unwrap_or("^1"))?;
            let cardinality = e
                .get("cardinality")
                .and_then(Value::as_str)
                .and_then(Cardinality::parse)
                .unwrap_or(Cardinality::Many);
            Some(ConsumeRequirement {
                interface,
                req,
                cardinality,
            })
        })
        .collect()
}

/// Parse a manifest's `provides` array. Malformed entries are skipped.
pub fn parse_provides(manifest: &Value) -> Vec<ProvideDeclaration> {
    let Some(arr) = manifest.get("provides").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|e| {
            let name = e.get("interface")?.as_str()?;
            let version = e.get("version").and_then(Value::as_str).unwrap_or("1.0");
            let interface = ServiceInterface::parse(&format!("{name}@{version}"))?;
            let impl_name = e.get("impl").and_then(Value::as_str).unwrap_or(name).to_string();
            Some(ProvideDeclaration {
                interface,
                impl_name,
            })
        })
        .collect()
}

/// A `provides` declaration together with its declared **tenancy scope** (X9b).
/// The scope decides which tier the service implementation runs in: `shared`
/// (once, tenant-agnostic) or `tenant` (per-tenant, the default).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedProvide {
    pub decl: ProvideDeclaration,
    pub scope: TenancyScope,
}

/// A `consumes` requirement together with its declared **tenancy scope** (X9b).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedConsume {
    pub req: ConsumeRequirement,
    pub scope: TenancyScope,
}

/// Parse `provides` entries with their optional per-service `scope` field
/// (`"shared"` | `"tenant"`; default `tenant`). Additive over [`parse_provides`]:
/// a manifest that never sets `scope` yields every service at `TenancyScope::Tenant`,
/// exactly as before.
pub fn parse_provides_scoped(manifest: &Value) -> Vec<ScopedProvide> {
    let Some(arr) = manifest.get("provides").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|e| {
            let name = e.get("interface")?.as_str()?;
            let version = e.get("version").and_then(Value::as_str).unwrap_or("1.0");
            let interface = ServiceInterface::parse(&format!("{name}@{version}"))?;
            let impl_name = e.get("impl").and_then(Value::as_str).unwrap_or(name).to_string();
            Some(ScopedProvide {
                decl: ProvideDeclaration {
                    interface,
                    impl_name,
                },
                scope: TenancyScope::from_manifest(e),
            })
        })
        .collect()
}

/// Parse `consumes` entries with their optional per-service `scope` field
/// (`"shared"` | `"tenant"`; default `tenant`). Additive over [`parse_consumes`].
pub fn parse_consumes_scoped(manifest: &Value) -> Vec<ScopedConsume> {
    let Some(arr) = manifest.get("consumes").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|e| {
            let interface = e.get("interface")?.as_str()?.to_string();
            let req = VersionReq::parse(e.get("version").and_then(Value::as_str).unwrap_or("^1"))?;
            let cardinality = e
                .get("cardinality")
                .and_then(Value::as_str)
                .and_then(Cardinality::parse)
                .unwrap_or(Cardinality::Many);
            Some(ScopedConsume {
                req: ConsumeRequirement {
                    interface,
                    req,
                    cardinality,
                },
                scope: TenancyScope::from_manifest(e),
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// A minimal repo reference for provider detection (`forges.detect(repo)`).
// ---------------------------------------------------------------------------

/// A normalized repository reference — the argument to `forges.detect(repo)`.
/// Mirrors the `RepoRef` in the Forge & CI Provider Contracts draft.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RepoRef {
    pub provider: String,
    pub owner: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl RepoRef {
    pub fn new(
        provider: impl Into<String>,
        owner: impl Into<String>,
        name: impl Into<String>,
    ) -> Self {
        Self {
            provider: provider.into(),
            owner: owner.into(),
            name: name.into(),
            id: None,
            extra: Map::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Brokered call errors + audit trail.
// ---------------------------------------------------------------------------

/// Why a brokered service call was refused or how it resolved.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ServiceError {
    /// The consumer has no install for the calling tenant — structural tenant
    /// isolation carried over from X2. A consumer enabled only for tenant A can
    /// never invoke on behalf of tenant B.
    #[error("consumer `{consumer}` is not enabled for tenant `{tenant}`")]
    ConsumerNotEnabled {
        tenant: TenantId,
        consumer: PluginId,
    },
    /// The consumer did not declare (and was not bound to) this interface — the
    /// consume-grant boundary check.
    #[error("consumer `{consumer}` did not declare consuming interface `{interface}`")]
    NotConsumed {
        consumer: PluginId,
        interface: String,
    },
    /// No registered provider under `provider` answers the consumed interface for
    /// this tenant (or its major is incompatible).
    #[error("no provider `{provider}` registered for interface `{interface}`")]
    NoProvider {
        provider: PluginId,
        interface: String,
    },
    /// The consumer exceeded its per-interface rate limit at the host boundary.
    #[error("rate limit exceeded for consumer `{consumer}` on interface `{interface}`")]
    RateLimited {
        consumer: PluginId,
        interface: String,
    },
    /// The provider handler itself returned an error (e.g. a denied secret read).
    #[error("provider `{provider}` method `{method}` failed: {message}")]
    ProviderError {
        provider: PluginId,
        method: String,
        message: String,
    },
}

/// How a brokered call resolved, recorded in the host's audit log. The log is the
/// observable proof that every cross-plugin call was **mediated by the host** and
/// not a peer-to-peer function call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallOutcome {
    /// The call passed capability + rate-limit checks and was dispatched to the
    /// provider; a `service/result` was returned to the consumer.
    Delivered,
    /// Refused: the consumer was not enabled for the tenant.
    DeniedNotEnabled,
    /// Refused: the consumer does not consume this interface.
    DeniedNotConsumed,
    /// Refused: no matching provider.
    NoProvider,
    /// Refused: rate limit exceeded.
    RateLimited,
    /// Dispatched, but the provider handler failed.
    ProviderFailed,
}

/// One recorded hop through the host broker: `consumer → [host] → provider`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokeredCall {
    pub tenant: TenantId,
    pub consumer: PluginId,
    pub provider: PluginId,
    /// The negotiated interface string (`name@major.minor`) the call spoke.
    pub interface: String,
    pub method: String,
    pub outcome: CallOutcome,
}

// ---------------------------------------------------------------------------
// Rate limiting.
// ---------------------------------------------------------------------------

/// A fixed-window rate limit for a `(tenant, consumer, interface)` binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimit {
    /// Maximum calls allowed within a window.
    pub max_calls: u32,
    /// Window length in seconds. `invoke` is passed a logical `now` so windows are
    /// deterministic in tests.
    pub window_secs: u64,
}

#[derive(Debug, Clone, Copy)]
struct RateWindow {
    start: u64,
    count: u32,
}

// ---------------------------------------------------------------------------
// Provider registration + handler.
// ---------------------------------------------------------------------------

/// The context a provider handler runs in: the provider's own [`CallContext`],
/// plus the X2 capability broker + secret store. Because the handler is invoked
/// with the **provider's** context, only the provider can read the provider's
/// secrets — the consumer never sees this object.
pub struct ProviderContext<'a> {
    pub caps: &'a CapabilityBroker,
    pub secrets: &'a SecretStore,
    pub provider: &'a CallContext,
}

/// A provider's method dispatcher. Given a method name + JSON args, it may use the
/// provider's own capabilities (secrets, network) and returns normalized data.
/// Registered by the host; never handed to a consumer.
pub type ProviderHandler =
    Arc<dyn Fn(&ProviderContext<'_>, &str, &Value) -> Result<Value, ServiceError> + Send + Sync>;

/// A `supportsRepo`-style detection predicate a provider declares (analogous to
/// [`cloud_providers::CloudProviderAdapter::supports_origin`]).
pub type SupportsRepo = Arc<dyn Fn(&RepoRef) -> bool + Send + Sync>;

struct Registration {
    provider: CallContext,
    interface: ServiceInterface,
    impl_name: String,
    handler: ProviderHandler,
    supports_repo: Option<SupportsRepo>,
}

struct Binding {
    consumer: CallContext,
    req: ConsumeRequirement,
}

/// A read-only descriptor of a registered provider handed to a consumer via the
/// registry handle. Carries only identity — **no callable and no secret** — so a
/// consumer cannot reach a provider except through the host broker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRef {
    pub plugin: PluginId,
    /// The **negotiated** interface (`name@major.minor`) for this bound pair.
    pub interface: ServiceInterface,
    pub impl_name: String,
}

// ---------------------------------------------------------------------------
// The service host: registry + broker.
// ---------------------------------------------------------------------------

#[derive(Default)]
struct HostState {
    windows: BTreeMap<(TenantId, PluginId, String), RateWindow>,
    log: Vec<BrokeredCall>,
}

/// The host's service registry and call broker.
///
/// Holds provider registrations (`provides`), consumer bindings (`consumes`), the
/// X2 capability broker + secret store (so provider handlers read *their own*
/// secrets and tenant isolation carries over), per-binding rate limits, and the
/// audit log. Every cross-plugin call goes through [`ServiceHost::invoke`] — there
/// is no other path, which is what makes brokering structural rather than
/// policy.
pub struct ServiceHost {
    caps: CapabilityBroker,
    secrets: SecretStore,
    registrations: Vec<Registration>,
    bindings: Vec<Binding>,
    limits: BTreeMap<(TenantId, PluginId, String), RateLimit>,
    state: Mutex<HostState>,
}

impl ServiceHost {
    /// Build a host over the X2 capability broker + secret store. Both are cloned
    /// in (they are cheap, `Clone` value types) so the host reads the same grants
    /// and secrets the rest of the framework installed.
    pub fn new(caps: CapabilityBroker, secrets: SecretStore) -> Self {
        Self {
            caps,
            secrets,
            registrations: Vec::new(),
            bindings: Vec::new(),
            limits: BTreeMap::new(),
            state: Mutex::new(HostState::default()),
        }
    }

    /// Register a provider implementation for its `(tenant, plugin)` context. The
    /// handler runs later in this provider's context, so it — and only it — reads
    /// the provider's secrets.
    pub fn register_provider(
        &mut self,
        provider: CallContext,
        decl: ProvideDeclaration,
        handler: ProviderHandler,
        supports_repo: Option<SupportsRepo>,
    ) {
        self.registrations.push(Registration {
            provider,
            interface: decl.interface,
            impl_name: decl.impl_name,
            handler,
            supports_repo,
        });
    }

    /// Bind a consumer to an interface it declared consuming. This is the load-time
    /// resolution: the binding is the consume-grant the boundary check re-validates.
    pub fn bind_consumer(&mut self, consumer: CallContext, req: ConsumeRequirement) {
        self.bindings.push(Binding { consumer, req });
    }

    /// Set the rate limit for a consumer's use of an interface.
    pub fn set_rate_limit(
        &mut self,
        tenant: TenantId,
        consumer: impl Into<PluginId>,
        interface: impl Into<String>,
        limit: RateLimit,
    ) {
        self.limits.insert((tenant, consumer.into(), interface.into()), limit);
    }

    /// Resolve a consumer to a registry handle for an interface it consumes. The
    /// host performs this at load and hands the handle to the consumer. Returns
    /// `None` when the consumer is not enabled for its tenant or did not declare
    /// consuming the interface — no handle, no reach.
    pub fn resolve(&self, consumer: &CallContext, interface: &str) -> Option<RegistryHandle<'_>> {
        // Service composition is tenant-tier (X4); a shared-tier consumer gets no
        // registry handle (deployed shared-service brokering is X9b-2).
        let tenant = consumer.tenant()?;
        if !self.caps.is_enabled(tenant, &consumer.plugin) {
            return None;
        }
        let binding = self
            .bindings
            .iter()
            .find(|b| &b.consumer == consumer && b.req.interface == interface)?;
        Some(RegistryHandle {
            host: self,
            consumer: consumer.clone(),
            interface: interface.to_string(),
            cardinality: binding.req.cardinality,
        })
    }

    /// The registered providers of `interface` a consumer is bound to, as
    /// identity-only [`ProviderRef`]s with the **negotiated** version. Enumerates
    /// dynamically from the registry, so registering another provider makes it
    /// appear here with no change to the consumer.
    fn matching_providers(&self, consumer: &CallContext, interface: &str) -> Vec<ProviderRef> {
        let Some(tenant) = consumer.tenant() else {
            return Vec::new();
        };
        let Some(binding) = self
            .bindings
            .iter()
            .find(|b| &b.consumer == consumer && b.req.interface == interface)
        else {
            return Vec::new();
        };
        self.registrations
            .iter()
            .filter(|r| r.provider.tenant() == Some(tenant) && r.interface.name == interface)
            .filter_map(|r| {
                let negotiated = negotiate(&binding.req.req, r.interface.version)?;
                Some(ProviderRef {
                    plugin: r.provider.plugin.clone(),
                    interface: ServiceInterface::new(interface.to_string(), negotiated),
                    impl_name: r.impl_name.clone(),
                })
            })
            .collect()
    }

    /// The immutable audit log of every brokered call attempt (delivered or
    /// refused). The observable proof that calls are host-mediated.
    pub fn call_log(&self) -> Vec<BrokeredCall> {
        self.state.lock().expect("service host state").log.clone()
    }

    fn record(&self, call: BrokeredCall) {
        self.state.lock().expect("service host state").log.push(call);
    }

    /// Broker a cross-plugin call: capability + rate-limit checks at the boundary,
    /// then dispatch to the provider handler in the **provider's** context, and
    /// return only the normalized `service/result` value to the consumer.
    ///
    /// `now` is a logical timestamp (unix seconds) driving deterministic rate
    /// windows.
    pub fn invoke(
        &self,
        consumer: &CallContext,
        provider_id: &str,
        method: &str,
        args: &Value,
        now: u64,
    ) -> Result<Value, ServiceError> {
        // 0. Service composition is tenant-tier (X4/X9b): a shared-tier consumer
        //    (no tenant) cannot broker tenant-scoped service calls in X9b-1;
        //    deployed shared-service brokering is X9b-2. Treat it as not-enabled.
        let Some(tenant) = consumer.tenant() else {
            return Err(ServiceError::ConsumerNotEnabled {
                tenant: TenantId::new("<shared>"),
                consumer: consumer.plugin.clone(),
            });
        };

        // 1. Structural tenant isolation (X2): the consumer must be enabled for its
        //    tenant. A cross-tenant / uninstalled consumer is refused before any
        //    provider is even located.
        if !self.caps.is_enabled(tenant, &consumer.plugin) {
            self.record(BrokeredCall {
                tenant: tenant.clone(),
                consumer: consumer.plugin.clone(),
                provider: provider_id.to_string(),
                interface: String::new(),
                method: method.to_string(),
                outcome: CallOutcome::DeniedNotEnabled,
            });
            return Err(ServiceError::ConsumerNotEnabled {
                tenant: tenant.clone(),
                consumer: consumer.plugin.clone(),
            });
        }

        // 2. Locate a provider registration under this tenant + plugin id.
        let reg = self
            .registrations
            .iter()
            .find(|r| r.provider.plugin == provider_id && r.provider.tenant() == Some(tenant));
        let Some(reg) = reg else {
            self.record(BrokeredCall {
                tenant: tenant.clone(),
                consumer: consumer.plugin.clone(),
                provider: provider_id.to_string(),
                interface: String::new(),
                method: method.to_string(),
                outcome: CallOutcome::NoProvider,
            });
            return Err(ServiceError::NoProvider {
                provider: provider_id.to_string(),
                interface: String::new(),
            });
        };
        let interface_name = reg.interface.name.clone();

        // 3. Capability at the boundary: the consumer must have a binding consuming
        //    this interface, and the versions must negotiate (same major).
        let binding = self.bindings.iter().find(|b| {
            b.consumer.plugin == consumer.plugin
                && b.consumer.tenant() == Some(tenant)
                && b.req.interface == interface_name
        });
        let negotiated = binding.and_then(|b| negotiate(&b.req.req, reg.interface.version));
        let Some(negotiated) = negotiated else {
            self.record(BrokeredCall {
                tenant: tenant.clone(),
                consumer: consumer.plugin.clone(),
                provider: provider_id.to_string(),
                interface: interface_name.clone(),
                method: method.to_string(),
                outcome: CallOutcome::DeniedNotConsumed,
            });
            return Err(ServiceError::NotConsumed {
                consumer: consumer.plugin.clone(),
                interface: interface_name,
            });
        };
        let negotiated_str = format!("{interface_name}@{negotiated}");

        // 4. Rate limit at the boundary (fixed window, deterministic `now`).
        {
            let key = (
                tenant.clone(),
                consumer.plugin.clone(),
                interface_name.clone(),
            );
            if let Some(limit) = self.limits.get(&key) {
                let mut st = self.state.lock().expect("service host state");
                let w = st.windows.entry(key.clone()).or_insert(RateWindow {
                    start: now,
                    count: 0,
                });
                if now.saturating_sub(w.start) >= limit.window_secs {
                    w.start = now;
                    w.count = 0;
                }
                if w.count >= limit.max_calls {
                    st.log.push(BrokeredCall {
                        tenant: tenant.clone(),
                        consumer: consumer.plugin.clone(),
                        provider: provider_id.to_string(),
                        interface: negotiated_str.clone(),
                        method: method.to_string(),
                        outcome: CallOutcome::RateLimited,
                    });
                    return Err(ServiceError::RateLimited {
                        consumer: consumer.plugin.clone(),
                        interface: interface_name,
                    });
                }
                w.count += 1;
            }
        }

        // 5. Dispatch to the provider handler in the PROVIDER's context. The
        //    consumer never sees this context, so the provider's secrets stay the
        //    provider's.
        let handler = reg.handler.clone();
        let outcome = {
            let pctx = ProviderContext {
                caps: &self.caps,
                secrets: &self.secrets,
                provider: &reg.provider,
            };
            handler(&pctx, method, args)
        };

        // 6. Record the brokered hop and hand only the normalized value back.
        match outcome {
            Ok(value) => {
                self.record(BrokeredCall {
                    tenant: tenant.clone(),
                    consumer: consumer.plugin.clone(),
                    provider: provider_id.to_string(),
                    interface: negotiated_str,
                    method: method.to_string(),
                    outcome: CallOutcome::Delivered,
                });
                Ok(value)
            }
            Err(e) => {
                self.record(BrokeredCall {
                    tenant: tenant.clone(),
                    consumer: consumer.plugin.clone(),
                    provider: provider_id.to_string(),
                    interface: negotiated_str,
                    method: method.to_string(),
                    outcome: CallOutcome::ProviderFailed,
                });
                Err(ServiceError::ProviderError {
                    provider: provider_id.to_string(),
                    method: method.to_string(),
                    message: e.to_string(),
                })
            }
        }
    }
}

/// The registry handle a consumer receives — the plugin-layer analog of
/// [`cloud_providers::ProviderRegistry`]. It exposes enumeration
/// ([`providers`](RegistryHandle::providers)), runtime detection
/// ([`detect`](RegistryHandle::detect) — `forges.detect(repo)`), and brokered
/// invocation ([`invoke`](RegistryHandle::invoke)) — but **no** access to a
/// provider's handler or secrets.
pub struct RegistryHandle<'h> {
    host: &'h ServiceHost,
    consumer: CallContext,
    interface: String,
    cardinality: Cardinality,
}

impl<'h> RegistryHandle<'h> {
    /// The consumer's declared cardinality for this interface.
    pub fn cardinality(&self) -> Cardinality {
        self.cardinality
    }

    /// The interface name this handle resolves.
    pub fn interface(&self) -> &str {
        &self.interface
    }

    /// All registered providers of the interface, enumerated dynamically. For
    /// cardinality `many` a consumer iterates all of these; the set grows the
    /// moment another provider registers, with no change to the consumer.
    pub fn providers(&self) -> Vec<ProviderRef> {
        self.host.matching_providers(&self.consumer, &self.interface)
    }

    /// The providers that support `repo` — `forges.detect(repo) → [provider…]`.
    /// Filters the registered providers by each one's declared `supportsRepo`
    /// predicate (host-mediated, mirroring `ProviderRegistry::detect`). A provider
    /// that declares no predicate is treated as supporting every repo.
    pub fn detect(&self, repo: &RepoRef) -> Vec<ProviderRef> {
        let bound = self.providers();
        self.host
            .registrations
            .iter()
            .filter(|r| {
                r.provider.tenant() == self.consumer.tenant() && r.interface.name == self.interface
            })
            .filter(|r| r.supports_repo.as_ref().map(|f| f(repo)).unwrap_or(true))
            .filter_map(|r| bound.iter().find(|p| p.plugin == r.provider.plugin).cloned())
            .collect()
    }

    /// Invoke a provider method through the host broker. The consumer receives only
    /// the normalized `service/result` value; the call is capability-checked and
    /// rate-limited by the host first.
    pub fn invoke(
        &self,
        provider: &str,
        method: &str,
        args: &Value,
        now: u64,
    ) -> Result<Value, ServiceError> {
        self.host.invoke(&self.consumer, provider, method, args, now)
    }
}

// ---------------------------------------------------------------------------
// `service/invoke` / `service/result` wire messages (unknown-field preserving).
// ---------------------------------------------------------------------------

/// The method of a brokered service call (broker → provider). Inside the host
/// it travels between worker threads; since protocol 1.6 the host also writes
/// it on its stdout when the provider is the **core** (a provider id starting
/// with [`CORE_PROVIDER_PREFIX`]), tagged with the consumer's tenant, and the
/// core answers with one [`SERVICE_RESULT_METHOD`] line.
pub const SERVICE_INVOKE_METHOD: &str = "service/invoke";
/// The reply to a [`SERVICE_INVOKE_METHOD`] (provider → broker).
pub const SERVICE_RESULT_METHOD: &str = "service/result";

/// The prefix of a provider id the **core** implements (protocol 1.6,
/// `specs/Plugin-Framework.md` § Services and Composition, "Core providers"):
/// `core:github` is the server's own `forge.provider` for GitHub. No plugin id
/// can take it, since a plugin id never contains `:` (it prefixes every
/// contribution id as `<plugin>:<contribution>`).
pub const CORE_PROVIDER_PREFIX: &str = "core:";

/// [`ServiceResultParams::code`]: the consumer may not call this provider (it
/// does not consume the interface at the required minor, or is not enabled
/// for the tenant that asked).
pub const SERVICE_ERROR_NOT_GRANTED: &str = "not-granted";
/// [`ServiceResultParams::code`]: the call came from a shared-tier execution;
/// a core provider answers tenant-tier consumers only.
pub const SERVICE_ERROR_SHARED_TIER: &str = "shared-tier";
/// [`ServiceResultParams::code`]: no such provider, or no core provider of
/// that id is configured on this server.
pub const SERVICE_ERROR_NO_PROVIDER: &str = "no-provider";
/// [`ServiceResultParams::code`]: the call is malformed (no plugin, an
/// interface or arguments the provider cannot read).
pub const SERVICE_ERROR_INVALID: &str = "invalid";
/// [`ServiceResultParams::code`]: the provider does not implement this method
/// (a capability flag says so beforehand).
pub const SERVICE_ERROR_UNSUPPORTED: &str = "unsupported";
/// [`ServiceResultParams::code`]: the forge does not know the repository, or
/// the provider's credential cannot see it.
pub const SERVICE_ERROR_NOT_FOUND: &str = "not-found";
/// [`ServiceResultParams::code`]: the forge's rate limit is exhausted; the
/// message says until when.
pub const SERVICE_ERROR_RATE_LIMITED: &str = "rate-limited";
/// [`ServiceResultParams::code`]: the forge refused the provider's credential.
pub const SERVICE_ERROR_UNAUTHORIZED: &str = "unauthorized";
/// [`ServiceResultParams::code`]: the forge did not answer usefully this time
/// (a 5xx, a 502 the provider could not split away, a network failure), or the
/// core did not answer in time.
pub const SERVICE_ERROR_UNAVAILABLE: &str = "unavailable";
/// [`ServiceResultParams::code`]: any other failure.
pub const SERVICE_ERROR_FAILED: &str = "failed";

/// `service/invoke` — broker → provider. Carries the negotiated interface string,
/// the method, and JSON args. The `#[serde(flatten)] extra` catch-all preserves
/// unknown fields a newer-minor peer may send.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ServiceInvokeParams {
    pub request_id: String,
    /// The negotiated interface (`name@major.minor`).
    pub interface: String,
    pub method: String,
    pub args: Value,
    /// (1.6) The consumer plugin that called: set on a call the host sends to
    /// the core, which checks it against the tenant's `hello`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    /// (1.6) The provider called (`core:github`): set on a call the host sends
    /// to the core.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `service/result` — provider → broker. Exactly one of `value` / `error` is set.
/// Unknown fields are preserved.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ServiceResultParams {
    pub request_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// (1.6) The calling plugin, echoed by the core.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    /// (1.6) Why the call failed, beside `error`: [`SERVICE_ERROR_NOT_FOUND`]
    /// and the other `SERVICE_ERROR_*` codes. A later minor may add codes,
    /// which a reader treats as [`SERVICE_ERROR_FAILED`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ServiceResultParams {
    /// A successful answer to `request_id` from the core, for `plugin`.
    pub fn answered(request_id: &str, plugin: Option<&str>, value: Value) -> Self {
        Self {
            request_id: request_id.to_string(),
            value: Some(value),
            error: None,
            plugin: plugin.map(str::to_string),
            code: None,
            extra: Map::new(),
        }
    }

    /// A refusal or failure with `code` and a message for a person.
    pub fn refused(
        request_id: &str,
        plugin: Option<&str>,
        code: &str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            request_id: request_id.to_string(),
            value: None,
            error: Some(message.into()),
            plugin: plugin.map(str::to_string),
            code: Some(code.to_string()),
            extra: Map::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_versioned_interfaces_and_reqs() {
        let i = ServiceInterface::parse("forge.provider@1.2").unwrap();
        assert_eq!(i.name, "forge.provider");
        assert_eq!(i.version, InterfaceVersion::new(1, 2));
        assert_eq!(i.as_string(), "forge.provider@1.2");
        // bare major defaults minor 0; bare name defaults 1.0
        assert_eq!(
            ServiceInterface::parse("ci.provider@2").unwrap().version,
            InterfaceVersion::new(2, 0)
        );
        assert_eq!(
            ServiceInterface::parse("x").unwrap().version,
            InterfaceVersion::new(1, 0)
        );

        assert_eq!(VersionReq::parse("^1").unwrap(), VersionReq::Caret(1));
        assert_eq!(
            VersionReq::parse("1.3").unwrap(),
            VersionReq::AtLeast { major: 1, minor: 3 }
        );
    }

    #[test]
    fn negotiate_same_major_agrees_on_lower_minor_and_rejects_cross_major() {
        // Caret accepts any minor → speak the provider's minor.
        assert_eq!(
            negotiate(&VersionReq::Caret(1), InterfaceVersion::new(1, 4)),
            Some(InterfaceVersion::new(1, 4))
        );
        // AtLeast{1,2} vs provider 1.5 → agree on the consumer's 2 (down-negotiate).
        assert_eq!(
            negotiate(
                &VersionReq::AtLeast { major: 1, minor: 2 },
                InterfaceVersion::new(1, 5)
            ),
            Some(InterfaceVersion::new(1, 2))
        );
        // AtLeast{1,4} vs provider 1.2 → provider too old for a required minor.
        assert_eq!(
            negotiate(
                &VersionReq::AtLeast { major: 1, minor: 4 },
                InterfaceVersion::new(1, 2)
            ),
            None
        );
        // Different major → incompatible.
        assert_eq!(
            negotiate(&VersionReq::Caret(1), InterfaceVersion::new(2, 0)),
            None
        );
    }

    #[test]
    fn parses_manifest_provides_and_consumes() {
        let manifest = json!({
            "consumes": [
                { "interface": "forge.provider", "version": "^1", "cardinality": "many" },
                { "interface": "ci.provider", "version": "1.1", "cardinality": "one" }
            ],
            "provides": [
                { "interface": "forge.provider", "version": "1.2", "impl": "GithubForge" }
            ]
        });
        let consumes = parse_consumes(&manifest);
        assert_eq!(consumes.len(), 2);
        assert_eq!(consumes[0].interface, "forge.provider");
        assert_eq!(consumes[0].req, VersionReq::Caret(1));
        assert_eq!(consumes[0].cardinality, Cardinality::Many);
        assert_eq!(consumes[1].cardinality, Cardinality::One);

        let provides = parse_provides(&manifest);
        assert_eq!(provides.len(), 1);
        assert_eq!(provides[0].interface.as_string(), "forge.provider@1.2");
        assert_eq!(provides[0].impl_name, "GithubForge");
    }

    #[test]
    fn service_wire_messages_preserve_unknown_fields() {
        // A newer-minor provider adds fields the older host does not model; they
        // must survive a deserialize/serialize round-trip untouched.
        let raw = json!({
            "requestId": "r1",
            "interface": "forge.provider@1.3",
            "method": "listOpenPRs",
            "args": { "repo": "core" },
            "traceparent": "00-abc",       // unknown, newer-minor field
            "budgetMs": 250                 // unknown, newer-minor field
        });
        let parsed: ServiceInvokeParams = serde_json::from_value(raw.clone()).unwrap();
        assert!(parsed.extra.contains_key("traceparent"));
        assert!(parsed.extra.contains_key("budgetMs"));
        let round = serde_json::to_value(&parsed).unwrap();
        assert_eq!(round, raw);

        let res_raw = json!({
            "requestId": "r1",
            "value": { "openPrs": 3 },
            "servedFromCache": true         // unknown, preserved
        });
        let res: ServiceResultParams = serde_json::from_value(res_raw.clone()).unwrap();
        assert!(res.extra.contains_key("servedFromCache"));
        assert_eq!(serde_json::to_value(&res).unwrap(), res_raw);
    }
}

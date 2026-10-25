// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable-Execution-State-and-HA **M10**: multi-tenant executor isolation
//! posture (advisory + conservative defaults).
//!
//! Per product direction
//! (`specs/Durable-Execution-State-and-HA.md` §4, "Multi-tenant
//! executors: isolation is a deployment choice"), the OPEN software does
//! **not** force a hard boundary between tenants on a shared executor. It
//! instead:
//!
//! 1. **Defaults conservatively.** For *mutually-untrusted* tenants
//!    sharing physical capacity the shipped default is a **strong
//!    per-session boundary**: a fresh VM/microVM per session, with NO
//!    writable caches, home directories, agent configuration, process/IPC
//!    namespaces, or credential files persisting across tenants, and
//!    per-session credentials delivered *after* placement and destroyed at
//!    teardown. This is what [`SessionIsolationConfig::default`] yields, so
//!    a deployment that configures *nothing* gets the isolated boundary for
//!    untrusted tenants.
//! 2. **Lets the operator relax it knowingly.** An operator who knows their
//!    executors only ever run trusted, same-org work may share a bare
//!    executor OS across teams for efficiency. That is gated behind the
//!    explicit [`SessionIsolationConfig::allow_cross_tenant_bare_executor_sharing`]
//!    setting (env `AH_ALLOW_CROSS_TENANT_BARE_EXECUTOR_SHARING=1`). When it
//!    is enabled AND a session would actually co-tenant mutually-untrusted
//!    tenants on a bare executor, the documented [`CO_TENANCY_WARNING`] is
//!    emitted to the log AND the durable audit facility. It is **never** the
//!    silent default.
//! 3. **Always labels.** Local disks/snapshots are tenant-labelled and
//!    encrypted, and a per-session egress policy is recorded. These are on
//!    by default regardless of the sharing knob, so an operator opting into
//!    a weaker posture does so knowingly and the co-tenancy risk is
//!    documented on every lease.
//!
//! The **hosted/managed** non-negotiable policy (mandatory per-session
//! microVM, dedicated regulated pools) is a separate platform concern and is
//! NOT implemented here — that would remove the operator's freedom this
//! module deliberately preserves.

use std::collections::BTreeMap;

use ah_local_db::{AnyPool, AuditEventStore, CreateAuditEventParams, FsOperation};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

/// The reserved lease-tag / attribute key carrying the tenant label every
/// AH-created executor resource is stamped with. Always present (labeling is
/// on by default) so disks/snapshots/instances are attributable to a tenant.
pub const AH_TENANT_TAG: &str = "ah-tenant";
/// The reserved lease-tag key recording that the session's local disk /
/// snapshot is created encrypted-at-rest. Always present (encryption is on by
/// default).
pub const AH_DISK_ENCRYPTION_TAG: &str = "ah-disk-encryption";
/// The reserved lease-tag key recording the per-session egress policy in
/// effect. Always present (an explicit policy is recorded for every session).
pub const AH_EGRESS_POLICY_TAG: &str = "ah-egress-policy";
/// The reserved lease-tag key recording the isolation boundary the session
/// runs under (`per-session-fresh-boundary` | `shared-bare-executor`).
pub const AH_ISOLATION_BOUNDARY_TAG: &str = "ah-isolation-boundary";

/// Environment variable an operator sets to *explicitly* opt into sharing a
/// bare executor OS across teams (relaxing the conservative default). Any of
/// `1`/`true`/`yes`/`on` (case-insensitive) enables it.
pub const ENV_ALLOW_CROSS_TENANT_SHARING: &str = "AH_ALLOW_CROSS_TENANT_BARE_EXECUTOR_SHARING";
/// Environment variable overriding the default per-session egress policy
/// label. Defaults to [`DEFAULT_EGRESS_POLICY`].
pub const ENV_EGRESS_POLICY: &str = "AH_SESSION_EGRESS_POLICY";
/// Environment variable an operator sets to assert the trust relationship
/// between tenants sharing capacity. `same-org`/`trusted` asserts trusted
/// same-org work; anything else (including unset) means mutually untrusted —
/// the safe default. Only `same-org` + the sharing opt-in places a session on
/// a shared bare executor *without* the documented co-tenancy warning.
pub const ENV_TENANT_TRUST: &str = "AH_TENANT_TRUST";

/// The conservative default per-session egress policy label: deny by default,
/// allow only the AH control/enrollment plane. Operators override it with
/// [`ENV_EGRESS_POLICY`].
pub const DEFAULT_EGRESS_POLICY: &str = "deny-by-default";

/// The documented co-tenancy warning emitted (log + audit) whenever an
/// operator has opted into cross-tenant bare-executor sharing AND a session is
/// actually placed so that mutually-untrusted tenants share a bare executor
/// OS. Mirrors the prose in
/// `specs/Durable-Execution-State-and-HA.md` §4.
pub const CO_TENANCY_WARNING: &str = "co-tenancy risk: cross-tenant bare-executor sharing is \
    enabled — sharing a bare executor across mutually-untrusted tenants exposes caches, home \
    dirs, leftover credentials, process/IPC namespaces, local disk/snapshots, and network egress \
    to co-tenants. This was explicitly opted into via \
    AH_ALLOW_CROSS_TENANT_BARE_EXECUTOR_SHARING; it is not the default.";

/// Operator-tunable session-isolation configuration.
///
/// [`SessionIsolationConfig::default`] is the **conservative posture**: a
/// fresh per-session boundary for untrusted tenants, with no cross-tenant
/// sharing. Labeling/encryption/egress recording are always on. The single
/// knob that weakens the boundary is
/// [`Self::allow_cross_tenant_bare_executor_sharing`], and it defaults to
/// `false`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionIsolationConfig {
    /// When `false` (the DEFAULT) mutually-untrusted tenants are NEVER placed
    /// on a shared bare executor OS — every session gets a fresh isolated
    /// boundary (a fresh VM/microVM or equivalently strong sandbox).
    ///
    /// When `true` the operator has explicitly accepted that bare-executor
    /// sharing across teams is acceptable for their (trusted, same-org)
    /// workloads; enabling it causes the documented [`CO_TENANCY_WARNING`] to
    /// be emitted whenever a session actually co-tenants untrusted tenants.
    pub allow_cross_tenant_bare_executor_sharing: bool,
    /// Tenant-label disks/snapshots/instances. Always `true` by default;
    /// surfaced as a field so it is explicit and testable.
    pub tenant_labeling: bool,
    /// Encrypt local disks/snapshots at rest. Always `true` by default.
    pub encrypt_local_disks: bool,
    /// The per-session egress policy label recorded on every lease.
    pub egress_policy: String,
}

impl Default for SessionIsolationConfig {
    fn default() -> Self {
        Self {
            // Conservative: NO cross-tenant bare-executor sharing.
            allow_cross_tenant_bare_executor_sharing: false,
            // Always-on labeling / encryption / egress recording.
            tenant_labeling: true,
            encrypt_local_disks: true,
            egress_policy: DEFAULT_EGRESS_POLICY.to_string(),
        }
    }
}

impl SessionIsolationConfig {
    /// Resolve the configuration from the deployment environment. The default
    /// (no env vars set) is the conservative posture; the relaxation knob is
    /// only flipped by the explicit [`ENV_ALLOW_CROSS_TENANT_SHARING`] var.
    pub fn from_env() -> Self {
        let allow = std::env::var(ENV_ALLOW_CROSS_TENANT_SHARING)
            .ok()
            .map(|v| is_truthy(&v))
            .unwrap_or(false);
        let egress_policy = std::env::var(ENV_EGRESS_POLICY)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_EGRESS_POLICY.to_string());
        Self {
            allow_cross_tenant_bare_executor_sharing: allow,
            tenant_labeling: true,
            encrypt_local_disks: true,
            egress_policy,
        }
    }

    /// Resolve the [`TenantTrust`] from the deployment environment
    /// ([`ENV_TENANT_TRUST`]). Defaults to [`TenantTrust::MutuallyUntrusted`].
    pub fn resolved_tenant_trust(&self) -> TenantTrust {
        match std::env::var(ENV_TENANT_TRUST)
            .ok()
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("same-org") | Some("same_org") | Some("trusted") => TenantTrust::TrustedSameOrg,
            _ => TenantTrust::MutuallyUntrusted,
        }
    }
}

fn is_truthy(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// The trust relationship between the tenant a session belongs to and the
/// other tenants whose sessions may co-reside on the same physical capacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TenantTrust {
    /// Tenants are mutually untrusted (the default assumption). The
    /// conservative per-session boundary applies and bare-executor sharing is
    /// refused unless the operator explicitly opted in.
    #[default]
    MutuallyUntrusted,
    /// The operator has asserted these tenants are trusted same-org work.
    /// Bare-executor sharing is *permitted* only with this AND the explicit
    /// config knob.
    TrustedSameOrg,
}

/// The isolation boundary a session will run under, decided by
/// [`decide_isolation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IsolationBoundary {
    /// A fresh VM/microVM (or equivalently strong sandbox) per session: no
    /// cross-tenant writable caches, home dirs, agent config, process/IPC
    /// namespaces, or persisted credential files. The conservative default
    /// for untrusted tenants.
    PerSessionFreshBoundary,
    /// A bare executor OS shared across tenants. Only reachable when the
    /// operator explicitly opted in AND asserted same-org trust.
    SharedBareExecutor,
}

impl IsolationBoundary {
    /// Stable tag/attribute string.
    pub fn as_str(self) -> &'static str {
        match self {
            IsolationBoundary::PerSessionFreshBoundary => "per-session-fresh-boundary",
            IsolationBoundary::SharedBareExecutor => "shared-bare-executor",
        }
    }

    /// `true` when this boundary guarantees no tenant state persists across
    /// sessions on the same host (a fresh boundary per session).
    pub fn is_fresh_per_session(self) -> bool {
        matches!(self, IsolationBoundary::PerSessionFreshBoundary)
    }
}

/// The resolved isolation decision for one session placement, including the
/// always-on labeling that is stamped onto the lease + substrate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsolationDecision {
    /// The boundary the session runs under.
    pub boundary: IsolationBoundary,
    /// `true` when this decision results in co-tenancy of mutually-untrusted
    /// tenants on a bare executor (so the documented warning was emitted).
    pub co_tenancy_warned: bool,
    /// The tenant label stamped onto disks/snapshots/instances.
    pub tenant_label: String,
    /// Whether the local disk/snapshot is created encrypted-at-rest.
    pub encrypt_local_disks: bool,
    /// The per-session egress policy recorded.
    pub egress_policy: String,
}

impl IsolationDecision {
    /// Build the always-on labeling tag map to merge into the substrate
    /// create request (tenant label, disk encryption, egress policy, boundary).
    pub fn labeling_tags(&self) -> BTreeMap<String, String> {
        let mut tags = BTreeMap::new();
        tags.insert(AH_TENANT_TAG.to_string(), self.tenant_label.clone());
        tags.insert(
            AH_DISK_ENCRYPTION_TAG.to_string(),
            if self.encrypt_local_disks {
                "on"
            } else {
                "off"
            }
            .to_string(),
        );
        tags.insert(AH_EGRESS_POLICY_TAG.to_string(), self.egress_policy.clone());
        tags.insert(
            AH_ISOLATION_BOUNDARY_TAG.to_string(),
            self.boundary.as_str().to_string(),
        );
        tags
    }

    /// Serialize the decision into the lease `attributes` JSON object so the
    /// posture is durably recorded on every session and queryable later. The
    /// returned value is a JSON object that the launcher merges into the
    /// lease's `attributes`.
    pub fn to_attributes_json(&self) -> serde_json::Value {
        serde_json::json!({
            "isolation": {
                "boundary": self.boundary.as_str(),
                "tenant_label": self.tenant_label,
                "encrypt_local_disks": self.encrypt_local_disks,
                "egress_policy": self.egress_policy,
                "co_tenancy_warned": self.co_tenancy_warned,
            }
        })
    }
}

/// Decide the isolation boundary for a session placement given the operator
/// config and the trust relationship of the tenants that may share capacity.
///
/// The decision rules implement the product direction exactly:
///
/// - **Default / untrusted:** if the tenants are mutually untrusted (the
///   default), the boundary is always [`IsolationBoundary::PerSessionFreshBoundary`]
///   UNLESS the operator has explicitly opted into bare-executor sharing.
/// - **Explicit opt-in:** a [`IsolationBoundary::SharedBareExecutor`] is only
///   ever returned when BOTH
///   [`SessionIsolationConfig::allow_cross_tenant_bare_executor_sharing`] is
///   `true` AND the operator asserted [`TenantTrust::TrustedSameOrg`] for
///   trusted work, OR when the opt-in is set and the operator knowingly shares
///   untrusted tenants — in the latter case the documented
///   [`CO_TENANCY_WARNING`] is emitted to log + audit.
///
/// `tenant_label` is the tenant id (or team id) the disks/snapshots/instances
/// are labelled with.
pub fn decide_isolation(
    config: &SessionIsolationConfig,
    trust: TenantTrust,
    tenant_label: &str,
) -> IsolationDecision {
    // Labeling is on by default and turning it off is not a supported
    // weakening, so we always keep an attributable tenant label.
    let _ = config.tenant_labeling;
    let label = tenant_label.to_string();

    // Default conservative boundary: a fresh per-session boundary.
    let mut boundary = IsolationBoundary::PerSessionFreshBoundary;
    let mut co_tenancy_warned = false;

    if config.allow_cross_tenant_bare_executor_sharing {
        // The operator explicitly opted in. Bare-executor sharing is now
        // permitted. Whether this co-tenants *untrusted* tenants (and thus
        // requires the documented warning) depends on the asserted trust.
        boundary = IsolationBoundary::SharedBareExecutor;
        match trust {
            TenantTrust::TrustedSameOrg => {
                info!(
                    boundary = boundary.as_str(),
                    tenant = %label,
                    "M10: cross-tenant bare-executor sharing enabled for trusted same-org work \
                     (operator opt-in)"
                );
            }
            TenantTrust::MutuallyUntrusted => {
                co_tenancy_warned = true;
            }
        }
    }

    IsolationDecision {
        boundary,
        co_tenancy_warned,
        tenant_label: label,
        encrypt_local_disks: config.encrypt_local_disks,
        egress_policy: config.egress_policy.clone(),
    }
}

/// The deployment mode the executor fleet runs in.
///
/// In **self-hosted** mode the operator keeps the freedom this module preserves
/// (the relaxation knob can place trusted same-org work on a shared bare
/// executor). In **hosted** (Agent Harbor managed multi-tenant) mode that
/// freedom is removed: the per-session fresh boundary is MANDATORY and the
/// relaxed sharing option is unavailable, because the hosted platform serves
/// mutually-untrusted tenants by definition (M15
/// `hosted_untrusted_tenants_never_share_bare_executor`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeploymentMode {
    /// Operator-run fleet; the relaxation knob applies.
    #[default]
    SelfHosted,
    /// Agent Harbor hosted multi-tenant; per-session fresh boundary is forced.
    Hosted,
}

impl DeploymentMode {
    /// Resolve from the environment. Hosted mode is signalled by
    /// `AH_DEPLOYMENT_MODE=hosted` (or the platform's `AH_HOSTED=1`).
    pub fn from_env() -> Self {
        let explicit =
            std::env::var("AH_DEPLOYMENT_MODE").ok().map(|v| v.trim().to_ascii_lowercase());
        if explicit.as_deref() == Some("hosted") {
            return DeploymentMode::Hosted;
        }
        if std::env::var("AH_HOSTED").ok().map(|v| is_truthy(&v)).unwrap_or(false) {
            return DeploymentMode::Hosted;
        }
        DeploymentMode::SelfHosted
    }

    /// Whether the relaxed cross-tenant bare-executor sharing option is available
    /// at all. It is UNAVAILABLE in hosted mode.
    pub fn relaxed_sharing_available(self) -> bool {
        matches!(self, DeploymentMode::SelfHosted)
    }
}

/// Decide the isolation boundary, honouring the deployment mode.
///
/// In hosted mode this ALWAYS returns [`IsolationBoundary::PerSessionFreshBoundary`]
/// regardless of the config knob or asserted trust — two mutually-untrusted
/// tenants therefore always get a fresh per-session VM/microVM and never share a
/// bare executor. In self-hosted mode it delegates to [`decide_isolation`] so the
/// operator's freedom is preserved.
pub fn decide_isolation_for_mode(
    mode: DeploymentMode,
    config: &SessionIsolationConfig,
    trust: TenantTrust,
    tenant_label: &str,
) -> IsolationDecision {
    if mode == DeploymentMode::Hosted {
        // Hosted mode: the relaxation knob is INERT — force the fresh boundary.
        if config.allow_cross_tenant_bare_executor_sharing {
            warn!(
                tenant = %tenant_label,
                "hosted mode: ignoring AH_ALLOW_CROSS_TENANT_BARE_EXECUTOR_SHARING — \
                 per-session fresh boundary is mandatory for untrusted tenants"
            );
        }
        return IsolationDecision {
            boundary: IsolationBoundary::PerSessionFreshBoundary,
            co_tenancy_warned: false,
            tenant_label: tenant_label.to_string(),
            encrypt_local_disks: config.encrypt_local_disks,
            egress_policy: config.egress_policy.clone(),
        };
    }
    decide_isolation(config, trust, tenant_label)
}

/// A short-lived per-session access capability minted AFTER placement and bound
/// to a single session. The hosted platform grants a session access through THIS
/// capability — never through the executor host's long-lived machine identity —
/// so a leaked/abused executor identity cannot be replayed to reach another
/// tenant's session, and the capability expires quickly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCapability {
    /// The session this capability authorizes (and only this session).
    pub session_id: String,
    /// The tenant the session belongs to.
    pub org_id: String,
    /// Opaque high-entropy token bytes (hex). Single-session scoped.
    pub token: String,
    /// Unix seconds when the capability was issued.
    pub issued_at: i64,
    /// Unix seconds when the capability expires (short TTL).
    pub expires_at: i64,
}

/// Maximum lifetime of a session capability. Deliberately short so a capability
/// cannot serve as a durable machine credential.
pub const SESSION_CAPABILITY_TTL_SECS: i64 = 900; // 15 minutes

impl SessionCapability {
    /// Mint a fresh, short-lived capability for a session at `now` (unix secs).
    /// The token is 256 bits of randomness; the capability is NOT derived from
    /// any executor/machine identity.
    pub fn mint(session_id: &str, org_id: &str, now: i64) -> Self {
        use rand_core::{OsRng, RngCore};
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        let token = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        Self {
            session_id: session_id.to_string(),
            org_id: org_id.to_string(),
            token,
            issued_at: now,
            expires_at: now + SESSION_CAPABILITY_TTL_SECS,
        }
    }

    /// Whether this capability is valid for `session_id` at `now`: it must match
    /// the session, be unexpired, and (crucially) NOT be a long-lived identity.
    pub fn authorizes(&self, session_id: &str, now: i64) -> bool {
        self.session_id == session_id && now < self.expires_at && !self.is_long_lived()
    }

    /// A capability whose lifetime exceeds the short-TTL bound is treated as a
    /// long-lived (machine-identity-like) credential and is REJECTED — session
    /// access must use a short-lived capability, never a durable identity.
    pub fn is_long_lived(&self) -> bool {
        self.expires_at - self.issued_at > SESSION_CAPABILITY_TTL_SECS
    }
}

/// Emit the documented co-tenancy warning to the log AND the durable audit
/// facility. Returns the audit reason string actually recorded so callers /
/// tests can assert on it. A best-effort audit insert: a DB error is logged
/// but never fails the launch (the log warning always fires).
pub async fn emit_co_tenancy_warning(
    pool: &AnyPool,
    session_id: &str,
    tenant_label: &str,
) -> String {
    // Always fire the structured log warning.
    warn!(
        session = %session_id,
        tenant = %tenant_label,
        "{CO_TENANCY_WARNING}"
    );

    // Persist to the durable audit facility so it survives process restarts
    // and shows up in `ah agent audit list`. Best-effort: never fail launch.
    let tenant = ah_local_db::TenantContext::default();
    let store = AuditEventStore::new(pool, &tenant);
    let now = chrono::Utc::now().timestamp();
    let params = CreateAuditEventParams {
        session_id: Some(session_id.to_string()),
        timestamp: now,
        // Co-tenancy is a network/sharing security posture event; use a
        // dedicated typed `Other` so it is filterable.
        event_type: ah_local_db::AuditEventType::Other("co_tenancy_warning".to_string()),
        path: format!("executor://shared-bare/{tenant_label}"),
        operation: FsOperation::Other("co_tenant".to_string()),
        pid: std::process::id() as i64,
        // `allowed=true`: the operator opted in, so the sharing is permitted —
        // but it is recorded as a warned, security-relevant event.
        allowed: true,
        reason: Some(CO_TENANCY_WARNING.to_string()),
        details: Some(serde_json::json!({
            "tenant": tenant_label,
            "session_id": session_id,
            "config": ENV_ALLOW_CROSS_TENANT_SHARING,
        })),
    };
    if let Err(e) = store.create(&params).await {
        warn!(error = %e, "M10: failed to persist co-tenancy audit event (log warning still fired)");
    }
    CO_TENANCY_WARNING.to_string()
}

/// Record that a session's per-session credentials were destroyed at teardown
/// (M10: "per-session credentials delivered after placement and destroyed at
/// teardown"). The credential material itself (the bootstrap JWT delivered to
/// the placed VM, plus any in-guest credential files) is destroyed when the VM
/// is reaped; this records that destruction as a durable, queryable audit step
/// so the teardown half of the per-session-credential lifecycle is observable.
/// Best-effort: a DB error never fails teardown.
pub async fn record_credential_teardown(pool: &AnyPool, session_id: &str, tenant_label: &str) {
    info!(
        session = %session_id,
        tenant = %tenant_label,
        "M10: per-session credentials destroyed at teardown"
    );
    let tenant = ah_local_db::TenantContext::default();
    let store = AuditEventStore::new(pool, &tenant);
    let now = chrono::Utc::now().timestamp();
    let params = CreateAuditEventParams {
        session_id: Some(session_id.to_string()),
        timestamp: now,
        event_type: ah_local_db::AuditEventType::Other("session_credential_teardown".to_string()),
        path: format!("session://{session_id}/credentials"),
        operation: FsOperation::Delete,
        pid: std::process::id() as i64,
        allowed: true,
        reason: Some("per-session credentials destroyed at teardown".to_string()),
        details: Some(serde_json::json!({
            "tenant": tenant_label,
            "session_id": session_id,
        })),
    };
    if let Err(e) = store.create(&params).await {
        warn!(error = %e, "M10: failed to persist credential-teardown audit event");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn default_config_is_conservative() {
        let c = SessionIsolationConfig::default();
        assert!(
            !c.allow_cross_tenant_bare_executor_sharing,
            "default MUST NOT allow cross-tenant bare-executor sharing"
        );
        assert!(c.tenant_labeling, "labeling on by default");
        assert!(c.encrypt_local_disks, "disk encryption on by default");
        assert_eq!(c.egress_policy, DEFAULT_EGRESS_POLICY);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn default_untrusted_gets_fresh_per_session_boundary() {
        let c = SessionIsolationConfig::default();
        let d = decide_isolation(&c, TenantTrust::MutuallyUntrusted, "tenant-a");
        assert_eq!(d.boundary, IsolationBoundary::PerSessionFreshBoundary);
        assert!(d.boundary.is_fresh_per_session());
        assert!(!d.co_tenancy_warned);
        // Always-on labeling present.
        let tags = d.labeling_tags();
        assert_eq!(
            tags.get(AH_TENANT_TAG).map(String::as_str),
            Some("tenant-a")
        );
        assert_eq!(
            tags.get(AH_DISK_ENCRYPTION_TAG).map(String::as_str),
            Some("on")
        );
        assert_eq!(
            tags.get(AH_EGRESS_POLICY_TAG).map(String::as_str),
            Some(DEFAULT_EGRESS_POLICY)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn relaxed_untrusted_warns() {
        let c = SessionIsolationConfig {
            allow_cross_tenant_bare_executor_sharing: true,
            ..SessionIsolationConfig::default()
        };
        let d = decide_isolation(&c, TenantTrust::MutuallyUntrusted, "tenant-a");
        assert_eq!(d.boundary, IsolationBoundary::SharedBareExecutor);
        assert!(d.co_tenancy_warned, "untrusted + opt-in MUST warn");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn relaxed_trusted_same_org_no_warn() {
        let c = SessionIsolationConfig {
            allow_cross_tenant_bare_executor_sharing: true,
            ..SessionIsolationConfig::default()
        };
        let d = decide_isolation(&c, TenantTrust::TrustedSameOrg, "tenant-a");
        assert_eq!(d.boundary, IsolationBoundary::SharedBareExecutor);
        assert!(
            !d.co_tenancy_warned,
            "trusted same-org sharing is the documented opt-in case"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn is_truthy_accepts_common_forms() {
        for v in ["1", "true", "TRUE", "Yes", "on"] {
            assert!(is_truthy(v), "{v} should be truthy");
        }
        for v in ["0", "false", "no", "off", ""] {
            assert!(!is_truthy(v), "{v} should be falsy");
        }
    }

    /// M15: in hosted mode two mutually-untrusted tenants ALWAYS get a fresh
    /// per-session boundary; the relaxed self-hosted sharing knob is inert; and
    /// session access uses a short-lived capability, not a long-lived machine
    /// identity.
    #[test]
    #[serial_test::parallel(env)]
    fn hosted_untrusted_tenants_never_share_bare_executor() {
        // Even with the relaxation knob explicitly ON and "trusted same-org"
        // asserted, hosted mode forces the fresh per-session boundary for BOTH
        // tenants — neither can land on a shared bare executor.
        let relaxed = SessionIsolationConfig {
            allow_cross_tenant_bare_executor_sharing: true,
            ..SessionIsolationConfig::default()
        };
        for (tenant, trust) in [
            ("tenant-a", TenantTrust::MutuallyUntrusted),
            ("tenant-b", TenantTrust::MutuallyUntrusted),
            ("tenant-c", TenantTrust::TrustedSameOrg), // even an asserted-trust claim is ignored
        ] {
            let d = decide_isolation_for_mode(DeploymentMode::Hosted, &relaxed, trust, tenant);
            assert_eq!(
                d.boundary,
                IsolationBoundary::PerSessionFreshBoundary,
                "hosted mode MUST give {tenant} a fresh per-session boundary"
            );
            assert!(d.boundary.is_fresh_per_session());
            assert!(
                !d.co_tenancy_warned,
                "there is no co-tenancy in hosted mode — the boundary is fresh, not shared"
            );
            // No cross-tenant state persists: a fresh boundary stamps the tenant
            // label + on-disk encryption, and the boundary tag is the fresh one.
            let tags = d.labeling_tags();
            assert_eq!(
                tags.get(AH_ISOLATION_BOUNDARY_TAG).map(String::as_str),
                Some("per-session-fresh-boundary")
            );
            assert_eq!(tags.get(AH_TENANT_TAG).map(String::as_str), Some(tenant));
            assert_eq!(
                tags.get(AH_DISK_ENCRYPTION_TAG).map(String::as_str),
                Some("on")
            );
        }

        // The relaxed sharing option is UNAVAILABLE in hosted mode (but available
        // self-hosted — proving the gate is mode-based, not a blanket deny).
        assert!(!DeploymentMode::Hosted.relaxed_sharing_available());
        assert!(DeploymentMode::SelfHosted.relaxed_sharing_available());

        // Self-hosted with the knob CAN share (the freedom is preserved there) —
        // counter-proof that the hosted forcing above is genuinely mode-driven.
        let self_hosted = decide_isolation_for_mode(
            DeploymentMode::SelfHosted,
            &relaxed,
            TenantTrust::TrustedSameOrg,
            "tenant-a",
        );
        assert_eq!(self_hosted.boundary, IsolationBoundary::SharedBareExecutor);

        // Session access uses a SHORT-LIVED capability, not a long-lived machine
        // identity: it is scoped to one session, expires, and a capability whose
        // lifetime exceeds the short-TTL bound is rejected as long-lived.
        let now = 1_700_000_000;
        let cap = SessionCapability::mint("sess-1", "tenant-a", now);
        assert!(
            cap.authorizes("sess-1", now + 10),
            "fresh capability authorizes its session"
        );
        assert!(
            !cap.authorizes("sess-2", now + 10),
            "capability is scoped to ONE session"
        );
        assert!(
            !cap.authorizes("sess-1", now + SESSION_CAPABILITY_TTL_SECS + 1),
            "an expired capability does not authorize"
        );
        assert!(
            !cap.is_long_lived(),
            "a freshly minted capability is short-lived"
        );
        assert_eq!(cap.expires_at - cap.issued_at, SESSION_CAPABILITY_TTL_SECS);

        // A forged long-lived "capability" (machine-identity-like) is rejected.
        let forged = SessionCapability {
            session_id: "sess-1".into(),
            org_id: "tenant-a".into(),
            token: "deadbeef".into(),
            issued_at: now,
            expires_at: now + SESSION_CAPABILITY_TTL_SECS * 100, // long-lived
        };
        assert!(forged.is_long_lived());
        assert!(
            !forged.authorizes("sess-1", now + 10),
            "a long-lived (machine-identity-like) credential must NOT authorize session access"
        );
    }
}

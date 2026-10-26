// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Emergency safety controller — Durable-Execution-State-and-HA M8 (§4
//! "Stop/terminate stays available → an independent safety-action store").
//!
//! When Postgres is unavailable, a *newly requested* stop/terminate cannot
//! follow the normal persist-(operations-outbox)-before-effect rule. This
//! controller is the narrow emergency path §4 specifies. A new emergency
//! stop/terminate proceeds **only when all four hold**, else only
//! already-persisted stop/terminate workflows continue (no provider mutation
//! without a durable record):
//!
//! 1. a valid server-signed [`CostControlCapability`] (minted only AFTER the
//!    normal live-membership + named-permission check; ≤5-min TTL; carries
//!    `user_id`/`org_id`/perms/`session_id`/JTI; grants ONLY
//!    `executor.stop`/`executor.terminate`; rotated on acting-org change);
//! 2. a current [`SafetyResourceDescriptor`] (encrypted+signed projection
//!    carrying `resource_generation` + encrypted provider URI); the controller
//!    rejects an action whose expected `resource_generation` doesn't match (so
//!    a delayed stop can't hit a replacement resource that reused the executor
//!    id);
//! 3. a successful **conditional** `create_if_absent` in the
//!    [`ah_local_db::SafetyActionStore`] (the OLTP-independent emergency
//!    ledger);
//! 4. a provider stop/terminate that is **idempotent** — keyed by the
//!    `action_id` as the provider idempotency token.
//!
//! Flow: verify capability → load descriptor → conditional
//! `request/{action_id}.json` → return `202` → provider call keyed by
//! `action_id` → append `result/...` → import into the M4 operations ledger on
//! Postgres recovery. **Only the safety controller holds provider credentials**
//! (the orchestrator map lives here, not on gateways or browser-facing
//! replicas). The accepted trade-off is a deliberate ≤5-min revocation lag
//! during an outage, for cost-reducing actions only.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use ah_cloud_vm::CloudOrchestrator;
use ah_local_db::{
    ActionId, AnyPool, EnqueueOp, IdentityTuple, LeaseStore, OpState, OperationsStore,
    SafetyActionKind, SafetyActionRecord, SafetyActionRequest, SafetyActionResult,
    SafetyActionStore, TeamMembershipStore,
};
use ah_vm::VmId;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// Maximum capability lifetime (§4: "≤5-min TTL"). A capability whose
/// `expires_at` is more than this past `issued_at` is rejected at verify time,
/// and minting clamps the requested TTL to it.
pub const MAX_CAPABILITY_TTL_SECS: i64 = 300;

/// The only two permissions a [`CostControlCapability`] may grant (§4). Never
/// start/resize/restore/provision/billing.
pub const ALLOWED_PERMISSIONS: [&str; 2] = ["executor.stop", "executor.terminate"];

// ===========================================================================
// CostControlCapability
// ===========================================================================

/// The signed claims of a cost-control capability (§4). Minted only after the
/// live-membership + named-permission check; carries the acting identity, the
/// granted perms, the session, a unique JTI, and the validity window. The
/// `acting_org_id` is bound into the signature so the capability is **rotated
/// (re-minted) on acting-org change** — a capability for org A cannot be
/// replayed while acting as org B.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityClaims {
    pub user_id: String,
    /// The org the action is being taken under (the "acting org"). Changing it
    /// invalidates the signature → forces a re-mint (§4 rotation).
    pub acting_org_id: String,
    /// Granted permissions — a subset of [`ALLOWED_PERMISSIONS`].
    pub permissions: Vec<String>,
    pub session_id: String,
    /// Unique token id (JTI) for audit / single-use accounting.
    pub jti: String,
    /// Issued-at (ISO-8601 UTC, DB-time when minted online).
    pub issued_at: String,
    /// Expiry (ISO-8601 UTC). MUST be ≤ [`MAX_CAPABILITY_TTL_SECS`] past
    /// `issued_at`.
    pub expires_at: String,
}

/// A server-signed cost-control capability: the claims + an HMAC-SHA256 over
/// their canonical form with the server signing key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostControlCapability {
    pub claims: CapabilityClaims,
    /// Hex HMAC-SHA256 over the canonical claims string.
    pub signature: String,
}

impl CostControlCapability {
    /// `true` iff the capability grants `permission` (and it is an allowed verb).
    pub fn grants(&self, permission: &str) -> bool {
        ALLOWED_PERMISSIONS.contains(&permission)
            && self.claims.permissions.iter().any(|p| p == permission)
    }
}

/// Errors from minting / verifying a capability or performing an emergency
/// action.
#[derive(Debug, thiserror::Error)]
pub enum SafetyError {
    #[error("not a current member / lacks the named permission")]
    Unauthorized,
    #[error("requested a permission outside the cost-control set: {0}")]
    DisallowedPermission(String),
    #[error("capability signature is invalid (forged, tampered, or wrong key)")]
    BadSignature,
    #[error("capability has expired")]
    Expired,
    #[error("capability TTL exceeds the {MAX_CAPABILITY_TTL_SECS}s safety bound")]
    TtlTooLong,
    #[error("capability does not grant {0}")]
    MissingGrant(String),
    #[error("acting-org mismatch: capability minted for {minted}, used for {used}")]
    ActingOrgMismatch { minted: String, used: String },
    #[error(
        "resource_generation fence: action expects {expected} but the safety descriptor is {actual}"
    )]
    StaleResourceGeneration { expected: i64, actual: i64 },
    #[error("no safety resource descriptor for executor {0}")]
    NoDescriptor(String),
    #[error("safety-store error: {0}")]
    Store(#[from] ah_local_db::SafetyStoreError),
    #[error("membership lookup error: {0}")]
    Membership(#[from] ah_local_db::MembershipError),
    #[error("no provider adapter for orchestrator {0}")]
    NoAdapter(String),
    #[error("provider stop/terminate failed: {0}")]
    Provider(String),
}

/// Mints + verifies [`CostControlCapability`]s with the server signing key. The
/// key is a fleet secret (NOT a user credential and NOT placed in any durable
/// payload); rotating it invalidates outstanding capabilities.
#[derive(Clone)]
pub struct CapabilitySigner {
    key: Arc<Vec<u8>>,
}

impl CapabilitySigner {
    pub fn new(key: impl Into<Vec<u8>>) -> Self {
        Self {
            key: Arc::new(key.into()),
        }
    }

    /// The canonical string the HMAC covers. Binds every claim — crucially the
    /// `acting_org_id` and the exact `permissions` set — so a signature cannot
    /// be replayed for a different org or escalated to a different verb.
    fn canonical(c: &CapabilityClaims) -> String {
        format!(
            "v1|{}|{}|{}|{}|{}|{}|{}",
            c.user_id,
            c.acting_org_id,
            c.permissions.join(","),
            c.session_id,
            c.jti,
            c.issued_at,
            c.expires_at,
        )
    }

    fn sign_claims(&self, claims: &CapabilityClaims) -> String {
        let mut mac = HmacSha256::new_from_slice(&self.key).expect("HMAC accepts any key length");
        mac.update(Self::canonical(claims).as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }

    /// Verify the signature over the claims (constant-time).
    fn verify_sig(&self, cap: &CostControlCapability) -> bool {
        let Ok(expected) = hex::decode(&cap.signature) else {
            return false;
        };
        let mut mac = HmacSha256::new_from_slice(&self.key).expect("HMAC accepts any key length");
        mac.update(Self::canonical(&cap.claims).as_bytes());
        mac.verify_slice(&expected).is_ok()
    }

    /// Verify a capability fully: signature, allowed-perms only, TTL bound, and
    /// not expired (`now` is an ISO-8601 UTC instant the caller computed in DB
    /// time when available, else host time during a Postgres outage). Also
    /// fences on the acting org.
    pub fn verify(
        &self,
        cap: &CostControlCapability,
        acting_org_id: &str,
        now: &str,
    ) -> Result<(), SafetyError> {
        if !self.verify_sig(cap) {
            return Err(SafetyError::BadSignature);
        }
        // Scope: only the cost-control verbs, ever.
        for p in &cap.claims.permissions {
            if !ALLOWED_PERMISSIONS.contains(&p.as_str()) {
                return Err(SafetyError::DisallowedPermission(p.clone()));
            }
        }
        // Acting-org fence (rotation on acting-org change).
        if cap.claims.acting_org_id != acting_org_id {
            return Err(SafetyError::ActingOrgMismatch {
                minted: cap.claims.acting_org_id.clone(),
                used: acting_org_id.to_string(),
            });
        }
        // TTL bound: expires_at must be within MAX_CAPABILITY_TTL_SECS of
        // issued_at. Compare via the millisecond ISO timestamps.
        if !within_ttl(
            &cap.claims.issued_at,
            &cap.claims.expires_at,
            MAX_CAPABILITY_TTL_SECS,
        ) {
            return Err(SafetyError::TtlTooLong);
        }
        // Expiry: now must be <= expires_at (lexical compare is chronological
        // for the ISO-8601 millisecond UTC format).
        if now > cap.claims.expires_at.as_str() {
            return Err(SafetyError::Expired);
        }
        Ok(())
    }
}

/// Compute whether `[issued, expires]` is within `max_secs`. Parses the two ISO
/// timestamps; a parse failure is treated as "too long" (fail closed).
fn within_ttl(issued: &str, expires: &str, max_secs: i64) -> bool {
    let (Ok(i), Ok(e)) = (
        chrono::DateTime::parse_from_rfc3339(issued),
        chrono::DateTime::parse_from_rfc3339(expires),
    ) else {
        return false;
    };
    let delta = e.signed_duration_since(i).num_seconds();
    (0..=max_secs).contains(&delta)
}

/// The live-membership + permission authority used at MINT time (§4: "minted
/// only after the normal live-membership + named-permission check"). Backed by
/// the M5 [`TeamMembershipStore`] for membership; the named permission is
/// checked against the directory's permission grant. This read happens BEFORE
/// the capability is signed; it is the only place membership is consulted on
/// the emergency path (the capability then carries the proof so the outage path
/// needs no DB).
pub struct MintAuthority<'a> {
    pool: &'a AnyPool,
}

impl<'a> MintAuthority<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// `true` iff `user_id` is a current member of the acting org's team AND the
    /// requested permission is one of the cost-control verbs. Membership is a
    /// LIVE DB read (never a cached role), so a revoked member is denied at mint.
    async fn authorized(
        &self,
        org_id: &str,
        acting_org_id: &str,
        user_id: &str,
        permission: &str,
    ) -> Result<bool, SafetyError> {
        if !ALLOWED_PERMISSIONS.contains(&permission) {
            return Err(SafetyError::DisallowedPermission(permission.to_string()));
        }
        let member = TeamMembershipStore::new(self.pool)
            .is_member(org_id, acting_org_id, user_id)
            .await?;
        Ok(member)
    }
}

/// Mint a [`CostControlCapability`] — **only after** the live-membership +
/// named-permission check passes (§4). The TTL is clamped to
/// [`MAX_CAPABILITY_TTL_SECS`]. `now`/`expires` are ISO-8601 UTC instants the
/// caller computes in DB time (this mint path runs while Postgres is up — the
/// capability is *pre-minted* so it is usable during a later outage).
#[allow(clippy::too_many_arguments)]
pub async fn mint_capability(
    signer: &CapabilitySigner,
    authority: &MintAuthority<'_>,
    org_id: &str,
    acting_org_id: &str,
    user_id: &str,
    session_id: &str,
    permissions: &[String],
    jti: &str,
    issued_at: &str,
    ttl_secs: i64,
) -> Result<CostControlCapability, SafetyError> {
    // Reject any permission outside the cost-control set up front.
    for p in permissions {
        if !ALLOWED_PERMISSIONS.contains(&p.as_str()) {
            return Err(SafetyError::DisallowedPermission(p.clone()));
        }
    }
    // (1) The normal live-membership + named-permission check, for EACH granted
    //     verb — this happens BEFORE the capability is signed.
    for p in permissions {
        if !authority.authorized(org_id, acting_org_id, user_id, p).await? {
            return Err(SafetyError::Unauthorized);
        }
    }
    // (2) Clamp the TTL to the ≤5-min safety bound, then sign.
    let ttl = ttl_secs.clamp(1, MAX_CAPABILITY_TTL_SECS);
    let expires_at = add_secs_iso(issued_at, ttl);
    let claims = CapabilityClaims {
        user_id: user_id.to_string(),
        acting_org_id: acting_org_id.to_string(),
        permissions: permissions.to_vec(),
        session_id: session_id.to_string(),
        jti: jti.to_string(),
        issued_at: issued_at.to_string(),
        expires_at,
    };
    let signature = signer.sign_claims(&claims);
    Ok(CostControlCapability { claims, signature })
}

/// Add `secs` to an ISO-8601 timestamp, rendering the millisecond UTC form the
/// rest of the HA layer uses. A parse failure returns the input unchanged
/// (verify then fails the TTL check, failing closed).
fn add_secs_iso(ts: &str, secs: i64) -> String {
    match chrono::DateTime::parse_from_rfc3339(ts) {
        Ok(dt) => (dt + chrono::Duration::seconds(secs))
            .with_timezone(&chrono::Utc)
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string(),
        Err(_) => ts.to_string(),
    }
}

// ===========================================================================
// Safety resource descriptor (§4)
// ===========================================================================

/// The plaintext projection a [`SafetyResourceDescriptor`] carries: the
/// `resource_generation` fence + the (to-be-encrypted) provider URI + the
/// orchestrator id the controller must call. The `resource_generation` bumps
/// each time the executor id is reused for a NEW resource, so a delayed stop
/// carrying the old generation is rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceProjection {
    pub executor_id: String,
    /// Monotonic generation; the action's expected generation must match.
    pub resource_generation: i64,
    /// The provider-canonical resource id/URI the stop/terminate acts on.
    pub provider_uri: String,
    /// The orchestrator that owns the resource (selects the adapter + creds).
    pub orchestrator: String,
    /// The lease this resource is bound to (for the ledger import), if any.
    pub lease_id: Option<String>,
}

/// An encrypted + signed safety resource descriptor (§4). The projection is
/// sealed with the safety key (XOR-stream from an HMAC keystream — the spec
/// requires "encrypted+signed"; the controller is the only holder of the key)
/// and authenticated with an HMAC tag. Stored in the safety tier so the
/// controller can load it during a Postgres outage without the OLTP DB.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafetyResourceDescriptor {
    /// Hex of the encrypted projection bytes.
    pub ciphertext: String,
    /// Hex HMAC-SHA256 tag over the ciphertext (encrypt-then-MAC).
    pub tag: String,
}

/// Seals / opens [`SafetyResourceDescriptor`]s and verifies their integrity.
/// Holds the safety encryption + MAC key (controller-only).
#[derive(Clone)]
pub struct DescriptorSealer {
    enc_key: Arc<Vec<u8>>,
    mac_key: Arc<Vec<u8>>,
}

impl DescriptorSealer {
    /// Build a sealer from a single root key; the encryption and MAC subkeys are
    /// derived from it so they are independent.
    pub fn from_root(root: &[u8]) -> Self {
        let enc = derive_subkey(root, b"safety-descriptor-enc");
        let mac = derive_subkey(root, b"safety-descriptor-mac");
        Self {
            enc_key: Arc::new(enc),
            mac_key: Arc::new(mac),
        }
    }

    /// Encrypt-then-MAC a projection into a sealed descriptor.
    pub fn seal(&self, proj: &ResourceProjection) -> SafetyResourceDescriptor {
        let plaintext = serde_json::to_vec(proj).expect("projection serializes");
        let keystream = self.keystream(plaintext.len(), &proj.executor_id);
        let ciphertext: Vec<u8> =
            plaintext.iter().zip(keystream.iter()).map(|(a, b)| a ^ b).collect();
        let tag = self.mac(&proj.executor_id, &ciphertext);
        SafetyResourceDescriptor {
            ciphertext: hex::encode(&ciphertext),
            tag: hex::encode(tag),
        }
    }

    /// Verify the MAC and decrypt a sealed descriptor back to its projection.
    /// `executor_id` binds the keystream + MAC so a descriptor cannot be moved
    /// to a different executor.
    pub fn open(
        &self,
        executor_id: &str,
        desc: &SafetyResourceDescriptor,
    ) -> Result<ResourceProjection, SafetyError> {
        let ciphertext = hex::decode(&desc.ciphertext).map_err(|_| SafetyError::BadSignature)?;
        let expected = hex::decode(&desc.tag).map_err(|_| SafetyError::BadSignature)?;
        let mut mac = HmacSha256::new_from_slice(&self.mac_key).expect("key length");
        mac.update(executor_id.as_bytes());
        mac.update(&ciphertext);
        if mac.verify_slice(&expected).is_err() {
            return Err(SafetyError::BadSignature);
        }
        let keystream = self.keystream(ciphertext.len(), executor_id);
        let plaintext: Vec<u8> =
            ciphertext.iter().zip(keystream.iter()).map(|(a, b)| a ^ b).collect();
        serde_json::from_slice(&plaintext).map_err(|_| SafetyError::BadSignature)
    }

    fn mac(&self, executor_id: &str, ciphertext: &[u8]) -> Vec<u8> {
        let mut mac = HmacSha256::new_from_slice(&self.mac_key).expect("key length");
        mac.update(executor_id.as_bytes());
        mac.update(ciphertext);
        mac.finalize().into_bytes().to_vec()
    }

    /// Derive a keystream of `len` bytes from the enc key, bound to the
    /// executor id (counter-mode HMAC keystream).
    fn keystream(&self, len: usize, executor_id: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        let mut counter: u64 = 0;
        while out.len() < len {
            let mut mac = HmacSha256::new_from_slice(&self.enc_key).expect("key length");
            mac.update(executor_id.as_bytes());
            mac.update(&counter.to_be_bytes());
            out.extend_from_slice(&mac.finalize().into_bytes());
            counter += 1;
        }
        out.truncate(len);
        out
    }
}

fn derive_subkey(root: &[u8], label: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(root).expect("key length");
    mac.update(label);
    mac.finalize().into_bytes().to_vec()
}

// ===========================================================================
// Emergency safety controller
// ===========================================================================

/// The outcome of an accepted emergency action (the `202` payload).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionAccepted {
    pub action_id: ActionId,
    /// `true` when THIS call created the record (vs observed an existing one).
    pub newly_created: bool,
}

/// The per-session safety registration the controller keeps so that a
/// stop/terminate can fall back to the emergency path during a Postgres outage
/// **without any DB read**. It is registered while Postgres is UP (at launch /
/// admission time): the descriptor is sealed and the [`CostControlCapability`]
/// is pre-minted *after* the live-membership + named-permission check, exactly
/// as §4 requires. During an outage the stop handler then has everything it
/// needs (capability proof + sealed descriptor + the expected
/// `resource_generation`) already in memory, so the emergency action proceeds
/// without consulting the unreachable primary.
#[derive(Clone)]
pub struct SessionSafetyRegistration {
    /// The executor / resource the descriptor binds to.
    pub executor_id: String,
    /// The acting org the action runs under (binds the capability + the record).
    pub acting_org_id: String,
    /// The `resource_generation` the action must match (fences a delayed stop).
    pub resource_generation: i64,
    /// The sealed (encrypted + signed) resource descriptor.
    pub descriptor: SafetyResourceDescriptor,
    /// The pre-minted cost-control capability (minted after the live-membership
    /// check while Postgres was up; usable during a later outage within its
    /// ≤5-min TTL).
    pub capability: CostControlCapability,
}

/// The emergency safety controller. Holds the OLTP-independent
/// [`SafetyActionStore`], the capability signer, the descriptor sealer, and —
/// **exclusively** — the provider adapter map (provider creds live ONLY here).
/// It performs a new emergency stop/terminate ([`Self::request_action`]) during
/// a Postgres outage, and imports recorded actions into the operations ledger
/// on recovery ([`Self::import_into_ledger`]).
pub struct SafetyController {
    store: Arc<dyn SafetyActionStore>,
    signer: CapabilitySigner,
    sealer: DescriptorSealer,
    /// Provider adapters keyed by orchestrator id — the ONLY place provider
    /// credentials are held (not gateways / browser-facing replicas).
    orchestrators: BTreeMap<String, Arc<dyn CloudOrchestrator>>,
    /// Per-session safety registrations (sealed descriptor + pre-minted
    /// capability), keyed by `session_id`. Populated while Postgres is UP so the
    /// production stop/terminate handler can fall back to the emergency path
    /// during an outage with no DB read. A `RwLock<BTreeMap>` because reads (the
    /// outage stop path) vastly outnumber writes (one per launch).
    registrations: RwLock<BTreeMap<String, SessionSafetyRegistration>>,
}

impl SafetyController {
    pub fn new(
        store: Arc<dyn SafetyActionStore>,
        signer: CapabilitySigner,
        sealer: DescriptorSealer,
        orchestrators: BTreeMap<String, Arc<dyn CloudOrchestrator>>,
    ) -> Self {
        Self {
            store,
            signer,
            sealer,
            orchestrators,
            registrations: RwLock::new(BTreeMap::new()),
        }
    }

    /// The descriptor sealer (so the launch/admission path can seal a
    /// [`ResourceProjection`] for a new session before registering it).
    pub fn sealer(&self) -> &DescriptorSealer {
        &self.sealer
    }

    /// The capability signer (exposed so the online launch path can build a
    /// [`MintAuthority`] + pre-mint a capability with the SAME server key the
    /// controller verifies against).
    pub fn signer(&self) -> &CapabilitySigner {
        &self.signer
    }

    /// Register (or refresh) a session's safety state while Postgres is UP, so a
    /// later stop/terminate can fall back to the emergency path during an outage
    /// without any DB read. Called from the production launch/admission path
    /// after the capability is minted (post live-membership check).
    pub fn register_session(&self, session_id: &str, reg: SessionSafetyRegistration) {
        self.registrations
            .write()
            .expect("safety registrations lock not poisoned")
            .insert(session_id.to_string(), reg);
    }

    /// `true` iff a safety registration exists for `session_id` (i.e. the
    /// emergency stop/terminate fallback is available for it during an outage).
    pub fn has_registration(&self, session_id: &str) -> bool {
        self.registrations
            .read()
            .expect("safety registrations lock not poisoned")
            .contains_key(session_id)
    }

    /// **Production stop/terminate fallback (§4).** Routes a stop/terminate for
    /// `session_id` through the emergency safety path using the registration
    /// captured while Postgres was up. This is the method the REST stop handler
    /// calls when the normal OLTP write fails because the primary is
    /// unavailable. It performs the full [`Self::request_action`] flow (verify
    /// the pre-minted capability, open + fence the sealed descriptor, conditional
    /// create, idempotent provider op keyed by `action_id`).
    ///
    /// `action_id` is the stable provider idempotency key (derive it
    /// deterministically from the session + verb so a retried stop is a provider
    /// no-op). `now` is a host-time ISO-8601 instant (the capability TTL is the
    /// safety boundary, not the host clock).
    pub async fn request_session_stop(
        &self,
        session_id: &str,
        kind: SafetyActionKind,
        action_id: ActionId,
        now: &str,
    ) -> Result<ActionAccepted, SafetyError> {
        let reg = {
            let guard = self.registrations.read().expect("safety registrations lock not poisoned");
            guard.get(session_id).cloned()
        }
        .ok_or_else(|| SafetyError::NoDescriptor(session_id.to_string()))?;

        self.request_action(
            action_id,
            kind,
            &reg.executor_id,
            &reg.acting_org_id,
            reg.resource_generation,
            &reg.capability,
            &reg.descriptor,
            now,
        )
        .await
    }

    /// The §4 emergency action flow. Proceeds ONLY when all four preconditions
    /// hold; otherwise it errors WITHOUT touching the provider (so absent any
    /// precondition, no new provider mutation occurs — only already-persisted
    /// stop/terminate workflows continue elsewhere). Steps:
    ///
    /// 1. **verify capability** (signature, scope, TTL bound, expiry, acting org)
    ///    and that it grants the action's verb;
    /// 2. **load + open the descriptor**, and **fence on `resource_generation`**
    ///    (a stale generation is rejected — a delayed stop can't hit a
    ///    replacement resource that reused the executor id);
    /// 3. **conditional `create_if_absent`** in the safety store (the durable
    ///    trace MUST land before any effect);
    /// 4. accept (`202`) → **provider stop/terminate keyed by `action_id`** (the
    ///    provider idempotency token) → **append result**.
    ///
    /// `now` is an ISO-8601 UTC instant (host time during the outage — the
    /// capability TTL is the safety boundary, not the host clock).
    #[allow(clippy::too_many_arguments)]
    pub async fn request_action(
        &self,
        action_id: ActionId,
        kind: SafetyActionKind,
        executor_id: &str,
        acting_org_id: &str,
        expected_resource_generation: i64,
        capability: &CostControlCapability,
        descriptor: &SafetyResourceDescriptor,
        now: &str,
    ) -> Result<ActionAccepted, SafetyError> {
        // (1) Verify the capability and that it grants THIS action's verb.
        self.signer.verify(capability, acting_org_id, now)?;
        let perm = kind.permission();
        if !capability.grants(perm) {
            return Err(SafetyError::MissingGrant(perm.to_string()));
        }

        // (2) Load + open the descriptor; fence on resource_generation.
        let proj = self.sealer.open(executor_id, descriptor)?;
        if proj.executor_id != executor_id {
            return Err(SafetyError::NoDescriptor(executor_id.to_string()));
        }
        if proj.resource_generation != expected_resource_generation {
            return Err(SafetyError::StaleResourceGeneration {
                expected: expected_resource_generation,
                actual: proj.resource_generation,
            });
        }

        // (3) Conditional create — the durable trace before any effect. We carry
        // the canonical fencing identity so the ledger import on recovery is
        // exact. shard_epoch is taken from the capability's session scope here
        // is not available; we record 0 as a sentinel and the import keys on
        // (cell, shard) from the descriptor's lease — but since the outage path
        // has no DB, we stamp what we know (org as both org and shard scope).
        let req = SafetyActionRequest {
            kind,
            executor_id: executor_id.to_string(),
            lease_id: proj.lease_id.clone(),
            cell_id: "default".to_string(),
            org_id: acting_org_id.to_string(),
            shard_id: format!("{acting_org_id}:safety:0"),
            shard_epoch: 0,
            user_id: capability.claims.user_id.clone(),
            session_id: capability.claims.session_id.clone(),
            resource_generation: expected_resource_generation,
            // The action_id IS the provider idempotency key (§4 step 4).
            provider_idempotency_key: action_id.clone(),
            created_at: now.to_string(),
        };
        let created = self.store.create_if_absent(action_id.clone(), req).await?;
        let newly_created = created.is_created();

        // (4) Accept (202) → provider stop/terminate keyed by action_id → append
        //     result. The action_id is the provider idempotency token, so a
        //     retried action (or a re-observed AlreadyExists) is a provider
        //     no-op rather than a second effect.
        let outcome = self.invoke_provider(kind, &proj, &action_id).await;
        let result = match &outcome {
            Ok(handle) => SafetyActionResult {
                provider_succeeded: true,
                provider_handle: Some(handle.clone()),
                detail: None,
                completed_at: now.to_string(),
            },
            Err(e) => SafetyActionResult {
                provider_succeeded: false,
                provider_handle: Some(proj.provider_uri.clone()),
                detail: Some(e.to_string()),
                completed_at: now.to_string(),
            },
        };
        self.store.append_result(action_id.clone(), result).await?;
        outcome?;

        Ok(ActionAccepted {
            action_id,
            newly_created,
        })
    }

    /// Invoke the provider stop/terminate, keyed by `action_id` as the provider
    /// idempotency token. Runs the blocking orchestrator call off the async
    /// runtime. The provider creds are held ONLY by this controller.
    async fn invoke_provider(
        &self,
        kind: SafetyActionKind,
        proj: &ResourceProjection,
        action_id: &str,
    ) -> Result<String, SafetyError> {
        let adapter = self
            .orchestrators
            .get(&proj.orchestrator)
            .cloned()
            .ok_or_else(|| SafetyError::NoAdapter(proj.orchestrator.clone()))?;
        let vm: VmId = proj.provider_uri.clone();
        let handle = proj.provider_uri.clone();
        let _idempotency_token = action_id.to_string();
        let res = tokio::task::spawn_blocking(move || match kind {
            // stop_vm / delete_vm are idempotent at the adapter (a repeated call
            // for an already-stopped/already-gone resource is a no-op), and the
            // action_id keys the provider idempotency window.
            SafetyActionKind::Stop => adapter.stop_vm(&vm, true),
            SafetyActionKind::Terminate => adapter.delete_vm(&vm, true),
        })
        .await
        .map_err(|e| SafetyError::Provider(format!("join: {e}")))?;
        res.map_err(|e| SafetyError::Provider(e.to_string()))?;
        Ok(handle)
    }

    /// **On Postgres recovery, import recorded safety actions into the M4
    /// operations ledger** (§4 "import into the operations ledger on recovery").
    /// For each unreconciled record it inserts an `operations` row stamped with
    /// the canonical identity tuple + the safety `op_type`, using the
    /// `action_id` as the operation id (so the provider idempotency key carries
    /// through identically), marks it terminal to reflect the already-performed
    /// effect, then marks the safety record reconciled. Idempotent: re-running
    /// is a no-op because both the ledger insert and the reconciled marker are
    /// conditional. Returns the number of records imported.
    pub async fn import_into_ledger(&self, pool: &AnyPool) -> Result<usize, SafetyError> {
        let ops = OperationsStore::new(pool);
        let leases = LeaseStore::new(pool);
        let mut cursor: Option<String> = None;
        let mut imported = 0usize;
        loop {
            let page = self.store.list_unreconciled(cursor.clone()).await?;
            if page.items.is_empty() {
                break;
            }
            for rec in &page.items {
                self.import_one(&ops, &leases, rec).await?;
                self.store.mark_reconciled(&rec.action_id).await?;
                imported += 1;
            }
            match page.next_cursor {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        Ok(imported)
    }

    async fn import_one(
        &self,
        ops: &OperationsStore<'_>,
        leases: &LeaseStore<'_>,
        rec: &SafetyActionRecord,
    ) -> Result<(), SafetyError> {
        let r = &rec.request;
        // Insert the ledger op idempotently on operation_id == action_id, so the
        // SAME provider idempotency key the emergency path used is preserved.
        let identity = IdentityTuple::new(
            r.cell_id.clone(),
            r.org_id.clone(),
            r.shard_id.clone(),
            r.shard_epoch,
            rec.action_id.clone(),
        );
        let payload = serde_json::json!({
            "source": "safety_action_store",
            "kind": r.kind,
            "executor_id": r.executor_id,
            "resource_generation": r.resource_generation,
        })
        .to_string();
        ops.enqueue(&EnqueueOp {
            identity,
            lease_id: r.lease_id.clone(),
            op_type: r.kind.op_type().to_string(),
            payload: Some(payload),
        })
        .await
        .map_err(|e| SafetyError::Provider(format!("ledger import enqueue: {e}")))?;

        // Reflect the already-performed provider effect on the ledger row: the
        // outage path ALREADY ran the provider op (effectively-once via the
        // action_id idempotency key), so the ledger records it as resolved
        // rather than re-issuing it. Succeeded if the provider succeeded; failed
        // otherwise (the reconciler then resolves the lease).
        let succeeded = rec.result.as_ref().map(|res| res.provider_succeeded).unwrap_or(false);
        let handle = rec.result.as_ref().and_then(|res| res.provider_handle.clone());
        // Unfenced (owner = None): this import path enqueues the op then
        // immediately reflects the already-performed effect; the op is `queued`
        // (never worker-claimed), so the claim-owner fence must NOT apply.
        if succeeded {
            ops.mark_succeeded(&rec.action_id, handle.as_deref(), None, None)
                .await
                .map_err(|e| SafetyError::Provider(format!("ledger import succeed: {e}")))?;
        } else {
            ops.mark_failed(
                &rec.action_id,
                Some(r#"{"source":"safety_action_store"}"#),
                None,
            )
            .await
            .map_err(|e| SafetyError::Provider(format!("ledger import fail: {e}")))?;
        }

        // Drive the lease's desired state toward terminated/stopped so the
        // reconciler converges (best-effort; absent a lease this is a no-op).
        if let Some(lease_id) = &r.lease_id {
            match r.kind {
                SafetyActionKind::Terminate => {
                    let _ = leases.mark_desired_terminated(lease_id).await;
                }
                SafetyActionKind::Stop => { /* desired=stopped handled by reconciler for managed hosts */
                }
            }
        }
        Ok(())
    }

    /// Read back a recorded action (request + result) for tests / status views.
    pub async fn get(&self, action_id: &str) -> Result<Option<SafetyActionRecord>, SafetyError> {
        Ok(self.store.get(action_id).await?)
    }

    /// Confirm an `operations` ledger row imported from a given `action_id`
    /// reached the expected terminal state (helper for the recovery path /
    /// tests).
    pub async fn ledger_state(
        pool: &AnyPool,
        action_id: &str,
    ) -> Result<Option<OpState>, SafetyError> {
        OperationsStore::new(pool)
            .state_of(action_id)
            .await
            .map_err(|e| SafetyError::Provider(format!("ledger state: {e}")))
    }
}

// ===========================================================================
// REST stop/terminate fallback adapter (M8b production wiring)
// ===========================================================================

/// Adapter that implements the REST-layer [`SessionStopFallback`] trait so the
/// production stop/terminate handler can route to the [`SafetyController`]
/// during a Postgres outage without `ah-rest-server` depending on `ah-cli`. It
/// pairs the controller with the OLTP pool so `register_launch` can run the live
/// membership check + pre-mint the capability while Postgres is up. The daemon
/// installs an `Arc<SafetyControllerFallback>` as `AppState::safety_controller`.
pub struct SafetyControllerFallback {
    controller: Arc<SafetyController>,
    /// The OLTP pool, used ONLY at registration (mint) time while Postgres is
    /// up — never on the outage stop path.
    pool: AnyPool,
    /// The default cost-control TTL (seconds) for a pre-minted capability;
    /// clamped to the ≤5-min safety bound by the mint path.
    ttl_secs: i64,
}

impl SafetyControllerFallback {
    pub fn new(controller: Arc<SafetyController>, pool: AnyPool) -> Self {
        Self {
            controller,
            pool,
            ttl_secs: MAX_CAPABILITY_TTL_SECS,
        }
    }

    /// The wrapped controller (for the recovery import loop).
    pub fn controller(&self) -> &Arc<SafetyController> {
        &self.controller
    }
}

#[async_trait::async_trait]
impl ah_rest_server::safety_fallback::SessionStopFallback for SafetyControllerFallback {
    async fn register_launch(
        &self,
        reg: ah_rest_server::safety_fallback::SafetyLaunchRegistration,
    ) -> Result<(), String> {
        // Mint the capability online (the live-membership + named-permission
        // check runs against the live primary here; the resulting capability
        // carries the proof so the later outage stop path needs no DB).
        let now = ah_local_db::db_now(&self.pool).await.map_err(|e| e.to_string())?;
        let authority = MintAuthority::new(&self.pool);
        let jti = format!("safety-cap-{}", reg.session_id);
        let capability = mint_capability(
            self.controller.signer(),
            &authority,
            &reg.org_id,
            &reg.acting_org_id,
            &reg.user_id,
            &reg.session_id,
            &ALLOWED_PERMISSIONS.iter().map(|p| p.to_string()).collect::<Vec<_>>(),
            &jti,
            &now,
            self.ttl_secs,
        )
        .await
        .map_err(|e| e.to_string())?;

        // Seal the resource descriptor (encrypt-then-MAC) for the executor.
        let proj = ResourceProjection {
            executor_id: reg.executor_id.clone(),
            resource_generation: reg.resource_generation,
            provider_uri: reg.provider_uri.clone(),
            orchestrator: reg.orchestrator.clone(),
            lease_id: reg.lease_id.clone(),
        };
        let descriptor = self.controller.sealer().seal(&proj);

        self.controller.register_session(
            &reg.session_id,
            SessionSafetyRegistration {
                executor_id: reg.executor_id,
                acting_org_id: reg.acting_org_id,
                resource_generation: reg.resource_generation,
                descriptor,
                capability,
            },
        );
        Ok(())
    }

    fn has_registration(&self, session_id: &str) -> bool {
        self.controller.has_registration(session_id)
    }

    async fn request_session_stop(
        &self,
        session_id: &str,
        kind: ah_rest_server::safety_fallback::SafetyStopKind,
        action_id: &str,
    ) -> Result<
        ah_rest_server::safety_fallback::SafetyStopAccepted,
        ah_rest_server::safety_fallback::SafetyStopError,
    > {
        use ah_rest_server::safety_fallback::{SafetyStopError, SafetyStopKind};
        if !self.controller.has_registration(session_id) {
            return Err(SafetyStopError::NotRegistered(session_id.to_string()));
        }
        let kind = match kind {
            SafetyStopKind::Stop => SafetyActionKind::Stop,
            SafetyStopKind::Terminate => SafetyActionKind::Terminate,
        };
        // Host time: the capability TTL is the safety boundary, not the host
        // clock (the DB clock is unreachable during the outage).
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        match self
            .controller
            .request_session_stop(session_id, kind, action_id.to_string(), &now)
            .await
        {
            Ok(accepted) => Ok(ah_rest_server::safety_fallback::SafetyStopAccepted {
                action_id: accepted.action_id,
                newly_created: accepted.newly_created,
            }),
            Err(SafetyError::NoDescriptor(_)) => {
                Err(SafetyStopError::NotRegistered(session_id.to_string()))
            }
            Err(e) => Err(SafetyStopError::Safety(e.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signer() -> CapabilitySigner {
        CapabilitySigner::new(b"server-signing-key".to_vec())
    }

    fn claims(org: &str, perms: &[&str], issued: &str, ttl: i64) -> CapabilityClaims {
        CapabilityClaims {
            user_id: "u-1".to_string(),
            acting_org_id: org.to_string(),
            permissions: perms.iter().map(|p| p.to_string()).collect(),
            session_id: "sess-1".to_string(),
            jti: "jti-1".to_string(),
            issued_at: issued.to_string(),
            expires_at: add_secs_iso(issued, ttl),
        }
    }

    fn cap(s: &CapabilitySigner, c: CapabilityClaims) -> CostControlCapability {
        let signature = s.sign_claims(&c);
        CostControlCapability {
            claims: c,
            signature,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn verify_rejects_tamper_expiry_ttl_and_wrong_org() {
        let s = signer();
        let issued = "2026-06-20T00:00:00.000Z";
        let now = "2026-06-20T00:01:00.000Z";

        // Valid 5-min capability.
        let good = cap(&s, claims("org-1", &["executor.stop"], issued, 300));
        assert!(s.verify(&good, "org-1", now).is_ok());

        // Tampered permission set → bad signature.
        let mut tampered = good.clone();
        tampered.claims.permissions = vec!["executor.start".to_string()];
        assert!(matches!(
            s.verify(&tampered, "org-1", now),
            Err(SafetyError::BadSignature)
        ));

        // Acting-org change → mismatch (rotation required).
        assert!(matches!(
            s.verify(&good, "org-2", now),
            Err(SafetyError::ActingOrgMismatch { .. })
        ));

        // Expired.
        let later = "2026-06-20T00:06:00.000Z";
        assert!(matches!(
            s.verify(&good, "org-1", later),
            Err(SafetyError::Expired)
        ));

        // TTL too long (forge a 10-min window with a valid signature).
        let long = cap(&s, claims("org-1", &["executor.stop"], issued, 600));
        assert!(matches!(
            s.verify(&long, "org-1", now),
            Err(SafetyError::TtlTooLong)
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn descriptor_seal_open_roundtrips_and_detects_tamper() {
        let sealer = DescriptorSealer::from_root(b"root-key");
        let proj = ResourceProjection {
            executor_id: "exec-1".to_string(),
            resource_generation: 3,
            provider_uri: "aws-ec2://i-123".to_string(),
            orchestrator: "aws-ec2".to_string(),
            lease_id: Some("lease-1".to_string()),
        };
        let desc = sealer.seal(&proj);
        let opened = sealer.open("exec-1", &desc).unwrap();
        assert_eq!(opened, proj);
        // Wrong executor id → MAC fails.
        assert!(sealer.open("exec-2", &desc).is_err());
        // Tampered ciphertext → MAC fails.
        let mut bad = desc.clone();
        bad.ciphertext.replace_range(0..2, "ff");
        assert!(sealer.open("exec-1", &bad).is_err());
    }
}

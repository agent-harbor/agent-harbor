// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How a BYOS credential may be stored, and the compound invariant TPWI **M18**
//! owes: `{third_party_grant, credential_storage = plaintext}` is **invalid and
//! rejected even with user opt-in**.
//!
//! The normative text is `platform/specs/Third-Party-Web-Integration.md` →
//! "the combination `{third_party_grant, credential_storage = plaintext}` is
//! **invalid**".
//!
//! # Why the mode is a closed serde enum
//!
//! An unrecognised storage spelling must not reach the invariant at all. A
//! `String` field would let `credential-storage = "plaintxt"` load as an unknown
//! mode and then be compared against `"plaintext"` and found different — a typo
//! that reads as the *safe* answer. [`CredentialStorageMode`] is a closed serde
//! enum, so a misspelling fails schema validation before any policy runs
//! (unrepresentable beats refused), which is the same argument
//! [`crate::sandbox::SandboxMode`] makes one layer down.
//!
//! # Why the grant rule is delegated and not restated here
//!
//! The grant floor for `credentials.storage` is declared once, in
//! [`crate::policy_floor`], as the key's
//! [`GrantFloor::Forbid`](crate::policy_floor::GrantFloor::Forbid) rule — the same
//! declaration `ah config --explain-security` renders and the launch gate refuses
//! on. [`resolve_credential_storage`] *calls* that floor rather than re-deciding
//! the grant case, so there is one rule and not two that can drift.
//!
//! What this module adds on top is the part the per-key floor cannot express: a
//! plaintext request needs a **trusted scope** and an **explicit
//! acknowledgement**, and both of those are facts about *who asked*, not about the
//! value.

use std::fmt;

use crate::policy_floor::{
    FloorRefusal, KeyRequest, ScopeRef, SecurityCriticalKey, SecurityValue, SessionPolicy,
    apply_policy_floor,
};

/// Where the credential material for an agent session lives.
///
/// Ordered weakest-to-strongest in [`Self::ALL`], which is also the ladder
/// [`SecurityCriticalKey::CredentialsStorage`] declares — one order, not two.
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    PartialEq,
    Hash,
    serde::Serialize,
    serde::Deserialize,
    schemars::JsonSchema,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum CredentialStorageMode {
    /// A readable file holding the secret in the clear. The agent process, any
    /// tool it spawns, and any backup of the home directory all get it.
    Plaintext,
    /// An encrypted file whose key lives outside the file.
    EncryptedFile,
    /// The platform keychain / credential manager.
    OsKeychain,
    /// The secret never leaves the credential broker: it is injected at egress by
    /// a process the agent cannot read. This is the mode a third-party BYOS grant
    /// requires.
    BrokerOnly,
}

impl CredentialStorageMode {
    /// The stable configuration spelling.
    ///
    /// Exhaustive `match` with no wildcard: a new mode without a spelling does not
    /// compile.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Plaintext => "plaintext",
            Self::EncryptedFile => "encrypted-file",
            Self::OsKeychain => "os-keychain",
            Self::BrokerOnly => "broker-only",
        }
    }

    /// Every mode, **weakest first**. Compared against [`Self::ordinal`] and
    /// against the policy-floor ladder by tests, so the three cannot drift.
    pub const ALL: &'static [Self] = &[
        Self::Plaintext,
        Self::EncryptedFile,
        Self::OsKeychain,
        Self::BrokerOnly,
    ];

    /// The mode's position in [`Self::ALL`]. Exists so a test can assert the list
    /// and the enum agree rather than trusting a hand-maintained literal.
    pub const fn ordinal(self) -> usize {
        match self {
            Self::Plaintext => 0,
            Self::EncryptedFile => 1,
            Self::OsKeychain => 2,
            Self::BrokerOnly => 3,
        }
    }

    /// Parse a configuration spelling. An unknown spelling is an error, never a
    /// default: defaulting one to `plaintext` would be a downgrade and defaulting
    /// it to `broker-only` would silently enable a mode nobody asked for.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|mode| mode.id() == id)
    }

    /// Whether the agent process can read the credential under this mode.
    ///
    /// This is the predicate the user-facing wording depends on, so it is stated
    /// once here rather than re-derived per call site.
    pub const fn agent_can_read_the_credential(self) -> bool {
        match self {
            // A readable plaintext file is readable by the agent by construction.
            Self::Plaintext => true,
            // Both of these put the secret into the agent's own address space to
            // use it: the encryption key and the keychain ACL belong to the same
            // UID the agent runs as.
            Self::EncryptedFile | Self::OsKeychain => true,
            // Only the broker holds it, under a different UID.
            Self::BrokerOnly => false,
        }
    }
}

impl fmt::Display for CredentialStorageMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// The mode a session gets when no scope named one.
///
/// **Stated, not derived.** The M17 ledger's own lesson is that a per-key security
/// decision must not be inferred from a per-kind rule. The platform keychain is
/// what `ah-credentials` uses today when nothing is configured, so that is the
/// default — *not* the strictest rung. Clamping an unspecified session up to
/// `broker-only` would enable the broker profile for every ordinary local session,
/// which is the mistake M17 made with `secret-shielding.mode` and caught with its
/// own positive control.
pub const DEFAULT_CREDENTIAL_STORAGE: CredentialStorageMode = CredentialStorageMode::OsKeychain;

/// Why a credential-storage request was refused.
///
/// Three arms, and the order they are tested in is load-bearing — see
/// [`resolve_credential_storage`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CredentialStorageRefusal {
    /// The third-party grant floor spoke. Carried verbatim rather than restated so
    /// the grant rule has exactly one declaration.
    Floor(FloorRefusal),
    /// A scope that may not relax security-critical policy asked for plaintext.
    PlaintextFromUntrustedScope {
        /// The scope tag that asked.
        scope: String,
    },
    /// Plaintext storage was requested by a trusted scope with no explicit
    /// acknowledgement from a trusted scope.
    PlaintextUnacknowledged,
}

impl CredentialStorageRefusal {
    /// The stable, greppable identifier. For the floor arm this is the floor's own
    /// id, because the refusal *is* the floor's.
    pub fn id(&self) -> &'static str {
        match self {
            Self::Floor(refusal) => refusal.kind.id(),
            Self::PlaintextFromUntrustedScope { .. } => {
                "plaintext_credential_storage_untrusted_scope"
            }
            Self::PlaintextUnacknowledged => "plaintext_credential_storage_unacknowledged",
        }
    }
}

impl fmt::Display for CredentialStorageRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Floor(refusal) => write!(f, "{refusal}"),
            Self::PlaintextFromUntrustedScope { scope } => write!(
                f,
                "{}: the {scope} scope may not select plaintext credential storage",
                self.id()
            ),
            Self::PlaintextUnacknowledged => write!(
                f,
                "{}: plaintext credential storage requires an explicit \
                 `credentials.plaintext-acknowledged = true` from a user, org or system scope",
                self.id()
            ),
        }
    }
}

impl std::error::Error for CredentialStorageRefusal {}

/// A credential-storage request as the configuration engine sees it: the winning
/// scope's mode, and the scope that acknowledged plaintext (if any).
///
/// Both fields carry the **requesting scope**, not just the value, because both of
/// this module's own rules are about who asked. A `bool` acknowledgement field
/// would be satisfied by a repo config writing `true`, which is precisely the
/// escape hatch the standard warns registers the exact thing the control refuses.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CredentialStorageRequest {
    /// The winning scope and the mode it asked for. `None` when no scope set the
    /// key.
    pub mode: Option<(ScopeRef, CredentialStorageMode)>,
    /// The scope that set `credentials.plaintext-acknowledged = true`, if any.
    pub acknowledged_by: Option<ScopeRef>,
}

impl CredentialStorageRequest {
    /// A request naming one mode from one scope, with no acknowledgement.
    pub fn from_scope(scope: ScopeRef, mode: CredentialStorageMode) -> Self {
        Self {
            mode: Some((scope, mode)),
            acknowledged_by: None,
        }
    }

    /// The same request, acknowledged by `scope`.
    pub fn acknowledged_by(mut self, scope: ScopeRef) -> Self {
        self.acknowledged_by = Some(scope);
        self
    }
}

/// Resolve the effective credential-storage mode, or refuse.
///
/// # The order of the three refusals is the invariant
///
/// The grant floor is consulted **first**. That is not stylistic: an input can
/// fail two of these at once (a repo-scope `plaintext` under a grant fails the
/// grant floor *and* the trusted-scope rule), and the milestone's claim is about
/// the *grant* — "invalid and rejected even with user opt-in". If the scope check
/// ran first, the same input would be refused with
/// `plaintext_credential_storage_untrusted_scope`, and the one refusal an operator
/// greps for to prove the grant invariant fires would never appear for the most
/// likely hostile input. The precedence is pinned by a fixture that fails both
/// checks plus a control, identical but for the grant, that fails only the later
/// one.
///
/// # Why an acknowledgement is required at all
///
/// Without it, `plaintext` from a user scope is honoured silently, and the
/// milestone's "rejected **even with** user opt-in" clause is untestable: there
/// would be no opt-in to override. With it, the negative claim has a positive
/// control — the same mode, the same scope, the same acknowledgement, **no grant**
/// — that must be *accepted*. A validator that refused everything could not make
/// that pair green.
pub fn resolve_credential_storage(
    request: &CredentialStorageRequest,
    session: SessionPolicy,
) -> Result<CredentialStorageMode, CredentialStorageRefusal> {
    // Stage 1 — the declared grant floor for this key, evaluated by the same
    // function the launch gate and `--explain-security` use.
    let key_request = KeyRequest {
        key: SecurityCriticalKey::CredentialsStorage,
        history: request
            .mode
            .as_ref()
            .map(|(scope, mode)| vec![(scope.clone(), SecurityValue::text(mode.id()))])
            .unwrap_or_default(),
    };
    let report = apply_policy_floor(&[key_request], session);
    report.into_result().map_err(CredentialStorageRefusal::Floor)?;

    // Consume the floor's **effective** value, not the request. M17 landed the
    // lattice and then handed the merged document — not the clamped one — to every
    // consumer, which is its residual 1. This key's consumer is right here, so the
    // clamped value is read here: under a grant, an absent key is PINNED to
    // `broker-only` by the declared floor, and returning the schema default
    // instead would hand a third-party session `os-keychain`.
    let effective = match report
        .row(SecurityCriticalKey::CredentialsStorage)
        .and_then(|row| row.effective.as_ref())
    {
        Some(SecurityValue::Text(text)) => CredentialStorageMode::from_id(text),
        // A non-text effective value for a ladder key is a shape the lattice does
        // not produce; fall through to the stated default rather than guessing.
        _ => None,
    }
    .unwrap_or(DEFAULT_CREDENTIAL_STORAGE);

    let Some((scope, _requested)) = request.mode.as_ref() else {
        return Ok(effective);
    };
    if effective != CredentialStorageMode::Plaintext {
        return Ok(effective);
    }

    // Stage 2 — only a scope that may relax security-critical policy at all can
    // ask for the weakest rung.
    if !scope.tier.is_trusted_for_extras_floor() {
        return Err(CredentialStorageRefusal::PlaintextFromUntrustedScope {
            scope: scope.tag.clone(),
        });
    }

    // Stage 3 — and it needs an explicit acknowledgement from a trusted scope.
    // An acknowledgement from an untrusted scope is not an acknowledgement: it is
    // the repository acknowledging on the user's behalf.
    match request.acknowledged_by.as_ref() {
        Some(ack) if ack.tier.is_trusted_for_extras_floor() => Ok(CredentialStorageMode::Plaintext),
        _ => Err(CredentialStorageRefusal::PlaintextUnacknowledged),
    }
}

/// The `[credentials]` configuration section.
///
/// # Why the section has to exist for the invariant to be testable
///
/// `config-core`'s schema root is `#[serde(deny_unknown_fields)]`, so a key with no
/// schema does not merely go unconstrained — it makes the **whole file** fail to
/// load. A test that wrote `credentials.storage = "plaintext"` without this type
/// would watch the file be rejected by the TOML parser and could not tell that from
/// the invariant firing. M17 hit exactly this and landed
/// [`crate::monitoring::MonitoringConfig`] with its floor for the same reason.
///
/// # Why `storage` is the typed enum and `profile` elsewhere is a `String`
///
/// `monitoring.profile` and `sandbox.profile` are open, named artifact sets, so an
/// unknown name must be refused by the gate that cares rather than by the parser.
/// A storage mode is the opposite: the set is closed and small, every member has a
/// different security posture, and a misspelling must not be able to read as "not
/// plaintext, therefore fine". So this one *is* the enum, and a typo fails schema
/// validation — unrepresentable beats refused.
#[derive(
    Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CredentialsConfig {
    /// Where credential material lives.
    ///
    /// Key: `credentials.storage`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage: Option<CredentialStorageMode>,

    /// The explicit acknowledgement that plaintext storage is wanted.
    ///
    /// Meaningful only from a trusted scope: an acknowledgement written by a
    /// repository is the repository acknowledging on the user's behalf, which is the
    /// escape-hatch shape the standard warns becomes *a supported procedure for
    /// registering the exact thing the control refuses*.
    ///
    /// Key: [`PLAINTEXT_ACKNOWLEDGED_KEY`]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plaintext_acknowledged: Option<bool>,

    /// Whether the credential broker runs in its own security context.
    ///
    /// Key: `credentials.broker-isolation`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub broker_isolation: Option<bool>,

    /// Whether the provider credential is projected into
    /// `$AH_HOME/agents/<agent>/…` where a native agent expects to find it.
    ///
    /// Key: `credentials.native-projection`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_projection: Option<bool>,

    /// `[credentials.routing]` / `[[credentials.routing.rules]]`: declarative
    /// repository-to-provider/account routing (RAR2). Honoured only from trusted
    /// layers; see [`crate::llm_policy::CredentialRoutingConfig`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing: Option<crate::llm_policy::CredentialRoutingConfig>,

    /// `[credentials.account-policy.<account>]`: account-centric repository
    /// policy (`specs/Fleet-Account-Repo-Policy.md` P1, FP3): where each
    /// account may see code. Every layer only narrows; see
    /// [`crate::account_policy`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_policy: Option<crate::account_policy::AccountPolicyTable>,

    /// `[credentials.switching]`: the rate/usage-limit wait-out threshold of the
    /// automated credential switcher (`RAR-AREQ8`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switching: Option<crate::llm_policy::CredentialSwitchingConfig>,

    /// `[credentials.interventions]`: where the proxies may change an agent's
    /// credential or identity; see
    /// [`crate::llm_policy::CredentialInterventionsConfig`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interventions: Option<crate::llm_policy::CredentialInterventionsConfig>,

    /// `[credentials.selection]`: the per-account concurrency cap of the
    /// scored account selection; see
    /// [`crate::llm_policy::CredentialSelectionConfig`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<crate::llm_policy::CredentialSelectionConfig>,

    /// `[credentials.account-limits]`: the device daemon's account limits
    /// refresh scheduler (`specs/Account-Limits-Dashboard.md` § Refresh
    /// scheduler); see [`crate::account_limits::AccountLimitsConfig`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_limits: Option<crate::account_limits::AccountLimitsConfig>,

    /// `[credentials.usage-refresh]`: the browser usage refresh, whose keys are
    /// read as aliases of `[credentials.account-limits]` keys; see
    /// [`crate::account_limits::UsageRefreshAliasConfig`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_refresh: Option<crate::account_limits::UsageRefreshAliasConfig>,

    // The keys below are the registry and selection settings that
    // `ah_credentials::config::CredentialsConfig` reads from the merged
    // configuration (`specs/Configuration.md` § "`[credentials]` Section"). They
    // were written in `[credentials]` before this section was closed by
    // `deny_unknown_fields`, and a key missing here makes the whole layer that
    // writes it fail to load, so each one the reader honours is typed here with
    // the shape the reader accepts.
    /// The credentials registry directory, in place of
    /// `$AH_HOME/credentials` or the platform configuration directory.
    ///
    /// Key: `credentials.storage-path`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "utoipa", schema(value_type = Option<String>))]
    pub storage_path: Option<std::path::PathBuf>,

    /// The account used for an agent when a launch names none, keyed by agent
    /// type (`codex = "work"`).
    ///
    /// Key: `credentials.default-accounts`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_accounts: Option<std::collections::BTreeMap<String, String>>,

    /// `[credentials.auto-verify]`: credential verification at start and on an
    /// interval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_verify: Option<CredentialAutoVerifyConfig>,

    /// `[credentials.crypto]`: the Argon2id cost of an encrypted account's key
    /// and the unlocked-key cache lifetime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crypto: Option<CredentialCryptoConfig>,

    /// How an account is chosen when several are active for an agent.
    ///
    /// Key: `credentials.selection-strategy`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection_strategy: Option<crate::llm_policy::SelectionStrategy>,

    /// Whether the LLM API proxy tries an alternate account on a 401, 403 or
    /// 429 before failing the request.
    ///
    /// Key: `credentials.proxy-auto-switch`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_auto_switch: Option<bool>,

    /// `[credentials.minting]`: the accounts this device's daemon may mint a
    /// credential in unattended
    /// (`specs/Vault-Account-Credentials-Operations.md` § Minting a credential
    /// in an existing account).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minting: Option<CredentialMintingConfig>,

    /// `[credentials.codex]`: Codex-specific credential policy (`specs/Codex-OAuth-Refresh.md`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex: Option<CodexCredentialsConfig>,

    /// `[credentials.entitlement]`: the entitlement gate of account selection
    /// (`specs/Credentials-Management.md` § Entitlement gating). See
    /// [`EntitlementCredentialsConfig`].
    ///
    /// Key: `credentials.entitlement.mode`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entitlement: Option<EntitlementCredentialsConfig>,
}

/// `[credentials.auto-verify]`.
#[derive(
    Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CredentialAutoVerifyConfig {
    /// Verify credentials when Agent Harbor starts (default `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_start: Option<bool>,

    /// Seconds between background verifications; unset means none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval: Option<u64>,
}

/// `[credentials.crypto]`. Each key falls back to its default when unset.
#[derive(
    Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CredentialCryptoConfig {
    /// Argon2id memory cost in KiB (default 65536, 64 MiB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_kib: Option<u32>,

    /// Argon2id iterations (default 3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iterations: Option<u32>,

    /// Argon2id parallelism (default 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallelism: Option<u32>,

    /// Seconds an unlocked key stays cached (default 900).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_ttl_secs: Option<u64>,
}

/// `[credentials.minting]`.
#[derive(
    Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CredentialMintingConfig {
    /// The accounts (`<agent>:<name>`, or `<name>` under every agent) this
    /// device's daemon may mint a credential in unattended. Empty by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_demand_accounts: Option<Vec<String>>,
}

/// The dotted key carrying the explicit plaintext acknowledgement.
///
/// One spelling in one place: the configuration reader and the report would
/// otherwise each hold a literal, and two literals is how they end up disagreeing
/// about which key the operator must write.
pub const PLAINTEXT_ACKNOWLEDGED_KEY: &str = "credentials.plaintext-acknowledged";

/// The two claims the product may make about a credential, and the rule for which
/// one is licensed.
///
/// TPWI M18 deliverable 8: *"User-facing wording separates 'credential never
/// reaches the third-party site' from 'the agent process cannot read the
/// credential', making the stronger claim only when the broker profile is
/// active."*
///
/// This is a **function of the resolved mode**, not a string a UI author picks.
/// The weaker claim is true whenever the credential is injected at egress; the
/// stronger one is true only when the storage mode keeps the secret out of the
/// agent's UID, which is exactly [`CredentialStorageMode::BrokerOnly`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CredentialClaim {
    /// "The credential is never sent to the third-party site." True under every
    /// mode, because the shielding/egress path is what makes it true.
    NeverReachesTheThirdPartySite,
    /// The weaker claim **and** "the agent process cannot read the credential".
    /// Licensed only by the broker profile.
    AlsoUnreadableByTheAgentProcess,
}

impl CredentialClaim {
    /// Every claim, weakest first.
    pub const ALL: &'static [Self] = &[
        Self::NeverReachesTheThirdPartySite,
        Self::AlsoUnreadableByTheAgentProcess,
    ];

    /// The user-facing sentence.
    pub const fn text(self) -> &'static str {
        match self {
            Self::NeverReachesTheThirdPartySite => {
                "Your provider credential is never sent to the third-party site."
            }
            Self::AlsoUnreadableByTheAgentProcess => {
                "Your provider credential is never sent to the third-party site, and the \
                 agent process cannot read it: it is held by a separate broker account and \
                 injected only at egress."
            }
        }
    }
}

/// Which claim a resolved storage mode licenses.
///
/// Exhaustive over the mode set through
/// [`CredentialStorageMode::agent_can_read_the_credential`], so a new mode must
/// state whether the agent can read it and the wording follows — rather than a
/// wildcard arm quietly granting the stronger claim to a mode nobody classified.
pub const fn claim_for(mode: CredentialStorageMode) -> CredentialClaim {
    if mode.agent_can_read_the_credential() {
        CredentialClaim::NeverReachesTheThirdPartySite
    } else {
        CredentialClaim::AlsoUnreadableByTheAgentProcess
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy_floor::{ConfigScopeTier, FloorRefusalKind};
    use crate::session_trust::ThirdPartyGrantPresence;

    fn scope(tag: &str, tier: ConfigScopeTier) -> ScopeRef {
        ScopeRef::new(tag, tier)
    }

    fn user() -> ScopeRef {
        scope("user", ConfigScopeTier::Configured)
    }

    fn repo() -> ScopeRef {
        scope("repo", ConfigScopeTier::Untrusted)
    }

    // ---- the closed-set identities: derived, then compared ----------------

    #[test]
    fn every_mode_has_a_unique_spelling_and_its_list_position() {
        assert_eq!(CredentialStorageMode::ALL.len(), 4);
        for (index, mode) in CredentialStorageMode::ALL.iter().enumerate() {
            assert_eq!(mode.ordinal(), index, "{mode} is at the wrong position");
            assert_eq!(CredentialStorageMode::from_id(mode.id()), Some(*mode));
        }
        let mut ids: Vec<&str> = CredentialStorageMode::ALL.iter().map(|m| m.id()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), CredentialStorageMode::ALL.len());
    }

    /// The mode ladder and the policy-floor ladder are two transcriptions of one
    /// order. Diffed as sequences, mechanically — eye-diffing finds the first
    /// divergence, not the last.
    #[test]
    fn the_mode_order_and_the_policy_floor_ladder_agree() {
        let from_enum: Vec<&str> =
            CredentialStorageMode::ALL.iter().map(|mode| mode.id()).collect();
        let from_floor = match SecurityCriticalKey::CredentialsStorage.lattice() {
            crate::policy_floor::Monotonicity::Ladder(rungs) => rungs.to_vec(),
            other => panic!("credentials.storage must be a ladder, not {other:?}"),
        };
        assert_eq!(from_enum, from_floor);
    }

    #[test]
    fn an_unknown_spelling_is_not_a_mode() {
        // The near-miss, not an unrelated value: a typo must not read as safe.
        assert_eq!(CredentialStorageMode::from_id("plaintxt"), None);
        assert_eq!(CredentialStorageMode::from_id("Plaintext"), None);
        assert_eq!(CredentialStorageMode::from_id("plaintext-"), None);
        assert_eq!(CredentialStorageMode::from_id(""), None);
        // ... and the positive control on the same axis.
        assert_eq!(
            CredentialStorageMode::from_id("plaintext"),
            Some(CredentialStorageMode::Plaintext)
        );
    }

    // ---- the compound invariant, and its positive controls ----------------

    #[test]
    fn plaintext_under_a_grant_is_refused_even_with_a_user_acknowledgement() {
        let request =
            CredentialStorageRequest::from_scope(user(), CredentialStorageMode::Plaintext)
                .acknowledged_by(user());
        let refusal = resolve_credential_storage(&request, SessionPolicy::THIRD_PARTY)
            .expect_err("a grant must refuse plaintext");
        assert_eq!(
            refusal.id(),
            FloorRefusalKind::ThirdPartyPlaintextCredentialStorageForbidden.id()
        );
    }

    /// The positive control, ONE variable changed: the same mode, the same scope,
    /// the same acknowledgement, **no grant**.
    #[test]
    fn the_same_acknowledged_plaintext_without_a_grant_is_accepted() {
        let request =
            CredentialStorageRequest::from_scope(user(), CredentialStorageMode::Plaintext)
                .acknowledged_by(user());
        assert_eq!(
            resolve_credential_storage(&request, SessionPolicy::UNRESTRICTED),
            Ok(CredentialStorageMode::Plaintext)
        );
    }

    /// And the acknowledgement is load-bearing rather than decorative: drop it and
    /// the identical request is refused.
    #[test]
    fn unacknowledged_plaintext_is_refused_without_a_grant() {
        let request =
            CredentialStorageRequest::from_scope(user(), CredentialStorageMode::Plaintext);
        assert_eq!(
            resolve_credential_storage(&request, SessionPolicy::UNRESTRICTED)
                .expect_err("plaintext needs an acknowledgement")
                .id(),
            "plaintext_credential_storage_unacknowledged"
        );
    }

    /// An acknowledgement from the repository is not an acknowledgement.
    #[test]
    fn a_repo_scope_acknowledgement_does_not_license_plaintext() {
        let request =
            CredentialStorageRequest::from_scope(user(), CredentialStorageMode::Plaintext)
                .acknowledged_by(repo());
        assert_eq!(
            resolve_credential_storage(&request, SessionPolicy::UNRESTRICTED)
                .expect_err("a repo acknowledgement is not an opt-in")
                .id(),
            "plaintext_credential_storage_unacknowledged"
        );
    }

    /// THE PRECEDENCE FIXTURE. An input failing **both** the grant floor and the
    /// trusted-scope rule must report the grant floor's refusal; the control,
    /// identical but for the grant, reports the later one. Nothing else can pin
    /// this order, because neither check has a side effect.
    #[test]
    fn the_grant_floor_outranks_the_untrusted_scope_rule() {
        let both = CredentialStorageRequest::from_scope(repo(), CredentialStorageMode::Plaintext);
        assert_eq!(
            resolve_credential_storage(&both, SessionPolicy::THIRD_PARTY)
                .expect_err("fails both checks")
                .id(),
            FloorRefusalKind::ThirdPartyPlaintextCredentialStorageForbidden.id(),
            "an input failing both checks must be refused by the GRANT floor"
        );
        assert_eq!(
            resolve_credential_storage(&both, SessionPolicy::UNRESTRICTED)
                .expect_err("fails only the later check")
                .id(),
            "plaintext_credential_storage_untrusted_scope",
            "the control must reach the later check, or the pair proves nothing"
        );
    }

    /// An absent key takes the stated default with no grant, and is **pinned by
    /// the floor** — not refused, and not left at the default — under one. The two
    /// halves differ in exactly one variable, and they must give different answers:
    /// a resolver that ignored the floor's effective value would return
    /// `os-keychain` for both, which is M17 residual 1's failure shape for this key.
    #[test]
    fn an_absent_mode_takes_the_default_without_a_grant_and_the_pin_under_one() {
        let absent = CredentialStorageRequest::default();
        assert_eq!(
            resolve_credential_storage(&absent, SessionPolicy::UNRESTRICTED),
            Ok(DEFAULT_CREDENTIAL_STORAGE)
        );
        assert_eq!(
            resolve_credential_storage(&absent, SessionPolicy::THIRD_PARTY),
            Ok(CredentialStorageMode::BrokerOnly),
            "an absent key under a grant is pinned to the broker profile, not refused \
             and not left at the schema default"
        );
        assert_ne!(
            DEFAULT_CREDENTIAL_STORAGE,
            CredentialStorageMode::BrokerOnly,
            "the pair above is only a distinguishing fixture while these differ"
        );
    }

    #[test]
    fn broker_only_is_accepted_under_a_grant() {
        let request =
            CredentialStorageRequest::from_scope(user(), CredentialStorageMode::BrokerOnly);
        assert_eq!(
            resolve_credential_storage(&request, SessionPolicy::THIRD_PARTY),
            Ok(CredentialStorageMode::BrokerOnly)
        );
    }

    /// Every non-plaintext mode is accepted under a grant — a sweep over the
    /// closed domain rather than the one example above, so a mode added without a
    /// rule is visible here.
    #[test]
    fn the_grant_refuses_exactly_one_rung_of_the_ladder() {
        let refused: Vec<&str> = CredentialStorageMode::ALL
            .iter()
            .filter(|mode| {
                let request =
                    CredentialStorageRequest::from_scope(user(), **mode).acknowledged_by(user());
                resolve_credential_storage(&request, SessionPolicy::THIRD_PARTY).is_err()
            })
            .map(|mode| mode.id())
            .collect();
        assert_eq!(refused, vec!["plaintext"]);
    }

    // ---- the wording rule -------------------------------------------------

    #[test]
    fn only_the_broker_profile_licenses_the_stronger_claim() {
        let stronger: Vec<&str> = CredentialStorageMode::ALL
            .iter()
            .filter(|mode| claim_for(**mode) == CredentialClaim::AlsoUnreadableByTheAgentProcess)
            .map(|mode| mode.id())
            .collect();
        assert_eq!(stronger, vec!["broker-only"]);
        // The stronger sentence must actually contain the stronger clause, and the
        // weaker one must NOT — otherwise the enum distinguishes two identical
        // strings.
        assert!(
            CredentialClaim::AlsoUnreadableByTheAgentProcess
                .text()
                .contains("cannot read it")
        );
        assert!(!CredentialClaim::NeverReachesTheThirdPartySite.text().contains("cannot read"));
    }

    #[test]
    fn a_grant_is_read_from_the_shared_marker_and_not_from_a_local_bool() {
        // The session policy the two public constants name must agree with the
        // grant-presence enum, so a caller cannot construct a "third party"
        // session that the floor reads as unrestricted.
        assert_eq!(
            SessionPolicy::THIRD_PARTY.grant,
            ThirdPartyGrantPresence::Present
        );
        assert_eq!(
            SessionPolicy::UNRESTRICTED.grant,
            ThirdPartyGrantPresence::Absent
        );
    }

    // ---- the registry and selection keys ----------------------------------

    fn parse(text: &str) -> Result<CredentialsConfig, toml::de::Error> {
        toml::from_str(text)
    }

    /// The registry and selection keys in the shapes the credentials reader
    /// takes (`specs/Configuration.md` § "`[credentials]` Section").
    #[test]
    fn the_registry_and_selection_keys_parse() {
        let config = parse(
            r#"
            storage-path = "/srv/credentials"
            default-accounts = { codex = "work", claude = "personal" }
            selection-strategy = "round-robin"
            proxy-auto-switch = true
            [auto-verify]
            on-start = true
            interval = 3600
            [crypto]
            memory-kib = 131072
            cache-ttl-secs = 60
            [minting]
            on-demand-accounts = ["claude:work"]
            "#,
        )
        .unwrap();
        assert_eq!(
            config.storage_path.as_deref(),
            Some(std::path::Path::new("/srv/credentials"))
        );
        let accounts = config.default_accounts.unwrap();
        assert_eq!(accounts.get("codex").map(String::as_str), Some("work"));
        assert_eq!(
            config.selection_strategy,
            Some(crate::llm_policy::SelectionStrategy::RoundRobin)
        );
        assert_eq!(config.proxy_auto_switch, Some(true));
        let auto_verify = config.auto_verify.unwrap();
        assert_eq!(
            (auto_verify.on_start, auto_verify.interval),
            (Some(true), Some(3600))
        );
        let crypto = config.crypto.unwrap();
        assert_eq!((crypto.memory_kib, crypto.iterations), (Some(131072), None));
        assert_eq!(
            config.minting.unwrap().on_demand_accounts,
            Some(vec!["claude:work".to_string()])
        );
    }

    /// The new tables are closed, and the strategy is a closed set: a typo is
    /// refused rather than read as the default.
    #[test]
    fn a_misspelled_registry_key_or_strategy_is_refused() {
        assert!(parse("selection-strategy = \"round-robbin\"").is_err());
        assert!(parse("[auto-verify]\non-startup = true").is_err());
        assert!(parse("[crypto]\nmemory-mib = 64").is_err());
        assert!(parse("[minting]\non-demand = [\"work\"]").is_err());
        // The pre-schema design's flat spellings are not keys.
        assert!(parse("auto-verify-on-start = true").is_err());
        assert!(parse("argon2-memory-kib = 65536").is_err());
    }
}

/// `[credentials.entitlement]`: whether selection checks each account's plan before
/// scoring. `mode` is `off`, `advise` (the default) or `enforce`.
#[derive(
    Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct EntitlementCredentialsConfig {
    /// `off`, `advise` or `enforce`. Unset means `advise`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

/// `[credentials.codex]`: Codex-specific credential policy (`specs/Codex-OAuth-Refresh.md`).
#[derive(
    Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CodexCredentialsConfig {
    /// Whether AH may type a Codex account's credentials into the ChatGPT login
    /// page or answer its 2FA challenges automatically (the browser login
    /// adapters). Off unless set to `true`. Refresh uses the OAuth grant either way.
    ///
    /// Key: `credentials.codex.form-automation`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub form_automation: Option<bool>,

    /// This executor's identity in the custody record, compared with each record's
    /// authorised refresher. Required for `ah credentials refresh` on a Codex account.
    /// The record is adopted by, and refreshed only on, the host carrying this id.
    ///
    /// Key: `credentials.codex.host-id`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,

    /// `custody-preserving` (default) or `device-only`: which re-login routes a Codex account
    /// may use. See `ah_credentials::codex_policy`.
    ///
    /// Key: `credentials.codex.reauth-policy`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reauth_policy: Option<String>,
}

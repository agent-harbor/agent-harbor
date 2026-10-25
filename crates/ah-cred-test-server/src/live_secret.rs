// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live-credential secret resolution + tiered gating + self-skip.
//!
//! The gated Tier-2 suites run against dedicated per-provider live accounts
//! whose secrets are age-encrypted in the sibling `infra` repo and decrypted,
//! on a trusted host ONLY, to a per-run directory. This module resolves that
//! directory, checks which registry accounts have their `secret_ref` files
//! present, and produces a gate decision that makes a suite **self-skip
//! cleanly** — reporting exactly which accounts are unavailable — when its gate
//! env is unset OR its secrets are absent.
//!
//! # Tiers (`specs/Credential-Automation.md` §Testing Strategy)
//!
//! | Tier | Gate env (any of) | References probed | Account available when |
//! | ---- | ----------------- | ----------------- | ---------------------- |
//! | [`LiveTier::Soft`] (2a) | `AH_LIVE_SOFT_CRED_TESTS`, `AH_LIVE_CRED_TESTS` | soft only (rotating only with `AH_LIVE_SOFT_CRED_INCLUDE_ROTATING`) | any probed ref is present |
//! | [`LiveTier::Hard`] (2b) | `AH_LIVE_CRED_TESTS` | hard only | every hard ref is present |
//! | [`LiveTier::Full`] (M0 shape) | `AH_LIVE_CRED_TESTS` | soft + hard | every ref is present |
//!
//! The soft tier is built so that it **cannot reach a hard credential**:
//! evaluation probes only soft reference names (proved by
//! [`evaluate_soft_live_gate_with`] against a recording [`SecretPresence`]),
//! and the only way to read a secret on that tier is [`SoftSecrets::read`],
//! which takes a [`SoftSecretRef`] — a type this module constructs solely from
//! the registry's validated `soft_secret_refs`. A hard reference has no
//! `SoftSecretRef`, so no code holding a [`SoftLiveGate`] can name, probe or
//! read one.
//!
//! Resolution tiers for the cred-live directory (highest precedence first):
//!   1. `$AH_CRED_LIVE_DIR` (explicit override; used on CI runners).
//!   2. `$XDG_RUNTIME_DIR/agent-harbor/cred-live` (the per-user tmpfs location).
//!   3. `dirs::runtime_dir()/agent-harbor/cred-live` (fallback derivation).
//!
//! NO secret material is ever written by this crate, and nothing here decrypts:
//! decryption is the trusted runner's job (`.github/workflows/cred-live-nightly.yml`
//! decrypts only the tier a job needs).

use std::path::{Path, PathBuf};

use crate::registry::{SecretTier, SoftSecretKind, TestAccountsRegistry, soft_secret_kind};

/// Environment variable that gates the full Tier-2 live suite (soft + hard).
pub const GATE_ENV: &str = "AH_LIVE_CRED_TESTS";
/// Environment variable that gates the soft-only Tier-2a suite.
pub const SOFT_GATE_ENV: &str = "AH_LIVE_SOFT_CRED_TESTS";
/// Opt-in for syncing rotating soft lineages in Tier 2a. The pipeline seals
/// such a lineage with `ah credentials mint` on the source host (the opt-in of
/// `specs/Credential-Minting-and-Sync.md` § Minting or adding a rotating
/// login), so its `push` uploads it; `push --include-rotating` alone no longer
/// seals a rotating login for every device (decision Q50 of
/// `specs/Remote-LLM-Proxy.md`; the mint path is the open gap G15 of
/// `specs/Remote-LLM-Proxy-Coverage.md`).
pub const INCLUDE_ROTATING_ENV: &str = "AH_LIVE_SOFT_CRED_INCLUDE_ROTATING";
/// Environment variable that overrides the decrypted cred-live directory.
pub const CRED_LIVE_DIR_ENV: &str = "AH_CRED_LIVE_DIR";

/// Which secret tier a gate evaluates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveTier {
    /// Tier 2a: cached soft credentials only.
    Soft,
    /// Tier 2b: hard credentials (unattended recovery).
    Hard,
    /// Every reference of an account (the original M0 gate shape).
    Full,
}

impl LiveTier {
    /// The gate env vars that enable this tier, any of which suffices.
    pub fn gate_envs(self) -> &'static [&'static str] {
        match self {
            LiveTier::Soft => &[SOFT_GATE_ENV, GATE_ENV],
            LiveTier::Hard | LiveTier::Full => &[GATE_ENV],
        }
    }

    fn label(self) -> &'static str {
        match self {
            LiveTier::Soft => "soft (Tier 2a)",
            LiveTier::Hard => "hard (Tier 2b)",
            LiveTier::Full => "full",
        }
    }
}

/// Why a live suite is not running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// None of the tier's gate env vars is set / truthy.
    GateDisabled,
    /// The gate is enabled, but no account has the tier's secrets present.
    SecretsUnavailable,
}

impl SkipReason {
    pub fn as_str(self) -> &'static str {
        match self {
            SkipReason::GateDisabled => "AH_LIVE_CRED_TESTS is not set",
            SkipReason::SecretsUnavailable => "no live-credential secrets are available",
        }
    }
}

/// Availability of a single account's secret material on one tier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountAvailability {
    pub id: String,
    /// True iff the account is runnable on the evaluated tier (see the table in
    /// the module docs).
    pub available: bool,
    /// The tier's `secret_ref` basenames that are missing or empty.
    pub missing_refs: Vec<String>,
    /// The tier's `secret_ref` basenames that are present.
    pub present_refs: Vec<String>,
}

/// The outcome of evaluating a live-suite gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveGateDecision {
    /// The tier this decision is for.
    pub tier: LiveTier,
    /// Whether the caller should actually run the live suite.
    pub run: bool,
    /// Populated iff `run` is false.
    pub skip_reason: Option<SkipReason>,
    /// The resolved cred-live directory, if one was determined.
    pub cred_live_dir: Option<PathBuf>,
    /// Per-account availability, in registry order.
    pub accounts: Vec<AccountAvailability>,
}

impl LiveGateDecision {
    /// Account ids that ARE runnable on this tier.
    pub fn available_accounts(&self) -> Vec<String> {
        self.accounts.iter().filter(|a| a.available).map(|a| a.id.clone()).collect()
    }

    /// Account ids that are NOT runnable on this tier.
    pub fn unavailable_accounts(&self) -> Vec<String> {
        self.accounts.iter().filter(|a| !a.available).map(|a| a.id.clone()).collect()
    }

    /// True iff the tier probed `secret_ref` and found it present.
    pub fn ref_present(&self, secret_ref: &str) -> bool {
        self.accounts.iter().any(|a| a.present_refs.iter().any(|r| r == secret_ref))
    }

    /// A human-readable, test-log-friendly skip message naming the missing
    /// accounts. `None` when the suite should run.
    pub fn skip_message(&self) -> Option<String> {
        let reason = self.skip_reason?;
        let reason = match (reason, self.tier) {
            (SkipReason::GateDisabled, LiveTier::Soft) => {
                format!("neither {SOFT_GATE_ENV} nor {GATE_ENV} is set")
            }
            (SkipReason::GateDisabled, _) => reason.as_str().to_string(),
            (SkipReason::SecretsUnavailable, tier) => {
                format!("no {} live-credential secrets are available", tier.label())
            }
        };
        Some(format!(
            "SKIP live credential suite: {reason}. Unavailable accounts: [{}]",
            self.unavailable_accounts().join(", ")
        ))
    }
}

/// Interpret a gate-env value as truthy.
pub fn gate_enabled(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1") | Some("true") | Some("yes") | Some("on")
    )
}

/// How a gate learns whether a secret file is present. The production probe is
/// [`DirPresence`]; tests substitute a recording probe to prove which names a
/// tier touches.
pub trait SecretPresence {
    /// True iff the decrypted secret `name` is present and non-empty.
    fn is_present(&self, name: &str) -> bool;
}

/// Presence = `dir/<name>` exists and is a non-empty regular file. With no
/// directory, nothing is present.
#[derive(Debug, Clone, Copy)]
pub struct DirPresence<'a>(pub Option<&'a Path>);

impl SecretPresence for DirPresence<'_> {
    fn is_present(&self, name: &str) -> bool {
        let Some(dir) = self.0 else {
            return false;
        };
        match std::fs::metadata(dir.join(name)) {
            Ok(meta) => meta.is_file() && meta.len() > 0,
            Err(_) => false,
        }
    }
}

/// The references of `acct` a tier probes.
fn tier_refs(
    acct: &crate::registry::TestAccount,
    tier: LiveTier,
    include_rotating: bool,
) -> Vec<String> {
    match tier {
        LiveTier::Soft => acct.eligible_soft_refs(include_rotating),
        LiveTier::Hard => acct.hard_secret_refs.clone(),
        LiveTier::Full => acct.secret_refs(),
    }
}

/// The tier-generic core: probes exactly the tier's references.
fn evaluate_tier(
    tier: LiveTier,
    gate_on: bool,
    include_rotating: bool,
    cred_live_dir: Option<&Path>,
    registry: &TestAccountsRegistry,
    presence: &dyn SecretPresence,
) -> LiveGateDecision {
    // Availability is computed regardless, so the skip message can always name
    // the unavailable accounts.
    let accounts: Vec<AccountAvailability> = registry
        .accounts
        .iter()
        .map(|acct| {
            let refs = tier_refs(acct, tier, include_rotating);
            let (present_refs, missing_refs): (Vec<String>, Vec<String>) =
                refs.iter().cloned().partition(|r| presence.is_present(r));
            let available = match tier {
                LiveTier::Soft => !present_refs.is_empty(),
                LiveTier::Hard | LiveTier::Full => missing_refs.is_empty() && !refs.is_empty(),
            };
            AccountAvailability {
                id: acct.id.clone(),
                available,
                missing_refs,
                present_refs,
            }
        })
        .collect();

    let skip_reason = if !gate_on {
        Some(SkipReason::GateDisabled)
    } else if !accounts.iter().any(|a| a.available) {
        Some(SkipReason::SecretsUnavailable)
    } else {
        None
    };
    LiveGateDecision {
        tier,
        run: skip_reason.is_none(),
        skip_reason,
        cred_live_dir: cred_live_dir.map(Path::to_path_buf),
        accounts,
    }
}

/// Pure FULL-tier gate evaluation over explicit inputs — the M0 testable core,
/// kept with its original signature for existing consumers.
///
/// * `gate_value`    — the raw `AH_LIVE_CRED_TESTS` value (or `None` if unset).
/// * `cred_live_dir` — the resolved secrets directory (or `None`).
/// * `registry`      — the accounts + their required `secret_ref`s (both tiers).
pub fn evaluate_live_gate(
    gate_value: Option<&str>,
    cred_live_dir: Option<&Path>,
    registry: &TestAccountsRegistry,
) -> LiveGateDecision {
    evaluate_tier(
        LiveTier::Full,
        gate_enabled(gate_value),
        false,
        cred_live_dir,
        registry,
        &DirPresence(cred_live_dir),
    )
}

/// Pure HARD-tier (Tier 2b) gate evaluation: `AH_LIVE_CRED_TESTS` must be set
/// and an account is runnable when all of its `hard_secret_refs` are present.
pub fn evaluate_hard_live_gate(
    gate_value: Option<&str>,
    cred_live_dir: Option<&Path>,
    registry: &TestAccountsRegistry,
) -> LiveGateDecision {
    evaluate_tier(
        LiveTier::Hard,
        gate_enabled(gate_value),
        false,
        cred_live_dir,
        registry,
        &DirPresence(cred_live_dir),
    )
}

// ---------------------------------------------------------------------------
// Soft tier (2a): a gate that cannot reach hard references.
// ---------------------------------------------------------------------------

/// The raw env values the soft gate reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SoftGateEnv {
    /// `AH_LIVE_SOFT_CRED_TESTS`.
    pub soft_gate: Option<String>,
    /// `AH_LIVE_CRED_TESTS` (enables both tiers).
    pub full_gate: Option<String>,
    /// `AH_LIVE_SOFT_CRED_INCLUDE_ROTATING`.
    pub include_rotating: Option<String>,
}

impl SoftGateEnv {
    /// Read the three variables from the process environment.
    pub fn from_process_env() -> Self {
        Self {
            soft_gate: std::env::var(SOFT_GATE_ENV).ok(),
            full_gate: std::env::var(GATE_ENV).ok(),
            include_rotating: std::env::var(INCLUDE_ROTATING_ENV).ok(),
        }
    }

    fn gate_on(&self) -> bool {
        gate_enabled(self.soft_gate.as_deref()) || gate_enabled(self.full_gate.as_deref())
    }

    fn include_rotating(&self) -> bool {
        gate_enabled(self.include_rotating.as_deref())
    }
}

/// A soft secret reference the soft gate found present. Only this module
/// constructs it, and only from the registry's validated `soft_secret_refs`,
/// so holding one proves the name is a soft credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoftSecretRef {
    account_id: String,
    name: String,
    kind: SoftSecretKind,
}

impl SoftSecretRef {
    /// The registry account the reference belongs to.
    pub fn account_id(&self) -> &str {
        &self.account_id
    }

    /// The secret basename (e.g. `claude-setup-token`).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// What the secret holds.
    pub fn kind(&self) -> SoftSecretKind {
        self.kind
    }
}

/// A decrypted soft secret value. `Debug` never prints it, and the buffer is
/// overwritten on drop (best effort).
pub struct SoftSecretValue(String);

impl SoftSecretValue {
    /// The secret text (trimmed of surrounding whitespace).
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for SoftSecretValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SoftSecretValue(<redacted>)")
    }
}

impl Drop for SoftSecretValue {
    fn drop(&mut self) {
        let mut bytes = std::mem::take(&mut self.0).into_bytes();
        bytes.fill(0);
        std::hint::black_box(&bytes);
    }
}

/// The present soft secrets of a running soft gate: the only read path the
/// Tier-2a suite has.
#[derive(Debug, Clone)]
pub struct SoftSecrets {
    dir: PathBuf,
    refs: Vec<SoftSecretRef>,
}

impl SoftSecrets {
    /// Every present (and eligible) soft secret, in registry order.
    pub fn refs(&self) -> &[SoftSecretRef] {
        &self.refs
    }

    /// The present soft secret named `name`, if any. A hard reference name is
    /// never found here, even when its file exists in the directory.
    pub fn get(&self, name: &str) -> Option<&SoftSecretRef> {
        self.refs.iter().find(|r| r.name == name)
    }

    /// Read one soft secret. Refuses a reference that is not one of this
    /// gate's present soft refs.
    pub fn read(&self, secret: &SoftSecretRef) -> std::io::Result<SoftSecretValue> {
        if !self.refs.contains(secret) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("{} is not a present soft secret of this gate", secret.name),
            ));
        }
        let text = std::fs::read_to_string(self.dir.join(&secret.name))?;
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{} is empty", secret.name),
            ));
        }
        let value = SoftSecretValue(trimmed.to_string());
        drop(SoftSecretValue(text));
        Ok(value)
    }
}

/// The soft-tier gate decision plus, when it runs, the soft secrets it may read.
#[derive(Debug, Clone)]
pub struct SoftLiveGate {
    /// The tier-generic decision (tier = [`LiveTier::Soft`]).
    pub decision: LiveGateDecision,
    secrets: Option<SoftSecrets>,
}

impl SoftLiveGate {
    /// Whether the soft suite should run.
    pub fn run(&self) -> bool {
        self.decision.run
    }

    /// The readable soft secrets; `Some` iff [`Self::run`].
    pub fn secrets(&self) -> Option<&SoftSecrets> {
        self.secrets.as_ref()
    }

    /// See [`LiveGateDecision::skip_message`].
    pub fn skip_message(&self) -> Option<String> {
        self.decision.skip_message()
    }
}

/// Pure soft-tier evaluation over a caller-supplied presence probe. Probes
/// ONLY soft reference names — this is the property the soft gate's tests
/// pin with a recording probe.
pub fn evaluate_soft_live_gate_with(
    env: &SoftGateEnv,
    cred_live_dir: Option<&Path>,
    registry: &TestAccountsRegistry,
    presence: &dyn SecretPresence,
) -> SoftLiveGate {
    let include_rotating = env.include_rotating();
    let decision = evaluate_tier(
        LiveTier::Soft,
        env.gate_on(),
        include_rotating,
        cred_live_dir,
        registry,
        presence,
    );
    let secrets = match (decision.run, cred_live_dir) {
        (true, Some(dir)) => {
            let refs = registry
                .accounts
                .iter()
                .zip(&decision.accounts)
                .flat_map(|(acct, avail)| {
                    avail.present_refs.iter().filter_map(|name| {
                        // `present_refs` on the soft tier only ever holds soft
                        // names; re-derive the kind as the type's invariant.
                        let kind = soft_secret_kind(name)?;
                        debug_assert_eq!(
                            crate::registry::classify_secret_ref(name),
                            Some(SecretTier::Soft)
                        );
                        Some(SoftSecretRef {
                            account_id: acct.id.clone(),
                            name: name.clone(),
                            kind,
                        })
                    })
                })
                .collect();
            Some(SoftSecrets {
                dir: dir.to_path_buf(),
                refs,
            })
        }
        _ => None,
    };
    SoftLiveGate { decision, secrets }
}

/// Pure soft-tier evaluation against `cred_live_dir` on disk.
pub fn evaluate_soft_live_gate(
    env: &SoftGateEnv,
    cred_live_dir: Option<&Path>,
    registry: &TestAccountsRegistry,
) -> SoftLiveGate {
    evaluate_soft_live_gate_with(env, cred_live_dir, registry, &DirPresence(cred_live_dir))
}

/// Resolve the cred-live directory from the environment (see module docs).
/// Returns `None` when no candidate can be derived at all.
pub fn resolve_cred_live_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os(CRED_LIVE_DIR_ENV) {
        let dir = PathBuf::from(dir);
        if !dir.as_os_str().is_empty() {
            return Some(dir);
        }
    }
    if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR") {
        let xdg = PathBuf::from(xdg);
        if !xdg.as_os_str().is_empty() {
            return Some(xdg.join("agent-harbor").join("cred-live"));
        }
    }
    dirs::runtime_dir().map(|d| d.join("agent-harbor").join("cred-live"))
}

/// Evaluate the FULL gate from the real process environment + the embedded
/// registry (the M0 convenience).
pub fn live_gate_from_env() -> LiveGateDecision {
    let gate = std::env::var(GATE_ENV).ok();
    let dir = resolve_cred_live_dir();
    evaluate_live_gate(
        gate.as_deref(),
        dir.as_deref(),
        &TestAccountsRegistry::embedded(),
    )
}

/// Evaluate the HARD (Tier 2b) gate from the real process environment.
pub fn hard_live_gate_from_env() -> LiveGateDecision {
    let gate = std::env::var(GATE_ENV).ok();
    let dir = resolve_cred_live_dir();
    evaluate_hard_live_gate(
        gate.as_deref(),
        dir.as_deref(),
        &TestAccountsRegistry::embedded(),
    )
}

/// Evaluate the SOFT (Tier 2a) gate from the real process environment.
pub fn soft_live_gate_from_env() -> SoftLiveGate {
    let dir = resolve_cred_live_dir();
    evaluate_soft_live_gate(
        &SoftGateEnv::from_process_env(),
        dir.as_deref(),
        &TestAccountsRegistry::embedded(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_enabled_parses_truthy() {
        assert!(gate_enabled(Some("1")));
        assert!(gate_enabled(Some("TRUE")));
        assert!(gate_enabled(Some(" yes ")));
        assert!(!gate_enabled(None));
        assert!(!gate_enabled(Some("0")));
        assert!(!gate_enabled(Some("")));
    }

    #[test]
    fn soft_secret_value_debug_is_redacted() {
        let v = SoftSecretValue("fixture-not-a-secret".to_string());
        assert_eq!(format!("{v:?}"), "SoftSecretValue(<redacted>)");
        assert_eq!(v.expose(), "fixture-not-a-secret");
    }
}

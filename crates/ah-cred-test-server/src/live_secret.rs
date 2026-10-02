// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live-credential secret resolution + `AH_LIVE_CRED_TESTS` gating + self-skip.
//!
//! The gated Tier-2 suite runs against dedicated per-provider live accounts
//! whose secrets are age-encrypted in the sibling `infra` repo and decrypted,
//! on a trusted host ONLY, to a fixed per-user tmpfs directory. This module
//! resolves that directory, checks which registry accounts have all their
//! `secret_ref` files present, and produces a gate decision that makes the
//! suite **self-skip cleanly** — reporting exactly which accounts are
//! unavailable — when the gate env is unset OR the secrets are absent.
//!
//! Resolution tiers for the cred-live directory (highest precedence first):
//!   1. `$AH_CRED_LIVE_DIR` (explicit override; used on CI runners pointing at
//!      `/run/agenix/cred-live`).
//!   2. `$XDG_RUNTIME_DIR/agent-harbor/cred-live` (the per-user tmpfs location
//!      the infra `modules/cred-live/default.nix` decrypts into).
//!   3. `dirs::runtime_dir()/agent-harbor/cred-live` (fallback derivation).
//!
//! NO secret material is ever written by this crate; it only checks presence.

use std::path::{Path, PathBuf};

use crate::registry::TestAccountsRegistry;

/// Environment variable that gates the Tier-2 live suite.
pub const GATE_ENV: &str = "AH_LIVE_CRED_TESTS";
/// Environment variable that overrides the decrypted cred-live directory.
pub const CRED_LIVE_DIR_ENV: &str = "AH_CRED_LIVE_DIR";

/// Why the live suite is not running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// `AH_LIVE_CRED_TESTS` is unset / not truthy.
    GateDisabled,
    /// The gate is enabled, but no account has all of its secrets present.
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

/// Availability of a single account's secret material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountAvailability {
    pub id: String,
    /// True iff every `secret_ref` for the account resolves to a non-empty file.
    pub available: bool,
    /// The `secret_ref` basenames that are missing or empty.
    pub missing_refs: Vec<String>,
}

/// The outcome of evaluating the live-suite gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveGateDecision {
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
    /// Account ids that ARE runnable (all secrets present).
    pub fn available_accounts(&self) -> Vec<String> {
        self.accounts.iter().filter(|a| a.available).map(|a| a.id.clone()).collect()
    }

    /// Account ids that are NOT runnable (some/all secrets absent).
    pub fn unavailable_accounts(&self) -> Vec<String> {
        self.accounts.iter().filter(|a| !a.available).map(|a| a.id.clone()).collect()
    }

    /// A human-readable, test-log-friendly skip message naming the missing
    /// accounts. `None` when the suite should run.
    pub fn skip_message(&self) -> Option<String> {
        let reason = self.skip_reason?;
        let unavailable = self.unavailable_accounts();
        Some(format!(
            "SKIP live credential suite: {}. Unavailable accounts: [{}]",
            reason.as_str(),
            unavailable.join(", ")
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

/// True iff `dir/<name>` exists and is a non-empty regular file.
fn secret_present(dir: &Path, name: &str) -> bool {
    let path = dir.join(name);
    match std::fs::metadata(&path) {
        Ok(meta) => meta.is_file() && meta.len() > 0,
        Err(_) => false,
    }
}

/// Pure gate evaluation over explicit inputs — the testable core.
///
/// * `gate_value`   — the raw `AH_LIVE_CRED_TESTS` value (or `None` if unset).
/// * `cred_live_dir`— the resolved secrets directory (or `None` if none could
///   be determined).
/// * `registry`     — the accounts + their required `secret_ref`s.
pub fn evaluate_live_gate(
    gate_value: Option<&str>,
    cred_live_dir: Option<&Path>,
    registry: &TestAccountsRegistry,
) -> LiveGateDecision {
    // Availability is computed regardless, so the skip message can always name
    // the unavailable accounts.
    let accounts: Vec<AccountAvailability> = registry
        .accounts
        .iter()
        .map(|acct| {
            let missing_refs: Vec<String> = match cred_live_dir {
                Some(dir) => {
                    acct.secret_refs.iter().filter(|r| !secret_present(dir, r)).cloned().collect()
                }
                // No directory at all => everything is missing.
                None => acct.secret_refs.clone(),
            };
            AccountAvailability {
                id: acct.id.clone(),
                available: missing_refs.is_empty() && !acct.secret_refs.is_empty(),
                missing_refs,
            }
        })
        .collect();

    if !gate_enabled(gate_value) {
        return LiveGateDecision {
            run: false,
            skip_reason: Some(SkipReason::GateDisabled),
            cred_live_dir: cred_live_dir.map(Path::to_path_buf),
            accounts,
        };
    }

    let any_available = accounts.iter().any(|a| a.available);
    if !any_available {
        return LiveGateDecision {
            run: false,
            skip_reason: Some(SkipReason::SecretsUnavailable),
            cred_live_dir: cred_live_dir.map(Path::to_path_buf),
            accounts,
        };
    }

    LiveGateDecision {
        run: true,
        skip_reason: None,
        cred_live_dir: cred_live_dir.map(Path::to_path_buf),
        accounts,
    }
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

/// Evaluate the gate from the real process environment + the embedded registry.
/// This is the convenience most gated tests call.
pub fn live_gate_from_env() -> LiveGateDecision {
    let gate = std::env::var(GATE_ENV).ok();
    let dir = resolve_cred_live_dir();
    let registry = TestAccountsRegistry::embedded();
    evaluate_live_gate(gate.as_deref(), dir.as_deref(), &registry)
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
}

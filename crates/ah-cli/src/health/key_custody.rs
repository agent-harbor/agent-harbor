// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **Key custody** section of `ah health` (SDS21, deliverable 5).
//!
//! `specs/Sensitive-Store-Key-Custody.md` § "Visible degradation": "The daemon
//! reports the active protection level (Tier 1, Tier 2, and which components
//! are active or failed) in `ah health` ... With Tier 2 absent or failed, read
//! budgets shrink and step-up thresholds tighten automatically."
//!
//! This section reports the active [`ProtectionTier`] and the read budget it
//! selects, so a weaker machine's tighter budget is visible rather than silent.
//! The budget-tiering is the custody crate's
//! ([`ah_key_custody::budget`]); this module only detects the tier and renders
//! it. The detection is deliberately conservative: a tier counts as active only
//! when its evidence is present on the host, so an absent custody service reads
//! as `none` rather than being assumed.

use ah_key_custody::budget::{self, ProtectionTier};
use serde::Serialize;
use std::fmt::Write as _;
use std::path::Path;

/// The conventional path of the Tier-1 custody service socket (the NixOS
/// module's `RuntimeDirectory`; see `nix/nixos-modules/ah-key-custody.nix`).
/// Its presence is the evidence that the Tier-1 service is active on this host.
const CUSTODY_SOCKET: &str = "/run/ah-key-custody/custody.sock";

/// The bpffs marker a loaded Tier-2 BPF-LSM policy pins (SDS24). Its presence,
/// together with `bpf` in the kernel's active LSM list, is the evidence that
/// Tier 2 is active.
const TIER2_BPF_MARKER: &str = "/sys/fs/bpf/ah-key-custody";

/// The active read budget, as `ah health` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BudgetView {
    /// Transcript/fetch reads per window.
    pub sessions: u32,
    /// List snippets per window.
    pub snippets: u32,
    /// Content bytes per window.
    pub bytes: u64,
}

impl From<budget::BudgetLimits> for BudgetView {
    fn from(limits: budget::BudgetLimits) -> Self {
        Self {
            sessions: limits.sessions,
            snippets: limits.snippets,
            bytes: limits.bytes,
        }
    }
}

/// The `key_custody` JSON object and the Key custody section's data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct KeyCustodyReport {
    /// The active protection tier's stable label (`none`, `tier1`,
    /// `tier1+tier2`).
    pub tier: &'static str,
    /// A one-line description of what the tier protects.
    pub description: &'static str,
    /// Whether the Tier-1 custody service is active.
    pub tier1_active: bool,
    /// Whether a Tier-2 kernel policy is active.
    pub tier2_active: bool,
    /// The read budget the active tier selects — tightened when only Tier 1 is
    /// active, tightest when neither tier is.
    pub budget: BudgetView,
}

/// The report for a given active `tier`. Pure, so the tightening is tested
/// without touching the host.
fn report_for(tier: ProtectionTier) -> KeyCustodyReport {
    KeyCustodyReport {
        tier: tier.label(),
        description: tier.description(),
        tier1_active: matches!(tier, ProtectionTier::Tier1 | ProtectionTier::Tier1Tier2),
        tier2_active: matches!(tier, ProtectionTier::Tier1Tier2),
        budget: budget::limits_for(tier).into(),
    }
}

/// Whether a Tier-2 BPF-LSM policy is active on this host: `bpf` is an active
/// LSM and the policy's bpffs marker is pinned.
fn tier2_active() -> bool {
    let bpf_lsm = std::fs::read_to_string("/sys/kernel/security/lsm")
        .map(|lsm| lsm.split(',').any(|name| name.trim() == "bpf"))
        .unwrap_or(false);
    bpf_lsm && Path::new(TIER2_BPF_MARKER).exists()
}

/// Whether the Tier-1 custody service is active: its socket is present.
fn tier1_active() -> bool {
    Path::new(CUSTODY_SOCKET).exists()
}

/// The active protection tier on this host, from the evidence present.
fn detect_tier() -> ProtectionTier {
    match (tier1_active(), tier2_active()) {
        (true, true) => ProtectionTier::Tier1Tier2,
        (true, false) => ProtectionTier::Tier1,
        // Tier 2 cannot be active without Tier 1 (it guards the custody
        // service's clients), so a lone Tier-2 marker still reads as none.
        (false, _) => ProtectionTier::None,
    }
}

/// The Key custody report for the running host.
pub(crate) fn collect() -> KeyCustodyReport {
    report_for(detect_tier())
}

/// The section as plain text.
pub(crate) fn format_human(report: &KeyCustodyReport) -> String {
    let mut text = String::from("\nKey custody\n");
    let _ = writeln!(
        text,
        "  {:<17}{} ({})",
        "protection", report.tier, report.description
    );
    let _ = writeln!(
        text,
        "  {:<17}{} sessions, {} snippets, {} bytes/window",
        "read budget", report.budget.sessions, report.budget.snippets, report.budget.bytes
    );
    if report.tier1_active && !report.tier2_active {
        let _ = writeln!(text, "  {:<17}Tier 2 absent — budgets tightened", "");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tier1_only_reports_the_tightened_budget() {
        let report = report_for(ProtectionTier::Tier1);
        assert_eq!(report.tier, "tier1");
        assert!(report.tier1_active && !report.tier2_active);
        // The budget is the tightened Tier-1 value, not the full budget.
        assert_eq!(report.budget, BudgetView::from(budget::TIER1_LIMITS));
        assert_ne!(report.budget, BudgetView::from(budget::FULL_LIMITS));

        // The full Tier 1 + Tier 2 budget is strictly larger: the tightening
        // when Tier 2 is absent is real, not cosmetic.
        let full = report_for(ProtectionTier::Tier1Tier2);
        assert!(full.budget.sessions > report.budget.sessions);
        assert!(full.budget.bytes > report.budget.bytes);

        // And with no custody service at all, the budget is tighter still.
        let none = report_for(ProtectionTier::None);
        assert!(report.budget.sessions > none.budget.sessions);
    }

    #[test]
    fn the_human_section_names_the_tier_and_the_budget() {
        let text = format_human(&report_for(ProtectionTier::Tier1));
        assert!(text.contains("Key custody\n"), "{text}");
        assert!(text.contains("protection"), "{text}");
        assert!(text.contains("tier1"), "{text}");
        assert!(
            text.contains(&format!("{} sessions", budget::TIER1_LIMITS.sessions)),
            "{text}"
        );
        assert!(text.contains("budgets tightened"), "{text}");
    }

    #[test]
    fn json_carries_the_tier_and_budget() {
        let json = serde_json::to_value(report_for(ProtectionTier::Tier1Tier2)).expect("serialize");
        assert_eq!(json["tier"], "tier1+tier2");
        assert_eq!(json["tier1_active"], true);
        assert_eq!(json["tier2_active"], true);
        assert_eq!(json["budget"]["sessions"], budget::FULL_LIMITS.sessions);
    }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The read budget the custody service charges every content read against, and
//! how it tightens with the active protection tier.
//!
//! Normative text: `specs/Sensitive-Store-Key-Custody.md` § Tier 1 ("answers
//! queries ... with results that are masked and charged to the caller's read
//! budget") and § "Visible degradation" ("With Tier 2 absent or failed, read
//! budgets shrink"), composed with the SDS6 model
//! (`specs/Sensitive-Data-Sources.md` § Read budgets): a sliding window of
//! sessions, snippets and bytes per principal.
//!
//! SDS6 already implements the server-side budget ledger
//! (`data_access/budget.rs`) with the full sliding-window machinery. That
//! ledger lives in the daemon's data-access layer and cannot be depended on
//! from this foundational crate without inverting the layering, so this is the
//! focused budget the custody service's own response path charges against (the
//! milestone permits a focused budget type in the custody crate). Its limits
//! and the full SDS6 ledger must stay in step; see the crate's Outstanding
//! Tasks.
//!
//! The absolute tightening factors between tiers are a spec open question
//! ("Budget tightening factors ... needs data from real use"), so the values
//! here are deliberate placeholders: what matters, and what is tested, is the
//! ordering — Tier 1 alone is strictly tighter than Tier 1 + Tier 2, and no
//! tier is tighter than Tier 1 alone.

/// The protection tier that is actually active on a host
/// (`specs/Sensitive-Store-Key-Custody.md` § Protection tiers). Reported in
/// `ah health`; the active tier selects the read budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtectionTier {
    /// Neither the custody service nor a kernel policy is active: the OS store
    /// alone binds the key. Budgets are at their tightest.
    None,
    /// The Tier-1 custody service is active (keys held by a separate identity,
    /// masked and budgeted queries), but no Tier-2 kernel policy. Budgets are
    /// tightened relative to a full Tier-1 + Tier-2 install.
    Tier1,
    /// Tier 1 and a Tier-2 kernel policy are both active: the full budget.
    Tier1Tier2,
}

impl ProtectionTier {
    /// A short, stable label for `ah health` and diagnostics.
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Tier1 => "tier1",
            Self::Tier1Tier2 => "tier1+tier2",
        }
    }

    /// A one-line human description of what the tier protects.
    pub fn description(self) -> &'static str {
        match self {
            Self::None => "no key-custody service (OS store only)",
            Self::Tier1 => "Tier 1 key-custody service (keys held by a separate identity)",
            Self::Tier1Tier2 => "Tier 1 custody service + Tier 2 kernel policy",
        }
    }
}

/// A read budget's limits over its window: how many search sessions, how many
/// list snippets, and how many content bytes a principal may read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetLimits {
    /// Transcript/fetch reads (the SDS6 "sessions-per-hour").
    pub sessions: u32,
    /// List snippets (the SDS6 "snippets-per-hour").
    pub snippets: u32,
    /// Content bytes (the SDS6 "bytes-per-hour").
    pub bytes: u64,
}

/// The full budget when every tier is active — the SDS6 defaults
/// (`data_access/budget.rs`: 30 sessions, 1000 snippets, 4 MiB per hour).
pub const FULL_LIMITS: BudgetLimits = BudgetLimits {
    sessions: 30,
    snippets: 1000,
    bytes: 4 * 1024 * 1024,
};

/// Tightened limits when only Tier 1 is active (Tier 2 absent or failed):
/// strictly smaller than [`FULL_LIMITS`] on every axis, so a weaker machine
/// leaks less per unit of time.
pub const TIER1_LIMITS: BudgetLimits = BudgetLimits {
    sessions: 10,
    snippets: 200,
    bytes: 1024 * 1024,
};

/// The tightest limits, when no custody service is active at all: smaller than
/// [`TIER1_LIMITS`] on every axis.
pub const NONE_LIMITS: BudgetLimits = BudgetLimits {
    sessions: 3,
    snippets: 30,
    bytes: 256 * 1024,
};

/// The read budget for a given active protection tier. Budgets tighten as the
/// tier weakens ([`FULL_LIMITS`] ≥ [`TIER1_LIMITS`] ≥ [`NONE_LIMITS`] on every
/// axis).
pub fn limits_for(tier: ProtectionTier) -> BudgetLimits {
    match tier {
        ProtectionTier::Tier1Tier2 => FULL_LIMITS,
        ProtectionTier::Tier1 => TIER1_LIMITS,
        ProtectionTier::None => NONE_LIMITS,
    }
}

/// Why a charge was refused: the axis that was exhausted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChargeError {
    /// No session reads remain in the window.
    SessionsExhausted,
    /// No snippet reads remain in the window.
    SnippetsExhausted,
    /// The byte budget for the window is exhausted.
    BytesExhausted,
}

impl ChargeError {
    /// A stable wire/diagnostic spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionsExhausted => "sessions-exhausted",
            Self::SnippetsExhausted => "snippets-exhausted",
            Self::BytesExhausted => "bytes-exhausted",
        }
    }
}

/// A principal's read budget: its limits and what it has spent. Charges are
/// applied atomically — a charge that would exceed any limit spends nothing
/// and is refused, so a read that does not fit is never served (the SDS6
/// "check and charge in one locked step" rule).
#[derive(Debug, Clone)]
pub struct ReadBudget {
    limits: BudgetLimits,
    used_sessions: u32,
    used_snippets: u32,
    used_bytes: u64,
}

impl ReadBudget {
    /// A fresh budget with `limits`.
    pub fn new(limits: BudgetLimits) -> Self {
        Self {
            limits,
            used_sessions: 0,
            used_snippets: 0,
            used_bytes: 0,
        }
    }

    /// A fresh budget tightened for the active protection `tier`.
    pub fn for_tier(tier: ProtectionTier) -> Self {
        Self::new(limits_for(tier))
    }

    /// The limits this budget was built with (after any step-up increments).
    pub fn limits(&self) -> BudgetLimits {
        self.limits
    }

    /// Charge one session read plus `bytes` of content. Spends nothing and
    /// refuses if either the session count or the byte budget would be
    /// exceeded.
    pub fn charge_session(&mut self, bytes: u64) -> Result<(), ChargeError> {
        if self.used_sessions >= self.limits.sessions {
            return Err(ChargeError::SessionsExhausted);
        }
        if self.used_bytes.saturating_add(bytes) > self.limits.bytes {
            return Err(ChargeError::BytesExhausted);
        }
        self.used_sessions += 1;
        self.used_bytes += bytes;
        Ok(())
    }

    /// Charge one snippet read plus `bytes`. Spends nothing and refuses if
    /// either the snippet count or the byte budget would be exceeded.
    pub fn charge_snippet(&mut self, bytes: u64) -> Result<(), ChargeError> {
        if self.used_snippets >= self.limits.snippets {
            return Err(ChargeError::SnippetsExhausted);
        }
        if self.used_bytes.saturating_add(bytes) > self.limits.bytes {
            return Err(ChargeError::BytesExhausted);
        }
        self.used_snippets += 1;
        self.used_bytes += bytes;
        Ok(())
    }

    /// Add a step-up increment to this budget's limits (a granted step-up
    /// raises the ceiling for the window). See [`crate::stepup`].
    pub fn grant(&mut self, increment: crate::stepup::BudgetIncrement) {
        self.limits.sessions = self.limits.sessions.saturating_add(increment.sessions);
        self.limits.snippets = self.limits.snippets.saturating_add(increment.snippets);
        self.limits.bytes = self.limits.bytes.saturating_add(increment.bytes);
    }

    /// Sessions still available in the window.
    pub fn remaining_sessions(&self) -> u32 {
        self.limits.sessions.saturating_sub(self.used_sessions)
    }

    /// Snippets still available in the window.
    pub fn remaining_snippets(&self) -> u32 {
        self.limits.snippets.saturating_sub(self.used_snippets)
    }

    /// Content bytes still available in the window.
    pub fn remaining_bytes(&self) -> u64 {
        self.limits.bytes.saturating_sub(self.used_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budgets_tighten_as_the_tier_weakens() {
        let full = limits_for(ProtectionTier::Tier1Tier2);
        let tier1 = limits_for(ProtectionTier::Tier1);
        let none = limits_for(ProtectionTier::None);
        // Strictly tighter on every axis as the tier weakens.
        assert!(full.sessions > tier1.sessions && tier1.sessions > none.sessions);
        assert!(full.snippets > tier1.snippets && tier1.snippets > none.snippets);
        assert!(full.bytes > tier1.bytes && tier1.bytes > none.bytes);
        // Tier 1 alone is the SDS6 defaults tightened, not the full budget.
        assert_eq!(full, FULL_LIMITS);
        assert_eq!(tier1, TIER1_LIMITS);
    }

    #[test]
    fn a_charge_that_does_not_fit_spends_nothing() {
        let mut budget = ReadBudget::new(BudgetLimits {
            sessions: 1,
            snippets: 1,
            bytes: 100,
        });
        // A session that exceeds the byte budget is refused and spends nothing.
        assert_eq!(budget.charge_session(200), Err(ChargeError::BytesExhausted));
        assert_eq!(budget.remaining_sessions(), 1);
        assert_eq!(budget.remaining_bytes(), 100);
        // One that fits is charged.
        assert_eq!(budget.charge_session(40), Ok(()));
        assert_eq!(budget.remaining_sessions(), 0);
        assert_eq!(budget.remaining_bytes(), 60);
        // The next session is refused on the session count.
        assert_eq!(
            budget.charge_session(10),
            Err(ChargeError::SessionsExhausted)
        );
        assert_eq!(budget.remaining_bytes(), 60);
    }

    #[test]
    fn a_grant_raises_the_ceiling() {
        let mut budget = ReadBudget::new(BudgetLimits {
            sessions: 1,
            snippets: 0,
            bytes: 10,
        });
        assert_eq!(budget.charge_session(10), Ok(()));
        assert_eq!(
            budget.charge_session(1),
            Err(ChargeError::SessionsExhausted)
        );
        budget.grant(crate::stepup::BudgetIncrement {
            sessions: 2,
            snippets: 0,
            bytes: 10,
        });
        assert_eq!(budget.charge_session(10), Ok(()));
    }
}

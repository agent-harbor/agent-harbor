// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Step-up on Linux: a hardware-token touch where one is enrolled, otherwise
//! weaker evidence with a smaller budget increment.
//!
//! Normative text: `specs/Sensitive-Store-Key-Custody.md` § Tier 1, "Step-up
//! only on trusted input surfaces": "Linux has no equivalent on X11 ... On
//! Linux, step-up therefore leans on a hardware-token touch where one is
//! enrolled, and otherwise counts as weaker evidence (smaller budget
//! increments)."
//!
//! The hardware-token boundary is modelled as a trait seam, mirroring SDS20's
//! [`Fido2Authenticator`](../../ah_remote_holder/token/trait.Fido2Authenticator.html):
//! a real CTAP2 authenticator and a test mock both implement
//! [`HardwareToken`]. A touch is one assertion gated on user presence; without
//! presence the assertion fails and no grant is issued. Real FIDO2/CTAP2
//! hardware is outstanding (CI has no token); see the crate's Outstanding
//! Tasks.
//!
//! The strength of the evidence selects the budget increment a granted step-up
//! adds ([`crate::budget::ReadBudget::grant`]): a token touch is strong
//! evidence and earns a larger increment; weaker evidence (a Wayland/polkit
//! prompt, or a passphrase on X11, where another same-user process could in
//! principle drive the surface) earns a smaller one.

use std::fmt;

/// A hardware token (FIDO2/CTAP2) that proves user presence with a touch. One
/// [`HardwareToken::touch`] is one assertion and requires a fresh gesture; it
/// fails with [`StepUpError::NoUserPresence`] when the user is not present.
/// This is the seam a real authenticator sits behind.
pub trait HardwareToken {
    /// Perform one presence-gated assertion (a touch). `Ok(())` once the user
    /// has touched the token.
    fn touch(&self) -> Result<(), StepUpError>;
}

/// Why a step-up did not produce a grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepUpError {
    /// The enrolled token performed no assertion because the user was not
    /// present (no touch).
    NoUserPresence,
    /// The token could not be reached or the assertion failed.
    TokenUnavailable(String),
}

impl fmt::Display for StepUpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoUserPresence => f.write_str("the token performed no assertion (no touch)"),
            Self::TokenUnavailable(why) => write!(f, "the token was unavailable: {why}"),
        }
    }
}

impl std::error::Error for StepUpError {}

/// How strong the evidence a step-up produced is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceStrength {
    /// A hardware-token touch: another same-user process cannot produce it.
    HardwareToken,
    /// Weaker evidence (no token enrolled): a Wayland/polkit prompt or an X11
    /// passphrase, which a same-user process could in principle drive.
    Weak,
}

impl EvidenceStrength {
    /// A stable label for `ah health`, audit and diagnostics.
    pub fn label(self) -> &'static str {
        match self {
            Self::HardwareToken => "hardware-token",
            Self::Weak => "weak",
        }
    }
}

/// The amount a granted step-up adds to a [`crate::budget::ReadBudget`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetIncrement {
    /// Added session reads.
    pub sessions: u32,
    /// Added snippet reads.
    pub snippets: u32,
    /// Added content bytes.
    pub bytes: u64,
}

/// The increment a hardware-token touch earns — strong evidence, larger
/// increment.
pub const STRONG_INCREMENT: BudgetIncrement = BudgetIncrement {
    sessions: 20,
    snippets: 500,
    bytes: 4 * 1024 * 1024,
};

/// The increment weaker evidence earns — strictly smaller than
/// [`STRONG_INCREMENT`] on every axis.
pub const WEAK_INCREMENT: BudgetIncrement = BudgetIncrement {
    sessions: 5,
    snippets: 100,
    bytes: 512 * 1024,
};

/// The budget increment for a given evidence strength.
pub fn increment_for(strength: EvidenceStrength) -> BudgetIncrement {
    match strength {
        EvidenceStrength::HardwareToken => STRONG_INCREMENT,
        EvidenceStrength::Weak => WEAK_INCREMENT,
    }
}

/// A granted step-up: the evidence that backed it and the budget increment it
/// earns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepUpGrant {
    /// How strong the evidence was.
    pub strength: EvidenceStrength,
    /// The increment to apply to the read budget.
    pub increment: BudgetIncrement,
}

/// Perform a Linux step-up. When a hardware token is enrolled, require a touch
/// (one presence-gated assertion) and grant the strong increment; without a
/// token, the step-up rests on weaker evidence and grants the smaller
/// increment.
///
/// A token enrolled but not touched (no user presence) yields no grant — the
/// touch is what makes the evidence strong, so it is never skipped.
pub fn step_up(token: Option<&dyn HardwareToken>) -> Result<StepUpGrant, StepUpError> {
    let strength = match token {
        Some(token) => {
            token.touch()?;
            EvidenceStrength::HardwareToken
        }
        None => EvidenceStrength::Weak,
    };
    Ok(StepUpGrant {
        strength,
        increment: increment_for(strength),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    // A mock hardware token. Mock justification: CI has no CTAP2 authenticator
    // (real FIDO2/CTAP2 transport is outstanding per the crate's Outstanding
    // Tasks), so the test stands a token in for the hardware boundary only. It
    // counts assertions so the test can prove a touch is required and happens
    // exactly when a grant is issued; everything else (the strength→increment
    // mapping, the budget it feeds) is the real code.
    struct MockToken {
        present: bool,
        assertions: Cell<u32>,
    }

    impl HardwareToken for MockToken {
        fn touch(&self) -> Result<(), StepUpError> {
            if !self.present {
                return Err(StepUpError::NoUserPresence);
            }
            self.assertions.set(self.assertions.get() + 1);
            Ok(())
        }
    }

    #[test]
    fn a_token_touch_earns_a_larger_increment_than_weak_evidence() {
        let token = MockToken {
            present: true,
            assertions: Cell::new(0),
        };
        let strong = step_up(Some(&token)).expect("present token grants");
        assert_eq!(strong.strength, EvidenceStrength::HardwareToken);
        assert_eq!(token.assertions.get(), 1, "the touch is one assertion");

        let weak = step_up(None).expect("weak evidence still grants");
        assert_eq!(weak.strength, EvidenceStrength::Weak);

        // The whole point: the token's increment is strictly larger on every
        // axis, so an enrolled token earns more budget than no token.
        assert!(strong.increment.sessions > weak.increment.sessions);
        assert!(strong.increment.snippets > weak.increment.snippets);
        assert!(strong.increment.bytes > weak.increment.bytes);
    }

    #[test]
    fn an_enrolled_token_without_presence_grants_nothing() {
        let token = MockToken {
            present: false,
            assertions: Cell::new(0),
        };
        assert_eq!(step_up(Some(&token)), Err(StepUpError::NoUserPresence));
        // No assertion was recorded: a no-presence token performs no touch,
        // so "a touch is required" is enforced by the touch, not incidental.
        assert_eq!(token.assertions.get(), 0);
    }

    #[test]
    fn the_increment_feeds_the_real_budget() {
        use crate::budget::{BudgetLimits, ReadBudget};
        let mut budget = ReadBudget::new(BudgetLimits {
            sessions: 0,
            snippets: 0,
            bytes: 0,
        });
        let token = MockToken {
            present: true,
            assertions: Cell::new(0),
        };
        let grant = step_up(Some(&token)).expect("grant");
        budget.grant(grant.increment);
        assert_eq!(budget.remaining_sessions(), STRONG_INCREMENT.sessions);
        assert_eq!(budget.remaining_bytes(), STRONG_INCREMENT.bytes);
    }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The typed failures of a one-shot call (specs/One-Shot-LLM-Calls.md
//! § Outputs). The caller decides what each means; the library only says
//! which one happened.

/// Why a call returned no answer. Each carries a short message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OneShotFailure {
    /// The deadline passed before an answer; the launch's process group was
    /// killed.
    #[error("timeout: {0}")]
    Timeout(String),
    /// The tier has no model for the agent (`no_fast_model` for `fast`,
    /// `no_tier_model` for another tier). The call never runs on another
    /// model in its place.
    #[error("{}: {message}", Self::tier_code(.tier))]
    NoTierModel { tier: String, message: String },
    /// The agent has no row in the one-shot table, or none for its version.
    #[error("no_one_shot_mode: {0}")]
    NoOneShotMode(String),
    /// The launch found no account that could serve the call.
    #[error("no_account: {0}")]
    NoAccount(String),
    /// The agent exited, or was killed, without an answer.
    #[error("harness_failed: {0}")]
    HarnessFailed(String),
    /// `answer = json`, and the answer does not parse or does not match the
    /// schema. The raw text is kept.
    #[error("invalid_answer: {message}")]
    InvalidAnswer { message: String, raw: String },
    /// Any other failure, with its cause.
    #[error("error: {0}")]
    Error(String),
}

impl OneShotFailure {
    fn tier_code(tier: &str) -> &'static str {
        if tier == "fast" {
            "no_fast_model"
        } else {
            "no_tier_model"
        }
    }

    /// The failure's stable code, as the spec names it and as callers log it
    /// (`timeout`, `no_fast_model`, …).
    pub fn code(&self) -> &'static str {
        match self {
            Self::Timeout(_) => "timeout",
            Self::NoTierModel { tier, .. } => Self::tier_code(tier),
            Self::NoOneShotMode(_) => "no_one_shot_mode",
            Self::NoAccount(_) => "no_account",
            Self::HarnessFailed(_) => "harness_failed",
            Self::InvalidAnswer { .. } => "invalid_answer",
            Self::Error(_) => "error",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The codes are the spec's names, and the tier code follows the tier.
    #[test]
    #[serial_test::parallel(env)]
    fn codes_are_the_spec_names() {
        let fast = OneShotFailure::NoTierModel {
            tier: "fast".into(),
            message: "m".into(),
        };
        assert_eq!(fast.code(), "no_fast_model");
        assert_eq!(fast.to_string(), "no_fast_model: m");
        let strongest = OneShotFailure::NoTierModel {
            tier: "strongest".into(),
            message: "m".into(),
        };
        assert_eq!(strongest.code(), "no_tier_model");
        assert_eq!(OneShotFailure::Timeout("t".into()).code(), "timeout");
        assert_eq!(
            OneShotFailure::InvalidAnswer {
                message: "m".into(),
                raw: "r".into()
            }
            .code(),
            "invalid_answer"
        );
    }
}

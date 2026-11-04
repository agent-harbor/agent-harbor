// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Deep-research brief attribution (`specs/Public-Telemetry-Badges.md`
//! § "Deep research briefs").
//!
//! A deep-research run of a session (`ah ask --deep-research`) produces one
//! brief per provider that answered. The badge counts briefs, so each needs a
//! stable identity that says nothing about its content: [`brief_id`] is a
//! domain-separated SHA-256 of the brief text, computed in the process that
//! holds the brief. The text itself never leaves that process. The provider is
//! reduced to the closed set the event carries ([`provider_for`]).

use ah_rest_api_contract::DeepResearchProvider;
use sha2::{Digest, Sha256};

/// Domain-separation prefix of a brief id, so a brief id never equals a
/// repository or project fingerprint of the same bytes.
pub const BRIEF_ID_DOMAIN: &str = "ah-badge-brief-v1:";

/// `hex(SHA256("ah-badge-brief-v1:" || brief))`: the same brief always has
/// the same id, and the id reveals nothing about the brief.
pub fn brief_id(brief: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(BRIEF_ID_DOMAIN.as_bytes());
    digest.update(brief.as_bytes());
    digest.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The research provider a deep-research result came from, by the provider
/// name `ah ask` reports for it (`chatgpt`, `claude`, `gemini`, `perplexity`,
/// or a local agent's name). Matching is case-insensitive; every name outside
/// the four research services, including every local agent, is
/// [`DeepResearchProvider::Other`].
pub fn provider_for(name: &str) -> DeepResearchProvider {
    match name.trim().to_ascii_lowercase().as_str() {
        "chatgpt" => DeepResearchProvider::ChatgptPro,
        "gemini" => DeepResearchProvider::GeminiDeepResearch,
        "claude" => DeepResearchProvider::ClaudeResearch,
        "perplexity" => DeepResearchProvider::Perplexity,
        _ => DeepResearchProvider::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brief_ids_are_stable_blinded_and_domain_separated() {
        let brief = "Findings: the private roadmap says X.";
        let id = brief_id(brief);
        assert_eq!(id, brief_id(brief), "stable");
        assert_ne!(id, brief_id("Findings: something else."));
        assert!(crate::is_fingerprint(&id), "64 lowercase hex: {id}");
        assert!(!id.contains("roadmap"));
        let undomained: String =
            Sha256::digest(brief.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        assert_ne!(id, undomained, "the domain prefix is part of the digest");
    }

    #[test]
    fn providers_map_onto_the_closed_set() {
        assert_eq!(provider_for("chatgpt"), DeepResearchProvider::ChatgptPro);
        assert_eq!(
            provider_for("Gemini"),
            DeepResearchProvider::GeminiDeepResearch
        );
        assert_eq!(provider_for("claude"), DeepResearchProvider::ClaudeResearch);
        assert_eq!(provider_for("perplexity"), DeepResearchProvider::Perplexity);
        for other in ["grok", "codex", "unknown", ""] {
            assert_eq!(provider_for(other), DeepResearchProvider::Other, "{other}");
        }
    }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An account's plan as the subscription model reads it
//! (specs/Account-Limits-Dashboard.md § "Plans and subscriptions"; the limits
//! page's G2).
//!
//! The account limits dashboard knows an account's limit provider and the
//! free-form plan string its credential facts state (`plan_tier`). This module
//! maps the provider onto the subscription family and classifies the plan
//! string through the family's tier vocabulary, so a known tier renders by its
//! canonical name and an unknown one is kept **verbatim** (rule: never drop an
//! unknown tier or SKU string). Which surfaces a subscription entitles (one
//! universal-X subscription backing both Grok and Cursor) needs the Grok
//! subscriptions adapter (milestone SM2); until then the view states none.

use crate::classified::{Classified, Vocabulary};
use crate::model::{KnownTier, ProviderFamily};

/// The limit providers whose accounts belong to a modelled subscription
/// family, by the dashboard's stored spelling (`ah_account_limits::LimitProvider`).
/// API-key providers bill per token and have no subscription; they are absent.
const LIMIT_PROVIDER_FAMILIES: &[(&str, ProviderFamily)] = &[
    ("xai", ProviderFamily::Grok),
    ("cursor", ProviderFamily::Cursor),
    ("google-code-assist", ProviderFamily::Google),
    ("moonshot", ProviderFamily::Moonshot),
    ("kimi-code", ProviderFamily::KimiCode),
    ("zai", ProviderFamily::Zai),
    ("minimax", ProviderFamily::MiniMax),
];

/// The subscription family of a limit provider, if it is a modelled one.
pub fn family_for_limit_provider(limit_provider: &str) -> Option<ProviderFamily> {
    LIMIT_PROVIDER_FAMILIES
        .iter()
        .find(|(spelling, _)| *spelling == limit_provider)
        .map(|(_, family)| *family)
}

/// An account's plan, classified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanView {
    /// The subscription family.
    pub family: ProviderFamily,
    /// The plan's tier: `Known` by the vocabulary, else the provider's string
    /// unchanged; `None` when no plan was stated.
    pub tier: Option<Classified<KnownTier>>,
}

impl PlanView {
    /// The family's canonical spelling (`grok`, `minimax`, …).
    pub fn family_name(&self) -> &'static str {
        self.family.canonical()
    }

    /// The known tier's canonical id (`x.premium_plus`, `SuperGrok Heavy`:
    /// the vocabulary's first label), if the tier is known.
    pub fn tier_name(&self) -> Option<&'static str> {
        match &self.tier {
            Some(Classified::Known(tier)) => Some(tier.canonical()),
            _ => None,
        }
    }
}

/// The plan view of an account whose limit provider is `limit_provider` and
/// whose credential facts state `plan` (blank counts as none). `None` for a
/// provider without a modelled subscription family.
pub fn plan_view(limit_provider: &str, plan: Option<&str>) -> Option<PlanView> {
    let family = family_for_limit_provider(limit_provider)?;
    let tier = plan
        .map(str::trim)
        .filter(|plan| !plan.is_empty())
        .map(Classified::<KnownTier>::from_raw);
    Some(PlanView { family, tier })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grok_tiers_classify_and_unknown_tiers_stay_verbatim() {
        let heavy = plan_view("xai", Some("SUBSCRIPTION_TIER_SUPERGROK_HEAVY")).expect("grok");
        assert_eq!(heavy.family_name(), "grok");
        assert_eq!(
            heavy.tier,
            Some(Classified::Known(KnownTier::SuperGrokHeavy))
        );
        assert_eq!(heavy.tier_name(), Some("SuperGrok Heavy"));

        let novel = plan_view("xai", Some("SUBSCRIPTION_TIER_SUPERGROK_ULTRA")).expect("grok");
        assert_eq!(
            novel.tier,
            Some(Classified::Unknown(
                "SUBSCRIPTION_TIER_SUPERGROK_ULTRA".into()
            )),
            "an unknown tier is kept exactly as sent"
        );
        assert_eq!(novel.tier_name(), None);
    }

    #[test]
    fn every_modelled_provider_maps_and_others_do_not() {
        for (provider, family) in [
            ("cursor", ProviderFamily::Cursor),
            ("google-code-assist", ProviderFamily::Google),
            ("moonshot", ProviderFamily::Moonshot),
            ("kimi-code", ProviderFamily::KimiCode),
            ("zai", ProviderFamily::Zai),
            ("minimax", ProviderFamily::MiniMax),
        ] {
            let view = plan_view(provider, Some("pro")).expect(provider);
            assert_eq!(view.family, family);
            assert_eq!(view.tier, Some(Classified::Unknown("pro".into())));
        }
        for provider in ["anthropic", "openai-api", "deepseek", "unknown", ""] {
            assert_eq!(plan_view(provider, Some("max")), None, "{provider}");
        }
        assert_eq!(
            plan_view("minimax", Some("   ")).expect("minimax").tier,
            None,
            "a blank plan is no plan"
        );
    }
}

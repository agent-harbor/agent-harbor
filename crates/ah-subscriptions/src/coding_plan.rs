// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Key-first recipes for coding-plan providers (specs/Subscription-Model.md,
//! "Coding-plan providers").
//!
//! Each plan's durable credential is a dashboard-minted API key (`StaticKey`),
//! sealed to HMS. The web session is a fallback only (`OAuthSession`), and the
//! Google login that produced it is never automated. A recipe is data: it names
//! the primary credential, the companion fields the key cannot work without, the
//! dashboard URLs for re-mint and upgrade guidance, and the usage probe if the
//! provider has one.

use std::collections::BTreeMap;

use crate::model::{AuthMode, ProviderFamily};

/// How to obtain, validate and re-mint a coding plan's credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodingPlanRecipe {
    /// The vendor product line.
    pub family: ProviderFamily,
    /// The durable credential. Always `StaticKey` for a coding plan.
    pub primary: AuthMode,
    /// The web-session fallback, if one is ever used. Never the primary.
    pub fallback: Option<AuthMode>,
    /// Field names a credential must carry besides the key (MiniMax needs `group_id`).
    pub required_companions: &'static [&'static str],
    /// Dashboard URLs where the key is minted and plans are upgraded, in preference order.
    pub dashboard_urls: &'static [&'static str],
    /// The provider's own usage endpoint, when one exists. `None` means
    /// "unknown, key valid": the limit is reported as unknown, not as failure.
    pub usage_probe: Option<&'static str>,
}

/// Kimi Code, bundled with the Kimi membership. Key: `MOONSHOT_API_KEY`.
const MOONSHOT: CodingPlanRecipe = CodingPlanRecipe {
    family: ProviderFamily::Moonshot,
    primary: AuthMode::StaticKey,
    fallback: Some(AuthMode::OAuthSession),
    required_companions: &[],
    dashboard_urls: &[
        "https://platform.moonshot.ai",
        "https://platform.moonshot.cn",
    ],
    usage_probe: None,
};

/// GLM Coding Plan. Anthropic-compatible key and base URL.
const ZAI: CodingPlanRecipe = CodingPlanRecipe {
    family: ProviderFamily::Zai,
    primary: AuthMode::StaticKey,
    fallback: Some(AuthMode::OAuthSession),
    required_companions: &[],
    dashboard_urls: &["https://z.ai", "https://open.bigmodel.cn"],
    usage_probe: None,
};

/// MiniMax Token Plan. The API key cannot authenticate without the group id.
const MINIMAX: CodingPlanRecipe = CodingPlanRecipe {
    family: ProviderFamily::MiniMax,
    primary: AuthMode::StaticKey,
    fallback: Some(AuthMode::OAuthSession),
    required_companions: &["group_id"],
    dashboard_urls: &["https://platform.minimax.io", "https://api.minimax.chat"],
    usage_probe: Some("token_plan/remains"),
};

/// Every coding-plan recipe this build knows.
pub const RECIPES: &[CodingPlanRecipe] = &[MOONSHOT, ZAI, MINIMAX];

/// The recipe for a family, if it is a coding-plan family.
pub fn recipe_for(family: ProviderFamily) -> Option<&'static CodingPlanRecipe> {
    RECIPES.iter().find(|recipe| recipe.family == family)
}

/// A credential is missing a companion field the recipe requires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingCompanion {
    /// The companion field that is absent or blank.
    pub field: &'static str,
    /// The dashboard to re-mint from, for the upgrade guidance message.
    pub dashboard_url: &'static str,
}

/// Check that a credential carries every companion field its recipe requires.
/// A blank value counts as missing.
pub fn validate_companions(
    recipe: &CodingPlanRecipe,
    fields: &BTreeMap<String, String>,
) -> Result<(), MissingCompanion> {
    for &field in recipe.required_companions {
        let present = fields.get(field).is_some_and(|value| !value.trim().is_empty());
        if !present {
            return Err(MissingCompanion {
                field,
                dashboard_url: recipe.dashboard_urls.first().copied().unwrap_or(""),
            });
        }
    }
    Ok(())
}

/// The user-facing guidance when a provider response no longer parses or a key is refused.
pub fn upgrade_guidance(recipe: &CodingPlanRecipe) -> String {
    let dashboards = recipe.dashboard_urls.join(" or ");
    format!(
        "{family:?} changed how it reports this plan, or the key was refused. \
         Re-create the API key at {dashboards} and import it again. \
         Your plan itself is unchanged.",
        family = recipe.family,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn every_coding_plan_is_key_first_and_web_session_is_only_fallback() {
        for recipe in RECIPES {
            assert_eq!(recipe.primary, AuthMode::StaticKey, "{:?}", recipe.family);
            assert_eq!(
                recipe.fallback,
                Some(AuthMode::OAuthSession),
                "{:?}",
                recipe.family
            );
            assert_ne!(recipe.fallback, Some(recipe.primary));
        }
    }

    #[test]
    fn every_recipe_records_a_dashboard_for_reminting() {
        for recipe in RECIPES {
            assert!(!recipe.dashboard_urls.is_empty(), "{:?}", recipe.family);
            for url in recipe.dashboard_urls {
                assert!(url.starts_with("https://"), "{url} must be https");
            }
        }
    }

    #[test]
    fn minimax_key_without_group_id_is_refused_with_its_dashboard() {
        let recipe = recipe_for(ProviderFamily::MiniMax).unwrap();
        let err = validate_companions(recipe, &fields(&[("api_key", "sk-x")])).unwrap_err();
        assert_eq!(err.field, "group_id");
        assert_eq!(err.dashboard_url, "https://platform.minimax.io");
    }

    #[test]
    fn blank_group_id_counts_as_missing() {
        let recipe = recipe_for(ProviderFamily::MiniMax).unwrap();
        let blank = validate_companions(recipe, &fields(&[("group_id", "   ")]));
        assert!(blank.is_err());
    }

    #[test]
    fn minimax_key_with_group_id_is_accepted() {
        let recipe = recipe_for(ProviderFamily::MiniMax).unwrap();
        assert!(validate_companions(recipe, &fields(&[("group_id", "1234")])).is_ok());
    }

    #[test]
    fn kimi_and_glm_need_only_the_key() {
        for family in [ProviderFamily::Moonshot, ProviderFamily::Zai] {
            let recipe = recipe_for(family).unwrap();
            assert!(recipe.required_companions.is_empty());
            assert!(validate_companions(recipe, &BTreeMap::new()).is_ok());
        }
    }

    #[test]
    fn usage_probe_is_declared_only_where_the_provider_has_one() {
        assert_eq!(
            recipe_for(ProviderFamily::MiniMax).unwrap().usage_probe,
            Some("token_plan/remains")
        );
        assert_eq!(
            recipe_for(ProviderFamily::Moonshot).unwrap().usage_probe,
            None
        );
        assert_eq!(recipe_for(ProviderFamily::Zai).unwrap().usage_probe, None);
    }

    #[test]
    fn non_coding_plan_family_has_no_recipe() {
        assert!(recipe_for(ProviderFamily::Grok).is_none());
    }

    #[test]
    fn upgrade_guidance_names_the_dashboard_and_says_the_plan_is_unchanged() {
        let text = upgrade_guidance(recipe_for(ProviderFamily::Zai).unwrap());
        assert!(text.contains("https://z.ai"));
        assert!(text.contains("Your plan itself is unchanged"));
    }
}

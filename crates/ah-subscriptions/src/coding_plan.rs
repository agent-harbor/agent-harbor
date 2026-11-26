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

/// The Anthropic-compatible API a coding plan's key is used against: the
/// `ANTHROPIC_BASE_URL` the plan's own documentation gives an agent, and the
/// provider's China origin when that is a separate service.
///
/// This is also where a key is **checked** when the plan has no usage
/// endpoint of its own ([`CodingPlanRecipe::usage_probe`]): the key is
/// presented to the endpoint it will actually be used on, so a key minted
/// for another product of the same vendor is refused at import rather than
/// at first use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnthropicCompatibleApi {
    /// The base URL an agent sets as `ANTHROPIC_BASE_URL`, without a
    /// trailing slash. `/v1/messages` and the rest of the Messages API hang
    /// off it.
    pub base_url: &'static str,
    /// The provider's China origin, when it serves the same product on a
    /// separate host with separate accounts.
    pub china_base_url: Option<&'static str>,
}

/// A companion field a credential may carry, and the values it accepts; the
/// first is the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OptionalCompanion {
    /// The field name.
    pub name: &'static str,
    /// The accepted values, default first.
    pub values: &'static [&'static str],
}

/// MiniMax's region companion: `global` (`minimax.io`, the default) or `cn`
/// (`minimaxi.com` / `minimax.cn`), whose accounts and keys are separate.
pub const MINIMAX_REGION_COMPANION: &str = "region";

/// The value of [`MINIMAX_REGION_COMPANION`] for a China-region key.
pub const MINIMAX_REGION_CHINA: &str = "cn";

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
    /// Fields a credential may carry besides the key, each with the values it
    /// accepts (MiniMax's `region`, [`MINIMAX_REGION_COMPANION`]). An absent
    /// one takes its first value.
    pub optional_companions: &'static [OptionalCompanion],
    /// Dashboard URLs where the key is minted and plans are upgraded, in preference order.
    pub dashboard_urls: &'static [&'static str],
    /// The provider's own usage endpoint, when one exists. `None` means
    /// "unknown, key valid": the limit is reported as unknown, not as failure.
    pub usage_probe: Option<&'static str>,
    /// The Anthropic-compatible API the plan's key is used against, when the
    /// plan documents one. Every recipe declares this or a
    /// [`Self::usage_probe`], so every plan's key can be checked before it is
    /// stored (the test below holds it).
    pub anthropic_api: Option<AnthropicCompatibleApi>,
}

/// The **Kimi Code membership**: the coding-plan subscription itself. Its
/// keys are minted in the Kimi Code console (up to five, each shown once)
/// and used Anthropic-compatibly against `api.kimi.ai/coding` overseas or
/// `api.kimi.com/coding` in China, with the plan's own model id
/// ([`KIMI_CODE_KEY_CHECK_MODEL`]).
///
/// Moonshot publishes no usage or balance endpoint for the membership, so
/// `usage_probe` is `None` and the key is checked against the Messages API it
/// is for. A membership key is **not** a platform key: the Kimi API Platform
/// endpoints ([`KIMI_PLATFORM`]) refuse it with 401.
const KIMI_CODE: CodingPlanRecipe = CodingPlanRecipe {
    family: ProviderFamily::KimiCode,
    primary: AuthMode::StaticKey,
    fallback: Some(AuthMode::OAuthSession),
    required_companions: &[],
    optional_companions: &[],
    dashboard_urls: &[KIMI_CODE_CONSOLE, "https://www.kimi.com/code"],
    usage_probe: None,
    anthropic_api: Some(AnthropicCompatibleApi {
        base_url: "https://api.kimi.ai/coding",
        china_base_url: Some("https://api.kimi.com/coding"),
    }),
};

/// The **Kimi API Platform**: Moonshot's pay-as-you-go developer product,
/// whose keys come from `platform.moonshot.ai` and whose spend is a prepaid
/// balance (`GET /v1/users/me/balance`, the collector `moonshot.balance`).
/// Its Anthropic-compatible base is `api.moonshot.ai/anthropic`.
///
/// Not the coding plan: a Kimi Code membership key is refused here, which is
/// the bug this recipe pair fixes.
const KIMI_PLATFORM: CodingPlanRecipe = CodingPlanRecipe {
    family: ProviderFamily::Moonshot,
    primary: AuthMode::StaticKey,
    fallback: Some(AuthMode::OAuthSession),
    required_companions: &[],
    optional_companions: &[],
    dashboard_urls: &[
        "https://platform.moonshot.ai",
        "https://platform.moonshot.cn",
    ],
    usage_probe: Some("v1/users/me/balance"),
    anthropic_api: Some(AnthropicCompatibleApi {
        base_url: "https://api.moonshot.ai/anthropic",
        china_base_url: Some("https://api.moonshot.cn/anthropic"),
    }),
};

/// The Kimi Code console, where a membership's API keys are created.
pub const KIMI_CODE_CONSOLE: &str = "https://www.kimi.com/code/console";

/// The model id a Kimi Code key check names on
/// [`AnthropicCompatibleApi::base_url`]: the id Moonshot's own third-party
/// tool documentation gives for the membership, available on every tier.
pub const KIMI_CODE_KEY_CHECK_MODEL: &str = "kimi-for-coding";

/// GLM Coding Plan. Anthropic-compatible key and base URL.
const ZAI: CodingPlanRecipe = CodingPlanRecipe {
    family: ProviderFamily::Zai,
    primary: AuthMode::StaticKey,
    fallback: Some(AuthMode::OAuthSession),
    required_companions: &[],
    optional_companions: &[],
    dashboard_urls: &["https://z.ai", "https://open.bigmodel.cn"],
    usage_probe: Some("api/monitor/usage/quota/limit"),
    anthropic_api: None,
};

/// MiniMax Token Plan. The API key cannot authenticate without the group id.
const MINIMAX: CodingPlanRecipe = CodingPlanRecipe {
    family: ProviderFamily::MiniMax,
    primary: AuthMode::StaticKey,
    fallback: Some(AuthMode::OAuthSession),
    required_companions: &["group_id"],
    optional_companions: &[OptionalCompanion {
        name: MINIMAX_REGION_COMPANION,
        values: &["global", MINIMAX_REGION_CHINA],
    }],
    dashboard_urls: &["https://platform.minimax.io", "https://api.minimax.chat"],
    usage_probe: Some("token_plan/remains"),
    anthropic_api: None,
};

/// Every coding-plan recipe this build knows.
pub const RECIPES: &[CodingPlanRecipe] = &[KIMI_CODE, KIMI_PLATFORM, ZAI, MINIMAX];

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

/// An optional companion field holds a value its recipe does not accept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidCompanion {
    /// The companion field.
    pub field: &'static str,
    /// The values it accepts.
    pub allowed: &'static [&'static str],
}

/// Check that each optional companion a credential carries holds a value its
/// recipe accepts (compared trimmed and case-insensitively). An absent one is
/// fine: it takes its default.
pub fn validate_optional_companions(
    recipe: &CodingPlanRecipe,
    fields: &BTreeMap<String, String>,
) -> Result<(), InvalidCompanion> {
    for companion in recipe.optional_companions {
        let Some(value) = fields.get(companion.name) else {
            continue;
        };
        let value = value.trim();
        if !companion.values.iter().any(|allowed| allowed.eq_ignore_ascii_case(value)) {
            return Err(InvalidCompanion {
                field: companion.name,
                allowed: companion.values,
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
    fn minimax_region_is_optional_and_limited_to_global_and_cn() {
        let recipe = recipe_for(ProviderFamily::MiniMax).unwrap();
        assert!(validate_optional_companions(recipe, &BTreeMap::new()).is_ok());
        for value in ["global", "cn", " CN "] {
            assert!(
                validate_optional_companions(recipe, &fields(&[("region", value)])).is_ok(),
                "{value}"
            );
        }
        let err = validate_optional_companions(recipe, &fields(&[("region", "eu")])).unwrap_err();
        assert_eq!(err.field, "region");
        assert_eq!(err.allowed, &["global", "cn"]);
    }

    #[test]
    fn kimi_and_glm_need_only_the_key() {
        for family in [
            ProviderFamily::KimiCode,
            ProviderFamily::Moonshot,
            ProviderFamily::Zai,
        ] {
            let recipe = recipe_for(family).unwrap();
            assert!(recipe.required_companions.is_empty());
            assert!(recipe.optional_companions.is_empty());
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
            Some("v1/users/me/balance"),
            "the Kimi API Platform meters a prepaid balance"
        );
        // The Kimi Code membership publishes none: its key is checked on the
        // Messages API it is minted for instead.
        assert_eq!(
            recipe_for(ProviderFamily::KimiCode).unwrap().usage_probe,
            None
        );
    }

    /// Every key can be checked before it is stored: a plan declares a usage
    /// endpoint of its own, or the Anthropic-compatible API its key is used
    /// against. Without either there would be no way to refuse a bad key
    /// without storing it.
    #[test]
    fn every_recipe_can_check_a_key_without_storing_it() {
        for recipe in RECIPES {
            assert!(
                recipe.usage_probe.is_some() || recipe.anthropic_api.is_some(),
                "{:?} declares no way to check a key",
                recipe.family
            );
        }
    }

    /// The two Kimi products are separate plans with separate consoles and
    /// separate API origins. Conflating them is what refused the operator's
    /// membership key against `platform.moonshot.ai`.
    #[test]
    fn the_two_kimi_products_share_no_origin_or_console() {
        let membership = recipe_for(ProviderFamily::KimiCode).expect("Kimi Code");
        let platform = recipe_for(ProviderFamily::Moonshot).expect("Kimi API Platform");

        let code = membership.anthropic_api.expect("the membership's base");
        assert_eq!(code.base_url, "https://api.kimi.ai/coding");
        assert_eq!(code.china_base_url, Some("https://api.kimi.com/coding"));
        assert_eq!(membership.dashboard_urls[0], KIMI_CODE_CONSOLE);

        let api = platform.anthropic_api.expect("the platform's base");
        assert_eq!(api.base_url, "https://api.moonshot.ai/anthropic");
        assert_eq!(
            api.china_base_url,
            Some("https://api.moonshot.cn/anthropic")
        );
        assert_eq!(platform.dashboard_urls[0], "https://platform.moonshot.ai");

        assert_ne!(code.base_url, api.base_url);
        assert_ne!(membership.dashboard_urls[0], platform.dashboard_urls[0]);
        assert_ne!(membership.family, platform.family);
    }

    /// No base URL carries a trailing slash: the Messages path is appended
    /// to it verbatim, and `…/coding//v1/messages` is not the same path.
    #[test]
    fn anthropic_base_urls_are_https_and_have_no_trailing_slash() {
        for recipe in RECIPES {
            let Some(api) = recipe.anthropic_api else {
                continue;
            };
            for url in [Some(api.base_url), api.china_base_url].into_iter().flatten() {
                assert!(url.starts_with("https://"), "{url} must be https");
                assert!(!url.ends_with('/'), "{url} must not end in a slash");
            }
        }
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

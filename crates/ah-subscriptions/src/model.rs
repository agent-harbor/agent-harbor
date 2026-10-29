// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The subscription entity and its vocabularies (specs/Subscription-Model.md, "Data model").
//!
//! Every provider-derived field is an `Option`: `None` means the provider did
//! not say, never "no subscription" or "not granted".

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::classified::{Classified, Vocabulary};

/// The vendor product line a subscription belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderFamily {
    /// X (Twitter): Premium tiers, and the X surfaces that other products honour.
    X,
    /// xAI Grok (grok.com).
    Grok,
    /// Cursor (cursor.com).
    Cursor,
    /// Meta Muse Code.
    Muse,
    /// Meta AI.
    Meta,
    /// Google (Gemini CLI, Code Assist, Antigravity, AI plans).
    Google,
    /// Moonshot AI's **Kimi Code membership**: the coding-plan subscription
    /// whose keys are minted in the Kimi Code console and used against the
    /// Anthropic-compatible `api.kimi.ai/coding` (overseas) or
    /// `api.kimi.com/coding` (China).
    KimiCode,
    /// Moonshot AI's **Kimi API Platform**, the pay-as-you-go developer
    /// product (`platform.moonshot.ai`, `CredentialFamily::Moonshot`): a
    /// prepaid balance, not a subscription plan. Distinct from
    /// [`Self::KimiCode`]: a key of one is refused by the other's endpoints.
    Moonshot,
    /// Z.ai's GLM Coding Plan (`CredentialFamily::Zai`).
    Zai,
    /// MiniMax Token Plan (coding and multimodal quota).
    MiniMax,
}

impl Vocabulary for ProviderFamily {
    const TABLE: &'static [(Self, &'static [&'static str])] = &[
        (Self::X, &["x"]),
        (Self::Grok, &["grok", "xai"]),
        (Self::Cursor, &["cursor"]),
        (Self::Muse, &["muse"]),
        (Self::Meta, &["meta"]),
        (Self::Google, &["google"]),
        (Self::KimiCode, &["kimi-code", "kimi"]),
        (Self::Moonshot, &["moonshot", "kimi-platform", "moonshotai"]),
        (Self::Zai, &["zai", "z.ai", "glm"]),
        (Self::MiniMax, &["minimax"]),
    ];
}

/// How a subscription's credential authenticates. A property of the stored
/// credential, not of the subscription: one subscription can be reached by a
/// static key and by a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthMode {
    /// A long-lived static API key (Z.ai GLM key, MiniMax Token Plan key, Kimi API key).
    StaticKey,
    /// An OAuth or web session cookie/token that the provider refreshes or expires.
    OAuthSession,
}

impl Vocabulary for AuthMode {
    const TABLE: &'static [(Self, &'static [&'static str])] = &[
        (Self::StaticKey, &["static_key", "api_key"]),
        (Self::OAuthSession, &["oauth_session", "oauth", "session"]),
    ];
}

/// The unit a windowed quota is counted in. Coding plans meter tokens, prompts or requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LimitUnit {
    /// Model requests (Grok query windows, Kimi API calls per window).
    Requests,
    /// Prompts, as Z.ai counts its 5-hour and weekly coding-plan quota.
    Prompts,
    /// Tokens (Kimi weekly quota, MiniMax Token Plan pools).
    Tokens,
    /// Provider credits (Cursor pool, Google AI credits).
    Credits,
}

impl Vocabulary for LimitUnit {
    const TABLE: &'static [(Self, &'static [&'static str])] = &[
        (Self::Requests, &["requests", "query", "queries"]),
        (Self::Prompts, &["prompts"]),
        (Self::Tokens, &["tokens"]),
        (Self::Credits, &["credits"]),
    ];
}

/// Who collects the money for a subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BillingSystem {
    /// Stripe (card billing on the provider's own site).
    Stripe,
    /// An app-store billing system.
    Apple,
    /// A record from before the provider's billing migration, whose billing is not
    /// visible through the surface any more. Observed on X accounts (2026-10-28).
    Legacy,
    /// An enterprise or workspace contract.
    Enterprise,
}

impl Vocabulary for BillingSystem {
    const TABLE: &'static [(Self, &'static [&'static str])] = &[
        (Self::Stripe, &["stripe"]),
        (Self::Apple, &["apple", "app_store"]),
        (Self::Legacy, &["legacy"]),
        (Self::Enterprise, &["enterprise"]),
    ];
}

/// The state of a subscription as the provider reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubscriptionStatus {
    /// Paid and in force.
    Active,
    /// Cancelled; in force until the period end, or ended.
    Canceled,
    /// The last payment failed.
    PastDue,
}

impl Vocabulary for SubscriptionStatus {
    const TABLE: &'static [(Self, &'static [&'static str])] = &[
        (Self::Active, &["active"]),
        (Self::Canceled, &["canceled", "cancelled"]),
        (Self::PastDue, &["past_due"]),
    ];
}

/// A place a subscription is honoured. Named by the provider verbatim.
///
/// Only the names observed on the operator's workstation are known here
/// (2026-10-28). Any other `surfaceNames` entry stays `Unknown` until a live
/// response confirms it and it is added to this vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Surface {
    /// The Cursor surface, granted to X Premium+ through X's universal surface.
    Cursor,
    /// The display surface that carries the tier's badge text.
    Display,
}

impl Vocabulary for Surface {
    const TABLE: &'static [(Self, &'static [&'static str])] = &[
        (Self::Cursor, &["SURFACE_CURSOR"]),
        (Self::Display, &["SURFACE_DISPLAY"]),
    ];
}

/// A tier the model knows. A tier outside this list is still reported, as `Unknown`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KnownTier {
    /// SuperGrok Heavy (Stripe, observed 2026-10-28).
    SuperGrokHeavy,
    /// X Premium.
    XPremium,
    /// X Premium+ (legacy billing, observed 2026-10-28).
    XPremiumPlus,
}

impl Vocabulary for KnownTier {
    const TABLE: &'static [(Self, &'static [&'static str])] = &[
        (
            Self::SuperGrokHeavy,
            &["SuperGrok Heavy", "SUBSCRIPTION_TIER_SUPERGROK_HEAVY"],
        ),
        (
            Self::XPremium,
            &["x.premium", "SUBSCRIPTION_TIER_X_PREMIUM"],
        ),
        (
            Self::XPremiumPlus,
            &[
                "x.premium_plus",
                "SUBSCRIPTION_TIER_X_PREMIUM_PLUS",
                "X Premium+",
            ],
        ),
    ];
}

/// The tier of a subscription: its classified value and every name the provider used for it.
///
/// `aliases` keeps each raw name (display name, SKU, enum string) so that a
/// later reader can see what was reported even when `tier` is `Unknown`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TierRef {
    /// The classified tier.
    pub tier: Classified<KnownTier>,
    /// Every non-blank name reported, in report order, deduplicated.
    pub aliases: Vec<String>,
}

impl TierRef {
    /// Build a tier from the names a provider reported. `None` when every name is blank.
    pub fn from_names<'a>(names: impl IntoIterator<Item = &'a str>) -> Option<Self> {
        let mut aliases: Vec<String> = Vec::new();
        for name in names.into_iter().filter(|name| !name.trim().is_empty()) {
            if !aliases.iter().any(|seen| seen == name) {
                aliases.push(name.to_string());
            }
        }
        let refs: Vec<&str> = aliases.iter().map(String::as_str).collect();
        let tier = Classified::from_candidates(&refs)?;
        Some(Self { tier, aliases })
    }
}

/// Whether AH still holds a working login for a surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AuthState {
    /// The last read on this surface succeeded.
    Ok,
    /// The surface refused the login (401). The user must sign in again on that provider.
    ReauthNeeded,
    /// No read has settled the state yet.
    #[default]
    Unknown,
}

/// A windowed limit as the provider publishes it. Every field is optional.
///
/// `unit` says what `remaining` and `total` count. Token and prompt quotas
/// (Kimi weekly tokens, Z.ai 5-hour prompts, MiniMax pools) use the same shape
/// as Grok's query window; only the unit differs.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LimitShape {
    /// Length of the window in seconds (observed: 7200 for the Grok query window).
    pub window_seconds: Option<u64>,
    /// Units left in the window.
    pub remaining: Option<u64>,
    /// Units allowed in the window.
    pub total: Option<u64>,
    /// What the counts measure, kept verbatim when the vocabulary does not know it.
    pub unit: Option<Classified<LimitUnit>>,
}

/// What one surface grants.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SurfaceGrant {
    /// `None`: the provider did not say. Only an explicit `false` denies.
    pub granted: Option<bool>,
    /// The provider's display name for the surface, if it gave one.
    pub display_name: Option<String>,
    /// The surface's limit, if the provider published one.
    pub limit: Option<LimitShape>,
    /// The login state the last read on this surface left.
    pub auth_state: AuthState,
}

/// One account's reading of a subscription. Several readings of the same
/// subscription (the same account in two browser profiles, say) share one `Subscription`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observation {
    /// The AH account whose login produced the reading.
    pub account_id: String,
    /// Which browser profile produced it. For diagnostics only.
    pub profile_hint: Option<String>,
    /// When it was read.
    pub seen_at: DateTime<Utc>,
}

/// A provider subscription and everything AH knows about it.
///
/// Surfaces are keyed by the provider's own name, verbatim, so a surface AH
/// does not know is still recorded. Read it through [`Surface::from_raw`]-style
/// classification via [`Subscription::surface`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subscription {
    /// The vendor product line.
    pub family: Classified<ProviderFamily>,
    /// The provider's own user id for the account holder (for example `xaiUserId`).
    /// The de-duplication key. `None` means never merged by guess.
    pub provider_user_id: Option<String>,
    /// The tier, if the provider named one.
    pub tier: Option<TierRef>,
    /// The billing system, if the provider named one.
    pub billing: Option<Classified<BillingSystem>>,
    /// The subscription status, if the provider reported one.
    pub status: Option<Classified<SubscriptionStatus>>,
    /// When the current billing period ends, if the provider reported it.
    pub current_period_end: Option<DateTime<Utc>>,
    /// Grants keyed by the provider's surface name, verbatim.
    pub surfaces: BTreeMap<String, SurfaceGrant>,
    /// Every reading of this subscription.
    pub observations: Vec<Observation>,
    /// When the provider last answered for this subscription.
    pub reported_at: Option<DateTime<Utc>>,
}

impl Subscription {
    /// An empty subscription for a family: nothing reported yet.
    pub fn new(family: ProviderFamily) -> Self {
        Self {
            family: Classified::Known(family),
            provider_user_id: None,
            tier: None,
            billing: None,
            status: None,
            current_period_end: None,
            surfaces: BTreeMap::new(),
            observations: Vec::new(),
            reported_at: None,
        }
    }

    /// Classify the surface stored under `raw_name`. `None` when no grant is recorded under it.
    pub fn surface(&self, raw_name: &str) -> Option<(Classified<Surface>, &SurfaceGrant)> {
        self.surfaces.get(raw_name).map(|grant| (Classified::from_raw(raw_name), grant))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every vocabulary must give each variant a canonical label that classifies back to itself.
    #[test]
    fn every_known_variant_round_trips_through_its_canonical_label() {
        fn check<T: Vocabulary + std::fmt::Debug>() {
            for (variant, labels) in T::TABLE {
                assert!(!labels.is_empty(), "{variant:?} has no labels");
                assert_eq!(
                    Classified::<T>::from_raw(variant.canonical()),
                    Classified::Known(*variant)
                );
            }
        }
        check::<ProviderFamily>();
        check::<BillingSystem>();
        check::<SubscriptionStatus>();
        check::<Surface>();
        check::<KnownTier>();
        check::<AuthMode>();
        check::<LimitUnit>();
    }

    /// A label must belong to one variant only, or classification would be ambiguous.
    #[test]
    fn no_label_is_claimed_by_two_variants() {
        fn check<T: Vocabulary + std::fmt::Debug>() {
            let mut seen = std::collections::HashSet::new();
            for (_, labels) in T::TABLE {
                for label in *labels {
                    let key = label.trim().to_ascii_lowercase();
                    assert!(seen.insert(key), "label {label:?} is claimed twice");
                }
            }
        }
        check::<ProviderFamily>();
        check::<BillingSystem>();
        check::<SubscriptionStatus>();
        check::<Surface>();
        check::<KnownTier>();
        check::<AuthMode>();
        check::<LimitUnit>();
    }

    #[test]
    fn tier_keeps_unknown_sku_and_all_aliases_verbatim() {
        let tier =
            TierRef::from_names(["SuperGrok Lite", "sku_new_123", "SuperGrok Lite"]).unwrap();
        assert_eq!(tier.tier, Classified::Unknown("SuperGrok Lite".to_string()));
        assert_eq!(
            tier.aliases,
            vec!["SuperGrok Lite".to_string(), "sku_new_123".to_string()]
        );
    }

    #[test]
    fn tier_prefers_known_alias_even_when_display_name_is_unknown() {
        let tier = TierRef::from_names(["Premium Plus Deluxe", "SUBSCRIPTION_TIER_X_PREMIUM_PLUS"])
            .unwrap();
        assert_eq!(tier.tier, Classified::Known(KnownTier::XPremiumPlus));
    }

    #[test]
    fn blank_tier_names_yield_no_tier() {
        assert_eq!(TierRef::from_names(["", "   "]), None);
    }

    #[test]
    fn absent_fields_stay_none_and_are_not_denials() {
        let sub = Subscription::new(ProviderFamily::Grok);
        assert_eq!(sub.tier, None);
        assert_eq!(sub.billing, None);
        assert!(sub.surfaces.is_empty());
        let grant = SurfaceGrant::default();
        assert_eq!(grant.granted, None, "an unreported grant is not a denial");
        assert_eq!(grant.auth_state, AuthState::Unknown);
    }

    #[test]
    fn subscription_round_trips_with_unknown_vocabulary_intact() {
        let mut sub = Subscription::new(ProviderFamily::X);
        sub.billing = Some(Classified::Unknown("paddle".to_string()));
        sub.tier = TierRef::from_names(["x.premium_ultra"]);
        sub.surfaces.insert(
            "SURFACE_FUTURE_THING".to_string(),
            SurfaceGrant {
                granted: Some(true),
                ..SurfaceGrant::default()
            },
        );
        let json = serde_json::to_string(&sub).unwrap();
        let back: Subscription = serde_json::from_str(&json).unwrap();
        assert_eq!(back, sub);
        assert_eq!(
            back.billing,
            Some(Classified::Unknown("paddle".to_string()))
        );
        let (surface, grant) = back.surface("SURFACE_FUTURE_THING").unwrap();
        assert_eq!(
            surface,
            Classified::Unknown("SURFACE_FUTURE_THING".to_string())
        );
        assert_eq!(grant.granted, Some(true));
    }

    #[test]
    fn token_plan_families_classify_from_their_provider_names() {
        assert_eq!(
            Classified::<ProviderFamily>::from_raw("Kimi"),
            Classified::Known(ProviderFamily::KimiCode)
        );
        assert_eq!(
            Classified::<ProviderFamily>::from_raw("z.ai"),
            Classified::Known(ProviderFamily::Zai)
        );
        assert_eq!(
            Classified::<ProviderFamily>::from_raw("glm"),
            Classified::Known(ProviderFamily::Zai)
        );
        assert_eq!(
            Classified::<ProviderFamily>::from_raw("MiniMax"),
            Classified::Known(ProviderFamily::MiniMax)
        );
    }

    #[test]
    fn token_quota_keeps_an_unknown_unit_verbatim() {
        let shape = LimitShape {
            window_seconds: Some(18_000),
            remaining: Some(42),
            total: Some(400),
            unit: Some(Classified::Unknown("cu_tokens_v2".to_string())),
        };
        let json = serde_json::to_string(&shape).unwrap();
        let back: LimitShape = serde_json::from_str(&json).unwrap();
        assert_eq!(back, shape);
        assert_eq!(
            back.unit,
            Some(Classified::Unknown("cu_tokens_v2".to_string()))
        );
    }

    #[test]
    fn known_quota_unit_and_auth_mode_serialise_canonically() {
        let unit: Classified<LimitUnit> = serde_json::from_str("\"Prompts\"").unwrap();
        assert_eq!(serde_json::to_string(&unit).unwrap(), "\"prompts\"");
        let auth: Classified<AuthMode> = serde_json::from_str("\"api_key\"").unwrap();
        assert_eq!(auth, Classified::Known(AuthMode::StaticKey));
    }

    #[test]
    fn surface_lookup_classifies_known_name() {
        let mut sub = Subscription::new(ProviderFamily::X);
        sub.surfaces.insert("SURFACE_CURSOR".to_string(), SurfaceGrant::default());
        let (surface, _) = sub.surface("SURFACE_CURSOR").unwrap();
        assert_eq!(surface, Classified::Known(Surface::Cursor));
        assert!(sub.surface("SURFACE_MISSING").is_none());
    }
}

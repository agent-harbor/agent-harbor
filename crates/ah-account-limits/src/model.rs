// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The account limits model types (`specs/Account-Limits-Dashboard.md`
//! § Terminology and § Data model).
//!
//! Every enumeration has one stored spelling (`as_str`), which is also the
//! value the SQL `CHECK` constraints of migration
//! `20261021000100_account_limits` accept, and a strict parser that refuses
//! anything else. No type here can hold secret material: there is no field
//! for a token, cookie, code or provider response body.

use std::fmt;

use ah_domain_types::AgentSoftware;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// A value read from storage or from the wire that is not a known spelling,
/// or an observation id that is not a well-formed ULID.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ModelError {
    /// `what` holds a spelling this model does not know.
    #[error("unknown {what} {value:?}")]
    UnknownValue {
        /// The field (`window_kind`, `status`, …).
        what: &'static str,
        /// The refused spelling.
        value: String,
    },
    /// An observation id that is not 26 Crockford base-32 characters.
    #[error("malformed observation id {0:?}")]
    MalformedObservationId(String),
    /// `factors_json` that does not parse as the factor list.
    #[error("malformed factors_json: {0}")]
    MalformedFactors(String),
}

/// Declares a string-backed enumeration with its stored spellings, a strict
/// parser and `Display`/serde in the stored spelling.
macro_rules! stored_enum {
    (
        $(#[$meta:meta])*
        $name:ident, $what:literal {
            $( $(#[$vmeta:meta])* $variant:ident => $text:literal ),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum $name {
            $( $(#[$vmeta])* $variant ),+
        }

        impl $name {
            /// Every variant, in declaration order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            /// The stored spelling.
            pub fn as_str(self) -> &'static str {
                match self {
                    $( $name::$variant => $text ),+
                }
            }

            /// Parse a stored spelling; anything else is refused.
            pub fn parse(value: &str) -> Result<Self, ModelError> {
                match value {
                    $( $text => Ok($name::$variant), )+
                    other => Err(ModelError::UnknownValue {
                        what: $what,
                        value: other.to_string(),
                    }),
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value = String::deserialize(deserializer)?;
                $name::parse(&value).map_err(serde::de::Error::custom)
            }
        }
    };
}

stored_enum! {
    /// The period of a limit window (spec § Window kinds and scopes).
    WindowKind, "window_kind" {
        /// Session window of about five hours.
        Rolling5h => "rolling_5h",
        /// Seven-day window.
        Weekly => "weekly",
        /// Calendar or rolling day.
        Daily => "daily",
        /// Calendar month or billing cycle.
        Monthly => "monthly",
        /// Short API rate window.
        PerMinute => "per_minute",
        /// A balance rather than a window.
        Credits => "credits",
        /// Paid usage beyond the plan.
        Overage => "overage",
        /// A provider bucket with no known period.
        Other => "other",
    }
}

/// Five hours, the length of a `rolling_5h` window.
pub const FIVE_HOURS_SECONDS: i64 = 18_000;
/// Seven days, the length of a `weekly` window.
pub const SEVEN_DAYS_SECONDS: i64 = 604_800;

impl WindowKind {
    /// The shortest time between the resets of two successive instances of a
    /// window of this kind, which the merge key buckets reset times by
    /// (spec § Multi-device synchronization, "Merge rule"). `None` for a
    /// kind with no fixed period (`credits`, `overage`, `other`).
    pub fn bucket_ms(self) -> Option<i64> {
        match self {
            WindowKind::PerMinute => Some(60_000),
            WindowKind::Rolling5h => Some(FIVE_HOURS_SECONDS * 1_000),
            WindowKind::Daily => Some(86_400_000),
            WindowKind::Weekly => Some(SEVEN_DAYS_SECONDS * 1_000),
            // 28 days: the shortest calendar month.
            WindowKind::Monthly => Some(2_419_200_000),
            WindowKind::Credits | WindowKind::Overage | WindowKind::Other => None,
        }
    }

    /// The kind the one-time `accounts.toml` import gives a snapshot of
    /// `window_seconds` (spec § What happens to the `accounts.toml`
    /// snapshot): 18 000 is `rolling_5h`, 604 800 is `weekly`, and anything
    /// else, including no length at all, is `other`.
    pub fn for_legacy_window_seconds(window_seconds: Option<i64>) -> WindowKind {
        match window_seconds {
            Some(FIVE_HOURS_SECONDS) => WindowKind::Rolling5h,
            Some(SEVEN_DAYS_SECONDS) => WindowKind::Weekly,
            _ => WindowKind::Other,
        }
    }
}

/// The scope of an account's **banked-reset** row (spec § Window kinds and
/// scopes, "Banked resets"; milestone AL27): a `credits` window whose
/// `limit_value` is the number of rate-limit resets the provider holds for
/// the account (Codex's `rate_limit_reset_credits.available_count`), in
/// [`RESET_CREDITS_UNIT`]. It is a balance, not a limit: its status is always
/// `ok`, it has no reset and no length, and no availability, held-window or
/// selection rule reads it. A `credits` kind with its own scope, rather than
/// a new kind, so that a database, a server or a client that predates AL27
/// stores, synchronizes and serves the row unchanged (the `window_kind`
/// `CHECK` of migration `20261021000100_account_limits` and every client's
/// kind list stay as they are).
pub const RESET_CREDITS_SCOPE: &str = "reset_credits";

/// The scope of an account's **banked-expiry** row (milestone CLD-M10,
/// AL-AREQ17; spec § Banked resets): a `credits` window beside the
/// banked-reset row whose `limit_value` is every banked reset of the account
/// (usable now or not) and whose `reset_at_ms` is when the soonest of them
/// expires. Claude's `cedar_ember` grants state it; it is a balance like
/// [`RESET_CREDITS_SCOPE`] and is read by no limit rule.
pub const RESET_CREDITS_EXPIRY_SCOPE: &str = "reset_credits_expiry";

/// The unit of the banked-reset row ([`RESET_CREDITS_SCOPE`]).
pub const RESET_CREDITS_UNIT: &str = "resets";

/// Whether a window of `kind` and `scope` is a banked-reset row
/// ([`RESET_CREDITS_SCOPE`] or [`RESET_CREDITS_EXPIRY_SCOPE`]): a count of
/// resets, never a balance or a limit.
pub fn is_reset_credits_window(kind: WindowKind, scope: &str) -> bool {
    kind == WindowKind::Credits
        && (scope == RESET_CREDITS_SCOPE || scope == RESET_CREDITS_EXPIRY_SCOPE)
}

stored_enum! {
    /// Whoever enforces a limit (spec § Terminology, "Limit provider").
    LimitProvider, "limit_provider" {
        /// Claude subscription.
        Anthropic => "anthropic",
        /// Anthropic API key.
        AnthropicApi => "anthropic-api",
        /// ChatGPT subscription (Codex, ChatGPT).
        OpenAiChatgpt => "openai-chatgpt",
        /// OpenAI API key.
        OpenAiApi => "openai-api",
        /// Gemini CLI or Antigravity Google OAuth (Code Assist).
        GoogleCodeAssist => "google-code-assist",
        /// Gemini API key.
        GoogleApi => "google-api",
        /// GitHub Copilot.
        GithubCopilot => "github-copilot",
        /// Cursor.
        Cursor => "cursor",
        /// xAI (Grok).
        Xai => "xai",
        /// OpenRouter.
        OpenRouter => "openrouter",
        /// DeepSeek.
        DeepSeek => "deepseek",
        /// Moonshot's Kimi API Platform, the pay-as-you-go developer product
        /// (`platform.moonshot.ai`): a prepaid balance.
        Moonshot => "moonshot",
        /// Moonshot's Kimi Code membership, the coding-plan subscription
        /// (`api.kimi.ai/coding`; milestone AL32). A separate product from
        /// [`Self::Moonshot`], whose endpoints refuse its key.
        KimiCode => "kimi-code",
        /// Z.ai (GLM coding plan).
        Zai => "zai",
        /// MiniMax (Token Plan; milestone AL29).
        Minimax => "minimax",
        /// Qwen OAuth.
        Qwen => "qwen",
        /// No known limit provider: an agent that is not collected (Amp, the
        /// cloud agents) or a credential whose shape names none. The dashboard
        /// shows "no limit source".
        Unknown => "unknown",
    }
}

impl LimitProvider {
    /// Whether any source can report this provider's limits (spec § Provider
    /// sources). It cannot for a Gemini API key, which exposes none at any
    /// rank, nor for [`LimitProvider::Unknown`] (Amp, the cloud agents, an
    /// unrecognized credential). The dashboard shows these accounts as "no
    /// limit source", which is not an error.
    pub fn has_limit_source(self) -> bool {
        !matches!(self, LimitProvider::GoogleApi | LimitProvider::Unknown)
    }
}

stored_enum! {
    /// Where an observation came from (spec § Collectors), cheapest first in
    /// cost but ranked by fidelity in the merge key ([`LimitSource::merge_rank`]).
    LimitSource, "source" {
        /// Limit headers on a response through `llm-api-proxy`.
        ProxyHeader => "proxy_header",
        /// An agent's own usage call parsed in the proxy.
        ProxyBody => "proxy_body",
        /// A provider usage API called by a collector.
        ProviderApi => "provider_api",
        /// A browser page of the provider.
        BrowserPage => "browser_page",
        /// A limit message an agent printed.
        AgentOutput => "agent_output",
        /// The one-time import of the `accounts.toml` snapshot.
        LegacyAccountsToml => "legacy_accounts_toml",
        /// Credential facts derived on the device from its own registry and
        /// vault metadata (milestone AL6): the stored credential's expiry
        /// fields, the registry's verification telemetry and the factor
        /// sidecars. Credential facts only; no window has this source, and
        /// `account_limit_windows` refuses it.
        CredentialMetadata => "credential_metadata",
    }
}

impl LimitSource {
    /// The source's rank in the merge key, higher winning (spec merge rule,
    /// component 3): `provider_api` > `proxy_body` > `proxy_header` >
    /// `browser_page` > `agent_output` > `credential_metadata` >
    /// `legacy_accounts_toml`. Only the order matters; no rank is stored.
    pub fn merge_rank(self) -> u8 {
        match self {
            LimitSource::ProviderApi => 6,
            LimitSource::ProxyBody => 5,
            LimitSource::ProxyHeader => 4,
            LimitSource::BrowserPage => 3,
            LimitSource::AgentOutput => 2,
            LimitSource::CredentialMetadata => 1,
            LimitSource::LegacyAccountsToml => 0,
        }
    }
}

stored_enum! {
    /// The state of a window as last observed.
    WindowStatus, "status" {
        /// Below the warning threshold.
        Ok => "ok",
        /// Provider-signalled warning, or at least 80 % used.
        Warning => "warning",
        /// The provider rejects requests, or at least 100 % used.
        Limited => "limited",
        /// Not known (also what a rolled-over window reads as).
        Unknown => "unknown",
    }
}

stored_enum! {
    /// How the reset time of an observation was obtained.
    ResetBasis, "reset_basis" {
        /// The source gave an absolute time.
        Absolute => "absolute",
        /// The source gave "resets in N seconds", converted with the
        /// observing device's clock.
        Relative => "relative",
    }
}

stored_enum! {
    /// Whether an account's credential works (spec `account_credential_facts`).
    SignedInState, "signed_in" {
        /// Signed in.
        SignedIn => "signed_in",
        /// Signed out (a login page or no session).
        SignedOut => "signed_out",
        /// The credential is refused (401/403 or revoked).
        Invalid => "invalid",
        /// Not known.
        Unknown => "unknown",
    }
}

stored_enum! {
    /// The credential-kind classification, mirroring
    /// `ah_credentials::kind::CredentialKind` and its kebab-case spelling.
    CredentialKindFact, "credential_kind" {
        /// A static, non-expiring API key.
        StaticKey => "static-key",
        /// A long-lived issued token.
        LongLivedIssuedToken => "long-lived-issued-token",
        /// A rotating OAuth token.
        RotatingToken => "rotating-token",
        /// A browser cookie session.
        BrowserSession => "browser-session",
    }
}

stored_enum! {
    /// The result of the last verification, mirroring
    /// `ah_credentials::types::VerifyResult`.
    VerifyResultFact, "last_verify_result" {
        /// Verified.
        Success => "success",
        /// Expired.
        Expired => "expired",
        /// Invalid.
        Invalid => "invalid",
        /// Network or API error.
        Error => "error",
        /// Skipped.
        Skipped => "skipped",
    }
}

stored_enum! {
    /// Per-executor refresh urgency, mirroring
    /// `ah_credentials::refresh::RefreshUrgency`.
    RefreshUrgencyFact, "refresh_urgency" {
        /// No action needed.
        None => "none",
        /// A static-key rotation is due.
        RotationDue => "rotation-due",
        /// A re-login is needed before expiry.
        ExpiryReLogin => "expiry-re-login",
        /// The proxy observed a 401/403.
        ReactiveInvalidation => "reactive-invalidation",
    }
}

stored_enum! {
    /// The outcome of a collector's last attempt for an account (spec
    /// § `account_limit_collector_state`).
    CollectorOutcome, "last_outcome" {
        /// Observations recorded.
        Ok => "ok",
        /// The account is signed out.
        SignedOut => "signed_out",
        /// The credential is refused.
        Invalid => "invalid",
        /// The provider throttled the collector.
        Throttled => "throttled",
        /// The provider's response no longer has the shape the parser knows.
        Drift => "drift",
        /// The collector does not support the account.
        Unsupported => "unsupported",
        /// Any other failure.
        Error => "error",
    }
}

stored_enum! {
    /// The upstream family a stored credential is presented to, mirroring
    /// `ah_credentials::provider_headers::ProviderKind`.
    CredentialFamily, "credential_family" {
        /// OpenAI and OpenAI-compatible endpoints.
        OpenAi => "openai",
        /// Anthropic.
        Anthropic => "anthropic",
        /// Google.
        Google => "google",
        /// GitHub.
        GitHub => "github",
        /// Cursor.
        Cursor => "cursor",
        /// OpenRouter.
        OpenRouter => "openrouter",
        /// Amp's own API (`ampcode.com`): the Amp account's key or login.
        Amp => "amp",
        /// DeepSeek's API (`api.deepseek.com`): a DeepSeek API key. Like the
        /// two below it has no `ProviderKind` (the proxy presents none of
        /// them); only the collectors' own reading of an OpenCode payload
        /// gives it (`account_ref_for` in `ah-credentials`; milestone AL20).
        DeepSeek => "deepseek",
        /// The Kimi API Platform (`api.moonshot.ai`): a pay-as-you-go Kimi
        /// API key.
        Moonshot => "moonshot",
        /// The Kimi Code membership's Anthropic-compatible API
        /// (`api.kimi.ai/coding`): a key minted in the Kimi Code console
        /// (milestone AL32), read from an OpenCode payload's `kimi-code`
        /// member.
        KimiCode => "kimi-code",
        /// Z.ai's API (`api.z.ai`): a Z.ai (GLM Coding Plan) API key.
        Zai => "zai",
        /// MiniMax's API: a MiniMax Token Plan API key (milestone AL29), read
        /// from an OpenCode payload like the three above.
        Minimax => "minimax",
    }
}

stored_enum! {
    /// How a stored credential authenticates, mirroring
    /// `ah_credentials::provider_headers::AuthMode`.
    CredentialAuth, "credential_auth" {
        /// An API key.
        ApiKey => "api_key",
        /// An OAuth subscription token.
        OAuthSubscription => "oauth_subscription",
        /// A provider-native bearer token.
        BearerToken => "bearer_token",
    }
}

/// The shape of an account's stored credential: which upstream family it is
/// presented to and how it authenticates. It carries no secret. The caller in
/// `ah-credentials` computes it from `credential_info_from_stored`, which
/// this crate cannot call (it must not depend on `ah-credentials`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CredentialShape {
    /// The upstream family.
    pub family: CredentialFamily,
    /// The authentication mode.
    pub auth: CredentialAuth,
}

/// The limit provider of an account (spec § Terminology), from its agent and,
/// when known, the shape of its stored credential.
///
/// Without a shape the agent's usual credential is assumed: a subscription
/// for Claude, Codex and Gemini, whose usage limits the dashboard exists for.
/// Agents that front several providers (OpenCode, Goose) need the shape;
/// without one they are [`LimitProvider::Unknown`].
pub fn limit_provider_for(agent: AgentSoftware, shape: Option<CredentialShape>) -> LimitProvider {
    use CredentialAuth::{ApiKey, BearerToken, OAuthSubscription};
    use CredentialFamily as F;
    let auth = shape.map(|shape| shape.auth);
    match agent {
        AgentSoftware::Claude => match auth {
            Some(ApiKey) => LimitProvider::AnthropicApi,
            Some(OAuthSubscription | BearerToken) | None => LimitProvider::Anthropic,
        },
        AgentSoftware::Codex => match auth {
            Some(ApiKey) => LimitProvider::OpenAiApi,
            Some(OAuthSubscription | BearerToken) | None => LimitProvider::OpenAiChatgpt,
        },
        AgentSoftware::Gemini => match auth {
            Some(ApiKey) => LimitProvider::GoogleApi,
            Some(OAuthSubscription | BearerToken) | None => LimitProvider::GoogleCodeAssist,
        },
        AgentSoftware::AntiGravity | AgentSoftware::Antigravity => LimitProvider::GoogleCodeAssist,
        AgentSoftware::Copilot => LimitProvider::GithubCopilot,
        AgentSoftware::Cursor | AgentSoftware::CursorCli => LimitProvider::Cursor,
        AgentSoftware::Grok => LimitProvider::Xai,
        AgentSoftware::Qwen => match auth {
            Some(ApiKey) => LimitProvider::Unknown,
            Some(OAuthSubscription | BearerToken) | None => LimitProvider::Qwen,
        },
        AgentSoftware::Opencode | AgentSoftware::Goose => match shape {
            Some(CredentialShape {
                family: F::OpenRouter,
                ..
            }) => LimitProvider::OpenRouter,
            // OpenCode's GitHub Copilot login (a GitHub OAuth token sent to
            // Copilot's API; `opencode_provider_key_info` in
            // `ah_credentials::provider_headers` reads it from the
            // `github-copilot` entry only): Copilot's limits (milestone
            // AL14). OpenCode only: a GitHub credential of any other agent
            // fronting several providers is not known to be a Copilot login
            // (it may be a repository token), and resolving it to
            // `github-copilot` would send it to `/copilot_internal/user`.
            Some(CredentialShape {
                family: F::GitHub, ..
            }) if agent == AgentSoftware::Opencode => LimitProvider::GithubCopilot,
            // OpenCode's DeepSeek, Kimi and Z.ai provider keys (milestone
            // AL20; `auth.json` `deepseek`, `moonshotai`, `zai-coding-plan`
            // or `zai`, read for the collectors only). OpenCode only, as for
            // Copilot: nothing gives another agent's credential these
            // families.
            Some(CredentialShape {
                family: F::DeepSeek,
                auth: ApiKey,
            }) if agent == AgentSoftware::Opencode => LimitProvider::DeepSeek,
            Some(CredentialShape {
                family: F::Moonshot,
                auth: ApiKey,
            }) if agent == AgentSoftware::Opencode => LimitProvider::Moonshot,
            Some(CredentialShape {
                family: F::Zai,
                auth: ApiKey,
            }) if agent == AgentSoftware::Opencode => LimitProvider::Zai,
            // OpenCode's Kimi Code membership key (milestone AL32;
            // `auth.json` `kimi-code`, this product's own member, since
            // models.dev lists none for it), under the same OpenCode-only
            // rule. Not `moonshot`: the platform's balance endpoint refuses a
            // membership key.
            Some(CredentialShape {
                family: F::KimiCode,
                auth: ApiKey,
            }) if agent == AgentSoftware::Opencode => LimitProvider::KimiCode,
            // OpenCode's MiniMax key (milestone AL29; `auth.json` `minimax`,
            // the models.dev id), under the same OpenCode-only rule.
            Some(CredentialShape {
                family: F::Minimax,
                auth: ApiKey,
            }) if agent == AgentSoftware::Opencode => LimitProvider::Minimax,
            Some(CredentialShape {
                family: F::Anthropic,
                auth: ApiKey,
            }) => LimitProvider::AnthropicApi,
            Some(CredentialShape {
                family: F::OpenAi,
                auth: ApiKey,
            }) => LimitProvider::OpenAiApi,
            Some(CredentialShape {
                family: F::Google,
                auth: ApiKey,
            }) => LimitProvider::GoogleApi,
            _ => LimitProvider::Unknown,
        },
        // Muse's limit provider (Meta) is not modelled until its credentials
        // land (Muse campaign M10).
        // ZCode's (Z.ai) is not wired until ZCode accounts are held (ZCode
        // campaign M18).
        AgentSoftware::Amp
        | AgentSoftware::Muse
        | AgentSoftware::Zcode
        // MiniMax Code's (Token Plan remains) is not wired until MiniMax Code
        // accounts are held (MiniMax Code campaign M18).
        | AgentSoftware::MinimaxCode
        | AgentSoftware::Acp
        | AgentSoftware::CloudCodex
        | AgentSoftware::CloudCopilot
        | AgentSoftware::CloudCursor
        | AgentSoftware::CloudJules => LimitProvider::Unknown,
    }
}

/// The account id of a registry account, `<agent>:<name>` (spec
/// § Terminology). `<agent>` is the agent's canonical lowercase spelling
/// (`AgentSoftware::cli_arg`, its `Display` form): `claude:work-a`.
pub fn account_id(agent: AgentSoftware, name: &str) -> String {
    format!("{}:{name}", agent.cli_arg())
}

/// The Crockford base-32 alphabet ULIDs are written in
/// (<https://github.com/ulid/spec#encoding>).
const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// The id of one observation: a ULID (<https://github.com/ulid/spec>), 26
/// Crockford base-32 characters holding a 48-bit millisecond timestamp and
/// 80 bits that make it unique. Observation ids are unique across devices,
/// so a replayed observation is stored once and the merge key has a final
/// tie-breaker.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObservationId(String);

impl ObservationId {
    /// A fresh id for an observation made at `timestamp_ms`, unique by its 80
    /// random bits (from a version-4 UUID's random source).
    pub fn generate(timestamp_ms: i64) -> ObservationId {
        let random = uuid::Uuid::new_v4();
        let mut tail = [0u8; 10];
        tail.copy_from_slice(&random.as_bytes()[..10]);
        Self::from_parts(timestamp_ms, tail)
    }

    /// A deterministic id derived from `seed`: the same timestamp and seed
    /// always give the same id. Used where re-running an import must not
    /// store an observation twice (the `accounts.toml` import keys it by
    /// account and observation time).
    pub fn derived(timestamp_ms: i64, seed: &[u8]) -> ObservationId {
        let digest = Sha256::digest(seed);
        let mut tail = [0u8; 10];
        tail.copy_from_slice(&digest[..10]);
        Self::from_parts(timestamp_ms, tail)
    }

    /// Encode the 128-bit ULID `timestamp (48 bits) || tail (80 bits)`. A
    /// timestamp outside `0..2^48` is clamped, since ULIDs cannot carry it.
    fn from_parts(timestamp_ms: i64, tail: [u8; 10]) -> ObservationId {
        let timestamp = timestamp_ms.clamp(0, (1i64 << 48) - 1) as u128;
        let mut value = timestamp << 80;
        for (index, byte) in tail.iter().enumerate() {
            value |= u128::from(*byte) << (8 * (9 - index));
        }
        let mut text = [0u8; 26];
        for (index, slot) in text.iter_mut().enumerate() {
            let shift = 5 * (25 - index);
            *slot = CROCKFORD[((value >> shift) & 0x1f) as usize];
        }
        ObservationId(text.iter().map(|byte| char::from(*byte)).collect())
    }

    /// Parse a stored id: exactly 26 upper-case Crockford base-32 characters,
    /// the first at most `7` (a ULID is 128 bits).
    pub fn parse(value: &str) -> Result<ObservationId, ModelError> {
        let well_formed = value.len() == 26
            && value.bytes().all(|byte| CROCKFORD.contains(&byte))
            && value.as_bytes()[0] <= b'7';
        if well_formed {
            Ok(ObservationId(value.to_string()))
        } else {
            Err(ModelError::MalformedObservationId(value.to_string()))
        }
    }

    /// The id's text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ObservationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for ObservationId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ObservationId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        ObservationId::parse(&value).map_err(serde::de::Error::custom)
    }
}

/// The values of one window as one observation recorded them: the columns
/// `account_limit_windows` and `account_limit_observations` share (spec
/// § `account_limit_windows`). The latest row of a window is always exactly
/// the values of the observation with the greatest merge key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowValues {
    /// `<agent>:<name>` ([`account_id`]).
    pub account_id: String,
    /// The agent's canonical spelling (`AgentSoftware::cli_arg`).
    pub agent: String,
    /// Who enforces the limit.
    pub limit_provider: LimitProvider,
    /// The window's period.
    pub window_kind: WindowKind,
    /// `""` for the account-wide window, otherwise a model family, feature,
    /// provider limit id or bucket.
    pub scope: String,
    /// The provider's name for the window.
    pub label: Option<String>,
    /// Used share, 0-100 (above 100 while a limit is exceeded).
    pub used_percent: Option<f64>,
    /// Used amount in `unit`.
    pub used: Option<f64>,
    /// The limit in `unit`.
    pub limit_value: Option<f64>,
    /// `messages`, `requests`, `tokens`, `credits`, `usd`, …
    pub unit: Option<String>,
    /// The window's state.
    pub status: WindowStatus,
    /// Absolute reset time, Unix milliseconds.
    pub reset_at_ms: Option<i64>,
    /// Window length in seconds, when known.
    pub window_seconds: Option<i64>,
    /// Skew-corrected observation time, Unix milliseconds.
    pub observed_at_ms: i64,
    /// Where the observation came from.
    pub source: LimitSource,
    /// Header family, endpoint path or page; no query string, no identifier.
    pub source_detail: Option<String>,
    /// The device that observed it.
    pub device_id: String,
    /// The observation's id.
    pub observation_id: ObservationId,
}

/// One reading of one window: its [`WindowValues`] plus what only history
/// keeps (spec § `account_limit_observations`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowObservation {
    /// The window values.
    pub values: WindowValues,
    /// The observing device's clock reading, before skew correction.
    pub observed_at_raw_ms: i64,
    /// Whether `reset_at_ms` was given absolutely or converted from a
    /// relative "resets in N seconds".
    pub reset_basis: ResetBasis,
}

/// One enrolled factor as the dashboard lists it: never a seed, code or
/// secret (spec `factors_json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactorFact {
    /// `totp` or `passkey`.
    pub kind: String,
    /// The enrollment label.
    pub label: String,
    /// When it was enrolled, Unix milliseconds.
    pub enrolled_at: i64,
}

/// Credential expiry and health of one account on one device (spec
/// § `account_credential_facts`). Facts are per device, because expiry is a
/// property of each device's credential lineage; they are never merged
/// across devices.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CredentialFacts {
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The device whose lineage these facts describe.
    pub device_id: String,
    /// Whether the credential works.
    pub signed_in: SignedInState,
    /// The credential's kind, when classified.
    pub credential_kind: Option<CredentialKindFact>,
    /// OAuth access-token expiry.
    pub access_expires_at_ms: Option<i64>,
    /// Refresh-token expiry, when the provider states one.
    pub refresh_expires_at_ms: Option<i64>,
    /// Long-lived issued token expiry.
    pub issued_token_expires_at_ms: Option<i64>,
    /// Earliest relevant cookie expiry of the browser session.
    pub session_expires_at_ms: Option<i64>,
    /// The provider plan (`max`, `pro`, …).
    pub plan_tier: Option<String>,
    /// Last verification time.
    pub last_verified_at_ms: Option<i64>,
    /// Last verification result.
    pub last_verify_result: Option<VerifyResultFact>,
    /// Refresh urgency on this device.
    pub refresh_urgency: Option<RefreshUrgencyFact>,
    /// Enrolled factors.
    pub factors: Vec<FactorFact>,
    /// Skew-corrected observation time.
    pub observed_at_ms: i64,
    /// Where the facts came from.
    pub source: LimitSource,
    /// The observation's id.
    pub observation_id: ObservationId,
}

impl CredentialFacts {
    /// `factors` as the stored `factors_json` array.
    pub fn factors_json(&self) -> String {
        serde_json::to_string(&self.factors).unwrap_or_else(|_| "[]".to_string())
    }

    /// Parse a stored `factors_json` array.
    pub fn parse_factors_json(json: &str) -> Result<Vec<FactorFact>, ModelError> {
        serde_json::from_str(json).map_err(|error| ModelError::MalformedFactors(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_spellings_round_trip_and_unknown_spellings_are_refused() {
        for kind in WindowKind::ALL {
            assert_eq!(WindowKind::parse(kind.as_str()), Ok(*kind));
        }
        for provider in LimitProvider::ALL {
            assert_eq!(LimitProvider::parse(provider.as_str()), Ok(*provider));
        }
        for source in LimitSource::ALL {
            assert_eq!(LimitSource::parse(source.as_str()), Ok(*source));
        }
        assert!(matches!(
            WindowKind::parse("fortnightly"),
            Err(ModelError::UnknownValue {
                what: "window_kind",
                ..
            })
        ));
        assert!(
            WindowStatus::parse("OK").is_err(),
            "spellings are case-sensitive"
        );
    }

    #[test]
    fn source_ranks_follow_the_spec_order() {
        let ordered = [
            LimitSource::ProviderApi,
            LimitSource::ProxyBody,
            LimitSource::ProxyHeader,
            LimitSource::BrowserPage,
            LimitSource::AgentOutput,
            LimitSource::CredentialMetadata,
            LimitSource::LegacyAccountsToml,
        ];
        for pair in ordered.windows(2) {
            assert!(pair[0].merge_rank() > pair[1].merge_rank(), "{pair:?}");
        }
    }

    #[test]
    fn legacy_window_seconds_map_to_kinds() {
        assert_eq!(
            WindowKind::for_legacy_window_seconds(Some(18_000)),
            WindowKind::Rolling5h
        );
        assert_eq!(
            WindowKind::for_legacy_window_seconds(Some(604_800)),
            WindowKind::Weekly
        );
        assert_eq!(
            WindowKind::for_legacy_window_seconds(Some(86_400)),
            WindowKind::Other
        );
        assert_eq!(
            WindowKind::for_legacy_window_seconds(None),
            WindowKind::Other
        );
    }

    #[test]
    fn limit_provider_follows_agent_and_credential_shape() {
        let api_key = |family| CredentialShape {
            family,
            auth: CredentialAuth::ApiKey,
        };
        let oauth = |family| CredentialShape {
            family,
            auth: CredentialAuth::OAuthSubscription,
        };
        use AgentSoftware as A;
        use CredentialFamily as F;
        assert_eq!(
            limit_provider_for(A::Claude, None),
            LimitProvider::Anthropic
        );
        assert_eq!(
            limit_provider_for(A::Claude, Some(oauth(F::Anthropic))),
            LimitProvider::Anthropic
        );
        assert_eq!(
            limit_provider_for(A::Claude, Some(api_key(F::Anthropic))),
            LimitProvider::AnthropicApi
        );
        assert_eq!(
            limit_provider_for(A::Codex, Some(oauth(F::OpenAi))),
            LimitProvider::OpenAiChatgpt
        );
        assert_eq!(
            limit_provider_for(A::Codex, Some(api_key(F::OpenAi))),
            LimitProvider::OpenAiApi
        );
        assert_eq!(
            limit_provider_for(A::Gemini, None),
            LimitProvider::GoogleCodeAssist
        );
        assert_eq!(
            limit_provider_for(A::Gemini, Some(api_key(F::Google))),
            LimitProvider::GoogleApi
        );
        assert_eq!(
            limit_provider_for(A::Copilot, None),
            LimitProvider::GithubCopilot
        );
        assert_eq!(
            limit_provider_for(A::CursorCli, None),
            LimitProvider::Cursor
        );
        assert_eq!(limit_provider_for(A::Grok, None), LimitProvider::Xai);
        assert_eq!(
            limit_provider_for(A::Opencode, Some(api_key(F::OpenRouter))),
            LimitProvider::OpenRouter
        );
        assert_eq!(
            limit_provider_for(A::Opencode, Some(api_key(F::GitHub))),
            LimitProvider::GithubCopilot
        );
        // Only OpenCode's GitHub credential is a Copilot login (AL14 review).
        for auth in [api_key(F::GitHub), oauth(F::GitHub)] {
            assert_eq!(
                limit_provider_for(A::Goose, Some(auth)),
                LimitProvider::Unknown
            );
        }
        assert_eq!(limit_provider_for(A::Goose, None), LimitProvider::Unknown);
        // Milestone AL20: OpenCode's DeepSeek, Kimi and Z.ai keys; the same
        // families of another agent, or not as an API key, name no provider.
        for (family, provider) in [
            (F::DeepSeek, LimitProvider::DeepSeek),
            (F::Moonshot, LimitProvider::Moonshot),
            (F::Zai, LimitProvider::Zai),
            (F::Minimax, LimitProvider::Minimax),
            (F::KimiCode, LimitProvider::KimiCode),
        ] {
            assert_eq!(
                limit_provider_for(A::Opencode, Some(api_key(family))),
                provider
            );
            assert_eq!(
                limit_provider_for(A::Opencode, Some(oauth(family))),
                LimitProvider::Unknown
            );
            assert_eq!(
                limit_provider_for(A::Goose, Some(api_key(family))),
                LimitProvider::Unknown
            );
        }
        assert_eq!(limit_provider_for(A::Amp, None), LimitProvider::Unknown);
        assert_eq!(
            limit_provider_for(A::CloudJules, None),
            LimitProvider::Unknown
        );
    }

    #[test]
    fn account_ids_use_the_lowercase_agent_spelling() {
        assert_eq!(account_id(AgentSoftware::Claude, "work-a"), "claude:work-a");
        assert_eq!(
            account_id(AgentSoftware::CursorCli, "team-1"),
            "cursor-cli:team-1"
        );
    }

    #[test]
    fn observation_ids_are_ulids_ordered_by_time_and_derivable() {
        let early = ObservationId::generate(1_000);
        let late = ObservationId::generate(2_000);
        assert_eq!(early.as_str().len(), 26);
        assert!(early < late, "ULIDs sort by their timestamp");
        assert_eq!(ObservationId::parse(early.as_str()), Ok(early.clone()));
        assert_ne!(
            ObservationId::generate(1_000),
            ObservationId::generate(1_000)
        );

        let derived = ObservationId::derived(5_000, b"claude:work-a");
        assert_eq!(derived, ObservationId::derived(5_000, b"claude:work-a"));
        assert_ne!(derived, ObservationId::derived(5_000, b"claude:work-b"));
        assert_ne!(derived, ObservationId::derived(5_001, b"claude:work-a"));

        // Known vector: timestamp 0 and an all-zero tail is all zeros; the
        // largest value is `7ZZZ…`.
        assert_eq!(
            ObservationId::from_parts(0, [0; 10]).as_str(),
            "0".repeat(26)
        );
        assert_eq!(
            ObservationId::from_parts((1 << 48) - 1, [0xff; 10]).as_str(),
            format!("7{}", "Z".repeat(25))
        );
        for bad in [
            "",
            "0123",
            &"8".repeat(26),
            &"I".repeat(26),
            &"a".repeat(26),
        ] {
            assert!(ObservationId::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn factors_json_round_trips_and_rejects_garbage() {
        let factors = vec![FactorFact {
            kind: "totp".into(),
            label: "phone".into(),
            enrolled_at: 1_700_000_000_000,
        }];
        let json = serde_json::to_string(&factors).expect("serialize");
        assert_eq!(CredentialFacts::parse_factors_json(&json), Ok(factors));
        assert!(CredentialFacts::parse_factors_json("{").is_err());
    }

    #[test]
    fn only_a_gemini_api_key_and_unknown_providers_have_no_limit_source() {
        let without: Vec<LimitProvider> = LimitProvider::ALL
            .iter()
            .copied()
            .filter(|provider| !provider.has_limit_source())
            .collect();
        assert_eq!(without, [LimitProvider::GoogleApi, LimitProvider::Unknown]);
    }
}

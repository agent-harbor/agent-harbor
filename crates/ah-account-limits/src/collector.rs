// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The collector framework (`specs/Account-Limits-Dashboard.md` § Collectors;
//! milestone AL10 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! Every active collector (the provider API collectors of rank 2 and the
//! browser collector of rank 4) implements [`AccountLimitCollector`]. The
//! caller, the daemon's refresh scheduler or the manual-refresh path, reads
//! the registry and hands the collector an [`AccountRef`]: the account's
//! identity, its limit provider, the account-bound request headers and the
//! access credential's expiry. An [`AccountRef`] never holds a refresh token,
//! so a collector has nothing to refresh with, and this crate cannot name a
//! login driver (`tests/dependency_closure.rs`).
//!
//! A collector answers with [`CollectedLimits`] or a typed [`CollectError`].
//! No error carries a provider response body: [`CollectError`]'s variants
//! hold only typed values, so its `Display` cannot quote one.

use std::fmt;
use std::time::Duration;

use ah_domain_types::AgentSoftware;
use async_trait::async_trait;

use crate::breakage::DriftDetail;
use crate::model::{
    CredentialFacts, CredentialKindFact, LimitProvider, LimitSource, WindowKind, WindowObservation,
};

/// A collector's stable id, the `collector` column of
/// `account_limit_collector_state` (`anthropic.oauth_usage`, …).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CollectorId(pub &'static str);

impl CollectorId {
    /// The id's text.
    pub fn as_str(self) -> &'static str {
        self.0
    }
}

impl fmt::Display for CollectorId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

/// A collector's cost rank (spec § Collectors). A more expensive collector
/// runs only when no cheaper one has produced a fresh observation of the
/// account. The passive collectors (the proxy's recording, an agent's printed
/// limit messages) record whatever traffic or output passes and are never
/// scheduled; they are listed so that the order is the spec's. The variants'
/// order is the cost order (`Ord`); [`CollectorRank::number`] is the spec's
/// rank.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CollectorRank {
    /// Rank 1: the proxy's header and body recording.
    Passive,
    /// Rank 2: one small authenticated HTTPS call to a provider usage API.
    ProviderApi,
    /// Rank 3, passive: an agent's printed limit message.
    AgentOutput,
    /// Rank 3, active: a headless agent process reading its own usage screen
    /// (milestone AL19).
    AgentScreen,
    /// Rank 4: a headless browser session on the account's profile.
    BrowserPage,
    /// Rank 5: the setup-token probe (milestone AL25), one minimal inference
    /// request whose limit headers are read. The only rank that spends model
    /// quota: it is never in `collectors` and is scheduled only within the
    /// bounds of `[credentials.account-limits.probe]`.
    QuotaProbe,
}

impl CollectorRank {
    /// The rank's spelling in `credentials.account-limits.collectors`
    /// (`provider_api`, `agent_screen`, `browser_page`), for the scheduled
    /// ranks; `None` for the passive ranks, which no configuration turns off.
    pub fn config_name(self) -> Option<&'static str> {
        match self {
            CollectorRank::ProviderApi => Some("provider_api"),
            CollectorRank::AgentScreen => Some("agent_screen"),
            CollectorRank::BrowserPage => Some("browser_page"),
            // The probe has its own table (`[credentials.account-limits.probe]`).
            CollectorRank::Passive | CollectorRank::AgentOutput | CollectorRank::QuotaProbe => None,
        }
    }

    /// The spec's rank number (1-4).
    pub fn number(self) -> u8 {
        match self {
            CollectorRank::Passive => 1,
            CollectorRank::ProviderApi => 2,
            CollectorRank::AgentOutput | CollectorRank::AgentScreen => 3,
            CollectorRank::BrowserPage => 4,
            CollectorRank::QuotaProbe => 5,
        }
    }

    /// The source the observations of a collector of this rank carry.
    pub fn source(self) -> LimitSource {
        match self {
            CollectorRank::Passive => LimitSource::ProxyHeader,
            CollectorRank::ProviderApi => LimitSource::ProviderApi,
            CollectorRank::AgentOutput | CollectorRank::AgentScreen => LimitSource::AgentOutput,
            CollectorRank::BrowserPage => LimitSource::BrowserPage,
            // The probe's windows are read from response headers through the
            // proxy capture's own parser.
            CollectorRank::QuotaProbe => LimitSource::ProxyHeader,
        }
    }
}

/// The account-bound request headers that present an account's stored
/// credential (`ah_credentials::provider_headers::provider_headers`:
/// `authorization`, `x-api-key`, `chatgpt-account-id`). The values are
/// credential material: `Debug` prints the header names only, and nothing
/// serializes them.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct AccountHeaders(Vec<(String, String)>);

impl AccountHeaders {
    /// Headers from `(name, value)` pairs; names are lower-cased and the
    /// pairs sorted by name, so two equal sets compare equal.
    pub fn new(pairs: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut pairs: Vec<(String, String)> = pairs
            .into_iter()
            .map(|(name, value)| (name.to_ascii_lowercase(), value))
            .collect();
        pairs.sort();
        Self(pairs)
    }

    /// The headers, to be sent on the collector's request and nowhere else.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(name, value)| (name.as_str(), value.as_str()))
    }

    /// The value of the header `name` (any case).
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// Whether no header is present.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for AccountHeaders {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|(name, _)| format!("{name}: <redacted>")))
            .finish()
    }
}

/// What one collection of one account needs, and nothing more (spec
/// § Collectors). Built by `ah_credentials::account_limits::account_ref_for`
/// from the registry; it never holds a refresh token.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountRef {
    /// `<agent>:<name>` ([`crate::account_id`]).
    pub account_id: String,
    /// The account's agent.
    pub agent: AgentSoftware,
    /// The registry account name.
    pub account_name: String,
    /// Who enforces the account's limits.
    pub limit_provider: LimitProvider,
    /// The stored credential's kind, when classified.
    pub credential_kind: Option<CredentialKindFact>,
    /// The account-bound request headers.
    pub headers: AccountHeaders,
    /// When the stored access credential expires, Unix milliseconds, when it
    /// states it. A collector does not use an expired rotating credential
    /// ([`CollectError::CredentialExpiredAwaitingAgentRefresh`]).
    pub access_expires_at_ms: Option<i64>,
    /// The OAuth scopes the stored access credential was granted, when the
    /// credential states them (Claude Code's `claudeAiOauth.scopes`); `None`
    /// when it does not. A collector whose endpoint requires a scope does not
    /// call with a credential known to lack it.
    pub oauth_scopes: Option<Vec<String>>,
    /// The Google Cloud project a Gemini CLI login is configured to use
    /// (Gemini CLI reads it from `GOOGLE_CLOUD_PROJECT` or
    /// `GOOGLE_CLOUD_PROJECT_ID`), when the stored credential states one;
    /// `None` otherwise. An identifier, not a credential: the Code Assist
    /// collector names it in `loadCodeAssist` and falls back to it when the
    /// service names no project of its own.
    pub google_cloud_project: Option<String>,
    /// The Agent Harbor browser profile the registry names for the account
    /// (`accounts.toml` `browser_profile`), when it names one: the profile
    /// the rank-4 browser collector reads the provider's usage page in
    /// (milestone AL13). A profile name, not a credential: the session lives
    /// in that profile, enrolled by Agent Harbor itself, and never leaves
    /// it.
    pub browser_profile: Option<String>,
}

impl AccountRef {
    /// The account as observations name it.
    pub fn observed_account(&self) -> crate::headers::ObservedAccount {
        crate::headers::ObservedAccount {
            account_id: self.account_id.clone(),
            agent: self.agent.cli_arg().to_string(),
            limit_provider: self.limit_provider,
        }
    }

    /// Whether the access credential has expired at `now_ms`.
    pub fn access_expired(&self, now_ms: i64) -> bool {
        self.access_expires_at_ms.is_some_and(|expires_at_ms| expires_at_ms <= now_ms)
    }

    /// Whether the access credential is known to lack the OAuth `scope`:
    /// false when the credential states no scopes (nothing is known).
    pub fn lacks_oauth_scope(&self, scope: &str) -> bool {
        self.oauth_scopes
            .as_ref()
            .is_some_and(|scopes| !scopes.iter().any(|granted| granted == scope))
    }
}

/// The caller's context of one collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectContext {
    /// The observing device.
    pub device_id: String,
    /// The caller's clock, Unix milliseconds: the observations' time.
    pub now_ms: i64,
}

/// What a successful collection produced.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CollectedLimits {
    /// One observation per window the provider reported.
    pub windows: Vec<WindowObservation>,
    /// Credential facts the response stated (a plan tier), if any.
    pub facts: Option<CredentialFacts>,
    /// A throttling hint the provider sent with a successful answer
    /// (`Retry-After`): no call before it has passed.
    pub retry_after: Option<Duration>,
    /// The id of the known variant the answer was read through (spec
    /// § Collector health, "Variant recognition", rule 6), stored as the
    /// collector's `last_variant`; `None` when nothing was parsed (a page
    /// with no limit source).
    pub variant: Option<&'static str>,
    /// The drift of each optional member the answer carried in an unknown
    /// shape, each a [`CollectError::Drift`] naming that member alone (the
    /// usage bodies' "Optional members", milestone AL27: a reshaped
    /// `rate_limit_reset_credits`). The collection still succeeded and its
    /// windows are recorded; the scheduler hands each to the breakage
    /// reporting as it hands a failed collection's drift. Empty for every
    /// other answer.
    pub member_drifts: Vec<CollectError>,
}

/// The class of an HTTP status a provider answered instead of a usage body
/// (milestone AL22): typed, so that the scheduler can apply the breakage
/// report rules for statuses (`specs/Breakage-Ingestion-API.md` § Account
/// limits handoff, "What is reported") without parsing an error code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HttpStatusClass {
    /// 401 Unauthorized.
    Unauthorized,
    /// 403 Forbidden.
    Forbidden,
    /// 404 Not Found.
    NotFound,
    /// 410 Gone.
    Gone,
    /// Any 5xx.
    ServerError,
    /// Any other status a usage endpoint does not answer normally.
    Other,
}

impl HttpStatusClass {
    /// The class of `status`.
    pub fn of(status: u16) -> Self {
        match status {
            401 => HttpStatusClass::Unauthorized,
            403 => HttpStatusClass::Forbidden,
            404 => HttpStatusClass::NotFound,
            410 => HttpStatusClass::Gone,
            500..=599 => HttpStatusClass::ServerError,
            _ => HttpStatusClass::Other,
        }
    }
}

/// Why a collection produced nothing (spec § Collectors). The provider
/// response body never appears in an error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CollectError {
    /// The account is signed out (a login page, or no session).
    #[error("the account is signed out")]
    SignedOut,
    /// The provider refused the credential (a 401, or revoked). A usage
    /// endpoint's 403 is [`CollectError::NoUsageScope`] instead.
    #[error("the provider refused the account's credential")]
    Invalid {
        /// The status that said so, when an HTTP answer did
        /// ([`HttpStatusClass::Unauthorized`] from the provider API
        /// collectors); `None` otherwise.
        status: Option<HttpStatusClass>,
    },
    /// The provider throttled the call (429, or a `Retry-After`).
    #[error("the provider throttled the collector")]
    Throttled {
        /// How long the provider asked to wait, when it said.
        retry_after: Option<Duration>,
    },
    /// The response no longer has a shape the parser knows (the existing
    /// `USAGE_DOM_DRIFT` generalized; spec § Collector health, "Variant
    /// recognition"): no known variant matched, or the recognised one did
    /// not parse in full. Built by [`CollectError::drift`] or
    /// [`CollectError::unknown_variant`]; identifiers only.
    #[error(
        "the {surface} response does not have a known shape ({}, variant {})",
        .detail.error_class.as_str(),
        .detail.variant
    )]
    Drift {
        /// The collector id or page that drifted.
        surface: &'static str,
        /// What drifted, as the parser described it at the point it failed
        /// (milestone AL22): the error class, the recognised variant or
        /// `unknown`, and the expected members that failed. Identifiers and
        /// type names only.
        detail: DriftDetail,
    },
    /// The collector does not support this account.
    #[error("the collector does not support this account")]
    Unsupported,
    /// The provider answered that the credential may not read this endpoint
    /// (a 403: the credential lacks the scope the endpoint requires). Not a
    /// verdict on the credential, which may still be valid for inference:
    /// it is never recorded as invalid or signed out.
    #[error("the account's credential may not read this collector's endpoint")]
    NoUsageScope,
    /// The stored access token has expired and only its agent may refresh it
    /// (spec § Rank 2: a collector never refreshes a rotating credential).
    #[error("the stored access credential has expired; its agent refreshes it")]
    CredentialExpiredAwaitingAgentRefresh,
    /// The call failed on the way (connection, timeout, a 5xx).
    #[error("the collector's call failed in transport ({code})")]
    Transport {
        /// A typed code: `connect`, `timeout`, `status_5xx`, `status_other`,
        /// `body`.
        code: &'static str,
        /// For `status_5xx` and `status_other`, the class of the status the
        /// provider answered (a 404 and a 410 are `status_other`); `None`
        /// for a failure that carries no status.
        status: Option<HttpStatusClass>,
    },
}

impl CollectError {
    /// The drift of `surface` that `detail` describes.
    pub fn drift(surface: &'static str, detail: DriftDetail) -> Self {
        CollectError::Drift { surface, detail }
    }

    /// A drift of `surface` that no known variant matched: an answer that is
    /// not a usage body at all (a capture of no known form).
    pub fn unknown_variant(surface: &'static str) -> Self {
        CollectError::drift(surface, DriftDetail::unknown_variant())
    }

    /// A failure in transport with no status (`connect`, `timeout`, …).
    pub fn transport(code: &'static str) -> Self {
        CollectError::Transport { code, status: None }
    }

    /// The provider refused the credential, with no HTTP status known.
    pub const INVALID: CollectError = CollectError::Invalid { status: None };

    /// The typed code stored as `last_error_code`, never a body.
    pub fn code(&self) -> &'static str {
        match self {
            CollectError::SignedOut => "signed_out",
            CollectError::Invalid { .. } => "invalid",
            CollectError::Throttled { .. } => "throttled",
            CollectError::Drift { .. } => "drift",
            CollectError::Unsupported => "unsupported",
            CollectError::NoUsageScope => "no_usage_scope",
            CollectError::CredentialExpiredAwaitingAgentRefresh => {
                "credential_expired_awaiting_agent_refresh"
            }
            CollectError::Transport { code, .. } => code,
        }
    }
}

/// A request a collection refused locally instead of sending it to the
/// provider (spec § Rank 3, active, "No model quota"): its host, its path
/// template (`crate::screens::request_path_template`, no query string) and
/// how often. Never a body, a header or a query.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct RefusedRequest {
    /// The origin host.
    pub host: String,
    /// The path template.
    pub path: String,
    /// How many requests to it were refused.
    pub count: u64,
}

/// One active collector (spec § Collectors).
#[async_trait]
pub trait AccountLimitCollector: Send + Sync {
    /// The collector's id (`anthropic.oauth_usage`).
    fn id(&self) -> CollectorId;

    /// Its cost rank.
    fn rank(&self) -> CollectorRank;

    /// Whether it can collect `account`.
    fn supports(&self, account: &AccountRef) -> bool;

    /// The host its calls for `account` go to: the scheduler allows one
    /// in-flight call and a bounded rate per host and device.
    fn host(&self, account: &AccountRef) -> String;

    /// How many requests one collection of `account` sends to [`Self::host`]
    /// at most. The per-host cap bounds *calls* to a provider host (spec §
    /// Refresh scheduler, "at most 6 calls per minute per host"), so the
    /// scheduler takes this many of the host's slots for one collection. The
    /// default is one; a collector whose collection is several requests
    /// (Code Assist's `loadCodeAssist` then `retrieveUserQuota`) says so.
    fn calls_per_collection(&self, account: &AccountRef) -> usize {
        let _ = account;
        1
    }

    /// The account-wide windows a collection of `account` produces, as
    /// `(kind, scope)`. When a fresh rank-1 observation of each already
    /// exists the scheduler skips the call (spec § Refresh scheduler, rule
    /// 5). Empty means "unknown", and the call is never skipped.
    fn expected_windows(&self, account: &AccountRef) -> Vec<(WindowKind, String)> {
        let _ = account;
        Vec::new()
    }

    /// The least time between two collections of one account, whatever the
    /// adaptive interval or a manual refresh asks for; `None` (the default)
    /// for none. The agent-screen collector waits 15 minutes (spec § Rank 3,
    /// active, "Paced"); the scheduler applies it with its injected clock.
    fn min_spacing(&self) -> Option<Duration> {
        None
    }

    /// How precisely a reading of `variant` (the id the answer was read
    /// through, `None` when it named none) states a reset time: a screen
    /// that prints "in 3 hr" has hour precision. The fallback exercise
    /// (milestone AL23, [`crate::exercise::compare`]) lets two readings'
    /// resets differ by this much, and never by less than
    /// [`crate::exercise::MIN_RESET_PRECISION`], the default. Every variant
    /// known today prints at least minutes.
    fn reset_precision(&self, variant: Option<&'static str>) -> Duration {
        let _ = variant;
        crate::exercise::MIN_RESET_PRECISION
    }

    /// The requests the last collection of `account` had refused locally
    /// (collection mode's default-deny), by host and path template, or
    /// `None` when this collector reports none (the default). The scheduler
    /// asks after every collection, whatever its outcome, and stores the
    /// answer as the collector's `refused_requests`.
    fn take_refused_requests(&self, account: &AccountRef) -> Option<Vec<RefusedRequest>> {
        let _ = account;
        None
    }

    /// The version of the external program whose output this collector
    /// parses for `account` (an agent's own version, for the agent-screen
    /// collector), or `None` (the default). A breakage report of the
    /// `agent_output` path carries it as `client.component_version`
    /// (milestone AL22); the scheduler asks only when it builds such a
    /// report, which is rare, so finding it may start the program.
    async fn component_version(&self, account: &AccountRef) -> Option<String> {
        let _ = account;
        None
    }

    /// Collect `account`'s limits. Never logs in, never prompts, never opens
    /// a visible window.
    async fn collect(
        &self,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Header values never reach `Debug`, and neither does anything an
    /// `AccountRef` prints.
    #[test]
    fn account_headers_debug_redacts_values() {
        let marker = "sk-ant-oat01-AL10MARKER-redaction-7f3a";
        let headers =
            AccountHeaders::new([("Authorization".to_string(), format!("Bearer {marker}"))]);
        assert_eq!(
            headers.get("authorization"),
            Some(format!("Bearer {marker}").as_str())
        );
        let account = AccountRef {
            account_id: "claude:work-a".into(),
            agent: AgentSoftware::Claude,
            account_name: "work-a".into(),
            limit_provider: LimitProvider::Anthropic,
            credential_kind: Some(CredentialKindFact::RotatingToken),
            headers,
            access_expires_at_ms: Some(1_000),
            oauth_scopes: None,
            google_cloud_project: None,
            browser_profile: None,
        };
        let printed = format!("{account:?}");
        assert!(
            !printed.contains(marker),
            "the header value must not be printed"
        );
        assert!(printed.contains("authorization: <redacted>"));
        assert!(account.access_expired(1_000));
        assert!(!account.access_expired(999));
        assert!(
            !account.lacks_oauth_scope("user:profile"),
            "no stated scopes: nothing is known"
        );
        let scoped = AccountRef {
            oauth_scopes: Some(vec!["user:inference".into()]),
            ..account
        };
        assert!(scoped.lacks_oauth_scope("user:profile"));
        assert!(!scoped.lacks_oauth_scope("user:inference"));
    }

    /// Every error's code is a fixed identifier.
    #[test]
    fn error_codes_are_typed() {
        assert_eq!(
            CollectError::Throttled { retry_after: None }.code(),
            "throttled"
        );
        assert_eq!(CollectError::transport("timeout").code(), "timeout");
        assert_eq!(
            CollectError::Transport {
                code: "status_other",
                status: Some(HttpStatusClass::of(404)),
            }
            .code(),
            "status_other"
        );
        assert_eq!(CollectError::INVALID.code(), "invalid");
        assert_eq!(
            CollectError::CredentialExpiredAwaitingAgentRefresh.code(),
            "credential_expired_awaiting_agent_refresh"
        );
        assert_eq!(CollectError::NoUsageScope.code(), "no_usage_scope");
        // A drift names the variant and the class, never anything read.
        assert_eq!(
            CollectError::unknown_variant("anthropic.oauth_usage"),
            CollectError::Drift {
                surface: "anthropic.oauth_usage",
                detail: DriftDetail::unknown_variant(),
            }
        );
        let parse = CollectError::drift(
            "openrouter.key",
            DriftDetail::of_body(&crate::variants::VariantError::Parse {
                variant: "v1",
                class: crate::variants::FieldClass::MissingField,
                field: None,
            }),
        );
        assert_eq!(parse.code(), "drift");
        assert_eq!(
            parse.to_string(),
            "the openrouter.key response does not have a known shape (unparseable_body, variant v1)"
        );
    }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Repository-scoped LLM provider/account routing configuration (RAR2).
//!
//! The normative text is `specs/Credentials-Management.md` §"Repository-Scoped
//! Provider and Account Routing & Restrictions" (`RAR-AREQ1`..`RAR-AREQ5`,
//! `RAR-AREQ8`) and `specs/Configuration.md` §"Repository LLM Provider/Account
//! Policy and Credential Switching". This module holds the **schema** of the four
//! sections that feature reads:
//!
//! | section | type |
//! |---|---|
//! | `[repo.llm-policy]` | [`crate::repo::RepoLlmPolicyConfig`] |
//! | `[credentials.routing]` / `[[credentials.routing.rules]]` | [`CredentialRoutingConfig`] / [`CredentialRoutingRule`] |
//! | `[manager_agent.llm-policy]` | [`ManagerLlmPolicyConfig`] |
//! | `[credentials.switching]` | [`CredentialSwitchingConfig`] |
//! | `[credentials.interventions]` | [`CredentialInterventionsConfig`] |
//!
//! The policy itself — which layers may say what, and how the sets combine —
//! lives in [`crate::policy_floor`] (the per-key monotonic floor) and in
//! `ah_credentials::config::resolve_effective_repo_llm_policy` (the intersection
//! over a session's governed repositories).

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::repo::RepoLlmPolicyConfig;

/// The canonical upstream LLM providers a repository policy can name
/// (`allowed-providers`).
///
/// An account resolves to one of these from its agent software and auth backend
/// (`ah_credentials::routing::provider_for_agent`). Configuration stores the
/// provider as a plain string so an unknown spelling narrows to nothing instead
/// of making the layer fail to load; [`Self::from_id`] is the parser.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum UpstreamLlmProvider {
    /// Anthropic (Claude OAuth and the Anthropic API).
    Anthropic,
    /// OpenAI (Codex ChatGPT plans and the OpenAI API).
    Openai,
    /// Google (Gemini API and Code Assist).
    Google,
    /// xAI (Grok).
    Xai,
    /// AWS Bedrock.
    Bedrock,
    /// Google Vertex AI.
    Vertex,
    /// Cursor's hosted models.
    Cursor,
    /// GitHub Copilot.
    Github,
    /// OpenRouter.
    Openrouter,
}

impl UpstreamLlmProvider {
    /// Every provider, in the order the spec lists them.
    pub const ALL: &'static [Self] = &[
        Self::Anthropic,
        Self::Openai,
        Self::Google,
        Self::Xai,
        Self::Bedrock,
        Self::Vertex,
        Self::Cursor,
        Self::Github,
        Self::Openrouter,
    ];

    /// The configuration spelling.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::Openai => "openai",
            Self::Google => "google",
            Self::Xai => "xai",
            Self::Bedrock => "bedrock",
            Self::Vertex => "vertex",
            Self::Cursor => "cursor",
            Self::Github => "github",
            Self::Openrouter => "openrouter",
        }
    }

    /// Parse a configuration spelling. Compared exactly after trimming and
    /// ASCII-lowercasing; anything else is `None`.
    pub fn from_id(raw: &str) -> Option<Self> {
        let wanted = raw.trim().to_ascii_lowercase();
        Self::ALL.iter().copied().find(|provider| provider.id() == wanted)
    }
}

impl Serialize for UpstreamLlmProvider {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.id())
    }
}

impl fmt::Display for UpstreamLlmProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// `[credentials.routing] default-unmatched-policy`.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    Eq,
    PartialEq,
    Ord,
    PartialOrd,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum DefaultUnmatchedPolicy {
    /// A repository no trusted rule or trusted policy matches imposes no
    /// restriction beyond its inline `[repo.llm-policy]` (the default).
    #[default]
    Allow,
    /// Every governed repository must match a trusted routing rule or carry a
    /// trusted explicit policy; an unclassified repository fails admission
    /// closed. Ordered after `Allow` so the strictest layer is the maximum.
    Deny,
}

impl DefaultUnmatchedPolicy {
    /// The configuration spelling.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }
}

/// A routing-rule match field: one value, or a list any element of which may
/// match (`classification = ["personal", "open-source"]`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(untagged)]
pub enum RoutingMatchValue {
    /// A single value.
    One(String),
    /// Any of several values.
    Any(Vec<String>),
}

impl RoutingMatchValue {
    /// The accepted values, as a slice-like vector.
    pub fn values(&self) -> Vec<&str> {
        match self {
            Self::One(value) => vec![value.as_str()],
            Self::Any(values) => values.iter().map(String::as_str).collect(),
        }
    }
}

/// The `match` table of one `[[credentials.routing.rules]]` entry.
///
/// Every field that is present must match (AND across keys); a list value inside
/// one field matches when the repository's value is any of its entries. An empty
/// table matches every repository, which is how a layer writes a catch-all rule
/// at the end of its list.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct RoutingRuleMatch {
    /// Workspace repository id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<RoutingMatchValue>,
    /// Glob over the repository's Git remote URL (`*` and `?` match any
    /// character including `/`; `[...]` is a character class).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_glob: Option<RoutingMatchValue>,
    /// Regular expression over the repository's Git remote URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_regex: Option<RoutingMatchValue>,
    /// Owner/organization slug, from a trusted declaration or the normalized
    /// remote URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization: Option<RoutingMatchValue>,
    /// Glob over the repository's local path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_glob: Option<RoutingMatchValue>,
    /// Trusted repository classification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classification: Option<RoutingMatchValue>,
    /// Trusted repository tags; matches when the repository carries any of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<RoutingMatchValue>,
}

/// One `[[credentials.routing.rules]]` entry.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CredentialRoutingRule {
    /// Rule name, reported as the constraint's origin.
    pub name: String,
    /// The predicate (`match = { ... }`).
    #[serde(default, rename = "match")]
    pub matcher: RoutingRuleMatch,
    /// Providers a matching repository may be sent to. Omitted: unrestricted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_providers: Option<Vec<String>>,
    /// Accounts a matching repository may be sent to. Omitted: unrestricted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_accounts: Option<Vec<String>>,
    /// Ordered tie-break among permitted accounts; entries outside
    /// `allowed-accounts` are ignored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_accounts: Option<Vec<String>>,
}

/// `[credentials.routing]`.
///
/// Rules are honoured only from **trusted** layers (system, DB org/team, user,
/// an enrolled workspace file, DB workspace/repo); within one layer the first
/// matching rule wins, and the sets chosen in different layers intersect.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CredentialRoutingConfig {
    /// What a repository no trusted rule or policy matches is allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_unmatched_policy: Option<DefaultUnmatchedPolicy>,
    /// Routing rules, evaluated in declaration order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<CredentialRoutingRule>,
}

// Keep the existing public paths while sharing these self-contained types with
// config-core's build-time schema generator.
pub use crate::manager::{ManagerAgentConfig, ManagerLlmPolicyConfig, TriageMode};

/// `[credentials.switching]`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CredentialSwitchingConfig {
    /// Wait out a rate/usage limit (5-hour session or weekly) whose reset is at
    /// most this far away instead of switching the session's account. A duration
    /// string (`"15m"`, `"90s"`, `"1h30m"`) or integer minutes (`15`); `0` always
    /// switches when a permitted alternate exists (`RAR-AREQ8`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "utoipa", schema(value_type = Option<String>))]
    pub wait_out_session_limit_up_to: Option<WaitOutThreshold>,
    /// How long `401`s to an account must keep coming before the remote LLM
    /// proxy marks the account unhealthy and moves sessions off it (decision
    /// Q95 of `specs/Remote-LLM-Proxy-Account-Selection.md` § Account
    /// health). Same syntax as `wait-out-session-limit-up-to`; default
    /// `"3m"`, clamped to 30 s - 1 h.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "utoipa", schema(value_type = Option<String>))]
    pub auth_failure_persists_for: Option<WaitOutThreshold>,
    /// The fewest `401`s, the first and the last at least
    /// `auth-failure-persists-for` apart, that mark an account unhealthy
    /// (decision Q95). Default 2; a smaller value counts as 2, so a single
    /// `401` never marks an account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_failure_min_count: Option<u32>,
    /// How often the remote LLM proxy re-checks an account its provider
    /// refuses because its organization does not allow the subscription login
    /// (RLP-AREQ7, `specs/Remote-LLM-Proxy-Account-Selection.md` § Tracking a
    /// refusal to its resolution): the first re-check this long after the
    /// refusal, then one per interval while it stands. Same syntax as
    /// `wait-out-session-limit-up-to`; default `"1h"`, clamped to 10 minutes -
    /// 24 hours. A re-check that finds the account served spends one request
    /// of at most one output token of its quota.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "utoipa", schema(value_type = Option<String>))]
    pub organization_refusal_recheck_interval: Option<WaitOutThreshold>,
}

/// `[credentials.interventions]`: where the proxies may change an agent's
/// credential or identity (`specs/3rd-Party-Agents/Credential-Switching.md`
/// § Configuration flags (ACS-M2), ACS-AREQ1). Every key is optional; an
/// unset key keeps today's behaviour, except `cloaking`, which is off.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CredentialInterventionsConfig {
    /// Remote proxy host: whether the proxy may substitute a credential for
    /// any agent version (`unrestricted`, the default until ACS-M3), or only
    /// for one whose strategy row records a source study or a blessing
    /// (`recorded`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub substitution: Option<SubstitutionPolicy>,
    /// Remote proxy host: whether OpenCode and Goose sessions may be served
    /// by held Codex ChatGPT and grok logins (decisions Q39, Q57). Default
    /// `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub borrowed_logins: Option<bool>,
    /// Remote proxy host: whether the proxy answers the agent's own auth
    /// requests (refresh grants, token-info, OIDC discovery, Cursor's key
    /// exchange) for the logins it holds or serves. Default `true`; `false`
    /// serves no account that needs them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_auth: Option<bool>,
    /// The device: whether the local base-URL proxy may cloak a request as
    /// another client (decision Q3). Default `off`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloaking: Option<CloakingMode>,
    /// The device: the operator's acknowledgement of cloaking's risk;
    /// `cloaking = "on"` takes effect only with `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloaking_risk_acknowledged: Option<bool>,
}

/// `credentials.interventions.substitution`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum SubstitutionPolicy {
    /// Substitute for every agent version (today's behaviour, decision Q4).
    #[default]
    Unrestricted,
    /// Substitute only for an agent version whose strategy row records an
    /// intervention (a source study or a blessing, ACS-AREQ1 rules 2 and 3).
    Recorded,
}

/// `credentials.interventions.cloaking`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum CloakingMode {
    /// Never cloak (the default, decision Q3).
    #[default]
    Off,
    /// Cloak where the base-URL proxy needs it, once the risk is
    /// acknowledged.
    On,
}

/// Strategy for selecting which credential account to use when multiple are available.
///
/// This controls how the system chooses between multiple active accounts for the same
/// agent type during session creation. See M9 of Credentials-Management.status.md.
///
/// Key: `credentials.selection-strategy`. It is defined here, beside the
/// configuration schema, so the schema that validates a layer and
/// `ah_credentials::config::CredentialsConfig`, which reads it, share one closed
/// set: a misspelled strategy fails the layer instead of reading as `default`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum SelectionStrategy {
    /// Default behavior: use config defaults, most-recently-used, or prompt.
    /// This matches the M5 priority chain without additional rotation logic.
    #[default]
    Default,

    /// Round-robin selection: cycle through active accounts in order.
    /// Tracks rotation state per agent type, wraps around when reaching the end.
    /// Works even when no usage/limit data is available.
    RoundRobin,

    /// Highest-limit selection: pick the account with the largest remaining quota.
    /// Uses cached telemetry data from M6 auto-verification.
    /// Falls back to round-robin when no limit data is available.
    HighestLimit,

    /// Scored-policy selection (see `selection::score_account`): combines
    /// weekly-pressure (depletion goal), fresh-window bonus, rolling-cap
    /// risk, failure back-off, and a rotation tie-breaker into a single
    /// score. Multi-account aware (so callers running N concurrent
    /// reviewers can round-robin across slots while still respecting the
    /// per-account concurrency cap). With no telemetry adapter wired for
    /// an agent the policy degrades to "round-robin + concurrency cap +
    /// health-probe back-off", strictly stronger than `RoundRobin`.
    /// Kept side-by-side with `RoundRobin` and `HighestLimit` while we
    /// collect operational data on which policy to keep.
    ///
    /// This is the strategy `specs/Remote-LLM-Proxy-Account-Selection.md`
    /// ASTR-AREQ1 names `balanced` (the default automatic strategy of the
    /// account picker and of REST launches). `balanced` is its canonical
    /// spelling; `auto` is still accepted everywhere a strategy name is, as an
    /// alias of it (`#[serde(alias)]` here, [`std::str::FromStr`] for the
    /// command line).
    #[serde(alias = "auto")]
    Balanced,
}

/// The schema lists every spelling a layer may carry, `auto` (the alias of
/// `balanced`, ASTR-AREQ1) included: a derived schema names only the canonical
/// spellings, because `schemars` does not read `#[serde(alias)]`, and a layer
/// that says `selection-strategy = "auto"` would then fail validation.
impl schemars::JsonSchema for SelectionStrategy {
    fn schema_name() -> String {
        "SelectionStrategy".to_string()
    }

    fn json_schema(_generator: &mut schemars::gen::SchemaGenerator) -> schemars::schema::Schema {
        schemars::schema::Schema::Object(schemars::schema::SchemaObject {
            instance_type: Some(schemars::schema::InstanceType::String.into()),
            enum_values: Some(
                Self::CLI_VALUES
                    .iter()
                    .map(|name| serde_json::Value::String((*name).to_string()))
                    .collect(),
            ),
            ..Default::default()
        })
    }
}

impl SelectionStrategy {
    /// The set of human-readable strategy names accepted by the CLI flag
    /// parser. Kept here (rather than on the clap side) so the spec, the
    /// help text, and the parser stay in sync.
    pub const CLI_VALUES: &'static [&'static str] = &[
        "default",
        "round-robin",
        "highest-limit",
        "balanced",
        "auto",
    ];

    /// Render the strategy as the same kebab-case string the CLI parser
    /// accepts. Useful for `--help` text, log lines, and round-trip tests.
    pub fn as_cli_str(&self) -> &'static str {
        match self {
            SelectionStrategy::Default => "default",
            SelectionStrategy::RoundRobin => "round-robin",
            SelectionStrategy::HighestLimit => "highest-limit",
            SelectionStrategy::Balanced => "balanced",
        }
    }
}

impl std::str::FromStr for SelectionStrategy {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        // Accept both kebab-case (the spec form) and snake_case (handy
        // when the value lands here via `RUST_LOG`-style env vars).
        match s.trim() {
            "default" => Ok(SelectionStrategy::Default),
            "round-robin" | "round_robin" | "roundrobin" => Ok(SelectionStrategy::RoundRobin),
            "highest-limit" | "highest_limit" | "highestlimit" => {
                Ok(SelectionStrategy::HighestLimit)
            }
            "balanced" | "auto" => Ok(SelectionStrategy::Balanced),
            other => Err(format!(
                "unknown selection strategy {other:?}; expected one of {:?}",
                SelectionStrategy::CLI_VALUES
            )),
        }
    }
}

/// `[credentials.selection]`: the scored selection's tunables that an
/// operator sets (`specs/Configuration.md` § Repository LLM
/// Provider/Account Policy and Credential Switching).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CredentialSelectionConfig {
    /// Hard cap on the live sessions one account serves under
    /// `SelectionStrategy::Balanced` (default 2). The local launcher applies
    /// it to the sessions it knows of, and the remote LLM proxy host across
    /// every device's capture sessions
    /// (`specs/Remote-LLM-Proxy-Account-Selection.md`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_per_account: Option<u32>,

    /// `[credentials.selection.overdue-boost]`: the depletion target `N`, time
    /// constant `τ` and scale `B` of the expiry-weighted ordering, per agent,
    /// and the target per account (`MAS-AREQ7`,
    /// `specs/Credentials-Management.md` § Expiry-weighted ordering). Unset,
    /// the defaults apply: 2 days, half a day and the dominant scale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overdue_boost: Option<OverdueBoostConfig>,
}

/// `[credentials.selection.overdue-boost]`: operator settings of the exponential
/// overdue boost `B * (exp(o / τ) - 1) / (exp(O / τ) - 1)`
/// (`specs/Credentials-Management.md` § Expiry-weighted ordering).
///
/// ```toml
/// [credentials.selection.overdue-boost.agents.claude]
/// target = "3d"          # N: how far into the weekly window the account should be depleted
/// time-constant = "12h"  # τ: how sharply the boost grows after the target
/// scale = 4000           # B: the boost at the reset (raised, never lowered, to dominate)
///
/// [credentials.selection.overdue-boost.accounts."claude:work"]
/// target = "4d"          # N of this account only; it uses its agent's τ and B
/// ```
///
/// The account key is `<agent>:<name>`, the spelling the account limits use
/// everywhere (`ah_account_limits::account_id`), so two agents' accounts of one
/// name never collide.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct OverdueBoostConfig {
    /// Settings per agent, keyed by the agent's `cli_arg` spelling (`claude`,
    /// `codex`, …).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub agents: std::collections::BTreeMap<String, OverdueBoostAgentConfig>,
    /// The target of single accounts, keyed `<agent>:<name>`.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub accounts: std::collections::BTreeMap<String, OverdueBoostAccountConfig>,
}

/// One agent's overdue-boost settings: `N`, `τ` and `B`. A missing key keeps
/// its default.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct OverdueBoostAgentConfig {
    /// `N`: how far into the 7-day weekly window the account should have been
    /// depleted (default `2d`). From this point the boost grows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "utoipa", schema(value_type = Option<String>))]
    pub target: Option<DepletionDuration>,
    /// `τ`: the time constant of the boost's exponential growth (default
    /// `1d`). Positive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "utoipa", schema(value_type = Option<String>))]
    pub time_constant: Option<DepletionDuration>,
    /// `B`: the boost an overdue account reaches at its weekly reset. Finite
    /// and positive. A value below the combined spread of the other score
    /// terms is raised to just above it, so the boost always dominates
    /// (`MAS-INV28`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "utoipa", schema(value_type = Option<f64>))]
    pub scale: Option<OverdueScale>,
}

/// One account's overdue-boost setting: only the target `N`; the account keeps
/// its agent's `τ` and `B`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct OverdueBoostAccountConfig {
    /// `N` of this account (see [`OverdueBoostAgentConfig::target`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "utoipa", schema(value_type = Option<String>))]
    pub target: Option<DepletionDuration>,
}

/// A span of days, hours, minutes and seconds as the depletion settings write
/// it: `"2d"`, `"36h"`, `"1d12h"`, `"90m"`, `"3600s"`. One or more
/// `<digits><unit>` groups with units `d`, `h`, `m`, `s` in that order, each at
/// most once. At most 366 days, which is longer than any limit window.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct DepletionDuration(pub Duration);

impl DepletionDuration {
    /// The longest span accepted: a year, far past every limit window, so a
    /// typo such as `"2000d"` is refused instead of silently disabling the boost.
    pub const MAX_SECONDS: u64 = 366 * 86_400;

    /// The span as a [`Duration`].
    pub const fn duration(self) -> Duration {
        self.0
    }

    /// The span in seconds.
    pub fn as_secs_f64(self) -> f64 {
        self.0.as_secs_f64()
    }

    /// Parse the string form.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let text = raw.trim();
        if text.is_empty() {
            return Err("empty duration".to_string());
        }
        let mut total: u64 = 0;
        let mut digits = String::new();
        // Units must appear at most once and in descending order.
        let mut last_rank = 0u8;
        for ch in text.chars() {
            if ch.is_ascii_digit() {
                digits.push(ch);
                continue;
            }
            let (rank, unit_secs) = match ch {
                'd' => (1u8, 86_400u64),
                'h' => (2, 3_600),
                'm' => (3, 60),
                's' => (4, 1),
                other => {
                    return Err(format!(
                        "{raw:?}: unexpected {other:?}; expected a duration such as \"2d\", \"36h\" or \"1d12h\""
                    ));
                }
            };
            if digits.is_empty() || rank <= last_rank {
                return Err(format!(
                    "{raw:?}: expected <digits><unit> groups in d, h, m, s order"
                ));
            }
            last_rank = rank;
            let value: u64 = digits.parse().map_err(|e| format!("{raw:?}: {e}"))?;
            digits.clear();
            total = value
                .checked_mul(unit_secs)
                .and_then(|secs| total.checked_add(secs))
                .ok_or_else(|| format!("{raw:?} is too large"))?;
        }
        if !digits.is_empty() {
            return Err(format!("{raw:?}: trailing digits without a unit"));
        }
        if total > Self::MAX_SECONDS {
            return Err(format!("{raw:?} is longer than 366 days"));
        }
        Ok(Self(Duration::from_secs(total)))
    }

    /// The canonical string form (`"2d"`, `"1d12h"`, `"0s"`).
    pub fn render(self) -> String {
        let secs = self.0.as_secs();
        if secs == 0 {
            return "0s".to_string();
        }
        let (d, h, m, s) = (
            secs / 86_400,
            (secs % 86_400) / 3_600,
            (secs % 3_600) / 60,
            secs % 60,
        );
        let mut out = String::new();
        for (value, unit) in [(d, 'd'), (h, 'h'), (m, 'm'), (s, 's')] {
            if value > 0 {
                out.push_str(&format!("{value}{unit}"));
            }
        }
        out
    }
}

impl fmt::Display for DepletionDuration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.render())
    }
}

impl Serialize for DepletionDuration {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.render())
    }
}

impl<'de> Deserialize<'de> for DepletionDuration {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

impl schemars::JsonSchema for DepletionDuration {
    fn schema_name() -> String {
        "DepletionDuration".to_string()
    }

    fn json_schema(_: &mut schemars::gen::SchemaGenerator) -> schemars::schema::Schema {
        use schemars::schema::{InstanceType, Schema, SchemaObject, StringValidation};
        let mut schema = SchemaObject {
            instance_type: Some(InstanceType::String.into()),
            string: Some(Box::new(StringValidation {
                pattern: Some(r"^\s*([0-9]+d)?([0-9]+h)?([0-9]+m)?([0-9]+s)?\s*$".to_string()),
                ..StringValidation::default()
            })),
            ..SchemaObject::default()
        };
        schema.metadata().description = Some(
            "A duration of d, h, m and s groups in that order, such as \"2d\", \"36h\" or \"1d12h\"."
                .to_string(),
        );
        Schema::Object(schema)
    }
}

/// `B`, the scale of the overdue boost: a finite number above zero. A TOML
/// `inf` or `nan`, zero or a negative number is refused where the layer is
/// read, with this message, rather than reaching the scoring (`MAS-INV10`: the
/// boost is finite).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverdueScale(f64);

// A value is never NaN (`new` refuses it), so equality is reflexive.
impl Eq for OverdueScale {}

impl OverdueScale {
    /// `value` as a scale, or why it is not one.
    pub fn new(value: f64) -> Result<Self, String> {
        if !value.is_finite() {
            return Err(format!("the overdue scale must be finite, got {value}"));
        }
        if value <= 0.0 {
            return Err(format!("the overdue scale must be above zero, got {value}"));
        }
        Ok(Self(value))
    }

    /// The scale.
    pub const fn get(self) -> f64 {
        self.0
    }
}

impl Serialize for OverdueScale {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_f64(self.0)
    }
}

impl<'de> Deserialize<'de> for OverdueScale {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = f64::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

impl schemars::JsonSchema for OverdueScale {
    fn schema_name() -> String {
        "OverdueScale".to_string()
    }

    fn json_schema(_: &mut schemars::gen::SchemaGenerator) -> schemars::schema::Schema {
        use schemars::schema::{InstanceType, NumberValidation, Schema, SchemaObject};
        let mut schema = SchemaObject {
            instance_type: Some(InstanceType::Number.into()),
            number: Some(Box::new(NumberValidation {
                exclusive_minimum: Some(0.0),
                ..NumberValidation::default()
            })),
            ..SchemaObject::default()
        };
        schema.metadata().description =
            Some("A finite number above zero: the scale `B` of the overdue boost.".to_string());
        Schema::Object(schema)
    }
}

/// A wait-out threshold: `wait-out-session-limit-up-to`.
///
/// Deserializes from integer minutes or a duration string and serializes back as
/// the canonical duration string, so a round trip through `ah config set` keeps
/// the key readable.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct WaitOutThreshold(pub Duration);

impl WaitOutThreshold {
    /// The threshold as a [`Duration`].
    pub const fn duration(self) -> Duration {
        self.0
    }

    /// Parse the string form: integer minutes (`"15"`), or one or more
    /// `<digits><unit>` groups with units `h`, `m`, `s` in that order
    /// (`"15m"`, `"1h30m"`, `"90s"`, `"0m"`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        let text = raw.trim();
        if text.is_empty() {
            return Err("empty duration".to_string());
        }
        if text.bytes().all(|b| b.is_ascii_digit()) {
            let minutes: u64 = text.parse().map_err(|e| format!("{raw:?}: {e}"))?;
            return minutes
                .checked_mul(60)
                .map(|secs| Self(Duration::from_secs(secs)))
                .ok_or_else(|| format!("{raw:?} is too large"));
        }
        let mut total: u64 = 0;
        let mut digits = String::new();
        // Units must appear at most once and in descending order.
        let mut last_rank = 0u8;
        for ch in text.chars() {
            if ch.is_ascii_digit() {
                digits.push(ch);
                continue;
            }
            let (rank, unit_secs) = match ch {
                'h' => (1u8, 3600u64),
                'm' => (2, 60),
                's' => (3, 1),
                other => {
                    return Err(format!(
                        "{raw:?}: unexpected {other:?}; expected a duration such as \"15m\", \"1h30m\" or \"90s\""
                    ));
                }
            };
            if digits.is_empty() || rank <= last_rank {
                return Err(format!(
                    "{raw:?}: expected <digits><unit> groups in h, m, s order"
                ));
            }
            last_rank = rank;
            let value: u64 = digits.parse().map_err(|e| format!("{raw:?}: {e}"))?;
            digits.clear();
            total = value
                .checked_mul(unit_secs)
                .and_then(|secs| total.checked_add(secs))
                .ok_or_else(|| format!("{raw:?} is too large"))?;
        }
        if !digits.is_empty() {
            return Err(format!("{raw:?}: trailing digits without a unit"));
        }
        Ok(Self(Duration::from_secs(total)))
    }

    /// The canonical string form (`"15m"`, `"1h30m"`, `"90s"`, `"0m"`).
    pub fn render(self) -> String {
        let secs = self.0.as_secs();
        if secs == 0 {
            return "0m".to_string();
        }
        let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
        let mut out = String::new();
        if h > 0 {
            out.push_str(&format!("{h}h"));
        }
        if m > 0 {
            out.push_str(&format!("{m}m"));
        }
        if s > 0 {
            out.push_str(&format!("{s}s"));
        }
        out
    }
}

impl fmt::Display for WaitOutThreshold {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.render())
    }
}

impl Serialize for WaitOutThreshold {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.render())
    }
}

impl<'de> Deserialize<'de> for WaitOutThreshold {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = WaitOutThreshold;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("integer minutes or a duration string such as \"15m\"")
            }
            fn visit_u64<E: serde::de::Error>(self, minutes: u64) -> Result<Self::Value, E> {
                minutes
                    .checked_mul(60)
                    .map(|secs| WaitOutThreshold(Duration::from_secs(secs)))
                    .ok_or_else(|| E::custom("wait-out threshold is too large"))
            }
            fn visit_i64<E: serde::de::Error>(self, minutes: i64) -> Result<Self::Value, E> {
                let minutes = u64::try_from(minutes)
                    .map_err(|_| E::custom("wait-out threshold must not be negative"))?;
                self.visit_u64(minutes)
            }
            fn visit_str<E: serde::de::Error>(self, raw: &str) -> Result<Self::Value, E> {
                WaitOutThreshold::parse(raw).map_err(E::custom)
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

impl schemars::JsonSchema for WaitOutThreshold {
    fn schema_name() -> String {
        "WaitOutThreshold".to_string()
    }

    fn json_schema(_: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
        use schemars::schema::{
            InstanceType, NumberValidation, Schema, SchemaObject, StringValidation,
            SubschemaValidation,
        };
        let minutes = SchemaObject {
            instance_type: Some(InstanceType::Integer.into()),
            number: Some(Box::new(NumberValidation {
                minimum: Some(0.0),
                ..NumberValidation::default()
            })),
            ..SchemaObject::default()
        };
        let duration = SchemaObject {
            instance_type: Some(InstanceType::String.into()),
            string: Some(Box::new(StringValidation {
                pattern: Some(r"^\s*([0-9]+|([0-9]+h)?([0-9]+m)?([0-9]+s)?)\s*$".to_string()),
                ..StringValidation::default()
            })),
            ..SchemaObject::default()
        };
        let mut schema = SchemaObject {
            subschemas: Some(Box::new(SubschemaValidation {
                any_of: Some(vec![Schema::Object(minutes), Schema::Object(duration)]),
                ..SubschemaValidation::default()
            })),
            ..SchemaObject::default()
        };
        schema.metadata().description = Some(
            "Integer minutes, or a duration string such as \"15m\", \"1h30m\" or \"90s\"."
                .to_string(),
        );
        Schema::Object(schema)
    }
}

/// The `[repositories.<id>.llm-policy]` table of one repository in a workspace
/// layer (`.agents/workspace.toml`, or a DB workspace fragment).
///
/// `[repositories]` also carries the repository-catalog settings
/// ([`crate::repositories::RepositoriesConfig`]: `local`, `github`, `gitlab`, …),
/// so this reads exactly one entry by id rather than typing the whole table. A
/// present but malformed `llm-policy` is an error, never "no policy": silently
/// dropping a restriction would be the fail-open shape.
pub fn workspace_repository_llm_policy(
    layer: &serde_json::Value,
    repo_id: &str,
) -> Result<Option<RepoLlmPolicyConfig>, String> {
    let Some(policy) = layer
        .get("repositories")
        .and_then(|repositories| repositories.get(repo_id))
        .and_then(|entry| entry.get("llm-policy"))
    else {
        return Ok(None);
    };
    serde_json::from_value(policy.clone())
        .map(Some)
        .map_err(|e| format!("repositories.{repo_id}.llm-policy: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ASTR-AREQ1 (`specs/Remote-LLM-Proxy-Account-Selection.md`): `balanced`
    /// is the scored selection's name and `auto` is accepted wherever a strategy
    /// name is, as its alias; the other names are unchanged.
    #[test]
    fn t_balanced_is_the_name_and_auto_its_alias() {
        for spelling in ["balanced", "auto", " balanced "] {
            assert_eq!(
                spelling.parse::<SelectionStrategy>(),
                Ok(SelectionStrategy::Balanced),
                "{spelling:?}"
            );
        }
        assert_eq!("default".parse(), Ok(SelectionStrategy::Default));
        assert_eq!("round-robin".parse(), Ok(SelectionStrategy::RoundRobin));
        assert_eq!("highest_limit".parse(), Ok(SelectionStrategy::HighestLimit));
        // The canonical spelling is `balanced`, and it round-trips.
        assert_eq!(SelectionStrategy::Balanced.as_cli_str(), "balanced");
        assert_eq!(
            SelectionStrategy::Balanced.as_cli_str().parse(),
            Ok(SelectionStrategy::Balanced)
        );
        let error = "fastest".parse::<SelectionStrategy>().expect_err("not a strategy");
        assert!(
            error.contains("balanced") && error.contains("auto"),
            "{error}"
        );

        // In a configuration file: written as `balanced`, read from either.
        #[derive(Deserialize, Serialize)]
        struct Doc {
            #[serde(rename = "selection-strategy")]
            strategy: SelectionStrategy,
        }
        for text in [
            "selection-strategy = \"auto\"",
            "selection-strategy = \"balanced\"",
        ] {
            let doc: Doc = toml::from_str(text).expect("parses");
            assert_eq!(doc.strategy, SelectionStrategy::Balanced, "{text}");
            assert_eq!(
                toml::to_string(&doc).expect("serializes").trim(),
                "selection-strategy = \"balanced\"",
                "{text}"
            );
        }
        assert!(toml::from_str::<Doc>("selection-strategy = \"fastest\"").is_err());
    }

    #[test]
    fn t_sections_parse_with_spec_spellings() {
        let text = r#"
[repo.llm-policy]
classification = "proprietary"
organization = "company-a"
tags = ["hipaa"]
allowed-providers = ["anthropic", "openai"]
allowed-accounts = ["company-a-work"]

[credentials.routing]
default-unmatched-policy = "deny"

[[credentials.routing.rules]]
name = "personal-projects"
match = { classification = ["personal", "open-source"] }
allowed-providers = ["anthropic"]
allowed-accounts = ["personal"]
preferred-accounts = ["personal"]

[[credentials.routing.rules]]
name = "company-a"
match = { organization = "company-a", remote-glob = "*github.com[:/]company-a/*" }

[manager_agent.llm-policy]
triage-mode = "manifest-only"
allowed-accounts = ["personal"]

[credentials.switching]
wait-out-session-limit-up-to = "15m"
"#;
        #[derive(Deserialize)]
        struct Doc {
            repo: crate::repo::RepoSection,
            credentials: Credentials,
            manager_agent: ManagerAgentConfig,
        }
        #[derive(Deserialize)]
        struct Credentials {
            routing: CredentialRoutingConfig,
            switching: CredentialSwitchingConfig,
        }
        let doc: Doc = toml::from_str(text).expect("parses");
        let policy = doc.repo.llm_policy.expect("llm-policy");
        assert_eq!(policy.classification.as_deref(), Some("proprietary"));
        assert_eq!(
            policy.allowed_providers,
            Some(vec!["anthropic".to_string(), "openai".to_string()])
        );
        assert_eq!(
            doc.credentials.routing.default_unmatched_policy,
            Some(DefaultUnmatchedPolicy::Deny)
        );
        assert_eq!(doc.credentials.routing.rules.len(), 2);
        assert_eq!(
            doc.credentials.routing.rules[0].matcher.classification,
            Some(RoutingMatchValue::Any(vec![
                "personal".to_string(),
                "open-source".to_string()
            ]))
        );
        assert_eq!(
            doc.credentials.routing.rules[1].matcher.organization,
            Some(RoutingMatchValue::One("company-a".to_string()))
        );
        assert_eq!(
            doc.manager_agent.llm_policy.expect("policy").triage_mode,
            Some(TriageMode::ManifestOnly)
        );
        assert_eq!(
            doc.credentials.switching.wait_out_session_limit_up_to,
            Some(WaitOutThreshold(Duration::from_secs(15 * 60)))
        );
    }

    #[test]
    fn t_unknown_keys_are_refused_in_the_policy_tables() {
        assert!(toml::from_str::<RepoLlmPolicyConfig>("allowed-provider = [\"x\"]").is_err());
        assert!(
            toml::from_str::<CredentialRoutingRule>(
                "name = \"r\"\nmatch = { clasification = \"x\" }"
            )
            .is_err()
        );
        assert!(toml::from_str::<CredentialSwitchingConfig>("wait-out = 3").is_err());
        // `[manager_agent]` itself is open: its other keys belong to the loop driver.
        let open: ManagerAgentConfig =
            toml::from_str("enabled = true\n[llm-policy]\ntriage-mode = \"intersection\"\n")
                .expect("other manager_agent keys are tolerated");
        assert_eq!(
            open.llm_policy.expect("policy").triage_mode,
            Some(TriageMode::Intersection)
        );
    }

    #[test]
    fn t_wait_out_threshold_accepts_minutes_and_duration_strings() {
        let minutes = |m: u64| WaitOutThreshold(Duration::from_secs(m * 60));
        for (raw, want) in [
            ("15m", minutes(15)),
            ("0m", minutes(0)),
            ("15", minutes(15)),
            ("1h30m", minutes(90)),
            ("90s", WaitOutThreshold(Duration::from_secs(90))),
            ("2h", minutes(120)),
        ] {
            assert_eq!(WaitOutThreshold::parse(raw), Ok(want), "{raw}");
        }
        for bad in ["", "m", "15x", "30m1h", "1h1h", "15m3", "-5"] {
            assert!(
                WaitOutThreshold::parse(bad).is_err(),
                "{bad:?} must not parse"
            );
        }
        #[derive(Deserialize)]
        struct T {
            v: WaitOutThreshold,
        }
        assert_eq!(toml::from_str::<T>("v = 15").expect("int").v, minutes(15));
        assert_eq!(
            toml::from_str::<T>("v = \"15m\"").expect("str").v,
            minutes(15)
        );
        assert!(toml::from_str::<T>("v = -1").is_err());
        assert_eq!(minutes(90).render(), "1h30m");
        assert_eq!(minutes(0).render(), "0m");
        assert_eq!(WaitOutThreshold(Duration::from_secs(90)).render(), "1m30s");
        // Round trip through the canonical spelling.
        for t in [
            minutes(15),
            minutes(90),
            WaitOutThreshold(Duration::from_secs(61)),
        ] {
            assert_eq!(WaitOutThreshold::parse(&t.render()), Ok(t));
        }
    }

    #[test]
    fn t_provider_ids_round_trip_and_unknown_spellings_do_not_parse() {
        for provider in UpstreamLlmProvider::ALL {
            assert_eq!(UpstreamLlmProvider::from_id(provider.id()), Some(*provider));
        }
        assert_eq!(UpstreamLlmProvider::ALL.len(), 9);
        assert_eq!(
            UpstreamLlmProvider::from_id(" Anthropic "),
            Some(UpstreamLlmProvider::Anthropic)
        );
        assert_eq!(UpstreamLlmProvider::from_id("antropic"), None);
        assert_eq!(UpstreamLlmProvider::from_id("anthropic-api"), None);
    }

    #[test]
    fn t_workspace_repository_llm_policy_reads_one_entry_and_refuses_malformed() {
        let layer = serde_json::json!({
            "repositories": {
                "local": { "enabled": true },
                "company-a-api": { "llm-policy": { "allowed-accounts": ["corp-a-1"] } },
                "broken": { "llm-policy": { "allowed-acounts": ["x"] } },
            }
        });
        assert_eq!(
            workspace_repository_llm_policy(&layer, "company-a-api"),
            Ok(Some(RepoLlmPolicyConfig {
                allowed_accounts: Some(vec!["corp-a-1".to_string()]),
                ..RepoLlmPolicyConfig::default()
            }))
        );
        assert_eq!(workspace_repository_llm_policy(&layer, "local"), Ok(None));
        assert_eq!(workspace_repository_llm_policy(&layer, "absent"), Ok(None));
        let err = workspace_repository_llm_policy(&layer, "broken").expect_err("malformed");
        assert!(err.contains("repositories.broken.llm-policy"), "{err}");
    }

    /// Operator settings of the overdue boost (`MAS-AREQ7`): durations in days
    /// to seconds, an account key of `<agent>:<name>`, and refusals that name
    /// the problem.
    #[test]
    fn t_overdue_boost_config_parses_durations_and_refuses_bad_values() {
        let parsed: CredentialSelectionConfig = toml::from_str(
            r#"
            max-concurrent-per-account = 3
            [overdue-boost.agents.claude]
            target = "3d"
            time-constant = "12h"
            scale = 4000
            [overdue-boost.accounts."claude:work"]
            target = "1d12h"
            "#,
        )
        .expect("a valid table");
        let boost = parsed.overdue_boost.expect("overdue-boost");
        let claude = &boost.agents["claude"];
        assert_eq!(
            claude.target.map(DepletionDuration::as_secs_f64),
            Some(259_200.0)
        );
        assert_eq!(
            claude.time_constant.map(DepletionDuration::as_secs_f64),
            Some(43_200.0)
        );
        assert_eq!(claude.scale.map(OverdueScale::get), Some(4000.0));
        assert_eq!(
            boost.accounts["claude:work"].target.map(DepletionDuration::as_secs_f64),
            Some(129_600.0)
        );
        // The canonical spelling round-trips.
        assert_eq!(DepletionDuration::parse("36h").unwrap().render(), "1d12h");
        assert_eq!(DepletionDuration::parse("0s").unwrap().render(), "0s");

        for (text, needle) in [
            (
                "[overdue-boost.agents.claude]\ntarget = \"2 days\"",
                "unexpected",
            ),
            (
                "[overdue-boost.agents.claude]\ntarget = \"1h1d\"",
                "d, h, m, s order",
            ),
            (
                "[overdue-boost.agents.claude]\ntarget = \"400d\"",
                "366 days",
            ),
            ("[overdue-boost.agents.claude]\ntarget = \"\"", "empty"),
            ("[overdue-boost.agents.claude]\nscale = 0", "above zero"),
            ("[overdue-boost.agents.claude]\nscale = -5", "above zero"),
            ("[overdue-boost.agents.claude]\nscale = inf", "finite"),
            ("[overdue-boost.agents.claude]\nscale = nan", "finite"),
            (
                "[overdue-boost.agents.claude]\ntau = \"1d\"",
                "unknown field",
            ),
            (
                "[overdue-boost.accounts.\"claude:a\"]\ntime-constant = \"1d\"",
                "unknown field",
            ),
        ] {
            let error = toml::from_str::<CredentialSelectionConfig>(text)
                .expect_err(&format!("{text} must be refused"));
            assert!(error.to_string().contains(needle), "{text}: {error}");
        }
    }
}

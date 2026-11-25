// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The coverage table (`specs/Account-Limits-Dashboard.md` § Provider
//! sources, "Coverage"; milestone AL14): for every agent and every shape and
//! kind of stored credential, which sources can report the account's limits,
//! or that none can (`no_limit_source`). No combination is left without a
//! decision.
//!
//! The table has two halves:
//!
//! * [`AGENTS`]: every [`AgentSoftware`] and the limit providers its stored
//!   credentials can resolve to ([`limit_provider_for`]). An agent missing
//!   here, or resolving to a provider its entry does not name, has no
//!   decision, and `test_every_agent_variant_has_a_limit_source_decision`
//!   fails.
//! * [`PROVIDERS`]: every [`LimitProvider`] and its sources
//!   ([`SourceDecision`]): the collection path, the surface (a collector id,
//!   a header family or a page surface), whether it is built or planned (and
//!   by which milestone), whether its wire shape is confirmed, which agents
//!   and credential kinds it serves, and what else it needs (traffic through
//!   the proxy, a browser profile, an opt-in, Linux egress confinement).
//!
//! [`decide`] combines them. An agent whose accounts the registry cannot
//! hold (`AgentSoftware::supports_credentials` false) has no source whatever
//! its credential's shape ([`NoSourceReason::NotARegistryAccount`]): every
//! collector and the dashboard list the registry's accounts. A source that is
//! built is checked against the
//! code that implements it by this module's tests: every built `provider_api`
//! source against the collector's own `supports`, every `proxy_body` source
//! against [`UsageEndpoint`], every `browser_page` source against
//! [`BrowserService`], every `agent_screen` source against [`ScreenSurface`],
//! every `agent_output` source against [`MessageSurface`] (AL19b)
//! and every `proxy_header` source against [`HeaderFamily::for_provider`], so
//! the table cannot claim a source the code does not have, nor omit one it
//! has.
//!
//! [`MessageSurface`]: crate::text::MessageSurface

use ah_domain_types::AgentSoftware;

use crate::model::{CredentialKindFact, CredentialShape, LimitProvider, limit_provider_for};

/// How a source reads an account's limits (spec § Collectors). The spellings
/// are the collection paths of `credentials.account-limits.collectors` and
/// of the observations' `source`, except `agent_screen`, a scheduled
/// collector whose observations carry `source = agent_output`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CoverageSource {
    /// Rank 1: limit headers on responses through the proxy.
    ProxyHeader,
    /// Rank 1: an agent's own usage call parsed in the proxy.
    ProxyBody,
    /// Rank 2: a provider usage API called by the daemon.
    ProviderApi,
    /// Rank 3, passive: a limit message an agent printed (AL19b).
    AgentOutput,
    /// Rank 3, active: the agent's own usage screen, headless (AL19).
    AgentScreen,
    /// Rank 4: the provider's page in the account's browser profile (AL13).
    BrowserPage,
    /// Rank 5: the setup-token probe, one minimal inference request whose
    /// limit headers are read (AL25). The only source that spends quota.
    QuotaProbe,
}

impl CoverageSource {
    /// The spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            CoverageSource::ProxyHeader => "proxy_header",
            CoverageSource::ProxyBody => "proxy_body",
            CoverageSource::ProviderApi => "provider_api",
            CoverageSource::AgentOutput => "agent_output",
            CoverageSource::AgentScreen => "agent_screen",
            CoverageSource::BrowserPage => "browser_page",
            CoverageSource::QuotaProbe => "quota_probe",
        }
    }
}

/// Whether a source exists in this build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceState {
    /// Implemented and registered.
    Built,
    /// Not implemented yet; the milestone that brings it.
    Planned {
        /// The milestone id (`AL20` was the last one with planned sources).
        milestone: &'static str,
    },
}

/// The evidence for the surface's shape (the spec's provider-table marks).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    /// **C**: the provider's own client source or documentation.
    Confirmed,
    /// **U**: community tools or inference; a live step confirms it.
    Unconfirmed,
}

/// Which credential kinds a source serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KindRule {
    /// Every kind, an unclassified credential included.
    Any,
    /// Only these kinds; an unclassified credential is not served.
    Only(&'static [CredentialKindFact]),
    /// Every kind but these; an unclassified credential is served.
    Except(&'static [CredentialKindFact]),
}

impl KindRule {
    /// Whether a credential of `kind` (`None`: unclassified) is served.
    pub fn admits(self, kind: Option<CredentialKindFact>) -> bool {
        match self {
            KindRule::Any => true,
            KindRule::Only(kinds) => kind.is_some_and(|kind| kinds.contains(&kind)),
            KindRule::Except(kinds) => !kind.is_some_and(|kind| kinds.contains(&kind)),
        }
    }
}

/// What a source needs beyond the account's provider, agent and kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Requirement {
    /// The account's traffic passes the proxy (capture on).
    AccountTraffic,
    /// The agent makes the usage call itself, through the proxy.
    AgentOwnUsageCall,
    /// A Claude login known to lack `user:profile` is not served.
    UsageScope,
    /// The stored ChatGPT login names its account id.
    ChatgptAccountId,
    /// Code Assist names a current tier and a project for the login.
    CodeAssistSetup,
    /// `credentials.account-limits.agent-screen-enabled`.
    AgentScreenOptIn,
    /// The agent's binary is installed on the device.
    AgentBinary,
    /// The agent's TCP egress can be confined to the collection proxy:
    /// Linux 6.7 or later (Landlock ABI 4). macOS needs a Seatbelt profile
    /// (milestone AL19c, not built), so agent screens are Linux-only.
    LinuxEgressConfinement,
    /// The registry names an Agent Harbor browser profile for the account,
    /// signed in by Agent Harbor itself.
    BrowserProfile,
    /// `credentials.account-limits.browser-enabled`.
    BrowserOptIn,
    /// The account is not in `credentials.account-limits.probe.exclude-accounts`
    /// and, for an unattended probe, `probe.enabled` resolves true; every
    /// probe within its bounds (AL25).
    ProbeAllowed,
    /// The agent runs in a session of the device daemon, whose ledger binds
    /// the account (`ah <agent>` through the daemon; a direct launch that
    /// registers only its recording has no ledger), and prints its limit
    /// message when it is refused (AL19b).
    DaemonSession,
}

/// One source of one limit provider's windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceDecision {
    /// The collection path.
    pub source: CoverageSource,
    /// The collector id, header family or page surface.
    pub surface: &'static str,
    /// Built or planned.
    pub state: SourceState,
    /// The evidence for the surface's shape.
    pub evidence: Evidence,
    /// The agents it serves; `None` for every agent of the provider.
    pub agents: Option<&'static [AgentSoftware]>,
    /// The credential kinds it serves.
    pub kinds: KindRule,
    /// What else it needs.
    pub requires: &'static [Requirement],
}

impl SourceDecision {
    /// Whether it serves an account of `agent` whose credential resolved to
    /// `provider` and is of `kind`.
    ///
    /// A `proxy_body` source also needs the proxy to attribute the body to
    /// that provider. The proxy's passive recorder knows the session's agent
    /// but not the stored credential's shape, so it attributes a usage body
    /// to `limit_provider_for(agent, None)` and records nothing when that is
    /// not the endpoint's provider (`AccountLimitRecorder::usage_body_observations`
    /// in `llm-api-proxy`). An OpenCode account, whose provider needs the
    /// shape, therefore has no `proxy_body` source.
    pub fn serves(
        &self,
        agent: AgentSoftware,
        provider: LimitProvider,
        kind: Option<CredentialKindFact>,
    ) -> bool {
        self.agents.is_none_or(|agents| agents.contains(&agent))
            && self.kinds.admits(kind)
            && (self.source != CoverageSource::ProxyBody
                || proxy_body_attribution(agent) == provider)
    }

    /// Whether this build has it.
    pub fn is_built(&self) -> bool {
        self.state == SourceState::Built
    }
}

/// The limit provider the proxy attributes an agent's own usage-call body
/// to: the agent's provider without a credential shape, the one
/// `llm-api-proxy`'s passive recorder computes.
pub fn proxy_body_attribution(agent: AgentSoftware) -> LimitProvider {
    limit_provider_for(agent, None)
}

/// The sources of one limit provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderCoverage {
    /// The limit provider.
    pub provider: LimitProvider,
    /// Its sources, cheapest first; empty for a provider with none.
    pub sources: &'static [SourceDecision],
}

/// The limit providers one agent's stored credentials resolve to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentCoverage {
    /// The agent.
    pub agent: AgentSoftware,
    /// Every provider [`limit_provider_for`] gives it, for any credential
    /// shape.
    pub providers: &'static [LimitProvider],
}

/// Why an account has no limit source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoSourceReason {
    /// Its provider reports no limits at any rank (a Gemini API key), or no
    /// provider is known (`unknown`: Amp, ACP, the cloud agents, an
    /// unrecognized credential).
    ProviderReportsNone,
    /// Its provider may have limits, but no source is built or planned for
    /// this agent and credential (Antigravity, Qwen).
    NoSourceForThisAccount,
    /// The registry cannot hold the agent's accounts
    /// (`AgentSoftware::supports_credentials` is false: ACP, the Antigravity
    /// launcher and the cloud agents), so no account of it is listed or
    /// collected. Copilot CLI, Goose and Qwen Code accounts are registry
    /// accounts since G9 (`specs/Remote-LLM-Proxy-Goose-Qwen-Copilot.md`).
    NotARegistryAccount,
}

/// The decision for one account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LimitSourceDecision {
    /// The sources that can report its limits, built or planned.
    Sources(Vec<SourceDecision>),
    /// None can: the dashboard shows "no limit source" and the signed-in
    /// state, never an error.
    NoLimitSource(NoSourceReason),
}

/// The decision for one account, with the provider it resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coverage {
    /// The account's limit provider.
    pub limit_provider: LimitProvider,
    /// Its sources, or none.
    pub decision: LimitSourceDecision,
}

const C: Evidence = Evidence::Confirmed;
const U: Evidence = Evidence::Unconfirmed;
const BUILT: SourceState = SourceState::Built;

/// The requirements of every agent-screen source (AL19).
const AGENT_SCREEN: &[Requirement] = &[
    Requirement::AgentScreenOptIn,
    Requirement::AgentBinary,
    Requirement::LinuxEgressConfinement,
];
/// The requirements of every browser-page source (AL13).
const BROWSER: &[Requirement] = &[Requirement::BrowserProfile, Requirement::BrowserOptIn];
/// A Claude setup token: Claude Code calls neither its usage API nor shows
/// plan usage on `/usage` with one (AL12, Open Question 7).
const NOT_A_SETUP_TOKEN: KindRule = KindRule::Except(&[CredentialKindFact::LongLivedIssuedToken]);

const fn source(
    source: CoverageSource,
    surface: &'static str,
    evidence: Evidence,
    requires: &'static [Requirement],
) -> SourceDecision {
    SourceDecision {
        source,
        surface,
        state: BUILT,
        evidence,
        agents: None,
        kinds: KindRule::Any,
        requires,
    }
}

const fn for_agents(
    mut decision: SourceDecision,
    agents: &'static [AgentSoftware],
) -> SourceDecision {
    decision.agents = Some(agents);
    decision
}

const fn for_kinds(mut decision: SourceDecision, kinds: KindRule) -> SourceDecision {
    decision.kinds = kinds;
    decision
}

// No source is planned since AL20 built the last planned collectors; a
// future one sets `state: SourceState::Planned { milestone }` on its entry.

/// The requirements of every agent-output source (AL19b).
const AGENT_OUTPUT: &[Requirement] = &[Requirement::DaemonSession];

use CoverageSource::{
    AgentOutput, AgentScreen, BrowserPage, ProviderApi, ProxyBody, ProxyHeader, QuotaProbe,
};
use Requirement::{AccountTraffic, AgentOwnUsageCall};

/// Every limit provider's sources (spec § Provider sources).
pub const PROVIDERS: &[ProviderCoverage] = &[
    ProviderCoverage {
        provider: LimitProvider::Anthropic,
        sources: &[
            source(
                ProxyHeader,
                "anthropic-ratelimit-unified",
                C,
                &[AccountTraffic],
            ),
            for_kinds(
                source(ProxyBody, "anthropic.oauth_usage", C, &[AgentOwnUsageCall]),
                NOT_A_SETUP_TOKEN,
            ),
            for_kinds(
                source(
                    ProviderApi,
                    "anthropic.oauth_usage",
                    C,
                    &[Requirement::UsageScope],
                ),
                KindRule::Only(&[CredentialKindFact::RotatingToken]),
            ),
            // Claude Code prints its limit message for every subscription
            // credential, a setup token included; the wording is **U** on
            // the wire until AL19b's live step.
            for_agents(
                source(
                    AgentOutput,
                    "anthropic.claude_code_limit_message",
                    U,
                    AGENT_OUTPUT,
                ),
                &[AgentSoftware::Claude],
            ),
            for_kinds(
                for_agents(
                    source(
                        AgentScreen,
                        "anthropic.claude_code_usage",
                        C,
                        &[
                            Requirement::UsageScope,
                            Requirement::AgentScreenOptIn,
                            Requirement::AgentBinary,
                            Requirement::LinuxEgressConfinement,
                        ],
                    ),
                    &[AgentSoftware::Claude],
                ),
                NOT_A_SETUP_TOKEN,
            ),
            source(BrowserPage, "anthropic.claude_ai_usage_page", U, BROWSER),
            // The setup-token probe (AL25): a setup token only. Its request
            // is the minting probe's; whether the API asks it for Claude
            // Code's client headers is unconfirmed until the live step.
            for_kinds(
                source(
                    QuotaProbe,
                    "anthropic.unified_probe",
                    U,
                    &[Requirement::ProbeAllowed],
                ),
                KindRule::Only(&[CredentialKindFact::LongLivedIssuedToken]),
            ),
        ],
    },
    ProviderCoverage {
        provider: LimitProvider::AnthropicApi,
        sources: &[source(
            ProxyHeader,
            "anthropic-ratelimit",
            C,
            &[AccountTraffic],
        )],
    },
    ProviderCoverage {
        provider: LimitProvider::OpenAiChatgpt,
        sources: &[
            source(ProxyHeader, "x-codex", C, &[AccountTraffic]),
            source(
                ProxyBody,
                "openai_chatgpt.wham_usage",
                C,
                &[AgentOwnUsageCall],
            ),
            source(
                ProviderApi,
                "openai_chatgpt.wham_usage",
                C,
                &[Requirement::ChatgptAccountId],
            ),
            for_agents(
                source(
                    AgentOutput,
                    "openai_chatgpt.codex_limit_message",
                    C,
                    AGENT_OUTPUT,
                ),
                &[AgentSoftware::Codex],
            ),
            for_agents(
                source(AgentScreen, "openai_chatgpt.codex_status", C, AGENT_SCREEN),
                &[AgentSoftware::Codex],
            ),
            source(BrowserPage, "openai_chatgpt.usage_page", U, BROWSER),
        ],
    },
    ProviderCoverage {
        provider: LimitProvider::OpenAiApi,
        sources: &[source(ProxyHeader, "x-ratelimit", C, &[AccountTraffic])],
    },
    ProviderCoverage {
        provider: LimitProvider::GoogleCodeAssist,
        // Gemini CLI only: Antigravity's quota RPC
        // (`retrieveUserQuotaSummary`) is unconfirmed and has no collector
        // or milestone, so an Antigravity account has no source.
        sources: &[
            for_agents(
                source(
                    ProxyBody,
                    "google_code_assist.retrieve_user_quota",
                    C,
                    &[AgentOwnUsageCall],
                ),
                &[AgentSoftware::Gemini],
            ),
            for_agents(
                source(
                    ProviderApi,
                    "google_code_assist.retrieve_user_quota",
                    C,
                    &[Requirement::CodeAssistSetup],
                ),
                &[AgentSoftware::Gemini],
            ),
            for_agents(
                source(
                    AgentOutput,
                    "google_code_assist.gemini_cli_limit_message",
                    C,
                    AGENT_OUTPUT,
                ),
                &[AgentSoftware::Gemini],
            ),
            for_agents(
                source(
                    AgentScreen,
                    "google_code_assist.gemini_cli_stats",
                    C,
                    AGENT_SCREEN,
                ),
                &[AgentSoftware::Gemini],
            ),
        ],
    },
    ProviderCoverage {
        provider: LimitProvider::GoogleApi,
        // A Gemini API key exposes no limits at any rank.
        sources: &[],
    },
    ProviderCoverage {
        provider: LimitProvider::GithubCopilot,
        // The endpoint is internal: its shape is the community `copilot-api`'s
        // reading until AL14's live step confirms it. No agent here is known
        // to make the call itself, so the proxy-body source is unconfirmed
        // too, and it serves only an agent the proxy attributes to Copilot without
        // a credential shape (the Copilot CLI, which the registry cannot hold;
        // `SourceDecision::serves`). github.com/settings/copilot has no
        // browser collector.
        sources: &[
            source(
                ProxyBody,
                "github_copilot.copilot_internal_user",
                U,
                &[AgentOwnUsageCall],
            ),
            source(ProviderApi, "github_copilot.copilot_internal_user", U, &[]),
        ],
    },
    ProviderCoverage {
        provider: LimitProvider::Cursor,
        // `cursor.com/api/usage` (unconfirmed) has no API collector.
        sources: &[source(
            BrowserPage,
            "cursor.dashboard_usage_page",
            U,
            BROWSER,
        )],
    },
    ProviderCoverage {
        provider: LimitProvider::Xai,
        // The AL13 browser candidate: grok.com's own rate-limits call,
        // unconfirmed until AL13's live step. xAI documents no limit headers.
        sources: &[source(BrowserPage, "xai.grok_rate_limits", U, BROWSER)],
    },
    ProviderCoverage {
        provider: LimitProvider::OpenRouter,
        // No agent here is known to call `/api/v1/key` itself (Cline does,
        // and is not an agent of this registry), and the proxy attributes no
        // agent's body to OpenRouter (`SourceDecision::serves`), so the
        // `proxy_body` source serves no account today.
        sources: &[
            source(ProxyBody, "openrouter.key", U, &[AgentOwnUsageCall]),
            source(ProviderApi, "openrouter.key", C, &[]),
        ],
    },
    // Milestone AL20. Each provider's accounts are OpenCode's (its
    // `deepseek`, `moonshotai` and `zai-coding-plan` keys). No agent here is
    // known to call these endpoints itself, and the proxy attributes no
    // OpenCode body to a provider (`SourceDecision::serves`), so each
    // `proxy_body` source serves no account today (as OpenRouter's). The
    // balance endpoints are documented; Z.ai's quota endpoint is the
    // community's reading until AL20's live step.
    ProviderCoverage {
        provider: LimitProvider::DeepSeek,
        sources: &[
            source(ProxyBody, "deepseek.balance", U, &[AgentOwnUsageCall]),
            source(ProviderApi, "deepseek.balance", C, &[]),
        ],
    },
    ProviderCoverage {
        provider: LimitProvider::Moonshot,
        sources: &[
            source(ProxyBody, "moonshot.balance", U, &[AgentOwnUsageCall]),
            source(ProviderApi, "moonshot.balance", C, &[]),
        ],
    },
    // Milestone AL29: MiniMax's Token Plan, an OpenCode `minimax` key, by the
    // same rules as AL20's providers. The remains endpoint is the community's
    // reading until AL29's live step.
    ProviderCoverage {
        provider: LimitProvider::Minimax,
        sources: &[
            source(ProxyBody, "minimax.remains", U, &[AgentOwnUsageCall]),
            source(ProviderApi, "minimax.remains", U, &[]),
        ],
    },
    ProviderCoverage {
        provider: LimitProvider::Zai,
        sources: &[
            source(ProxyBody, "zai.quota_limit", U, &[AgentOwnUsageCall]),
            source(ProviderApi, "zai.quota_limit", U, &[]),
        ],
    },
    // Milestone AL32: the Kimi Code membership. Moonshot publishes no usage
    // endpoint for it, so its only source is its own Messages answer's
    // rate-limit headers, read by the `kimi_code.key_check` collector — a
    // quota probe, run only within `[credentials.account-limits.probe]`'s
    // bounds, like the setup-token probe. Whether the gateway sends such a
    // header family at all is unconfirmed until the live step; an answer
    // without one records no window and is not a failure.
    ProviderCoverage {
        provider: LimitProvider::KimiCode,
        sources: &[source(
            QuotaProbe,
            "kimi_code.key_check",
            U,
            &[Requirement::ProbeAllowed],
        )],
    },
    ProviderCoverage {
        provider: LimitProvider::Qwen,
        // Qwen's only signal is a 429 "free allocated quota exceeded", which
        // the credential switcher's fault classifier handles and no source
        // records as a window; AL19b's limit messages cover Claude Code,
        // Codex and Gemini CLI only.
        sources: &[],
    },
    ProviderCoverage {
        provider: LimitProvider::Unknown,
        sources: &[],
    },
];

/// Every agent and the limit providers its credentials resolve to.
pub const AGENTS: &[AgentCoverage] = &[
    AgentCoverage {
        agent: AgentSoftware::Codex,
        providers: &[LimitProvider::OpenAiChatgpt, LimitProvider::OpenAiApi],
    },
    AgentCoverage {
        agent: AgentSoftware::Claude,
        providers: &[LimitProvider::Anthropic, LimitProvider::AnthropicApi],
    },
    AgentCoverage {
        agent: AgentSoftware::Copilot,
        providers: &[LimitProvider::GithubCopilot],
    },
    AgentCoverage {
        agent: AgentSoftware::Gemini,
        providers: &[LimitProvider::GoogleCodeAssist, LimitProvider::GoogleApi],
    },
    AgentCoverage {
        agent: AgentSoftware::Opencode,
        providers: &[
            LimitProvider::OpenRouter,
            LimitProvider::GithubCopilot,
            // Milestone AL20: its DeepSeek, Kimi and Z.ai provider keys.
            LimitProvider::DeepSeek,
            LimitProvider::Moonshot,
            LimitProvider::Zai,
            // Milestone AL29: its MiniMax key.
            LimitProvider::Minimax,
            // Milestone AL32: its Kimi Code membership key.
            LimitProvider::KimiCode,
            LimitProvider::AnthropicApi,
            LimitProvider::OpenAiApi,
            LimitProvider::GoogleApi,
            LimitProvider::Unknown,
        ],
    },
    AgentCoverage {
        agent: AgentSoftware::Qwen,
        providers: &[LimitProvider::Qwen, LimitProvider::Unknown],
    },
    AgentCoverage {
        agent: AgentSoftware::CursorCli,
        providers: &[LimitProvider::Cursor],
    },
    AgentCoverage {
        agent: AgentSoftware::Cursor,
        providers: &[LimitProvider::Cursor],
    },
    AgentCoverage {
        agent: AgentSoftware::Goose,
        // No `github-copilot`: only OpenCode's GitHub credential is known to
        // be a Copilot login (`limit_provider_for`).
        providers: &[
            LimitProvider::OpenRouter,
            LimitProvider::AnthropicApi,
            LimitProvider::OpenAiApi,
            LimitProvider::GoogleApi,
            LimitProvider::Unknown,
        ],
    },
    AgentCoverage {
        agent: AgentSoftware::Grok,
        providers: &[LimitProvider::Xai],
    },
    AgentCoverage {
        agent: AgentSoftware::Amp,
        providers: &[LimitProvider::Unknown],
    },
    // Muse's Meta account limits are not modelled until its credentials land
    // (Muse campaign M10); `limit_provider_for` answers `Unknown`.
    AgentCoverage {
        agent: AgentSoftware::Muse,
        providers: &[LimitProvider::Unknown],
    },
    // ZCode's Z.ai Coding Plan limits reuse the Z.ai quota collector once
    // ZCode accounts are held (ZCode campaign M18); until then
    // `limit_provider_for` answers `Unknown`.
    AgentCoverage {
        agent: AgentSoftware::Zcode,
        providers: &[LimitProvider::Unknown],
    },
    // MiniMax Code's Token Plan limits reuse `MinimaxRemainsCollector` once
    // MiniMax Code accounts are held (MiniMax Code campaign M18); until then
    // `limit_provider_for` answers `Unknown`.
    AgentCoverage {
        agent: AgentSoftware::MinimaxCode,
        providers: &[LimitProvider::Unknown],
    },
    AgentCoverage {
        agent: AgentSoftware::AntiGravity,
        providers: &[LimitProvider::GoogleCodeAssist],
    },
    AgentCoverage {
        agent: AgentSoftware::Antigravity,
        providers: &[LimitProvider::GoogleCodeAssist],
    },
    AgentCoverage {
        agent: AgentSoftware::Acp,
        providers: &[LimitProvider::Unknown],
    },
    AgentCoverage {
        agent: AgentSoftware::CloudCodex,
        providers: &[LimitProvider::Unknown],
    },
    AgentCoverage {
        agent: AgentSoftware::CloudCopilot,
        providers: &[LimitProvider::Unknown],
    },
    AgentCoverage {
        agent: AgentSoftware::CloudCursor,
        providers: &[LimitProvider::Unknown],
    },
    AgentCoverage {
        agent: AgentSoftware::CloudJules,
        providers: &[LimitProvider::Unknown],
    },
];

/// The sources of `provider`, if the table has it.
pub fn provider_coverage(provider: LimitProvider) -> Option<&'static ProviderCoverage> {
    PROVIDERS.iter().find(|entry| entry.provider == provider)
}

/// The decision for an account of `agent` whose stored credential has
/// `shape` (`None`: unknown) and `kind` (`None`: unclassified). `None` when
/// the table has no decision for it: the agent is missing from [`AGENTS`],
/// its credential resolves to a provider its entry does not name, or the
/// provider is missing from [`PROVIDERS`]. The tests make that impossible.
pub fn decide(
    agent: AgentSoftware,
    shape: Option<CredentialShape>,
    kind: Option<CredentialKindFact>,
) -> Option<Coverage> {
    let provider = limit_provider_for(agent, shape);
    let entry = AGENTS.iter().find(|entry| entry.agent == agent)?;
    if !entry.providers.contains(&provider) {
        return None;
    }
    let provider_sources = provider_coverage(provider)?.sources;
    let sources: Vec<SourceDecision> = provider_sources
        .iter()
        .filter(|source| source.serves(agent, provider, kind))
        .copied()
        .collect();
    let decision = if !agent.supports_credentials() {
        // `ah_credentials::validation::validate_account` refuses the agent's
        // accounts, so the registry, which every collector and the dashboard
        // list accounts from, holds none.
        LimitSourceDecision::NoLimitSource(NoSourceReason::NotARegistryAccount)
    } else if provider_sources.is_empty() && !provider.has_limit_source() {
        LimitSourceDecision::NoLimitSource(NoSourceReason::ProviderReportsNone)
    } else if sources.is_empty() {
        LimitSourceDecision::NoLimitSource(NoSourceReason::NoSourceForThisAccount)
    } else {
        LimitSourceDecision::Sources(sources)
    };
    Some(Coverage {
        limit_provider: provider,
        decision,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::api_collectors::{
        AnthropicOauthUsageCollector, ChatgptWhamUsageCollector, DeepSeekBalanceCollector,
        GithubCopilotUserCollector, GoogleCodeAssistQuotaCollector, MinimaxRemainsCollector,
        MoonshotBalanceCollector, OpenRouterKeyCollector, ZaiQuotaLimitCollector,
    };
    use crate::bodies::UsageEndpoint;
    use crate::browser_pages::BrowserService;
    use crate::collector::{AccountHeaders, AccountLimitCollector, AccountRef};
    use crate::headers::HeaderFamily;
    use crate::model::{CredentialAuth, CredentialFamily};
    use crate::screens::ScreenSurface;
    use crate::text::MessageSurface;

    /// The usage sources of the coding-plan providers, in one place, because
    /// an operator-side limits sweeper reads them: for each provider, the
    /// `--service` name a browser page would be read under, the origin and
    /// the path of the key-based endpoint, and whether a browser page exists
    /// at all.
    ///
    /// **No coding-plan provider has a browser page.** Their only usage
    /// source is the key-based endpoint below, which is also the call the
    /// vendor's own web app makes (that is how the community scripts found
    /// the Z.ai and MiniMax ones), so reading it with the key needs no
    /// browser session. [`BrowserService`] therefore has no variant for any
    /// of them, and the coverage table lists no `browser_page` source; this
    /// test fails if either changes without the other.
    ///
    /// `moonshot` here is the pay-as-you-go Kimi API Platform. The Kimi Code
    /// membership (`kimi-code`) is listed too, with no usage endpoint of its
    /// own: Moonshot publishes none, so its source is the Messages answer's
    /// rate-limit headers, read by the `kimi_code.key_check` quota probe
    /// (milestone AL32).
    #[test]
    fn the_coding_plan_providers_usage_endpoints_are_pinned_for_the_sweeper() {
        for (provider, service_name, origin, endpoint) in [
            (
                LimitProvider::Moonshot,
                "moonshot",
                crate::api_collectors::MOONSHOT_BASE_URL,
                UsageEndpoint::MoonshotBalance,
            ),
            (
                LimitProvider::Zai,
                "zai",
                crate::api_collectors::ZAI_BASE_URL,
                UsageEndpoint::ZaiQuotaLimit,
            ),
            (
                LimitProvider::Minimax,
                "minimax",
                crate::api_collectors::MINIMAX_BASE_URL,
                UsageEndpoint::MinimaxRemains,
            ),
        ] {
            // The stored spelling is the service name a browser page would
            // use, as every `BrowserService::as_str` is its provider's.
            assert_eq!(provider.as_str(), service_name);
            assert_eq!(endpoint.limit_provider(), provider);
            assert_eq!(endpoint.method(), "GET");
            assert!(origin.starts_with("https://"), "{origin}");

            // No browser page: not in `BrowserService`, and no
            // `browser_page` source in the coverage table.
            assert_eq!(
                BrowserService::for_limit_provider(provider),
                None,
                "{provider} has no browser page"
            );
            let entry = provider_coverage(provider).expect("listed");
            assert!(
                entry.sources.iter().all(|source| source.source != CoverageSource::BrowserPage),
                "{provider} lists a browser_page source but has no BrowserService"
            );

            // Exactly one provider-API source, and it is this endpoint's
            // collector.
            let api: Vec<&str> = entry
                .sources
                .iter()
                .filter(|source| source.source == CoverageSource::ProviderApi)
                .map(|source| source.surface)
                .collect();
            assert_eq!(api.len(), 1, "{provider}");
            assert!(
                api[0].starts_with(service_name),
                "{provider}: the collector id {} should name its service",
                api[0]
            );
        }

        // The membership has no usage endpoint at all: its one source is a
        // quota probe against its own Messages API, and it has no browser
        // page either.
        assert_eq!(LimitProvider::KimiCode.as_str(), "kimi-code");
        assert_eq!(
            crate::key_check::KIMI_CODE_BASE_URL,
            "https://api.kimi.ai/coding"
        );
        assert!(
            !UsageEndpoint::ALL
                .iter()
                .any(|endpoint| endpoint.limit_provider() == LimitProvider::KimiCode),
            "the Kimi Code membership publishes no usage endpoint"
        );
        assert_eq!(
            BrowserService::for_limit_provider(LimitProvider::KimiCode),
            None
        );
        let membership = provider_coverage(LimitProvider::KimiCode).expect("listed");
        assert_eq!(
            membership
                .sources
                .iter()
                .map(|source| (source.source, source.surface))
                .collect::<Vec<_>>(),
            vec![(CoverageSource::QuotaProbe, "kimi_code.key_check")]
        );

        // The three paths, spelled out, so a change to any of them is a
        // change to this test and to the sweeper's note in the spec.
        assert_eq!(
            UsageEndpoint::MoonshotBalance.path(),
            "/v1/users/me/balance"
        );
        assert_eq!(
            UsageEndpoint::ZaiQuotaLimit.path(),
            "/api/monitor/usage/quota/limit"
        );
        assert_eq!(
            UsageEndpoint::MinimaxRemains.path(),
            "/v1/api/openplatform/coding_plan/remains"
        );
    }

    /// Forces a decision for a new agent variant at compile time: adding a
    /// variant to `AgentSoftware` breaks this match until someone reads this
    /// module. The runtime half is the test below.
    fn decided(agent: AgentSoftware) -> bool {
        match agent {
            AgentSoftware::Codex
            | AgentSoftware::Claude
            | AgentSoftware::Copilot
            | AgentSoftware::Gemini
            | AgentSoftware::Opencode
            | AgentSoftware::Qwen
            | AgentSoftware::CursorCli
            | AgentSoftware::Cursor
            | AgentSoftware::Goose
            | AgentSoftware::Grok
            | AgentSoftware::Amp
            | AgentSoftware::Muse
            | AgentSoftware::Zcode
            | AgentSoftware::MinimaxCode
            | AgentSoftware::AntiGravity
            | AgentSoftware::Antigravity
            | AgentSoftware::Acp
            | AgentSoftware::CloudCodex
            | AgentSoftware::CloudCopilot
            | AgentSoftware::CloudCursor
            | AgentSoftware::CloudJules => AGENTS.iter().any(|entry| entry.agent == agent),
        }
    }

    /// Every credential shape: unknown, and each family with each mode.
    fn shapes() -> Vec<Option<CredentialShape>> {
        let mut shapes = vec![None];
        for family in CredentialFamily::ALL {
            for auth in CredentialAuth::ALL {
                shapes.push(Some(CredentialShape {
                    family: *family,
                    auth: *auth,
                }));
            }
        }
        shapes
    }

    /// Every credential kind: unclassified, and each kind.
    fn kinds() -> Vec<Option<CredentialKindFact>> {
        std::iter::once(None)
            .chain(CredentialKindFact::ALL.iter().copied().map(Some))
            .collect()
    }

    /// Milestone AL14: every agent variant, with every credential shape and
    /// kind, resolves to at least one collector (built or planned) or to
    /// `no_limit_source`; a provider that no source can report
    /// (`has_limit_source` false) is always `no_limit_source`. Every agent
    /// and every limit provider has exactly one entry.
    #[test]
    fn test_every_agent_variant_has_a_limit_source_decision() {
        for agent in AgentSoftware::all() {
            assert!(decided(*agent), "{agent:?} has no entry in AGENTS");
            for shape in shapes() {
                for kind in kinds() {
                    let coverage = decide(*agent, shape, kind).unwrap_or_else(|| {
                        panic!("no decision for {agent:?} with {shape:?} and {kind:?}")
                    });
                    if !coverage.limit_provider.has_limit_source() {
                        assert!(
                            matches!(coverage.decision, LimitSourceDecision::NoLimitSource(_)),
                            "{agent:?} {shape:?} {kind:?}"
                        );
                    }
                    if let LimitSourceDecision::Sources(sources) = &coverage.decision {
                        assert!(!sources.is_empty());
                    }
                }
            }
        }
        let agents: Vec<_> = AGENTS.iter().map(|entry| entry.agent).collect();
        let unique: BTreeSet<String> = agents.iter().map(|agent| format!("{agent:?}")).collect();
        assert_eq!(unique.len(), agents.len(), "one entry per agent");
        assert_eq!(agents.len(), AgentSoftware::all().len());
        for provider in LimitProvider::ALL {
            assert_eq!(
                PROVIDERS.iter().filter(|entry| entry.provider == *provider).count(),
                1,
                "{provider} has exactly one entry"
            );
        }
        // Every provider an agent entry names is one some shape resolves to,
        // so no entry lists a provider the agent never reaches.
        for entry in AGENTS {
            for provider in entry.providers {
                assert!(
                    shapes()
                        .iter()
                        .any(|shape| limit_provider_for(entry.agent, *shape) == *provider),
                    "{:?} never resolves to {provider}",
                    entry.agent
                );
            }
        }
    }

    /// The decisions the operator reads in the spec's coverage table,
    /// pinned: the Claude setup-token gap, Grok's browser candidate, the
    /// AL20 providers as built through OpenCode (none left planned),
    /// Copilot and OpenRouter as built.
    #[test]
    fn the_coverage_table_states_the_known_gaps() {
        let sources = |agent, shape, kind| -> Vec<(CoverageSource, &'static str, SourceState)> {
            match decide(agent, shape, kind).expect("decided").decision {
                LimitSourceDecision::Sources(sources) => sources
                    .iter()
                    .map(|source| (source.source, source.surface, source.state))
                    .collect(),
                LimitSourceDecision::NoLimitSource(_) => Vec::new(),
            }
        };
        // A Claude setup token: the proxy's headers, the agent's own limit
        // messages (AL19b), the browser page and, since AL25, the bounded
        // probe; never the free usage API.
        assert_eq!(
            sources(
                AgentSoftware::Claude,
                None,
                Some(CredentialKindFact::LongLivedIssuedToken)
            ),
            vec![
                (ProxyHeader, "anthropic-ratelimit-unified", BUILT),
                (AgentOutput, "anthropic.claude_code_limit_message", BUILT),
                (BrowserPage, "anthropic.claude_ai_usage_page", BUILT),
                (QuotaProbe, "anthropic.unified_probe", BUILT),
            ]
        );
        // Grok: the AL13 browser candidate, nothing else.
        assert_eq!(
            sources(AgentSoftware::Grok, None, None),
            vec![(BrowserPage, "xai.grok_rate_limits", BUILT)]
        );
        // Copilot and OpenRouter reach the registry through OpenCode: its
        // GitHub Copilot login and its OpenRouter key.
        let opencode_copilot = Some(CredentialShape {
            family: CredentialFamily::GitHub,
            auth: CredentialAuth::ApiKey,
        });
        let copilot = sources(AgentSoftware::Opencode, opencode_copilot, None);
        let openrouter = Some(CredentialShape {
            family: CredentialFamily::OpenRouter,
            auth: CredentialAuth::ApiKey,
        });
        // The provider API only: the proxy attributes an OpenCode session's
        // usage-call body to no provider (it does not know the stored
        // credential's shape), so OpenCode has no `proxy_body` source.
        assert_eq!(
            copilot,
            vec![(ProviderApi, "github_copilot.copilot_internal_user", BUILT)]
        );
        assert_eq!(
            sources(AgentSoftware::Opencode, openrouter, None),
            vec![(ProviderApi, "openrouter.key", BUILT)]
        );
        assert_eq!(
            proxy_body_attribution(AgentSoftware::Opencode),
            LimitProvider::Unknown
        );
        // An agent the proxy attributes by agent alone keeps its body source.
        assert!(sources(AgentSoftware::Claude, None, None).contains(&(
            ProxyBody,
            "anthropic.oauth_usage",
            BUILT
        )));
        // Copilot CLI, Goose and Qwen Code accounts are registry accounts
        // since G9 (`specs/Remote-LLM-Proxy-Goose-Qwen-Copilot.md`): a
        // Copilot account's GitHub token has Copilot's sources, a Goose
        // OpenRouter key OpenRouter's.
        let reason = |agent, shape, kind| decide(agent, shape, kind).expect("decided").decision;
        assert!(sources(AgentSoftware::Copilot, None, None).contains(&(
            ProviderApi,
            "github_copilot.copilot_internal_user",
            BUILT
        )));
        assert!(sources(AgentSoftware::Goose, openrouter, None).contains(&(
            ProviderApi,
            "openrouter.key",
            BUILT
        )));
        // An unrecognized Goose credential has no known provider; a Qwen Code
        // key's provider reports its quota only as a 429, which no source
        // records.
        assert_eq!(
            reason(AgentSoftware::Goose, None, None),
            LimitSourceDecision::NoLimitSource(NoSourceReason::ProviderReportsNone),
        );
        assert_eq!(
            reason(AgentSoftware::Qwen, None, None),
            LimitSourceDecision::NoLimitSource(NoSourceReason::NoSourceForThisAccount),
        );
        // The registry holds no cloud Copilot account, whatever the shape.
        assert_eq!(
            reason(AgentSoftware::CloudCopilot, None, None),
            LimitSourceDecision::NoLimitSource(NoSourceReason::NotARegistryAccount),
        );
        assert_eq!(
            reason(
                AgentSoftware::Gemini,
                Some(CredentialShape {
                    family: CredentialFamily::Google,
                    auth: CredentialAuth::ApiKey,
                }),
                Some(CredentialKindFact::StaticKey)
            ),
            LimitSourceDecision::NoLimitSource(NoSourceReason::ProviderReportsNone)
        );
        assert_eq!(
            reason(AgentSoftware::AntiGravity, None, None),
            LimitSourceDecision::NoLimitSource(NoSourceReason::NoSourceForThisAccount)
        );
        // Milestone AL20: DeepSeek, Kimi and Z.ai are built, not planned, and
        // reach the registry through OpenCode's provider keys: the provider
        // API only (the proxy attributes no OpenCode body). No source of any
        // provider is still planned.
        for (family, provider, surface) in [
            (
                CredentialFamily::DeepSeek,
                LimitProvider::DeepSeek,
                "deepseek.balance",
            ),
            (
                CredentialFamily::Moonshot,
                LimitProvider::Moonshot,
                "moonshot.balance",
            ),
            (CredentialFamily::Zai, LimitProvider::Zai, "zai.quota_limit"),
            (
                CredentialFamily::Minimax,
                LimitProvider::Minimax,
                "minimax.remains",
            ),
        ] {
            let entry = provider_coverage(provider).expect("listed");
            assert!(!entry.sources.is_empty());
            assert!(
                entry.sources.iter().all(SourceDecision::is_built),
                "{provider}"
            );
            let key = Some(CredentialShape {
                family,
                auth: CredentialAuth::ApiKey,
            });
            assert_eq!(
                sources(
                    AgentSoftware::Opencode,
                    key,
                    Some(CredentialKindFact::StaticKey)
                ),
                vec![(ProviderApi, surface, BUILT)],
                "{provider}"
            );
            // Another agent's credential of the family names no provider.
            assert_eq!(
                reason(AgentSoftware::Goose, key, None),
                LimitSourceDecision::NoLimitSource(NoSourceReason::ProviderReportsNone),
                "{provider}"
            );
        }
        assert!(
            PROVIDERS
                .iter()
                .flat_map(|entry| entry.sources.iter())
                .all(SourceDecision::is_built),
            "no planned source is left"
        );
        // Antigravity, a Gemini API key, Qwen and the cloud agents have none.
        for (agent, shape) in [
            (AgentSoftware::AntiGravity, None),
            (
                AgentSoftware::Gemini,
                Some(CredentialShape {
                    family: CredentialFamily::Google,
                    auth: CredentialAuth::ApiKey,
                }),
            ),
            (AgentSoftware::Qwen, None),
            (AgentSoftware::CloudJules, None),
            (AgentSoftware::Amp, None),
            (AgentSoftware::Muse, None),
            (AgentSoftware::Zcode, None),
            (AgentSoftware::MinimaxCode, None),
        ] {
            assert_eq!(sources(agent, shape, None), Vec::new(), "{agent:?}");
        }
        // Every agent-screen source needs Linux egress confinement.
        for entry in PROVIDERS {
            for source in entry.sources.iter().filter(|source| source.source == AgentScreen) {
                assert!(source.requires.contains(&Requirement::LinuxEgressConfinement));
            }
        }
    }

    /// A reference for `agent` and `provider` with a credential of `kind`
    /// presenting every account-bound header a collector looks for.
    fn reference(
        agent: AgentSoftware,
        provider: LimitProvider,
        kind: Option<CredentialKindFact>,
    ) -> AccountRef {
        AccountRef {
            account_id: format!("{}:work-cov", agent.cli_arg()),
            agent,
            account_name: "work-cov".into(),
            limit_provider: provider,
            credential_kind: kind,
            headers: AccountHeaders::new([
                (
                    "authorization".to_string(),
                    "Bearer invented-al14".to_string(),
                ),
                (
                    "chatgpt-account-id".to_string(),
                    "acct-invented-al14".to_string(),
                ),
            ]),
            access_expires_at_ms: None,
            oauth_scopes: None,
            google_cloud_project: None,
            browser_profile: Some("work-cov-profile".into()),
        }
    }

    /// The table's built sources are the code's: for every agent, provider
    /// and kind, the provider API collectors that support the account are
    /// exactly the built `provider_api` sources the table lists, and the
    /// usage endpoints, browser pages, agent screens and header families
    /// match the `proxy_body`, `browser_page`, `agent_screen` and
    /// `proxy_header` sources.
    #[test]
    fn built_sources_match_the_code_that_implements_them() {
        let collectors: Vec<Box<dyn AccountLimitCollector>> = vec![
            Box::new(AnthropicOauthUsageCollector::new()),
            Box::new(ChatgptWhamUsageCollector::new()),
            Box::new(GoogleCodeAssistQuotaCollector::new()),
            Box::new(GithubCopilotUserCollector::new()),
            Box::new(OpenRouterKeyCollector::new()),
            Box::new(DeepSeekBalanceCollector::new()),
            Box::new(MoonshotBalanceCollector::new()),
            Box::new(ZaiQuotaLimitCollector::new()),
            Box::new(MinimaxRemainsCollector::new()),
        ];
        // The quota probes (AL25's setup-token probe, AL32's Kimi Code key
        // check) are their own rank.
        let probes: Vec<Box<dyn AccountLimitCollector>> = vec![
            Box::new(crate::probe::AnthropicUnifiedProbeCollector::new()),
            Box::new(crate::KimiCodeKeyCheckCollector::new()),
        ];
        for entry in AGENTS {
            for provider in entry.providers {
                for kind in kinds() {
                    let listed = |path: CoverageSource| -> BTreeSet<&'static str> {
                        provider_coverage(*provider)
                            .expect("listed")
                            .sources
                            .iter()
                            .filter(|source| {
                                source.source == path
                                    && source.is_built()
                                    && source.serves(entry.agent, *provider, kind)
                            })
                            .map(|source| source.surface)
                            .collect()
                    };
                    let what = format!("{:?} {provider} {kind:?}", entry.agent);
                    let account = reference(entry.agent, *provider, kind);
                    let supported: BTreeSet<&'static str> = collectors
                        .iter()
                        .filter(|collector| collector.supports(&account))
                        .map(|collector| collector.id().as_str())
                        .collect();
                    assert_eq!(listed(ProviderApi), supported, "provider_api: {what}");
                    let probed: BTreeSet<&'static str> = probes
                        .iter()
                        .filter(|probe| probe.supports(&account))
                        .map(|probe| probe.id().as_str())
                        .collect();
                    assert_eq!(listed(QuotaProbe), probed, "quota_probe: {what}");

                    let bodies: BTreeSet<&'static str> = UsageEndpoint::ALL
                        .iter()
                        .filter(|endpoint| endpoint.limit_provider() == *provider)
                        .map(|endpoint| endpoint.surface())
                        .collect();
                    // A body source may narrow by agent or kind (who makes the
                    // call), never name an endpoint the proxy does not match.
                    assert!(listed(ProxyBody).is_subset(&bodies), "proxy_body: {what}");

                    let page: BTreeSet<&'static str> =
                        BrowserService::for_limit_provider(*provider)
                            .map(BrowserService::surface)
                            .into_iter()
                            .collect();
                    assert_eq!(listed(BrowserPage), page, "browser_page: {what}");

                    let screen: BTreeSet<&'static str> = ScreenSurface::for_agent(entry.agent)
                        .filter(|surface| surface.limit_provider() == *provider)
                        .filter(|_| {
                            // The agent-screen collector refuses a Claude setup
                            // token (`AgentScreenCollector::supports` in ah-cli).
                            !(entry.agent == AgentSoftware::Claude
                                && kind == Some(CredentialKindFact::LongLivedIssuedToken))
                        })
                        .map(ScreenSurface::id)
                        .into_iter()
                        .collect();
                    assert_eq!(listed(AgentScreen), screen, "agent_screen: {what}");

                    // The agent-output observer records a message surface's
                    // windows for its provider (AL19b).
                    let messages: BTreeSet<&'static str> = MessageSurface::for_agent(entry.agent)
                        .filter(|surface| surface.limit_provider() == *provider)
                        .map(MessageSurface::id)
                        .into_iter()
                        .collect();
                    assert_eq!(listed(AgentOutput), messages, "agent_output: {what}");

                    let families: BTreeSet<&'static str> = HeaderFamily::for_provider(*provider)
                        .iter()
                        .map(|family| family.as_str())
                        .collect();
                    assert!(
                        listed(ProxyHeader).is_subset(&families),
                        "proxy_header: {what}"
                    );
                }
            }
        }
        // Every usage endpoint the proxy matches is listed for its provider.
        for endpoint in UsageEndpoint::ALL {
            let entry = provider_coverage(endpoint.limit_provider()).expect("listed");
            assert!(
                entry.sources.iter().any(
                    |source| source.source == ProxyBody && source.surface == endpoint.surface()
                ),
                "{} is listed",
                endpoint.surface()
            );
        }
    }
}

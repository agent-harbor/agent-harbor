// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Rank-2 provider API collectors (`specs/Account-Limits-Dashboard.md`
//! § Rank 2: provider API collectors).
//!
//! * [`AnthropicOauthUsageCollector`], `anthropic.oauth_usage` (`GET
//!   /api/oauth/usage`): milestone AL10 brought it so that the scheduler had
//!   a real collector to drive end to end; milestone AL12 (its Claude slice)
//!   fixed its client headers and settled what it does with a setup token
//!   (below).
//! * [`ChatgptWhamUsageCollector`], `openai_chatgpt.wham_usage` (`GET
//!   /backend-api/wham/usage` with `ChatGPT-Account-Id`), and
//!   [`GoogleCodeAssistQuotaCollector`],
//!   `google_code_assist.retrieve_user_quota` (`POST
//!   /v1internal:loadCodeAssist` for the project and tier, then `POST
//!   /v1internal:retrieveUserQuota`): milestone AL12b.
//! * [`GithubCopilotUserCollector`], `github_copilot.copilot_internal_user`
//!   (`GET https://api.github.com/copilot_internal/user` with the stored
//!   GitHub token), and [`OpenRouterKeyCollector`], `openrouter.key` (`GET
//!   https://openrouter.ai/api/v1/key` with the stored key): milestone AL14.
//!
//! **Which Copilot credentials.** An account of limit provider
//! `github-copilot` (the Copilot CLI's stored login or token, or an OpenCode
//! GitHub Copilot login) whose stored credential presents a bearer, which is
//! always a credential in Agent Harbor's registry: nothing here reads `gh`'s,
//! VS Code's or the Copilot CLI's own token stores. The GitHub token is sent
//! as stored and never exchanged for a Copilot token (the
//! `/copilot_internal/v2/token` exchange the Copilot clients in
//! `third-party/opencode/internal/llm/provider/copilot.go` and
//! `third-party/goose/crates/goose/src/providers/githubcopilot.rs` make
//! before inference): `/copilot_internal/user` takes the GitHub token itself,
//! and an exchange would mint a credential. The endpoint is internal; its
//! shape is the community `copilot-api`'s reading and is **unconfirmed on the
//! wire** until AL14's live step.
//!
//! **Which OpenRouter credentials.** An account of limit provider
//! `openrouter` (OpenCode or Goose with an OpenRouter key). A static key has
//! no refresh at all.
//!
//! * [`DeepSeekBalanceCollector`], `deepseek.balance` (`GET
//!   https://api.deepseek.com/user/balance`), [`MoonshotBalanceCollector`],
//!   `moonshot.balance` (`GET https://api.moonshot.ai/v1/users/me/balance`)
//!   and [`ZaiQuotaLimitCollector`], `zai.quota_limit` (`GET
//!   https://api.z.ai/api/monitor/usage/quota/limit`, unconfirmed on the
//!   wire): milestone AL20.
//! * [`MinimaxRemainsCollector`], `minimax.remains` (`GET
//!   https://www.minimax.io/v1/api/openplatform/coding_plan/remains`,
//!   unconfirmed on the wire): milestone AL29, an OpenCode account's
//!   `minimax` key, by the same rules as the three above. It records each
//!   model's window, total and reset, and an unknown used share.
//!
//! **Which DeepSeek, Kimi and Z.ai credentials.** An account of limit
//! provider `deepseek`, `moonshot` or `zai` whose stored credential presents
//! the provider's static API key as a bearer: an OpenCode account's
//! `deepseek`, `moonshotai` or `zai-coding-plan` (or `zai`) key
//! (`account_ref_for` in `ah-credentials`). Each call reads a balance or a
//! quota, never a model, so no collection spends quota (AL-AREQ11). A key of
//! the providers' China platforms (`api.moonshot.cn`, `open.bigmodel.cn`)
//! is not read: those are separate accounts on other origins.
//!
//! Each reuses the body parser the proxy's passive recorder uses for the
//! same endpoint ([`crate::bodies`], milestone AL8).
//!
//! **Which Claude credentials it uses.** Only a Claude Code OAuth login (a
//! rotating credential), never a setup token, because that is what Claude
//! Code itself does. In the Claude Code 2.1.300 client, `fetchUtilization`
//! (the `/usage` call) returns without making a request unless the
//! credential's scopes include `user:profile`. A `claude /login` credential
//! is granted `user:profile`, `user:inference`, `user:sessions:claude_code`
//! and more, while a setup token (`CLAUDE_CODE_OAUTH_TOKEN`) is given
//! `user:inference` only: the client builds its credential with the default
//! scopes `["user:inference"]`. Whether `api.anthropic.com` would accept a
//! setup token on this endpoint is therefore never exercised by the client,
//! and it is not tried here either. A setup-token account has no API source;
//! its limits come from the proxy's `anthropic-ratelimit-unified-*` headers
//! when the account is used (rank 1) or, later, from the browser page (rank
//! 4, milestone AL13).
//!
//! A login whose stored scopes are known to lack `user:profile` is not
//! called either ([`ANTHROPIC_USAGE_SCOPE`]); one whose scopes are not
//! stored is called, and a 403 from the endpoint is
//! [`CollectError::NoUsageScope`], which leaves the credential's standing
//! alone.
//!
//! **Which ChatGPT credentials.** A Codex ChatGPT login (limit provider
//! `openai-chatgpt`) whose stored credential names its ChatGPT account id.
//! Codex sends `ChatGPT-Account-Id` on every backend call when its login has
//! one (`Client::headers` in
//! `third-party/codex/codex-rs/backend-client/src/client.rs`), and the
//! backend picks the workspace whose limits it reports by it, so without the
//! id a team member's personal workspace could be read in place of the
//! team's. An OpenAI API key has no usage endpoint (limit provider
//! `openai-api`; its limits are the proxy's `x-ratelimit-*` headers).
//!
//! **Which Gemini credentials.** A Gemini CLI Google OAuth login (limit
//! provider `google-code-assist`, agent `gemini`). The collector makes the
//! two calls Gemini CLI makes (`setupUser` in
//! `third-party/gemini-cli/packages/core/src/code_assist/setup.ts`, then
//! `refreshUserQuota` in `packages/core/src/config/config.ts`):
//! `loadCodeAssist` names the account's tier and Code Assist project, and
//! `retrieveUserQuota` is asked for that project. It never onboards: an
//! account without a current tier is one Gemini CLI would onboard
//! (`onboardUser`, a write) on its next start, and the collector answers
//! [`CollectError::Unsupported`] instead. An account whose service names no
//! project and which states no `GOOGLE_CLOUD_PROJECT` of its own is one
//! Gemini CLI refuses (`ProjectIdRequiredError`); also `Unsupported`. A
//! Gemini API key has no limit source at all (limit provider `google-api`),
//! and Antigravity's quota RPC is not confirmed (spec § Provider sources),
//! so neither is collected.
//!
//! **Plan tiers.** `wham/usage` names the ChatGPT plan (`plan_type`) and
//! `loadCodeAssist` the Code Assist tier (`paidTier.id`, else
//! `currentTier.id`, the order `setupUser` uses). Each lands in
//! [`CollectedLimits::facts`] as the plan tier ([`plan_tier_name`]); the
//! Anthropic body names none.
//!
//! **Where the fixed client headers live.** `ah_credentials::provider_headers`
//! supplies the account-bound headers ([`AccountRef::headers`]). The
//! endpoints' fixed, non-secret client headers are this module's constants
//! ([`ANTHROPIC_OAUTH_USAGE_CLIENT_HEADERS`],
//! [`CHATGPT_WHAM_USAGE_CLIENT_HEADERS`], [`CODE_ASSIST_CLIENT_HEADERS`])
//! rather than entries of `provider_headers.rs`: this crate must not depend
//! on `ah-credentials` (the structural half of "never logs in",
//! `tests/dependency_closure.rs`).
//!
//! Rules every collector here follows:
//!
//! * it sends the [`AccountRef`]'s account-bound headers and the endpoint's
//!   fixed non-secret headers, nothing else;
//! * it never refreshes a credential: an expired access token is
//!   [`CollectError::CredentialExpiredAwaitingAgentRefresh`] and no request
//!   is made; an [`AccountRef`] holds no refresh token to refresh with;
//! * it follows no redirect, so the credential is never presented to another
//!   origin;
//! * 401 is [`CollectError::Invalid`]; 403 (the credential may not read the
//!   endpoint, though it may still serve inference) is
//!   [`CollectError::NoUsageScope`], never a verdict on the credential; 429
//!   (and a 503 with `Retry-After`) is [`CollectError::Throttled`], a body
//!   the parser does not know is [`CollectError::Drift`] (a 3xx is drift of
//!   class `unexpected_redirect`, a body over [`MAX_USAGE_BODY_BYTES`]
//!   `body_too_large`), a 5xx and any other status are
//!   [`CollectError::Transport`] keeping the status class
//!   ([`crate::HttpStatusClass`], for the breakage report rules), and no
//!   error holds body text;
//! * its base URL is the provider's origin; only a build with the
//!   `test-support` feature reads a loopback override from the environment
//!   ([`loopback_base_url_override`]).

use std::time::Duration;

use ah_domain_types::AgentSoftware;
use async_trait::async_trait;
use serde_json::{Map, Value, json};

use crate::bodies::{
    BodyWindow, UsageBodyError, UsageEndpoint, parse_chatgpt_wham_plan_type, parse_copilot_plan,
    parse_zai_plan, read_load_code_assist, read_usage_reading,
};
use ah_breakage_report::ErrorClass;

use crate::breakage::DriftDetail;
use crate::collector::{
    AccountLimitCollector, AccountRef, CollectContext, CollectError, CollectedLimits, CollectorId,
    CollectorRank, HttpStatusClass,
};
use crate::model::{
    CredentialFacts, CredentialKindFact, LimitProvider, LimitSource, ObservationId, SignedInState,
    WindowKind, WindowObservation,
};
use crate::schedule::parse_retry_after;

/// The `anthropic.oauth_usage` collector id.
pub const ANTHROPIC_OAUTH_USAGE: CollectorId = CollectorId("anthropic.oauth_usage");

/// The `openai_chatgpt.wham_usage` collector id.
pub const OPENAI_CHATGPT_WHAM_USAGE: CollectorId = CollectorId("openai_chatgpt.wham_usage");

/// The `google_code_assist.retrieve_user_quota` collector id.
pub const GOOGLE_CODE_ASSIST_RETRIEVE_USER_QUOTA: CollectorId =
    CollectorId("google_code_assist.retrieve_user_quota");

/// The environment variable that points the Anthropic usage collector at a
/// loopback fixture (`ah-cred-test-server`) in tests. It is read only by a
/// build with the `test-support` feature
/// ([`AnthropicOauthUsageCollector::for_daemon`]), and honoured there only
/// for an `http(s)` URL whose host is a loopback address, so even a test
/// build never sends a credential to another machine
/// ([`loopback_base_url_override`]).
pub const ANTHROPIC_BASE_URL_OVERRIDE_ENV: &str = "AH_ACCOUNT_LIMITS_TEST_ANTHROPIC_BASE_URL";

/// [`ANTHROPIC_BASE_URL_OVERRIDE_ENV`]'s counterpart for the ChatGPT usage
/// collector ([`ChatgptWhamUsageCollector::for_daemon`]), with the same
/// `test-support` and loopback restrictions.
pub const CHATGPT_BASE_URL_OVERRIDE_ENV: &str = "AH_ACCOUNT_LIMITS_TEST_CHATGPT_BASE_URL";

/// [`ANTHROPIC_BASE_URL_OVERRIDE_ENV`]'s counterpart for the Gemini Code
/// Assist quota collector ([`GoogleCodeAssistQuotaCollector::for_daemon`]),
/// with the same `test-support` and loopback restrictions.
pub const CODE_ASSIST_BASE_URL_OVERRIDE_ENV: &str = "AH_ACCOUNT_LIMITS_TEST_GEMINI_BASE_URL";

/// [`ANTHROPIC_BASE_URL_OVERRIDE_ENV`]'s counterpart for the GitHub Copilot
/// collector ([`GithubCopilotUserCollector::for_daemon`]), with the same
/// `test-support` and loopback restrictions.
pub const GITHUB_BASE_URL_OVERRIDE_ENV: &str = "AH_ACCOUNT_LIMITS_TEST_GITHUB_BASE_URL";

/// [`ANTHROPIC_BASE_URL_OVERRIDE_ENV`]'s counterpart for the OpenRouter
/// collector ([`OpenRouterKeyCollector::for_daemon`]), with the same
/// `test-support` and loopback restrictions.
pub const OPENROUTER_BASE_URL_OVERRIDE_ENV: &str = "AH_ACCOUNT_LIMITS_TEST_OPENROUTER_BASE_URL";

/// Every test-only base-URL override of the daemon's provider API
/// collectors. A test that starts a daemon sets all of them to its fixture
/// or removes all of them, so that no test daemon can reach a real provider.
pub const BASE_URL_OVERRIDE_ENVS: &[&str] = &[
    ANTHROPIC_BASE_URL_OVERRIDE_ENV,
    CHATGPT_BASE_URL_OVERRIDE_ENV,
    CODE_ASSIST_BASE_URL_OVERRIDE_ENV,
    GITHUB_BASE_URL_OVERRIDE_ENV,
    OPENROUTER_BASE_URL_OVERRIDE_ENV,
    DEEPSEEK_BASE_URL_OVERRIDE_ENV,
    MOONSHOT_BASE_URL_OVERRIDE_ENV,
    ZAI_BASE_URL_OVERRIDE_ENV,
    MINIMAX_BASE_URL_OVERRIDE_ENV,
    crate::key_check::KIMI_CODE_BASE_URL_OVERRIDE_ENV,
];

/// The environment variable that confines every provider collector a daemon
/// builds (`for_daemon`) to loopback, in **every** build, `test-support` or
/// not: set to `1`, a collector whose base URL is not a loopback URL calls
/// [`TEST_SUPPORT_UNREACHABLE_BASE_URL`] instead, so it fails to connect
/// before anything leaves the host ([`loopback_only`]).
///
/// The `test-support` gate is a property of how the `ah` binary was
/// compiled, and a test runs whatever binary is at its path when it spawns a
/// daemon: `CARGO_BIN_EXE_ah` names the shared `target/debug/ah`, which any
/// plain `cargo build -p ah-cli` in the same target directory replaces with
/// a build that calls the real origins. Every test daemon harness sets this
/// variable (`crates/ah-cli/tests/common/private_daemon.rs`), so whichever
/// binary runs, an invented credential never reaches a provider.
///
/// Honouring it in a shipped daemon is safe: it can only take calls away
/// from the provider, never send a credential anywhere else. It follows the
/// remote proxy's `AH_TEST_PROXY_OUTBOUND_LOOPBACK_ONLY`
/// (`ah_credentials::outbound_guard`, which this crate may not depend on):
/// a switch that only refuses, honoured in every build, always set by the
/// harnesses. It replaces the base URL rather than the resolver, so a
/// system proxy (`HTTPS_PROXY`) cannot carry the call out either. The daemon also
/// leaves out the collectors that reach a provider through another program
/// (the agent screens and the browser pages), since those cannot be
/// confined to loopback (`ah_cli::daemon::account_limits_scheduler`).
pub const LOOPBACK_ONLY_ENV: &str = "AH_ACCOUNT_LIMITS_TEST_LOOPBACK_ONLY";

/// What a daemon logs when [`LOOPBACK_ONLY_ENV`] confines its collectors, so
/// that a test harness can check that the `ah` it started honours it.
pub const LOOPBACK_ONLY_LOG: &str = "account limits: provider collectors confined to loopback (AH_ACCOUNT_LIMITS_TEST_LOOPBACK_ONLY)";

/// Whether [`LOOPBACK_ONLY_ENV`] is set to `1` in this process's
/// environment.
pub fn loopback_only() -> bool {
    std::env::var(LOOPBACK_ONLY_ENV).is_ok_and(|value| value.trim() == "1")
}

/// The `github_copilot.copilot_internal_user` collector id.
pub const GITHUB_COPILOT_COPILOT_INTERNAL_USER: CollectorId =
    CollectorId("github_copilot.copilot_internal_user");

/// The `openrouter.key` collector id.
pub const OPENROUTER_KEY: CollectorId = CollectorId("openrouter.key");

/// The GitHub REST API origin
/// (<https://docs.github.com/en/rest/using-the-rest-api/getting-started-with-the-rest-api>),
/// which also serves `/copilot_internal/user`.
pub const GITHUB_API_BASE_URL: &str = "https://api.github.com";

/// The OpenRouter origin; its API is under `/api/v1`
/// (<https://openrouter.ai/docs/api-reference/limits>).
pub const OPENROUTER_BASE_URL: &str = "https://openrouter.ai";

/// The fixed, non-secret headers of `GET /copilot_internal/user`. The GitHub
/// REST API requires a `User-Agent` and asks that it name the application
/// (<https://docs.github.com/en/rest/using-the-rest-api/getting-started-with-the-rest-api#user-agent>),
/// so the collector names Agent Harbor rather than impersonating an editor.
/// The community `copilot-api` also sends VS Code's editor headers
/// (`editor-version`, `editor-plugin-version`, a `GitHubCopilotChat/…`
/// agent) and `x-github-api-version: 2025-04-01`
/// (<https://github.com/ericc-ch/copilot-api/blob/master/src/lib/api-config.ts>);
/// whether the endpoint requires any of them is unconfirmed, and AL14's live
/// step settles it. The bearer is the [`AccountRef`]'s: GitHub accepts a
/// token as `Authorization: Bearer` or `token`
/// (<https://docs.github.com/en/rest/authentication/authenticating-to-the-rest-api>).
pub const GITHUB_COPILOT_USER_CLIENT_HEADERS: &[(&str, &str)] = &[
    ("accept", "application/json"),
    ("user-agent", "agent-harbor-account-limits"),
];

/// The fixed, non-secret headers of `GET /api/v1/key`. Cline sends the
/// bearer alone (`getOpenRouterKeyInfo` in
/// `third-party/cline/apps/vscode/webview-ui/src/components/ui/hooks/useOpenRouterKeyInfo.ts`);
/// `accept` names the only body the parser reads. OpenRouter's optional
/// app-attribution headers are not sent.
pub const OPENROUTER_KEY_CLIENT_HEADERS: &[(&str, &str)] = &[("accept", "application/json")];

/// The Anthropic API origin.
pub const ANTHROPIC_API_BASE_URL: &str = "https://api.anthropic.com";

/// The ChatGPT origin Codex's backend client calls by default (its base URL
/// `https://chatgpt.com/backend-api`; `Client::with_http` in
/// `third-party/codex/codex-rs/backend-client/src/client.rs`).
/// [`UsageEndpoint::ChatgptWhamUsage`]'s path carries the `/backend-api`
/// prefix.
pub const CHATGPT_BASE_URL: &str = "https://chatgpt.com";

/// The Code Assist origin Gemini CLI calls (`CODE_ASSIST_ENDPOINT` in
/// `third-party/gemini-cli/packages/core/src/code_assist/server.ts`); the
/// RPC paths carry its `v1internal` version (`CODE_ASSIST_API_VERSION`).
pub const CODE_ASSIST_BASE_URL: &str = "https://cloudcode-pa.googleapis.com";

/// The `loadCodeAssist` RPC path (`getMethodUrl('loadCodeAssist')` in
/// Gemini CLI's `server.ts`: `<endpoint>/<version>:<method>`).
pub const CODE_ASSIST_LOAD_PATH: &str = "/v1internal:loadCodeAssist";

/// The beta feature Claude Code's OAuth requests carry: the client's
/// `oauth-2025-04-20` constant (Claude Code 2.1.300, defined beside its OAuth
/// scope constants). `llm_api_proxy::subscription_mode::ANTHROPIC_OAUTH_BETA_FEATURE`
/// is the same value for inference requests.
pub const ANTHROPIC_OAUTH_BETA: &str = "oauth-2025-04-20";

/// The OAuth scope Claude Code requires before it calls `GET /api/oauth/usage`
/// (Claude Code 2.1.300: `fetchUtilization` returns without a request unless
/// the credential's scopes include it; module docs).
pub const ANTHROPIC_USAGE_SCOPE: &str = "user:profile";

/// The fixed, non-secret headers of `GET /api/oauth/usage`, as Claude Code
/// 2.1.300 sends them: its `fetchUtilization` issues the GET with
/// `Content-Type: application/json` through its OAuth client, which adds the
/// bearer (here: [`AccountRef::headers`]) and the OAuth beta. `accept` names
/// the only body the parser reads.
pub const ANTHROPIC_OAUTH_USAGE_CLIENT_HEADERS: &[(&str, &str)] = &[
    ("anthropic-beta", ANTHROPIC_OAUTH_BETA),
    ("content-type", "application/json"),
    ("accept", "application/json"),
];

/// The account-bound header that names the ChatGPT workspace
/// (`ChatGPT-Account-Id`, which `ah_credentials::provider_headers` adds to a
/// ChatGPT login's headers). The ChatGPT collector requires it (module docs).
pub const CHATGPT_ACCOUNT_ID_HEADER: &str = "chatgpt-account-id";

/// The fixed, non-secret headers of `GET /backend-api/wham/usage`. Codex's
/// backend client sends a `User-Agent` and, from its auth provider, the
/// bearer and `ChatGPT-Account-Id` (`Client::headers` in
/// `third-party/codex/codex-rs/backend-client/src/client.rs`; the GET itself
/// is `get_rate_limit_status` in `client/rate_limit_resets.rs`). Its
/// `User-Agent` is `codex-cli` when the client is built without one (the
/// fallback in `Client::headers`); the versioned agent string of a configured
/// client (`get_codex_user_agent`, with the OS and version) is not a fixed
/// value, so the fallback is sent. `accept` names the only body the parser
/// reads.
pub const CHATGPT_WHAM_USAGE_CLIENT_HEADERS: &[(&str, &str)] =
    &[("user-agent", "codex-cli"), ("accept", "application/json")];

/// The fixed, non-secret headers of the Code Assist RPCs. Gemini CLI's
/// `requestPost` sends `Content-Type: application/json` with the JSON body
/// (`CodeAssistServer.requestPost` in
/// `third-party/gemini-cli/packages/core/src/code_assist/server.ts`); its
/// auth client adds the bearer (here: [`AccountRef::headers`]) and its own
/// versioned library headers, which are not fixed values and are not sent.
/// `accept` names the only body the parsers read.
pub const CODE_ASSIST_CLIENT_HEADERS: &[(&str, &str)] = &[
    ("content-type", "application/json"),
    ("accept", "application/json"),
];

/// The `metadata` Gemini CLI's `setupUser` sends with `loadCodeAssist`
/// (`coreClientMetadata` in `code_assist/setup.ts`), without `duetProject`,
/// which is added when a project is known.
const CODE_ASSIST_CLIENT_METADATA: &[(&str, &str)] = &[
    ("ideType", "IDE_UNSPECIFIED"),
    ("platform", "PLATFORM_UNSPECIFIED"),
    ("pluginType", "GEMINI"),
];

/// The largest usage body read (1 MiB). A real body is a few hundred bytes;
/// anything larger is not the known shape.
pub const MAX_USAGE_BODY_BYTES: usize = 1024 * 1024;

/// How long one collection call may take.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(20);

/// The longest plan tier kept ([`plan_tier_name`]).
pub const MAX_PLAN_TIER_CHARS: usize = 32;

/// The longest Google Cloud project id used in a request. Project ids are
/// at most 30 characters (<https://cloud.google.com/resource-manager/docs/creating-managing-projects>);
/// the bound leaves room for a format change without accepting arbitrary
/// text.
pub const MAX_PROJECT_ID_CHARS: usize = 128;

/// `value` as a base URL when it is an `http`/`https` URL to a loopback host
/// (`localhost`, `127.0.0.0/8`, `::1`), without a trailing slash; otherwise
/// `None`. Used for the test-only base-URL overrides.
pub fn loopback_base_url_override(value: &str) -> Option<String> {
    let url = reqwest::Url::parse(value.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let loopback = match url.host()? {
        url::Host::Domain(domain) => domain.eq_ignore_ascii_case("localhost"),
        url::Host::Ipv4(address) => address.is_loopback(),
        url::Host::Ipv6(address) => address.is_loopback(),
    };
    loopback.then(|| value.trim().trim_end_matches('/').to_string())
}

/// `raw` as a plan tier when it is a short lowercase identifier (`pro`,
/// `plus`, `standard-tier`, `g1-pro-tier`, …): at most
/// [`MAX_PLAN_TIER_CHARS`] of `a-z`, `0-9`, `_` and `-`, after trimming.
/// Anything else is not stored, so a member that unexpectedly holds other
/// text never reaches the store.
pub fn plan_tier_name(raw: &str) -> Option<String> {
    let plan = raw.trim();
    let plausible = !plan.is_empty()
        && plan.chars().count() <= MAX_PLAN_TIER_CHARS
        && plan
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    plausible.then(|| plan.to_string())
}

/// The base URL a daemon's collector calls: `default`, or, in a build with
/// the `test-support` feature only, the loopback URL in the environment
/// variable `env`. A shipped daemon reads no override: a collector sends an
/// account's access token, and an environment variable that redirected it,
/// even to a loopback port another local user could bind, would be a way to
/// take that token.
///
/// A `test-support` build with no (or no valid) override calls
/// [`TEST_SUPPORT_UNREACHABLE_BASE_URL`] instead of the provider: since the
/// staleness trigger (milestone AL25) refreshes a stale account with no
/// flag, a test daemon whose registry holds an invented credential would
/// otherwise send it to the real provider, and no test may reach one.
///
/// In any build, with [`LOOPBACK_ONLY_ENV`] set, a base URL that is not a
/// loopback URL is replaced by [`TEST_SUPPORT_UNREACHABLE_BASE_URL`]: the
/// guard that does not depend on how the binary was compiled.
pub(crate) fn daemon_base_url(env: &str, default: &str) -> String {
    #[cfg(feature = "test-support")]
    let chosen = {
        let _ = default;
        std::env::var(env)
            .ok()
            .as_deref()
            .and_then(loopback_base_url_override)
            .unwrap_or_else(|| TEST_SUPPORT_UNREACHABLE_BASE_URL.to_string())
    };
    #[cfg(not(feature = "test-support"))]
    let chosen = {
        let _ = env;
        default.to_string()
    };
    if loopback_only() && loopback_base_url_override(&chosen).is_none() {
        return TEST_SUPPORT_UNREACHABLE_BASE_URL.to_string();
    }
    chosen
}

/// Where a `test-support` build's collectors call when no loopback override
/// names a fixture ([`daemon_base_url`]): the loopback discard port (RFC 863,
/// <https://www.rfc-editor.org/rfc/rfc863>), where nothing listens on a test
/// host, so every call fails to connect.
pub const TEST_SUPPORT_UNREACHABLE_BASE_URL: &str = "http://127.0.0.1:9";

/// The HTTP side every collector here shares: a client that follows no
/// redirect and times out after [`CALL_TIMEOUT`], and the base URL.
#[derive(Debug, Clone)]
struct CollectorHttp {
    client: reqwest::Client,
    base_url: String,
}

/// A successful answer: the body and the provider's throttling hint.
struct Answer {
    body: Vec<u8>,
    retry_after: Option<Duration>,
}

impl CollectorHttp {
    fn new(base_url: &str) -> Self {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(CALL_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    /// The base URL's host: the scheduler's per-host cap key.
    fn host(&self) -> String {
        reqwest::Url::parse(&self.base_url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .unwrap_or_else(|| self.base_url.clone())
    }

    /// A request to `path` carrying the endpoint's fixed `client_headers`
    /// and the account's own headers, nothing else.
    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        client_headers: &[(&str, &str)],
        account: &AccountRef,
    ) -> reqwest::RequestBuilder {
        let mut request = self.client.request(method, self.url(path));
        for (name, value) in client_headers.iter().copied().chain(account.headers.iter()) {
            // A collector is a passive reader: it never opts an account in to
            // a provider feature by reading it (MAS-INV22; milestone AL27),
            // whatever a credential's headers carry.
            if is_reserve_opt_in(name) {
                continue;
            }
            request = request.header(name, value);
        }
        request
    }
}

/// Codex's Luna Reserve opt-in, which no collector sends: defined beside the
/// collection-mode allow-lists, which strip it too
/// ([`crate::screens::CODEX_LUNA_RESERVE_HEADER`]).
pub use crate::screens::CODEX_LUNA_RESERVE_HEADER;

/// Whether `name` is a passive reader's forbidden opt-in, in any case
/// ([`crate::screens::is_passive_read_opt_in`]).
fn is_reserve_opt_in(name: &str) -> bool {
    crate::screens::is_passive_read_opt_in(name)
}

/// Send `request` and map its status (module docs) and body size. `surface`
/// names the collector in a [`CollectError::Drift`].
async fn send(
    request: reqwest::RequestBuilder,
    surface: &'static str,
    now_ms: i64,
) -> Result<Answer, CollectError> {
    // A redirect or an oversized body is no usage body at all: no known
    // variant matches it, and its class says which (milestone AL22).
    let drift = |class| CollectError::drift(surface, DriftDetail::of_class(class));
    let response = request.send().await.map_err(|error| {
        CollectError::transport(if error.is_timeout() {
            "timeout"
        } else {
            "connect"
        })
    })?;
    let status = response.status();
    let retry_after = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| parse_retry_after(value, now_ms));
    match status.as_u16() {
        200..=299 => {}
        401 => {
            return Err(CollectError::Invalid {
                status: Some(HttpStatusClass::Unauthorized),
            });
        }
        // A 403 refuses this endpoint, not the credential: a Claude login
        // without `user:profile`, a Code Assist project the account may not
        // read, a ChatGPT workspace that does not expose usage. The
        // credential may still serve inference, and marking it invalid
        // would stop its account and report it signed out.
        403 => return Err(CollectError::NoUsageScope),
        429 => return Err(CollectError::Throttled { retry_after }),
        503 if retry_after.is_some() => return Err(CollectError::Throttled { retry_after }),
        500..=599 => {
            return Err(CollectError::Transport {
                code: "status_5xx",
                status: Some(HttpStatusClass::ServerError),
            });
        }
        300..=399 => return Err(drift(ErrorClass::UnexpectedRedirect)),
        other => {
            return Err(CollectError::Transport {
                code: "status_other",
                status: Some(HttpStatusClass::of(other)),
            });
        }
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_USAGE_BODY_BYTES as u64)
    {
        return Err(drift(ErrorClass::BodyTooLarge));
    }
    // A timeout while the body streams is a timeout, like one before the
    // headers.
    let body = response.bytes().await.map_err(|error| {
        CollectError::transport(if error.is_timeout() {
            "timeout"
        } else {
            "body"
        })
    })?;
    if body.len() > MAX_USAGE_BODY_BYTES {
        return Err(drift(ErrorClass::BodyTooLarge));
    }
    Ok(Answer {
        body: body.to_vec(),
        retry_after,
    })
}

/// A body that no known variant read, as the collector's drift (the
/// surface, the variant and the field class; never the body).
fn body_drift(error: &UsageBodyError) -> CollectError {
    CollectError::drift(error.surface(), error.detail())
}

/// `windows` as `provider_api` observations of `account` by this device.
fn observations(
    windows: Vec<BodyWindow>,
    account: &AccountRef,
    ctx: &CollectContext,
) -> Vec<WindowObservation> {
    let observed = account.observed_account();
    windows
        .into_iter()
        .map(|window| {
            window.into_observation(
                &observed,
                &ctx.device_id,
                ctx.now_ms,
                LimitSource::ProviderApi,
            )
        })
        .collect()
}

/// The credential facts a collection states: the plan tier, with this
/// device's view of the credential the call succeeded with. The scheduler
/// takes the plan tier from them and keeps every other fact it already holds
/// for the account (`record_collected` in `ah-rest-server`'s scheduler).
fn plan_facts(account: &AccountRef, ctx: &CollectContext, plan_tier: String) -> CredentialFacts {
    CredentialFacts {
        account_id: account.account_id.clone(),
        device_id: ctx.device_id.clone(),
        // The provider accepted the credential.
        signed_in: SignedInState::SignedIn,
        credential_kind: account.credential_kind,
        access_expires_at_ms: account.access_expires_at_ms,
        refresh_expires_at_ms: None,
        issued_token_expires_at_ms: None,
        session_expires_at_ms: None,
        plan_tier: Some(plan_tier),
        last_verified_at_ms: None,
        last_verify_result: None,
        refresh_urgency: None,
        factors: Vec::new(),
        observed_at_ms: ctx.now_ms,
        source: LimitSource::ProviderApi,
        observation_id: ObservationId::generate(ctx.now_ms),
    }
}

/// The later of two throttling hints.
fn later(a: Option<Duration>, b: Option<Duration>) -> Option<Duration> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

// ---------------------------------------------------------------------------
// anthropic.oauth_usage
// ---------------------------------------------------------------------------

/// `GET /api/oauth/usage` with the account's OAuth access token (the call
/// Claude Code's `/usage` makes), parsed by
/// [`crate::bodies::parse_anthropic_oauth_usage`].
#[derive(Debug, Clone)]
pub struct AnthropicOauthUsageCollector {
    http: CollectorHttp,
}

impl AnthropicOauthUsageCollector {
    /// The collector against `api.anthropic.com`.
    pub fn new() -> Self {
        Self::with_base_url(ANTHROPIC_API_BASE_URL)
    }

    /// The collector against `base_url` (a test fixture).
    pub fn with_base_url(base_url: &str) -> Self {
        Self {
            http: CollectorHttp::new(base_url),
        }
    }

    /// The collector the daemon runs: against `api.anthropic.com`. Only a
    /// build with the `test-support` feature (the `ah` binary the `ah-cli`
    /// tests spawn) honours [`ANTHROPIC_BASE_URL_OVERRIDE_ENV`], and only for
    /// a loopback URL ([`daemon_base_url`]).
    pub fn for_daemon() -> Self {
        Self::with_base_url(&daemon_base_url(
            ANTHROPIC_BASE_URL_OVERRIDE_ENV,
            ANTHROPIC_API_BASE_URL,
        ))
    }
}

impl Default for AnthropicOauthUsageCollector {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AccountLimitCollector for AnthropicOauthUsageCollector {
    fn id(&self) -> CollectorId {
        ANTHROPIC_OAUTH_USAGE
    }

    fn rank(&self) -> CollectorRank {
        CollectorRank::ProviderApi
    }

    fn supports(&self, account: &AccountRef) -> bool {
        account.limit_provider == LimitProvider::Anthropic
            && account.credential_kind == Some(CredentialKindFact::RotatingToken)
            && account.headers.get("authorization").is_some()
            // Claude Code calls the endpoint only with `user:profile`
            // (module docs); a login known to lack it is not called.
            && !account.lacks_oauth_scope(ANTHROPIC_USAGE_SCOPE)
    }

    fn host(&self, _account: &AccountRef) -> String {
        self.http.host()
    }

    fn expected_windows(&self, _account: &AccountRef) -> Vec<(WindowKind, String)> {
        vec![
            (WindowKind::Rolling5h, String::new()),
            (WindowKind::Weekly, String::new()),
        ]
    }

    async fn collect(
        &self,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        if !self.supports(account) {
            return Err(CollectError::Unsupported);
        }
        if account.access_expired(ctx.now_ms) {
            return Err(CollectError::CredentialExpiredAwaitingAgentRefresh);
        }
        let endpoint = UsageEndpoint::AnthropicOauthUsage;
        let request = self.http.request(
            reqwest::Method::GET,
            endpoint.path(),
            ANTHROPIC_OAUTH_USAGE_CLIENT_HEADERS,
            account,
        );
        let answer = send(request, endpoint.surface(), ctx.now_ms).await?;
        let (variant, windows) =
            endpoint.read(&answer.body, ctx.now_ms).map_err(|error| body_drift(&error))?;
        Ok(CollectedLimits {
            windows: observations(windows, account, ctx),
            // The body names no plan, and the collector invents none.
            facts: None,
            retry_after: answer.retry_after,
            variant: Some(variant),
            member_drifts: Vec::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// openai_chatgpt.wham_usage
// ---------------------------------------------------------------------------

/// `GET /backend-api/wham/usage` with the account's ChatGPT access token and
/// `ChatGPT-Account-Id` (the call Codex's `/status` and its usage poll make),
/// parsed by [`crate::bodies::parse_chatgpt_wham_usage`]; `plan_type` is the
/// plan tier.
#[derive(Debug, Clone)]
pub struct ChatgptWhamUsageCollector {
    http: CollectorHttp,
}

impl ChatgptWhamUsageCollector {
    /// The collector against `chatgpt.com`.
    pub fn new() -> Self {
        Self::with_base_url(CHATGPT_BASE_URL)
    }

    /// The collector against `base_url` (a test fixture).
    pub fn with_base_url(base_url: &str) -> Self {
        Self {
            http: CollectorHttp::new(base_url),
        }
    }

    /// The collector the daemon runs: against `chatgpt.com`. Only a
    /// `test-support` build honours [`CHATGPT_BASE_URL_OVERRIDE_ENV`], and
    /// only for a loopback URL ([`daemon_base_url`]).
    pub fn for_daemon() -> Self {
        Self::with_base_url(&daemon_base_url(
            CHATGPT_BASE_URL_OVERRIDE_ENV,
            CHATGPT_BASE_URL,
        ))
    }
}

impl Default for ChatgptWhamUsageCollector {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AccountLimitCollector for ChatgptWhamUsageCollector {
    fn id(&self) -> CollectorId {
        OPENAI_CHATGPT_WHAM_USAGE
    }

    fn rank(&self) -> CollectorRank {
        CollectorRank::ProviderApi
    }

    fn supports(&self, account: &AccountRef) -> bool {
        account.limit_provider == LimitProvider::OpenAiChatgpt
            && account.headers.get("authorization").is_some()
            // The workspace whose limits are read (module docs).
            && account.headers.get(CHATGPT_ACCOUNT_ID_HEADER).is_some()
    }

    fn host(&self, _account: &AccountRef) -> String {
        self.http.host()
    }

    /// The default limit's windows, which the proxy also records from
    /// Codex's `x-codex-primary-*`/`x-codex-secondary-*` headers (rank 1).
    fn expected_windows(&self, _account: &AccountRef) -> Vec<(WindowKind, String)> {
        vec![
            (WindowKind::Rolling5h, String::new()),
            (WindowKind::Weekly, String::new()),
        ]
    }

    async fn collect(
        &self,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        if !self.supports(account) {
            return Err(CollectError::Unsupported);
        }
        if account.access_expired(ctx.now_ms) {
            return Err(CollectError::CredentialExpiredAwaitingAgentRefresh);
        }
        let endpoint = UsageEndpoint::ChatgptWhamUsage;
        let request = self.http.request(
            reqwest::Method::GET,
            endpoint.path(),
            CHATGPT_WHAM_USAGE_CLIENT_HEADERS,
            account,
        );
        let answer = send(request, endpoint.surface(), ctx.now_ms).await?;
        // The banked-reset count (AL27) rides this same answer: no other call
        // is made for it. A reshaped `rate_limit_reset_credits` drifts alone
        // (bodies module docs, "Optional members"): the limits are still
        // recorded, and the drift is logged by identifiers only.
        let reading = read_usage_reading(endpoint, &answer.body, ctx.now_ms)
            .map_err(|error| body_drift(&error))?;
        let plan =
            parse_chatgpt_wham_plan_type(&answer.body).and_then(|plan| plan_tier_name(&plan));
        Ok(CollectedLimits {
            windows: observations(reading.windows, account, ctx),
            facts: plan.map(|plan| plan_facts(account, ctx, plan)),
            retry_after: answer.retry_after,
            variant: Some(reading.variant),
            member_drifts: reading.field_drifts.iter().map(body_drift).collect(),
        })
    }
}

// ---------------------------------------------------------------------------
// google_code_assist.retrieve_user_quota
// ---------------------------------------------------------------------------

/// A `loadCodeAssist` body's setup, or `None` when it drifted (the unit
/// tests' view of [`read_load_code_assist`]).
#[cfg(test)]
fn parse_load_code_assist(body: &[u8]) -> Option<crate::bodies::CodeAssistSetup> {
    read_load_code_assist(body).ok().map(|(_, setup)| setup)
}

/// A project id fit to send: trimmed, non-empty, at most
/// [`MAX_PROJECT_ID_CHARS`] printable ASCII characters with no whitespace.
fn usable_project(project: &str) -> Option<&str> {
    let project = project.trim();
    let usable = !project.is_empty()
        && project.len() <= MAX_PROJECT_ID_CHARS
        && project.bytes().all(|byte| byte.is_ascii_graphic());
    usable.then_some(project)
}

/// The `loadCodeAssist` request Gemini CLI's `setupUser` sends: the
/// configured project, when there is one, as `cloudaicompanionProject` and
/// `metadata.duetProject`, beside the fixed client metadata. Without a
/// project both members are absent (`JSON.stringify` drops `undefined`).
fn load_code_assist_request(project: Option<&str>) -> Value {
    let mut metadata: Map<String, Value> = CODE_ASSIST_CLIENT_METADATA
        .iter()
        .map(|(name, value)| ((*name).to_string(), Value::String((*value).to_string())))
        .collect();
    let mut request = Map::new();
    if let Some(project) = project {
        metadata.insert("duetProject".into(), Value::String(project.to_string()));
        request.insert(
            "cloudaicompanionProject".into(),
            Value::String(project.to_string()),
        );
    }
    request.insert("metadata".into(), Value::Object(metadata));
    Value::Object(request)
}

/// `POST /v1internal:loadCodeAssist`, then `POST
/// /v1internal:retrieveUserQuota` with `{project}`, with the account's
/// Google OAuth access token (the calls Gemini CLI makes at start and when
/// its quota is stale), parsed by
/// [`crate::bodies::parse_gemini_retrieve_user_quota`]; the tier is the plan
/// tier.
#[derive(Debug, Clone)]
pub struct GoogleCodeAssistQuotaCollector {
    http: CollectorHttp,
}

impl GoogleCodeAssistQuotaCollector {
    /// The collector against `cloudcode-pa.googleapis.com`.
    pub fn new() -> Self {
        Self::with_base_url(CODE_ASSIST_BASE_URL)
    }

    /// The collector against `base_url` (a test fixture).
    pub fn with_base_url(base_url: &str) -> Self {
        Self {
            http: CollectorHttp::new(base_url),
        }
    }

    /// The collector the daemon runs: against `cloudcode-pa.googleapis.com`.
    /// Only a `test-support` build honours
    /// [`CODE_ASSIST_BASE_URL_OVERRIDE_ENV`], and only for a loopback URL
    /// ([`daemon_base_url`]).
    pub fn for_daemon() -> Self {
        Self::with_base_url(&daemon_base_url(
            CODE_ASSIST_BASE_URL_OVERRIDE_ENV,
            CODE_ASSIST_BASE_URL,
        ))
    }

    /// One Code Assist RPC with a JSON body.
    async fn rpc(
        &self,
        path: &str,
        body: &Value,
        account: &AccountRef,
        now_ms: i64,
    ) -> Result<Answer, CollectError> {
        let request = self
            .http
            .request(
                reqwest::Method::POST,
                path,
                CODE_ASSIST_CLIENT_HEADERS,
                account,
            )
            .body(body.to_string());
        send(
            request,
            GOOGLE_CODE_ASSIST_RETRIEVE_USER_QUOTA.as_str(),
            now_ms,
        )
        .await
    }
}

impl Default for GoogleCodeAssistQuotaCollector {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AccountLimitCollector for GoogleCodeAssistQuotaCollector {
    fn id(&self) -> CollectorId {
        GOOGLE_CODE_ASSIST_RETRIEVE_USER_QUOTA
    }

    fn rank(&self) -> CollectorRank {
        CollectorRank::ProviderApi
    }

    fn supports(&self, account: &AccountRef) -> bool {
        account.limit_provider == LimitProvider::GoogleCodeAssist
            // Gemini CLI's login; Antigravity's quota RPC is unconfirmed.
            && account.agent == AgentSoftware::Gemini
            && account.headers.get("authorization").is_some()
    }

    fn host(&self, _account: &AccountRef) -> String {
        self.http.host()
    }

    /// `loadCodeAssist`, then `retrieveUserQuota`, both to the Code Assist
    /// host: two of its per-host-cap slots.
    fn calls_per_collection(&self, _account: &AccountRef) -> usize {
        2
    }

    // No rank-1 source reports these buckets (spec § Provider sources), so
    // `expected_windows` stays empty and the call is never skipped.

    async fn collect(
        &self,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        if !self.supports(account) {
            return Err(CollectError::Unsupported);
        }
        if account.access_expired(ctx.now_ms) {
            return Err(CollectError::CredentialExpiredAwaitingAgentRefresh);
        }
        let endpoint = UsageEndpoint::GeminiRetrieveUserQuota;
        let configured = account.google_cloud_project.as_deref().and_then(usable_project);

        let setup = self
            .rpc(
                CODE_ASSIST_LOAD_PATH,
                &load_code_assist_request(configured),
                account,
                ctx.now_ms,
            )
            .await?;
        let (_, parsed) = read_load_code_assist(&setup.body).map_err(|error| body_drift(&error))?;
        // Not onboarded: Gemini CLI would onboard the account (a write) on
        // its next start; a collector never does.
        if !parsed.onboarded {
            return Err(CollectError::Unsupported);
        }
        // The service's project, else the configured one (`setupUser`); with
        // neither, Gemini CLI refuses to start (`ProjectIdRequiredError`).
        let project = parsed
            .project
            .as_deref()
            .and_then(usable_project)
            .or(configured)
            .ok_or(CollectError::Unsupported)?;

        let quota = self
            .rpc(
                endpoint.path(),
                &json!({ "project": project }),
                account,
                ctx.now_ms,
            )
            .await?;
        let (variant, windows) =
            endpoint.read(&quota.body, ctx.now_ms).map_err(|error| body_drift(&error))?;
        let plan = parsed.tier.as_deref().and_then(plan_tier_name);
        Ok(CollectedLimits {
            windows: observations(windows, account, ctx),
            facts: plan.map(|plan| plan_facts(account, ctx, plan)),
            retry_after: later(setup.retry_after, quota.retry_after),
            variant: Some(variant),
            member_drifts: Vec::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// github_copilot.copilot_internal_user
// ---------------------------------------------------------------------------

/// `GET /copilot_internal/user` with the account's stored GitHub token (the
/// call the community `copilot-api` makes for its usage view; the endpoint is
/// internal and its shape unconfirmed on the wire, module docs), parsed by
/// [`crate::bodies::parse_copilot_internal_user`]; `copilot_plan` is the plan
/// tier.
///
/// The GitHub token is presented as it is stored. The collector never
/// exchanges it for a short-lived Copilot token (`GET
/// /copilot_internal/v2/token`, the exchange Copilot clients make before
/// inference): `/copilot_internal/user` takes the GitHub token itself, and an
/// exchange would mint a credential, which a collector never does.
#[derive(Debug, Clone)]
pub struct GithubCopilotUserCollector {
    http: CollectorHttp,
}

impl GithubCopilotUserCollector {
    /// The collector against `api.github.com`.
    pub fn new() -> Self {
        Self::with_base_url(GITHUB_API_BASE_URL)
    }

    /// The collector against `base_url` (a test fixture).
    pub fn with_base_url(base_url: &str) -> Self {
        Self {
            http: CollectorHttp::new(base_url),
        }
    }

    /// The collector the daemon runs: against `api.github.com`. Only a
    /// `test-support` build honours [`GITHUB_BASE_URL_OVERRIDE_ENV`], and
    /// only for a loopback URL ([`daemon_base_url`]).
    pub fn for_daemon() -> Self {
        Self::with_base_url(&daemon_base_url(
            GITHUB_BASE_URL_OVERRIDE_ENV,
            GITHUB_API_BASE_URL,
        ))
    }
}

impl Default for GithubCopilotUserCollector {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AccountLimitCollector for GithubCopilotUserCollector {
    fn id(&self) -> CollectorId {
        GITHUB_COPILOT_COPILOT_INTERNAL_USER
    }

    fn rank(&self) -> CollectorRank {
        CollectorRank::ProviderApi
    }

    /// A Copilot account (the Copilot CLI's login or token, or an OpenCode
    /// GitHub Copilot login: limit provider `github-copilot`) whose stored
    /// credential presents a bearer.
    fn supports(&self, account: &AccountRef) -> bool {
        account.limit_provider == LimitProvider::GithubCopilot
            && account.headers.get("authorization").is_some()
    }

    fn host(&self, _account: &AccountRef) -> String {
        self.http.host()
    }

    // No rank-1 source reports Copilot's quotas (spec § Provider sources),
    // so `expected_windows` stays empty and the call is never skipped.

    async fn collect(
        &self,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        if !self.supports(account) {
            return Err(CollectError::Unsupported);
        }
        if account.access_expired(ctx.now_ms) {
            return Err(CollectError::CredentialExpiredAwaitingAgentRefresh);
        }
        let endpoint = UsageEndpoint::CopilotInternalUser;
        let request = self.http.request(
            reqwest::Method::GET,
            endpoint.path(),
            GITHUB_COPILOT_USER_CLIENT_HEADERS,
            account,
        );
        let answer = send(request, endpoint.surface(), ctx.now_ms).await?;
        let (variant, windows) =
            endpoint.read(&answer.body, ctx.now_ms).map_err(|error| body_drift(&error))?;
        let plan = parse_copilot_plan(&answer.body).and_then(|plan| plan_tier_name(&plan));
        Ok(CollectedLimits {
            windows: observations(windows, account, ctx),
            facts: plan.map(|plan| plan_facts(account, ctx, plan)),
            retry_after: answer.retry_after,
            variant: Some(variant),
            member_drifts: Vec::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// openrouter.key
// ---------------------------------------------------------------------------

/// `GET /api/v1/key` with the account's OpenRouter API key (the documented
/// call that reports a key's limit and usage,
/// <https://openrouter.ai/docs/api-reference/limits>; Cline makes it with the
/// same bearer), parsed by [`crate::bodies::parse_openrouter_key`]. A static
/// key is used as it is; there is nothing to refresh.
#[derive(Debug, Clone)]
pub struct OpenRouterKeyCollector {
    http: CollectorHttp,
}

impl OpenRouterKeyCollector {
    /// The collector against `openrouter.ai`.
    pub fn new() -> Self {
        Self::with_base_url(OPENROUTER_BASE_URL)
    }

    /// The collector against `base_url` (a test fixture).
    pub fn with_base_url(base_url: &str) -> Self {
        Self {
            http: CollectorHttp::new(base_url),
        }
    }

    /// The collector the daemon runs: against `openrouter.ai`. Only a
    /// `test-support` build honours [`OPENROUTER_BASE_URL_OVERRIDE_ENV`], and
    /// only for a loopback URL ([`daemon_base_url`]).
    pub fn for_daemon() -> Self {
        Self::with_base_url(&daemon_base_url(
            OPENROUTER_BASE_URL_OVERRIDE_ENV,
            OPENROUTER_BASE_URL,
        ))
    }
}

impl Default for OpenRouterKeyCollector {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AccountLimitCollector for OpenRouterKeyCollector {
    fn id(&self) -> CollectorId {
        OPENROUTER_KEY
    }

    fn rank(&self) -> CollectorRank {
        CollectorRank::ProviderApi
    }

    /// An account whose stored credential is an OpenRouter key (limit
    /// provider `openrouter`: OpenCode or Goose with an OpenRouter key)
    /// presented as a bearer.
    fn supports(&self, account: &AccountRef) -> bool {
        account.limit_provider == LimitProvider::OpenRouter
            && account.headers.get("authorization").is_some()
    }

    fn host(&self, _account: &AccountRef) -> String {
        self.http.host()
    }

    // OpenRouter sends no limit headers the proxy records (spec § Provider
    // sources), so `expected_windows` stays empty.

    async fn collect(
        &self,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        if !self.supports(account) {
            return Err(CollectError::Unsupported);
        }
        if account.access_expired(ctx.now_ms) {
            return Err(CollectError::CredentialExpiredAwaitingAgentRefresh);
        }
        let endpoint = UsageEndpoint::OpenRouterKey;
        let request = self.http.request(
            reqwest::Method::GET,
            endpoint.path(),
            OPENROUTER_KEY_CLIENT_HEADERS,
            account,
        );
        let answer = send(request, endpoint.surface(), ctx.now_ms).await?;
        let (variant, windows) =
            endpoint.read(&answer.body, ctx.now_ms).map_err(|error| body_drift(&error))?;
        Ok(CollectedLimits {
            windows: observations(windows, account, ctx),
            // `is_free_tier` says whether credits were ever bought, not a
            // plan; no plan is invented from it.
            facts: None,
            retry_after: answer.retry_after,
            variant: Some(variant),
            member_drifts: Vec::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// deepseek.balance, moonshot.balance and zai.quota_limit (milestone AL20)
// ---------------------------------------------------------------------------

/// What one static-key `GET` collection read: the recognised variant, the
/// windows and the body (for a plan the body names), with the provider's
/// throttling hint.
struct KeyedGet {
    variant: &'static str,
    windows: Vec<BodyWindow>,
    body: Vec<u8>,
    retry_after: Option<Duration>,
}

/// The collection the three AL20 collectors share: refuse an account of
/// another provider or without a bearer (`Unsupported`, no request), make no
/// request with an expired credential, then `GET endpoint` with
/// `client_headers` and the account's own headers, and read the body
/// through the endpoint's variants. A static key has nothing to refresh, so
/// nothing here could mint or refresh a credential.
async fn keyed_get(
    http: &CollectorHttp,
    endpoint: UsageEndpoint,
    client_headers: &[(&str, &str)],
    account: &AccountRef,
    ctx: &CollectContext,
) -> Result<KeyedGet, CollectError> {
    if !serves_bearer_of(endpoint.limit_provider(), account) {
        return Err(CollectError::Unsupported);
    }
    if account.access_expired(ctx.now_ms) {
        return Err(CollectError::CredentialExpiredAwaitingAgentRefresh);
    }
    let request = http.request(
        reqwest::Method::GET,
        endpoint.path(),
        client_headers,
        account,
    );
    let answer = send(request, endpoint.surface(), ctx.now_ms).await?;
    let (variant, windows) =
        endpoint.read(&answer.body, ctx.now_ms).map_err(|error| body_drift(&error))?;
    Ok(KeyedGet {
        variant,
        windows,
        body: answer.body,
        retry_after: answer.retry_after,
    })
}

/// Whether `account` is of `provider` and presents a bearer.
fn serves_bearer_of(provider: LimitProvider, account: &AccountRef) -> bool {
    account.limit_provider == provider && account.headers.get("authorization").is_some()
}

/// The `deepseek.balance` collector id.
pub const DEEPSEEK_BALANCE: CollectorId = CollectorId("deepseek.balance");

/// The `moonshot.balance` collector id.
pub const MOONSHOT_BALANCE: CollectorId = CollectorId("moonshot.balance");

/// The `zai.quota_limit` collector id.
pub const ZAI_QUOTA_LIMIT: CollectorId = CollectorId("zai.quota_limit");

/// The `minimax.remains` collector id (milestone AL29).
pub const MINIMAX_REMAINS: CollectorId = CollectorId("minimax.remains");

/// The DeepSeek API origin (<https://api-docs.deepseek.com/>: base URL
/// `https://api.deepseek.com`, which also serves `/user/balance`).
pub const DEEPSEEK_BASE_URL: &str = "https://api.deepseek.com";

/// The Kimi platform's international API origin
/// (<https://platform.kimi.ai/docs/api/balance>).
pub const MOONSHOT_BASE_URL: &str = "https://api.moonshot.ai";

/// The Z.ai API origin (its OpenAI-compatible API is under
/// `/api/paas/v4`, the Coding Plan's under `/api/coding/paas/v4`; the quota
/// endpoint is `/api/monitor/usage/quota/limit` on the same origin,
/// unconfirmed: [`crate::bodies`]).
pub const ZAI_BASE_URL: &str = "https://api.z.ai";

/// The MiniMax international origin the community scripts call for the
/// Token Plan's remains (`www.minimax.io`; the China platform is
/// `www.minimaxi.com`, a separate account). Unconfirmed until AL29's live
/// step ([`crate::bodies`] module docs).
pub const MINIMAX_BASE_URL: &str = "https://www.minimax.io";

/// [`ANTHROPIC_BASE_URL_OVERRIDE_ENV`]'s counterpart for the DeepSeek
/// collector ([`DeepSeekBalanceCollector::for_daemon`]), with the same
/// `test-support` and loopback restrictions.
pub const DEEPSEEK_BASE_URL_OVERRIDE_ENV: &str = "AH_ACCOUNT_LIMITS_TEST_DEEPSEEK_BASE_URL";

/// [`ANTHROPIC_BASE_URL_OVERRIDE_ENV`]'s counterpart for the Kimi collector
/// ([`MoonshotBalanceCollector::for_daemon`]), with the same `test-support`
/// and loopback restrictions.
pub const MOONSHOT_BASE_URL_OVERRIDE_ENV: &str = "AH_ACCOUNT_LIMITS_TEST_MOONSHOT_BASE_URL";

/// [`ANTHROPIC_BASE_URL_OVERRIDE_ENV`]'s counterpart for the Z.ai collector
/// ([`ZaiQuotaLimitCollector::for_daemon`]), with the same `test-support`
/// and loopback restrictions.
pub const ZAI_BASE_URL_OVERRIDE_ENV: &str = "AH_ACCOUNT_LIMITS_TEST_ZAI_BASE_URL";

/// [`ANTHROPIC_BASE_URL_OVERRIDE_ENV`]'s counterpart for the MiniMax
/// collector ([`MinimaxRemainsCollector::for_daemon`]), with the same
/// `test-support` and loopback restrictions.
pub const MINIMAX_BASE_URL_OVERRIDE_ENV: &str = "AH_ACCOUNT_LIMITS_TEST_MINIMAX_BASE_URL";

/// The fixed, non-secret headers of `GET /user/balance`: DeepSeek's
/// documented request sends `Accept: application/json` and the key as
/// `Authorization: Bearer` (<https://api-docs.deepseek.com/api/get-user-balance>).
pub const DEEPSEEK_BALANCE_CLIENT_HEADERS: &[(&str, &str)] = &[("accept", "application/json")];

/// The fixed, non-secret headers of `GET /v1/users/me/balance`: the Kimi
/// platform's documented request sends the key as `Authorization: Bearer`
/// alone (<https://platform.kimi.ai/docs/api/balance>); `accept` names the
/// only body the parser reads.
pub const MOONSHOT_BALANCE_CLIENT_HEADERS: &[(&str, &str)] = &[("accept", "application/json")];

/// The fixed, non-secret headers of `GET /api/monitor/usage/quota/limit`, as
/// CodexBar sends them (`accept: application/json` and the key as
/// `authorization: Bearer`; `docs/zai.md` in
/// <https://github.com/steipete/CodexBar>). Another community plugin sends
/// the bare key as `Authorization`; the bearer form is CodexBar's, which
/// says it was checked against the live service, and is **unconfirmed**
/// here until AL20's live step.
pub const ZAI_QUOTA_LIMIT_CLIENT_HEADERS: &[(&str, &str)] = &[("accept", "application/json")];

/// The fixed, non-secret headers of `GET
/// /v1/api/openplatform/coding_plan/remains`: the community scripts send the
/// Token Plan key as `Authorization: Bearer` and JSON headers. None of them
/// sends the account's `GroupId` to this endpoint, so the collector does not
/// either; whether the endpoint needs it is unconfirmed until AL29's live
/// step.
pub const MINIMAX_REMAINS_CLIENT_HEADERS: &[(&str, &str)] = &[("accept", "application/json")];

/// `GET /user/balance` with the account's DeepSeek API key (the documented
/// balance call), parsed by [`crate::bodies::parse_deepseek_balance`]: one
/// `credits` window per currency, in that currency (`cny` or `usd`).
#[derive(Debug, Clone)]
pub struct DeepSeekBalanceCollector {
    http: CollectorHttp,
}

/// `GET /v1/users/me/balance` with the account's Kimi platform API key (the
/// documented balance call), parsed by
/// [`crate::bodies::parse_moonshot_balance`]: one `credits` window in `usd`.
#[derive(Debug, Clone)]
pub struct MoonshotBalanceCollector {
    http: CollectorHttp,
}

/// `GET /api/monitor/usage/quota/limit` with the account's Z.ai Coding Plan
/// key (the call the community CodexBar makes, and the one BigModel's usage
/// page makes on its China origin; unconfirmed on the wire), parsed by
/// [`crate::bodies::parse_zai_quota_limit`]: the plan's `rolling_5h` and
/// `weekly` windows and its MCP quota; the plan the body names is the plan
/// tier.
#[derive(Debug, Clone)]
pub struct ZaiQuotaLimitCollector {
    http: CollectorHttp,
}

/// `GET /v1/api/openplatform/coding_plan/remains` with the account's MiniMax
/// Token Plan key (the call the community scripts make; unconfirmed on the
/// wire), parsed by [`crate::bodies::parse_minimax_remains`]: one window per
/// metered model, with its total and reset but an unknown used share.
#[derive(Debug, Clone)]
pub struct MinimaxRemainsCollector {
    http: CollectorHttp,
}

/// The constructors every AL20 collector has: against the provider's
/// origin, against a fixture, and the daemon's (an override only in a
/// `test-support` build, and only for a loopback URL; [`daemon_base_url`]).
macro_rules! keyed_collector_constructors {
    ($collector:ident, $origin:expr, $override_env:expr) => {
        impl $collector {
            /// The collector against the provider's origin.
            pub fn new() -> Self {
                Self::with_base_url($origin)
            }

            /// The collector against `base_url` (a test fixture).
            pub fn with_base_url(base_url: &str) -> Self {
                Self {
                    http: CollectorHttp::new(base_url),
                }
            }

            /// The collector the daemon runs: against the provider's origin.
            /// Only a `test-support` build honours its base-URL override, and
            /// only for a loopback URL ([`daemon_base_url`]).
            pub fn for_daemon() -> Self {
                Self::with_base_url(&daemon_base_url($override_env, $origin))
            }
        }

        impl Default for $collector {
            fn default() -> Self {
                Self::new()
            }
        }
    };
}

keyed_collector_constructors!(
    DeepSeekBalanceCollector,
    DEEPSEEK_BASE_URL,
    DEEPSEEK_BASE_URL_OVERRIDE_ENV
);
keyed_collector_constructors!(
    MoonshotBalanceCollector,
    MOONSHOT_BASE_URL,
    MOONSHOT_BASE_URL_OVERRIDE_ENV
);
keyed_collector_constructors!(
    ZaiQuotaLimitCollector,
    ZAI_BASE_URL,
    ZAI_BASE_URL_OVERRIDE_ENV
);
keyed_collector_constructors!(
    MinimaxRemainsCollector,
    MINIMAX_BASE_URL,
    MINIMAX_BASE_URL_OVERRIDE_ENV
);

#[async_trait]
impl AccountLimitCollector for DeepSeekBalanceCollector {
    fn id(&self) -> CollectorId {
        DEEPSEEK_BALANCE
    }

    fn rank(&self) -> CollectorRank {
        CollectorRank::ProviderApi
    }

    /// An account whose stored credential is a DeepSeek API key (limit
    /// provider `deepseek`: an OpenCode `deepseek` key) presented as a
    /// bearer.
    fn supports(&self, account: &AccountRef) -> bool {
        serves_bearer_of(LimitProvider::DeepSeek, account)
    }

    fn host(&self, _account: &AccountRef) -> String {
        self.http.host()
    }

    // DeepSeek sends no limit headers the proxy records, so
    // `expected_windows` stays empty.

    async fn collect(
        &self,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        let read = keyed_get(
            &self.http,
            UsageEndpoint::DeepSeekBalance,
            DEEPSEEK_BALANCE_CLIENT_HEADERS,
            account,
            ctx,
        )
        .await?;
        Ok(CollectedLimits {
            windows: observations(read.windows, account, ctx),
            // A balance names no plan.
            facts: None,
            retry_after: read.retry_after,
            variant: Some(read.variant),
            member_drifts: Vec::new(),
        })
    }
}

#[async_trait]
impl AccountLimitCollector for MoonshotBalanceCollector {
    fn id(&self) -> CollectorId {
        MOONSHOT_BALANCE
    }

    fn rank(&self) -> CollectorRank {
        CollectorRank::ProviderApi
    }

    /// An account whose stored credential is a Kimi platform API key (limit
    /// provider `moonshot`: an OpenCode `moonshotai` key) presented as a
    /// bearer.
    fn supports(&self, account: &AccountRef) -> bool {
        serves_bearer_of(LimitProvider::Moonshot, account)
    }

    fn host(&self, _account: &AccountRef) -> String {
        self.http.host()
    }

    async fn collect(
        &self,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        let read = keyed_get(
            &self.http,
            UsageEndpoint::MoonshotBalance,
            MOONSHOT_BALANCE_CLIENT_HEADERS,
            account,
            ctx,
        )
        .await?;
        Ok(CollectedLimits {
            windows: observations(read.windows, account, ctx),
            facts: None,
            retry_after: read.retry_after,
            variant: Some(read.variant),
            member_drifts: Vec::new(),
        })
    }
}

#[async_trait]
impl AccountLimitCollector for MinimaxRemainsCollector {
    fn id(&self) -> CollectorId {
        MINIMAX_REMAINS
    }

    fn rank(&self) -> CollectorRank {
        CollectorRank::ProviderApi
    }

    /// An account whose stored credential is a MiniMax Token Plan key (limit
    /// provider `minimax`: an OpenCode `minimax` key) presented as a bearer.
    fn supports(&self, account: &AccountRef) -> bool {
        serves_bearer_of(LimitProvider::Minimax, account)
    }

    fn host(&self, _account: &AccountRef) -> String {
        self.http.host()
    }

    async fn collect(
        &self,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        let read = keyed_get(
            &self.http,
            UsageEndpoint::MinimaxRemains,
            MINIMAX_REMAINS_CLIENT_HEADERS,
            account,
            ctx,
        )
        .await?;
        Ok(CollectedLimits {
            windows: observations(read.windows, account, ctx),
            facts: None,
            retry_after: read.retry_after,
            variant: Some(read.variant),
            member_drifts: Vec::new(),
        })
    }
}

#[async_trait]
impl AccountLimitCollector for ZaiQuotaLimitCollector {
    fn id(&self) -> CollectorId {
        ZAI_QUOTA_LIMIT
    }

    fn rank(&self) -> CollectorRank {
        CollectorRank::ProviderApi
    }

    /// An account whose stored credential is a Z.ai key (limit provider
    /// `zai`: an OpenCode `zai-coding-plan` or `zai` key) presented as a
    /// bearer.
    fn supports(&self, account: &AccountRef) -> bool {
        serves_bearer_of(LimitProvider::Zai, account)
    }

    fn host(&self, _account: &AccountRef) -> String {
        self.http.host()
    }

    async fn collect(
        &self,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        let read = keyed_get(
            &self.http,
            UsageEndpoint::ZaiQuotaLimit,
            ZAI_QUOTA_LIMIT_CLIENT_HEADERS,
            account,
            ctx,
        )
        .await?;
        let plan = parse_zai_plan(&read.body).and_then(|plan| plan_tier_name(&plan));
        Ok(CollectedLimits {
            windows: observations(read.windows, account, ctx),
            facts: plan.map(|plan| plan_facts(account, ctx, plan)),
            retry_after: read.retry_after,
            variant: Some(read.variant),
            member_drifts: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bodies::CodeAssistSetup;

    #[test]
    fn only_loopback_base_urls_are_honoured() {
        assert_eq!(
            loopback_base_url_override("http://127.0.0.1:4242/").as_deref(),
            Some("http://127.0.0.1:4242")
        );
        assert!(loopback_base_url_override("http://localhost:1").is_some());
        assert!(loopback_base_url_override("http://[::1]:1").is_some());
        assert_eq!(loopback_base_url_override("https://api.example.com"), None);
        assert_eq!(loopback_base_url_override("http://192.0.2.10:80"), None);
        assert_eq!(loopback_base_url_override("file:///tmp/x"), None);
        assert_eq!(loopback_base_url_override("not a url"), None);
    }

    /// Each collector's base-URL override, with the origin it replaces.
    fn daemon_collectors() -> [(&'static str, &'static str, String); 9] {
        [
            (
                ANTHROPIC_BASE_URL_OVERRIDE_ENV,
                ANTHROPIC_API_BASE_URL,
                AnthropicOauthUsageCollector::for_daemon().http.base_url,
            ),
            (
                CHATGPT_BASE_URL_OVERRIDE_ENV,
                CHATGPT_BASE_URL,
                ChatgptWhamUsageCollector::for_daemon().http.base_url,
            ),
            (
                CODE_ASSIST_BASE_URL_OVERRIDE_ENV,
                CODE_ASSIST_BASE_URL,
                GoogleCodeAssistQuotaCollector::for_daemon().http.base_url,
            ),
            (
                GITHUB_BASE_URL_OVERRIDE_ENV,
                GITHUB_API_BASE_URL,
                GithubCopilotUserCollector::for_daemon().http.base_url,
            ),
            (
                OPENROUTER_BASE_URL_OVERRIDE_ENV,
                OPENROUTER_BASE_URL,
                OpenRouterKeyCollector::for_daemon().http.base_url,
            ),
            (
                DEEPSEEK_BASE_URL_OVERRIDE_ENV,
                DEEPSEEK_BASE_URL,
                DeepSeekBalanceCollector::for_daemon().http.base_url,
            ),
            (
                MOONSHOT_BASE_URL_OVERRIDE_ENV,
                MOONSHOT_BASE_URL,
                MoonshotBalanceCollector::for_daemon().http.base_url,
            ),
            (
                ZAI_BASE_URL_OVERRIDE_ENV,
                ZAI_BASE_URL,
                ZaiQuotaLimitCollector::for_daemon().http.base_url,
            ),
            (
                MINIMAX_BASE_URL_OVERRIDE_ENV,
                MINIMAX_BASE_URL,
                MinimaxRemainsCollector::for_daemon().http.base_url,
            ),
        ]
    }

    /// Review of milestone AL12b: a build without `test-support` (every
    /// shipped `ah`; only `ah-cli`'s dev-dependency enables the feature) reads
    /// none of the three overrides, even a loopback one, so no environment
    /// variable can send a collector's access token elsewhere. Each test runs
    /// in its own process under nextest, so setting the variables is
    /// isolated.
    #[cfg(not(feature = "test-support"))]
    #[test]
    fn a_shipped_build_reads_no_base_url_override() {
        for (env, _, _) in daemon_collectors() {
            std::env::set_var(env, "http://127.0.0.1:9");
        }
        for (env, origin, base_url) in daemon_collectors() {
            assert_eq!(base_url, origin, "{env} is ignored");
        }
    }

    /// The `test-support` counterpart: a loopback override is honoured; any
    /// other host, including ones that only look local, is ignored, and the
    /// collector calls the loopback discard port rather than the provider
    /// (AL25).
    #[cfg(feature = "test-support")]
    #[test]
    fn a_test_support_build_honours_only_loopback_overrides() {
        for (env, _, _) in daemon_collectors() {
            std::env::set_var(env, "http://127.0.0.1:8123/");
        }
        for (env, _, base_url) in daemon_collectors() {
            assert_eq!(base_url, "http://127.0.0.1:8123", "{env} is honoured");
        }
        for remote in [
            "https://collector.example.com",
            "http://localhost.example.com:9",
            "http://127.0.0.1@collector.example.com",
            "http://192.0.2.10:9",
        ] {
            for (env, _, _) in daemon_collectors() {
                std::env::set_var(env, remote);
            }
            for (env, _, base_url) in daemon_collectors() {
                assert_eq!(
                    base_url, TEST_SUPPORT_UNREACHABLE_BASE_URL,
                    "{env}={remote} is ignored: the discard port, never the provider"
                );
            }
        }
    }

    /// `AH_ACCOUNT_LIMITS_TEST_LOOPBACK_ONLY` is on only at `1`: a daemon with
    /// the variable unset or set to anything else calls its origins.
    #[test]
    fn loopback_only_needs_the_value_one() {
        for value in ["", "0", "true", "yes"] {
            std::env::set_var(LOOPBACK_ONLY_ENV, value);
            assert!(!loopback_only(), "{value:?}");
        }
        std::env::remove_var(LOOPBACK_ONLY_ENV);
        assert!(!loopback_only());
        std::env::set_var(LOOPBACK_ONLY_ENV, " 1 ");
        assert!(loopback_only());
    }

    /// With `AH_ACCOUNT_LIMITS_TEST_LOOPBACK_ONLY=1`, in any build, every daemon
    /// collector calls a loopback URL and never its provider's origin, even
    /// with every override set to a remote host.
    #[test]
    fn loopback_only_confines_every_build_to_loopback() {
        std::env::set_var(LOOPBACK_ONLY_ENV, "1");
        for (env, _, _) in daemon_collectors() {
            std::env::set_var(env, "https://collector.example.com");
        }
        for (env, origin, base_url) in daemon_collectors() {
            assert_eq!(
                base_url, TEST_SUPPORT_UNREACHABLE_BASE_URL,
                "{env}: the discard port, never {origin}"
            );
        }
    }

    /// Plan tiers are short lowercase identifiers; anything else is dropped.
    #[test]
    fn plan_tier_names_are_short_lowercase_identifiers() {
        for plan in [
            "pro",
            "plus",
            "team",
            "standard-tier",
            "g1-pro-tier",
            "free_workspace",
        ] {
            assert_eq!(plan_tier_name(plan).as_deref(), Some(plan), "{plan}");
        }
        assert_eq!(plan_tier_name("  pro ").as_deref(), Some("pro"));
        for plan in [
            "",
            "   ",
            "Pro",
            "a plan",
            "sk-ant-oat01-ABC",
            "x".repeat(MAX_PLAN_TIER_CHARS + 1).as_str(),
            "eyJhbGciOiJIUzI1NiJ9.e30.x",
        ] {
            assert_eq!(plan_tier_name(plan), None, "{plan}");
        }
    }

    /// `loadCodeAssist`: the paid tier wins over the current one, `null`
    /// members are absent, an account without a current tier is not
    /// onboarded, and a member of the wrong type is drift.
    #[test]
    fn load_code_assist_bodies_parse_as_gemini_cli_reads_them() {
        let parse = |value: Value| parse_load_code_assist(value.to_string().as_bytes());
        assert_eq!(
            parse(json!({
                "currentTier": {"id": "standard-tier", "name": "Standard"},
                "paidTier": {"id": "g1-pro-tier"},
                "cloudaicompanionProject": " fixture-project-a "
            })),
            Some(CodeAssistSetup {
                onboarded: true,
                tier: Some("g1-pro-tier".into()),
                project: Some("fixture-project-a".into()),
            })
        );
        assert_eq!(
            parse(json!({"currentTier": {"id": "free-tier"}, "paidTier": null,
                         "cloudaicompanionProject": null})),
            Some(CodeAssistSetup {
                onboarded: true,
                tier: Some("free-tier".into()),
                project: None,
            })
        );
        assert_eq!(
            parse(json!({"allowedTiers": [{"id": "free-tier"}]})),
            Some(CodeAssistSetup {
                onboarded: false,
                tier: None,
                project: None,
            })
        );
        assert_eq!(
            parse(json!({"currentTier": {}, "paidTier": {"id": ""}})),
            Some(CodeAssistSetup {
                onboarded: true,
                tier: None,
                project: None,
            })
        );
        for drifted in [
            json!([]),
            json!({}),
            json!({"usage_v2": {"tier": "standard-tier"}}),
            json!("standard-tier"),
            json!({"currentTier": "standard-tier"}),
            json!({"currentTier": {"id": 3}}),
            json!({"currentTier": {"id": "standard-tier"}, "cloudaicompanionProject": {"id": "p"}}),
        ] {
            assert_eq!(parse(drifted.clone()), None, "{drifted}");
        }
        assert_eq!(parse_load_code_assist(b"not json"), None);
    }

    /// The `loadCodeAssist` request is Gemini CLI's: the fixed metadata, and
    /// the project in both places only when one is configured.
    #[test]
    fn load_code_assist_requests_match_gemini_cli() {
        assert_eq!(
            load_code_assist_request(None),
            json!({"metadata": {"ideType": "IDE_UNSPECIFIED",
                "platform": "PLATFORM_UNSPECIFIED", "pluginType": "GEMINI"}})
        );
        assert_eq!(
            load_code_assist_request(Some("fixture-project-b")),
            json!({"cloudaicompanionProject": "fixture-project-b",
                "metadata": {"ideType": "IDE_UNSPECIFIED", "platform": "PLATFORM_UNSPECIFIED",
                    "pluginType": "GEMINI", "duetProject": "fixture-project-b"}})
        );
    }

    #[test]
    fn only_plain_project_ids_are_sent() {
        assert_eq!(
            usable_project(" fixture-project-c "),
            Some("fixture-project-c")
        );
        assert_eq!(usable_project(""), None);
        assert_eq!(usable_project("two words"), None);
        assert_eq!(usable_project(&"p".repeat(MAX_PROJECT_ID_CHARS + 1)), None);
    }

    #[test]
    fn the_later_throttling_hint_wins() {
        let s = Duration::from_secs;
        assert_eq!(later(None, None), None);
        assert_eq!(later(Some(s(5)), None), Some(s(5)));
        assert_eq!(later(None, Some(s(7))), Some(s(7)));
        assert_eq!(later(Some(s(9)), Some(s(7))), Some(s(9)));
    }
}

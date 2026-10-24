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
//!   the parser does not know is [`CollectError::Drift`], and no error holds
//!   body text;
//! * its base URL is the provider's origin; only a build with the
//!   `test-support` feature reads a loopback override from the environment
//!   ([`loopback_base_url_override`]).

use std::time::Duration;

use ah_domain_types::AgentSoftware;
use async_trait::async_trait;
use serde_json::{Map, Value, json};

use crate::bodies::{BodyWindow, UsageEndpoint, parse_chatgpt_wham_plan_type, parse_copilot_plan};
use crate::collector::{
    AccountLimitCollector, AccountRef, CollectContext, CollectError, CollectedLimits, CollectorId,
    CollectorRank,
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
];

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
fn daemon_base_url(env: &str, default: &str) -> String {
    #[cfg(feature = "test-support")]
    if let Some(base_url) = std::env::var(env).ok().as_deref().and_then(loopback_base_url_override)
    {
        return base_url;
    }
    let _ = env;
    default.to_string()
}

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
        for (name, value) in client_headers {
            request = request.header(*name, *value);
        }
        for (name, value) in account.headers.iter() {
            request = request.header(name, value);
        }
        request
    }
}

/// Send `request` and map its status (module docs) and body size. `surface`
/// names the collector in a [`CollectError::Drift`].
async fn send(
    request: reqwest::RequestBuilder,
    surface: &'static str,
    now_ms: i64,
) -> Result<Answer, CollectError> {
    let drift = || CollectError::Drift { surface };
    let response = request.send().await.map_err(|error| CollectError::Transport {
        code: if error.is_timeout() {
            "timeout"
        } else {
            "connect"
        },
    })?;
    let status = response.status();
    let retry_after = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| parse_retry_after(value, now_ms));
    match status.as_u16() {
        200..=299 => {}
        401 => return Err(CollectError::Invalid),
        // A 403 refuses this endpoint, not the credential: a Claude login
        // without `user:profile`, a Code Assist project the account may not
        // read, a ChatGPT workspace that does not expose usage. The
        // credential may still serve inference, and marking it invalid
        // would stop its account and report it signed out.
        403 => return Err(CollectError::NoUsageScope),
        429 => return Err(CollectError::Throttled { retry_after }),
        503 if retry_after.is_some() => return Err(CollectError::Throttled { retry_after }),
        500..=599 => return Err(CollectError::Transport { code: "status_5xx" }),
        300..=399 => return Err(drift()),
        _ => {
            return Err(CollectError::Transport {
                code: "status_other",
            });
        }
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_USAGE_BODY_BYTES as u64)
    {
        return Err(drift());
    }
    // A timeout while the body streams is a timeout, like one before the
    // headers.
    let body = response.bytes().await.map_err(|error| CollectError::Transport {
        code: if error.is_timeout() {
            "timeout"
        } else {
            "body"
        },
    })?;
    if body.len() > MAX_USAGE_BODY_BYTES {
        return Err(drift());
    }
    Ok(Answer {
        body: body.to_vec(),
        retry_after,
    })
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
        let windows =
            endpoint.parse(&answer.body, ctx.now_ms).map_err(|_| CollectError::Drift {
                surface: endpoint.surface(),
            })?;
        Ok(CollectedLimits {
            windows: observations(windows, account, ctx),
            // The body names no plan, and the collector invents none.
            facts: None,
            retry_after: answer.retry_after,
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
        let windows =
            endpoint.parse(&answer.body, ctx.now_ms).map_err(|_| CollectError::Drift {
                surface: endpoint.surface(),
            })?;
        let plan =
            parse_chatgpt_wham_plan_type(&answer.body).and_then(|plan| plan_tier_name(&plan));
        Ok(CollectedLimits {
            windows: observations(windows, account, ctx),
            facts: plan.map(|plan| plan_facts(account, ctx, plan)),
            retry_after: answer.retry_after,
        })
    }
}

// ---------------------------------------------------------------------------
// google_code_assist.retrieve_user_quota
// ---------------------------------------------------------------------------

/// What a `loadCodeAssist` answer says about the account
/// (`LoadCodeAssistResponse` in
/// `third-party/gemini-cli/packages/core/src/code_assist/types.ts`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct CodeAssistSetup {
    /// Whether the account has a current tier, i.e. is onboarded.
    onboarded: bool,
    /// `paidTier.id`, else `currentTier.id` (the order of `setupUser`).
    tier: Option<String>,
    /// `cloudaicompanionProject`, the project the service assigned.
    project: Option<String>,
}

/// The members of `LoadCodeAssistResponse` (Gemini CLI's `types.ts`).
const LOAD_CODE_ASSIST_MEMBERS: &[&str] = &[
    "currentTier",
    "allowedTiers",
    "ineligibleTiers",
    "cloudaicompanionProject",
    "paidTier",
];

/// Parse a `loadCodeAssist` body. `None` (drift) when it is not a JSON
/// object, when it has none of the response's members, or when `currentTier`, `paidTier`, a tier's `id` or
/// `cloudaicompanionProject` has a type the response type does not allow.
/// Missing and `null` members are absent (proto3 JSON omits defaults,
/// <https://protobuf.dev/programming-guides/json/>, and the TypeScript type
/// allows `null`).
fn parse_load_code_assist(body: &[u8]) -> Option<CodeAssistSetup> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let root = value.as_object()?;
    // A body with none of the response's members is not this response: an
    // account that is not onboarded is still offered its tiers
    // (`allowedTiers`) or told why not (`ineligibleTiers`).
    if !LOAD_CODE_ASSIST_MEMBERS.iter().any(|name| root.contains_key(*name)) {
        return None;
    }
    fn member<'a>(object: &'a Map<String, Value>, name: &str) -> Option<Option<&'a Value>> {
        match object.get(name) {
            None | Some(Value::Null) => Some(None),
            Some(value) => Some(Some(value)),
        }
    }
    fn tier(root: &Map<String, Value>, name: &str) -> Option<Option<Option<String>>> {
        match member(root, name)? {
            None => Some(None),
            Some(Value::Object(tier)) => match member(tier, "id")? {
                None => Some(Some(None)),
                Some(Value::String(id)) => Some(Some(Some(id.trim().to_string()))),
                Some(_) => None,
            },
            Some(_) => None,
        }
    }
    let current = tier(root, "currentTier")?;
    let paid = tier(root, "paidTier")?;
    let project = match member(root, "cloudaicompanionProject")? {
        None => None,
        Some(Value::String(project)) => Some(project.trim().to_string()),
        Some(_) => return None,
    };
    let non_empty = |text: Option<String>| text.filter(|text| !text.is_empty());
    Some(CodeAssistSetup {
        onboarded: current.is_some(),
        tier: non_empty(paid.flatten()).or_else(|| non_empty(current.flatten())),
        project: non_empty(project),
    })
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
        let drift = || CollectError::Drift {
            surface: endpoint.surface(),
        };
        let configured = account.google_cloud_project.as_deref().and_then(usable_project);

        let setup = self
            .rpc(
                CODE_ASSIST_LOAD_PATH,
                &load_code_assist_request(configured),
                account,
                ctx.now_ms,
            )
            .await?;
        let parsed = parse_load_code_assist(&setup.body).ok_or_else(drift)?;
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
        let windows = endpoint.parse(&quota.body, ctx.now_ms).map_err(|_| drift())?;
        let plan = parsed.tier.as_deref().and_then(plan_tier_name);
        Ok(CollectedLimits {
            windows: observations(windows, account, ctx),
            facts: plan.map(|plan| plan_facts(account, ctx, plan)),
            retry_after: later(setup.retry_after, quota.retry_after),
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
        let windows =
            endpoint.parse(&answer.body, ctx.now_ms).map_err(|_| CollectError::Drift {
                surface: endpoint.surface(),
            })?;
        let plan = parse_copilot_plan(&answer.body).and_then(|plan| plan_tier_name(&plan));
        Ok(CollectedLimits {
            windows: observations(windows, account, ctx),
            facts: plan.map(|plan| plan_facts(account, ctx, plan)),
            retry_after: answer.retry_after,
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
        let windows =
            endpoint.parse(&answer.body, ctx.now_ms).map_err(|_| CollectError::Drift {
                surface: endpoint.surface(),
            })?;
        Ok(CollectedLimits {
            windows: observations(windows, account, ctx),
            // `is_free_tier` says whether credits were ever bought, not a
            // plan; no plan is invented from it.
            facts: None,
            retry_after: answer.retry_after,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn daemon_collectors() -> [(&'static str, &'static str, String); 5] {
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
    /// other host, including ones that only look local, is ignored.
    #[cfg(feature = "test-support")]
    #[test]
    fn a_test_support_build_honours_only_loopback_overrides() {
        for (env, _, _) in daemon_collectors() {
            std::env::set_var(env, "http://127.0.0.1:9/");
        }
        for (env, _, base_url) in daemon_collectors() {
            assert_eq!(base_url, "http://127.0.0.1:9", "{env} is honoured");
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
            for (env, origin, base_url) in daemon_collectors() {
                assert_eq!(base_url, origin, "{env}={remote} is ignored");
            }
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

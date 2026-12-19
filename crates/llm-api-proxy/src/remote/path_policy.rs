// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which requests to an injected host carry the proxy's credential
//! (`specs/LLM-Request-Capture.md` § Remote proxy service, "Path allowlist";
//! decision Q42).
//!
//! The remote proxy presents a credential its host holds (a held login's
//! access token, an API key, a setup token) to the provider hosts that
//! credential belongs to ([`super::injection`]). Presented on **any** path of
//! those hosts, it would let a device do more than run its agent: the bearer
//! that serves `POST /v1/messages` also serves Anthropic's
//! `POST /api/oauth/claude_cli/create_api_key`, which answers with a new API
//! key; OpenAI's `/v1/organization/admin_api_keys`, Cursor's
//! `/auth/exchange_user_api_key` and Amp's `createAccessToken` mint
//! credentials too, and billing, plugin and organisation endpoints change the
//! account. A credential minted that way would be held by the device, which
//! defeats the single holder of a held login
//! (`specs/Remote-LLM-Proxy-Held-Logins.md`) and the rule that devices hold
//! only placeholders.
//!
//! So every host with an injection rule ([`super::injection::has_injection_rule`])
//! has an **allowlist**: the requests (method and path) that the agents the
//! proxy serves send there for inference and for the normal operation of a
//! session, read from the agents' own code and from the requests the
//! real-binary checks recorded (the evidence is cited per host below and in
//! the specification). Every other request is refused `403` [`PATH_REFUSED`]
//! before any credential is looked up: nothing is forwarded, so the
//! credential never reaches the provider for it. The allowlist applies to
//! every credential kind: an API key does not mint another key on most
//! hosts, but organisation, billing and file-management endpoints should
//! not receive it either. A request that the allowlist does not name is
//! refused even when nothing known makes it dangerous, because an endpoint a
//! provider adds later is not known to be harmless. [`KNOWN_MINTING`] lists
//! the minting and account-management endpoints the tests pin as refused.
//!
//! Two hosts multiplex many operations on one path, so their allowlists are
//! of operations:
//!
//! - Amp's `POST /api/internal?<method>` is a JSON-RPC endpoint whose method
//!   is named in the query **and** the body (`{"method": ...}`); both must
//!   be on [`AMP_INTERNAL_METHODS`] ([`rpc_allowed`]). Amp 0.0.1792022479
//!   calls 117 methods, among them `createGitAccessToken` and
//!   `mintPortalLoginURL`, and the server knows `createAccessToken`.
//! - The Cloud Code API (`/v1internal:<method>`, agy's Google login) has
//!   too many methods, which agy 1.4 adds to between releases, to list
//!   from the evidence available (no agy 1.4 binary to observe); its
//!   namespace is allowed and the methods that mint, list or revoke device
//!   credentials or change settings are denied. agy's Google login is not
//!   held (decision Q32), and the API serves Code Assist only. The same
//!   holds for agy's Remote Agents service on `aicode.googleapis.com`
//!   (gRPC, 163 methods in agy 1.5.18; RLP-AREQ9): the service is allowed
//!   and its credential-minting, credential-storing, account-settings and
//!   account-deletion methods are denied.
//!
//! # Matching
//!
//! The path matched is the upstream URL's ([`reqwest::Url::path`]), the one
//! the provider receives, after URL parsing resolved its dot segments; the
//! query is not part of it. A rule is a method set and a path pattern of
//! `/`-separated segments; a pattern segment containing `*` matches one
//! request segment whose `*` part is one or more of `[A-Za-z0-9._~-]`
//! (`*:streamGenerateContent` matches `gemini-2.5-pro:streamGenerateContent`),
//! and a final `**` matches one or more further segments. A path holding
//! anything a server could decode into another path (`%`, `\`, `;`, an
//! empty segment, a dot segment) matches no rule. Paths are compared
//! case-sensitively, as the providers route them. `HEAD` counts as `GET`; a
//! WebSocket upgrade is a `GET`.

/// Error code of a request to an injected host that the host's allowlist does
/// not name (decision Q42).
pub const PATH_REFUSED: &str = "remote_proxy_path_refused";

const GET: u8 = 1;
const POST: u8 = 2;
const PUT: u8 = 4;
const DELETE: u8 = 8;
const PATCH: u8 = 16;

/// The method bit of `method`; `0` for a method no rule admits.
fn method_bit(method: &str) -> u8 {
    match method.to_ascii_uppercase().as_str() {
        "GET" | "HEAD" => GET,
        "POST" => POST,
        "PUT" => PUT,
        "DELETE" => DELETE,
        "PATCH" => PATCH,
        _ => 0,
    }
}

/// One request shape: methods and a path pattern (module documentation,
/// "Matching").
#[derive(Debug, Clone, Copy)]
struct Rule {
    methods: u8,
    pattern: &'static str,
}

const fn rule(methods: u8, pattern: &'static str) -> Rule {
    Rule { methods, pattern }
}

/// The allowlist of one injected host: the [`Self::allowed`] requests, less
/// the [`Self::denied`] ones (which only narrow a pattern that allows a
/// whole namespace).
#[derive(Debug, Clone, Copy)]
struct HostPolicy {
    host: &'static str,
    allowed: &'static [Rule],
    denied: &'static [Rule],
}

/// `api.anthropic.com`: Claude Code 2.1.300 (`claude`) and OpenCode 1.19.0's
/// Anthropic provider. Inference (`/v1/messages`, its `count_tokens` and
/// `cache_touch`, `/v1/models`), and what Claude Code needs to start and run
/// a session: its profile and account checks, claude.ai connectors
/// (`/v1/mcp_servers`), managed settings and policy limits, bootstrap,
/// feature flags (GrowthBook `/api/eval*`), the terms notice, metrics and
/// event logging, the model selector and `/usage`. Observed in the real-binary
/// runs: `POST /v1/messages`, `GET /api/oauth/profile`, `GET /v1/mcp_servers`,
/// `GET /api/claude_code/settings`, `GET /api/claude_code/policy_limits`.
/// Not allowed, among others: `/api/oauth/claude_cli/create_api_key` (mints
/// an API key), `/api/oauth/claude_cli/roles`, `/api/auth/trusted_devices`
/// (issues a device token), every billing, rate-limit-reset and organisation
/// endpoint, the cloud-session, Remote Control, Files and skills APIs and
/// the admin API of the bundled SDK.
///
/// Claude Code 2.1.312 on a claude.ai subscription login (decision Q104, the
/// connectors its subscription projection enables, observed in the
/// real-binary run): the built-in `claude-artifacts` MCP server
/// (`/api/artifacts/mcp`, Claude Pages and Docs; `POST`, and the `GET` and
/// `DELETE` of the same MCP Streamable HTTP endpoint,
/// <https://modelcontextprotocol.io/specification/2025-06-18/basic/transports#streamable-http>),
/// the artifacts' frame contract (`GET /api/frame/contract/latest`), the
/// MCP registry listing (`GET /mcp-registry/v0/servers`, which Claude Code
/// fetches without a credential: a public read) and the organisation's
/// referral eligibility (`GET /api/oauth/organizations/*/referral/eligibility`,
/// a read). Each is exactly one path; nothing else under `/api/artifacts`,
/// `/api/frame` or `/mcp-registry` is allowed.
const ANTHROPIC: &[Rule] = &[
    rule(POST, "/v1/messages"),
    rule(POST, "/v1/messages/count_tokens"),
    rule(POST, "/v1/messages/cache_touch"),
    rule(GET, "/v1/models"),
    rule(GET, "/v1/models/*"),
    rule(GET, "/v1/me"),
    rule(GET, "/v1/mcp_servers"),
    rule(GET, "/api/oauth/profile"),
    rule(GET, "/api/oauth/usage"),
    rule(GET, "/api/oauth/account/settings"),
    rule(POST, "/api/oauth/account/grove_notice_viewed"),
    rule(GET, "/api/claude_cli_profile"),
    rule(GET, "/api/claude_cli/bootstrap"),
    rule(GET, "/api/claude_code/settings"),
    rule(GET, "/api/claude_code/policy_limits"),
    rule(GET, "/api/claude_code/organizations/metrics_enabled"),
    rule(POST, "/api/claude_code/metrics"),
    rule(GET, "/api/claude_code_penguin_mode"),
    rule(GET, "/api/claude_code_grove"),
    rule(GET, "/api/organization/claude_code_first_token_date"),
    rule(GET, "/api/organizations/*/model_selector/*"),
    rule(GET, "/api/model_selector/*"),
    rule(POST, "/api/event_logging/batch"),
    rule(POST, "/api/event_logging/v2/batch"),
    rule(GET | POST, "/api/eval/*"),
    rule(GET | POST, "/api/eval-authed/*"),
    rule(GET, "/api/hello"),
    rule(GET, "/api/web/domain_info"),
    rule(GET | POST | DELETE, "/api/artifacts/mcp"),
    rule(GET, "/api/frame/contract/latest"),
    rule(GET, "/mcp-registry/v0/servers"),
    rule(GET, "/api/oauth/organizations/*/referral/eligibility"),
];

/// `api.openai.com`: Codex 0.162.1 and OpenCode 1.19.0 with an OpenAI API
/// key (or OpenCode's ChatGPT login, whose requests other than inference
/// keep this host): the Responses API (also as a WebSocket), chat
/// completions, models, and Codex's realtime, image and search tools. Not
/// allowed: `/v1/organization/...` (admin and project API keys, service
/// accounts, users, billing), `/v1/realtime/client_secrets` and the other
/// client-secret endpoints, files, uploads, batches, fine-tuning, vector
/// stores and the rest of the platform API.
const OPENAI: &[Rule] = &[
    rule(GET | POST, "/v1/responses"),
    rule(POST, "/v1/responses/compact"),
    rule(POST, "/v1/chat/completions"),
    rule(GET, "/v1/models"),
    rule(GET, "/v1/models/*"),
    rule(GET, "/v1/realtime"),
    rule(POST, "/v1/realtime/calls"),
    rule(GET, "/v1/live"),
    rule(POST, "/v1/images/generations"),
    rule(POST, "/v1/images/edits"),
    rule(POST, "/v1/alpha/search"),
];

/// `chatgpt.com`: Codex 0.162.1 on a ChatGPT login and OpenCode's ChatGPT
/// login. Observed in the real-binary runs: `POST /backend-api/codex/responses`
/// (and its WebSocket upgrade), `GET /backend-api/codex/models`,
/// `GET /backend-api/wham/accounts/check`, `GET /backend-api/wham/settings/user`,
/// the plugin listings and `POST /backend-api/ps/mcp` (the ChatGPT apps MCP
/// server). From Codex's code: its tools (search, images, realtime voice),
/// analytics, the usage and rate-limit reads, profile, workspace messages,
/// managed configuration and connector directory. Not allowed: cloud tasks
/// and environments (`codex cloud`), plugin install, uninstall and sharing,
/// rate-limit reset credits, billing nudges, security setup, and every
/// ChatGPT web endpoint (accounts, settings, payments, sharing,
/// conversations).
const CHATGPT: &[Rule] = &[
    rule(GET | POST, "/backend-api/codex/responses"),
    rule(GET, "/backend-api/codex/models"),
    rule(POST, "/backend-api/codex/alpha/search"),
    rule(POST, "/backend-api/codex/images/generations"),
    rule(POST, "/backend-api/codex/images/edits"),
    rule(POST, "/backend-api/codex/realtime/calls"),
    rule(GET, "/backend-api/codex/realtime"),
    rule(GET, "/backend-api/codex/live"),
    rule(POST, "/backend-api/codex/analytics-events/events"),
    rule(GET, "/backend-api/wham/accounts/check"),
    rule(GET, "/backend-api/wham/settings/user"),
    rule(GET, "/backend-api/wham/usage"),
    rule(GET, "/backend-api/wham/usage/plan_limit_history"),
    rule(POST, "/backend-api/wham/usage/thread_usage/query"),
    rule(POST, "/backend-api/wham/usage/thread_usage/query_v2"),
    rule(POST, "/backend-api/wham/usage/thread-estimates/query"),
    rule(GET, "/backend-api/wham/profiles/me"),
    rule(GET, "/backend-api/wham/workspace-messages"),
    rule(GET, "/backend-api/wham/config/bundle"),
    rule(GET, "/backend-api/wham/agent-identities/jwks"),
    rule(GET, "/backend-api/plugins/featured"),
    rule(GET, "/backend-api/plugins/export/curated"),
    rule(GET, "/backend-api/ps/plugins/list"),
    rule(GET, "/backend-api/ps/plugins/installed"),
    rule(GET, "/backend-api/ps/plugins/suggested/*"),
    rule(POST, "/backend-api/ps/mcp"),
    rule(POST, "/backend-api/ps/apps/batch"),
    rule(GET, "/backend-api/connectors/directory/list"),
    rule(GET, "/backend-api/connectors/directory/list_workspace"),
];

/// `api.x.ai`: grok 1.0.52 with an xAI API key and OpenCode's xAI provider:
/// inference (Responses, chat completions), models, the key's own read-only
/// description (`GET /v1/api-key`) and grok's image and video tools. grok
/// 1.0.52 and 1.0.70 on a `grok login` with their telemetry on also count
/// the tokens of their context here for the session's context snapshot
/// (`POST /v1/tokenize-text`, observed in the real-binary runs; decision
/// Q100): xAI's public tokenizer, which generates nothing and is not
/// inference. xAI's key management is on another host
/// (`management-api.x.ai`), which the proxy does not intercept.
const XAI: &[Rule] = &[
    rule(POST, "/v1/responses"),
    rule(POST, "/v1/chat/completions"),
    rule(POST, "/v1/tokenize-text"),
    rule(GET, "/v1/models"),
    rule(GET, "/v1/models/*"),
    rule(GET, "/v1/language-models"),
    rule(GET, "/v1/api-key"),
    rule(POST, "/v1/images/generations"),
    rule(POST, "/v1/videos/generations"),
    rule(GET, "/v1/videos/*"),
];

/// `cli-chat-proxy.grok.com`: grok 1.0.52 and 1.0.70 on a `grok login`.
/// Observed in the real-binary runs: `POST /v1/responses`, `GET /v1/settings`,
/// `GET /v1/bundle/archive`, `GET /v1/feedback/config`, `GET /v1/user`,
/// `GET /`, `GET /v1/models`, `POST /v1/chat/completions`, `POST /v1/traces`
/// and, with telemetry on (decision Q100), the session service's reports of
/// each session (`POST /v1/sessions/<id>/signals`) and of each turn
/// (`POST /v1/sessions/<id>/turn-deltas`): counters only (turns, tool calls,
/// errors), which change nothing on the account. From the binary: its
/// session register and search, consent and tokenizer calls. The session
/// service's other paths (a session's share, deletion, restore) are not
/// allowed. Logins and refreshes are on `auth.x.ai`, which the proxy answers
/// itself.
const GROK_CLI_CHAT_PROXY: &[Rule] = &[
    rule(GET, "/"),
    rule(POST, "/v1/responses"),
    rule(POST, "/v1/chat/completions"),
    rule(GET, "/v1/models"),
    rule(GET, "/v1/settings"),
    rule(GET, "/v1/bundle/archive"),
    rule(GET, "/v1/feedback/config"),
    rule(GET, "/v1/user"),
    rule(POST, "/v1/sessions/register"),
    rule(GET, "/v1/sessions/search"),
    rule(POST, "/v1/sessions/*/signals"),
    rule(POST, "/v1/sessions/*/turn-deltas"),
    rule(POST, "/v1/consent/accept"),
    rule(POST, "/v1/traces"),
    rule(POST, "/v1/tokenize-text"),
];

/// `generativelanguage.googleapis.com`: Gemini CLI with an API key
/// (`@google/genai`): generate, stream, count tokens, embed, and the model
/// list. Files, cached contents, tuning and batch are not allowed.
const GEMINI_API: &[Rule] = &[
    rule(POST, "/v1beta/models/*:generateContent"),
    rule(POST, "/v1beta/models/*:streamGenerateContent"),
    rule(POST, "/v1beta/models/*:countTokens"),
    rule(POST, "/v1beta/models/*:embedContent"),
    rule(POST, "/v1beta/models/*:batchEmbedContents"),
    rule(GET, "/v1beta/models"),
    rule(GET, "/v1beta/models/*"),
    rule(POST, "/v1/models/*:generateContent"),
    rule(POST, "/v1/models/*:streamGenerateContent"),
    rule(POST, "/v1/models/*:countTokens"),
    rule(POST, "/v1/models/*:embedContent"),
    rule(POST, "/v1/models/*:batchEmbedContents"),
    rule(GET, "/v1/models"),
    rule(GET, "/v1/models/*"),
];

/// agy's Cloud Code hosts (`cloudcode-pa`, `daily-cloudcode-pa`,
/// `businessaicode`): the Cloud Code API namespace (`/v1internal:<method>`,
/// and `GET /v1internal/...` for long-running operations and agy's
/// catalogs), less [`CLOUD_CODE_DENIED`] (module documentation).
const CLOUD_CODE: &[Rule] = &[
    rule(GET | POST, "/v1internal:*"),
    rule(GET, "/v1internal/**"),
];

/// The Cloud Code methods that are refused although their namespace is
/// allowed: agy 1.3.5's bundle-write mint, its authorised-device listing and
/// revocation, web-push registration and user settings writes.
///
/// Antigravity Remote Control's remote-instance methods
/// (`:listInstances`, `:connectInstance`, `:proxyCommand`; agy 1.5.18 calls
/// the last two) are allowed since RLP-AREQ9 (`specs/Remote-LLM-Proxy.md`):
/// they drive the user's own instances and mint no credential.
const CLOUD_CODE_DENIED: &[Rule] = &[
    rule(GET | POST, "/v1internal:getBundleWriteMint"),
    rule(GET | POST, "/v1internal:listAuthorizedDevices"),
    rule(GET | POST, "/v1internal:revokeAuthorizedDevice"),
    rule(GET | POST, "/v1internal:registerWebPush"),
    rule(GET | POST, "/v1internal:setUserSettings"),
    rule(GET | POST, "/v1internal:setCodeAssistGlobalUserSetting"),
];

/// `aicode.googleapis.com`: agy's cloud Remote Agents (`agy --remote-agent`,
/// RLP-AREQ9), gRPC over HTTP/2, so every call is a `POST` of
/// `/<package>.<Service>/<Method>`
/// (<https://github.com/grpc/grpc/blob/master/doc/PROTOCOL-HTTP2.md>). agy
/// 1.5.18 embeds the descriptors of three `google.gca.aicode.v1main`
/// services (its `strings`, and the `ServiceDescriptorProto`s in the binary):
///
/// - `JetskiRemoteAgentProxyService` (163 methods: projects, agents, remote
///   sessions and their messages, terminals, workspaces, files, triggers,
///   plugins, permission grants): the whole service, less [`AICODE_DENIED`].
/// - `ManagementService`: the reads (`FetchConfig`, `FetchLicenses`,
///   `GetUserInfo`, `GetUserSettings`); not `UpdateUserSettings`, a global
///   settings write like Cloud Code's `:setUserSettings`.
/// - `PredictionService`: inference (`GenerateContent`, the server-streaming
///   `StreamGenerateContent`) and the quota read (`FetchQuotaStatus`); not
///   `ClaimBankedQuotaReset`, which spends one of the account's banked
///   quota resets, and the bidirectional `BidiGenerateContent` (agy's live
///   input), which the MITM forwards full duplex: a gRPC request's DATA
///   frames are streamed upstream as they arrive (`crate::mitm`,
///   `handle_h2_request`).
const AICODE: &[Rule] = &[
    rule(
        POST,
        "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/*",
    ),
    rule(
        POST,
        "/google.gca.aicode.v1main.ManagementService/FetchConfig",
    ),
    rule(
        POST,
        "/google.gca.aicode.v1main.ManagementService/FetchLicenses",
    ),
    rule(
        POST,
        "/google.gca.aicode.v1main.ManagementService/GetUserInfo",
    ),
    rule(
        POST,
        "/google.gca.aicode.v1main.ManagementService/GetUserSettings",
    ),
    rule(
        POST,
        "/google.gca.aicode.v1main.PredictionService/GenerateContent",
    ),
    rule(
        POST,
        "/google.gca.aicode.v1main.PredictionService/StreamGenerateContent",
    ),
    rule(
        POST,
        "/google.gca.aicode.v1main.PredictionService/FetchQuotaStatus",
    ),
    rule(
        POST,
        "/google.gca.aicode.v1main.PredictionService/BidiGenerateContent",
    ),
];

/// The `JetskiRemoteAgentProxyService` methods refused although the service
/// is allowed: the ones that mint, store or delete credentials
/// (`GeneratePluginAccessToken`, `SaveUserCredential`, `DeleteUserCredential`,
/// `RenewTriggerCredentials`, and the plugin sign-in flow
/// `StartLocalPluginSignIn` / `CompleteLocalPluginSignIn`, which hands a
/// plugin login to the account), the account-wide settings write
/// (`SetUserAccountSettings`) and the deletion of all the account's data
/// (`DeleteAllUserData`). A credential minted or stored through the device
/// would defeat the rule that devices hold only placeholders.
///
/// The service's two bidirectional voice methods, `StreamVoice` and
/// `StreamAudioTranscription`, are not refused: the MITM streams a gRPC
/// request's DATA frames upstream as they arrive, so a call that reads
/// answers before it ends its request stream is served full duplex
/// (RLP-AREQ9; operator, 2026-12-15: "I don't see a good reason to break
/// agy's voice features").
const AICODE_DENIED: &[Rule] = &[
    rule(
        POST,
        "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/GeneratePluginAccessToken",
    ),
    rule(
        POST,
        "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/SaveUserCredential",
    ),
    rule(
        POST,
        "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/DeleteUserCredential",
    ),
    rule(
        POST,
        "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/RenewTriggerCredentials",
    ),
    rule(
        POST,
        "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/StartLocalPluginSignIn",
    ),
    rule(
        POST,
        "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/CompleteLocalPluginSignIn",
    ),
    rule(
        POST,
        "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/SetUserAccountSettings",
    ),
    rule(
        POST,
        "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/DeleteAllUserData",
    ),
];

/// `opencode.ai`: OpenCode's Zen and Go gateways, which serve the OpenAI
/// Responses and chat-completions, Anthropic messages and Gemini protocols
/// on one host, under two generations of paths the gateway serves both of:
///
/// - OpenCode 1.19.4 (observed: `POST /inference/openai/v1/responses`): one
///   base per protocol, the `api` of the `opencode` and `opencode-go`
///   providers in its bundled model catalogue and of their per-model
///   overrides (`@ai-sdk/openai-compatible` and `@ai-sdk/openai` on
///   `/inference/openai/v1`, `@ai-sdk/anthropic` on `/inference/anthropic/v1`,
///   `@ai-sdk/google` on `/inference/google/v1beta`; Go under
///   `/inference/go/...`).
/// - OpenCode 1.19.0 (observed: `POST /zen/v1/responses`): `/zen/v1/...` and
///   `/zen/go/v1/...`.
///
/// Not allowed: the console's device login and token endpoints
/// (`/console/auth/device/{code,token}`), its account, organisation and
/// remote-configuration API (`/console/api/...`) and the web pages.
const OPENCODE_GATEWAY: &[Rule] = &[
    rule(POST, "/inference/openai/v1/responses"),
    rule(POST, "/inference/openai/v1/chat/completions"),
    rule(GET, "/inference/openai/v1/models"),
    rule(POST, "/inference/anthropic/v1/messages"),
    rule(POST, "/inference/google/v1beta/models/*:generateContent"),
    rule(
        POST,
        "/inference/google/v1beta/models/*:streamGenerateContent",
    ),
    rule(POST, "/inference/go/openai/v1/responses"),
    rule(POST, "/inference/go/openai/v1/chat/completions"),
    rule(GET, "/inference/go/openai/v1/models"),
    rule(POST, "/inference/go/anthropic/v1/messages"),
    rule(POST, "/inference/go/google/v1beta/models/*:generateContent"),
    rule(
        POST,
        "/inference/go/google/v1beta/models/*:streamGenerateContent",
    ),
    rule(POST, "/zen/v1/responses"),
    rule(POST, "/zen/v1/chat/completions"),
    rule(POST, "/zen/v1/messages"),
    rule(GET, "/zen/v1/models"),
    rule(POST, "/zen/v1/models/*:generateContent"),
    rule(POST, "/zen/v1/models/*:streamGenerateContent"),
    rule(POST, "/zen/go/v1/responses"),
    rule(POST, "/zen/go/v1/chat/completions"),
    rule(POST, "/zen/go/v1/messages"),
    rule(GET, "/zen/go/v1/models"),
    rule(POST, "/zen/go/v1/models/*:generateContent"),
    rule(POST, "/zen/go/v1/models/*:streamGenerateContent"),
];

/// `api.githubcopilot.com`: OpenCode 1.19.0's Copilot login and GitHub
/// Copilot CLI 1.0.40 (decision Q55; the GitHub token is the bearer, there is
/// no token exchange in either): models, chat completions, Responses,
/// Anthropic messages and embeddings, and Copilot CLI's auto-model session
/// (`POST /models/session`, which answers a `Copilot-Session-Token`). Not
/// allowed: the GitHub MCP server (`/mcp`, `/mcp/readonly`, which act on the
/// account's repositories with its token; a remote-mode launch disables
/// Copilot's built-in MCP servers), the remote and cloud agent sessions
/// (`/agents/...`) and everything else.
const GITHUB_COPILOT: &[Rule] = &[
    rule(GET, "/models"),
    rule(POST, "/models/session"),
    rule(POST, "/chat/completions"),
    rule(POST, "/responses"),
    rule(POST, "/v1/messages"),
    rule(POST, "/embeddings"),
];

/// `openrouter.ai`: Goose 1.50.1's OpenRouter provider (decision Q53):
/// chat completions and the model list (`goose-providers` `openrouter`,
/// `api/v1/...`). Not allowed: the key-management API (`/api/v1/keys`,
/// which creates and deletes API keys with a provisioning key), the
/// credits, activity and account endpoints and the web pages.
const OPENROUTER: &[Rule] = &[
    rule(POST, "/api/v1/chat/completions"),
    rule(GET, "/api/v1/models"),
    rule(GET, "/api/v1/models/**"),
];

/// Alibaba Model Studio's (DashScope's) regional hosts: Qwen Code 0.23.4 in
/// its `openai` (and `openai-responses`) auth type against
/// `/compatible-mode/v1` (decision Q54): chat completions, Responses,
/// embeddings and models. Not allowed: the native DashScope API
/// (`/api/v1/...`: applications, files, fine-tuning, workspaces) and the
/// console.
const DASHSCOPE_COMPATIBLE: &[Rule] = &[
    rule(POST, "/compatible-mode/v1/chat/completions"),
    rule(POST, "/compatible-mode/v1/responses"),
    rule(POST, "/compatible-mode/v1/embeddings"),
    rule(GET, "/compatible-mode/v1/models"),
];

/// The Qwen Coding Plan's hosts (`coding[-intl].dashscope.aliyuncs.com`):
/// Qwen Code 0.23.4's Coding Plan base URL is `/v1` (decision Q54).
const DASHSCOPE_CODING: &[Rule] = &[
    rule(POST, "/v1/chat/completions"),
    rule(POST, "/v1/responses"),
    rule(POST, "/v1/embeddings"),
    rule(GET, "/v1/models"),
];

/// `ampcode.com`: Amp 0.0.1792022479. Observed in the real-binary runs:
/// `POST /api/internal`, `POST /api/thread-actors`, `POST /api/telemetry`,
/// `GET /actors/metadata`. From the binary: thread actors and the per-user
/// actor credentials the thread gateway needs, thread lookups and diff
/// captures, attachments, and the thread gateway itself (`/actors`, its
/// WebSocket `/actors/gateway/...`). `/api/internal` is further narrowed to
/// [`AMP_INTERNAL_METHODS`]. Not allowed: `/api/auth/...` (CLI login
/// redemption, which mints a token, and OAuth logout, which would revoke the
/// held login), the settings and key-management pages.
const AMP: &[Rule] = &[
    rule(POST, "/api/internal"),
    rule(POST, "/api/telemetry"),
    rule(POST, "/api/thread-actors"),
    rule(POST, "/api/thread-actors/*"),
    rule(POST, "/api/user-actor-credentials"),
    rule(GET, "/api/threads/find"),
    rule(GET, "/api/threads/*/diff-captures/latest"),
    rule(GET, "/api/threads/*/diff-captures/blob/*/raw"),
    rule(POST, "/api/attachments/resumable"),
    rule(PUT, "/api/attachments/upload-proxy"),
    rule(GET, "/user-content/attachments/**"),
    rule(GET, "/user-content/temporary-files/**"),
    rule(GET, "/attachments/**"),
    rule(GET, "/actors/metadata"),
    rule(GET | POST | PUT | DELETE, "/actors"),
    rule(GET, "/actors/gateway/**"),
];

/// The `/api/internal` methods Amp 0.0.1792022479 calls for a session: its
/// identity and notices, model catalog, modes, plugins and skills, its
/// threads (list, read, metadata, labels, archive, messages), its tools (web
/// search, page extraction, MCP apps), balance display and reports. Of the
/// 117 methods the binary calls, the others mint or reveal credentials
/// (`createGitAccessToken`, `getGitHubGitAccessToken`, `mintPortalLoginURL`,
/// `createModelProviderKey`, `setEnvVarSecret`, `getEnvironmentVariable`,
/// `getSecretFingerprints`, `signCommit`, ...) or manage the account
/// (projects, apps and deployments, custom domains, automations, provider
/// keys, remote executors, thread deletion).
pub const AMP_INTERNAL_METHODS: &[&str] = &[
    "addThreadLabels",
    "archiveThread",
    "extractWebPageContent",
    "getAgentModelCatalog",
    "getDictationVocabulary",
    "getThreadInitialTranscriptPage",
    "getThreadLabels",
    "getThreadMessagesPage",
    "getThreadMeta",
    "getThreadProject",
    "getThreadTail",
    "getThreadTranscriptPage",
    "getUserInfo",
    "listAccessibleProjects",
    "listAgentModes",
    "listGlobalPluginRepositories",
    "listGlobalSkillRepositories",
    "listThreads",
    "loadPlugins",
    "loadSkills",
    "logNewsCardAction",
    "logNoticeAction",
    "logSplashDispatchAction",
    "mcpAppCallTool",
    "mcpAppReadResource",
    "mcpListAccountServers",
    "newsCard",
    "notices",
    "readPluginSkillReference",
    "recordCLISignIn",
    "resolveProjectByRepositoryURLs",
    "sendMessageToThread",
    "sendReport",
    "setThreadLabels",
    "setThreadMeta",
    "splashDispatch",
    "threadDisplayCostInfo",
    "updateThread",
    "userDisplayBalanceInfo",
    "webSearch2",
];

/// `api2.cursor.sh`: `cursor-agent` 2026.10.14's Connect RPC calls for a
/// session: the agent run itself, models, server configuration, analytics,
/// and the dashboard reads it makes at start (identity, plan, usage, team
/// hooks and commands, skills, plugin listings). Not allowed:
/// `/auth/...` (`/auth/exchange_user_api_key` turns an API key into an
/// access token, `/auth/poll` hands over a login), every key, token and
/// secret method (`CreateUserApiKey`, `MintAgentStoreToken`,
/// `GetGithubAccessTokenForRepos`, ...), plugin installs, background
/// composers and automations. The API-key exchange of a session served a
/// Cursor account is answered by the proxy itself with a placeholder token
/// and never forwarded (decision Q45, `super::injection`).
const CURSOR: &[Rule] = &[
    rule(POST, "/agent.v1.AgentService/Run"),
    // The agent run over HTTP/1.1 (`network.useHttp1ForAgent`, which a
    // remote-mode launch sets, decision Q45): a server stream plus the
    // client's appends.
    rule(POST, "/agent.v1.AgentService/RunSSE"),
    rule(POST, "/aiserver.v1.BidiService/BidiAppend"),
    rule(POST, "/agent.v1.AgentService/NameAgent"),
    rule(POST, "/agent.v1.AgentService/GetUsableModels"),
    rule(POST, "/agent.v1.AgentService/GetDefaultModelForCli"),
    rule(POST, "/aiserver.v1.AiService/AvailableModels"),
    rule(POST, "/aiserver.v1.AiService/GetUsableModels"),
    rule(POST, "/aiserver.v1.AiService/GetDefaultModelForCli"),
    rule(POST, "/aiserver.v1.AiService/NameAgent"),
    rule(POST, "/aiserver.v1.AiService/EvaluatePromptHook"),
    rule(POST, "/aiserver.v1.AiService/ReportCommitAiAnalytics"),
    rule(POST, "/aiserver.v1.ServerConfigService/GetServerConfig"),
    rule(POST, "/aiserver.v1.AnalyticsService/SubmitLogs"),
    rule(POST, "/aiserver.v1.AnalyticsService/IngestConversation"),
    rule(POST, "/aiserver.v1.DashboardService/GetMe"),
    rule(POST, "/aiserver.v1.DashboardService/GetUserOrganizations"),
    rule(POST, "/aiserver.v1.DashboardService/GetHardLimit"),
    rule(POST, "/aiserver.v1.DashboardService/GetCliDownloadUrl"),
    rule(POST, "/aiserver.v1.DashboardService/GetTeamRepos"),
    rule(
        POST,
        "/aiserver.v1.DashboardService/GetTeamReposOrEmptyIfNotInTeam",
    ),
    rule(POST, "/aiserver.v1.DashboardService/GetTeamHooks"),
    rule(POST, "/aiserver.v1.DashboardService/GetTeamCommands"),
    rule(POST, "/aiserver.v1.DashboardService/GetGlobalCommands"),
    rule(POST, "/aiserver.v1.DashboardService/GetTeamAdminSettings"),
    rule(
        POST,
        "/aiserver.v1.DashboardService/GetTeamAdminSettingsOrEmptyIfNotInTeam",
    ),
    rule(POST, "/aiserver.v1.DashboardService/GetCurrentPeriodUsage"),
    rule(POST, "/aiserver.v1.DashboardService/GetPlanInfo"),
    rule(POST, "/aiserver.v1.DashboardService/GetMonthlyBillingCycle"),
    rule(
        POST,
        "/aiserver.v1.DashboardService/GetAggregatedUsageEvents",
    ),
    rule(POST, "/aiserver.v1.DashboardService/GetUserPrivacyMode"),
    rule(POST, "/aiserver.v1.DashboardService/GetManagedSkills"),
    rule(
        POST,
        "/aiserver.v1.DashboardService/GetEffectiveUserPlugins",
    ),
    rule(POST, "/aiserver.v1.DashboardService/ResolvePluginsByRef"),
    rule(POST, "/aiserver.v1.DashboardService/ListMarketplacePlugins"),
    rule(POST, "/aiserver.v1.DashboardService/ListMarketplaces"),
];

/// The allowlists, per injected host. Every host with an injection rule
/// ([`super::injection::has_injection_rule`]) except agy's identity host,
/// whose own rule is stricter ([`super::injection::is_identity_request`]),
/// has one (pinned by a test), so a host gains an injection rule only
/// together with an allowlist.
const POLICIES: &[HostPolicy] = &[
    HostPolicy {
        host: "api.anthropic.com",
        allowed: ANTHROPIC,
        denied: &[],
    },
    HostPolicy {
        host: "api.openai.com",
        allowed: OPENAI,
        denied: &[],
    },
    HostPolicy {
        host: "chatgpt.com",
        allowed: CHATGPT,
        denied: &[],
    },
    HostPolicy {
        host: "api.x.ai",
        allowed: XAI,
        denied: &[],
    },
    HostPolicy {
        host: "cli-chat-proxy.grok.com",
        allowed: GROK_CLI_CHAT_PROXY,
        denied: &[],
    },
    HostPolicy {
        host: "generativelanguage.googleapis.com",
        allowed: GEMINI_API,
        denied: &[],
    },
    HostPolicy {
        host: "cloudcode-pa.googleapis.com",
        allowed: CLOUD_CODE,
        denied: CLOUD_CODE_DENIED,
    },
    HostPolicy {
        host: "daily-cloudcode-pa.googleapis.com",
        allowed: CLOUD_CODE,
        denied: CLOUD_CODE_DENIED,
    },
    HostPolicy {
        host: "businessaicode.googleapis.com",
        allowed: CLOUD_CODE,
        denied: CLOUD_CODE_DENIED,
    },
    HostPolicy {
        host: "aicode.googleapis.com",
        allowed: AICODE,
        denied: AICODE_DENIED,
    },
    HostPolicy {
        host: "opencode.ai",
        allowed: OPENCODE_GATEWAY,
        denied: &[],
    },
    HostPolicy {
        host: "api.githubcopilot.com",
        allowed: GITHUB_COPILOT,
        denied: &[],
    },
    HostPolicy {
        host: "ampcode.com",
        allowed: AMP,
        denied: &[],
    },
    HostPolicy {
        host: "openrouter.ai",
        allowed: OPENROUTER,
        denied: &[],
    },
    HostPolicy {
        host: "dashscope.aliyuncs.com",
        allowed: DASHSCOPE_COMPATIBLE,
        denied: &[],
    },
    HostPolicy {
        host: "dashscope-intl.aliyuncs.com",
        allowed: DASHSCOPE_COMPATIBLE,
        denied: &[],
    },
    HostPolicy {
        host: "dashscope-us.aliyuncs.com",
        allowed: DASHSCOPE_COMPATIBLE,
        denied: &[],
    },
    HostPolicy {
        host: "coding.dashscope.aliyuncs.com",
        allowed: DASHSCOPE_CODING,
        denied: &[],
    },
    HostPolicy {
        host: "coding-intl.dashscope.aliyuncs.com",
        allowed: DASHSCOPE_CODING,
        denied: &[],
    },
    HostPolicy {
        host: "api2.cursor.sh",
        allowed: CURSOR,
        denied: &[],
    },
];

/// Minting and account-management requests on the injected hosts: each
/// turns the presented credential into another credential, reveals one, or
/// changes the account (its keys, members, billing, installed integrations).
/// None is allowed; the tests pin that each is refused. `(host, method,
/// path)`.
pub const KNOWN_MINTING: &[(&str, &str, &str)] = &[
    (
        "api.anthropic.com",
        "POST",
        "/api/oauth/claude_cli/create_api_key",
    ),
    ("api.anthropic.com", "GET", "/api/oauth/claude_cli/roles"),
    ("api.anthropic.com", "POST", "/api/auth/trusted_devices"),
    ("api.anthropic.com", "PATCH", "/api/oauth/account/settings"),
    (
        "api.anthropic.com",
        "PUT",
        "/api/oauth/organizations/00000000-0000-0000-0000-000000000000/overage_spend_limit",
    ),
    (
        "api.anthropic.com",
        "POST",
        "/api/organizations/00000000-0000-0000-0000-000000000000/reset_rate_limits",
    ),
    ("api.anthropic.com", "POST", "/v1/code/auth/refresh"),
    ("api.anthropic.com", "POST", "/v1/organizations/api_keys"),
    ("api.anthropic.com", "POST", "/v1/files"),
    ("api.openai.com", "POST", "/v1/organization/admin_api_keys"),
    (
        "api.openai.com",
        "POST",
        "/v1/organization/projects/proj_x/api_keys",
    ),
    (
        "api.openai.com",
        "POST",
        "/v1/organization/projects/proj_x/service_accounts",
    ),
    ("api.openai.com", "POST", "/v1/realtime/client_secrets"),
    ("api.openai.com", "POST", "/v1/realtime/sessions"),
    ("api.openai.com", "GET", "/dashboard/billing/usage"),
    (
        "chatgpt.com",
        "POST",
        "/backend-api/wham/rate-limit-reset-credits/consume",
    ),
    (
        "chatgpt.com",
        "POST",
        "/backend-api/ps/plugins/plugin_x/install",
    ),
    ("chatgpt.com", "POST", "/backend-api/wham/tasks"),
    ("chatgpt.com", "GET", "/api/auth/session"),
    (
        "chatgpt.com",
        "GET",
        "/backend-api/accounts/check/v4-2023-04-27",
    ),
    (
        "chatgpt.com",
        "POST",
        "/backend-api/codex/responses/../../payments/checkout",
    ),
    ("api.x.ai", "POST", "/v1/api-key"),
    ("cli-chat-proxy.grok.com", "POST", "/v1/api-key"),
    ("opencode.ai", "POST", "/console/auth/device/token"),
    ("opencode.ai", "GET", "/console/api/user"),
    ("api.githubcopilot.com", "GET", "/copilot_internal/v2/token"),
    // G9 (Q55): the GitHub MCP server acts on the account's repositories
    // with its token; remote agent sessions start work on the account.
    ("api.githubcopilot.com", "POST", "/mcp"),
    ("api.githubcopilot.com", "POST", "/mcp/readonly"),
    ("api.githubcopilot.com", "POST", "/agents/sessions"),
    // G9 (Q53): OpenRouter's key-management API.
    ("openrouter.ai", "POST", "/api/v1/keys"),
    ("openrouter.ai", "GET", "/api/v1/credits"),
    // G9 (Q54): DashScope's native API (applications, files).
    ("dashscope.aliyuncs.com", "POST", "/api/v1/files"),
    ("coding.dashscope.aliyuncs.com", "POST", "/api/v1/files"),
    ("ampcode.com", "POST", "/api/auth/cli-redeem"),
    ("ampcode.com", "POST", "/api/auth/oauth-logout"),
    ("api2.cursor.sh", "POST", "/auth/exchange_user_api_key"),
    ("api2.cursor.sh", "GET", "/auth/poll"),
    (
        "api2.cursor.sh",
        "POST",
        "/aiserver.v1.DashboardService/CreateUserApiKey",
    ),
    (
        "api2.cursor.sh",
        "POST",
        "/aiserver.v1.AgentStoreService/MintAgentStoreToken",
    ),
    (
        "cloudcode-pa.googleapis.com",
        "POST",
        "/v1internal:getBundleWriteMint",
    ),
    (
        "cloudcode-pa.googleapis.com",
        "POST",
        "/v1internal:revokeAuthorizedDevice",
    ),
    (
        "aicode.googleapis.com",
        "POST",
        "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/GeneratePluginAccessToken",
    ),
    (
        "aicode.googleapis.com",
        "POST",
        "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/SaveUserCredential",
    ),
    (
        "aicode.googleapis.com",
        "POST",
        "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/DeleteUserCredential",
    ),
    (
        "aicode.googleapis.com",
        "POST",
        "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/RenewTriggerCredentials",
    ),
    (
        "aicode.googleapis.com",
        "POST",
        "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/SetUserAccountSettings",
    ),
    (
        "aicode.googleapis.com",
        "POST",
        "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/DeleteAllUserData",
    ),
    (
        "aicode.googleapis.com",
        "POST",
        "/google.gca.aicode.v1main.ManagementService/UpdateUserSettings",
    ),
    (
        "aicode.googleapis.com",
        "POST",
        "/google.gca.aicode.v1main.PredictionService/ClaimBankedQuotaReset",
    ),
    (
        "generativelanguage.googleapis.com",
        "POST",
        "/upload/v1beta/files",
    ),
];

/// Amp `/api/internal` methods that mint or reveal a credential: none is on
/// [`AMP_INTERNAL_METHODS`]; the tests pin that each is refused.
pub const KNOWN_MINTING_AMP_METHODS: &[&str] = &[
    "createAccessToken",
    "createGitAccessToken",
    "getGitHubGitAccessToken",
    "mintPortalLoginURL",
    "createModelProviderKey",
    "setModelProviderKeySecret",
    "createExternalAPIOAuthClient",
    "getEnvironmentVariable",
    "setEnvVarSecret",
    "getSecretFingerprints",
    "getClaudeCodeActorCredentials",
    "mcpGetAccessToken",
    "issueNamespaceTenantToken",
    "getTunnelCredentials",
    "signCommit",
];

/// Whether `segment` (one request path segment) matches `pattern` (one
/// pattern segment, module documentation "Matching").
fn segment_matches(pattern: &str, segment: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == segment,
        Some((prefix, suffix)) => {
            segment.len() > prefix.len() + suffix.len()
                && segment.starts_with(prefix)
                && segment.ends_with(suffix)
                && segment[prefix.len()..segment.len() - suffix.len()]
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._~-".contains(&byte))
        }
    }
}

/// Whether `path` can be matched at all: `/`, or absolute with no empty
/// segment (`//`, a trailing `/`), no dot segment and nothing a server could
/// decode into another path.
fn is_plain_path(path: &str) -> bool {
    if path == "/" {
        return true;
    }
    path.starts_with('/')
        && !path.contains(['%', '\\', ';'])
        && path[1..]
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

/// Whether the plain `path` matches `pattern`.
fn path_matches(pattern: &str, path: &str) -> bool {
    let mut patterns = pattern.split('/').peekable();
    let mut segments = path.split('/');
    loop {
        match (patterns.next(), segments.next()) {
            (None, None) => return true,
            // `**` is only ever a final pattern segment: one or more further
            // segments, all plain (checked by `is_plain_path`).
            (Some("**"), Some(_)) if patterns.peek().is_none() => return true,
            (Some(pattern), Some(segment)) if segment_matches(pattern, segment) => {}
            _ => return false,
        }
    }
}

fn matches_any(rules: &[Rule], bit: u8, path: &str) -> bool {
    rules
        .iter()
        .any(|rule| rule.methods & bit != 0 && path_matches(rule.pattern, path))
}

/// Whether a request with `method` to `path` on `host` may carry the proxy's
/// credential. `false` for a host without an allowlist.
pub fn is_allowed(host: &str, method: &str, path: &str) -> bool {
    let host = crate::mitm::normalize_host(host);
    let Some(policy) = POLICIES.iter().find(|policy| policy.host == host) else {
        return false;
    };
    let bit = method_bit(method);
    bit != 0
        && is_plain_path(path)
        && matches_any(policy.allowed, bit, path)
        && !matches_any(policy.denied, bit, path)
}

/// Whether `host` has an allowlist.
pub fn has_policy(host: &str) -> bool {
    let host = crate::mitm::normalize_host(host);
    POLICIES.iter().any(|policy| policy.host == host)
}

/// Whether [`rpc_allowed`] decides a request to `host`'s `path` by its body
/// (Amp's `/api/internal`). Such a request is read whole before it is
/// decided and forwarded, never streamed upstream as it arrives: the MITM
/// streams a gRPC request's body only where this is `false`
/// (`crate::mitm`, `handle_h2_request`; RLP-AREQ9).
pub fn rpc_reads_body(host: &str, path: &str) -> bool {
    crate::mitm::normalize_host(host) == ah_domain_types::REMOTE_PROXY_AMP_HOST
        && path == "/api/internal"
}

/// For a request whose path [`is_allowed`], whether the operation it names
/// in its query or body is allowed too: on Amp's `POST /api/internal`, the
/// method named first in the query (`?getUserInfo`, `?getUserInfo&...`),
/// every other bare name in the query (a server that read another one must
/// not find a minting method there) and the body's `"method"`, each when
/// present, must all be on [`AMP_INTERNAL_METHODS`], and the query's first
/// part or the body must name one. A body that is not a JSON object, names
/// its method twice (JSON parsers disagree on which of two duplicate keys
/// wins) or names a non-string method is refused. Every other request names
/// no operation beyond its path: `true`.
pub fn rpc_allowed(host: &str, path: &str, query: Option<&str>, body: &[u8]) -> bool {
    if !rpc_reads_body(host, path) {
        return true;
    }
    let allowed = |name: &str| AMP_INTERNAL_METHODS.contains(&name);
    let mut parts = query.unwrap_or("").split('&');
    let from_query = parts
        .next()
        .map(|first| first.split('=').next().unwrap_or(first))
        .filter(|name| !name.is_empty());
    if from_query.is_some_and(|name| !allowed(name))
        || parts.any(|part| !part.is_empty() && !part.contains('=') && !allowed(part))
    {
        return false;
    }
    let from_body = if body.iter().all(u8::is_ascii_whitespace) {
        // An empty body names nothing.
        None
    } else {
        match body_method(body) {
            Some(method) => method,
            None => return false,
        }
    };
    if from_body.as_deref().is_some_and(|name| !allowed(name)) {
        return false;
    }
    from_query.is_some() || from_body.is_some()
}

/// The `"method"` of an `/api/internal` JSON body: `Some(None)` for an
/// object without one, `Some(Some(name))` for an object with exactly one
/// string `"method"`, `None` for anything else ([`rpc_allowed`]).
fn body_method(body: &[u8]) -> Option<Option<String>> {
    /// The values of an object's top-level `"method"` keys, every one as
    /// written (`serde_json::Map` would keep only the last of two
    /// duplicates, which is not what every server's parser keeps).
    struct Methods(Vec<serde_json::Value>);
    impl<'de> serde::Deserialize<'de> for Methods {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct Visitor;
            impl<'de> serde::de::Visitor<'de> for Visitor {
                type Value = Methods;
                fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                    formatter.write_str("a JSON object")
                }
                fn visit_map<A: serde::de::MapAccess<'de>>(
                    self,
                    mut map: A,
                ) -> Result<Methods, A::Error> {
                    let mut methods = Vec::new();
                    while let Some(key) = map.next_key::<String>()? {
                        if key == "method" {
                            methods.push(map.next_value::<serde_json::Value>()?);
                        } else {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                    Ok(Methods(methods))
                }
            }
            deserializer.deserialize_map(Visitor)
        }
    }
    let Methods(mut methods) = serde_json::from_slice::<Methods>(body).ok()?;
    match (methods.pop(), methods.is_empty()) {
        (None, _) => Some(None),
        (Some(serde_json::Value::String(name)), true) => Some(Some(name)),
        // A non-string method, or a method named twice.
        _ => None,
    }
}

/// Request headers that ask a server to treat a request as another method
/// (Google's API front ends honour `X-HTTP-Method-Override`, as do many web
/// frameworks): a `GET` the allowlist admits must not become a `PATCH` or a
/// `DELETE` upstream, so a request carrying one is refused on every injected
/// host. No agent the proxy serves sends them.
const METHOD_OVERRIDE_HEADERS: &[&str] = &[
    "x-http-method-override",
    "x-http-method",
    "x-method-override",
];

/// Whether `headers` ask for another method ([`METHOD_OVERRIDE_HEADERS`]).
pub fn overrides_method(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(name, _)| {
        METHOD_OVERRIDE_HEADERS
            .iter()
            .any(|override_name| name.eq_ignore_ascii_case(override_name))
    })
}

/// Why a request an agent makes is refused on purpose, and what the
/// operator can do instead: `(host, method, path, hint)`.
const REFUSAL_HINTS: &[(&str, &str, &str, &str)] = &[(
    "api2.cursor.sh",
    "POST",
    "/auth/exchange_user_api_key",
    "the remote LLM proxy answers cursor-agent's API-key exchange itself, with a placeholder \
     token, for a session served a Cursor account, and never forwards it \
     (specs/Remote-LLM-Proxy-Cursor.md); launch cursor-agent with `--agent cursor-cli` so the \
     session is served a Cursor account",
)];

/// The secret-free JSON body of a [`PATH_REFUSED`] refusal of `method` to
/// `path` on `host`; a request refused on purpose ([`REFUSAL_HINTS`]) also
/// says why and what to do instead.
///
/// Besides `error` and `message`, the body names the refused request
/// (`host`, `method`, `path`; the path without its query, which can carry
/// identifiers), so the agent's error and the operator's report say which
/// request the allowlist lacks (decision Q100). The answer is a definite
/// `403`: grok 1.0.70 ends a turn whose model request is answered so at
/// once ("API error (status 403 Forbidden)", not retried) and carries on
/// past a refused auxiliary request, measured with the real binary.
pub fn refusal_body(host: &str, method: &str, path: &str) -> String {
    let host = crate::mitm::normalize_host(host);
    let method = method.to_ascii_uppercase();
    let mut message = format!(
        "the remote LLM proxy presents its credential on {host} only for the requests the \
         agents it serves make for inference and their sessions; this request ({method} \
         {host}{path}) is not one of them and was not forwarded"
    );
    if let Some((_, _, _, hint)) =
        REFUSAL_HINTS.iter().find(|(hint_host, hint_method, hint_path, _)| {
            *hint_host == host && method.eq_ignore_ascii_case(hint_method) && *hint_path == path
        })
    {
        message.push_str(": ");
        message.push_str(hint);
    }
    serde_json::json!({
        "error": PATH_REFUSED,
        "message": message,
        "host": host,
        "method": method,
        "path": path,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_patterns_match_one_plain_segment() {
        assert!(segment_matches("*", "gemini-2.5-pro"));
        assert!(segment_matches(
            "*:streamGenerateContent",
            "gemini-2.5-pro:streamGenerateContent"
        ));
        assert!(segment_matches("v1internal:*", "v1internal:loadCodeAssist"));
        assert!(!segment_matches(
            "*:streamGenerateContent",
            ":streamGenerateContent"
        ));
        assert!(!segment_matches("*:countTokens", "a:b:countTokens"));
        assert!(!segment_matches("*", ""));
        assert!(segment_matches("messages", "messages"));
        assert!(!segment_matches("messages", "Messages"));
    }

    #[test]
    fn only_plain_paths_match() {
        for path in ["/v1/messages", "/v1internal:loadCodeAssist", "/"] {
            assert!(is_plain_path(path), "{path}");
        }
        for path in [
            "",
            "v1/messages",
            "/v1//messages",
            "/v1/messages/",
            "//v1/messages",
            "/v1/messages/%2e%2e/api",
            "/v1/messages;x=1",
            "/v1\\messages",
            "/v1/./messages",
            "/v1/../api/oauth/claude_cli/create_api_key",
        ] {
            assert!(!is_plain_path(path), "{path}");
        }
    }

    #[test]
    fn double_star_matches_one_or_more_final_segments() {
        assert!(path_matches("/actors/gateway/**", "/actors/gateway/a"));
        assert!(path_matches(
            "/actors/gateway/**",
            "/actors/gateway/a@t/b/c"
        ));
        assert!(!path_matches("/actors/gateway/**", "/actors/gateway"));
        assert!(!path_matches("/actors/gateway/**", "/actors/other/a"));
    }

    /// What the real binaries were observed to send is allowed (the
    /// real-binary checks exercise the rest end to end).
    #[test]
    fn observed_requests_are_allowed() {
        for (host, method, path) in [
            ("api.anthropic.com", "POST", "/v1/messages"),
            ("api.anthropic.com", "POST", "/v1/messages/count_tokens"),
            ("api.anthropic.com", "GET", "/api/oauth/profile"),
            ("api.anthropic.com", "GET", "/v1/mcp_servers"),
            ("api.anthropic.com", "GET", "/api/claude_code/settings"),
            ("api.anthropic.com", "GET", "/api/claude_code/policy_limits"),
            ("API.Anthropic.com", "HEAD", "/v1/models"),
            ("chatgpt.com", "POST", "/backend-api/codex/responses"),
            ("chatgpt.com", "GET", "/backend-api/codex/responses"),
            ("chatgpt.com", "GET", "/backend-api/codex/models"),
            ("chatgpt.com", "GET", "/backend-api/wham/accounts/check"),
            ("chatgpt.com", "GET", "/backend-api/wham/settings/user"),
            ("chatgpt.com", "GET", "/backend-api/plugins/featured"),
            ("chatgpt.com", "GET", "/backend-api/ps/plugins/list"),
            ("chatgpt.com", "GET", "/backend-api/ps/plugins/installed"),
            (
                "chatgpt.com",
                "GET",
                "/backend-api/ps/plugins/suggested/codex",
            ),
            ("chatgpt.com", "POST", "/backend-api/ps/mcp"),
            ("api.openai.com", "POST", "/v1/responses"),
            ("api.openai.com", "POST", "/v1/chat/completions"),
            ("cli-chat-proxy.grok.com", "POST", "/v1/responses"),
            ("cli-chat-proxy.grok.com", "GET", "/v1/settings"),
            ("cli-chat-proxy.grok.com", "GET", "/v1/bundle/archive"),
            ("cli-chat-proxy.grok.com", "GET", "/v1/feedback/config"),
            ("cli-chat-proxy.grok.com", "GET", "/v1/user"),
            ("cli-chat-proxy.grok.com", "GET", "/"),
            // Q100: grok 1.0.70's session reports and context snapshot.
            (
                "cli-chat-proxy.grok.com",
                "POST",
                "/v1/sessions/01a184c4-c250-7291-9b42-11061bcafda7/signals",
            ),
            (
                "cli-chat-proxy.grok.com",
                "POST",
                "/v1/sessions/01a184c4-c250-7291-9b42-11061bcafda7/turn-deltas",
            ),
            ("api.x.ai", "POST", "/v1/tokenize-text"),
            ("api.x.ai", "POST", "/v1/responses"),
            ("opencode.ai", "POST", "/zen/v1/responses"),
            // OpenCode 1.19.4's Zen path, one base per protocol.
            ("opencode.ai", "POST", "/inference/openai/v1/responses"),
            ("api.githubcopilot.com", "POST", "/chat/completions"),
            // G9 (Q53-Q55): Goose's OpenRouter provider, Qwen Code on
            // DashScope and the Coding Plan, Copilot CLI's auto model.
            ("openrouter.ai", "POST", "/api/v1/chat/completions"),
            (
                "dashscope.aliyuncs.com",
                "POST",
                "/compatible-mode/v1/chat/completions",
            ),
            (
                "dashscope-intl.aliyuncs.com",
                "GET",
                "/compatible-mode/v1/models",
            ),
            (
                "coding.dashscope.aliyuncs.com",
                "POST",
                "/v1/chat/completions",
            ),
            ("api.githubcopilot.com", "POST", "/models/session"),
            ("ampcode.com", "POST", "/api/internal"),
            ("ampcode.com", "POST", "/api/thread-actors"),
            ("ampcode.com", "POST", "/api/telemetry"),
            ("ampcode.com", "GET", "/actors/metadata"),
            ("ampcode.com", "GET", "/actors/gateway/actor-1@tok/connect"),
            (
                "generativelanguage.googleapis.com",
                "POST",
                "/v1beta/models/gemini-2.5-pro:streamGenerateContent",
            ),
            (
                "cloudcode-pa.googleapis.com",
                "POST",
                "/v1internal:loadCodeAssist",
            ),
            (
                "daily-cloudcode-pa.googleapis.com",
                "POST",
                "/v1internal:streamGenerateContent",
            ),
            ("api2.cursor.sh", "POST", "/agent.v1.AgentService/Run"),
            ("api2.cursor.sh", "POST", "/agent.v1.AgentService/RunSSE"),
            (
                "api2.cursor.sh",
                "POST",
                "/aiserver.v1.BidiService/BidiAppend",
            ),
        ] {
            assert!(is_allowed(host, method, path), "{method} {host}{path}");
        }
    }

    /// RLP-AREQ9: agy's Remote Agents gRPC calls on `aicode.googleapis.com`
    /// are allowed, its other services' writes and every other path are
    /// not; only `POST` is a gRPC call.
    #[test]
    fn aicode_remote_agent_paths_are_allowed_and_the_rest_refused() {
        const HOST: &str = "aicode.googleapis.com";
        assert!(has_policy(HOST));
        for path in [
            "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/CreateProject",
            "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/CreateAgentRemoteSession",
            "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/ListAgentRemoteSessionMessages",
            "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/SendUserCascadeMessage",
            "/google.gca.aicode.v1main.ManagementService/FetchLicenses",
            "/google.gca.aicode.v1main.ManagementService/GetUserInfo",
            "/google.gca.aicode.v1main.PredictionService/GenerateContent",
            "/google.gca.aicode.v1main.PredictionService/StreamGenerateContent",
            "/google.gca.aicode.v1main.PredictionService/FetchQuotaStatus",
            // agy's bidirectional voice and live-input methods (RLP-AREQ9,
            // M3): the MITM streams their request bodies full duplex.
            "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/StreamVoice",
            "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/StreamAudioTranscription",
            "/google.gca.aicode.v1main.PredictionService/BidiGenerateContent",
        ] {
            assert!(is_allowed(HOST, "POST", path), "POST {path}");
            assert!(!is_allowed(HOST, "GET", path), "GET {path}");
        }
        for path in [
            "/google.gca.aicode.v1main.ManagementService/UpdateUserSettings",
            "/google.gca.aicode.v1main.PredictionService/ClaimBankedQuotaReset",
            "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/GeneratePluginAccessToken",
            "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/DeleteAllUserData",
            "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/StartLocalPluginSignIn",
            "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/SaveUserCredential",
            "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/DeleteUserCredential",
            "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/RenewTriggerCredentials",
            "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/CompleteLocalPluginSignIn",
            "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/SetUserAccountSettings",
            // A voice method's name under another service is not admitted.
            "/google.gca.aicode.v1main.ManagementService/StreamVoice",
            // Another service, a nested path, the bare service, a Cloud Code
            // method on the wrong host.
            "/google.gca.aicode.v1main.OtherService/Anything",
            "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/CreateProject/x",
            "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService",
            "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/",
            "/v1internal:loadCodeAssist",
            "/",
        ] {
            assert!(!is_allowed(HOST, "POST", path), "POST {path}");
        }
    }

    /// RLP-AREQ9: Antigravity Remote Control's remote-instance methods pass
    /// every Cloud Code host's policy; the minting, device-revocation,
    /// web-push and settings-write methods stay refused.
    #[test]
    fn cloud_code_remote_control_rpcs_allowed_and_minting_denied() {
        for host in [
            "cloudcode-pa.googleapis.com",
            "daily-cloudcode-pa.googleapis.com",
            "businessaicode.googleapis.com",
        ] {
            for method in ["listInstances", "connectInstance", "proxyCommand"] {
                let path = format!("/v1internal:{method}");
                assert!(is_allowed(host, "POST", &path), "POST {host}{path}");
            }
            for method in [
                "getBundleWriteMint",
                "listAuthorizedDevices",
                "revokeAuthorizedDevice",
                "registerWebPush",
                "setUserSettings",
                "setCodeAssistGlobalUserSetting",
            ] {
                let path = format!("/v1internal:{method}");
                assert!(!is_allowed(host, "POST", &path), "POST {host}{path}");
                assert!(!is_allowed(host, "GET", &path), "GET {host}{path}");
            }
        }
    }

    #[test]
    fn known_minting_and_admin_requests_are_refused() {
        for (host, method, path) in KNOWN_MINTING {
            assert!(has_policy(host), "{host} has an allowlist");
            assert!(!is_allowed(host, method, path), "{method} {host}{path}");
        }
        // A wrong method on an allowed path, and a method no rule admits.
        assert!(!is_allowed("api.anthropic.com", "GET", "/v1/messages"));
        assert!(!is_allowed("api.anthropic.com", "DELETE", "/v1/messages"));
        assert!(!is_allowed("api.anthropic.com", "OPTIONS", "/v1/messages"));
        // A prefix of an allowed path is not allowed, nor an extension of it.
        assert!(!is_allowed("api.anthropic.com", "POST", "/v1"));
        assert!(!is_allowed(
            "api.anthropic.com",
            "POST",
            "/v1/messages/batches"
        ));
        // A host without an allowlist allows nothing.
        assert!(!is_allowed("example.com", "POST", "/v1/messages"));
    }

    /// OpenCode 1.19.4 sends Zen and Go inference to `opencode.ai/inference/...`
    /// (one base per protocol, from its bundled model catalogue), and 1.19.0
    /// to `/zen/v1/...`; both generations pass, and the console's login and
    /// account endpoints still do not.
    #[test]
    fn opencode_inference_paths_of_both_generations_are_allowed() {
        for (method, path) in [
            ("POST", "/inference/openai/v1/responses"),
            ("POST", "/inference/openai/v1/chat/completions"),
            ("GET", "/inference/openai/v1/models"),
            ("POST", "/inference/anthropic/v1/messages"),
            (
                "POST",
                "/inference/google/v1beta/models/gemini-3-pro:generateContent",
            ),
            (
                "POST",
                "/inference/google/v1beta/models/gemini-3-pro:streamGenerateContent",
            ),
            ("POST", "/inference/go/openai/v1/responses"),
            ("POST", "/inference/go/anthropic/v1/messages"),
            (
                "POST",
                "/inference/go/google/v1beta/models/gemini-3-pro:streamGenerateContent",
            ),
            ("POST", "/zen/v1/responses"),
            ("POST", "/zen/go/v1/responses"),
        ] {
            assert!(is_allowed("opencode.ai", method, path), "{method} {path}");
        }
        for (method, path) in [
            // The console: device login, token and account API, and the pages.
            ("POST", "/console/auth/device/code"),
            ("POST", "/console/auth/device/token"),
            ("GET", "/console/api/user"),
            ("GET", "/"),
            ("GET", "/zen"),
            // A wrong method, a prefix, a protocol under another base.
            ("GET", "/inference/openai/v1/responses"),
            ("POST", "/inference/openai/v1"),
            ("POST", "/inference/anthropic/v1/responses"),
            ("POST", "/inference/openai/v1/messages"),
            (
                "POST",
                "/inference/google/v1/models/gemini-3-pro:generateContent",
            ),
        ] {
            assert!(!is_allowed("opencode.ai", method, path), "{method} {path}");
        }
    }

    /// Decision Q104: the claude.ai connector requests Claude Code 2.1.312
    /// makes on a subscription login are allowed exactly; their neighbours,
    /// other methods and paths a `*` could be made to span are not.
    #[test]
    fn claude_subscription_connector_rules_are_exact() {
        let org = "00000000-0000-4000-8000-00000000c1a1";
        for (method, path) in [
            ("POST", "/api/artifacts/mcp".to_string()),
            ("GET", "/api/artifacts/mcp".to_string()),
            ("DELETE", "/api/artifacts/mcp".to_string()),
            ("GET", "/api/frame/contract/latest".to_string()),
            ("HEAD", "/mcp-registry/v0/servers".to_string()),
            ("GET", "/mcp-registry/v0/servers".to_string()),
            (
                "GET",
                format!("/api/oauth/organizations/{org}/referral/eligibility"),
            ),
        ] {
            assert!(
                is_allowed("api.anthropic.com", method, &path),
                "{method} {path}"
            );
        }
        for (method, path) in [
            ("PUT", "/api/artifacts/mcp".to_string()),
            ("PATCH", "/api/artifacts/mcp".to_string()),
            ("POST", "/api/artifacts".to_string()),
            ("POST", "/api/artifacts/mcp/extra".to_string()),
            ("POST", "/api/artifacts/other".to_string()),
            ("GET", "/api/artifacts/mcp/".to_string()),
            ("POST", "/api/frame/contract/latest".to_string()),
            ("GET", "/api/frame/contract/v1".to_string()),
            ("GET", "/api/frame/frames".to_string()),
            ("POST", "/mcp-registry/v0/servers".to_string()),
            ("GET", "/mcp-registry/v0/servers/x".to_string()),
            ("GET", "/mcp-registry/v0".to_string()),
            ("GET", "/mcp-registry/v1/servers".to_string()),
            (
                "POST",
                format!("/api/oauth/organizations/{org}/referral/eligibility"),
            ),
            ("POST", format!("/api/oauth/organizations/{org}/referral")),
            (
                "GET",
                format!("/api/oauth/organizations/{org}/referral/codes"),
            ),
            (
                "GET",
                "/api/oauth/organizations/a/b/referral/eligibility".to_string(),
            ),
            (
                "GET",
                "/api/oauth/organizations//referral/eligibility".to_string(),
            ),
            (
                "GET",
                "/api/oauth/organizations/%2e%2e/referral/eligibility".to_string(),
            ),
            ("GET", "/api/artifacts/%6dcp".to_string()),
        ] {
            assert!(
                !is_allowed("api.anthropic.com", method, &path),
                "{method} {path}"
            );
        }
        // The rules are Anthropic's only.
        assert!(!is_allowed("api.openai.com", "POST", "/api/artifacts/mcp"));
        assert!(!is_allowed(
            "chatgpt.com",
            "GET",
            "/mcp-registry/v0/servers"
        ));
    }

    /// Decision Q100: grok's session reports and its tokenizer are allowed
    /// with their method and shape only; the session service's other
    /// requests, and anything a `*` segment could be made to span, are not.
    #[test]
    fn grok_session_service_and_tokenizer_rules_are_exact() {
        let session = "01a184c4-c250-7291-9b42-11061bcafda7";
        let chat = "cli-chat-proxy.grok.com";
        for (host, method, path) in [
            (chat, "POST", format!("/v1/sessions/{session}/signals")),
            (chat, "POST", format!("/v1/sessions/{session}/turn-deltas")),
            ("api.x.ai", "POST", "/v1/tokenize-text".to_string()),
        ] {
            assert!(is_allowed(host, method, &path), "{method} {host}{path}");
        }
        for (host, method, path) in [
            // Another method on an added path.
            (chat, "GET", format!("/v1/sessions/{session}/signals")),
            (chat, "PUT", format!("/v1/sessions/{session}/turn-deltas")),
            ("api.x.ai", "GET", "/v1/tokenize-text".to_string()),
            // The session service's other requests.
            (chat, "DELETE", format!("/v1/sessions/{session}")),
            (chat, "GET", format!("/v1/sessions/{session}")),
            (chat, "POST", format!("/v1/sessions/{session}/share")),
            (chat, "POST", format!("/v1/sessions/{session}/restore")),
            // No session id, two segments where one is matched, a deeper
            // path, an empty or a dot segment, an encoded slash.
            (chat, "POST", "/v1/sessions/signals".to_string()),
            (chat, "POST", "/v1/sessions//signals".to_string()),
            (chat, "POST", format!("/v1/sessions/a/{session}/signals")),
            (chat, "POST", format!("/v1/sessions/{session}/signals/x")),
            (chat, "POST", "/v1/sessions/../signals".to_string()),
            (chat, "POST", "/v1/sessions/a%2Fb/signals".to_string()),
            // The tokenizer on the wrong host stays as it was (allowed on
            // the chat proxy from the binary), and a longer path is not.
            ("api.x.ai", "POST", "/v1/tokenize-text/batch".to_string()),
            ("api.x.ai", "POST", "/v1/tokenize".to_string()),
            // Nothing new on other providers' hosts.
            ("api.openai.com", "POST", "/v1/tokenize-text".to_string()),
            (
                "chatgpt.com",
                "POST",
                format!("/v1/sessions/{session}/signals"),
            ),
        ] {
            assert!(!is_allowed(host, method, &path), "{method} {host}{path}");
        }
    }

    /// Only Amp's `/api/internal` is decided by its body, so only it must be
    /// read whole before it is forwarded; a gRPC call to aicode (agy's voice
    /// methods included) may be streamed.
    #[test]
    fn only_amp_internal_is_decided_by_its_body() {
        assert!(rpc_reads_body("ampcode.com", "/api/internal"));
        assert!(rpc_reads_body("AmpCode.com.", "/api/internal"));
        assert!(!rpc_reads_body("ampcode.com", "/api/other"));
        assert!(!rpc_reads_body("aicode.googleapis.com", "/api/internal"));
        assert!(!rpc_reads_body(
            "aicode.googleapis.com",
            "/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/StreamVoice"
        ));
    }

    #[test]
    fn amp_internal_methods_are_checked_in_query_and_body() {
        let host = "ampcode.com";
        let path = "/api/internal";
        let body = |method: &str| serde_json::json!({ "method": method }).to_string();
        assert!(rpc_allowed(host, path, Some("getUserInfo"), b""));
        assert!(rpc_allowed(
            host,
            path,
            Some("getUserInfo"),
            body("getUserInfo").as_bytes()
        ));
        assert!(rpc_allowed(
            host,
            path,
            None,
            body("listThreads").as_bytes()
        ));
        assert!(rpc_allowed(host, path, Some("getUserInfo&x=1"), b"  "));
        for minting in KNOWN_MINTING_AMP_METHODS {
            assert!(!AMP_INTERNAL_METHODS.contains(minting), "{minting}");
            assert!(!rpc_allowed(host, path, Some(minting), b""), "{minting}");
            assert!(
                !rpc_allowed(host, path, None, body(minting).as_bytes()),
                "{minting}"
            );
            // The query and the body must agree on an allowed method.
            assert!(
                !rpc_allowed(host, path, Some("getUserInfo"), body(minting).as_bytes()),
                "{minting} in the body"
            );
            assert!(
                !rpc_allowed(host, path, Some(minting), body("getUserInfo").as_bytes()),
                "{minting} in the query"
            );
        }
        assert!(!rpc_allowed(host, path, None, b""), "no method named");
        assert!(
            !rpc_allowed(host, path, Some("x=1"), b"{}"),
            "no method named"
        );
        // A minting name later in the query, a method named twice in the
        // body (parsers disagree on which wins), a batch array.
        assert!(!rpc_allowed(
            host,
            path,
            Some("getUserInfo&createAccessToken"),
            b""
        ));
        for twice in [
            &br#"{"method":"getUserInfo","method":"createAccessToken"}"#[..],
            &br#"{"method":"createAccessToken","method":"getUserInfo"}"#[..],
        ] {
            assert!(!rpc_allowed(host, path, Some("getUserInfo"), twice));
        }
        assert!(!rpc_allowed(
            host,
            path,
            Some("getUserInfo"),
            br#"[{"method":"createAccessToken"}]"#
        ));
        // An escaped name is the name it decodes to; a nested "method" is
        // not the request's.
        assert!(!rpc_allowed(
            host,
            path,
            Some("getUserInfo"),
            br#"{"method":"createAccessToken"}"#
        ));
        assert!(rpc_allowed(
            host,
            path,
            Some("getUserInfo"),
            br#"{"params":{"method":"x"},"method":"getUserInfo"}"#
        ));
        assert!(!rpc_allowed(host, path, Some("getUserInfo"), b"not json"));
        assert!(!rpc_allowed(
            host,
            path,
            Some("getUserInfo"),
            br#"{"method":1}"#
        ));
        // Other requests name no operation beyond their path.
        assert!(rpc_allowed(host, "/api/telemetry", None, b"{}"));
        assert!(rpc_allowed("api.anthropic.com", path, None, b""));
    }

    #[test]
    fn refusal_body_carries_the_code() {
        let body: serde_json::Value =
            serde_json::from_str(&refusal_body("api.anthropic.com", "POST", "/v1/files"))
                .expect("json");
        assert_eq!(body["error"], PATH_REFUSED);
        assert!(!body["message"].as_str().expect("message").contains("cursor-agent"));
        // The body names the refused request (decision Q100).
        assert_eq!(body["host"], "api.anthropic.com");
        assert_eq!(body["method"], "POST");
        assert_eq!(body["path"], "/v1/files");
        assert!(
            body["message"]
                .as_str()
                .expect("message")
                .contains("(POST api.anthropic.com/v1/files)"),
            "{body}"
        );
        // Cursor's API-key exchange, refused for a session not served a Cursor
        // account, tells the operator why (decision Q45).
        let body: serde_json::Value = serde_json::from_str(&refusal_body(
            "API2.cursor.sh",
            "post",
            "/auth/exchange_user_api_key",
        ))
        .expect("json");
        assert_eq!(body["error"], PATH_REFUSED);
        let message = body["message"].as_str().expect("message");
        assert!(
            message.contains("API-key exchange itself")
                && message.contains("Remote-LLM-Proxy-Cursor"),
            "{message}"
        );
    }

    #[test]
    fn method_override_headers_are_detected() {
        let headers = |name: &str| vec![(name.to_string(), "PATCH".to_string())];
        for name in [
            "X-HTTP-Method-Override",
            "x-http-method",
            "X-Method-Override",
        ] {
            assert!(overrides_method(&headers(name)), "{name}");
        }
        assert!(!overrides_method(&headers("x-api-key")));
        assert!(!overrides_method(&[]));
    }
}

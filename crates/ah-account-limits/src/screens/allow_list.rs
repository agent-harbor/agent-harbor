// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The collection-mode allow-lists (spec § Rank 3, active, "No model
//! quota"; AL-AREQ11).
//!
//! While the agent-screen collector runs an agent, the capture proxy runs in
//! collection mode (`raw-tls-mitm-launch --collection-mode <agent>`) and
//! forwards only the requests listed here for that agent; it answers every
//! other request (a WebSocket upgrade, an inference call, a token refresh, a
//! telemetry call, a `CONNECT` to a host it does not intercept) locally with
//! an error and never contacts the provider. The lists are **default-deny**
//! on purpose: a deny-list of inference paths would miss an inference
//! endpoint a vendor adds. A refused request is counted by host and path
//! template ([`request_path_template`]) so a maintainer can extend a list
//! when an agent version needs a new startup call; the live step of AL19
//! reports what each agent attempts.
//!
//! Each list holds the agent's usage call and nothing else this milestone
//! could confirm from the client source. In particular no token endpoint is
//! listed (Anthropic `/v1/oauth/token`, OpenAI `auth.openai.com/oauth/token`,
//! Google `oauth2.googleapis.com/token`), so an agent cannot rotate a
//! credential during a collection even if it tried.

use ah_domain_types::AgentSoftware;

/// One request the proxy forwards in collection mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AllowedRequest {
    /// The origin host (lower case, no port).
    pub host: &'static str,
    /// The method.
    pub method: &'static str,
    /// The exact path, without a query string.
    pub path: &'static str,
}

/// Claude Code: its usage call, `GET https://api.anthropic.com/api/oauth/usage`
/// (`fetchUtilization` in the Claude Code 2.1.300 bundle; it sends
/// `?at_wall=1&skip_spend=1`, which the query-blind match accepts). `claude -p
/// /usage` reads the plan from the stored credential's `subscriptionType`, so
/// no profile call is listed.
pub const CLAUDE_CODE_ALLOW_LIST: &[AllowedRequest] = &[AllowedRequest {
    host: "api.anthropic.com",
    method: "GET",
    path: "/api/oauth/usage",
}];

/// Codex: the app server's `account/rateLimits/read` calls
/// `BackendClient::get_rate_limits*`, `GET {chatgpt_base_url}/wham/usage`
/// (`third-party/codex/codex-rs/backend-client/src/client.rs`; the base is
/// `https://chatgpt.com/backend-api`, or `chat.openai.com`). The collector
/// asks with `excludeResetCreditDetails`, so the reset-credit detail call is
/// not needed.
pub const CODEX_ALLOW_LIST: &[AllowedRequest] = &[
    AllowedRequest {
        host: "chatgpt.com",
        method: "GET",
        path: "/backend-api/wham/usage",
    },
    AllowedRequest {
        host: "chat.openai.com",
        method: "GET",
        path: "/backend-api/wham/usage",
    },
];

/// Gemini CLI: `loadCodeAssist`, which its OAuth startup (`setupUser`) needs
/// to learn the project and tier, and `retrieveUserQuota`, which `/model`
/// refreshes (`CodeAssistServer` in
/// `third-party/gemini-cli/packages/core/src/code_assist/server.ts`), on the
/// Code Assist hosts the proxy routes.
pub const GEMINI_CLI_ALLOW_LIST: &[AllowedRequest] = &[
    AllowedRequest {
        host: "cloudcode-pa.googleapis.com",
        method: "POST",
        path: "/v1internal:loadCodeAssist",
    },
    AllowedRequest {
        host: "cloudcode-pa.googleapis.com",
        method: "POST",
        path: "/v1internal:retrieveUserQuota",
    },
    AllowedRequest {
        host: "daily-cloudcode-pa.googleapis.com",
        method: "POST",
        path: "/v1internal:loadCodeAssist",
    },
    AllowedRequest {
        host: "daily-cloudcode-pa.googleapis.com",
        method: "POST",
        path: "/v1internal:retrieveUserQuota",
    },
];

/// Codex's Luna Reserve opt-in, `x-openai-codex-luna-reserve: 1`. Codex sends
/// it on its usage GET only from a client that will **apply** the reserve
/// ("Opt in only for clients that can apply Reserve, not for passive account
/// usage readers", `get_rate_limits_with_luna_reserve` in
/// `third-party/codex/codex-rs/backend-client/src/client/rate_limit_resets.rs`),
/// and the backend then records an experiment exposure for the account
/// (`GetAccountRateLimitsParams.supports_luna_reserve` in
/// `app-server-protocol/src/protocol/v2/account.rs`). The Codex TUI sets that
/// opt-in unconditionally (`fetch_account_rate_limits` in
/// `tui/src/app/background_requests.rs`), so the agent-screen collector's
/// `/status` route would send it. No passive reader applies the reserve, so
/// none ever sends it: the API collectors' request builder drops it, and
/// collection mode strips it from what the driven agent sends
/// ([`is_passive_read_opt_in`]; `specs/Credentials-Management.md`
/// `MAS-INV22`; `specs/Account-Limits-Dashboard.md` § Banked resets;
/// milestone AL27).
pub const CODEX_LUNA_RESERVE_HEADER: &str = "x-openai-codex-luna-reserve";

/// The request headers by which a client opts an account in to a provider
/// feature it will act on, which a passive limit read must never send
/// ([`CODEX_LUNA_RESERVE_HEADER`]). Lower case.
pub const PASSIVE_READ_OPT_IN_HEADERS: &[&str] = &[CODEX_LUNA_RESERVE_HEADER];

/// Whether the request header `name` (any case) is one of
/// [`PASSIVE_READ_OPT_IN_HEADERS`]: the API collectors never send it, and
/// collection mode removes it from every request it forwards, whichever
/// agent it runs (the names are vendor-specific, so another agent's request
/// loses nothing). An agent's ordinary session, outside collection mode,
/// keeps it: there the agent is the client that applies the reserve.
pub fn is_passive_read_opt_in(name: &str) -> bool {
    PASSIVE_READ_OPT_IN_HEADERS
        .iter()
        .any(|opt_in| name.eq_ignore_ascii_case(opt_in))
}

/// The collection-mode allow-list of `agent`; `None` for an agent the
/// collector does not run (the proxy refuses collection mode for it).
pub fn collection_allow_list(agent: AgentSoftware) -> Option<&'static [AllowedRequest]> {
    match agent {
        AgentSoftware::Claude => Some(CLAUDE_CODE_ALLOW_LIST),
        AgentSoftware::Codex => Some(CODEX_ALLOW_LIST),
        AgentSoftware::Gemini => Some(GEMINI_CLI_ALLOW_LIST),
        _ => None,
    }
}

/// Whether collection mode for `agent` forwards a `method` request for
/// `target` (an origin-form or absolute-form target) on `host` (any case,
/// with or without a port). The query string is ignored; the path must match
/// exactly.
pub fn collection_allows(agent: AgentSoftware, host: &str, method: &str, target: &str) -> bool {
    let Some(list) = collection_allow_list(agent) else {
        return false;
    };
    let host = host_without_port(host).to_ascii_lowercase();
    let path = target_path(target);
    list.iter().any(|allowed| {
        allowed.host == host && allowed.method.eq_ignore_ascii_case(method) && allowed.path == path
    })
}

/// The template a refused request is counted under: the path without query
/// or fragment, with each segment that looks like an identifier (all digits,
/// a UUID, or 20 or more URL-safe characters with a digit) replaced by
/// `{id}`, at most 96 characters. It never holds a query string, so a key
/// in a `?key=` parameter is never counted.
pub fn request_path_template(target: &str) -> String {
    let path = target_path(target);
    let mut template = String::new();
    for segment in path.split('/').skip(1) {
        template.push('/');
        if looks_like_identifier(segment) {
            template.push_str("{id}");
        } else {
            template.push_str(segment);
        }
    }
    if template.is_empty() {
        template.push('/');
    }
    if template.len() > 96 {
        let mut cut = 96;
        while !template.is_char_boundary(cut) {
            cut -= 1;
        }
        template.truncate(cut);
        template.push('…');
    }
    template
}

fn looks_like_identifier(segment: &str) -> bool {
    let all_digits = !segment.is_empty() && segment.bytes().all(|byte| byte.is_ascii_digit());
    let uuid = segment.len() == 36
        && segment.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        });
    let long_token = segment.len() >= 20
        && segment.bytes().any(|byte| byte.is_ascii_digit())
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    all_digits || uuid || long_token
}

fn host_without_port(host: &str) -> &str {
    match host.rsplit_once(':') {
        Some((name, port)) if !name.ends_with(':') && port.bytes().all(|b| b.is_ascii_digit()) => {
            name
        }
        _ => host,
    }
}

fn target_path(target: &str) -> &str {
    let without_scheme = target
        .strip_prefix("https://")
        .or_else(|| target.strip_prefix("http://"))
        .map(|rest| rest.find('/').map_or("/", |slash| &rest[slash..]));
    let path = without_scheme.unwrap_or(target);
    let end = path.find(['?', '#']).unwrap_or(path.len());
    &path[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_listed_requests_pass() {
        assert!(collection_allows(
            AgentSoftware::Claude,
            "API.Anthropic.com:443",
            "get",
            "/api/oauth/usage?at_wall=1&skip_spend=1"
        ));
        // Inference and the token endpoint are never listed.
        assert!(!collection_allows(
            AgentSoftware::Claude,
            "api.anthropic.com",
            "POST",
            "/v1/messages"
        ));
        assert!(!collection_allows(
            AgentSoftware::Claude,
            "console.anthropic.com",
            "POST",
            "/v1/oauth/token"
        ));
        assert!(!collection_allows(
            AgentSoftware::Codex,
            "chatgpt.com",
            "POST",
            "/backend-api/codex/responses"
        ));
        assert!(!collection_allows(
            AgentSoftware::Codex,
            "auth.openai.com",
            "POST",
            "/oauth/token"
        ));
        assert!(collection_allows(
            AgentSoftware::Gemini,
            "cloudcode-pa.googleapis.com",
            "POST",
            "https://cloudcode-pa.googleapis.com/v1internal:retrieveUserQuota"
        ));
        assert!(!collection_allows(
            AgentSoftware::Gemini,
            "cloudcode-pa.googleapis.com",
            "POST",
            "/v1internal:streamGenerateContent?alt=sse"
        ));
        // The method matters, and so does the agent.
        assert!(!collection_allows(
            AgentSoftware::Claude,
            "api.anthropic.com",
            "POST",
            "/api/oauth/usage"
        ));
        assert!(!collection_allows(
            AgentSoftware::Grok,
            "api.anthropic.com",
            "GET",
            "/api/oauth/usage"
        ));
    }

    /// AL27: the opt-in is recognised in any case, and nothing else is.
    #[test]
    fn the_passive_read_opt_in_is_recognised_in_any_case() {
        assert!(is_passive_read_opt_in("x-openai-codex-luna-reserve"));
        assert!(is_passive_read_opt_in("X-OpenAI-Codex-Luna-Reserve"));
        for other in [
            "authorization",
            "chatgpt-account-id",
            "x-openai-codex-luna",
            "",
        ] {
            assert!(!is_passive_read_opt_in(other), "{other}");
        }
    }

    #[test]
    fn templates_drop_queries_and_identifiers() {
        assert_eq!(
            request_path_template("/v1/messages?beta=true"),
            "/v1/messages"
        );
        assert_eq!(
            request_path_template("/v1/sessions/0123456789abcdef0123/events"),
            "/v1/sessions/{id}/events"
        );
        assert_eq!(
            request_path_template("/v1/x/3f2504e0-4f89-11d3-9a0c-0305e82c3301"),
            "/v1/x/{id}"
        );
        assert_eq!(
            request_path_template("https://host/a/42?key=secret"),
            "/a/{id}"
        );
        assert_eq!(request_path_template(""), "/");
        assert!(request_path_template(&format!("/{}", "a/".repeat(80))).chars().count() <= 97);
    }
}

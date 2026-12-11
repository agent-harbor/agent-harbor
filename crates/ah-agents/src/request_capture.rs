// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whether a launch runs under transparent LLM request capture.
//!
//! Transparent capture wraps the agent in `llm-api-proxy raw-tls-mitm-launch`,
//! which observes the agent's provider traffic for the AHR. It is **on by
//! default** for every monitored launch, and the decision is made in one place,
//! [`transparent_request_capture_enabled`], for every entry point that needs
//! it: `ah agent start` (which builds the wrapper), the direct launchers (which
//! reach it through `ah agent start`), and the Grok adapter (which moves an
//! API-key launch to a capture-routed origin only when capture runs).
//!
//! The rules, in the order they apply
//! (`specs/LLM-Request-Capture.md` § "When capture runs: the default and the
//! opt-outs"):
//!
//! 1. Monitoring disabled (`--no-monitoring`): no capture.
//! 2. Already inside a captured session (`AH_REQUEST_CAPTURE_ACTIVE=1`, set by
//!    the wrapper on its child): no capture, the outer proxy already sees the
//!    traffic.
//! 3. The capture wrapper is how the launch reaches its endpoint at all
//!    (AntiGravity with `--llm-api`): capture.
//! 4. `AH_REQUEST_CAPTURE` is `0`/`false`/`no`/`off`: no capture.
//! 5. Otherwise, the default: capture, unless the launch's endpoint is an
//!    Agent Harbor LLM API proxy (`--llm-api-proxy-url`), which captures the
//!    traffic itself. A launch that points the agent at an endpoint of its own
//!    (`--llm-api`, or the agent's base-URL variable, see
//!    [`provider_endpoint_env_vars`]) is captured like any other, and the
//!    wrapper forwards its traffic to that endpoint (HL24, operator decision
//!    of 2026-12-03). `AH_REQUEST_CAPTURE` set to `1`/`true`/`yes`/`on`/
//!    `required` names this default; it changes no outcome.
//!
//! Nothing here adds a flag or a variable: `--no-monitoring`,
//! `AH_REQUEST_CAPTURE` and `AH_REQUEST_CAPTURE_ACTIVE` all predate it.

use ah_domain_types::AgentSoftware;

/// The developer override that disables or requires transparent capture.
pub const REQUEST_CAPTURE_ENV: &str = "AH_REQUEST_CAPTURE";

/// Set to `1` by the capture wrapper on the agent it launches, so a launch
/// made from inside a captured session is not wrapped a second time.
pub const REQUEST_CAPTURE_ACTIVE_ENV: &str = "AH_REQUEST_CAPTURE_ACTIVE";

/// The variable through which a launch hands the union of its connectors'
/// department `shield_patterns` (`\x1f`-separated registry names) to the
/// session's LLM proxy, read when the capture wrapper's command line is built
/// (Department SaaS Connectors M7f; `ah-cli`'s `secret_shielding_launch_args`
/// and `extensions_launch::export_department_shield_patterns`).
pub const SHIELD_DEPARTMENT_PATTERNS_ENV: &str = "AH_SHIELD_DEPARTMENT_PATTERNS";

/// The department pattern names a launch exported in
/// [`SHIELD_DEPARTMENT_PATTERNS_ENV`], read through `env`; empty when none.
pub fn exported_department_shield_patterns(env: impl Fn(&str) -> Option<String>) -> Vec<String> {
    env(SHIELD_DEPARTMENT_PATTERNS_ENV)
        .map(|raw| {
            raw.split('\u{1f}')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Refuse to `exec` an agent directly while department shield patterns are
/// exported (Department SaaS Connectors M7f, operator decision E: a launch
/// whose LLM traffic bypasses the shielding proxy is refused).
///
/// The patterns run only in the `llm-api-proxy` capture wrapper. An agent
/// that replaces the launcher's process image ([`crate::AgentExecutor::exec`])
/// has no wrapper around it, so its connectors' data would reach the provider
/// untokenized. The launcher normally refuses such a launch earlier, from its
/// own resolution; this is the backstop at the one boundary every unwrapped
/// launch crosses, and the only check for patterns the launch did not resolve
/// itself (the connectors a REST server's task launch hands over).
pub fn refuse_unwrapped_exec_with_department_shield_patterns(
    env: impl Fn(&str) -> Option<String>,
) -> Result<(), String> {
    let patterns = exported_department_shield_patterns(env);
    if patterns.is_empty() {
        return Ok(());
    }
    Err(format!(
        "refusing to launch: this launch's connectors declare shield_patterns {patterns:?}, \
         which run in the session's LLM proxy, but transparent request capture is off for this \
         launch, so the agent would run with no llm-api-proxy around it; the connectors' data \
         would reach the provider untokenized"
    ))
}

/// What `AH_REQUEST_CAPTURE` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestCaptureSetting {
    /// Unset, empty, or a value that is neither an opt-out nor a requirement:
    /// the default applies.
    Default,
    /// `1`, `true`, `yes`, `on` or `required`: names the default explicitly
    /// (specs/LLM-Request-Capture.md § "When capture runs"); it wraps exactly
    /// the launches the default wraps.
    Required,
    /// `0`, `false`, `no` or `off`: no capture, monitoring otherwise on.
    Disabled,
}

impl RequestCaptureSetting {
    /// Classify an `AH_REQUEST_CAPTURE` value. Case and surrounding
    /// whitespace are ignored.
    pub fn from_value(value: Option<&str>) -> Self {
        let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
            return Self::Default;
        };
        match value.to_ascii_lowercase().as_str() {
            "0" | "false" | "no" | "off" => Self::Disabled,
            "1" | "true" | "yes" | "on" | "required" => Self::Required,
            _ => Self::Default,
        }
    }

    /// Read `AH_REQUEST_CAPTURE` through `env`.
    pub fn from_env(env: impl Fn(&str) -> Option<String>) -> Self {
        Self::from_value(env(REQUEST_CAPTURE_ENV).as_deref())
    }
}

/// Whether `env` shows that this launch already runs inside a capture
/// wrapper ([`REQUEST_CAPTURE_ACTIVE_ENV`] is `1`).
pub fn request_capture_nested(env: impl Fn(&str) -> Option<String>) -> bool {
    env(REQUEST_CAPTURE_ACTIVE_ENV).is_some_and(|value| value.trim() == "1")
}

/// The facts about one launch that the capture decision depends on, apart
/// from the environment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CaptureLaunch {
    /// Monitoring is on (no `--no-monitoring`).
    pub monitoring_enabled: bool,
    /// The capture wrapper is the launch's only route to its endpoint
    /// (AntiGravity with `--llm-api`, which has no base-URL override). Such a
    /// launch is wrapped whatever `AH_REQUEST_CAPTURE` says.
    pub capture_is_the_route: bool,
    /// The launch's endpoint is an Agent Harbor LLM API proxy
    /// (`--llm-api-proxy-url`), which captures the traffic itself, so the
    /// launch is not wrapped. An endpoint of the launch's own (`--llm-api`,
    /// a base-URL variable) is not this: such a launch is captured.
    pub endpoint_is_agent_harbor_proxy: bool,
}

/// The one predicate deciding whether a launch is wrapped with transparent
/// request capture. `env` looks up an environment variable: the process
/// environment for `ah agent start`, the launch configuration first for an
/// adapter. See the module documentation for the rules.
pub fn transparent_request_capture_enabled(
    launch: CaptureLaunch,
    env: impl Fn(&str) -> Option<String>,
) -> bool {
    if !launch.monitoring_enabled || request_capture_nested(&env) {
        return false;
    }
    if launch.capture_is_the_route {
        return true;
    }
    match RequestCaptureSetting::from_env(&env) {
        RequestCaptureSetting::Disabled => false,
        RequestCaptureSetting::Required | RequestCaptureSetting::Default => {
            !launch.endpoint_is_agent_harbor_proxy
        }
    }
}

/// [`transparent_request_capture_enabled`] against the process environment.
pub fn transparent_request_capture_enabled_in_process_env(launch: CaptureLaunch) -> bool {
    transparent_request_capture_enabled(launch, process_env)
}

/// The variables through which `agent` is pointed at a provider endpoint
/// other than its production one. Each is one the agent's adapter sets for a
/// custom API server, so a value in the launch environment means the operator
/// chose the endpoint.
pub fn provider_endpoint_env_vars(agent: AgentSoftware) -> &'static [&'static str] {
    match agent {
        AgentSoftware::Claude => &["ANTHROPIC_BASE_URL"],
        AgentSoftware::Codex | AgentSoftware::CloudCodex => {
            &["OPENAI_BASE_URL", "OPENAI_API_BASE", "CODEX_API_BASE"]
        }
        AgentSoftware::Opencode | AgentSoftware::Qwen => &["OPENAI_BASE_URL"],
        AgentSoftware::Gemini => &["GOOGLE_GEMINI_BASE_URL"],
        AgentSoftware::Grok => &[
            "GROK_CLI_CHAT_PROXY_BASE_URL",
            "GROK_API_BASE_URL",
            "GROK_MODELS_BASE_URL",
        ],
        AgentSoftware::CursorCli => &["CURSOR_API_ENDPOINT"],
        AgentSoftware::Copilot => &["COPILOT_PROVIDER_BASE_URL"],
        AgentSoftware::AntiGravity => &["AGY_API_BASE_URL"],
        AgentSoftware::Amp => &["AMP_URL"],
        AgentSoftware::Goose => &["OPENAI_HOST"],
        // Muse has no base-URL variable: its endpoint moves only with
        // `--base-url` or `-c endpoint_transport.base_url=…`
        // (specs/3rd-Party-Agents/Muse.md, "Monitoring transport policy").
        // ZCode has none either: its model endpoint is the `baseUrl` of a
        // provider in `~/.zcode/v2/provider_config.json`
        // (specs/3rd-Party-Agents/Zai-ZCode.md § Credentials).
        // MiniMax Code reads its endpoint from a `config.yaml` custom
        // provider's `options.baseURL`, not a variable
        // (specs/3rd-Party-Agents/MiniMax-Code.md § Credentials).
        AgentSoftware::Muse
        | AgentSoftware::Zcode
        | AgentSoftware::MinimaxCode
        | AgentSoftware::Cursor
        | AgentSoftware::Antigravity
        | AgentSoftware::Acp
        | AgentSoftware::CloudCopilot
        | AgentSoftware::CloudCursor
        | AgentSoftware::CloudJules => &[],
    }
}

/// Whether `env` sets one of `agent`'s base-URL variables to a non-empty
/// value ([`provider_endpoint_env_vars`]).
pub fn provider_endpoint_overridden_in_env(
    agent: AgentSoftware,
    env: impl Fn(&str) -> Option<String>,
) -> bool {
    provider_endpoint_env_vars(agent)
        .iter()
        .any(|key| env(key).is_some_and(|value| !value.trim().is_empty()))
}

/// A process environment lookup in the shape the functions above take.
pub fn process_env(key: &str) -> Option<String> {
    std::env::var(key).ok()
}

#[cfg(test)]
mod tests {
    /// M7f: the exec backstop refuses while department patterns are exported,
    /// naming them, and allows an exec when none is (unset, empty, or only
    /// separators).
    #[test]
    fn an_unwrapped_exec_is_refused_while_department_patterns_are_exported() {
        use super::{
            SHIELD_DEPARTMENT_PATTERNS_ENV, refuse_unwrapped_exec_with_department_shield_patterns,
        };
        let with = |value: Option<&str>| {
            let value = value.map(str::to_string);
            move |key: &str| {
                (key == SHIELD_DEPARTMENT_PATTERNS_ENV).then(|| value.clone()).flatten()
            }
        };
        let refusal = refuse_unwrapped_exec_with_department_shield_patterns(with(Some(
            "iban\u{1f}routing_number",
        )))
        .expect_err("exported patterns refuse a raw exec");
        assert!(
            refusal.contains("shield_patterns [\"iban\", \"routing_number\"]")
                && refusal.contains("transparent request capture is off"),
            "{refusal}"
        );
        for none in [None, Some(""), Some("\u{1f}")] {
            refuse_unwrapped_exec_with_department_shield_patterns(with(none))
                .unwrap_or_else(|refusal| panic!("{none:?}: {refusal}"));
        }
    }

    use super::*;
    use std::collections::HashMap;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> =
            pairs.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect();
        move |key| map.get(key).cloned()
    }

    const MONITORED: CaptureLaunch = CaptureLaunch {
        monitoring_enabled: true,
        capture_is_the_route: false,
        endpoint_is_agent_harbor_proxy: false,
    };

    #[test]
    #[serial_test::parallel(env)]
    fn setting_classifies_every_documented_spelling() {
        for value in ["0", "false", "FALSE", " no ", "Off"] {
            assert_eq!(
                RequestCaptureSetting::from_value(Some(value)),
                RequestCaptureSetting::Disabled,
                "{value:?}"
            );
        }
        for value in ["1", "true", "Yes", "on", "required", " REQUIRED "] {
            assert_eq!(
                RequestCaptureSetting::from_value(Some(value)),
                RequestCaptureSetting::Required,
                "{value:?}"
            );
        }
        for value in [None, Some(""), Some("  "), Some("maybe"), Some("2")] {
            assert_eq!(
                RequestCaptureSetting::from_value(value),
                RequestCaptureSetting::Default,
                "{value:?}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn capture_is_on_by_default_and_each_rule_applies_in_order() {
        assert!(transparent_request_capture_enabled(MONITORED, env_of(&[])));

        let disabled_monitoring = CaptureLaunch {
            monitoring_enabled: false,
            capture_is_the_route: true,
            ..MONITORED
        };
        assert!(!transparent_request_capture_enabled(
            disabled_monitoring,
            env_of(&[(REQUEST_CAPTURE_ENV, "required")])
        ));

        let nested = env_of(&[
            (REQUEST_CAPTURE_ACTIVE_ENV, "1"),
            (REQUEST_CAPTURE_ENV, "1"),
        ]);
        assert!(!transparent_request_capture_enabled(
            CaptureLaunch {
                capture_is_the_route: true,
                ..MONITORED
            },
            nested
        ));

        let route = CaptureLaunch {
            capture_is_the_route: true,
            ..MONITORED
        };
        assert!(transparent_request_capture_enabled(
            route,
            env_of(&[(REQUEST_CAPTURE_ENV, "0")])
        ));

        assert!(!transparent_request_capture_enabled(
            MONITORED,
            env_of(&[(REQUEST_CAPTURE_ENV, "off")])
        ));

        // `required` names the default; it changes no outcome.
        assert!(transparent_request_capture_enabled(
            MONITORED,
            env_of(&[(REQUEST_CAPTURE_ENV, "required")])
        ));
        // A stale marker value other than `1` is not a nesting marker.
        assert!(transparent_request_capture_enabled(
            MONITORED,
            env_of(&[(REQUEST_CAPTURE_ACTIVE_ENV, "0")])
        ));
    }

    /// HL24 (specs/LLM-Request-Capture.md § "When capture runs": "A launch
    /// with its own endpoint is captured"): a monitored launch is wrapped by
    /// default whether or not it points the agent at an endpoint of its own;
    /// only one given an Agent Harbor LLM API proxy (`--llm-api-proxy-url`)
    /// is not, since that proxy captures the traffic itself, and `required`
    /// does not change that. `--no-monitoring`, `AH_REQUEST_CAPTURE=0` and
    /// the nesting marker still turn capture off.
    #[test]
    #[serial_test::parallel(env)]
    fn a_launch_with_its_own_endpoint_is_captured_by_default() {
        // An own endpoint (`--llm-api`, a base-URL variable) is not an input
        // of the decision at all: the monitored default is captured.
        assert!(transparent_request_capture_enabled(MONITORED, env_of(&[])));
        let agent_harbor_proxy = CaptureLaunch {
            endpoint_is_agent_harbor_proxy: true,
            ..MONITORED
        };
        assert!(!transparent_request_capture_enabled(
            agent_harbor_proxy,
            env_of(&[])
        ));
        assert!(!transparent_request_capture_enabled(
            agent_harbor_proxy,
            env_of(&[(REQUEST_CAPTURE_ENV, "required")])
        ));
        assert!(!transparent_request_capture_enabled(
            CaptureLaunch {
                monitoring_enabled: false,
                ..MONITORED
            },
            env_of(&[])
        ));
        assert!(!transparent_request_capture_enabled(
            MONITORED,
            env_of(&[(REQUEST_CAPTURE_ENV, "0")])
        ));
        assert!(!transparent_request_capture_enabled(
            MONITORED,
            env_of(&[(REQUEST_CAPTURE_ACTIVE_ENV, "1")])
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn provider_endpoint_override_reads_only_the_agents_own_variables() {
        let anthropic = env_of(&[("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")]);
        assert!(provider_endpoint_overridden_in_env(
            AgentSoftware::Claude,
            &anthropic
        ));
        assert!(!provider_endpoint_overridden_in_env(
            AgentSoftware::Codex,
            &anthropic
        ));
        assert!(!provider_endpoint_overridden_in_env(
            AgentSoftware::Claude,
            env_of(&[("ANTHROPIC_BASE_URL", "  ")])
        ));
        assert!(provider_endpoint_overridden_in_env(
            AgentSoftware::Grok,
            env_of(&[("GROK_API_BASE_URL", "http://127.0.0.1:9/v1")])
        ));
        assert!(!provider_endpoint_overridden_in_env(
            AgentSoftware::Goose,
            env_of(&[("OPENAI_BASE_URL", "http://127.0.0.1:9/v1")])
        ));
        assert!(provider_endpoint_overridden_in_env(
            AgentSoftware::Goose,
            env_of(&[("OPENAI_HOST", "http://127.0.0.1:9")])
        ));
    }
}

// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parallel query engine for `ah ask` and `ah research` commands.
//!
//! Fans out questions to multiple providers concurrently using tokio tasks.

use crate::browser_engine::BrowserEngine;
use crate::cloud_coding::{self, ChatContinuation, ProviderResult};
use crate::display_session::DisplaySession;
use crate::provider_discovery::Provider;
use ah_config_types::ask::ThinkingLevel;
use anyhow::Result;
use std::process::Command;
use std::sync::Arc;
use tracing::{debug, warn};

/// Configuration for a parallel query.
#[derive(Debug, Clone)]
pub(crate) struct QueryConfig {
    pub timeout_secs: u64,
    pub stream: bool,
    pub deep_research: bool,
    /// Reasoning/intelligence mode the browser adapter should select before
    /// submitting (e.g. `deep-think` → ChatGPT "Pro Extended"). Sent on every
    /// query because chat UIs persist the last-used mode.
    pub thinking_level: ThinkingLevel,
    /// Whether to continue an existing conversation (by id or most-recent)
    /// instead of starting a fresh chat. Only meaningful for browser-automated
    /// chat services (ignored by local agent CLIs).
    pub continuation: ChatContinuation,
    /// Which browser engine drives the automation (`--browser`). Defaults to the
    /// Electron-hosted browser; `--browser <name|path>` selects a real system
    /// Chromium driven via Playwright. Ignored by local agent CLIs.
    pub browser_engine: BrowserEngine,
    /// When true (`--incognito` / `--temporary`), open a TEMPORARY /
    /// no-memory / no-history conversation so the model neither reads nor
    /// writes cross-conversation memory and the chat is not saved to history.
    /// The automation server selects the provider's temporary-chat start URL.
    /// Ignored by local agent CLIs.
    pub incognito: bool,
    /// When true (`--non-interactive`), a login-acquisition retry never falls
    /// back to an interactive login surface; it fails fast with
    /// `not_authenticated`. Ignored by local agent CLIs.
    pub non_interactive: bool,
    /// The LLM endpoint local agent CLIs are pinned to, and the key they
    /// present to it.
    ///
    /// This is the production credential path: the deployment stands up an
    /// LLM proxy, and every agent it launches is pointed at that proxy through
    /// the agent's own base-URL environment variable — which is why nothing
    /// upstream of here needs to know a provider secret. `None` leaves the
    /// agent on whatever credentials it finds for itself, which is what a
    /// developer running `ah ask` on their own machine wants.
    pub agent_llm_endpoint: Option<AgentLlmEndpoint>,
}

/// An LLM endpoint a local agent CLI is pinned to.
#[derive(Debug, Clone)]
pub(crate) struct AgentLlmEndpoint {
    /// Base URL — the deployment's LLM proxy.
    pub base_url: String,
    /// The key presented to that proxy. The proxy, not the agent, holds the
    /// real provider credential, so this is frequently a placeholder that only
    /// has to satisfy the CLI's "am I configured?" check.
    pub api_key: Option<String>,
}

/// Query multiple providers in parallel and collect results.
///
/// A single `DisplaySession` is created and shared across all parallel
/// provider queries, so only one nested compositor is launched even when
/// fanning out to multiple services.
pub(crate) async fn query_parallel(
    question: &str,
    providers: &[Provider],
    config: &QueryConfig,
) -> Vec<ProviderResult> {
    if providers.is_empty() {
        return Vec::new();
    }

    // Ensure a display is available once, shared across all parallel queries.
    // On headless Linux this launches a nested Wayland compositor.
    let display_session = match DisplaySession::ensure() {
        Ok(session) => Arc::new(session),
        Err(e) => {
            warn!(error = %e, "Failed to ensure display session");
            return providers
                .iter()
                .map(|p| ProviderResult {
                    provider: p.name().to_string(),
                    content: String::new(),
                    model: None,
                    duration_ms: None,
                    error: Some(format!("Display session error: {}", e)),
                    conversation_id: None,
                })
                .collect();
        }
    };

    // For a single provider, run directly (no overhead)
    if providers.len() == 1 {
        let result = query_single(question, &providers[0], config, &display_session).await;
        return vec![result];
    }

    // For multiple providers, fan out via JoinSet
    let mut join_set = tokio::task::JoinSet::new();

    for provider in providers {
        let question = question.to_string();
        let provider = provider.clone();
        let config = config.clone();
        let display_session = Arc::clone(&display_session);

        join_set.spawn(async move {
            query_single(&question, &provider, &config, &display_session).await
        });
    }

    let mut results = Vec::with_capacity(providers.len());
    while let Some(result) = join_set.join_next().await {
        match result {
            Ok(provider_result) => results.push(provider_result),
            Err(e) => {
                warn!(error = %e, "Provider task panicked");
                results.push(ProviderResult {
                    provider: "unknown".to_string(),
                    content: String::new(),
                    model: None,
                    duration_ms: None,
                    error: Some(format!("Task panicked: {}", e)),
                    conversation_id: None,
                });
            }
        }
    }

    results
}

/// Query a single provider.
async fn query_single(
    question: &str,
    provider: &Provider,
    config: &QueryConfig,
    display_session: &Arc<DisplaySession>,
) -> ProviderResult {
    match provider {
        Provider::ChatService { service, profile } => {
            // Use browser automation via Electron RPC
            // Run in a blocking task since ElectronRpcClient uses synchronous I/O
            let service = *service;
            let profile_path = profile.path.clone();
            let question = question.to_string();
            let config = config.clone();
            let display_session = Arc::clone(display_session);

            tokio::task::spawn_blocking(move || {
                cloud_coding::query_chat_service(
                    &question,
                    service,
                    &profile_path,
                    config.timeout_secs,
                    config.stream,
                    config.deep_research,
                    config.thinking_level,
                    &config.continuation,
                    &config.browser_engine,
                    config.incognito,
                    config.non_interactive,
                    &display_session,
                )
                .unwrap_or_else(|e| ProviderResult {
                    provider: service.to_string(),
                    content: String::new(),
                    model: None,
                    duration_ms: None,
                    error: Some(e.to_string()),
                    conversation_id: None,
                })
            })
            .await
            .unwrap_or_else(|e| ProviderResult {
                provider: "unknown".to_string(),
                content: String::new(),
                model: None,
                duration_ms: None,
                error: Some(format!("Task join error: {}", e)),
                conversation_id: None,
            })
        }
        Provider::Agent { name } => {
            // Shell out to agent CLI
            query_agent_cli(question, name, config).await
        }
    }
}

/// Map a local coding-agent name to its non-interactive, one-shot CLI
/// invocation `(command, args)` for a review/query dispatch, or `None` for an
/// unknown agent.
///
/// Kept as a pure function so the argv mapping is unit-testable WITHOUT
/// spawning the real CLI — this is precisely where the copilot dispatch
/// regressed to the removed `gh copilot explain` extension (the modern GitHub
/// Copilot CLI is the standalone `copilot` binary discovered via
/// `which::which("copilot")`; the `gh` extension no longer exists, so the old
/// invocation failed with "too many arguments"). The copilot flags mirror the
/// non-interactive one-shot the copilot adapter uses in
/// `ah-agents/src/copilot.rs` (`--prompt <p>`, auto-approved tools, streaming
/// off) so stdout is a clean, complete review rather than a TUI session.
///
/// `endpoint` is threaded in because pinning is not purely environmental: from
/// codex 0.125 the CLI stopped honouring `OPENAI_BASE_URL` and only routes
/// through a provider declared on its own command line. An `ah ask` dispatch
/// that set the variables and nothing else was observed going to
/// `https://api.openai.com` with the caller's own key — the exact leak the
/// proxy exists to prevent — so the provider is declared here, the same way
/// `ah-agents/src/codex.rs` declares it for a spawned session.
fn agent_cli_invocation(
    agent_name: &str,
    question: &str,
    endpoint: Option<&AgentLlmEndpoint>,
) -> Option<(&'static str, Vec<String>)> {
    let q = question.to_string();
    match agent_name {
        "claude" => Some(("claude", vec!["--print".to_string(), q])),
        // Codex non-interactive one-shot is `codex exec <prompt>` (alias `e`);
        // the old top-level `codex --quiet <prompt>` was removed (codex 0.128
        // rejects it with "unexpected argument '--quiet'"). `run_agent_command`
        // nulls stdin, so `exec` gets EOF on its optional stdin and proceeds.
        "codex" => {
            let mut args = vec!["exec".to_string()];
            if let Some(endpoint) = endpoint {
                args.extend(codex_provider_args(&endpoint.base_url));
            }
            args.push(q);
            Some(("codex", args))
        }
        "copilot" => Some((
            "copilot",
            vec![
                "--prompt".to_string(),
                q,
                "--allow-all-tools".to_string(),
                "--stream".to_string(),
                "off".to_string(),
            ],
        )),
        "gemini" => Some(("gemini", vec!["--prompt".to_string(), q])),
        "amp" => Some(("amp", vec!["--prompt".to_string(), q])),
        _ => None,
    }
}

/// The `-c` overrides that route `codex` through `base_url`.
///
/// Transcribed from `ah-agents/src/codex.rs`
/// (`configure_no_websocket_api_key_provider`), and deliberately identical to
/// it: a custom provider id rather than an override of the built-in `openai`
/// one, because Codex refuses to override a reserved built-in id — and because
/// the built-in provider hardwires WebSocket transport, which a mock HTTP
/// endpoint does not serve.
///
/// The provider id is the same in both places on purpose: an operator reading
/// `codex --help`-style output, or a scenario's request log, sees one name
/// whether the traffic came from an ask or from a session.
fn codex_provider_args(base_url: &str) -> Vec<String> {
    const PROVIDER_ID: &str = "agent_harbor_openai_http";
    vec![
        "-c".to_string(),
        format!(
            "model_providers.{PROVIDER_ID}={{ name = \"Agent Harbor OpenAI HTTP\", base_url = {}, \
             env_key = \"OPENAI_API_KEY\", wire_api = \"responses\" }}",
            toml_string_literal(base_url)
        ),
        "-c".to_string(),
        format!("model_provider=\"{PROVIDER_ID}\""),
    ]
}

/// Quote `value` as a TOML basic string.
fn toml_string_literal(value: &str) -> String {
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

/// Pin one agent CLI's LLM traffic at `endpoint`.
///
/// Each CLI reads its own variables, so the mapping is per-agent — the same
/// knowledge `ah-agents` applies when it launches a session, kept in agreement
/// with it deliberately: an agent that a session can route through the proxy
/// must be routable the same way when it answers a question.
///
/// A pure function so the mapping is unit-testable without spawning anything.
fn agent_llm_env(agent_name: &str, endpoint: &AgentLlmEndpoint) -> Vec<(String, String)> {
    let url = endpoint.base_url.as_str();
    let mut env: Vec<(&str, String)> = match agent_name {
        "claude" => vec![("ANTHROPIC_BASE_URL", url.to_string())],
        "codex" => vec![
            ("OPENAI_API_BASE", url.to_string()),
            ("OPENAI_BASE_URL", url.to_string()),
            ("CODEX_API_BASE", url.to_string()),
        ],
        "copilot" => vec![("COPILOT_PROVIDER_BASE_URL", url.to_string())],
        "gemini" => vec![("GOOGLE_GEMINI_BASE_URL", url.to_string())],
        "amp" => vec![("AMP_URL", url.to_string())],
        _ => Vec::new(),
    };

    if let Some(key) = &endpoint.api_key {
        let key_vars: &[&str] = match agent_name {
            "claude" => &["ANTHROPIC_API_KEY"],
            "codex" => &["OPENAI_API_KEY", "CODEX_API_KEY"],
            // Copilot authenticates as GitHub and separately as a BYOK
            // provider; the session path sets all three, so this does too.
            "copilot" => &["GH_TOKEN", "GITHUB_TOKEN", "COPILOT_PROVIDER_API_KEY"],
            "gemini" => &["GEMINI_API_KEY"],
            "amp" => &["AMP_API_KEY"],
            _ => &[],
        };
        env.extend(key_vars.iter().map(|name| (*name, key.clone())));
    }

    env.into_iter().map(|(name, value)| (name.to_string(), value)).collect()
}

/// Query a local agent CLI and return the result.
async fn query_agent_cli(question: &str, agent_name: &str, config: &QueryConfig) -> ProviderResult {
    let start = std::time::Instant::now();
    let env = config
        .agent_llm_endpoint
        .as_ref()
        .map(|endpoint| agent_llm_env(agent_name, endpoint))
        .unwrap_or_default();

    let result =
        match agent_cli_invocation(agent_name, question, config.agent_llm_endpoint.as_ref()) {
            Some((command, args)) => {
                let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
                run_agent_command(command, &arg_refs, &env, config.timeout_secs).await
            }
            None => {
                return ProviderResult {
                    provider: agent_name.to_string(),
                    content: String::new(),
                    model: None,
                    duration_ms: Some(start.elapsed().as_millis() as u64),
                    error: Some(format!("Unknown agent: {}", agent_name)),
                    conversation_id: None,
                };
            }
        };

    let elapsed_ms = start.elapsed().as_millis() as u64;

    match result {
        Ok(output) => ProviderResult {
            provider: agent_name.to_string(),
            content: output,
            model: None,
            duration_ms: Some(elapsed_ms),
            error: None,
            conversation_id: None,
        },
        Err(e) => ProviderResult {
            provider: agent_name.to_string(),
            content: String::new(),
            model: None,
            duration_ms: Some(elapsed_ms),
            error: Some(e.to_string()),
            conversation_id: None,
        },
    }
}

/// Run an agent CLI command and capture its output.
async fn run_agent_command(
    command: &str,
    args: &[&str],
    env: &[(String, String)],
    _timeout_secs: u64,
) -> Result<String> {
    let command = command.to_string();
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let env: Vec<(String, String)> = env.to_vec();

    tokio::task::spawn_blocking(move || {
        // The values are the deployment's endpoint and its placeholder key —
        // never a provider secret — but keep them out of the log all the same.
        debug!(
            command = %command,
            args = ?args,
            env = ?env.iter().map(|(name, _)| name).collect::<Vec<_>>(),
            "Running agent CLI command"
        );

        // Resolve the agent the way a SESSION launch resolves it, rather than
        // handing the bare name to the OS.
        //
        // `Command::new("copilot")` asks the OS to find the program, and on
        // Windows that lookup does not consult `PATHEXT`: an agent installed as
        // a `.cmd` shim — how npm installs `copilot`, `gemini`, `amp` and
        // `qwen` there — is reported as "program not found" even though every
        // shell finds it. Naming the `.cmd` by its full path does not fix it
        // either: Rust's CVE-2024-24576 mitigation routes a batch program
        // through `cmd.exe` and rejects any argument containing CR or LF, and
        // an agent prompt is many lines, so the spawn fails with "batch file
        // arguments are invalid".
        //
        // `binary_resolver::node_launch_for_command` is the shared answer that
        // `ah agent start` and `ah agent record` already use: it reads the shim
        // and returns the interpreter plus the script it names, which spawns
        // directly and takes any argument. This dispatch reaches the same
        // agents, so it resolves them the same way — an agent a session can
        // launch must be launchable when it answers a question.
        let (program, args) =
            match ah_agents::binary_resolver::node_launch_for_command(&command, None) {
                Some(launch) => {
                    let (program, mut prefix) = launch.program_and_prefix_args();
                    prefix.extend(args.iter().cloned());
                    (program, prefix)
                }
                None => (command.clone(), args),
            };

        let output = Command::new(&program)
            .args(&args)
            .envs(env.iter().map(|(name, value)| (name.as_str(), value.as_str())))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output()
            .map_err(|e| anyhow::anyhow!("Failed to run {}: {}", command, e))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            anyhow::bail!(
                "{} exited with {}: {}",
                command,
                output.status,
                stderr.trim()
            );
        }

        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    })
    .await
    .map_err(|e| anyhow::anyhow!("Task join error: {}", e))?
}

/// Format filename from a template with placeholder substitution.
pub(crate) fn render_filename_template(
    template: &str,
    topic: Option<&str>,
    provider: &str,
    model: Option<&str>,
) -> String {
    let now = chrono::Local::now();
    template
        .replace("{topic}", topic.unwrap_or("research"))
        .replace("{provider}", provider)
        .replace("{model}", model.unwrap_or("default"))
        .replace("{date}", &now.format("%Y-%m-%d").to_string())
        .replace("{timestamp}", &now.format("%Y%m%d-%H%M%S").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Regression (dogfooding a rigid `ah spec refine` round): the copilot
    // reviewer aborted every round with
    //   `gh exited with exit status 1: too many arguments. Expected 0 got 2`
    // because the review dispatch invoked the removed `gh copilot explain`
    // extension instead of the standalone `copilot` CLI. Guard the argv mapping.
    #[test]
    fn test_copilot_uses_standalone_cli_not_removed_gh_extension() {
        let (command, args) =
            agent_cli_invocation("copilot", "review this bundle", None).expect("copilot must map");
        assert_eq!(
            command, "copilot",
            "must use the standalone copilot CLI, never `gh`"
        );
        assert_ne!(
            command, "gh",
            "the `gh copilot explain` extension was removed"
        );
        assert!(
            !args.iter().any(|a| a == "explain"),
            "the deprecated `gh copilot explain` subcommand must never return: {args:?}"
        );
        // Non-interactive one-shot: prompt is passed via --prompt and streaming
        // is off so captured stdout is a clean, complete review.
        assert!(
            args.iter().any(|a| a == "--prompt"),
            "prompt-mode flag expected: {args:?}"
        );
        assert!(
            args.iter().any(|a| a == "review this bundle"),
            "prompt passed: {args:?}"
        );
        assert!(
            args.windows(2).any(|w| w[0] == "--stream" && w[1] == "off"),
            "stream off: {args:?}"
        );
    }

    // The production credential path: every agent is pinned at the
    // deployment's LLM proxy through ITS OWN base-URL variable. Getting the
    // variable name wrong does not fail loudly — the agent quietly talks to
    // the real provider with the user's own credentials — so the mapping is
    // pinned here, agent by agent, against `ah-agents`' session launchers.
    #[test]
    fn each_agent_is_pinned_through_its_own_base_url_variable() {
        let endpoint = AgentLlmEndpoint {
            base_url: "http://127.0.0.1:8080/v1".to_string(),
            api_key: None,
        };
        let names = |agent: &str| -> Vec<String> {
            agent_llm_env(agent, &endpoint).into_iter().map(|(name, _)| name).collect()
        };

        assert_eq!(names("claude"), vec!["ANTHROPIC_BASE_URL"]);
        assert_eq!(
            names("codex"),
            vec!["OPENAI_API_BASE", "OPENAI_BASE_URL", "CODEX_API_BASE"]
        );
        assert_eq!(names("copilot"), vec!["COPILOT_PROVIDER_BASE_URL"]);
        assert_eq!(names("gemini"), vec!["GOOGLE_GEMINI_BASE_URL"]);
        assert_eq!(names("amp"), vec!["AMP_URL"]);

        // Every variable carries the endpoint verbatim.
        for agent in ["claude", "codex", "copilot", "gemini", "amp"] {
            for (name, value) in agent_llm_env(agent, &endpoint) {
                assert_eq!(value, endpoint.base_url, "{agent}/{name}");
            }
        }

        // An agent with no known mapping gets nothing rather than a wrong
        // variable that would silently be ignored.
        assert!(agent_llm_env("bogus-agent", &endpoint).is_empty());
    }

    #[test]
    fn the_proxy_key_reaches_every_variable_the_agent_reads() {
        let endpoint = AgentLlmEndpoint {
            base_url: "http://127.0.0.1:8080/v1".to_string(),
            api_key: Some("proxy-placeholder".to_string()),
        };
        let env = agent_llm_env("copilot", &endpoint);
        // Copilot authenticates as GitHub AND as a BYOK provider; missing
        // either leaves it prompting for a login no daemon can complete.
        for expected in ["GH_TOKEN", "GITHUB_TOKEN", "COPILOT_PROVIDER_API_KEY"] {
            assert!(
                env.iter().any(|(name, value)| name == expected && value == "proxy-placeholder"),
                "copilot must receive {expected}: {env:?}"
            );
        }

        // With no key configured, nothing key-shaped is exported: the agent
        // keeps using whatever credentials it already has, which is what a
        // developer running `ah ask` locally wants.
        let keyless = AgentLlmEndpoint {
            base_url: endpoint.base_url.clone(),
            api_key: None,
        };
        assert!(
            !agent_llm_env("claude", &keyless).iter().any(|(name, _)| name.contains("KEY")),
            "no key must be invented"
        );
    }

    #[test]
    fn test_agent_cli_invocation_known_and_unknown() {
        assert_eq!(
            agent_cli_invocation("claude", "q", None).unwrap().0,
            "claude"
        );
        assert_eq!(
            agent_cli_invocation("gemini", "q", None).unwrap().0,
            "gemini"
        );
        assert_eq!(agent_cli_invocation("amp", "q", None).unwrap().0, "amp");
        // claude's one-shot is `--print <prompt>` (verified working in dogfooding).
        let (claude_cmd, claude_args) = agent_cli_invocation("claude", "q", None).unwrap();
        assert_eq!(claude_cmd, "claude");
        assert_eq!(claude_args, vec!["--print".to_string(), "q".to_string()]);
        // codex's one-shot is `codex exec <prompt>`; the removed `--quiet` must
        // never return (codex 0.128 rejects it as "unexpected argument").
        let (codex_cmd, codex_args) = agent_cli_invocation("codex", "q", None).unwrap();
        assert_eq!(codex_cmd, "codex");
        assert_eq!(codex_args, vec!["exec".to_string(), "q".to_string()]);
        assert!(
            !codex_args.iter().any(|a| a == "--quiet"),
            "removed codex flag"
        );
        // Unknown agents map to None (surfaced as an "Unknown agent" error).
        assert!(agent_cli_invocation("bogus-agent", "q", None).is_none());
    }

    /// A proxied `codex` dispatch declares the provider on its COMMAND LINE.
    ///
    /// Environment variables are not enough and have not been since codex
    /// 0.125: `OPENAI_BASE_URL`, `OPENAI_API_BASE` and `CODEX_API_BASE` are all
    /// ignored, and the CLI goes to `https://api.openai.com` with whatever key
    /// it finds. That is the failure mode this whole path exists to prevent —
    /// a deployment believing its traffic is proxied while it is not, and a
    /// test believing its provider is mocked while it is billing someone — so
    /// the override is asserted here rather than trusted.
    #[test]
    fn a_proxied_codex_dispatch_declares_the_provider_on_the_command_line() {
        let endpoint = AgentLlmEndpoint {
            base_url: "http://127.0.0.1:8080/v1".to_string(),
            api_key: Some("proxy-placeholder".to_string()),
        };
        let (command, args) =
            agent_cli_invocation("codex", "q", Some(&endpoint)).expect("codex must map");
        assert_eq!(command, "codex");
        assert_eq!(args.first().map(String::as_str), Some("exec"));
        assert_eq!(
            args.last().map(String::as_str),
            Some("q"),
            "the prompt must stay last: {args:?}"
        );

        let joined = args.join(" ");
        assert!(
            joined.contains("base_url = \"http://127.0.0.1:8080/v1\""),
            "the proxy must be declared as the provider's base URL: {args:?}"
        );
        assert!(
            joined.contains("model_provider=\"agent_harbor_openai_http\""),
            "the declared provider must also be SELECTED, or codex keeps the built-in one: \
             {args:?}"
        );
        assert!(
            joined.contains("wire_api = \"responses\""),
            "a custom provider must name its wire API: {args:?}"
        );

        // Unproxied, the argv is untouched: a developer running `ah ask` on
        // their own machine keeps codex's own provider configuration.
        let (_, plain) = agent_cli_invocation("codex", "q", None).unwrap();
        assert_eq!(plain, vec!["exec".to_string(), "q".to_string()]);
    }

    /// A base URL with TOML-significant characters is quoted, not interpolated.
    #[test]
    fn a_codex_provider_base_url_is_quoted_as_a_toml_string() {
        assert_eq!(toml_string_literal("http://h/v1"), "\"http://h/v1\"");
        assert_eq!(
            toml_string_literal(r#"http://h/"x"\y"#),
            r#""http://h/\"x\"\\y""#
        );
    }
}

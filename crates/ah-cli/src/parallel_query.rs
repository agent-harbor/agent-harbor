// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parallel query engine for `ah ask` and `ah research` commands.
//!
//! Fans out questions to multiple providers concurrently using tokio tasks.

use crate::browser_engine::BrowserEngine;
use crate::cloud_coding::{self, ChatContinuation, ProviderResult};
use crate::display_session::DisplaySession;
use crate::provider_discovery::Provider;
use ah_agents::llm_credentials::{self, AgentCredential};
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
    /// Base URL — the deployment's LLM proxy. Always applied: pinning is
    /// unconditional, whichever credential ends up being used.
    pub base_url: String,
    /// The credential presented to that proxy.
    ///
    /// Three-valued rather than `Option<String>` on purpose. The proxy, not the
    /// agent, usually holds the real provider credential, so this is frequently
    /// a [`AgentCredential::Placeholder`] that only has to satisfy the CLI's
    /// "am I configured?" check — and a placeholder must not behave like a
    /// credential. Conflating the two is what overwrote an operator's exported
    /// key with the literal `ah-proxy-managed`, so the proxy never saw the
    /// credential they had explicitly chosen. See
    /// [`ah_agents::llm_credentials`].
    pub api_key: AgentCredential,
    /// The model the deployment's proxy serves, when it declared one
    /// (`execution.default_model`, or its `AH_DEFAULT_LLM_PROVIDER_MODEL` env
    /// form).
    ///
    /// Optional for most agents, which pick their own default and let the proxy
    /// map it. NOT optional for GitHub Copilot: in BYOK mode — which is exactly
    /// the mode a proxied deployment puts it in — it refuses to start at all
    /// with "BYOK providers require an explicit model", so a deployment that
    /// named a proxy but no model could not dispatch to `copilot` even though
    /// discovery reported it usable.
    pub model: Option<String>,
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
///
/// `native` describes the configuration the dispatched CLI will read. A model
/// is added only when the deployment named one or when that configuration
/// leaves the choice open (specs/Configuration.md § Quality-first model
/// defaults: "Native choices must not be displaced by a policy `--model`
/// argument").
fn agent_cli_invocation(
    agent_name: &str,
    question: &str,
    endpoint: Option<&AgentLlmEndpoint>,
    native: &ah_agents::AgentLaunchConfig,
) -> Option<(&'static str, Vec<String>)> {
    let q = question.to_string();
    let model = endpoint.and_then(|endpoint| endpoint.model.clone()).or_else(|| {
        ah_domain_types::AgentSoftware::from_str_flexible(agent_name)
            .and_then(|agent| ah_agents::native_policy_model(agent, native))
    });
    let (binary, mut args) = match agent_name {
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
        "copilot" => {
            // `--output-format json` is not a preference, it is the only
            // channel that returns the model's answer unaltered. Copilot's
            // default `text` output is MARKDOWN-RENDERED for a human reader:
            // it rewrites `* Document` (a top-level org heading) into
            // ` - Document`, joins the lines of a paragraph, and hard-wraps
            // prose. Every `ah plan --include copilot` therefore wrote a
            // `.milestones.org` whose three top-level sections had been turned
            // into list items — a file `ah lint` rejects and no campaign can
            // execute — and a fenced answer fares no better, because the
            // renderer indents fenced blocks by one column, which is equally
            // fatal to org headings. Wrapping the answer is the right thing for
            // a terminal to do and the wrong thing for a channel the caller
            // parses; JSONL is the channel GitHub provides for the latter.
            // `copilot_answer` below reads the `assistant.message` events back.
            let args = vec![
                "--prompt".to_string(),
                q,
                "--allow-all-tools".to_string(),
                "--stream".to_string(),
                "off".to_string(),
                "--output-format".to_string(),
                "json".to_string(),
            ];
            Some(("copilot", args))
        }
        "gemini" => Some(("gemini", vec!["--prompt".to_string(), q])),
        // Amp's one-shot is `--execute` (short `-x`), the same flag
        // `ah-agents/src/amp.rs` uses for a session. It was `--prompt` here,
        // which amp rejects outright: "unknown option '--prompt' (Did you mean
        // --project?)". Every `ah ask --only-agents --include amp` therefore
        // failed at argv, before any endpoint was consulted — invisible until
        // the binary was actually installed and run.
        "amp" => Some(("amp", vec!["--execute".to_string(), q])),
        _ => None,
    }?;
    if let Some(model) = model {
        // Flags precede the positional prompt, including `codex exec`.
        let offset = usize::from(agent_name == "codex");
        args.splice(offset..offset, ["--model".to_string(), model]);
    }
    Some((binary, args))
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
    agent_llm_env_with_exports(
        agent_name,
        endpoint,
        &llm_credentials::exported_in_process_env,
    )
}

/// [`agent_llm_env`], with the operator's exported environment as a parameter.
///
/// Whether a placeholder is injected depends on what the operator has already
/// exported, and a unit test must be able to state that without mutating the
/// process environment out from under every other test in the binary.
fn agent_llm_env_with_exports(
    agent_name: &str,
    endpoint: &AgentLlmEndpoint,
    exported: &dyn Fn(&str) -> Option<String>,
) -> Vec<(String, String)> {
    let url = endpoint.base_url.as_str();
    let mut env: Vec<(&str, String)> = match agent_name {
        "claude" => vec![("ANTHROPIC_BASE_URL", url.to_string())],
        "codex" => vec![
            ("OPENAI_API_BASE", url.to_string()),
            ("OPENAI_BASE_URL", url.to_string()),
            ("CODEX_API_BASE", url.to_string()),
        ],
        // Copilot's BYOK base URL is used VERBATIM as the prefix of every call
        // it makes — `{base}/chat/completions`, `{base}/models/{id}` — so the
        // `/v1` has to be part of the base URL rather than something the CLI
        // adds. Handed a host-only URL it 404s on every request, and reports
        // that 404 as `Model '<id>' not found on provider (HTTP 404)`: an error
        // about the MODEL for a fault in the PATH, which is why this was
        // originally diagnosed as a missing per-model route on the endpoint.
        //
        // `COPILOT_PROVIDER_TYPE` names the dialect that endpoint speaks, and
        // is set here for the same reason `ah-agents/src/copilot.rs` sets it
        // for a session: a proxied Copilot is a BYOK provider, and the two
        // launch paths must configure it identically.
        "copilot" => vec![
            ("COPILOT_PROVIDER_BASE_URL", ensure_v1_suffix(url)),
            ("COPILOT_PROVIDER_TYPE", "openai".to_string()),
        ],
        // Gemini composes `{base}/v1beta/models/...` itself, so it takes the
        // endpoint's ROOT. `GEMINI_CLI_TRUST_WORKSPACE` is what makes a
        // non-interactive run possible at all: without it the CLI exits 55 with
        // "not running in a trusted directory", because trusting a folder is
        // otherwise an interactive decision no dispatch can make.
        "gemini" => vec![
            ("GOOGLE_GEMINI_BASE_URL", strip_v1_suffix(url)),
            ("GEMINI_CLI_TRUST_WORKSPACE", "true".to_string()),
        ],
        "amp" => vec![("AMP_URL", strip_v1_suffix(url))],
        _ => Vec::new(),
    };

    // The model, where the CLI needs one to start at all.
    if let Some(model) = &endpoint.model {
        let model_vars: &[&str] = match agent_name {
            // Read instead of `--model`, and equivalent to it: `copilot.rs`
            // sets both for a session. Given as an env var rather than argv so
            // it also reaches a `copilot` that this dispatch resumes.
            "copilot" => &["COPILOT_MODEL"],
            _ => &[],
        };
        env.extend(model_vars.iter().map(|name| (*name, model.clone())));
    }

    let mut env: Vec<(String, String)> =
        env.into_iter().map(|(name, value)| (name.to_string(), value)).collect();

    // …and the credential, under the precedence in `ah_agents::llm_credentials`
    // (which owns the per-agent variable table, so the session launchers in
    // `ah-agents` and this dispatch cannot disagree about which variables an
    // agent reads): a credential configured for the deployment wins; otherwise
    // one the operator exported is left exactly as they exported it and reaches
    // the proxy verbatim; otherwise a placeholder, because several CLIs will
    // not start without one.
    //
    // The BASE URL above is set either way — overriding the credential does not
    // take the agent off the proxy.
    env.extend(llm_credentials::credential_env(
        agent_name,
        &endpoint.api_key,
        exported,
    ));

    env
}

/// `url` with a `/v1` path segment, added only if it has none.
fn ensure_v1_suffix(url: &str) -> String {
    let trimmed = url.trim_end_matches('/');
    if trimmed.ends_with("/v1") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/v1")
    }
}

/// `url` without a trailing `/v1` path segment.
fn strip_v1_suffix(url: &str) -> String {
    let trimmed = url.trim_end_matches('/');
    trimmed.strip_suffix("/v1").unwrap_or(trimmed).to_string()
}

/// A throwaway HOME for a dispatched agent whose configuration lives on disk.
///
/// Most agent CLIs take their endpoint and credential from the environment, so
/// a dispatch needs nothing but the variables in [`agent_llm_env`]. Gemini does
/// not: it selects its auth method from `security.auth.selectedType` in
/// `<home>/.gemini/settings.json` and exits 41 with "Invalid auth method
/// selected" when that is absent — no environment variable and no command-line
/// flag substitutes for it.
///
/// A SESSION gets an isolated home the launcher writes; a dispatch has none, and
/// writing into the developer's real `~/.gemini/settings.json` to answer one
/// question is not an option — it is their configuration, not ours. So a
/// proxied gemini dispatch gets a home of its own for the length of the call,
/// and it is deleted with the returned guard.
///
/// `None` for every other agent, and for an UNPROXIED gemini: a developer
/// running `ah ask` on their own machine has already chosen an auth method, and
/// a private home would hide it.
async fn proxied_agent_home(
    agent_name: &str,
    endpoint: Option<&AgentLlmEndpoint>,
) -> Option<(tempfile::TempDir, Vec<(String, String)>)> {
    if agent_name != "gemini" || endpoint.is_none() {
        return None;
    }
    let dir = match tempfile::Builder::new().prefix("ah-gemini-ask-").tempdir() {
        Ok(dir) => dir,
        Err(e) => {
            warn!(error = %e, "could not create an isolated gemini home for this dispatch");
            return None;
        }
    };
    if let Err(e) = ah_agents::gemini::prepare_proxied_home(dir.path()).await {
        warn!(error = %e, "could not write gemini settings for this dispatch");
        return None;
    }
    let home = dir.path().display().to_string();
    // `USERPROFILE` beside `HOME`: the Gemini CLI is a Node program and Node's
    // `os.homedir()` reads USERPROFILE on Windows, so HOME alone leaves it
    // reading the developer's real `%USERPROFILE%\.gemini\settings.json` — the
    // exact file this exists to avoid touching. `GeminiAgent::prepare_launch`
    // publishes both for the same reason.
    let mut env = vec![
        ("HOME".to_string(), home.clone()),
        ("USERPROFILE".to_string(), home),
    ];
    // …and the same Windows exit-race preload a SESSION gets, for the same
    // reason: the CLI aborts with `0xC0000409` after printing its answer, and a
    // dispatch that read the answer off stdout would still report the provider
    // as having failed. The two launch paths must configure the CLI alike.
    if let Some(node_options) = ah_agents::gemini::windows_exit_race_node_options(dir.path()).await
    {
        env.push(("NODE_OPTIONS".to_string(), node_options));
    }
    Some((dir, env))
}

/// The native configuration a dispatched CLI reads: the HOME it will run with
/// (the developer's own unless this dispatch isolated one) and its environment.
fn native_agent_config(env: &[(String, String)]) -> ah_agents::AgentLaunchConfig {
    let home = env
        .iter()
        .rev()
        .find(|(name, _)| name == "HOME")
        .map(|(_, home)| std::path::PathBuf::from(home))
        .or_else(dirs::home_dir)
        .unwrap_or_default();
    let mut native = ah_agents::AgentLaunchConfig::new(home);
    // The CLI runs in this HOME directly; nothing is copied into it.
    native.copy_credentials = false;
    native.env_vars = env.to_vec();
    native
}

/// Query a local agent CLI and return the result.
async fn query_agent_cli(question: &str, agent_name: &str, config: &QueryConfig) -> ProviderResult {
    let start = std::time::Instant::now();
    let mut env = config
        .agent_llm_endpoint
        .as_ref()
        .map(|endpoint| agent_llm_env(agent_name, endpoint))
        .unwrap_or_default();

    // Held for the length of the dispatch; dropping it removes the directory.
    let _home_guard = proxied_agent_home(agent_name, config.agent_llm_endpoint.as_ref()).await.map(
        |(dir, home_env)| {
            env.extend(home_env);
            dir
        },
    );

    let result = match agent_cli_invocation(
        agent_name,
        question,
        config.agent_llm_endpoint.as_ref(),
        &native_agent_config(&env),
    ) {
        Some((command, args)) => {
            let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
            run_agent_command(command, &arg_refs, &env, config.timeout_secs)
                .await
                .map(|output| agent_answer(agent_name, output))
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

/// The agent's ANSWER, recovered from whatever its CLI printed.
///
/// Every other supported CLI prints the answer and nothing else, so this is the
/// identity for them. Copilot is asked for JSONL (see `agent_cli_invocation`),
/// which has to be read back.
fn agent_answer(agent_name: &str, output: String) -> String {
    match agent_name {
        "copilot" => copilot_answer(&output).unwrap_or(output),
        _ => output,
    }
}

/// The assistant text inside copilot's `--output-format json` stream.
///
/// The stream is one JSON object per line describing the whole session — MCP
/// servers loaded, the user message, tool calls, a final `result` with usage.
/// The answer is the concatenation of the `assistant.message` events' `content`,
/// and nothing else in the stream belongs in a file the caller is about to
/// write.
///
/// Returns `None` when the stream carries no assistant message at all, so the
/// caller falls back to the raw output rather than substituting an empty answer:
/// a format that changed under us must surface as a puzzling answer, not as a
/// silent, confident empty string.
fn copilot_answer(output: &str) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(event) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if event.get("type").and_then(|value| value.as_str()) != Some("assistant.message") {
            continue;
        }
        if let Some(content) = event.pointer("/data/content").and_then(|value| value.as_str()) {
            if !content.is_empty() {
                parts.push(content.to_string());
            }
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("\n"))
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

    /// Native configuration that names no model, isolated from the developer's
    /// own HOME and model variables.
    fn unconfigured() -> ah_agents::AgentLaunchConfig {
        let home = tempfile::tempdir().unwrap().keep();
        native_agent_config(&[
            ("HOME".to_string(), home.display().to_string()),
            (
                "CODEX_HOME".to_string(),
                home.join(".codex").display().to_string(),
            ),
            ("CODEX_MODEL".to_string(), String::new()),
            ("ANTHROPIC_MODEL".to_string(), String::new()),
        ])
    }

    // Regression (dogfooding a rigid `ah spec refine` round): the copilot
    // reviewer aborted every round with
    //   `gh exited with exit status 1: too many arguments. Expected 0 got 2`
    // because the review dispatch invoked the removed `gh copilot explain`
    // extension instead of the standalone `copilot` CLI. Guard the argv mapping.
    #[test]
    #[serial_test::parallel(env)]
    fn test_copilot_uses_standalone_cli_not_removed_gh_extension() {
        let (command, args) =
            agent_cli_invocation("copilot", "review this bundle", None, &unconfigured())
                .expect("copilot must map");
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
        // …and the answer is asked for as JSONL. Copilot's `text` output is
        // rendered markdown, which rewrites a top-level org heading (`* X`)
        // into a list item and hard-wraps prose — fatal to every generated
        // `.milestones.org`, and invisible in prose answers, which is how it
        // survived.
        assert!(
            args.windows(2).any(|w| w[0] == "--output-format" && w[1] == "json"),
            "the machine-readable channel is the only unrendered one: {args:?}"
        );
    }

    /// The answer is recovered from copilot's JSONL, and only the answer.
    ///
    /// The stream describes the whole session; a caller that wrote it verbatim
    /// would put the loaded MCP server list and the token usage into the file
    /// it was generating.
    #[test]
    #[serial_test::parallel(env)]
    fn the_copilot_answer_is_read_out_of_its_json_stream() {
        let stream = concat!(
            r#"{"type":"session.mcp_servers_loaded","data":{"servers":[]}}"#,
            "\n",
            r##"{"type":"assistant.message","data":{"content":"#+TITLE: X\n\n* Document\n"}}"##,
            "\n",
            r#"{"type":"result","exitCode":0,"usage":{"premiumRequests":0}}"#,
            "\n",
        );
        assert_eq!(
            agent_answer("copilot", stream.to_string()),
            "#+TITLE: X\n\n* Document\n"
        );
    }

    /// A stream with no assistant message falls back to the raw output.
    ///
    /// Substituting an empty string would turn "copilot changed its event
    /// names" into "the provider answered nothing", which is the same failure
    /// M30 named: a recoverable format surprise reported as an absent provider.
    #[test]
    #[serial_test::parallel(env)]
    fn an_unreadable_copilot_stream_is_returned_rather_than_emptied() {
        let raw = "not json at all\n";
        assert_eq!(agent_answer("copilot", raw.to_string()), raw);
    }

    /// Every other agent's stdout IS its answer and must not be touched.
    #[test]
    #[serial_test::parallel(env)]
    fn a_non_copilot_answer_is_passed_through_unchanged() {
        let raw = r#"{"type":"assistant.message","data":{"content":"x"}}"#;
        assert_eq!(agent_answer("claude", raw.to_string()), raw);
    }

    // The production credential path: every agent is pinned at the
    // deployment's LLM proxy through ITS OWN base-URL variable. Getting the
    // variable name wrong does not fail loudly — the agent quietly talks to
    // the real provider with the user's own credentials — so the mapping is
    // pinned here, agent by agent, against `ah-agents`' session launchers.
    #[test]
    #[serial_test::parallel(env)]
    fn each_agent_is_pinned_through_its_own_base_url_variable() {
        let endpoint = AgentLlmEndpoint {
            base_url: "http://127.0.0.1:8080/v1".to_string(),
            api_key: AgentCredential::Inherit,
            model: None,
        };
        let names = |agent: &str| -> Vec<String> {
            agent_llm_env(agent, &endpoint).into_iter().map(|(name, _)| name).collect()
        };

        assert_eq!(names("claude"), vec!["ANTHROPIC_BASE_URL"]);
        assert_eq!(
            names("codex"),
            vec!["OPENAI_API_BASE", "OPENAI_BASE_URL", "CODEX_API_BASE"]
        );
        assert_eq!(
            names("copilot"),
            vec!["COPILOT_PROVIDER_BASE_URL", "COPILOT_PROVIDER_TYPE"]
        );
        assert_eq!(
            names("gemini"),
            vec!["GOOGLE_GEMINI_BASE_URL", "GEMINI_CLI_TRUST_WORKSPACE"]
        );
        assert_eq!(names("amp"), vec!["AMP_URL"]);

        // Every BASE-URL variable carries the endpoint verbatim.
        //
        // Named one by one rather than "every variable this agent gets",
        // because two agents are also handed a SETTING beside the URL — a
        // refusal-to-start rather than a preference, asserted just below — and
        // a rule of "everything equals the base URL" would have to be relaxed
        // to accommodate them, which is exactly how a base URL that stopped
        // being set would slip through.
        let base_url_vars = [
            ("claude", "ANTHROPIC_BASE_URL"),
            ("codex", "OPENAI_API_BASE"),
            ("codex", "OPENAI_BASE_URL"),
            ("codex", "CODEX_API_BASE"),
            ("copilot", "COPILOT_PROVIDER_BASE_URL"),
            ("gemini", "GOOGLE_GEMINI_BASE_URL"),
            ("amp", "AMP_URL"),
        ];
        for (agent, name) in base_url_vars {
            let env = agent_llm_env(agent, &endpoint);
            let value = env
                .iter()
                .find(|(candidate, _)| candidate == name)
                .map(|(_, value)| value.as_str())
                .unwrap_or_else(|| panic!("{agent} must set {name}: {env:?}"));
            // `/v1` belongs to the base URL for Codex and Copilot and not for
            // the others (`provider_base_url` in the loop-mode harness makes the
            // same split), so the comparison is on the endpoint's ROOT.
            assert_eq!(
                value.trim_end_matches("/v1"),
                endpoint.base_url.trim_end_matches("/v1"),
                "{agent}/{name} must carry the endpoint, not some other host"
            );
        }

        // The two settings that are a REFUSAL TO START rather than a
        // preference, and are therefore part of the pinning: Copilot will not
        // talk to a custom endpoint without being told its dialect, and Gemini
        // exits 55 in a directory it has not been told to trust — a decision
        // that is otherwise interactive and that no dispatch can make.
        let setting = |agent: &str, name: &str| -> Option<String> {
            agent_llm_env(agent, &endpoint)
                .into_iter()
                .find(|(candidate, _)| candidate == name)
                .map(|(_, value)| value)
        };
        assert_eq!(
            setting("copilot", "COPILOT_PROVIDER_TYPE").as_deref(),
            Some("openai")
        );
        assert_eq!(
            setting("gemini", "GEMINI_CLI_TRUST_WORKSPACE").as_deref(),
            Some("true")
        );

        // An agent with no known mapping gets nothing rather than a wrong
        // variable that would silently be ignored.
        assert!(agent_llm_env("bogus-agent", &endpoint).is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_proxy_key_reaches_every_variable_the_agent_reads() {
        let endpoint = AgentLlmEndpoint {
            base_url: "http://127.0.0.1:8080/v1".to_string(),
            // A credential the DEPLOYMENT configured. That is a deliberate
            // choice and reaches every variable, exported or not.
            api_key: AgentCredential::Configured("deployment-key".to_string()),
            model: None,
        };
        let env = agent_llm_env("copilot", &endpoint);
        // Copilot authenticates as GitHub AND as a BYOK provider; missing
        // either leaves it prompting for a login no daemon can complete.
        for expected in ["GH_TOKEN", "GITHUB_TOKEN", "COPILOT_PROVIDER_API_KEY"] {
            assert!(
                env.iter().any(|(name, value)| name == expected && value == "deployment-key"),
                "copilot must receive {expected}: {env:?}"
            );
        }

        // With no key configured, nothing key-shaped is exported: the agent
        // keeps using whatever credentials it already has, which is what a
        // developer running `ah ask` locally wants.
        let keyless = AgentLlmEndpoint {
            base_url: endpoint.base_url.clone(),
            api_key: AgentCredential::Inherit,
            model: None,
        };
        assert!(
            !agent_llm_env("claude", &keyless).iter().any(|(name, _)| name.contains("KEY")),
            "no key must be invented"
        );
    }

    /// A credential the operator exported survives the dispatch, and the agent
    /// stays on the proxy regardless.
    ///
    /// The defect this closes: `ah-proxy-managed` was written over
    /// `ANTHROPIC_API_KEY` (and every sibling) unconditionally, so an operator
    /// who deliberately exported their own key had it replaced before the agent
    /// started and the proxy only ever saw the placeholder — making
    /// bring-your-own-key-through-the-proxy impossible by construction.
    #[test]
    #[serial_test::parallel(env)]
    fn an_exported_credential_survives_the_dispatch_and_the_agent_stays_pinned() {
        let endpoint = AgentLlmEndpoint {
            base_url: "http://127.0.0.1:8080/v1".to_string(),
            api_key: AgentCredential::Placeholder("ah-proxy-managed".to_string()),
            model: None,
        };
        let operators_own = |name: &str| {
            (name == "ANTHROPIC_API_KEY").then(|| "sk-ant-the-operators-own".to_string())
        };

        let env = agent_llm_env_with_exports("claude", &endpoint, &operators_own);
        assert!(
            env.iter()
                .any(|(name, value)| name == "ANTHROPIC_API_KEY"
                    && value == "sk-ant-the-operators-own"),
            "the operator's own credential must reach the proxy exactly as they exported it, \
             written back explicitly rather than left to inheritance: {env:?}"
        );
        // Pinning is unconditional: overriding the credential does not take the
        // agent off the proxy, it only changes which credential the proxy is
        // asked to forward.
        assert!(
            env.iter()
                .any(|(name, value)| name == "ANTHROPIC_BASE_URL"
                    && value == "http://127.0.0.1:8080/v1"),
            "the base URL must still be pinned: {env:?}"
        );

        // …and with nothing exported, the placeholder is injected after all,
        // because several CLIs will not start without one.
        let bare = agent_llm_env_with_exports("claude", &endpoint, &|_| None);
        assert!(
            bare.iter()
                .any(|(name, value)| name == "ANTHROPIC_API_KEY" && value == "ah-proxy-managed"),
            "a CLI that needs some key must still get one: {bare:?}"
        );

        // A credential the DEPLOYMENT configured is a deliberate choice and
        // outranks the operator's export.
        let configured = AgentLlmEndpoint {
            api_key: AgentCredential::Configured("deployment-key".to_string()),
            ..endpoint.clone()
        };
        assert!(
            agent_llm_env_with_exports("claude", &configured, &operators_own)
                .iter()
                .any(|(name, value)| name == "ANTHROPIC_API_KEY" && value == "deployment-key"),
            "a configured deployment credential must win"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_cli_invocation_known_and_unknown() {
        assert_eq!(
            agent_cli_invocation("claude", "q", None, &unconfigured()).unwrap().0,
            "claude"
        );
        assert_eq!(
            agent_cli_invocation("gemini", "q", None, &unconfigured()).unwrap().0,
            "gemini"
        );
        assert_eq!(
            agent_cli_invocation("amp", "q", None, &unconfigured()).unwrap().0,
            "amp"
        );
        // claude's one-shot is `--print <prompt>` (verified working in dogfooding).
        let (claude_cmd, claude_args) =
            agent_cli_invocation("claude", "q", None, &unconfigured()).unwrap();
        assert_eq!(claude_cmd, "claude");
        assert_eq!(
            claude_args,
            vec![
                "--model".to_string(),
                ah_domain_types::model_defaults::provider_model("claude"),
                "--print".to_string(),
                "q".to_string()
            ]
        );
        // codex's one-shot is `codex exec <prompt>`; the removed `--quiet` must
        // never return (codex 0.128 rejects it as "unexpected argument").
        let (codex_cmd, codex_args) =
            agent_cli_invocation("codex", "q", None, &unconfigured()).unwrap();
        assert_eq!(codex_cmd, "codex");
        assert_eq!(
            codex_args,
            vec![
                "exec".to_string(),
                "--model".to_string(),
                ah_domain_types::model_defaults::provider_model("openai"),
                "q".to_string()
            ]
        );
        assert!(
            !codex_args.iter().any(|a| a == "--quiet"),
            "removed codex flag"
        );
        // Unknown agents map to None (surfaced as an "Unknown agent" error).
        assert!(agent_cli_invocation("bogus-agent", "q", None, &unconfigured()).is_none());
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
    #[serial_test::parallel(env)]
    fn a_proxied_codex_dispatch_declares_the_provider_on_the_command_line() {
        let endpoint = AgentLlmEndpoint {
            base_url: "http://127.0.0.1:8080/v1".to_string(),
            api_key: AgentCredential::Placeholder("proxy-placeholder".to_string()),
            model: None,
        };
        let (command, args) = agent_cli_invocation("codex", "q", Some(&endpoint), &unconfigured())
            .expect("codex must map");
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

        // Unproxied dispatch keeps Codex's provider configuration and, absent a
        // native model choice, supplies the shared quality model.
        let (_, plain) = agent_cli_invocation("codex", "q", None, &unconfigured()).unwrap();
        assert_eq!(
            plain,
            vec![
                "exec".to_string(),
                "--model".to_string(),
                ah_domain_types::model_defaults::provider_model("openai"),
                "q".to_string()
            ]
        );
    }

    /// A developer's own model choice survives `ah ask`: the policy model is
    /// only a fallback (specs/Configuration.md: "Native choices must not be
    /// displaced by a policy `--model` argument").
    #[test]
    #[serial_test::parallel(env)]
    fn unproxied_dispatch_leaves_native_model_choices_untouched() {
        let native = unconfigured();
        std::fs::create_dir_all(native.home_dir.join(".codex")).unwrap();
        std::fs::write(
            native.home_dir.join(".codex/config.toml"),
            "model = \"own\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(native.home_dir.join(".claude")).unwrap();
        std::fs::write(
            native.home_dir.join(".claude/settings.json"),
            r#"{"model":"own"}"#,
        )
        .unwrap();
        let (_, codex) = agent_cli_invocation("codex", "q", None, &native).unwrap();
        assert_eq!(codex, vec!["exec".to_string(), "q".to_string()]);
        let (_, claude) = agent_cli_invocation("claude", "q", None, &native).unwrap();
        assert_eq!(claude, vec!["--print".to_string(), "q".to_string()]);

        // An environment selection is a native choice too.
        let mut native = unconfigured();
        native.env_vars.push(("ANTHROPIC_MODEL".to_string(), "own".to_string()));
        let (_, claude) = agent_cli_invocation("claude", "q", None, &native).unwrap();
        assert_eq!(claude, vec!["--print".to_string(), "q".to_string()]);
    }

    /// An agent this dispatch can RUN is an agent this dispatch can PIN.
    ///
    /// `agent_cli_invocation` ends in `_ => None` and `agent_llm_env` ends in
    /// `_ => Vec::new()`. They happen to cover the same five agents today, and
    /// nothing but this test says they must: an agent added to the invocation
    /// map and forgotten in the pinning map would launch, work, and talk
    /// straight to the real provider with whatever credential the developer
    /// has lying around — the one failure mode that SUCCEEDS, and therefore the
    /// one no other test can catch.
    ///
    /// Driven off `AgentSoftware::all()` rather than a list written here, so
    /// the question asked is "does every agent Agent Harbor knows about agree
    /// in both maps?" and not "do the two lists I copied match each other?".
    /// The credential table in `ah_agents::llm_credentials` is checked in the
    /// same breath, for the same reason: an agent that is pinned but whose
    /// credential variables are unknown gets the operator's real key sent to
    /// the proxy — harmless — while an agent that is dispatched with neither
    /// is unpinned and unwatched.
    #[test]
    #[serial_test::parallel(env)]
    fn every_dispatchable_agent_is_a_pinnable_agent() {
        let endpoint = AgentLlmEndpoint {
            base_url: "http://127.0.0.1:8080/v1".to_string(),
            api_key: AgentCredential::Placeholder("ah-proxy-managed".to_string()),
            model: None,
        };

        let mut dispatchable = Vec::new();
        let mut pinnable = Vec::new();
        let mut with_credentials = Vec::new();
        for agent in ah_domain_types::AgentSoftware::all() {
            let name = agent.cli_arg();
            if agent_cli_invocation(name, "q", None, &unconfigured()).is_some() {
                dispatchable.push(name);
            }
            if !agent_llm_env(name, &endpoint).is_empty() {
                pinnable.push(name);
            }
            if !llm_credentials::credential_roles(name).is_empty() {
                with_credentials.push(name);
            }
        }

        // Compared as SETS: the two maps are read in different orders and the
        // question is membership, not the order the arms happen to be written.
        fn sorted(mut names: Vec<&str>) -> Vec<&str> {
            names.sort_unstable();
            names
        }
        let dispatchable = sorted(dispatchable);

        assert_eq!(
            dispatchable,
            sorted(pinnable),
            "an agent `ah ask` can dispatch but cannot pin would reach the real provider \
             unproxied; add it to `agent_llm_env` (or remove it from `agent_cli_invocation`)"
        );
        assert_eq!(
            dispatchable,
            sorted(with_credentials),
            "`ah_agents::llm_credentials::credential_roles` must know the credential variables \
             of every agent this dispatch runs, or the credential precedence cannot be applied \
             to it"
        );
        assert_eq!(
            dispatchable,
            sorted(llm_credentials::AGENTS_WITH_KNOWN_CREDENTIALS.to_vec()),
            "the shared roster and this dispatch must name the same agents"
        );

        // Not vacuous: the assertions above hold trivially for two empty sets.
        assert_eq!(
            dispatchable,
            sorted(vec!["claude", "codex", "copilot", "gemini", "amp"]),
            "the covered set changed; that is fine, but it must be deliberate"
        );
    }

    /// A base URL with TOML-significant characters is quoted, not interpolated.
    #[test]
    #[serial_test::parallel(env)]
    fn a_codex_provider_base_url_is_quoted_as_a_toml_string() {
        assert_eq!(toml_string_literal("http://h/v1"), "\"http://h/v1\"");
        assert_eq!(
            toml_string_literal(r#"http://h/"x"\y"#),
            r#""http://h/\"x\"\\y""#
        );
    }
}

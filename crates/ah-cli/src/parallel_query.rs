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
            query_agent_cli(question, name, config.timeout_secs).await
        }
    }
}

/// Query a local agent CLI and return the result.
async fn query_agent_cli(question: &str, agent_name: &str, timeout_secs: u64) -> ProviderResult {
    let start = std::time::Instant::now();

    let result = match agent_name {
        "claude" => run_agent_command("claude", &["--print", question], timeout_secs).await,
        "codex" => run_agent_command("codex", &["--quiet", question], timeout_secs).await,
        "copilot" => run_agent_command("gh", &["copilot", "explain", question], timeout_secs).await,
        "gemini" => run_agent_command("gemini", &["--prompt", question], timeout_secs).await,
        "amp" => run_agent_command("amp", &["--prompt", question], timeout_secs).await,
        other => {
            return ProviderResult {
                provider: other.to_string(),
                content: String::new(),
                model: None,
                duration_ms: Some(start.elapsed().as_millis() as u64),
                error: Some(format!("Unknown agent: {}", other)),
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
async fn run_agent_command(command: &str, args: &[&str], _timeout_secs: u64) -> Result<String> {
    let command = command.to_string();
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();

    tokio::task::spawn_blocking(move || {
        debug!(command = %command, args = ?args, "Running agent CLI command");

        let output = Command::new(&command)
            .args(&args)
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

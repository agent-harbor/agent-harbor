// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah research` — Deep research using AI services.
//!
//! This module implements the top-level `ah research` command, which produces
//! research documents by querying AI chat services. It supports batch production
//! with auto-generated filenames, custom templates, and multi-provider fan-out.

use crate::cloud_coding::{ChatService, ProviderResult};
use crate::config::Config;
use crate::parallel_query::{self, QueryConfig, render_filename_template};
use crate::provider_discovery::{self, SelectionMode};
use ah_config_types::ask::ThinkingLevel;
use ah_config_types::research::{ResearchConfig, ResearchService};
use anyhow::{Context, Result};
use clap::Args;
use std::io::{self, Read};
use std::path::PathBuf;
use tracing::debug;

/// Arguments for the `ah research` command.
#[derive(Args, Clone)]
#[command(
    about = "Deep research using AI",
    after_help = r#"EXAMPLES:
    # Single provider deep research
    ah research "What are the latest advances in quantum error correction?"

    # Produce research docs from all available services
    ah research --all --topic "quantum-error-correction" --output-dir ./research/

    # Custom filename template
    ah research --all --topic "rust-async" \
        --filename-template "{date}-{topic}-{provider}-{model}.md"

    # Use specific service with extra thinking
    ah research --service gemini --xthink "Compare RISC-V and ARM architectures"

    # Read question from file
    ah research --prompt-file research-brief.md --output results.md

CONFIGURATION:
    Settings in ~/.config/agent-harbor/config.toml:

    [research]
    service-preference = ["chatgpt", "gemini", "claude", "grok"]
    timeout = 600
    stream = true
    deep-research = true
    thinking-level = "deep-think"
    output-dir = "."
    filename-template = "{topic}-{provider}.md"
"#
)]
pub struct ResearchArgs {
    /// Research question (positional argument).
    #[arg(value_name = "QUESTION")]
    pub question: Option<String>,

    /// Read question from a file.
    #[arg(long, value_name = "FILE", conflicts_with = "question")]
    pub prompt_file: Option<std::path::PathBuf>,

    /// Use a specific chat service, skipping auto-selection.
    #[arg(long, value_name = "SERVICE")]
    pub service: Option<ChatService>,

    /// Fan out to ALL online chat services with configured browser profiles.
    #[arg(long)]
    pub all: bool,

    /// Also query local agents with active credentials.
    #[arg(long)]
    pub with_agents: bool,

    /// Only query local agents (no browser-automated services).
    #[arg(long, conflicts_with = "all", conflicts_with = "service")]
    pub only_agents: bool,

    /// Restrict to named services/agents (comma-separated).
    #[arg(long, value_delimiter = ',', value_name = "SERVICES")]
    pub include: Option<Vec<String>>,

    /// Skip named services/agents (comma-separated).
    #[arg(long, value_delimiter = ',', value_name = "SERVICES")]
    pub exclude: Option<Vec<String>>,

    /// Allow using services without an authenticated browser profile.
    #[arg(long)]
    pub allow_login: bool,

    /// Request a specific model (service-dependent).
    #[arg(long, value_name = "MODEL")]
    pub model: Option<String>,

    /// Browser profile for authentication.
    #[arg(long, value_name = "NAME")]
    pub browser_profile: Option<String>,

    /// Per-service timeout in seconds (default: 600).
    #[arg(long, value_name = "SECONDS")]
    pub timeout: Option<u64>,

    /// Enable streaming output.
    #[arg(long)]
    pub stream: bool,

    /// Disable streaming output.
    #[arg(long, conflicts_with = "stream")]
    pub no_stream: bool,

    /// JSON output mode.
    #[arg(long)]
    pub json: bool,

    /// Path to browser executable (bypasses Electron).
    #[arg(long, value_name = "PATH")]
    pub browser_executable: Option<std::path::PathBuf>,

    // Thinking level flags (mutually exclusive)
    /// Fast response, no extended thinking.
    #[arg(long, group = "thinking")]
    pub instant: bool,

    /// Enable thinking / reasoning mode.
    #[arg(long, group = "thinking")]
    pub think: bool,

    /// Extra thinking: higher reasoning budget.
    #[arg(long, group = "thinking")]
    pub xthink: bool,

    /// Maximum reasoning depth (default for research).
    #[arg(long, group = "thinking")]
    pub deep_think: bool,

    // Output file flags
    /// Write response to a markdown file instead of stdout.
    #[arg(short, long, value_name = "FILE")]
    pub output: Option<PathBuf>,

    /// Directory for output files (default: current dir).
    #[arg(long, value_name = "DIR")]
    pub output_dir: Option<PathBuf>,

    /// Topic name used in auto-generated filenames.
    #[arg(long, value_name = "NAME")]
    pub topic: Option<String>,

    /// Custom template for output filenames.
    /// Supports: {topic}, {provider}, {model}, {date}, {timestamp}
    #[arg(long, value_name = "TEMPLATE")]
    pub filename_template: Option<String>,
}

impl ResearchArgs {
    /// Default timeout for research (10 minutes).
    const DEFAULT_TIMEOUT: u64 = 600;

    /// Default research service preference (deep research capable services first).
    const DEFAULT_SERVICE_PREFERENCE: &'static [ResearchService] = &[
        ResearchService::Chatgpt,
        ResearchService::Gemini,
        ResearchService::Claude,
        ResearchService::Grok,
    ];

    /// Execute the `ah research` command.
    #[allow(clippy::disallowed_methods)]
    pub async fn run(self, config: &Config) -> Result<()> {
        let research_config = config.research().cloned().unwrap_or_default();

        // Resolve question
        let question = self.resolve_question()?;

        // Resolve thinking level (default: deep-think for research)
        let _thinking_level = self.resolve_thinking_level(&research_config);

        // Resolve streaming
        let stream = if self.stream {
            true
        } else if self.no_stream {
            false
        } else {
            research_config.stream_enabled()
        };

        // Resolve timeout (default: 600s for research)
        let timeout = self.timeout.or(research_config.timeout).unwrap_or(Self::DEFAULT_TIMEOUT);

        // Resolve deep research mode (default: true for research)
        let deep_research = research_config.deep_research.unwrap_or(true);

        // Determine selection mode
        let mode = if self.only_agents {
            SelectionMode::OnlyAgents
        } else if self.all {
            SelectionMode::All
        } else if let Some(service) = self.service {
            SelectionMode::Specific(service)
        } else {
            SelectionMode::First
        };

        // Discover available providers
        let browser_profile =
            self.browser_profile.as_deref().or(research_config.browser_profile.as_deref());

        let chat_services = if matches!(mode, SelectionMode::OnlyAgents) {
            Vec::new()
        } else {
            provider_discovery::discover_chat_services(browser_profile)
        };

        let agents = if self.with_agents || matches!(mode, SelectionMode::OnlyAgents) {
            provider_discovery::discover_agents().await
        } else {
            Vec::new()
        };

        let service_pref = research_config
            .service_preference
            .clone()
            .unwrap_or_else(|| Self::DEFAULT_SERVICE_PREFERENCE.to_vec());
        let agent_pref = research_config.agent_preference.clone().unwrap_or_else(|| {
            vec![
                "claude".to_string(),
                "codex".to_string(),
                "copilot".to_string(),
                "cursor".to_string(),
                "gemini".to_string(),
                "amp".to_string(),
            ]
        });

        let providers = provider_discovery::select_providers(
            chat_services,
            agents,
            &service_pref,
            &agent_pref,
            &mode,
            self.with_agents,
            self.include.as_deref(),
            self.exclude.as_deref(),
        );

        if providers.is_empty() {
            anyhow::bail!(
                "No available providers found for research.\n\n\
                 To set up a browser profile:\n  \
                 ah browser-profiles create default && ah browser-profiles login\n\n\
                 To use local agents:\n  \
                 ah research --only-agents \"your question\""
            );
        }

        debug!(
            providers = ?providers.iter().map(|p| p.name()).collect::<Vec<_>>(),
            "Selected research providers"
        );

        // Query providers
        let query_config = QueryConfig {
            timeout_secs: timeout,
            stream,
            browser_executable: self
                .browser_executable
                .clone()
                .or(research_config.browser_executable.clone()),
            deep_research,
        };

        let results = parallel_query::query_parallel(&question, &providers, &query_config).await;

        // Handle output
        if self.should_write_files() {
            self.write_output_files(&results, &research_config)?;
        } else if self.json {
            self.output_json(&question, &results)?;
        } else if let Some(ref output_path) = self.output {
            // Single --output file
            if let Some(result) = results.first() {
                if let Some(ref err) = result.error {
                    anyhow::bail!("[{}] Error: {}", result.provider, err);
                }
                std::fs::write(output_path, &result.content)
                    .with_context(|| format!("Failed to write to {}", output_path.display()))?;
                eprintln!("Written to {}", output_path.display());
            }
        } else if results.len() == 1 {
            self.output_single(&results[0])?;
        } else {
            self.output_multi(&results)?;
        }

        // Check if any provider had errors
        let errors: Vec<_> = results.iter().filter(|r| r.error.is_some()).collect();
        if errors.len() == results.len() {
            anyhow::bail!("All providers failed");
        }

        Ok(())
    }

    /// Resolve the question from positional arg, file, or stdin.
    fn resolve_question(&self) -> Result<String> {
        if let Some(ref q) = self.question {
            return Ok(q.clone());
        }

        if let Some(ref path) = self.prompt_file {
            let content = std::fs::read_to_string(path)
                .with_context(|| format!("Failed to read prompt file: {}", path.display()))?;
            if content.trim().is_empty() {
                anyhow::bail!("Prompt file is empty: {}", path.display());
            }
            return Ok(content);
        }

        if !atty::is(atty::Stream::Stdin) {
            let mut input = String::new();
            io::stdin().read_to_string(&mut input).context("Failed to read from stdin")?;
            if input.trim().is_empty() {
                anyhow::bail!("No question provided via stdin");
            }
            return Ok(input);
        }

        anyhow::bail!(
            "No research question provided.\n\n\
             Usage:\n  \
             ah research \"Your research question\"\n  \
             ah research --prompt-file brief.md\n  \
             cat brief.md | ah research"
        );
    }

    /// Resolve thinking level from flags and config.
    fn resolve_thinking_level(&self, config: &ResearchConfig) -> ThinkingLevel {
        if self.deep_think {
            ThinkingLevel::DeepThink
        } else if self.xthink {
            ThinkingLevel::Xthink
        } else if self.think {
            ThinkingLevel::Think
        } else if self.instant {
            ThinkingLevel::Instant
        } else {
            config.thinking_level_or_default()
        }
    }

    /// Check if we should write output files (--all + --topic, or --output-dir).
    fn should_write_files(&self) -> bool {
        self.topic.is_some() || self.output_dir.is_some()
    }

    /// Write results to output files using topic/template naming.
    #[allow(clippy::disallowed_methods)]
    fn write_output_files(
        &self,
        results: &[ProviderResult],
        research_config: &ResearchConfig,
    ) -> Result<()> {
        let output_dir = self
            .output_dir
            .as_deref()
            .or(research_config.output_dir.as_deref())
            .unwrap_or_else(|| std::path::Path::new("."));

        // Create output directory if it doesn't exist
        std::fs::create_dir_all(output_dir).with_context(|| {
            format!(
                "Failed to create output directory: {}",
                output_dir.display()
            )
        })?;

        let template = self
            .filename_template
            .as_deref()
            .unwrap_or_else(|| research_config.filename_template_or_default());

        for result in results {
            if result.error.is_some() && result.content.is_empty() {
                eprintln!(
                    "[{}] Skipped (error: {})",
                    result.provider,
                    result.error.as_deref().unwrap_or("unknown")
                );
                continue;
            }

            let filename = render_filename_template(
                template,
                self.topic.as_deref(),
                &result.provider,
                result.model.as_deref(),
            );

            let path = output_dir.join(&filename);
            std::fs::write(&path, &result.content)
                .with_context(|| format!("Failed to write to {}", path.display()))?;

            let duration = result
                .duration_ms
                .map(|d| format!(" ({:.1}s)", d as f64 / 1000.0))
                .unwrap_or_default();

            eprintln!("Written: {}{}", path.display(), duration);
        }

        Ok(())
    }

    /// Output a single provider result directly to stdout.
    #[allow(clippy::disallowed_methods)]
    fn output_single(&self, result: &ProviderResult) -> Result<()> {
        if let Some(ref err) = result.error {
            anyhow::bail!("[{}] Error: {}", result.provider, err);
        }
        println!("{}", result.content);
        Ok(())
    }

    /// Output multiple provider results with headers.
    #[allow(clippy::disallowed_methods)]
    fn output_multi(&self, results: &[ProviderResult]) -> Result<()> {
        for (i, result) in results.iter().enumerate() {
            if i > 0 {
                println!();
            }

            let model_info = result.model.as_deref().unwrap_or("unknown");
            let duration = result
                .duration_ms
                .map(|d| format!("{:.1}s", d as f64 / 1000.0))
                .unwrap_or_else(|| "?".to_string());

            println!(
                "[{}] ({}, {})",
                capitalize(&result.provider),
                model_info,
                duration
            );
            println!("{}", "\u{2500}".repeat(40));

            if let Some(ref err) = result.error {
                println!("Error: {}", err);
            } else {
                println!("{}", result.content);
            }
        }
        Ok(())
    }

    /// Output results in JSON format.
    #[allow(clippy::disallowed_methods)]
    fn output_json(&self, question: &str, results: &[ProviderResult]) -> Result<()> {
        let json = serde_json::json!({
            "question": question,
            "results": results.iter().map(|r| {
                serde_json::json!({
                    "provider": r.provider,
                    "content": r.content,
                    "model": r.model,
                    "duration_ms": r.duration_ms,
                    "error": r.error,
                })
            }).collect::<Vec<_>>()
        });
        println!("{}", serde_json::to_string_pretty(&json)?);
        Ok(())
    }
}

/// Capitalize the first letter of a string.
fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        None => String::new(),
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
    }
}

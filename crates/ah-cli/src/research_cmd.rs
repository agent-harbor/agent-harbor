// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah research` — Deep research using AI services (deprecated).
//!
//! This module implements the top-level `ah research` command. Deep research
//! functionality has been moved to `ah ask --deep-research`. This command is
//! kept for backward compatibility and will be repurposed for feature discovery.

use crate::ask::AskArgs;
use crate::cloud_coding::ChatService;
use crate::config::Config;
use anyhow::Result;
use clap::Args;
use std::path::PathBuf;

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
    /// Execute the `ah research` command.
    ///
    /// This delegates to `ah ask --deep-research` after printing a deprecation notice.
    #[allow(clippy::disallowed_methods)]
    pub async fn run(self, config: &Config) -> Result<()> {
        eprintln!(
            "Note: `ah research` for deep research has been moved to `ah ask --deep-research`. \
             The `ah research` command will be repurposed for feature discovery."
        );

        // Convert ResearchArgs into AskArgs with --deep-research enabled
        let ask_args = AskArgs {
            question: self.question,
            prompt_file: self.prompt_file,
            service: self.service,
            all: self.all,
            with_agents: self.with_agents,
            only_agents: self.only_agents,
            include: self.include,
            exclude: self.exclude,
            allow_login: self.allow_login,
            model: self.model,
            browser_profile: self.browser_profile,
            timeout: self.timeout,
            stream: self.stream,
            no_stream: self.no_stream,
            json: self.json,
            browser_executable: self.browser_executable,
            instant: self.instant,
            think: self.think,
            xthink: self.xthink,
            deep_think: self.deep_think,
            // Enable deep research mode
            deep_research: true,
            output: self.output,
            output_dir: self.output_dir,
            topic: self.topic,
            filename_template: self.filename_template,
        };

        ask_args.run(config).await
    }
}

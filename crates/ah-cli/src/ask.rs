// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah ask` — Quick answer from AI chat services and local agents.
//!
//! This module implements the top-level `ah ask` command, which queries AI
//! services for quick answers. It supports multi-provider fan-out, thinking
//! level control, deep research mode, and both browser-automated services
//! and local agent CLIs.

use crate::cloud_coding::{ChatService, ProviderResult};
use crate::config::Config;
use crate::parallel_query::{self, QueryConfig, render_filename_template};
use crate::provider_discovery::{self, Provider, SelectionMode};
use ah_config_types::ask::{AskConfig, ThinkingLevel};
use ah_config_types::research::ResearchConfig;
use anyhow::{Context, Result};
use clap::Args;
use std::io::{self, Read};
use std::path::PathBuf;
use tracing::debug;

/// Arguments for the `ah ask` command.
#[derive(Args, Clone)]
#[command(
    about = "Ask AI a question",
    after_help = r#"EXAMPLES:
    # Quick question
    ah ask "What is Rust?"

    # Use a specific service
    ah ask --service claude "Explain monads"

    # Fan out to all available services
    ah ask --all "Compare Rust and Go"

    # Enable extended thinking
    ah ask --think "Prove that sqrt(2) is irrational"

    # Maximum reasoning (ChatGPT "Pro Extended" / Gemini "Deep Think")
    ah ask --deep-think --timeout 1200 "Design a consensus protocol"

    # Clean answer straight to a file (ask is quiet by default — no logs)
    ah ask "What is Rust?" > answer.md

    # Long reasoning with progress logs visible, answer to a file
    ah ask --deep-think -v -o review.md --prompt-file brief.md

    # Read question from a file
    ah ask --prompt-file question.md

    # Pipe from stdin
    cat brief.md | ah ask

    # Also query local agents
    ah ask --with-agents "How do I set up CI?"

    # JSON output
    ah ask --json "What is 2+2?"

    # Deep Research feature (multi-step; NOT the same as --deep-think)
    ah ask --deep-research "What are the latest advances in quantum error correction?"

    # Deep research with file output
    ah ask --deep-research --all --topic "quantum-ec" --output-dir ./research/

REASONING MODES:
    --think / --xthink / --deep-think select the service's native reasoning level
    (deep-think ≈ ChatGPT "Pro Extended", Gemini "Deep Think"; needs an eligible
    subscription). --deep-research is a *different* feature: the service's multi-step
    research mode. `ah ask` prints only the answer to stdout; pass -v for logs.

CONFIGURATION:
    Settings in ~/.config/agent-harbor/config.toml:

    [ask]
    service-preference = ["chatgpt", "claude", "gemini", "grok"]
    timeout = 120
    stream = true
    thinking-level = "instant"
"#
)]
pub struct AskArgs {
    /// Question to ask (positional argument).
    #[arg(value_name = "QUESTION")]
    pub question: Option<String>,

    /// Read question (or attached document) from a file. When combined with a
    /// positional `QUESTION`, the file content is prepended before `QUESTION`.
    #[arg(long, value_name = "FILE")]
    pub prompt_file: Option<std::path::PathBuf>,

    /// Prepend the text of one or more UTF-8 files to the question (use
    /// `--upload` to attach a file).
    #[arg(
        short = 'f',
        long = "file",
        visible_alias = "attach-file",
        value_name = "FILE"
    )]
    pub files: Vec<std::path::PathBuf>,

    /// Attach FILE to the message as a real file attachment, unchanged
    /// (repeatable). Only chatgpt and gemini take uploads; the count, size and
    /// zip limits come from `[ask.upload-limits.<service>]`.
    #[arg(long = "upload", value_name = "FILE")]
    pub uploads: Vec<std::path::PathBuf>,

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

    /// Drive a REAL system Chromium (via Playwright) instead of the default
    /// Electron-hosted automated browser. VALUE is either a known browser name
    /// (`chromium`, `chrome`, `google-chrome`, `brave`, `edge`) resolved on
    /// PATH, or an absolute path to a browser executable.
    ///
    /// A real Chromium has a normal fingerprint and reads the managed profile's
    /// cookies natively, so it clears Cloudflare bot challenges that the Electron
    /// browser trips on ChatGPT. Opt-in; the default remains the Electron
    /// browser. The `--browser-executable` alias maps a bare path here.
    #[arg(long, value_name = "NAME_OR_PATH", alias = "browser-executable")]
    pub browser: Option<String>,

    /// Open a TEMPORARY / no-memory / no-history conversation, so the model
    /// neither reads nor writes cross-conversation memory (e.g. ChatGPT's
    /// Memory) and the chat is not saved to history.
    ///
    /// Defaults to `true` when invoked by an agent inside `IN_AGENT_SHELL`, and
    /// `false` for interactive human invocations. Pass `--incognito` (or
    /// `--incognito=yes`) to force temporary mode, or `--incognito=no` (or
    /// `--no-incognito`) to keep the conversation in history even inside
    /// `IN_AGENT_SHELL`. The `--temporary` alias is equivalent.
    #[arg(
        long,
        alias = "temporary",
        value_name = "BOOL",
        num_args = 0..=1,
        default_missing_value = "true",
        require_equals = true,
        value_parser = parse_boolish_flag,
    )]
    pub incognito: Option<bool>,

    /// Explicitly disable incognito / temporary mode (equivalent to `--incognito=no`).
    #[arg(long, conflicts_with = "incognito", hide = true)]
    pub no_incognito: bool,

    /// Continue the MOST RECENT conversation for the chosen service/profile,
    /// instead of starting a fresh chat, so the model keeps its prior context.
    /// Use for multi-turn workflows (send a review, then ask "now propose
    /// fixes" in the same thread).
    #[arg(long, conflicts_with = "all", conflicts_with = "only_agents")]
    pub continue_session: bool,

    /// Continue a SPECIFIC conversation by its service id (as surfaced by a
    /// previous `ah ask` on stderr / in `--json`). Implies continuing that
    /// thread rather than starting a fresh chat.
    #[arg(
        long,
        value_name = "ID",
        conflicts_with = "continue_session",
        conflicts_with = "all",
        conflicts_with = "only_agents"
    )]
    pub session: Option<String>,

    /// Per-service timeout in seconds (default: 120).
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

    /// Verbose output: show framework/browser-automation logs on stderr.
    ///
    /// By default `ah ask` is quiet — only the answer is printed (to stdout),
    /// so `ah ask "…" > answer.md` yields a clean file. Pass `-v` to see the
    /// underlying progress/diagnostics (equivalent to `--log-level debug`); an
    /// explicit `--log-level` always takes precedence over this flag.
    #[arg(short = 'v', long)]
    pub verbose: bool,

    // Thinking level flags (mutually exclusive). These select the chat service's
    // native reasoning mode on every query; the exact mode is provider-specific.
    /// Fast response, no extended thinking (default).
    #[arg(long, group = "thinking")]
    pub instant: bool,

    /// Enable thinking / reasoning mode (e.g. ChatGPT "Thinking", Gemini "Extended").
    #[arg(long, group = "thinking")]
    pub think: bool,

    /// Extra thinking: higher reasoning budget (e.g. ChatGPT "Extra High").
    #[arg(long, group = "thinking")]
    pub xthink: bool,

    /// Maximum reasoning depth — maps to ChatGPT "Pro Extended" / Gemini "Deep Think"
    /// (slowest, most capable; requires an eligible subscription). This selects the
    /// reasoning *level* only; it is NOT the same as `--deep-research` (which turns on
    /// the service's separate multi-step Deep Research feature).
    #[arg(long, visible_alias = "pro", group = "thinking")]
    pub deep_think: bool,

    // Deep research mode
    /// Enable the service's multi-step Deep Research feature (longer, browses/plans;
    /// defaults thinking to deep-think and timeout to 600s). Distinct from
    /// `--deep-think`, which only raises the reasoning level of a normal query.
    #[arg(long)]
    pub deep_research: bool,

    // Output file flags (usable always, but deep-research sets sensible defaults)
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

    /// Non-interactive mode: never fall back to an interactive login surface.
    ///
    /// When a profile is not authenticated (and best-effort session import does
    /// not restore it), `ah ask` fails fast with a `not_authenticated` error
    /// instead of launching a noVNC / local-desktop login surface that no human
    /// can complete in a headless run. Also settable via the global
    /// `--non-interactive` flag.
    #[arg(long)]
    pub non_interactive: bool,

    /// Attach one or more named context bundles as question context.
    ///
    /// Bundle names are declared under `[bundles.<name>]` in configuration
    /// (see `ah bundle --help` and `Configuration.md §[bundles.*]`). Comma-
    /// separated and repeatable. Each named bundle is packed (primer then
    /// include set) and prepended to the question before dispatch.
    #[arg(long, value_delimiter = ',', value_name = "NAMES")]
    pub attach_bundle: Vec<String>,

    /// The global `--repo` flag, which `main` copies in (as it does
    /// `--non-interactive`): the repository `--attach-bundle` packs from.
    /// `None` discovers it from the working directory.
    #[arg(skip)]
    pub repo: Option<String>,
}

impl AskArgs {
    /// Default timeout for deep research mode (10 minutes).
    const DEEP_RESEARCH_TIMEOUT: u64 = 600;

    /// Prepend the `--attach-bundle` bundles to `question`.
    fn with_attached_bundles(&self, config: &Config, question: String) -> Result<String> {
        if self.attach_bundle.is_empty() {
            return Ok(question);
        }
        // Packed exactly as `ah bundle <name> --stdout` packs it (the spec calls
        // the two equivalent): patterns resolved against the same repository,
        // and every attached bundle refused before any is packed when one of
        // its patterns matches no file.
        let repo_root = crate::bundle::bundle_repo_root(self.repo.as_deref())?;
        let bundles_config = config.bundles().cloned().unwrap_or_default();
        let mut attached = Vec::new();
        for name in &self.attach_bundle {
            let selected = crate::bundle::select_bundles_by_glob(name, &bundles_config)
                .with_context(|| format!("resolving bundle {name:?}"))?;
            if selected.is_empty() {
                anyhow::bail!(
                    "no bundle matched {name:?}; use `ah bundle --list` to see configured bundles"
                );
            }
            attached.extend(selected);
        }
        crate::bundle::refuse_unmatched_patterns(
            attached.iter().map(|(name, cfg)| (name.as_str(), *cfg)),
            &repo_root,
        )?;
        let mut bundle_sections: Vec<String> = Vec::new();
        for (bundle_name, bundle_cfg) in &attached {
            let content =
                crate::bundle::pack_bundle(bundle_name, bundle_cfg, &repo_root, None, None)
                    .with_context(|| format!("packing bundle {bundle_name:?}"))?;
            bundle_sections.push(content);
        }
        bundle_sections.push(question);
        Ok(bundle_sections.join("\n\n---\n\n"))
    }

    /// Execute the `ah ask` command.
    #[allow(clippy::disallowed_methods)]
    pub async fn run(self, config: &Config) -> Result<()> {
        let ask_config = config.ask().cloned().unwrap_or_default();
        let research_config = config.research().cloned().unwrap_or_default();

        // Resolve question from positional arg, --prompt-file, or stdin
        let base_question = self.resolve_question()?;

        // Resolve and prepend named bundle context (--attach-bundle).
        let question = self.with_attached_bundles(config, base_question)?;

        // Inspect `--upload` files before any service is contacted: a bad path,
        // a refused shape or an over-long question fails here, loudly.
        let uploads = if self.uploads.is_empty() {
            Vec::new()
        } else {
            if self.deep_research {
                anyhow::bail!(
                    "--upload cannot be combined with --deep-research: the deep-research path \
                     attaches no files"
                );
            }
            crate::ask_upload::check_upload_question(&question)?;
            crate::ask_upload::inspect_uploads(&self.uploads)?
        };

        // Resolve thinking level (deep-research defaults to deep-think). This
        // selects the browser adapter's reasoning mode (e.g. deep-think →
        // ChatGPT "Pro Extended") on every query.
        let thinking_level = self.resolve_thinking_level(&ask_config);

        // Resolve streaming
        let stream = if self.stream {
            true
        } else if self.no_stream {
            false
        } else if self.deep_research {
            research_config.stream_enabled()
        } else {
            ask_config.stream_enabled()
        };

        // Resolve timeout (deep-research defaults to 600s)
        let timeout = self.timeout.unwrap_or_else(|| {
            if self.deep_research {
                research_config.timeout.unwrap_or(Self::DEEP_RESEARCH_TIMEOUT)
            } else {
                ask_config.timeout_or_default()
            }
        });

        // Resolve deep research flag
        let deep_research = if self.deep_research {
            research_config.deep_research.unwrap_or(true)
        } else {
            false
        };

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
            self.browser_profile.as_deref().or(ask_config.browser_profile.as_deref());

        let chat_services = if matches!(mode, SelectionMode::OnlyAgents) {
            Vec::new()
        } else {
            provider_discovery::discover_chat_services(browser_profile)
        };

        let agents = if self.with_agents || matches!(mode, SelectionMode::OnlyAgents) {
            provider_discovery::discover_agents(
                provider_discovery::AgentAuthPolicy::RequireLocalCredentials,
            )
            .await
        } else {
            Vec::new()
        };

        let service_pref = ask_config.service_preference_or_default();
        let agent_pref = ask_config.agent_preference_or_default();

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
                "No available providers found.\n\n\
                 To set up a browser profile:\n  \
                 ah browser-profiles create default && ah browser-profiles login\n\n\
                 To use local agents:\n  \
                 ah ask --only-agents \"your question\"\n\n\
                 To allow managed login acquisition:\n  \
                 ah ask --allow-login \"your question\""
            );
        }

        debug!(
            providers = ?providers.iter().map(|p| p.name()).collect::<Vec<_>>(),
            "Selected providers"
        );

        if !uploads.is_empty() {
            let (services, agents): (Vec<String>, Vec<String>) = (
                providers
                    .iter()
                    .filter_map(|p| match p {
                        Provider::ChatService { service, .. } => Some(service.to_provider_string()),
                        Provider::Agent { .. } => None,
                    })
                    .collect(),
                providers
                    .iter()
                    .filter_map(|p| match p {
                        Provider::Agent { name } => Some(name.clone()),
                        Provider::ChatService { .. } => None,
                    })
                    .collect(),
            );
            check_uploads_for_providers(&services, &agents, &uploads, &ask_config)?;
        }

        // Resolve conversation continuation. Default (neither flag) starts a
        // fresh chat, preserving backward compatibility. `--session <ID>`
        // targets a specific thread; `--continue-session` continues the most
        // recent one for the profile.
        let continuation = crate::cloud_coding::ChatContinuation {
            conversation_id: self.session.clone(),
            continue_session: self.continue_session,
        };

        let browser_arg = self
            .browser
            .clone()
            .or_else(|| std::env::var("AH_BROWSER").ok().filter(|v| !v.trim().is_empty()));
        let browser_engine = match browser_arg.as_deref() {
            Some(arg) => crate::browser_engine::BrowserEngine::resolve(Some(arg))?,
            None if cfg!(target_os = "linux")
                && providers.iter().any(|p| {
                    matches!(
                        p,
                        crate::provider_discovery::Provider::ChatService {
                            service: ChatService::ChatGpt,
                            ..
                        }
                    )
                }) =>
            {
                crate::browser_engine::BrowserEngine::resolve(Some("chromium"))
                    .unwrap_or(crate::browser_engine::BrowserEngine::Electron)
            }
            None => crate::browser_engine::BrowserEngine::Electron,
        };

        // Query providers
        let query_config = QueryConfig {
            uploads: uploads.clone(),
            timeout_secs: timeout,
            stream,
            deep_research,
            thinking_level,
            continuation,
            browser_engine,
            incognito: self.resolve_incognito(),
            non_interactive: self.non_interactive,
            // The interactive CLI path: the developer's own agent credentials
            // are the credentials. A deployment that pins agents at its LLM
            // proxy does so through the ask endpoint, not here.
            agent_llm_endpoint: None,
            delivery_log: crate::ask_upload::DeliveryLog::for_run(self.verbose),
        };

        let results = parallel_query::query_parallel(&question, &providers, &query_config).await;

        // Surface the conversation id(s) so a caller can target a follow-up with
        // `--session <id>` (or `--continue-session`). Printed to stderr so it
        // never pollutes the answer on stdout; also included in `--json`.
        for result in &results {
            if let Some(ref id) = result.conversation_id {
                eprintln!("Conversation id [{}]: {}", result.provider, id);
            }
        }

        // Record what each answering service was given. A successful result
        // with uploads has passed `verify_attached`, so the inspected list is
        // exactly what the host reported attaching.
        if !uploads.is_empty() {
            for result in results.iter().filter(|r| r.error.is_none()) {
                for line in crate::ask_upload::attached_lines(&result.provider, &uploads) {
                    eprintln!("{line}");
                }
            }
        }

        // Handle output
        if self.should_write_files() {
            self.write_output_files(&results, &research_config)?;
        } else if self.json {
            self.output_json(&question, &results, &uploads)?;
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

        // A deep-research run inside a recorded Agent Harbor session records
        // its briefs with that session (Public-Telemetry-Badges). Outside a
        // session there is no recorder, and nothing is recorded.
        if deep_research {
            let socket =
                crate::agent::turn_boundary::recorder_socket(|name| std::env::var(name).ok());
            record_deep_research_briefs(&results, socket.as_deref(), now_unix_secs()).await;
        }

        // Check if any provider had errors
        let errors: Vec<_> = results.iter().filter(|r| r.error.is_some()).collect();
        if errors.len() == results.len() {
            anyhow::bail!("All providers failed");
        }

        Ok(())
    }

    /// Resolve whether this query should run in incognito / temporary mode.
    ///
    /// Precedence:
    /// 1. Explicit `--no-incognito` -> `false`
    /// 2. Explicit `--incognito` / `--incognito=<bool>` -> that boolean
    /// 3. `IN_AGENT_SHELL` environment variable set (non-empty and not `0`/`false`/`no`) -> `true`
    /// 4. Default -> `false`
    pub fn resolve_incognito(&self) -> bool {
        self.resolve_incognito_with_env(std::env::var("IN_AGENT_SHELL").ok().as_deref())
    }

    pub fn resolve_incognito_with_env(&self, in_agent_shell: Option<&str>) -> bool {
        if self.no_incognito {
            return false;
        }
        if let Some(explicit) = self.incognito {
            return explicit;
        }
        in_agent_shell.map(str::trim).is_some_and(|v| {
            !v.is_empty()
                && !matches!(
                    v.to_ascii_lowercase().as_str(),
                    "0" | "false" | "no" | "off"
                )
        })
    }

    /// Resolve the question from attached files (`-f`/`--file`), `--prompt-file`,
    /// positional `QUESTION`, or stdin.
    #[allow(clippy::disallowed_methods)]
    fn resolve_question(&self) -> Result<String> {
        let mut sections: Vec<String> = Vec::new();

        for path in &self.files {
            let content = read_text_attachment(path)?;
            if content.trim().is_empty() {
                anyhow::bail!("Attached file is empty: {}", path.display());
            }
            sections.push(content);
        }

        if let Some(ref path) = self.prompt_file {
            let content = std::fs::read_to_string(path)
                .with_context(|| format!("Failed to read prompt file: {}", path.display()))?;
            if content.trim().is_empty() {
                anyhow::bail!("Prompt file is empty: {}", path.display());
            }
            sections.push(content);
        }

        if let Some(ref q) = self.question {
            if !q.trim().is_empty() {
                sections.push(q.clone());
            }
        }

        if !sections.is_empty() {
            return Ok(sections.join("\n\n---\n\n"));
        }

        // Stdin (when piped, not a TTY)
        if !atty::is(atty::Stream::Stdin) {
            let mut input = String::new();
            io::stdin().read_to_string(&mut input).context("Failed to read from stdin")?;
            if input.trim().is_empty() {
                anyhow::bail!("No question provided via stdin");
            }
            return Ok(input);
        }

        // No input provided
        anyhow::bail!(
            "No question provided.\n\n\
             Usage:\n  \
             ah ask \"What is Rust?\"\n  \
             ah ask --prompt-file question.md\n  \
             cat brief.md | ah ask"
        );
    }

    /// Resolve the thinking level from flags and config.
    ///
    /// When `--deep-research` is active and no explicit thinking flag is set,
    /// defaults to `DeepThink` instead of the normal ask default (`Instant`).
    fn resolve_thinking_level(&self, config: &AskConfig) -> ThinkingLevel {
        if self.deep_think {
            ThinkingLevel::DeepThink
        } else if self.xthink {
            ThinkingLevel::Xthink
        } else if self.think {
            ThinkingLevel::Think
        } else if self.instant {
            ThinkingLevel::Instant
        } else if self.deep_research {
            // Deep research defaults to deep-think unless overridden
            ThinkingLevel::DeepThink
        } else {
            config.thinking_level_or_default()
        }
    }

    /// Check if we should write output files (--topic or --output-dir present).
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

            // Header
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
    fn output_json(
        &self,
        question: &str,
        results: &[ProviderResult],
        uploads: &[crate::ask_upload::UploadFile],
    ) -> Result<()> {
        println!(
            "{}",
            serde_json::to_string_pretty(&results_json(question, results, uploads))?
        );
        Ok(())
    }
}

/// The `--json` document: one entry per provider. With `--upload`, each
/// successful entry records the files it was given as `attachments`
/// (`name`, `bytes`, `sha256`); a failed one records none, because nothing it
/// returned can be tied to them.
fn results_json(
    question: &str,
    results: &[ProviderResult],
    uploads: &[crate::ask_upload::UploadFile],
) -> serde_json::Value {
    serde_json::json!({
        "question": question,
        "results": results.iter().map(|r| {
            let mut entry = serde_json::json!({
                "provider": r.provider,
                "content": r.content,
                "model": r.model,
                "duration_ms": r.duration_ms,
                "error": r.error,
                "conversation_id": r.conversation_id,
            });
            // Only a successful result of a run with uploads says what it was
            // given; the key is absent everywhere else.
            if r.error.is_none() && !uploads.is_empty() {
                let attachments: Vec<crate::ask_upload::AttachedFile> =
                    uploads.iter().map(crate::ask_upload::AttachedFile::from).collect();
                entry["attachments"] = serde_json::json!(attachments);
            }
            entry
        }).collect::<Vec<_>>()
    })
}

/// Read a `-f` file as text. A file that is not UTF-8 is refused, never
/// re-encoded or concatenated as bytes: `--upload` is how a binary file or an
/// archive is sent.
fn read_text_attachment(path: &std::path::Path) -> Result<String> {
    let bytes = std::fs::read(path)
        .with_context(|| format!("Failed to read attached file: {}", path.display()))?;
    String::from_utf8(bytes).map_err(|_| {
        anyhow::anyhow!(
            "-f {} is not UTF-8 text; -f pastes text into the question. Use --upload {} to \
             attach it as a file.",
            path.display(),
            path.display()
        )
    })
}

/// Refuse `--upload` for any selected provider that cannot take it, and hold
/// the files to each chat service's limits.
///
/// `services` are the selected browser chat services by provider name,
/// `agents` the selected local agent CLIs.
fn check_uploads_for_providers(
    services: &[String],
    agents: &[String],
    uploads: &[crate::ask_upload::UploadFile],
    ask_config: &AskConfig,
) -> Result<()> {
    if let Some(agent) = agents.first() {
        anyhow::bail!(
            "--upload attaches files through a browser chat service; the local agent {agent} \
             cannot take it (services that can: {})",
            crate::ask_upload::UPLOAD_SERVICES.join(", ")
        );
    }
    for service in services {
        let Some(limits) = ask_config.upload_limits_for(service) else {
            anyhow::bail!(
                "--upload is not supported for {service} (services that take uploads: {})",
                crate::ask_upload::UPLOAD_SERVICES.join(", ")
            );
        };
        crate::ask_upload::check_upload_limits(service, uploads, &limits)?;
    }
    Ok(())
}

/// Capitalize the first letter of a string.
fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        None => String::new(),
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
    }
}

/// How long `ah ask` waits for the recorder to acknowledge one brief.
const RECORDER_DEADLINE: std::time::Duration = std::time::Duration::from_secs(3);

/// The current Unix time in seconds (0 before the epoch).
fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Record the briefs of a deep-research run with the enclosing session's
/// recorder (`specs/Public-Telemetry-Badges.md` § "Deep research briefs"):
/// one `DeepResearchCompleted` notification per provider whose brief
/// completed — no error, non-empty content — carrying the provider and the
/// blinded brief id, never the brief. `socket` is the recorder IPC endpoint
/// the session exports (`None` outside a recorded session, when nothing is
/// sent). Returns how many briefs the recorder accepted.
///
/// Best effort: a recorder that is gone, refuses or does not answer within
/// [`RECORDER_DEADLINE`] is logged at debug level and never fails the ask,
/// whose answer the user already has.
pub(crate) async fn record_deep_research_briefs(
    results: &[ProviderResult],
    socket: Option<&std::path::Path>,
    completed_at: u64,
) -> usize {
    let Some(socket) = socket else {
        debug!("no recorder socket in the environment; deep-research briefs are not recorded");
        return 0;
    };
    let client = ah_recorder::ipc::IpcClient::new(socket.to_path_buf());
    let mut recorded = 0;
    for result in results.iter().filter(|r| r.error.is_none() && !r.content.trim().is_empty()) {
        let provider = ah_badge_attribution::research::provider_for(&result.provider);
        let brief_id = ah_badge_attribution::research::brief_id(&result.content);
        match tokio::time::timeout(
            RECORDER_DEADLINE,
            client.notify_deep_research_completed(provider, &brief_id, completed_at),
        )
        .await
        {
            Ok(Ok(response)) if response.is_success() => recorded += 1,
            Ok(Ok(response)) => debug!(
                provider = %result.provider,
                "the recorder refused the deep-research brief: {}",
                response.error_message().unwrap_or_default()
            ),
            Ok(Err(error)) => debug!(
                provider = %result.provider,
                "could not record the deep-research brief: {error}"
            ),
            Err(_) => debug!(
                provider = %result.provider,
                "the recorder did not acknowledge the deep-research brief in time"
            ),
        }
    }
    recorded
}

fn parse_boolish_flag(raw: &str) -> std::result::Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "y" | "1" | "on" => Ok(true),
        "false" | "no" | "n" | "0" | "off" => Ok(false),
        other => Err(format!(
            "invalid boolean value '{other}' (expected yes/no/true/false/1/0)"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    /// M1's argument surface, parsed the way clap actually parses it.
    ///
    /// `ah ask` had no test module at all until the M24 sweep audited M1 and
    /// found its "unit tests for argument parsing" deliverable unmet. The
    /// flags below are the ones M1 exists for, and the two that are easiest to
    /// confuse — `--deep-research` (the service's multi-step research FEATURE)
    /// and `--deep-think` (a reasoning LEVEL) — are pinned apart deliberately,
    /// because the help text has to explain the difference twice and a parser
    /// that collapsed them would look correct in every other test.
    #[derive(Parser)]
    struct AskHarness {
        #[command(flatten)]
        ask: AskArgs,
    }

    fn parse(argv: &[&str]) -> AskArgs {
        let mut full = vec!["ah-ask"];
        full.extend_from_slice(argv);
        AskHarness::try_parse_from(full).expect("the ask flags must parse").ask
    }

    #[test]
    fn upload_is_repeatable_and_separate_from_the_text_file_flag() {
        let args = parse(&["--upload", "a.md", "--upload", "b.zip", "-f", "c.md", "Q"]);
        assert_eq!(
            args.uploads,
            vec![
                std::path::PathBuf::from("a.md"),
                std::path::PathBuf::from("b.zip")
            ]
        );
        assert_eq!(args.files, vec![std::path::PathBuf::from("c.md")]);
    }

    #[test]
    fn a_non_utf8_text_file_is_refused_and_pointed_at_upload() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("bundle.zip");
        std::fs::write(&binary, [b'P', b'K', 3, 4, 0xff, 0xfe, 0x00]).unwrap();
        let error = read_text_attachment(&binary).unwrap_err().to_string();
        assert!(error.contains("is not UTF-8 text"), "{error}");
        assert!(error.contains("--upload"), "{error}");
        let text = dir.path().join("notes.md");
        std::fs::write(&text, "plain text").unwrap();
        assert_eq!(read_text_attachment(&text).unwrap(), "plain text");
    }

    fn uploaded(name: &str, zip_entries: Option<usize>) -> crate::ask_upload::UploadFile {
        crate::ask_upload::UploadFile {
            path: std::path::PathBuf::from(format!("/tmp/{name}")),
            name: name.to_string(),
            bytes: 10,
            sha256: "ab".to_string(),
            zip_entries,
        }
    }

    #[test]
    fn uploads_go_only_to_services_that_take_them_within_their_limits() {
        let config = AskConfig::default();
        let files = [uploaded("a.md", None), uploaded("b.md", None)];
        let services = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        check_uploads_for_providers(&services(&["chatgpt", "gemini"]), &[], &files, &config)
            .unwrap();

        let agent = check_uploads_for_providers(&[], &services(&["codex"]), &files, &config)
            .unwrap_err()
            .to_string();
        assert!(agent.contains("local agent codex"), "{agent}");
        let claude = check_uploads_for_providers(&services(&["claude"]), &[], &files, &config)
            .unwrap_err()
            .to_string();
        assert!(claude.contains("not supported for claude"), "{claude}");
        // One service of a fan-out that cannot take a zip refuses the whole run.
        let zip = [uploaded("bundle.zip", Some(3))];
        let refused =
            check_uploads_for_providers(&services(&["gemini", "chatgpt"]), &[], &zip, &config)
                .unwrap_err()
                .to_string();
        assert!(
            refused.contains("[ask.upload-limits.chatgpt] accept-zip"),
            "{refused}"
        );
        check_uploads_for_providers(&services(&["gemini"]), &[], &zip, &config).unwrap();
    }

    #[test]
    fn the_json_output_records_attachments_on_successful_results_only() {
        let ok = ProviderResult {
            provider: "gemini".to_string(),
            content: "answer".to_string(),
            ..Default::default()
        };
        let failed = ProviderResult {
            provider: "chatgpt".to_string(),
            error: Some("timed out".to_string()),
            ..Default::default()
        };
        let json = results_json("Q", &[ok, failed], &[uploaded("a.md", None)]);
        assert_eq!(
            json["results"][0]["attachments"],
            serde_json::json!([{"name": "a.md", "bytes": 10, "sha256": "ab"}])
        );
        assert!(
            json["results"][1].get("attachments").is_none(),
            "a failed result names no attachments: {json}"
        );
        let none = results_json("Q", &[ProviderResult::default()], &[]);
        assert!(
            none["results"][0].get("attachments").is_none(),
            "a run without --upload has no attachments key: {none}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn deep_research_is_a_separate_flag_from_deep_think() {
        let research = parse(&["--deep-research", "What is Rust's borrow checker?"]);
        assert!(research.deep_research);
        assert!(
            !research.deep_think,
            "--deep-research must not imply --deep-think at the FLAG level"
        );
        assert_eq!(
            research.question.as_deref(),
            Some("What is Rust's borrow checker?")
        );

        let think = parse(&["--deep-think", "q"]);
        assert!(think.deep_think);
        assert!(!think.deep_research);

        let pro = parse(&["--pro", "q"]);
        assert!(pro.deep_think, "--pro is a visible alias for --deep-think");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn incognito_defaults_to_true_inside_agent_shell_unless_explicitly_overridden() {
        let default_args = parse(&["What is 2+2?"]);
        assert!(!default_args.resolve_incognito_with_env(None));
        assert!(!default_args.resolve_incognito_with_env(Some("")));
        assert!(!default_args.resolve_incognito_with_env(Some("0")));
        assert!(default_args.resolve_incognito_with_env(Some("1")));
        assert!(default_args.resolve_incognito_with_env(Some("true")));

        let explicit_yes = parse(&["--incognito", "What is 2+2?"]);
        assert!(explicit_yes.resolve_incognito_with_env(None));
        assert!(explicit_yes.resolve_incognito_with_env(Some("1")));

        let explicit_no = parse(&["--incognito=no", "What is 2+2?"]);
        assert!(!explicit_no.resolve_incognito_with_env(None));
        assert!(
            !explicit_no.resolve_incognito_with_env(Some("1")),
            "--incognito=no must override IN_AGENT_SHELL=1"
        );
        assert_eq!(explicit_no.question.as_deref(), Some("What is 2+2?"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn deep_research_raises_the_thinking_level_without_overriding_an_explicit_one() {
        let config = AskConfig::default();
        // The documented default: deep research reasons at deep-think depth.
        assert_eq!(
            parse(&["--deep-research", "q"]).resolve_thinking_level(&config),
            ThinkingLevel::DeepThink
        );
        // …but an explicit level still wins, or `--deep-research --instant`
        // would silently cost what the operator was trying not to spend.
        assert_eq!(
            parse(&["--deep-research", "--instant", "q"]).resolve_thinking_level(&config),
            ThinkingLevel::Instant
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_batch_form_parses_and_selects_every_provider() {
        let args = parse(&[
            "--deep-research",
            "--all",
            "--output-dir",
            "/tmp/research",
            "--topic",
            "borrow-checker",
            "What is Rust's borrow checker?",
        ]);
        assert!(args.deep_research);
        assert!(
            args.all,
            "--all is what makes this a fan-out rather than one answer"
        );
        assert_eq!(
            args.output_dir.as_deref(),
            Some(std::path::Path::new("/tmp/research"))
        );
        assert_eq!(args.topic.as_deref(), Some("borrow-checker"));
        assert!(
            args.should_write_files(),
            "a batch run must write files rather than printing to stdout"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_batch_run_writes_one_file_per_provider_and_skips_the_ones_that_failed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let args = parse(&[
            "--deep-research",
            "--all",
            "--output-dir",
            dir.path().to_str().expect("utf-8 tempdir"),
            "--topic",
            "borrow-checker",
            "q",
        ]);

        let results = vec![
            ProviderResult {
                provider: "chatgpt".to_string(),
                content: "chatgpt says ownership".to_string(),
                ..Default::default()
            },
            ProviderResult {
                provider: "gemini".to_string(),
                content: "gemini says lifetimes".to_string(),
                ..Default::default()
            },
            // A provider that failed contributes no file. Writing an empty one
            // would put a document on disk that reads as an answer.
            ProviderResult {
                provider: "grok".to_string(),
                content: String::new(),
                error: Some("not authenticated".to_string()),
                ..Default::default()
            },
        ];

        args.write_output_files(&results, &ResearchConfig::default())
            .expect("the batch write must succeed");

        assert_eq!(
            std::fs::read_to_string(dir.path().join("borrow-checker-chatgpt.md"))
                .expect("chatgpt's file"),
            "chatgpt says ownership"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("borrow-checker-gemini.md"))
                .expect("gemini's file"),
            "gemini says lifetimes"
        );
        assert!(
            !dir.path().join("borrow-checker-grok.md").exists(),
            "a provider that errored must not leave an empty answer behind"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_custom_filename_template_reaches_the_written_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let args = parse(&[
            "--output-dir",
            dir.path().to_str().expect("utf-8 tempdir"),
            "--topic",
            "bc",
            "--filename-template",
            "{provider}--{topic}.md",
            "q",
        ]);
        args.write_output_files(
            &[ProviderResult {
                provider: "claude".to_string(),
                content: "answer".to_string(),
                ..Default::default()
            }],
            &ResearchConfig::default(),
        )
        .expect("write");
        assert!(dir.path().join("claude--bc.md").exists());
    }

    /// A deep-research run records each completed brief with its session's
    /// recorder, over the real recorder IPC socket: the recorder receives the
    /// provider and the blinded brief id of every provider that answered, and
    /// nothing for one that failed or returned nothing. The brief text never
    /// crosses the socket. No mock: a real `IpcServer` stands in for the
    /// recorder's socket, and the test answers its commands as the recorder
    /// does.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn deep_research_briefs_are_recorded_with_the_session_recorder() {
        use ah_rest_api_contract::DeepResearchProvider;
        use std::sync::Arc;
        use std::sync::atomic::AtomicU64;

        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("recorder.sock");
        let (server, mut commands) = ah_recorder::ipc::IpcServer::start(
            ah_recorder::ipc::IpcServerConfig {
                socket_path: socket.clone(),
                daemon_spawner: None,
            },
            Arc::new(AtomicU64::new(0)),
        )
        .await
        .expect("start the recorder IPC server");
        let recorder = tokio::spawn(async move {
            let mut received = Vec::new();
            while let Some(command) = commands.recv().await {
                match command {
                    ah_recorder::ipc::IpcCommand::DeepResearchCompleted {
                        provider,
                        brief_id,
                        completed_at,
                        response_tx,
                    } => {
                        received.push((provider, brief_id, completed_at));
                        let _ = response_tx.send(ah_recorder::ipc::Response::success(0, 0, 0));
                        if received.len() == 2 {
                            return received;
                        }
                    }
                    other => panic!("only deep-research notifications are sent: {other:?}"),
                }
            }
            received
        });

        let brief = "Findings: the private roadmap says X.";
        let results = [
            ProviderResult {
                provider: "chatgpt".to_string(),
                content: brief.to_string(),
                ..Default::default()
            },
            ProviderResult {
                provider: "grok".to_string(),
                error: Some("timed out".to_string()),
                ..Default::default()
            },
            ProviderResult {
                provider: "claude".to_string(),
                content: "   \n".to_string(),
                ..Default::default()
            },
            ProviderResult {
                provider: "gemini".to_string(),
                content: "Second brief".to_string(),
                ..Default::default()
            },
        ];
        let recorded = record_deep_research_briefs(&results, Some(&socket), 1_700_000_000).await;
        assert_eq!(recorded, 2, "the two completed briefs, and only those");
        let received = recorder.await.expect("recorder task");
        server.shutdown().await;
        assert_eq!(
            received,
            vec![
                (
                    DeepResearchProvider::ChatgptPro,
                    ah_badge_attribution::research::brief_id(brief),
                    1_700_000_000
                ),
                (
                    DeepResearchProvider::GeminiDeepResearch,
                    ah_badge_attribution::research::brief_id("Second brief"),
                    1_700_000_000
                ),
            ]
        );
        assert!(
            received.iter().all(|(_, id, _)| !id.contains("roadmap")),
            "only the blinded id crosses the socket"
        );

        // Outside a recorded session nothing is sent and nothing fails.
        assert_eq!(record_deep_research_briefs(&results, None, 1).await, 0);
    }

    /// A `Config` holding only `[bundles.*]`, as the loader deserializes it.
    fn config_with_bundles(bundles: serde_json::Value) -> Config {
        serde_json::from_value(serde_json::json!({ "bundles": bundles }))
            .expect("a config holding only bundles deserializes")
    }

    // ── --attach-bundle packs from the --repo repository ────────────────
    // specs/CLI/ai-workflow.md: `ah ask --attach-bundle <name>` is "equivalent
    // to piping ah bundle --stdout", and `ah bundle` packs its patterns from
    // the repository of specs/Configuration.md § "Repository discovery":
    // `--repo` when given. The test's working directory (the crate) holds
    // none of the fixture's files, so only resolution against `--repo` finds
    // them; packing from the working directory sent the question with the
    // bundle's documents silently absent.
    #[test]
    #[serial_test::parallel(env)]
    fn attach_bundle_packs_from_the_repository_named_by_repo() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::write(
            repo.path().join("ask-attached-doc.md"),
            "ATTACHED-FROM-REPO\n",
        )
        .unwrap();
        assert!(!std::env::current_dir().unwrap().join("ask-attached-doc.md").exists());
        let config = config_with_bundles(serde_json::json!({
            "probe": { "include": ["ask-attached-doc.md"] }
        }));
        let mut args = parse(&["--attach-bundle", "probe", "Q?"]);
        args.repo = Some(repo.path().to_string_lossy().into_owned());

        let question = args
            .with_attached_bundles(&config, "Q?".to_string())
            .expect("a bundle whose file exists under --repo attaches");
        assert!(
            question.contains("ATTACHED-FROM-REPO") && question.ends_with("Q?"),
            "the bundle from --repo precedes the question; got:\n{question}"
        );
    }

    // ── --attach-bundle refuses a pattern that matches no file ──────────
    // specs/Spec-Writing.md: "a bundle whose `include` or `primer` pattern
    // matches no file is refused rather than packed without that document".
    // The question must not be sent with the document missing: every
    // unmatched pattern of every attached bundle is named, before anything is
    // packed.
    #[test]
    #[serial_test::parallel(env)]
    fn attach_bundle_with_an_unmatched_pattern_is_refused() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::write(repo.path().join("present.md"), "PRESENT\n").unwrap();
        let config = config_with_bundles(serde_json::json!({
            "good": { "include": ["present.md"] },
            "bad": { "include": ["present.md", "renamed-away.md"], "primer": ["gone-*.md"] },
        }));
        let mut args = parse(&["--attach-bundle", "good,bad", "Q?"]);
        args.repo = Some(repo.path().to_string_lossy().into_owned());

        let err = args
            .with_attached_bundles(&config, "Q?".to_string())
            .expect_err("an attached bundle with an unmatched pattern is refused");
        let message = format!("{err:#}");
        for pattern in ["renamed-away.md", "gone-*.md"] {
            assert!(
                message.contains(pattern),
                "the refusal names {pattern:?}; got: {message}"
            );
        }
    }
}

// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah research` — Feature discovery for new projects.
//!
//! Given a project description (e.g., "Build me a clone of product P with features X, Y, Z"), this command
//! fans out research queries to discover the features needed, then writes each
//! feature as an org-mode file and generates a `Feature-Index.org`.
//!
//! Legacy deep-research flags are detected and delegated to `ah ask --deep-research`
//! with a deprecation notice.

use crate::ask::AskArgs;
use crate::cloud_coding::ChatService;
use crate::config::Config;
use crate::parallel_query::{self, QueryConfig};
use crate::provider_discovery::{self, SelectionMode};
use crate::spec::{
    RefinementDomain, SpecConsolidateArgs, SpecRefineArgs, SpecRefineLoopMode, SpecStatusArgs,
};
use crate::spec_authoritative::{AuthoritativeProposal, DeveloperFeatureRef, FeatureOrigin};
use ah_lib_loader::AhLib;
use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use std::path::PathBuf;
use tracing::debug;

/// `ah research` subcommands mirroring `ah spec new/refine/consolidate/status`.
///
/// M7 generalizes the `ah spec` refinement runtime to `ah research`, where
/// **completeness is the analogue of soundness**. `new` is the analogue of
/// `ah spec new`; `refine`/`consolidate`/`status` reuse the M4/M5/M6 runtime
/// verbatim through [`RefinementDomain::Research`], which only re-points the
/// ledger root (`.feature-discovery`), the review-dispatch framing (facet angles
/// probing for missing coverage), and the agentic driver workflow
/// (`subagent-feature-discovery.md`). Everything else — the four-signal gate,
/// per-round checkpoint discipline, consolidation, contradiction detection, and
/// ledger bookkeeping — is shared with `ah spec`.
/// Top-level `ah research` argument surface.
///
/// Bare `ah research <desc>` is a shortcut for `ah research new <desc>`
/// (the discover fields are flattened in). `new`/`refine`/`consolidate`/
/// `status` mirror `ah spec new/refine/consolidate/status`. This is the exact
/// shape `SpecArgs` uses — a subcommand plus the bare-form flattened args — so
/// the discover fields do not create a recursive command tree.
#[derive(Args, Clone)]
#[command(
    about = "Discover features for a new project",
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true
)]
pub struct ResearchArgs {
    /// Lifecycle subcommand. When absent, the bare form runs `new`.
    #[command(subcommand)]
    pub command: Option<ResearchCommand>,

    /// Bare-form `new` arguments (`ah research <desc>` == `ah research
    /// new <desc>`).
    #[command(flatten)]
    pub discover: DiscoverArgs,
}

impl ResearchArgs {
    /// Verbose flag for the bare/discover form (used to pick the log level).
    pub fn verbose(&self) -> bool {
        self.discover.verbose
    }

    /// The execution engine — always `agent-harbor` (task-command default).
    pub fn effective_engine(&self) -> ah_domain_types::TaskExecutorEngine {
        self.discover.effective_engine()
    }

    /// The resolved `--auto-answer` set (explicit value, else engine default).
    pub fn resolved_auto_answer(&self) -> Vec<ah_domain_types::AutoAnswerCategory> {
        self.discover.resolved_auto_answer()
    }

    /// Execute the `ah research` command, dispatching lifecycle subcommands to
    /// the shared spec-refinement runtime via [`RefinementDomain::Research`] and
    /// the bare form (and explicit `new`) to the feature-discovery pipeline.
    pub async fn run(self, config: &Config, ah_lib: &AhLib) -> Result<()> {
        match self.command {
            Some(ResearchCommand::New(args)) => args.run(config, ah_lib).await,
            Some(ResearchCommand::Refine(args)) => args.run(config).await,
            Some(ResearchCommand::Consolidate(args)) => args.run(config).await,
            Some(ResearchCommand::Status(args)) => args.run().await,
            None => self.discover.run(config, ah_lib).await,
        }
    }
}

#[derive(Subcommand, Clone)]
pub enum ResearchCommand {
    /// Discover features for a new project (deep-research modality by default).
    New(DiscoverArgs),
    /// Start or resume the feature-discovery completeness campaign.
    Refine(ResearchRefineArgs),
    /// Run a standalone consolidation pass (dedup/merge/split, resolve contradictions).
    Consolidate(ResearchConsolidateArgs),
    /// Render the feature-discovery coverage ledger status dashboard.
    Status(ResearchStatusArgs),
}

/// Arguments for `ah research refine` — the completeness analogue of
/// `ah spec refine`. `--facets` is the reviewer-diversity analogue: each facet
/// (`market`/`technical`/`competitive`/`user` + personas) is an independent
/// completeness angle, and a single-facet completeness claim is REFUSED. The
/// runtime, gate, ledger, and consolidation are all reused from `ah spec refine`
/// via [`RefinementDomain::Research`].
#[derive(Args, Clone)]
#[command(about = "Start or resume the feature-discovery completeness campaign")]
pub struct ResearchRefineArgs {
    /// Optional catalog-area bundle selector.
    #[arg(value_name = "BUNDLE_GLOB")]
    pub bundle_glob: Option<String>,

    /// Refinement loop mode (default `agentic`).
    #[arg(long = "loop", value_enum, default_value_t = SpecRefineLoopMode::Agentic)]
    pub loop_mode: SpecRefineLoopMode,

    /// Campaign agent for the agentic supervisor (and inner facet-angle sub-rounds).
    #[arg(long, env = "AH_AGENT", default_value = "claude")]
    pub agent: String,

    /// Pin the campaign agent as a HARD restriction (exports `AH_FORCE_AGENT`).
    #[arg(long)]
    pub pin_agent: bool,

    /// Optional model override for the agentic supervisor.
    #[arg(long)]
    pub model: Option<String>,

    /// Working-copy isolation mode for the agentic supervisor campaign.
    #[arg(long, value_enum, default_value = "in-place")]
    pub working_copy: ah_fs_snapshots::WorkingCopyMode,

    /// Delivery policy for the findings each round applies (orthogonal to
    /// `--working-copy`). `commit` (default) commits each round to the current
    /// branch; `no-commit` leaves edits uncommitted for review; `branch` commits
    /// on a dedicated `spec-refine/<project>` branch; `pr` does `branch` then
    /// prepares a pull request (best-effort `gh`).
    #[arg(long, value_enum, default_value_t = crate::spec::DeliveryMode::Commit)]
    pub delivery: crate::spec::DeliveryMode,

    /// Optional suffix appended to the auto-generated `--delivery branch|pr`
    /// branch name (`spec-refine/<project>-<suffix>`).
    #[arg(long, value_name = "SUFFIX")]
    pub delivery_branch_suffix: Option<String>,

    /// Remote/campaign REST server URL (skips auto-start of a local one).
    #[arg(long)]
    pub remote_server: Option<String>,

    /// Render the agentic driver prompt and exit without launching a supervisor.
    #[arg(long)]
    pub dry_run: bool,

    /// Output directory where feature catalogs live.
    #[arg(long, default_value = "specs/features")]
    pub output_dir: PathBuf,

    /// Project name whose coverage ledger should be started or resumed.
    #[arg(long)]
    pub project_name: Option<String>,

    /// Facet angles to run, optionally with a persona lens. The completeness
    /// analogue of `--reviewers`: each spec is `provider[:facet]`
    /// (e.g. `chatgpt:market`, `gemini:technical`, `claude:user`). At least 2
    /// distinct facet angles are required — a single facet cannot certify
    /// completeness.
    #[arg(long, value_delimiter = ',', value_name = "SPEC")]
    pub facets: Option<Vec<String>>,

    /// Optional operator steering guidance threaded into the campaign (driver
    /// prompt in agentic mode, per-reviewer framing in rigid mode).
    #[arg(long, value_name = "TEXT")]
    pub guidance: Option<String>,

    /// Route facet angles to local agents (fed the same prompt, told to use web
    /// research) in addition to browser-automated services.
    #[arg(long)]
    pub with_agents: bool,

    /// Only route facet angles to local agents.
    #[arg(long, conflicts_with = "with_agents")]
    pub only_agents: bool,

    /// Use deep-research modality for all facet-angle dispatches.
    #[arg(long, conflicts_with_all = ["deep_think", "instant"])]
    pub deep_research: bool,

    /// Use deep-think modality for all facet-angle dispatches (default).
    #[arg(long, conflicts_with_all = ["deep_research", "instant"])]
    pub deep_think: bool,

    /// Use instant modality for all facet-angle dispatches.
    #[arg(long, conflicts_with_all = ["deep_research", "deep_think"])]
    pub instant: bool,

    /// Continue until every tracked catalog area satisfies the completeness gate.
    #[arg(
        long,
        default_value_t = true,
        num_args = 0..=1,
        default_missing_value = "true",
        action = clap::ArgAction::Set
    )]
    pub until_converged: bool,

    /// Maximum number of campaign rounds to run before stopping.
    #[arg(long, value_name = "N")]
    pub rounds: Option<usize>,

    /// Manager consent boundary for the agentic campaign — the categories the
    /// Manager may auto-answer instead of escalating to a human
    /// (`questions,permissions,feedback,product-decisions | all | none`).
    /// Propagated to inner implementers via `AH_AUTO_ANSWER`. See
    /// [`crate::auto_answer`].
    #[arg(long, value_delimiter = ',', value_name = "SET")]
    pub auto_answer: Option<Vec<ah_domain_types::AutoAnswerCategory>>,
}

impl ResearchRefineArgs {
    /// Translate the research-flavored args into the shared [`SpecRefineArgs`]
    /// runtime with [`RefinementDomain::Research`]. `--facets` maps to the
    /// shared `reviewers` slot (facet ↔ reviewer); every other knob is
    /// name-for-name identical.
    fn into_spec_refine(self) -> SpecRefineArgs {
        SpecRefineArgs {
            bundle_glob: self.bundle_glob,
            loop_mode: self.loop_mode,
            agent: self.agent,
            pin_agent: self.pin_agent,
            model: self.model,
            working_copy: self.working_copy,
            delivery: self.delivery,
            delivery_branch_suffix: self.delivery_branch_suffix,
            remote_server: self.remote_server,
            dry_run: self.dry_run,
            output_dir: self.output_dir,
            project_name: self.project_name,
            // Research refine reviewers use the Electron default browser; a real
            // Chromium can be added to `ah research refine` later if needed.
            browser: None,
            guidance: self.guidance,
            reviewers: self.facets,
            with_agents: self.with_agents,
            only_agents: self.only_agents,
            deep_research: self.deep_research,
            deep_think: self.deep_think,
            instant: self.instant,
            until_converged: self.until_converged,
            rounds: self.rounds,
            review_only: false,
            apply_findings: None,
            auto_answer: self.auto_answer,
            domain: RefinementDomain::Research,
        }
    }

    pub async fn run(self, config: &Config) -> Result<()> {
        self.into_spec_refine().run(config).await
    }
}

/// Arguments for `ah research consolidate` — the completeness analogue of
/// `ah spec consolidate`, reusing the M6 consolidation machinery.
#[derive(Args, Clone)]
#[command(
    about = "Run a feature-catalog consolidation pass (dedup/merge/split, resolve contradictions)"
)]
pub struct ResearchConsolidateArgs {
    /// Optional catalog-area bundle selector.
    #[arg(value_name = "BUNDLE_GLOB")]
    pub bundle_glob: Option<String>,

    /// Consolidation loop mode.
    #[arg(long = "loop", value_enum, default_value_t = SpecRefineLoopMode::Smart)]
    pub loop_mode: SpecRefineLoopMode,

    /// Output directory where feature catalogs live.
    #[arg(long, default_value = "specs/features")]
    pub output_dir: PathBuf,

    /// Project name whose catalog area(s) should be consolidated.
    #[arg(long)]
    pub project_name: Option<String>,

    /// Consolidation model/agent candidates (defaults to the discovered set).
    #[arg(long, value_delimiter = ',', value_name = "SPEC")]
    pub facets: Option<Vec<String>>,

    /// Also consider local agents.
    #[arg(long)]
    pub with_agents: bool,

    /// Only use local agents.
    #[arg(long, conflicts_with = "with_agents")]
    pub only_agents: bool,
}

impl ResearchConsolidateArgs {
    pub async fn run(self, config: &Config) -> Result<()> {
        SpecConsolidateArgs {
            bundle_glob: self.bundle_glob,
            loop_mode: self.loop_mode,
            output_dir: self.output_dir,
            project_name: self.project_name,
            reviewers: self.facets,
            with_agents: self.with_agents,
            only_agents: self.only_agents,
            domain: RefinementDomain::Research,
        }
        .run(config)
        .await
    }
}

/// Arguments for `ah research status` — renders the `.feature-discovery`
/// coverage ledger (features-added, contradictions-introduced,
/// rounds-since-new-feature, completeness state) reusing the shared renderer.
#[derive(Args, Clone)]
#[command(about = "Render the feature-discovery coverage ledger status dashboard")]
pub struct ResearchStatusArgs {
    /// Optional catalog-area bundle selector.
    #[arg(value_name = "BUNDLE_GLOB")]
    pub bundle_glob: Option<String>,

    /// Output directory where feature catalogs live.
    #[arg(long, default_value = "specs/features")]
    pub output_dir: PathBuf,

    /// Project name whose coverage ledger should be rendered.
    #[arg(long)]
    pub project_name: Option<String>,
}

impl ResearchStatusArgs {
    fn to_spec_status(&self) -> SpecStatusArgs {
        SpecStatusArgs {
            bundle_glob: self.bundle_glob.clone(),
            output_dir: self.output_dir.clone(),
            project_name: self.project_name.clone(),
            domain: RefinementDomain::Research,
        }
    }

    pub async fn run(self) -> Result<()> {
        self.to_spec_status().run().await
    }

    /// Render the coverage-ledger dashboard as a string (test seam).
    #[cfg(test)]
    fn render(&self) -> Result<String> {
        self.to_spec_status().render_status_dashboard()
    }
}

/// Arguments for the `ah research new` pipeline (also the bare
/// `ah research <desc>` form). Flattened into [`ResearchArgs`] for the bare form
/// and carried by [`ResearchCommand::New`] for the explicit subcommand.
#[derive(Args, Clone)]
#[command(
    about = "Discover features for a new project",
    after_help = r#"EXAMPLES:
    # Discover features for a project idea
    ah research "Build me a clone of product P with features X, Y, Z"

    # Specify output directory and project name
    ah research --project-name my-project --output-dir ./specs/features/ \
        "Build me a clone of product P with features X, Y, Z"

    # Use a specific AI provider
    ah research --service gemini "Build a task management app"

    # Fan out to all providers (default)
    ah research --all "Build me a clone of product P with features X, Y, Z"

OUTPUT:
    Creates org-mode feature files in the output directory:
      specs/features/
      ├── Feature-Index.org
      ├── canvas-rendering-engine.org
      ├── user-authentication.org
      └── ...
"#
)]
pub struct DiscoverArgs {
    /// Project description (positional argument).
    #[arg(value_name = "PROJECT_DESCRIPTION")]
    pub question: Option<String>,

    /// Directory for output feature files (default: specs/features/).
    #[arg(long, value_name = "DIR")]
    pub output_dir: Option<PathBuf>,

    /// Project name for directory naming.
    #[arg(long, value_name = "NAME")]
    pub project_name: Option<String>,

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

    /// Per-service timeout in seconds (default: 3600 — 1 hour).
    #[arg(long, value_name = "SECONDS")]
    pub timeout: Option<u64>,

    /// Enable streaming output.
    #[arg(long)]
    pub stream: bool,

    /// Disable streaming output.
    #[arg(long, conflicts_with = "stream")]
    pub no_stream: bool,

    /// Number of expansion iterations after initial discovery (default: 2).
    #[arg(long, default_value = "2", value_name = "N")]
    pub iterations: u32,

    /// Stop expansion early when no new features are discovered (default: true).
    /// Use --no-auto-halt to force all iterations.
    #[arg(long, default_value = "true", action = clap::ArgAction::Set)]
    pub auto_halt: bool,

    /// JSON output mode.
    #[arg(long)]
    pub json: bool,

    /// Verbose output: show framework/browser-automation logs on stderr
    /// (quiet by default; an explicit `--log-level` takes precedence).
    #[arg(short = 'v', long)]
    pub verbose: bool,

    /// Deprecated and ignored. Browser automation always uses the Electron app browser.
    #[arg(long, value_name = "PATH", hide = true)]
    pub browser_executable: Option<std::path::PathBuf>,

    // ----- Legacy flags (for backward compatibility) -----
    /// Read question from a file (legacy, delegates to `ah ask --deep-research`).
    #[arg(
        long,
        value_name = "FILE",
        conflicts_with = "project_name",
        hide = true
    )]
    pub prompt_file: Option<std::path::PathBuf>,

    /// Fast response, no extended thinking (legacy).
    #[arg(long, group = "thinking", hide = true)]
    pub instant: bool,

    /// Enable thinking / reasoning mode (legacy).
    #[arg(long, group = "thinking", hide = true)]
    pub think: bool,

    /// Extra thinking: higher reasoning budget (legacy).
    #[arg(long, group = "thinking", hide = true)]
    pub xthink: bool,

    /// Maximum reasoning depth (legacy, triggers delegation to `ah ask --deep-research`).
    #[arg(long, group = "thinking", hide = true)]
    pub deep_think: bool,

    /// Write response to a file (legacy, triggers delegation).
    #[arg(short, long, value_name = "FILE", hide = true)]
    pub output: Option<PathBuf>,

    /// Topic name (legacy, triggers delegation).
    #[arg(long, value_name = "NAME", hide = true)]
    pub topic: Option<String>,

    /// Custom template for output filenames (legacy, triggers delegation).
    #[arg(long, value_name = "TEMPLATE", hide = true)]
    pub filename_template: Option<String>,

    /// Categories Agent Harbor may answer automatically (via the Manager)
    /// instead of asking a human. Comma-separated set of
    /// `questions,permissions,feedback,product-decisions` (or `all` / `none`).
    /// Precedence-participating (`Option<Vec<_>>`, no clap default). `ah
    /// research` runs the orchestrated research agent (execution engine
    /// `agent-harbor`), so the engine-derived default is `all`.
    #[arg(
        long = "auto-answer",
        value_enum,
        value_delimiter = ',',
        value_name = "SET"
    )]
    pub auto_answer: Option<Vec<ah_domain_types::AutoAnswerCategory>>,

    /// Attach one or more named context bundles as query context.
    ///
    /// Bundle names are declared under `[bundles.<name>]` in configuration
    /// (see `ah bundle --help` and `Configuration.md §[bundles.*]`). Comma-
    /// separated and repeatable. Each named bundle is packed (primer then
    /// include set) and prepended to the research question before dispatch.
    #[arg(long, value_delimiter = ',', value_name = "NAMES")]
    pub attach_bundle: Vec<String>,
}

impl DiscoverArgs {
    /// Default per-service timeout for feature discovery and review dispatches
    /// (1 hour) — an upper bound, not a fixed wait. Override with `--timeout`.
    const DISCOVERY_TIMEOUT: u64 = 3600;

    /// The execution engine this command runs on — always `agent-harbor`
    /// (the task-command default).
    pub fn effective_engine(&self) -> ah_domain_types::TaskExecutorEngine {
        crate::auto_answer::TASK_COMMAND_DEFAULT_ENGINE
    }

    /// The resolved `--auto-answer` set (explicit value, else engine default).
    pub fn resolved_auto_answer(&self) -> Vec<ah_domain_types::AutoAnswerCategory> {
        crate::auto_answer::resolve_auto_answer(self.auto_answer.clone(), self.effective_engine())
    }

    /// Check if legacy deep-research flags are being used.
    fn is_legacy_mode(&self) -> bool {
        self.deep_think
            || self.xthink
            || self.think
            || self.instant
            || self.prompt_file.is_some()
            || self.output.is_some()
            || self.topic.is_some()
            || self.filename_template.is_some()
    }

    /// Execute `ah research new` (also the bare `ah research <desc>` form).
    ///
    /// Runs the feature-discovery pipeline; when legacy deep-research flags are
    /// detected it delegates to `ah ask --deep-research`.
    #[allow(clippy::disallowed_methods)]
    /// Execute the feature-discovery pipeline by handing it to the workflow
    /// engine.
    ///
    /// Discovery itself — the breadth pass, the expansion passes, the catalog
    /// format and the Tier-1 emission — lives in
    /// `ah-lib/loops/rigid/research.ts`. This side only normalises the flags.
    pub async fn run(self, config: &Config, ah_lib: &AhLib) -> Result<()> {
        if self.is_legacy_mode() {
            return self.run_legacy(config).await;
        }

        let mut args = Vec::new();

        if let Some(output) = &self.output_dir {
            args.push(format!("--output-dir={}", output.to_string_lossy()));
        }
        if let Some(name) = &self.project_name {
            args.push(format!("--project-name={name}"));
        }
        if let Some(service) = &self.service {
            args.push(format!("--service={service}"));
        }
        if self.all {
            args.push("--all".to_string());
        }
        if self.with_agents {
            args.push("--with-agents".to_string());
        }
        if self.only_agents {
            args.push("--only-agents".to_string());
        }
        if let Some(include) = &self.include {
            for entry in include {
                args.push(format!("--include={entry}"));
            }
        }
        if let Some(exclude) = &self.exclude {
            for entry in exclude {
                args.push(format!("--exclude={entry}"));
            }
        }
        if self.allow_login {
            args.push("--allow-login".to_string());
        }
        if let Some(model) = &self.model {
            args.push(format!("--model={model}"));
        }
        if let Some(profile) = &self.browser_profile {
            args.push(format!("--browser-profile={profile}"));
        }
        if let Some(timeout) = self.timeout {
            args.push(format!("--timeout={timeout}"));
        }
        if self.stream {
            args.push("--stream".to_string());
        }
        if self.no_stream {
            args.push("--no-stream".to_string());
        }
        args.push(format!("--iterations={}", self.iterations));
        if !self.auto_halt {
            args.push("--no-auto-halt".to_string());
        }
        for bundle in &self.attach_bundle {
            args.push(format!("--attach-bundle={bundle}"));
        }
        if let Some(question) = &self.question {
            args.push(question.clone());
        }

        // Generation drives `ah ask`, which reaches providers directly; no
        // orchestration daemon is involved.
        let exec = crate::exec_cmd::ExecArgs::without_daemon("research", args);
        let repo_root = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        exec.run(&repo_root, config, ah_lib).await
    }

    /// Legacy mode: delegate to `ah ask --deep-research` with deprecation notice.
    #[allow(clippy::disallowed_methods)]
    async fn run_legacy(self, config: &Config) -> Result<()> {
        eprintln!(
            "Note: `ah research` for deep research has been moved to `ah ask --deep-research`. \
             The `ah research` command is now for feature discovery."
        );

        let ask_args = AskArgs {
            non_interactive: false,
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
            // `ah research` always starts fresh conversations.
            continue_session: false,
            session: None,
            timeout: self.timeout,
            stream: self.stream,
            no_stream: self.no_stream,
            json: self.json,
            verbose: self.verbose,
            // `ah research`'s deprecated --browser-executable maps to --browser.
            browser: self.browser_executable.as_ref().map(|p| p.to_string_lossy().to_string()),
            // `ah research` always uses normal (memory-backed) chats.
            incognito: false,
            instant: self.instant,
            think: self.think,
            xthink: self.xthink,
            deep_think: self.deep_think,
            deep_research: true,
            output: self.output,
            output_dir: self.output_dir,
            topic: self.topic,
            filename_template: self.filename_template,
            attach_bundle: self.attach_bundle,
        };

        ask_args.run(config).await
    }

    /// Feature discovery mode: query AI for features, parse, and write org files.
    #[allow(clippy::disallowed_methods)]
    async fn run_feature_discovery(self, config: &Config, ah_lib: &AhLib) -> Result<()> {
        let description = self.question.as_deref().ok_or_else(|| {
            anyhow::anyhow!(
                "No project description provided.\n\n\
                 Usage:\n  \
                 ah research \"Build me a clone of product P with features X, Y, Z\"\n  \
                 ah research --project-name my-app \"A task management application\""
            )
        })?;

        let research_config = config.research().cloned().unwrap_or_default();
        let ask_config = config.ask().cloned().unwrap_or_default();

        // Resolve output directory
        let output_dir = self.output_dir.clone().unwrap_or_else(|| PathBuf::from("specs/features"));

        // Resolve timeout
        let timeout = self
            .timeout
            .unwrap_or_else(|| research_config.timeout.unwrap_or(Self::DISCOVERY_TIMEOUT));

        // Resolve streaming
        let stream = if self.stream {
            true
        } else if self.no_stream {
            false
        } else {
            research_config.stream_enabled()
        };

        // Build the feature discovery prompt from ah-lib template
        let template = ah_lib
            .workflow("feature-discovery.md")
            .context("Failed to load feature-discovery template from ah-lib")?;
        let mut prompt = template.replace("{{PROJECT_DESCRIPTION}}", description).replace(
            "{{OUTPUT_DIR}}",
            output_dir.to_str().unwrap_or("specs/features"),
        );

        // Prepend named bundle context (--attach-bundle).
        if !self.attach_bundle.is_empty() {
            let repo_root =
                std::env::current_dir().context("cannot determine current directory")?;
            let bundles_config = config.bundles().cloned().unwrap_or_default();
            let mut bundle_sections: Vec<String> = Vec::new();
            for name in &self.attach_bundle {
                let selected = crate::bundle::select_bundles_by_glob(name, &bundles_config)
                    .with_context(|| format!("resolving bundle {name:?}"))?;
                if selected.is_empty() {
                    anyhow::bail!(
                        "no bundle matched {name:?}; use `ah bundle --list` to see configured bundles"
                    );
                }
                for (bundle_name, bundle_cfg) in &selected {
                    let content =
                        crate::bundle::pack_bundle(bundle_name, bundle_cfg, &repo_root, None, None)
                            .with_context(|| format!("packing bundle {bundle_name:?}"))?;
                    bundle_sections.push(content);
                }
            }
            bundle_sections.push(prompt);
            prompt = bundle_sections.join("\n\n---\n\n");
        }

        // Determine selection mode
        let mode = if self.only_agents {
            SelectionMode::OnlyAgents
        } else if self.all {
            SelectionMode::All
        } else if let Some(service) = self.service {
            SelectionMode::Specific(service)
        } else {
            // Default to first available provider for the initial version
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
            provider_discovery::discover_agents().await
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
                 ah research --only-agents \"your project description\"\n\n\
                 To allow managed login acquisition:\n  \
                 ah research --allow-login \"your project description\""
            );
        }

        debug!(
            providers = ?providers.iter().map(|p| p.name()).collect::<Vec<_>>(),
            "Selected providers for feature discovery"
        );

        let total_passes = 1 + self.iterations;

        eprintln!("Researching features for: {}", description);
        eprintln!(
            "Using provider(s): {}",
            providers.iter().map(|p| p.name()).collect::<Vec<_>>().join(", ")
        );

        // Query config is shared across all passes
        let query_config = QueryConfig {
            non_interactive: false,
            timeout_secs: timeout,
            stream,
            deep_research: true,
            thinking_level: ah_config_types::ask::ThinkingLevel::DeepThink,
            continuation: Default::default(),
            browser_engine: Default::default(),
            incognito: false,
        };

        // Create output directory upfront
        std::fs::create_dir_all(&output_dir).with_context(|| {
            format!(
                "Failed to create output directory: {}",
                output_dir.display()
            )
        })?;

        // Load the expansion template if we'll need it
        let expand_template = if self.iterations > 0 {
            Some(
                ah_lib
                    .workflow("feature-discovery-expand.md")
                    .context("Failed to load feature-discovery-expand template from ah-lib")?,
            )
        } else {
            None
        };

        self.run_feature_discovery_with_query(
            description,
            &prompt,
            &output_dir,
            &providers,
            &query_config,
            total_passes,
            expand_template.as_deref(),
            &|prompt, providers, query_config| {
                let prompt = prompt.to_string();
                let providers = providers.to_vec();
                let query_config = query_config.clone();
                async move {
                    parallel_query::query_parallel(&prompt, &providers, &query_config).await
                }
            },
        )
        .await
    }

    /// Testable core of the feature-discovery pipeline: run the initial + expansion
    /// passes over the resolved providers, parse and persist features, and emit the
    /// authoritative-requirements file. The LLM is reached only through `query`, so
    /// a mock-LLM test can drive the real parse/merge/write pipeline and capture the
    /// dispatched query config (e.g. to assert deep-research is the default modality).
    #[allow(clippy::disallowed_methods, clippy::too_many_arguments)]
    async fn run_feature_discovery_with_query<F, Fut>(
        &self,
        description: &str,
        prompt: &str,
        output_dir: &std::path::Path,
        providers: &[provider_discovery::Provider],
        query_config: &QueryConfig,
        total_passes: u32,
        expand_template: Option<&str>,
        query: &F,
    ) -> Result<()>
    where
        F: Fn(&str, &[provider_discovery::Provider], &QueryConfig) -> Fut,
        Fut: std::future::Future<Output = Vec<crate::cloud_coding::ProviderResult>>,
    {
        // Accumulate all features across passes
        let mut all_features: Vec<Feature> = Vec::new();
        let auto_halt = self.auto_halt;

        for pass in 0..total_passes {
            let pass_label = if pass == 0 {
                "Initial discovery"
            } else {
                "Expanding catalog"
            };
            eprintln!("\nPass {}/{}: {}", pass + 1, total_passes, pass_label);

            // Build the prompt for this pass
            let pass_prompt = if pass == 0 {
                // Bootstrap: use the original feature-discovery template
                prompt.to_string()
            } else {
                // Expansion: use the expand template with existing features summary
                let existing_summary = build_existing_features_summary(output_dir)?;
                let output_dir_str = output_dir.to_str().unwrap_or("specs/features");
                expand_template
                    .unwrap()
                    .replace("{{PROJECT_DESCRIPTION}}", description)
                    .replace("{{OUTPUT_DIR}}", output_dir_str)
                    .replace("{{EXISTING_FEATURES}}", &existing_summary)
            };

            let results = query(&pass_prompt, providers, query_config).await;

            // Find the first successful result
            let successful_result = match results
                .iter()
                .find(|r| r.error.is_none() && !r.content.is_empty())
            {
                Some(r) => r,
                None => {
                    let errors: Vec<_> = results
                        .iter()
                        .filter_map(|r| r.error.as_ref().map(|e| format!("[{}] {}", r.provider, e)))
                        .collect();
                    if pass == 0 {
                        // Bootstrap failure is fatal
                        anyhow::bail!(
                            "All providers failed to return features.\n{}",
                            errors.join("\n")
                        );
                    } else {
                        eprintln!(
                            "Warning: expansion pass {} failed, stopping iterations.\n{}",
                            pass + 1,
                            errors.join("\n")
                        );
                        break;
                    }
                }
            };

            eprintln!(
                "Got response from {} ({})",
                successful_result.provider,
                successful_result
                    .duration_ms
                    .map(|d| format!("{:.1}s", d as f64 / 1000.0))
                    .unwrap_or_else(|| "?".to_string())
            );

            // Parse features from the response
            let new_features = match parse_features(&successful_result.content) {
                Ok(f) => f,
                Err(e) => {
                    if pass == 0 {
                        return Err(e.context(
                            "No features could be parsed from the AI response.\n\
                             The raw response has been printed above for debugging.",
                        ));
                    } else {
                        eprintln!(
                            "Warning: could not parse features from expansion pass {}: {}",
                            pass + 1,
                            e
                        );
                        break;
                    }
                }
            };

            if new_features.is_empty() {
                if pass == 0 {
                    anyhow::bail!(
                        "No features could be parsed from the AI response.\n\
                         The raw response has been printed above for debugging."
                    );
                } else {
                    eprintln!(
                        "Expansion pass {} returned no new features, stopping.",
                        pass + 1
                    );
                    break;
                }
            }

            eprintln!("Discovered {} features in this pass", new_features.len());

            // Merge: add new features, skip duplicates by filename
            let existing_filenames: std::collections::HashSet<String> =
                all_features.iter().map(|f| f.filename()).collect();
            let mut added = 0usize;
            for feature in new_features {
                if !existing_filenames.contains(&feature.filename()) {
                    all_features.push(feature);
                    added += 1;
                }
            }
            if added < all_features.len() - added + added {
                // just report how many were actually new
            }
            eprintln!(
                "  {} new features added (total: {})",
                added,
                all_features.len()
            );

            // Auto-halt: if no new features were added in an expansion pass, stop early
            if pass > 0 && added == 0 && auto_halt {
                eprintln!(
                    "No new features discovered in pass {}. Catalog appears complete ({} features).",
                    pass + 1,
                    all_features.len()
                );
                break;
            }

            // Write/overwrite feature files
            for feature in &all_features {
                let filename = feature.filename();
                let path = output_dir.join(&filename);
                let content = feature.to_org();
                std::fs::write(&path, &content)
                    .with_context(|| format!("Failed to write {}", path.display()))?;
            }

            // Regenerate Feature-Index.org after each pass
            let index_path = output_dir.join("Feature-Index.org");
            let index_content = generate_feature_index(description, &all_features);
            std::fs::write(&index_path, &index_content)
                .with_context(|| format!("Failed to write {}", index_path.display()))?;
        }

        // Emit the Tier-1 Authoritative-Requirements.md at the spec root,
        // populated from the developer's description and the developer-origin
        // features — NOT from agent inference. Agent proposals are listed
        // separately as unconfirmed (deliverables 1, 3, 4).
        let spec_root = crate::spec_authoritative::spec_root_for_features_dir(output_dir);
        std::fs::create_dir_all(&spec_root)
            .with_context(|| format!("Failed to create spec root: {}", spec_root.display()))?;
        let developer_features = developer_feature_refs(&all_features);
        let proposals = authoritative_proposals(&all_features);
        let ar_path = crate::spec_authoritative::write_authoritative_requirements(
            &spec_root,
            description,
            &developer_features,
            &proposals,
        )
        .with_context(|| "Failed to write Authoritative-Requirements.md")?;
        eprintln!(
            "  Wrote {} ({} developer-authoritative feature(s), {} agent proposal(s))",
            ar_path.display(),
            developer_features.len(),
            proposals.len()
        );

        eprintln!(
            "\nFeature discovery complete: {} features in {}",
            all_features.len(),
            output_dir.display()
        );

        Ok(())
    }
}

// =============================================================================
// Existing Features Summary (for expansion passes)
// =============================================================================

/// Build a compact summary of existing features by reading `.org` files from the output directory.
///
/// Reads each `.org` file (skipping `Feature-Index.org`), extracts key metadata,
/// and formats it as a compact list suitable for the `{{EXISTING_FEATURES}}` placeholder.
fn build_existing_features_summary(output_dir: &std::path::Path) -> Result<String> {
    let mut entries: Vec<String> = Vec::new();

    let dir_entries = std::fs::read_dir(output_dir)
        .with_context(|| format!("Failed to read output directory: {}", output_dir.display()))?;

    for entry in dir_entries {
        let entry = entry?;
        let path = entry.path();

        // Only process .org files, skip the index
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !file_name.ends_with(".org") || file_name == "Feature-Index.org" {
            continue;
        }

        let content = std::fs::read_to_string(&path)
            .with_context(|| format!("Failed to read {}", path.display()))?;

        let feature_id = file_name.strip_suffix(".org").unwrap_or(file_name);
        let title =
            extract_org_field(&content, "#+TITLE:").unwrap_or_else(|| feature_id.to_string());
        let priority = extract_org_property(&content, ":priority:").unwrap_or_default();
        let complexity = extract_org_property(&content, ":complexity:").unwrap_or_default();
        let depends_on = extract_org_property(&content, ":depends_on:").unwrap_or_default();

        // Extract description: text between :END: and the next * heading
        let description = extract_org_description(&content).unwrap_or_default();

        let mut entry_text = format!(
            "### {}: {} ({}, {})",
            feature_id, title, priority, complexity
        );
        if !description.is_empty() {
            entry_text.push('\n');
            entry_text.push_str(&description);
        }
        if !depends_on.trim().is_empty() {
            entry_text.push_str(&format!("\nDepends on: {}", depends_on.trim()));
        }

        entries.push(entry_text);
    }

    entries.sort(); // deterministic order
    Ok(entries.join("\n\n"))
}

/// Extract a top-level org field value like `#+TITLE: Something`.
fn extract_org_field(content: &str, prefix: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let val = rest.trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

/// Extract a property value from a `:PROPERTIES:` drawer, e.g. `:priority: P1`.
fn extract_org_property(content: &str, key: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(key) {
            let val = rest.trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

/// Extract the description text between `:END:` and the next `*` heading.
fn extract_org_description(content: &str) -> Option<String> {
    let end_marker = ":END:";
    let end_pos = content.find(end_marker)?;
    let after_end = &content[end_pos + end_marker.len()..];
    let desc_end = after_end.find("\n*").unwrap_or(after_end.len());
    let desc = after_end[..desc_end].trim();
    if desc.is_empty() {
        None
    } else {
        Some(desc.to_string())
    }
}

// =============================================================================
// Feature Parsing
// =============================================================================

/// A parsed feature extracted from AI response.
#[derive(Debug, Clone)]
pub struct Feature {
    name: String,
    description: String,
    priority: String,
    complexity: String,
    depends_on: Vec<String>,
    acceptance_criteria: Vec<String>,
    /// Provenance: `developer` (authoritative, developer-stated) vs `agent`
    /// (discovered/inferred, revisable). See `ah-lib/specs/Feature-Catalog.md`
    /// `:origin:`.
    origin: FeatureOrigin,
    /// When `true`, the agents believe this (agent-origin) feature belongs in
    /// the developer's authoritative set. It is recorded as a *proposal* and is
    /// NOT elevated to `developer` origin until the developer confirms it.
    authoritative_proposal: bool,
}

impl Feature {
    /// The feature's provenance.
    pub fn origin(&self) -> FeatureOrigin {
        self.origin
    }

    /// Whether this is an unconfirmed agent proposal for the authoritative set.
    pub fn is_authoritative_proposal(&self) -> bool {
        self.authoritative_proposal
    }

    /// Convert the feature name to a kebab-case filename.
    pub fn filename(&self) -> String {
        let kebab = self
            .name
            .to_lowercase()
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '-' })
            .collect::<String>();
        // Collapse multiple hyphens and trim
        let mut result = String::new();
        let mut prev_hyphen = false;
        for c in kebab.chars() {
            if c == '-' {
                if !prev_hyphen && !result.is_empty() {
                    result.push('-');
                }
                prev_hyphen = true;
            } else {
                result.push(c);
                prev_hyphen = false;
            }
        }
        let trimmed = result.trim_end_matches('-').to_string();
        format!("{}.org", trimmed)
    }

    /// Convert the feature name to a kebab-case basename (no extension).
    pub fn basename(&self) -> String {
        let filename = self.filename();
        filename.strip_suffix(".org").unwrap_or(&filename).to_string()
    }

    /// Render this feature as an org-mode file.
    ///
    /// Emits the `:origin:` provenance property exactly as
    /// `ah_manager_agent::decision::AuthoritativeRequirements::read` parses it
    /// (`:origin: developer` / `:origin: agent`). Agent proposals for the
    /// authoritative set keep `:origin: agent` and carry an explicit
    /// `:authoritative_proposal: true` marker so they are never silently
    /// elevated (deliverable 3).
    pub fn to_org(&self) -> String {
        let depends_str = if self.depends_on.is_empty() {
            String::new()
        } else {
            self.depends_on.iter().map(|d| to_kebab_case(d)).collect::<Vec<_>>().join(" ")
        };

        let criteria = self
            .acceptance_criteria
            .iter()
            .map(|c| format!("- [ ] {}", c))
            .collect::<Vec<_>>()
            .join("\n");

        let proposal_line = if self.authoritative_proposal {
            "  :authoritative_proposal: true\n"
        } else {
            ""
        };

        format!(
            r#"#+TITLE: {name}

* Feature
  :PROPERTIES:
  :status: proposed
  :origin: {origin}
{proposal_line}  :priority: {priority}
  :complexity: {complexity}
  :depends_on: {depends}
  :END:

{description}

* Acceptance Criteria

{criteria}
"#,
            name = self.name,
            origin = self.origin.as_org_value(),
            proposal_line = proposal_line,
            priority = self.priority,
            complexity = self.complexity,
            depends = depends_str,
            description = self.description,
            criteria = criteria,
        )
    }

    /// A developer-authoritative reference for the Authoritative-Requirements
    /// document, or `None` if this feature is not developer-origin.
    pub fn as_developer_ref(&self) -> Option<DeveloperFeatureRef> {
        if self.origin == FeatureOrigin::Developer {
            Some(DeveloperFeatureRef {
                basename: self.basename(),
                title: self.name.clone(),
                description: self.description.clone(),
            })
        } else {
            None
        }
    }

    /// An authoritative-set proposal for the Authoritative-Requirements
    /// document, or `None` if this feature is not an (unconfirmed) proposal.
    pub fn as_authoritative_proposal(&self) -> Option<AuthoritativeProposal> {
        if self.authoritative_proposal && self.origin == FeatureOrigin::Agent {
            Some(AuthoritativeProposal {
                basename: self.basename(),
                title: self.name.clone(),
                description: self.description.clone(),
            })
        } else {
            None
        }
    }
}

/// Confirm agent-proposed authoritative additions, elevating the named features
/// to `developer` origin.
///
/// Models the developer confirming an agent's proposal. Only features that are
/// currently unconfirmed agent proposals AND whose basename appears in
/// `confirmed_basenames` are elevated; nothing else is touched, so agent
/// content is never silently promoted (deliverable 3).
pub fn confirm_authoritative_proposals(features: &mut [Feature], confirmed_basenames: &[String]) {
    for feature in features.iter_mut() {
        if feature.authoritative_proposal
            && feature.origin == FeatureOrigin::Agent
            && confirmed_basenames.contains(&feature.basename())
        {
            feature.origin = FeatureOrigin::Developer;
            feature.authoritative_proposal = false;
        }
    }
}

/// Collect the developer-authoritative feature references from a catalog.
pub fn developer_feature_refs(features: &[Feature]) -> Vec<DeveloperFeatureRef> {
    features.iter().filter_map(Feature::as_developer_ref).collect()
}

/// Collect the (unconfirmed) agent proposals for the authoritative set.
pub fn authoritative_proposals(features: &[Feature]) -> Vec<AuthoritativeProposal> {
    features.iter().filter_map(Feature::as_authoritative_proposal).collect()
}

/// Convert a feature name to kebab-case (for depends_on references).
fn to_kebab_case(name: &str) -> String {
    let kebab: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect();
    let mut result = String::new();
    let mut prev_hyphen = false;
    for c in kebab.chars() {
        if c == '-' {
            if !prev_hyphen && !result.is_empty() {
                result.push('-');
            }
            prev_hyphen = true;
        } else {
            result.push(c);
            prev_hyphen = false;
        }
    }
    result.trim_end_matches('-').to_string()
}

/// Parse features from the AI response content.
///
/// Tries to find a JSON array in the response. The AI may wrap it in markdown
/// code fences, so we strip those first.
///
/// Each feature object may carry an `origin` field (`developer` | `agent`) and
/// an `authoritative_proposal` boolean. `origin` defaults to `agent`
/// (revisable) when absent — provenance is only ever raised to `developer` by
/// an explicit developer statement, never by default.
pub fn parse_features(content: &str) -> Result<Vec<Feature>> {
    // Try to extract JSON from the response
    let json_str = extract_json_array(content)
        .ok_or_else(|| anyhow::anyhow!("Could not find a JSON array in the AI response"))?;

    let values: Vec<serde_json::Value> = serde_json::from_str(&json_str)
        .with_context(|| "Failed to parse features JSON from AI response")?;

    let mut features = Vec::new();
    for value in values {
        let name = value.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();

        if name.is_empty() {
            continue;
        }

        let description =
            value.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string();

        let priority = value.get("priority").and_then(|v| v.as_str()).unwrap_or("P3").to_string();

        let complexity =
            value.get("complexity").and_then(|v| v.as_str()).unwrap_or("medium").to_string();

        let depends_on = value
            .get("depends_on")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();

        let acceptance_criteria = value
            .get("acceptance_criteria")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();

        // Provenance: default to `agent` (revisable) unless the developer
        // explicitly stated this feature. Never silently authoritative.
        let origin = value
            .get("origin")
            .and_then(|v| v.as_str())
            .map(FeatureOrigin::parse)
            .unwrap_or_default();

        let authoritative_proposal =
            value.get("authoritative_proposal").and_then(|v| v.as_bool()).unwrap_or(false);

        // A developer-origin feature is authoritative outright, so a proposal
        // marker on it is meaningless — an agent may only *propose* additions.
        let authoritative_proposal = authoritative_proposal && origin == FeatureOrigin::Agent;

        features.push(Feature {
            name,
            description,
            priority,
            complexity,
            depends_on,
            acceptance_criteria,
            origin,
            authoritative_proposal,
        });
    }

    Ok(features)
}

/// Extract a JSON array from text that may contain markdown code fences or prose.
fn extract_json_array(content: &str) -> Option<String> {
    // Strategy 1: Look for ```json ... ``` fenced block
    if let Some(start) = content.find("```json") {
        let after_fence = &content[start + 7..];
        if let Some(end) = after_fence.find("```") {
            let json = after_fence[..end].trim();
            if json.starts_with('[') {
                return Some(json.to_string());
            }
        }
    }

    // Strategy 2: Look for ``` ... ``` fenced block containing an array
    if let Some(start) = content.find("```") {
        let after_fence = &content[start + 3..];
        // Skip optional language identifier on the same line
        let after_lang = if let Some(nl) = after_fence.find('\n') {
            &after_fence[nl + 1..]
        } else {
            after_fence
        };
        if let Some(end) = after_lang.find("```") {
            let json = after_lang[..end].trim();
            if json.starts_with('[') {
                return Some(json.to_string());
            }
        }
    }

    // Strategy 3: Find the outermost [ ... ] in the content
    let trimmed = content.trim();
    if let Some(start) = trimmed.find('[') {
        // Find the matching closing bracket by counting nesting
        let bytes = trimmed.as_bytes();
        let mut depth = 0;
        let mut in_string = false;
        let mut escape_next = false;
        for (i, &b) in bytes[start..].iter().enumerate() {
            if escape_next {
                escape_next = false;
                continue;
            }
            match b {
                b'\\' if in_string => escape_next = true,
                b'"' => in_string = !in_string,
                b'[' if !in_string => depth += 1,
                b']' if !in_string => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(trimmed[start..start + i + 1].to_string());
                    }
                }
                _ => {}
            }
        }
    }

    None
}

// =============================================================================
// Feature-Index.org Generation
// =============================================================================

/// Generate the Feature-Index.org content.
fn generate_feature_index(project_description: &str, features: &[Feature]) -> String {
    let mut out = String::new();

    out.push_str("#+TITLE: Feature Index\n");
    out.push_str(&format!(
        "#+DESCRIPTION: Auto-generated feature index for: {}\n",
        project_description
    ));
    out.push('\n');

    // Summary table
    out.push_str("* Feature Summary\n\n");
    out.push_str("| Feature | Priority | Complexity | Dependencies |\n");
    out.push_str("|---------|----------|------------|---------------|\n");

    for feature in features {
        let deps = if feature.depends_on.is_empty() {
            "—".to_string()
        } else {
            feature
                .depends_on
                .iter()
                .map(|d| to_kebab_case(d))
                .collect::<Vec<_>>()
                .join(", ")
        };
        out.push_str(&format!(
            "| [[file:{filename}][{name}]] | {priority} | {complexity} | {deps} |\n",
            filename = feature.filename(),
            name = feature.name,
            priority = feature.priority,
            complexity = feature.complexity,
            deps = deps,
        ));
    }

    out.push('\n');

    // Statistics
    out.push_str("* Statistics\n\n");
    out.push_str(&format!("- Total features: {}\n", features.len()));

    // By priority
    let mut by_priority: std::collections::BTreeMap<&str, usize> =
        std::collections::BTreeMap::new();
    for f in features {
        *by_priority.entry(&f.priority).or_insert(0) += 1;
    }
    out.push_str("- By priority:\n");
    for (p, count) in &by_priority {
        out.push_str(&format!("  - {}: {}\n", p, count));
    }

    // By complexity
    let mut by_complexity: std::collections::BTreeMap<&str, usize> =
        std::collections::BTreeMap::new();
    for f in features {
        *by_complexity.entry(&f.complexity).or_insert(0) += 1;
    }
    out.push_str("- By complexity:\n");
    for (c, count) in &by_complexity {
        out.push_str(&format!("  - {}: {}\n", c, count));
    }

    out.push('\n');

    // Dependency graph (text representation)
    out.push_str("* Dependency Graph\n\n");
    out.push_str("#+BEGIN_SRC\n");

    // Group features by their dependency depth (simple topological hint)
    let no_deps: Vec<_> = features.iter().filter(|f| f.depends_on.is_empty()).collect();
    let with_deps: Vec<_> = features.iter().filter(|f| !f.depends_on.is_empty()).collect();

    if !no_deps.is_empty() {
        out.push_str("Root features (no dependencies):\n");
        for f in &no_deps {
            out.push_str(&format!("  {}\n", f.basename()));
        }
    }
    if !with_deps.is_empty() {
        out.push_str("\nDependent features:\n");
        for f in &with_deps {
            let deps = f.depends_on.iter().map(|d| to_kebab_case(d)).collect::<Vec<_>>().join(", ");
            out.push_str(&format!("  {} -> [{}]\n", f.basename(), deps));
        }
    }

    out.push_str("#+END_SRC\n");

    out
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_to_kebab_case() {
        assert_eq!(to_kebab_case("User Authentication"), "user-authentication");
        assert_eq!(
            to_kebab_case("Canvas Rendering Engine"),
            "canvas-rendering-engine"
        );
        assert_eq!(
            to_kebab_case("Real-Time Collaboration"),
            "real-time-collaboration"
        );
    }

    #[test]
    fn test_feature_filename() {
        let f = Feature {
            name: "Canvas Rendering Engine".to_string(),
            description: String::new(),
            priority: "P1".to_string(),
            complexity: "high".to_string(),
            depends_on: vec![],
            acceptance_criteria: vec![],
            origin: FeatureOrigin::Agent,
            authoritative_proposal: false,
        };
        assert_eq!(f.filename(), "canvas-rendering-engine.org");
    }

    #[test]
    fn test_extract_json_array_fenced() {
        let content = r#"Here are the features:

```json
[{"name": "Auth", "description": "Login system"}]
```

That's it!"#;
        let json = extract_json_array(content).unwrap();
        assert!(json.starts_with('['));
        let parsed: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.len(), 1);
    }

    #[test]
    fn test_extract_json_array_bare() {
        let content = r#"[{"name": "Auth"}]"#;
        let json = extract_json_array(content).unwrap();
        assert_eq!(json, r#"[{"name": "Auth"}]"#);
    }

    #[test]
    fn test_parse_features_minimal() {
        let content = r#"```json
[
  {
    "name": "User Authentication",
    "description": "Login and registration system.",
    "priority": "P1",
    "complexity": "medium",
    "depends_on": [],
    "acceptance_criteria": ["Users can register", "Users can log in"]
  },
  {
    "name": "Dashboard",
    "description": "Main landing page after login.",
    "priority": "P2",
    "complexity": "low",
    "depends_on": ["User Authentication"],
    "acceptance_criteria": ["Shows user name", "Shows recent activity"]
  }
]
```"#;
        let features = parse_features(content).unwrap();
        assert_eq!(features.len(), 2);
        assert_eq!(features[0].name, "User Authentication");
        assert_eq!(features[1].depends_on, vec!["User Authentication"]);
        // Origin defaults to agent when the response omits it.
        assert_eq!(features[0].origin(), FeatureOrigin::Agent);
    }

    #[test]
    fn test_parse_features_reads_origin_and_proposal() {
        let content = r#"```json
[
  {
    "name": "Offline First Sync",
    "description": "Developer-stated differentiator.",
    "origin": "developer"
  },
  {
    "name": "Search",
    "description": "Table-stakes, agent-discovered.",
    "origin": "agent"
  },
  {
    "name": "Audit Log",
    "description": "Agent thinks this should be authoritative.",
    "origin": "agent",
    "authoritative_proposal": true
  },
  {
    "name": "Sneaky",
    "description": "An agent must not self-elevate to developer via a proposal flag.",
    "origin": "developer",
    "authoritative_proposal": true
  }
]
```"#;
        let features = parse_features(content).unwrap();
        assert_eq!(features[0].origin(), FeatureOrigin::Developer);
        assert!(!features[0].is_authoritative_proposal());
        assert_eq!(features[1].origin(), FeatureOrigin::Agent);
        assert!(!features[1].is_authoritative_proposal());
        assert_eq!(features[2].origin(), FeatureOrigin::Agent);
        assert!(features[2].is_authoritative_proposal());
        // Developer-origin already authoritative → proposal flag is a no-op.
        assert_eq!(features[3].origin(), FeatureOrigin::Developer);
        assert!(!features[3].is_authoritative_proposal());
    }

    #[test]
    fn test_feature_to_org() {
        let f = Feature {
            name: "User Authentication".to_string(),
            description: "Login and registration with OAuth support.".to_string(),
            priority: "P1".to_string(),
            complexity: "medium".to_string(),
            depends_on: vec![],
            acceptance_criteria: vec![
                "Users can register with email".to_string(),
                "Users can log in with Google OAuth".to_string(),
            ],
            origin: FeatureOrigin::Agent,
            authoritative_proposal: false,
        };
        let org = f.to_org();
        assert!(org.contains("#+TITLE: User Authentication"));
        assert!(org.contains(":status: proposed"));
        assert!(org.contains(":origin: agent"));
        assert!(org.contains(":priority: P1"));
        assert!(org.contains("- [ ] Users can register with email"));
    }

    #[test]
    fn test_developer_origin_emitted_and_proposal_marked() {
        // Developer-stated feature → :origin: developer, no proposal marker.
        let dev = Feature {
            name: "Offline First Sync".to_string(),
            description: "Edits must sync on reconnect.".to_string(),
            priority: "P1".to_string(),
            complexity: "high".to_string(),
            depends_on: vec![],
            acceptance_criteria: vec![],
            origin: FeatureOrigin::Developer,
            authoritative_proposal: false,
        };
        let org = dev.to_org();
        assert!(org.contains(":origin: developer"));
        assert!(!org.contains(":authoritative_proposal:"));

        // Agent proposal for the authoritative set → stays :origin: agent, but
        // is explicitly marked as a proposal (never silently elevated).
        let proposal = Feature {
            name: "Audit Log".to_string(),
            description: "Track who changed what.".to_string(),
            priority: "P2".to_string(),
            complexity: "medium".to_string(),
            depends_on: vec![],
            acceptance_criteria: vec![],
            origin: FeatureOrigin::Agent,
            authoritative_proposal: true,
        };
        let org = proposal.to_org();
        assert!(org.contains(":origin: agent"));
        assert!(org.contains(":authoritative_proposal: true"));
    }

    #[test]
    fn test_confirm_elevates_only_named_proposals() {
        let mut features = vec![
            Feature {
                name: "Audit Log".to_string(),
                description: "Track who changed what.".to_string(),
                priority: "P2".to_string(),
                complexity: "medium".to_string(),
                depends_on: vec![],
                acceptance_criteria: vec![],
                origin: FeatureOrigin::Agent,
                authoritative_proposal: true,
            },
            Feature {
                name: "Rate Limiting".to_string(),
                description: "Throttle abusive clients.".to_string(),
                priority: "P3".to_string(),
                complexity: "low".to_string(),
                depends_on: vec![],
                acceptance_criteria: vec![],
                origin: FeatureOrigin::Agent,
                authoritative_proposal: true,
            },
        ];
        confirm_authoritative_proposals(&mut features, &["audit-log".to_string()]);
        // Confirmed proposal is elevated to developer origin.
        assert_eq!(features[0].origin(), FeatureOrigin::Developer);
        assert!(!features[0].is_authoritative_proposal());
        // Unconfirmed proposal is untouched (still agent, still a proposal).
        assert_eq!(features[1].origin(), FeatureOrigin::Agent);
        assert!(features[1].is_authoritative_proposal());
    }

    #[test]
    fn test_generate_feature_index() {
        let features = vec![
            Feature {
                name: "Auth".to_string(),
                description: "Login.".to_string(),
                priority: "P1".to_string(),
                complexity: "medium".to_string(),
                depends_on: vec![],
                acceptance_criteria: vec![],
                origin: FeatureOrigin::Agent,
                authoritative_proposal: false,
            },
            Feature {
                name: "Dashboard".to_string(),
                description: "Main page.".to_string(),
                priority: "P2".to_string(),
                complexity: "low".to_string(),
                depends_on: vec!["Auth".to_string()],
                acceptance_criteria: vec![],
                origin: FeatureOrigin::Agent,
                authoritative_proposal: false,
            },
        ];
        let index = generate_feature_index("Test project", &features);
        assert!(index.contains("#+TITLE: Feature Index"));
        assert!(index.contains("Total features: 2"));
        assert!(index.contains("auth"));
    }

    // ---------------------------------------------------------------------
    // M7: `ah research new` + `ah research status`.
    //
    // `new` mirrors `ah spec new` and defaults to the deep-research
    // modality; `status` renders the `.feature-discovery` coverage ledger in
    // completeness vocabulary. Both mock the LLM only (status uses none).
    // ---------------------------------------------------------------------

    /// A bare-form `ah research new` args value pointed at `output_dir` with
    /// a single mock provider (so no browser/agent discovery is needed) and the
    /// pipeline defaults (deep-research modality) intact.
    fn new_args(question: &str, output_dir: PathBuf) -> DiscoverArgs {
        DiscoverArgs {
            question: Some(question.to_string()),
            output_dir: Some(output_dir),
            project_name: None,
            service: None,
            all: false,
            with_agents: false,
            only_agents: false,
            include: None,
            exclude: None,
            allow_login: false,
            model: None,
            browser_profile: None,
            timeout: None,
            stream: false,
            no_stream: true,
            iterations: 0,
            auto_halt: true,
            json: false,
            verbose: false,
            browser_executable: None,
            prompt_file: None,
            instant: false,
            think: false,
            xthink: false,
            deep_think: false,
            output: None,
            topic: None,
            filename_template: None,
            auto_answer: None,
            attach_bundle: Vec::new(),
        }
    }

    /// M7: `ah research new` dispatches its facet queries in DEEP-RESEARCH
    /// modality by default (the deep-research analogue of `ah spec new`). Mock LLM
    /// only — the captured query config proves the modality, and the real
    /// parse/merge/write pipeline runs end to end.
    #[tokio::test]
    async fn test_research_new_defaults_deep_research() {
        use clap::Parser;

        // Test-only wrapper so `ResearchArgs` (an `Args` derive) can be parsed
        // as if it were `ah research …`.
        #[derive(Parser)]
        struct Cli {
            #[command(flatten)]
            research: ResearchArgs,
        }

        // The explicit `ah research new <desc>` form and the bare
        // `ah research <desc>` form must both dispatch to the feature-discovery
        // (`New`) handler and expose the same description.
        let explicit = Cli::parse_from(["ah", "new", "Build a task management app"]).research;
        let question = match explicit.command {
            Some(ResearchCommand::New(a)) => a.question.clone(),
            _ => panic!("`new <desc>` should parse to ResearchCommand::New"),
        };
        assert_eq!(question.as_deref(), Some("Build a task management app"));

        let bare = Cli::parse_from(["ah", "Build a task management app"]).research;
        assert!(
            bare.command.is_none(),
            "bare `ah research <desc>` should carry no subcommand (runs the flattened `new` path)"
        );
        assert_eq!(
            bare.discover.question.as_deref(),
            Some("Build a task management app"),
            "bare form flattens the description into the `new`/discover carrier"
        );

        let tmp = tempfile::tempdir().unwrap();
        let output_dir = tmp.path().join("specs/features");
        std::fs::create_dir_all(&output_dir).unwrap();
        let args = new_args("Build a task management app", output_dir.clone());

        // The query config the pipeline builds for its facet queries.
        let query_config = QueryConfig {
            non_interactive: true,
            timeout_secs: 1,
            stream: false,
            deep_research: true,
            thinking_level: ah_config_types::ask::ThinkingLevel::DeepThink,
            continuation: Default::default(),
            browser_engine: Default::default(),
            incognito: false,
        };

        let prompt = "Discover features for the project.";
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(
            bool,
            ah_config_types::ask::ThinkingLevel,
        )>::new()));
        let seen_for_query = std::sync::Arc::clone(&seen);
        let response = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::VecDeque::from([String::from(
                "```json\n[{\"name\": \"User Authentication\", \"description\": \"Login.\", \"priority\": \"P1\", \"complexity\": \"medium\", \"depends_on\": [], \"acceptance_criteria\": [\"Users can log in\"]}]\n```",
            )]),
        ));

        args.run_feature_discovery_with_query(
            "Build a task management app",
            prompt,
            &output_dir,
            &[provider_discovery::Provider::Agent {
                name: "mock".to_string(),
            }],
            &query_config,
            1,
            None,
            &move |_prompt, _providers, config| {
                let seen = std::sync::Arc::clone(&seen_for_query);
                let response = std::sync::Arc::clone(&response);
                let config = config.clone();
                async move {
                    seen.lock().unwrap().push((config.deep_research, config.thinking_level));
                    vec![crate::cloud_coding::ProviderResult {
                        provider: "mock".to_string(),
                        content: response.lock().unwrap().pop_front().unwrap(),
                        model: Some("mock-model".to_string()),
                        duration_ms: Some(1),
                        error: None,
                        conversation_id: None,
                    }]
                }
            },
        )
        .await
        .unwrap();

        // The default discover modality is deep-research on every dispatch.
        let seen = seen.lock().unwrap();
        assert!(!seen.is_empty(), "at least one facet query was dispatched");
        assert!(
            seen.iter().all(|(deep_research, _)| *deep_research),
            "discover defaults to deep-research modality on every dispatched query"
        );

        // The real pipeline parsed and persisted the discovered feature.
        assert!(output_dir.join("user-authentication.org").exists());
        assert!(output_dir.join("Feature-Index.org").exists());
    }

    /// M1: `ah research refine --until-converged` parses to the renamed
    /// `until_converged` field and `into_spec_refine` forwards it verbatim.
    /// The old `--until-complete` spelling is no longer accepted. Pure parse
    /// test — no LLM, no network.
    #[test]
    fn test_research_until_converged_flag_parses() {
        use clap::Parser;

        // Test-only wrapper so `ResearchRefineArgs` (an `Args` derive) parses as
        // if it were `ah research refine …`.
        #[derive(Parser)]
        struct Cli {
            #[command(flatten)]
            refine: ResearchRefineArgs,
        }

        // `--until-converged=false` parses into the renamed field and is
        // forwarded by `into_spec_refine`.
        let args = Cli::parse_from(["ah", "--until-converged", "false"]).refine;
        assert!(!args.until_converged, "flag parsed into the renamed field");
        assert!(
            !args.into_spec_refine().until_converged,
            "into_spec_refine forwards until_converged verbatim"
        );

        // Default (flag omitted) stays true and is forwarded true.
        let defaulted = Cli::parse_from(["ah"]).refine;
        assert!(defaulted.until_converged, "defaults to true");
        assert!(defaulted.into_spec_refine().until_converged);

        // The legacy `--until-complete` spelling is rejected.
        assert!(
            Cli::try_parse_from(["ah", "--until-complete", "false"]).is_err(),
            "`--until-complete` is no longer accepted"
        );
    }

    /// M7: `ah research status` renders the seeded `.feature-discovery` coverage
    /// ledger — features-added, contradictions-introduced,
    /// rounds-since-new-feature, and completeness state. No LLM.
    #[tokio::test]
    async fn test_research_status_renders_coverage_ledger() {
        let tmp = tempfile::tempdir().unwrap();
        let output_dir = tmp.path().join("specs/features");
        let project_dir = output_dir.join("demo");
        // `ah research status` locates the coverage ledger a level up from the
        // project dir (`<output_dir>/demo`), i.e. at
        // `<output_dir>/.feature-discovery/<project>.milestones.org`. Seed it there.
        let ledger_root = output_dir.join(".feature-discovery");
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::create_dir_all(&ledger_root).unwrap();

        // Seed a coverage ledger exactly as a real campaign would: one area with a
        // new-feature round, one area driven to completeness (a new-feature round
        // + two clean re-sweeps).
        let ledger_path = ledger_root.join("demo.milestones.org");
        std::fs::write(
            &ledger_path,
            crate::spec::initial_refinement_ledger(
                "demo",
                &project_dir,
                RefinementDomain::Research,
            ),
        )
        .unwrap();
        crate::spec::seed_ledger_round(
            &ledger_path,
            "core",
            "# File: core.md\n\n# core\n",
            &["mock:market", "mock:technical"],
            1,
            0,
            Some("abc123"),
            &["Add bulk import."],
        )
        .unwrap();
        crate::spec::seed_ledger_round(
            &ledger_path,
            "market",
            "# File: market.md\n\n# market\n",
            &["mock:market", "mock:technical"],
            1,
            0,
            Some("def456"),
            &["Add competitor parity."],
        )
        .unwrap();
        for _ in 0..2 {
            crate::spec::seed_ledger_round(
                &ledger_path,
                "market",
                "# File: market.md\n\n# market\n",
                &["mock:market", "mock:technical"],
                0,
                0,
                None,
                &[],
            )
            .unwrap();
        }

        let rendered = ResearchStatusArgs {
            bundle_glob: None,
            output_dir,
            project_name: Some("demo".to_string()),
        }
        .render()
        .unwrap();

        // Coverage-ledger location and completeness vocabulary.
        assert!(rendered.contains(&format!("Refinement ledger: {}", ledger_path.display())));
        assert!(rendered.contains("FeaturesAdded"));
        assert!(rendered.contains("RoundsSinceNewFeature"));
        assert!(rendered.contains("Completeness"));

        // The `core` area is still open with one feature added and zero
        // contradictions; the `market` area reached completeness after two clean
        // re-sweeps (rounds-since-new-feature = 2).
        assert!(rendered.contains("M1       in_progress  core"));
        assert!(
            rendered.contains(
                "1              0                  0                        needs_changes"
            )
        );
        assert!(rendered.contains("M2       completed    market"));
        assert!(
            rendered
                .contains("0              0                  2                        converged")
        );
    }
}

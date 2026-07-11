// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah spec` -- Specification lifecycle for new projects.
//!
//! Given a project description (and optionally a feature catalog from `ah research`),
//! this command generates a suite of specification documents:
//! PRD, Architecture, and API contracts.
//!
//! Lifecycle commands:
//! - `ah spec new` (or bare `ah spec <description>`) generates a spec suite.
//! - `ah spec refine` starts or resumes the refinement ledger/campaign.

// This is a user-facing CLI command module: it prints progress/results to
// stdout/stderr (allowed per Logging-Guidelines) and its generation entrypoints
// thread many pipeline parameters.
#![allow(clippy::disallowed_methods, clippy::too_many_arguments)]

use crate::cloud_coding::ChatService;
use crate::cloud_coding::ProviderResult;
use crate::config::Config;
use crate::implement::LoopMode;
use crate::parallel_query::{self, QueryConfig};
use crate::provider_discovery::{self, SelectionMode};
use ah_config_types::ask::ThinkingLevel;
use ah_config_types::bundles::BundlesConfig;
use ah_lib_loader::AhLib;
use anyhow::{Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use tracing::debug;

/// Arguments for the `ah spec` lifecycle command.
#[derive(Args, Clone)]
#[command(
    about = "Specification lifecycle commands",
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true,
    after_help = r#"EXAMPLES:
    # Generate a spec suite from a project idea (shortcut for `ah spec new`)
    ah spec "Build me a clone of product P with features X, Y, Z"

    # Explicit generation subcommand
    ah spec new --deep "Build me a clone of product P with features X, Y, Z"

    # Refine an existing suite
    ah spec refine --project-name my-project

BARE FORM:
    `ah spec <description>` remains a shortcut for `ah spec new <description>`.
"#
)]
pub struct SpecArgs {
    #[command(subcommand)]
    pub command: Option<SpecCommand>,

    #[command(flatten)]
    pub bare_new: SpecNewArgs,
}

#[derive(Subcommand, Clone)]
pub enum SpecCommand {
    /// Generate a specification suite for a project.
    New(SpecNewArgs),
    /// Start or resume the spec refinement campaign.
    Refine(SpecRefineArgs),
}

impl SpecArgs {
    /// Execute the `ah spec` command.
    pub async fn run(self, config: &Config, ah_lib: &AhLib) -> Result<()> {
        match self.command {
            Some(SpecCommand::New(args)) => args.run(config, ah_lib).await,
            Some(SpecCommand::Refine(args)) => args.run(config).await,
            None => self.bare_new.run(config, ah_lib).await,
        }
    }
}

/// Arguments for `ah spec new`.
#[derive(Args, Clone)]
#[command(
    about = "Generate a specification suite for a project",
    after_help = r#"EXAMPLES:
    # Quick spec from a project idea (default)
    ah spec new "Build me a clone of product P with features X, Y, Z"

    # Deep spec with refinement handoff
    ah spec new --deep "Build me a clone of product P with features X, Y, Z"

    # Use features from ah research output
    ah spec new --from-features specs/features/ "Build me a clone of product P with features X, Y, Z"

    # Specify output directory and project name
    ah spec new --project-name my-project --output-dir ./specs/ \
        "Build me a clone of product P with features X, Y, Z"

    # Use a specific AI provider
    ah spec new --service gemini "Build a task management app"

OUTPUT:
    Quick mode produces a single combined spec:
      specs/my-project/
      └── Spec.md

    Deep mode produces individual documents:
      specs/my-project/
      ├── Spec-Index.md
      ├── PRD.md
      ├── Architecture.md
      └── API.md
"#
)]
pub struct SpecNewArgs {
    /// Project description or idea.
    #[arg(value_name = "PROJECT_DESCRIPTION")]
    pub description: Option<String>,

    /// Quick specification -- single combined document (default).
    #[arg(long)]
    pub quick: bool,

    /// Deep specification -- individual documents with coherence refinement.
    #[arg(long, conflicts_with = "quick")]
    pub deep: bool,

    /// Output directory for spec files.
    #[arg(long, default_value = "specs")]
    pub output_dir: PathBuf,

    /// Project name (auto-generated from description if omitted).
    #[arg(long)]
    pub project_name: Option<String>,

    /// Use a specific chat service, skipping auto-selection.
    #[arg(long, value_name = "SERVICE")]
    pub service: Option<crate::cloud_coding::ChatService>,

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

    /// Deprecated and ignored. Browser automation always uses the Electron app browser.
    #[arg(long, value_name = "PATH", hide = true)]
    pub browser_executable: Option<std::path::PathBuf>,

    /// Input feature catalog directory (uses `ah research` output for context).
    #[arg(long, value_name = "DIR")]
    pub from_features: Option<PathBuf>,
}

/// Arguments for `ah spec refine`.
#[derive(Args, Clone)]
#[command(about = "Start or resume the spec refinement campaign")]
pub struct SpecRefineArgs {
    /// Optional subsystem bundle selector (reserved for future rounds).
    #[arg(value_name = "BUNDLE_GLOB")]
    pub bundle_glob: Option<String>,

    /// Refinement loop mode.
    #[arg(long = "loop", value_enum, default_value_t = SpecRefineLoopMode::Rigid)]
    pub loop_mode: SpecRefineLoopMode,

    /// Output directory where spec suites live.
    #[arg(long, default_value = "specs")]
    pub output_dir: PathBuf,

    /// Project name whose refinement ledger should be started or resumed.
    #[arg(long)]
    pub project_name: Option<String>,

    /// Browser/remote reviewers to run, optionally with a persona lens.
    #[arg(long, value_delimiter = ',', value_name = "SPEC")]
    pub reviewers: Option<Vec<String>>,

    /// Also consider local agents as reviewer candidates.
    #[arg(long)]
    pub with_agents: bool,

    /// Only use local agents as reviewers.
    #[arg(long, conflicts_with = "with_agents")]
    pub only_agents: bool,

    /// Use deep-research mode for all review dispatches (default).
    #[arg(long, conflicts_with_all = ["deep_think", "instant"])]
    pub deep_research: bool,

    /// Use deep-think mode for all review dispatches.
    #[arg(long, conflicts_with_all = ["deep_research", "instant"])]
    pub deep_think: bool,

    /// Use instant mode for all review dispatches.
    #[arg(long, conflicts_with_all = ["deep_research", "deep_think"])]
    pub instant: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum SpecRefineLoopMode {
    Rigid,
    Agentic,
    Smart,
}

impl SpecRefineLoopMode {
    fn as_loop_mode(self) -> LoopMode {
        match self {
            Self::Rigid => LoopMode::Rigid,
            Self::Agentic => LoopMode::Agentic,
            Self::Smart => LoopMode::Smart,
        }
    }
}

impl SpecNewArgs {
    /// Default timeout for spec generation (10 minutes).
    const SPEC_TIMEOUT: u64 = 600;

    /// Execute the `ah spec` command.
    #[allow(clippy::disallowed_methods)]
    pub async fn run(self, config: &Config, ah_lib: &AhLib) -> Result<()> {
        let description = self.description.as_deref().ok_or_else(|| {
            anyhow::anyhow!(
                "No project description provided.\n\n\
                 Usage:\n  \
                 ah spec \"Build me a clone of product P with features X, Y, Z\"\n  \
                 ah spec --deep --project-name my-app \"A task management application\""
            )
        })?;

        let ask_config = config.ask().cloned().unwrap_or_default();
        let research_config = config.research().cloned().unwrap_or_default();

        // Determine project name
        let project_name =
            self.project_name.clone().unwrap_or_else(|| derive_project_name(description));

        // Resolve output directory: {output_dir}/{project_name}/
        let project_dir = self.output_dir.join(&project_name);

        // Resolve timeout
        let timeout = self
            .timeout
            .unwrap_or_else(|| research_config.timeout.unwrap_or(Self::SPEC_TIMEOUT));

        // Resolve streaming
        let stream = if self.stream {
            true
        } else if self.no_stream {
            false
        } else {
            research_config.stream_enabled()
        };

        // Load feature context if available
        let feature_context = if let Some(ref features_dir) = self.from_features {
            load_feature_context(features_dir)?
        } else {
            String::new()
        };

        // Emit the Tier-1 Authoritative-Requirements.md at the project spec
        // root, populated from the developer's description and (when a feature
        // catalog is provided) the developer-origin features. Agent proposals
        // are listed separately as unconfirmed. This is the file the Manager
        // Agent reads (deliverables 1, 3, 4).
        let (developer_features, proposals) = if let Some(ref features_dir) = self.from_features {
            crate::spec_authoritative::read_catalog_provenance(features_dir).with_context(|| {
                format!(
                    "Failed to read feature provenance from {}",
                    features_dir.display()
                )
            })?
        } else {
            (Vec::new(), Vec::new())
        };
        std::fs::create_dir_all(&project_dir).with_context(|| {
            format!(
                "Failed to create output directory: {}",
                project_dir.display()
            )
        })?;
        let ar_path = crate::spec_authoritative::write_authoritative_requirements(
            &project_dir,
            description,
            &developer_features,
            &proposals,
        )
        .with_context(|| "Failed to write Authoritative-Requirements.md")?;
        eprintln!(
            "Wrote {} ({} developer-authoritative feature(s), {} agent proposal(s))",
            ar_path.display(),
            developer_features.len(),
            proposals.len()
        );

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
                 ah spec --only-agents \"your project description\"\n\n\
                 To allow managed login acquisition:\n  \
                 ah spec --allow-login \"your project description\""
            );
        }

        debug!(
            providers = ?providers.iter().map(|p| p.name()).collect::<Vec<_>>(),
            "Selected providers for spec generation"
        );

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

        // Create output directory
        std::fs::create_dir_all(&project_dir).with_context(|| {
            format!(
                "Failed to create output directory: {}",
                project_dir.display()
            )
        })?;

        let is_deep = self.deep;

        if is_deep {
            self.run_deep(
                description,
                &feature_context,
                &project_dir,
                &project_name,
                &providers,
                &query_config,
                ah_lib,
            )
            .await
        } else {
            self.run_quick(
                description,
                &feature_context,
                &project_dir,
                &providers,
                &query_config,
                ah_lib,
            )
            .await
        }
    }

    /// Quick mode: generate a single combined spec document.
    #[allow(clippy::disallowed_methods)]
    async fn run_quick(
        &self,
        description: &str,
        feature_context: &str,
        project_dir: &std::path::Path,
        providers: &[provider_discovery::Provider],
        query_config: &QueryConfig,
        ah_lib: &AhLib,
    ) -> Result<()> {
        self.run_quick_with_query(
            description,
            feature_context,
            project_dir,
            providers,
            query_config,
            ah_lib,
            &|prompt, providers, query_config| {
                let prompt = prompt.to_string();
                let providers = providers.to_vec();
                let query_config = query_config.clone();
                async move { parallel_query::query_parallel(&prompt, &providers, &query_config).await }
            },
        )
        .await
    }

    async fn run_quick_with_query<F, Fut>(
        &self,
        description: &str,
        feature_context: &str,
        project_dir: &Path,
        providers: &[provider_discovery::Provider],
        query_config: &QueryConfig,
        ah_lib: &AhLib,
        query: &F,
    ) -> Result<()>
    where
        F: Fn(&str, &[provider_discovery::Provider], &QueryConfig) -> Fut,
        Fut: Future<Output = Vec<ProviderResult>>,
    {
        eprintln!("Generating quick spec for: {}", description);
        eprintln!(
            "Using provider(s): {}",
            providers.iter().map(|p| p.name()).collect::<Vec<_>>().join(", ")
        );

        let template = ah_lib
            .workflow("spec-generation.md")
            .context("Failed to load spec-generation template from ah-lib")?;
        let prompt = template
            .replace("{{PROJECT_DESCRIPTION}}", description)
            .replace("{{FEATURE_CONTEXT}}", feature_context);
        let results = query(&prompt, providers, query_config).await;

        let result = first_successful_result(&results)?;

        eprintln!(
            "Got response from {} ({})",
            result.provider,
            format_duration(result.duration_ms),
        );

        let spec_path = project_dir.join("Spec.md");
        std::fs::write(&spec_path, &result.content)
            .with_context(|| format!("Failed to write {}", spec_path.display()))?;
        eprintln!("  Created: {}", spec_path.display());

        let authoritative_path =
            project_dir.join(crate::spec_authoritative::AUTHORITATIVE_REQUIREMENTS_FILE);
        if !authoritative_path.exists() {
            let ar_path = crate::spec_authoritative::write_authoritative_requirements(
                project_dir,
                description,
                &[],
                &[],
            )
            .with_context(|| "Failed to write Authoritative-Requirements.md")?;
            eprintln!("  Created: {}", ar_path.display());
        }

        eprintln!(
            "\nSpec generation complete. Output: {}",
            project_dir.display()
        );

        Ok(())
    }

    /// Deep mode: generate individual spec documents with coherence refinement.
    #[allow(clippy::disallowed_methods)]
    async fn run_deep(
        &self,
        description: &str,
        feature_context: &str,
        project_dir: &Path,
        project_name: &str,
        providers: &[provider_discovery::Provider],
        query_config: &QueryConfig,
        ah_lib: &AhLib,
    ) -> Result<()> {
        self.run_deep_with_query(
            description,
            feature_context,
            project_dir,
            project_name,
            providers,
            query_config,
            ah_lib,
            &|prompt, providers, query_config| {
                let prompt = prompt.to_string();
                let providers = providers.to_vec();
                let query_config = query_config.clone();
                async move { parallel_query::query_parallel(&prompt, &providers, &query_config).await }
            },
            None,
        )
        .await
    }

    async fn run_deep_with_query<F, Fut>(
        &self,
        description: &str,
        feature_context: &str,
        project_dir: &Path,
        project_name: &str,
        providers: &[provider_discovery::Provider],
        query_config: &QueryConfig,
        ah_lib: &AhLib,
        query: &F,
        ledger_root_override: Option<&Path>,
    ) -> Result<()>
    where
        F: Fn(&str, &[provider_discovery::Provider], &QueryConfig) -> Fut,
        Fut: Future<Output = Vec<ProviderResult>>,
    {
        eprintln!("Generating deep spec for: {}", description);
        eprintln!(
            "Using provider(s): {}",
            providers.iter().map(|p| p.name()).collect::<Vec<_>>().join(", ")
        );

        // Phase 1: Generate individual spec documents
        let spec_templates = [
            ("PRD.md", "spec-prd.md"),
            ("Architecture.md", "spec-architecture.md"),
            ("API.md", "spec-api.md"),
        ];

        let spec_docs: Vec<(&str, String)> = spec_templates
            .iter()
            .map(|(filename, template_name)| {
                let template = ah_lib.workflow(template_name).with_context(|| {
                    format!("Failed to load {} template from ah-lib", template_name)
                })?;
                let prompt = template
                    .replace("{{PROJECT_DESCRIPTION}}", description)
                    .replace("{{FEATURE_CONTEXT}}", feature_context);
                Ok((*filename, prompt))
            })
            .collect::<Result<Vec<_>>>()?;

        let mut generated: Vec<(&str, String)> = Vec::new();

        for (filename, prompt) in &spec_docs {
            eprintln!("\nGenerating {}...", filename);
            let results = query(prompt, providers, query_config).await;
            let result = first_successful_result(&results)?;

            eprintln!(
                "  Got response from {} ({})",
                result.provider,
                format_duration(result.duration_ms),
            );

            let path = project_dir.join(filename);
            std::fs::write(&path, &result.content)
                .with_context(|| format!("Failed to write {}", path.display()))?;
            eprintln!("  Created: {}", path.display());

            generated.push((filename, result.content.clone()));
        }

        // Phase 2: Generate Spec-Index.md
        let index_content = generate_spec_index(description, &generated);
        let index_path = project_dir.join("Spec-Index.md");
        std::fs::write(&index_path, &index_content)
            .with_context(|| format!("Failed to write {}", index_path.display()))?;
        eprintln!("  Created: {}", index_path.display());

        // Phase 3: Hand off into the real refinement flow/ledger.
        let refine_args = SpecRefineArgs {
            bundle_glob: None,
            loop_mode: SpecRefineLoopMode::Rigid,
            output_dir: self.output_dir.clone(),
            project_name: Some(project_name.to_string()),
            reviewers: None,
            with_agents: false,
            only_agents: false,
            deep_research: true,
            deep_think: false,
            instant: false,
        };
        refine_args.bootstrap_refinement(project_dir, ledger_root_override).await?;

        eprintln!(
            "\nSpec generation complete. {} documents written to {}",
            generated.len() + 1, // +1 for Spec-Index.md
            project_dir.display()
        );

        Ok(())
    }
}

impl SpecRefineArgs {
    pub async fn run(self, config: &Config) -> Result<()> {
        let project_name = self.project_name.clone().ok_or_else(|| {
            anyhow::anyhow!(
                "`ah spec refine` currently requires --project-name so it can create or resume \
                 the refinement ledger."
            )
        })?;
        let project_dir = self.output_dir.join(&project_name);
        let ledger_path = self.bootstrap_refinement(&project_dir, None).await?;
        match self.loop_mode.as_loop_mode() {
            LoopMode::Rigid => self.run_rigid_round(config, &project_dir, &ledger_path).await,
            other => anyhow::bail!(
                "`ah spec refine --loop {}` is not implemented yet; use `--loop rigid`.",
                match other {
                    LoopMode::Rigid => "rigid",
                    LoopMode::Smart => "smart",
                    LoopMode::Agentic => "agentic",
                    LoopMode::Program => "program",
                }
            ),
        }
    }

    async fn bootstrap_refinement(
        &self,
        project_dir: &Path,
        ledger_root_override: Option<&Path>,
    ) -> Result<PathBuf> {
        if !project_dir.exists() {
            anyhow::bail!("Spec directory does not exist: {}", project_dir.display());
        }

        let project_name = self.project_name.as_deref().ok_or_else(|| {
            anyhow::anyhow!("missing project name for refinement ledger bootstrap")
        })?;
        let ledger_root = ledger_root_override
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(".spec-refinement"));
        std::fs::create_dir_all(&ledger_root).with_context(|| {
            format!(
                "Failed to create refinement ledger directory: {}",
                ledger_root.display()
            )
        })?;

        let ledger_path = ledger_root.join(format!("{project_name}.milestones.org"));
        if !ledger_path.exists() {
            std::fs::write(
                &ledger_path,
                initial_refinement_ledger(project_name, project_dir),
            )
            .with_context(|| format!("Failed to write {}", ledger_path.display()))?;
            eprintln!("  Created: {}", ledger_path.display());
        } else {
            eprintln!("  Reusing: {}", ledger_path.display());
        }

        eprintln!(
            "  Entered refinement campaign for project `{}`{}",
            project_name,
            self.bundle_glob
                .as_deref()
                .map(|glob| format!(" (bundle selector: {glob})"))
                .unwrap_or_default()
        );

        Ok(ledger_path)
    }

    async fn run_rigid_round(
        &self,
        config: &Config,
        project_dir: &Path,
        ledger_path: &Path,
    ) -> Result<()> {
        let ask_config = config.ask().cloned().unwrap_or_default();
        let research_config = config.research().cloned().unwrap_or_default();
        let browser_profile = ask_config.browser_profile.as_deref();
        let chat_services = provider_discovery::discover_chat_services(browser_profile);
        let agents = if self.with_agents || self.only_agents {
            provider_discovery::discover_agents().await
        } else {
            Vec::new()
        };
        let providers = self.resolve_review_providers(
            chat_services,
            agents,
            &ask_config.service_preference_or_default(),
            &ask_config.agent_preference_or_default(),
        )?;

        if providers.is_empty() {
            anyhow::bail!("No available providers found for `ah spec refine`.");
        }

        let modality = self.resolve_review_modality();
        let query_config = QueryConfig {
            timeout_secs: research_config.timeout.unwrap_or(SpecNewArgs::SPEC_TIMEOUT),
            stream: research_config.stream_enabled(),
            deep_research: modality.deep_research(),
            thinking_level: modality.thinking_level(),
            continuation: Default::default(),
            browser_engine: Default::default(),
            incognito: true,
            non_interactive: false,
        };

        self.run_rigid_round_with_query(
            project_dir,
            ledger_path,
            config.bundles().cloned().unwrap_or_default(),
            &providers,
            &query_config,
            &|prompt, providers, query_config| {
                let prompt = prompt.to_string();
                let providers = providers.to_vec();
                let query_config = query_config.clone();
                async move { parallel_query::query_parallel(&prompt, &providers, &query_config).await }
            },
            &default_git_commit,
        )
        .await
    }

    async fn run_rigid_round_with_query<F, Fut, C>(
        &self,
        project_dir: &Path,
        ledger_path: &Path,
        bundles: BundlesConfig,
        providers: &[ResolvedReviewer],
        query_config: &QueryConfig,
        query: &F,
        commit: &C,
    ) -> Result<()>
    where
        F: Fn(&str, &[provider_discovery::Provider], &QueryConfig) -> Fut,
        Fut: Future<Output = Vec<ProviderResult>>,
        C: Fn(&Path, &str, &[&Path]) -> Result<String>,
    {
        let artifact_root = ledger_path.parent().unwrap_or_else(|| Path::new("."));
        let apply_providers =
            providers.iter().map(|reviewer| reviewer.provider.clone()).collect::<Vec<_>>();
        let bundle_dir = artifact_root.join("bundles");
        let review_dir = artifact_root.join("reviews");
        let triage_dir = artifact_root.join("triage");
        std::fs::create_dir_all(&bundle_dir)?;
        std::fs::create_dir_all(&review_dir)?;
        std::fs::create_dir_all(&triage_dir)?;

        for (bundle_name, bundle_content) in
            resolve_refinement_bundles(self.bundle_glob.as_deref(), &bundles, project_dir)?
        {
            let bundle_path = bundle_dir.join(format!("{bundle_name}.md"));
            std::fs::write(&bundle_path, &bundle_content)?;

            let bundle_topic = bundle_topic(&bundle_name, &bundle_content);
            let mut all_findings = Vec::new();
            let mut clean_reviewers = BTreeSet::new();

            for reviewer in providers {
                let review = query_reviewer_with_retry(
                    &bundle_name,
                    &bundle_content,
                    &bundle_topic,
                    reviewer,
                    query_config,
                    query,
                    &review_dir,
                )
                .await?;

                let triage_prompt = render_unprimed_triage_prompt(&bundle_content, &review.content);
                let triage_results = query(
                    &triage_prompt,
                    std::slice::from_ref(&reviewer.provider),
                    query_config,
                )
                .await;
                let triage = first_successful_result(&triage_results)?;
                let triage_path =
                    triage_dir.join(format!("{bundle_name}--{}.md", reviewer.artifact_slug));
                std::fs::write(&triage_path, &triage.content)?;

                let findings = parse_triaged_findings(&triage.content)?;
                if findings.is_empty() {
                    clean_reviewers.insert(reviewer.distinct_perspective_key.clone());
                } else {
                    all_findings.extend(findings);
                }
            }

            if all_findings.is_empty() {
                if clean_reviewers.len() < 2 {
                    anyhow::bail!(
                        "refinement round for {bundle_name} is not convergence-eligible: need at least 2 distinct reviewers, got {}",
                        clean_reviewers.len()
                    );
                }
                continue;
            }

            let touched = apply_findings_with_query(
                project_dir,
                &all_findings,
                &apply_providers,
                query_config,
                query,
            )
            .await?;
            let touched_refs: Vec<&Path> = touched.iter().map(PathBuf::as_path).collect();
            let commit_sha = commit(
                project_dir,
                &format!("spec(refine): checkpoint rigid round for {bundle_name}"),
                &touched_refs,
            )?;
            append_round_to_ledger(ledger_path, &bundle_name, &all_findings, &commit_sha)?;
        }

        Ok(())
    }

    fn resolve_review_modality(&self) -> RefineReviewModality {
        if self.deep_think {
            RefineReviewModality::DeepThink
        } else if self.instant {
            RefineReviewModality::Instant
        } else {
            RefineReviewModality::DeepResearch
        }
    }

    fn resolve_review_providers(
        &self,
        chat_services: Vec<(ChatService, agent_browser_profiles::DiscoveredProfile)>,
        agents: Vec<String>,
        service_preference: &[ah_config_types::research::ResearchService],
        agent_preference: &[String],
    ) -> Result<Vec<ResolvedReviewer>> {
        let available = provider_discovery::select_providers(
            chat_services,
            agents,
            service_preference,
            agent_preference,
            &if self.only_agents {
                SelectionMode::OnlyAgents
            } else {
                SelectionMode::All
            },
            self.with_agents || self.only_agents,
            None,
            None,
        );

        let mut provider_by_name = BTreeMap::new();
        let mut available_order = Vec::new();
        for provider in available {
            available_order.push(provider.name().to_string());
            provider_by_name.insert(provider.name().to_string(), provider);
        }

        let reviewer_specs = if let Some(specs) = &self.reviewers {
            specs.iter().map(|spec| parse_reviewer_spec(spec)).collect::<Result<Vec<_>>>()?
        } else {
            available_order
                .iter()
                .take(2)
                .cloned()
                .map(|name| ReviewerSpec {
                    provider_name: name,
                    persona: None,
                })
                .collect()
        };

        let mut resolved = Vec::new();
        for reviewer in reviewer_specs {
            let provider =
                provider_by_name.get(&reviewer.provider_name).cloned().ok_or_else(|| {
                    anyhow::anyhow!(
                        "requested reviewer '{}' is unavailable for `ah spec refine`",
                        reviewer.provider_name
                    )
                })?;
            let persona = reviewer.persona.clone().unwrap_or_else(|| "design reviewer".to_string());
            resolved.push(ResolvedReviewer {
                distinct_perspective_key: match &reviewer.persona {
                    Some(persona) => format!("{}:{persona}", reviewer.provider_name),
                    None => reviewer.provider_name.clone(),
                },
                artifact_slug: sanitize_artifact_slug(&match &reviewer.persona {
                    Some(persona) => format!("{}-{persona}", reviewer.provider_name),
                    None => reviewer.provider_name.clone(),
                }),
                provider,
                persona,
            });
        }
        Ok(resolved)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RefineReviewModality {
    DeepResearch,
    DeepThink,
    Instant,
}

impl RefineReviewModality {
    fn deep_research(self) -> bool {
        matches!(self, Self::DeepResearch)
    }

    fn thinking_level(self) -> ThinkingLevel {
        match self {
            Self::DeepResearch | Self::DeepThink => ThinkingLevel::DeepThink,
            Self::Instant => ThinkingLevel::Instant,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ReviewerSpec {
    provider_name: String,
    persona: Option<String>,
}

#[derive(Debug, Clone)]
struct ResolvedReviewer {
    distinct_perspective_key: String,
    artifact_slug: String,
    provider: provider_discovery::Provider,
    persona: String,
}

#[derive(Debug, Clone)]
struct AcceptedReview {
    content: String,
}

// =============================================================================
// Helpers
// =============================================================================

/// Derive a project name from the description by taking the first few significant words.
fn derive_project_name(description: &str) -> String {
    let stop_words = [
        "a",
        "an",
        "the",
        "me",
        "my",
        "for",
        "to",
        "of",
        "in",
        "on",
        "with",
        "and",
        "or",
        "build",
        "create",
        "make",
        "develop",
        "implement",
    ];

    let words: Vec<&str> = description
        .split_whitespace()
        .filter(|w| {
            let lower = w.to_lowercase();
            !stop_words.contains(&lower.as_str())
        })
        .take(3)
        .collect();

    if words.is_empty() {
        return "project".to_string();
    }

    words
        .iter()
        .map(|w| {
            w.to_lowercase()
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '-')
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("-")
}

/// Load feature context from a directory of org-mode feature files (from `ah research`).
fn load_feature_context(features_dir: &std::path::Path) -> Result<String> {
    if !features_dir.is_dir() {
        anyhow::bail!(
            "Features directory does not exist: {}",
            features_dir.display()
        );
    }

    let mut context = String::new();
    let mut entries: Vec<_> = std::fs::read_dir(features_dir)
        .with_context(|| {
            format!(
                "Failed to read features directory: {}",
                features_dir.display()
            )
        })?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "org" || ext == "md"))
        .collect();

    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = entry.path();
        let content = std::fs::read_to_string(&path)
            .with_context(|| format!("Failed to read feature file: {}", path.display()))?;

        // Extract the title from org-mode or markdown files
        let title = content
            .lines()
            .find(|l| l.starts_with("#+TITLE:") || l.starts_with("# "))
            .map(|l| {
                l.strip_prefix("#+TITLE:").or_else(|| l.strip_prefix("# ")).unwrap_or(l).trim()
            })
            .unwrap_or_else(|| path.file_stem().and_then(|s| s.to_str()).unwrap_or("unknown"));

        context.push_str(&format!("- **{}**: ", title));

        // Extract the description (first non-header, non-property paragraph)
        let desc: String = content
            .lines()
            .skip_while(|l| {
                l.starts_with("#+")
                    || l.starts_with("* ")
                    || l.starts_with("  :") // properties
                    || l.trim().is_empty()
            })
            .take_while(|l| !l.starts_with("* "))
            .take(3)
            .collect::<Vec<_>>()
            .join(" ");

        if !desc.is_empty() {
            context.push_str(&desc);
        }
        context.push('\n');
    }

    Ok(context)
}

/// Get the first successful result from a set of provider results.
fn first_successful_result(results: &[ProviderResult]) -> Result<&ProviderResult> {
    results
        .iter()
        .find(|r| r.error.is_none() && !r.content.is_empty())
        .ok_or_else(|| {
            let errors: Vec<_> = results
                .iter()
                .filter_map(|r| r.error.as_ref().map(|e| format!("[{}] {}", r.provider, e)))
                .collect();
            anyhow::anyhow!(
                "All providers failed to generate spec.\n{}",
                errors.join("\n")
            )
        })
}

/// Format an optional duration in milliseconds as a human-readable string.
fn format_duration(ms: Option<u64>) -> String {
    ms.map(|d| format!("{:.1}s", d as f64 / 1000.0))
        .unwrap_or_else(|| "?".to_string())
}

/// Generate the Spec-Index.md listing all produced documents.
fn generate_spec_index(description: &str, docs: &[(&str, String)]) -> String {
    let mut out = String::new();

    out.push_str("# Spec Index\n\n");
    out.push_str(&format!(
        "Auto-generated specification suite for: {}\n\n",
        description
    ));

    out.push_str("## Documents\n\n");
    out.push_str("| Document | Description |\n");
    out.push_str("|----------|-------------|\n");

    for (filename, _) in docs {
        let doc_desc = match *filename {
            "PRD.md" => "Product Requirements Document",
            "Architecture.md" => "System architecture and design decisions",
            "API.md" => "API contracts and endpoints",
            _ => "Specification document",
        };
        out.push_str(&format!(
            "| [{}]({}) | {} |\n",
            filename, filename, doc_desc
        ));
    }

    out.push('\n');

    out
}

fn initial_refinement_ledger(project_name: &str, project_dir: &Path) -> String {
    format!(
        "#+TITLE: Spec Refinement Ledger — {project_name}\n\n\
* Document\n\
  :PROPERTIES:\n\
  :status: in_progress\n\
  :project: {project_name}\n\
  :spec_dir: {spec_dir}\n\
  :generated_by: ah spec refine\n\
  :END:\n\n\
* Milestones\n\n\
** M1: Initial refinement bootstrap\n\
   :PROPERTIES:\n\
   :status: in_progress\n\
   :END:\n\
\n\
The generation pipeline completed and handed control to `ah spec refine`.\n\
\n\
- [ ] Run the first refinement round\n",
        spec_dir = project_dir.display()
    )
}

const EXTERNAL_DESIGN_REVIEW_PROMPT: &str = r#"# External Design Review

You are a rigorous, skeptical {{REVIEWER_PERSONA}} reviewing ONE subsystem of a larger system.
Review ONLY this bundle; ignore any prior conversation.

For each finding: SEVERITY, exact location, precise problem, concrete failure scenario, and a
specific recommended fix.

MANDATORY closing section — "External dependencies I could not verify".

## Subsystem under review

{{SUBSYSTEM_BUNDLE}}
"#;

const UNPRIMED_TRIAGE_PROMPT: &str = r#"# Un-primed Triage

Judge each finding against the current subsystem bundle without assuming it is already covered.

Return one item per finding in this exact format:
- STATUS: ACCEPT|ALREADY_PRESENT
  LOCATION: <document path>
  SECTION: <section heading or NEW SECTION>
  SUMMARY: <one-line summary>
  INSTRUCTION: <design-as-planned update instruction>

## Current subsystem bundle
{{SUBSYSTEM_BUNDLE}}

## Review findings
{{REVIEW_OUTPUT}}
"#;

const APPLY_PROMPT: &str = r#"# Specification Refinement

Provide the complete updated document in design-as-planned voice. Do not use history wording such
as previously, now, changed from, fixed, updated, or changelog.

## Original Document
{{DOCUMENT_CONTENT}}

## Issues To Address
{{ISSUES_LIST}}
"#;

#[derive(Debug, Clone, PartialEq, Eq)]
struct TriagedFinding {
    location: String,
    section: String,
    summary: String,
    instruction: String,
}

fn render_external_design_review_prompt(bundle_content: &str, persona: &str) -> String {
    EXTERNAL_DESIGN_REVIEW_PROMPT
        .replace("{{REVIEWER_PERSONA}}", persona)
        .replace("{{SUBSYSTEM_BUNDLE}}", bundle_content)
}

fn render_unprimed_triage_prompt(bundle_content: &str, review_output: &str) -> String {
    UNPRIMED_TRIAGE_PROMPT
        .replace("{{SUBSYSTEM_BUNDLE}}", bundle_content)
        .replace("{{REVIEW_OUTPUT}}", review_output)
}

fn parse_reviewer_spec(raw: &str) -> Result<ReviewerSpec> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        anyhow::bail!("reviewer spec cannot be empty");
    }
    let mut parts = trimmed.splitn(2, ':');
    let provider_name = parts.next().unwrap_or_default().trim().to_ascii_lowercase();
    let persona = parts.next().map(|value| value.trim().to_ascii_lowercase());
    if provider_name.is_empty() {
        anyhow::bail!("reviewer spec {trimmed:?} is missing a provider name");
    }
    if persona.as_deref().is_some_and(str::is_empty) {
        anyhow::bail!("reviewer spec {trimmed:?} has an empty persona");
    }
    Ok(ReviewerSpec {
        provider_name,
        persona,
    })
}

fn sanitize_artifact_slug(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' {
                ch
            } else {
                '-'
            }
        })
        .collect()
}

fn bundle_topic(bundle_name: &str, bundle_content: &str) -> BundleTopic {
    let files = bundle_content
        .lines()
        .filter_map(|line| line.strip_prefix("# File: ").map(|value| value.trim().to_string()))
        .collect::<BTreeSet<_>>();
    BundleTopic {
        bundle_name: bundle_name.to_string(),
        files,
    }
}

#[derive(Debug, Clone)]
struct BundleTopic {
    bundle_name: String,
    files: BTreeSet<String>,
}

fn review_is_on_topic(review_output: &str, topic: &BundleTopic) -> bool {
    let lowered = review_output.to_ascii_lowercase();
    let referenced_files = review_output
        .split(|ch: char| ch.is_whitespace() || matches!(ch, ',' | ';' | '(' | ')' | '[' | ']'))
        .filter_map(|token| {
            let token = token.trim_matches(|ch: char| matches!(ch, '.' | ':' | '"' | '\'' | '`'));
            token.ends_with(".md").then(|| token.to_string())
        })
        .collect::<BTreeSet<_>>();

    if referenced_files.is_empty() {
        return true;
    }

    if referenced_files.iter().any(|file| !topic.files.contains(file)) {
        return false;
    }

    lowered.contains(&topic.bundle_name.to_ascii_lowercase())
        || referenced_files.iter().any(|file| topic.files.contains(file))
}

fn render_review_prompt(bundle_content: &str, reviewer: &ResolvedReviewer) -> String {
    let mut prompt = render_external_design_review_prompt(bundle_content, &reviewer.persona);
    if matches!(
        reviewer.provider,
        provider_discovery::Provider::Agent { .. }
    ) {
        prompt.push_str(
            "\nUse web research where needed to verify external dependencies, standards, and current platform behavior.\n",
        );
    }
    prompt
}

async fn query_reviewer_with_retry<F, Fut>(
    bundle_name: &str,
    bundle_content: &str,
    bundle_topic: &BundleTopic,
    reviewer: &ResolvedReviewer,
    query_config: &QueryConfig,
    query: &F,
    review_dir: &Path,
) -> Result<AcceptedReview>
where
    F: Fn(&str, &[provider_discovery::Provider], &QueryConfig) -> Fut,
    Fut: Future<Output = Vec<ProviderResult>>,
{
    let review_prompt = render_review_prompt(bundle_content, reviewer);
    let mut review_query_config = query_config.clone();
    review_query_config.incognito = true;
    for attempt in 1..=2 {
        let review_results = query(
            &review_prompt,
            std::slice::from_ref(&reviewer.provider),
            &review_query_config,
        )
        .await;
        let review = first_successful_result(&review_results)?;
        let review_path = if attempt == 1 {
            review_dir.join(format!("{bundle_name}--{}.md", reviewer.artifact_slug))
        } else {
            review_dir.join(format!(
                "{bundle_name}--{}.attempt-{attempt}.md",
                reviewer.artifact_slug
            ))
        };
        std::fs::write(&review_path, &review.content)?;
        if review_is_on_topic(&review.content, bundle_topic) {
            return Ok(AcceptedReview {
                content: review.content.clone(),
            });
        }
        let rejected_path = review_dir.join(format!(
            "{bundle_name}--{}.attempt-{attempt}.rejected.md",
            reviewer.artifact_slug
        ));
        std::fs::write(&rejected_path, &review.content)?;
    }

    anyhow::bail!(
        "reviewer {} produced off-topic output for bundle {} twice",
        reviewer.distinct_perspective_key,
        bundle_name
    )
}

fn resolve_refinement_bundles(
    bundle_glob: Option<&str>,
    bundles: &BundlesConfig,
    project_dir: &Path,
) -> Result<Vec<(String, String)>> {
    if !bundles.is_empty() {
        let selected = if let Some(pattern) = bundle_glob {
            crate::bundle::select_bundles_by_glob(pattern, bundles)?
        } else {
            bundles.iter().map(|(name, cfg)| (name.clone(), cfg)).collect()
        };
        let repo_root = infer_refinement_repo_root(project_dir)?;
        return selected
            .into_iter()
            .map(|(name, cfg)| {
                let content = crate::bundle::pack_bundle(&name, cfg, &repo_root, None, None)?;
                Ok((name, content))
            })
            .collect();
    }

    Ok(vec![(
        bundle_glob.unwrap_or("full-spec").to_string(),
        synthesize_project_bundle(project_dir)?,
    )])
}

fn infer_refinement_repo_root(project_dir: &Path) -> Result<PathBuf> {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(project_dir)
        .output()
        .with_context(|| {
            format!(
                "failed to locate git repository root for refinement project {}",
                project_dir.display()
            )
        })?;
    if output.status.success() {
        return Ok(PathBuf::from(
            String::from_utf8(output.stdout)
                .context("git rev-parse --show-toplevel output is not valid UTF-8")?
                .trim(),
        ));
    }

    for ancestor in project_dir.ancestors() {
        if ancestor.join(".git").exists() || ancestor.join(".agents").exists() {
            return Ok(ancestor.to_path_buf());
        }
    }

    std::env::current_dir()
        .context("cannot determine current directory for bundle packing fallback")
}

fn synthesize_project_bundle(project_dir: &Path) -> Result<String> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(project_dir)?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    files.sort();

    let mut bundle = String::new();
    for path in files {
        let name = path.file_name().and_then(|value| value.to_str()).unwrap_or("unknown");
        bundle.push_str(&format!("# File: {name}\n\n"));
        bundle.push_str(&std::fs::read_to_string(&path)?);
        bundle.push_str("\n\n");
    }
    Ok(bundle)
}

fn parse_triaged_findings(content: &str) -> Result<Vec<TriagedFinding>> {
    let mut findings = Vec::new();
    let normalized = if content.contains("\n- STATUS: ") {
        content.to_string()
    } else {
        format!("- STATUS: {content}")
    };
    for block in normalized.split("\n- STATUS: ").filter(|block| !block.trim().is_empty()) {
        let block = if block.starts_with("ACCEPT") || block.starts_with("ALREADY_PRESENT") {
            format!("- STATUS: {block}")
        } else {
            block.to_string()
        };
        if !block.contains("STATUS: ACCEPT") {
            continue;
        }
        findings.push(TriagedFinding {
            location: extract_triage_field(&block, "LOCATION")?,
            section: extract_triage_field(&block, "SECTION")?,
            summary: extract_triage_field(&block, "SUMMARY")?,
            instruction: extract_triage_field(&block, "INSTRUCTION")?,
        });
    }
    Ok(findings)
}

fn extract_triage_field(block: &str, key: &str) -> Result<String> {
    block
        .lines()
        .find_map(|line| line.trim().strip_prefix(&format!("{key}: ")).map(str::to_string))
        .ok_or_else(|| anyhow::anyhow!("triage output missing {key} field"))
}

async fn apply_findings_with_query<F, Fut>(
    project_dir: &Path,
    findings: &[TriagedFinding],
    providers: &[provider_discovery::Provider],
    query_config: &QueryConfig,
    query: &F,
) -> Result<Vec<PathBuf>>
where
    F: Fn(&str, &[provider_discovery::Provider], &QueryConfig) -> Fut,
    Fut: Future<Output = Vec<ProviderResult>>,
{
    let mut touched = Vec::new();
    for finding in findings {
        let doc_path = project_dir.join(&finding.location);
        let original = std::fs::read_to_string(&doc_path)
            .with_context(|| format!("Failed to read {}", doc_path.display()))?;
        let issues = format!(
            "- Section: {}\n- Summary: {}\n- Instruction: {}",
            finding.section, finding.summary, finding.instruction
        );
        let prompt = APPLY_PROMPT
            .replace("{{DOCUMENT_CONTENT}}", &original)
            .replace("{{ISSUES_LIST}}", &issues);
        let applied_results = query(&prompt, providers, query_config).await;
        let applied = first_successful_result(&applied_results)?;
        lint_design_as_planned_voice(&original, &applied.content)?;
        std::fs::write(&doc_path, &applied.content)
            .with_context(|| format!("Failed to write {}", doc_path.display()))?;
        touched.push(doc_path);
    }
    Ok(touched)
}

fn lint_design_as_planned_voice(original: &str, updated: &str) -> Result<()> {
    for added_line in added_lines(original, updated) {
        let lowered = added_line.to_lowercase();
        for banned in [
            "previously",
            "changed from",
            "fixed",
            "updated",
            "addresses issue",
            "review found",
            "changelog",
        ] {
            if lowered.contains(banned) {
                anyhow::bail!(
                    "design-as-planned voice violation: found banned history marker {:?} in added line {:?}",
                    banned,
                    added_line.trim()
                );
            }
        }
    }
    Ok(())
}

fn added_lines(original: &str, updated: &str) -> Vec<String> {
    let mut original_counts = BTreeMap::new();
    for line in original.lines() {
        *original_counts.entry(line).or_insert(0usize) += 1;
    }

    let mut added = Vec::new();
    for line in updated.lines() {
        match original_counts.get_mut(line) {
            Some(count) if *count > 0 => *count -= 1,
            _ => added.push(line.to_string()),
        }
    }
    added
}

fn append_round_to_ledger(
    ledger_path: &Path,
    bundle_name: &str,
    findings: &[TriagedFinding],
    commit_sha: &str,
) -> Result<()> {
    let mut ledger = std::fs::read_to_string(ledger_path)?;
    ledger.push_str(&format!(
        "\n*** Round: {bundle_name}\n- commit: {commit_sha}\n- accepted-findings: {}\n",
        findings.len()
    ));
    std::fs::write(ledger_path, ledger)?;
    Ok(())
}

fn default_git_commit(repo: &Path, message: &str, paths: &[&Path]) -> Result<String> {
    use std::process::Command;

    let mut add = Command::new("git");
    add.arg("add");
    for path in paths {
        add.arg(path.strip_prefix(repo).unwrap_or(path));
    }
    let add_status = add.current_dir(repo).status().context("failed to spawn git add")?;
    if !add_status.success() {
        anyhow::bail!("git add failed in {}", repo.display());
    }

    let commit_status = Command::new("git")
        .args(["commit", "-m", message])
        .current_dir(repo)
        .status()
        .context("failed to spawn git commit")?;
    if !commit_status.success() {
        anyhow::bail!("git commit failed in {}", repo.display());
    }

    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo)
        .output()
        .context("failed to run git rev-parse HEAD")?;
    if !output.status.success() {
        anyhow::bail!("git rev-parse HEAD failed in {}", repo.display());
    }
    Ok(String::from_utf8(output.stdout)
        .context("git rev-parse HEAD output is not valid UTF-8")?
        .trim()
        .to_string())
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    #[test]
    fn test_derive_project_name() {
        assert_eq!(
            derive_project_name("Build me a project management tool"),
            "project-management-tool"
        );
        assert_eq!(
            derive_project_name("A task management application"),
            "task-management-application"
        );
        assert_eq!(derive_project_name(""), "project");
        assert_eq!(
            derive_project_name("Create an e-commerce platform with AI recommendations"),
            "e-commerce-platform-ai"
        );
    }

    #[test]
    fn test_generate_spec_index() {
        let docs = vec![
            ("PRD.md", "prd content".to_string()),
            ("Architecture.md", "arch content".to_string()),
            ("API.md", "api content".to_string()),
        ];
        let index = generate_spec_index("Test project", &docs);
        assert!(index.contains("# Spec Index"));
        assert!(index.contains("Test project"));
        assert!(index.contains("[PRD.md](PRD.md)"));
        assert!(index.contains("[Architecture.md](Architecture.md)"));
        assert!(index.contains("[API.md](API.md)"));
        assert!(!index.contains("Coherence-Review.md"));
    }

    #[test]
    fn test_initial_refinement_ledger_contains_project_metadata() {
        let ledger = initial_refinement_ledger("my-project", Path::new("specs/my-project"));
        assert!(ledger.contains("Spec Refinement Ledger"));
        assert!(ledger.contains(":project: my-project"));
        assert!(ledger.contains(":spec_dir: specs/my-project"));
        assert!(ledger.contains("ah spec refine"));
    }

    #[test]
    fn test_refine_apply_rejects_history_voice() {
        let err = lint_design_as_planned_voice(
            "# Architecture\n\n- Keep the first release simple.\n",
            "# Architecture\n\n- Keep the first release simple.\n- Previously this section said one thing and now says another.\n",
        )
        .unwrap_err();
        assert!(err.to_string().contains("design-as-planned voice violation"));
    }

    #[test]
    fn test_refine_apply_allows_existing_history_wording_when_diff_is_clean() {
        lint_design_as_planned_voice(
            "# Architecture\n\n- This was documented elsewhere.\n",
            "# Architecture\n\n- This was documented elsewhere.\n- Add retry budgets for remote dependencies.\n",
        )
        .unwrap();
    }

    #[tokio::test]
    async fn test_refine_requires_two_distinct_reviewers() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());

        let project_dir = seed_refine_project(tmp.path());
        let ledger_root = tmp.path().join(".spec-refinement");
        let args = test_refine_args(tmp.path(), vec!["mock:security"]);
        let ledger_path =
            args.bootstrap_refinement(&project_dir, Some(&ledger_root)).await.unwrap();

        let responses = Arc::new(Mutex::new(VecDeque::from([
            String::from(
                "SEVERITY: LOW\nLocation: Architecture.md / Reliability\nProblem: No additional issues found in Architecture.md.\n",
            ),
            String::from(
                "- STATUS: ALREADY_PRESENT\n  LOCATION: Architecture.md\n  SECTION: Reliability\n  SUMMARY: No new findings.\n  INSTRUCTION: None.\n",
            ),
        ])));

        let err = args
            .run_rigid_round_with_query(
                &project_dir,
                &ledger_path,
                BundlesConfig::new(),
                &test_reviewers(&["mock:security"]),
                &test_query_config(),
                &move |_prompt, _providers, _config| {
                    let responses = Arc::clone(&responses);
                    async move { vec![mock_result(responses.lock().unwrap().pop_front().unwrap())] }
                },
                &default_git_commit,
            )
            .await
            .unwrap_err();

        assert!(err.to_string().contains("need at least 2 distinct reviewers"));
        assert_eq!(
            std::fs::read_to_string(project_dir.join("Architecture.md")).unwrap(),
            "# Architecture\n\n## Reliability\n\n- Keep the first release simple.\n"
        );
    }

    #[tokio::test]
    async fn test_refine_rejects_off_topic_review() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());

        let project_dir = seed_refine_project(tmp.path());
        let ledger_root = tmp.path().join(".spec-refinement");
        let args = test_refine_args(tmp.path(), vec!["mock:security", "mock:sre"]);
        let ledger_path =
            args.bootstrap_refinement(&project_dir, Some(&ledger_root)).await.unwrap();

        let responses = Arc::new(Mutex::new(VecDeque::from([
            String::from(
                "SEVERITY: HIGH\nLocation: Payments.md / Retry Budget\nProblem: The payments subsystem is missing retry caps.\n",
            ),
            String::from(
                "SEVERITY: HIGH\nLocation: Architecture.md / Reliability\nProblem: Architecture.md omits bounded retries.\n",
            ),
            String::from(
                "- STATUS: ACCEPT\n  LOCATION: Architecture.md\n  SECTION: Reliability\n  SUMMARY: Define retry budgets and circuit breaking.\n  INSTRUCTION: Specify bounded retries with exponential backoff and a circuit breaker around remote dependencies.\n",
            ),
            String::from(
                "SEVERITY: LOW\nLocation: Architecture.md / Reliability\nProblem: No additional issues found in Architecture.md.\n",
            ),
            String::from(
                "- STATUS: ALREADY_PRESENT\n  LOCATION: Architecture.md\n  SECTION: Reliability\n  SUMMARY: No new findings.\n  INSTRUCTION: None.\n",
            ),
            String::from(
                "# Architecture\n\n## Reliability\n\n- Keep the first release simple.\n- Bound retries with exponential backoff and a circuit breaker around remote dependencies.\n",
            ),
        ])));

        args.run_rigid_round_with_query(
            &project_dir,
            &ledger_path,
            BundlesConfig::new(),
            &test_reviewers(&["mock:security", "mock:sre"]),
            &test_query_config(),
            &move |_prompt, _providers, _config| {
                let responses = Arc::clone(&responses);
                async move { vec![mock_result(responses.lock().unwrap().pop_front().unwrap())] }
            },
            &default_git_commit,
        )
        .await
        .unwrap();

        let rejected = std::fs::read_to_string(
            ledger_root.join("reviews/full-spec--mock-security.attempt-1.rejected.md"),
        )
        .unwrap();
        let accepted_review = std::fs::read_to_string(
            ledger_root.join("reviews/full-spec--mock-security.attempt-2.md"),
        )
        .unwrap();
        let architecture = std::fs::read_to_string(project_dir.join("Architecture.md")).unwrap();

        assert!(rejected.contains("Payments.md"));
        assert!(accepted_review.contains("Architecture.md"));
        assert!(architecture.contains("Bound retries with exponential backoff"));
    }

    #[tokio::test]
    async fn test_reviews_run_isolated() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());

        let project_dir = seed_refine_project(tmp.path());
        let ledger_root = tmp.path().join(".spec-refinement");
        let args = test_refine_args(tmp.path(), vec!["mock:security", "mock:sre"]);
        let ledger_path =
            args.bootstrap_refinement(&project_dir, Some(&ledger_root)).await.unwrap();

        let calls = Arc::new(Mutex::new(Vec::<(usize, bool, String)>::new()));
        let calls_for_query = Arc::clone(&calls);
        let responses = Arc::new(Mutex::new(VecDeque::from([
            String::from(
                "SEVERITY: LOW\nLocation: Architecture.md / Reliability\nProblem: No additional issues found in Architecture.md.\n",
            ),
            String::from(
                "- STATUS: ALREADY_PRESENT\n  LOCATION: Architecture.md\n  SECTION: Reliability\n  SUMMARY: No new findings.\n  INSTRUCTION: None.\n",
            ),
            String::from(
                "SEVERITY: LOW\nLocation: Architecture.md / Reliability\nProblem: No additional issues found in Architecture.md.\n",
            ),
            String::from(
                "- STATUS: ALREADY_PRESENT\n  LOCATION: Architecture.md\n  SECTION: Reliability\n  SUMMARY: No new findings.\n  INSTRUCTION: None.\n",
            ),
        ])));

        args.run_rigid_round_with_query(
            &project_dir,
            &ledger_path,
            BundlesConfig::new(),
            &test_reviewers(&["mock:security", "mock:sre"]),
            &test_query_config(),
            &move |prompt, providers, config| {
                let prompt = prompt.to_string();
                let calls = Arc::clone(&calls_for_query);
                let responses = Arc::clone(&responses);
                let provider_count = providers.len();
                let incognito = config.incognito;
                async move {
                    calls.lock().unwrap().push((provider_count, incognito, prompt.clone()));
                    vec![mock_result(responses.lock().unwrap().pop_front().unwrap())]
                }
            },
            &default_git_commit,
        )
        .await
        .unwrap();

        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 4);
        let review_calls = calls
            .iter()
            .filter(|(_, _, prompt)| prompt.contains("# External Design Review"))
            .collect::<Vec<_>>();
        assert_eq!(review_calls.len(), 2);
        assert!(review_calls.iter().all(|(count, incognito, _)| *count == 1 && *incognito));
        let review_prompts =
            review_calls.iter().map(|(_, _, prompt)| prompt.clone()).collect::<Vec<_>>();
        assert!(review_prompts[0].contains("security"));
        assert!(review_prompts[1].contains("sre"));
        assert!(
            review_prompts
                .iter()
                .all(|prompt| prompt.contains("Use web research where needed"))
        );
    }

    #[tokio::test]
    async fn test_refine_modality_passthrough() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());

        let project_dir = seed_refine_project(tmp.path());
        let ledger_root = tmp.path().join(".spec-refinement");
        let mut args = test_refine_args(tmp.path(), vec!["mock:security", "mock:sre"]);
        args.deep_research = false;
        args.deep_think = true;
        let ledger_path =
            args.bootstrap_refinement(&project_dir, Some(&ledger_root)).await.unwrap();

        let seen = Arc::new(Mutex::new(Vec::<(bool, ThinkingLevel)>::new()));
        let seen_for_query = Arc::clone(&seen);
        let responses = Arc::new(Mutex::new(VecDeque::from([
            String::from(
                "SEVERITY: LOW\nLocation: Architecture.md / Reliability\nProblem: No additional issues found in Architecture.md.\n",
            ),
            String::from(
                "- STATUS: ALREADY_PRESENT\n  LOCATION: Architecture.md\n  SECTION: Reliability\n  SUMMARY: No new findings.\n  INSTRUCTION: None.\n",
            ),
            String::from(
                "SEVERITY: LOW\nLocation: Architecture.md / Reliability\nProblem: No additional issues found in Architecture.md.\n",
            ),
            String::from(
                "- STATUS: ALREADY_PRESENT\n  LOCATION: Architecture.md\n  SECTION: Reliability\n  SUMMARY: No new findings.\n  INSTRUCTION: None.\n",
            ),
        ])));

        args.run_rigid_round_with_query(
            &project_dir,
            &ledger_path,
            BundlesConfig::new(),
            &test_reviewers(&["mock:security", "mock:sre"]),
            &QueryConfig {
                deep_research: false,
                thinking_level: ThinkingLevel::DeepThink,
                ..test_query_config()
            },
            &move |_prompt, _providers, config| {
                let seen = Arc::clone(&seen_for_query);
                let responses = Arc::clone(&responses);
                let config = config.clone();
                async move {
                    seen.lock().unwrap().push((config.deep_research, config.thinking_level));
                    vec![mock_result(responses.lock().unwrap().pop_front().unwrap())]
                }
            },
            &default_git_commit,
        )
        .await
        .unwrap();

        let seen = seen.lock().unwrap();
        assert!(!seen.is_empty());
        assert!(seen.iter().all(|(deep_research, level)| {
            !*deep_research && *level == ThinkingLevel::DeepThink
        }));
    }

    #[tokio::test]
    async fn test_refine_apply_rejects_history_voice_during_rigid_round() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());

        let project_dir = tmp.path().join("specs").join("demo");
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::write(
            project_dir.join("Architecture.md"),
            "# Architecture\n\n## Reliability\n\n- Keep the first release simple.\n",
        )
        .unwrap();

        let ledger_root = tmp.path().join(".spec-refinement");
        let args = SpecRefineArgs {
            bundle_glob: None,
            loop_mode: SpecRefineLoopMode::Rigid,
            output_dir: tmp.path().join("specs"),
            project_name: Some("demo".to_string()),
            reviewers: Some(vec!["mock:security".to_string(), "mock:sre".to_string()]),
            with_agents: false,
            only_agents: false,
            deep_research: true,
            deep_think: false,
            instant: false,
        };
        let ledger_path =
            args.bootstrap_refinement(&project_dir, Some(&ledger_root)).await.unwrap();
        let initial_head = git_output(&project_dir, &["rev-parse", "HEAD"]);

        let responses = Arc::new(Mutex::new(VecDeque::from([
            String::from(
                "SEVERITY: HIGH\nLocation: Architecture.md / Reliability\nProblem: The spec omits a retry budget.\nFailure scenario: A dependency outage can trigger an unbounded retry storm.\nRecommended fix: Add explicit exponential-backoff retry limits and a circuit breaker.\n",
            ),
            String::from(
                "- STATUS: ACCEPT\n  LOCATION: Architecture.md\n  SECTION: Reliability\n  SUMMARY: Define retry budgets and circuit breaking.\n  INSTRUCTION: Specify bounded retries with exponential backoff and a circuit breaker around remote dependencies.\n",
            ),
            String::from(
                "SEVERITY: LOW\nLocation: Architecture.md / Reliability\nProblem: No additional issues found in Architecture.md.\n",
            ),
            String::from(
                "- STATUS: ALREADY_PRESENT\n  LOCATION: Architecture.md\n  SECTION: Reliability\n  SUMMARY: No new findings.\n  INSTRUCTION: None.\n",
            ),
            String::from(
                "# Architecture\n\n## Reliability\n\n- Keep the first release simple.\n- Previously the spec omitted retry limits, but now it uses bounded retries with exponential backoff.\n",
            ),
        ])));

        let err = args
            .run_rigid_round_with_query(
                &project_dir,
                &ledger_path,
                BundlesConfig::new(),
                &test_reviewers(&["mock:security", "mock:sre"]),
                &test_query_config(),
                &move |_prompt, _providers, _config| {
                    let responses = Arc::clone(&responses);
                    async move { vec![mock_result(responses.lock().unwrap().pop_front().unwrap())] }
                },
                &default_git_commit,
            )
            .await
            .unwrap_err();

        assert!(err.to_string().contains("design-as-planned voice violation"));
        assert_eq!(
            std::fs::read_to_string(project_dir.join("Architecture.md")).unwrap(),
            "# Architecture\n\n## Reliability\n\n- Keep the first release simple.\n"
        );
        assert_eq!(
            git_output(&project_dir, &["rev-parse", "HEAD"]),
            initial_head
        );
        let ledger = std::fs::read_to_string(&ledger_path).unwrap();
        assert!(!ledger.contains("- commit: "));
    }

    #[test]
    fn test_resolve_refinement_bundles_uses_project_repo_root_for_configured_bundles() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());

        let project_dir = tmp.path().join("specs").join("demo");
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::write(
            project_dir.join("Architecture.md"),
            "# Architecture\n\n- Bundle from the temp refinement repo.\n",
        )
        .unwrap();

        let mut bundles = BundlesConfig::new();
        bundles.insert(
            "demo".to_string(),
            ah_config_types::bundles::BundleConfig {
                include: vec!["specs/demo/Architecture.md".to_string()],
                header: Some("Temp repo bundle".to_string()),
                ..Default::default()
            },
        );

        let resolved = resolve_refinement_bundles(Some("demo"), &bundles, &project_dir).unwrap();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].0, "demo");
        assert!(resolved[0].1.contains("Bundle from the temp refinement repo."));
        assert!(resolved[0].1.contains("Temp repo bundle"));
    }

    #[tokio::test]
    async fn test_spec_new_quick_generates_core_suite() {
        let tmp = tempfile::tempdir().unwrap();
        let ah_lib = AhLib::new(None, None);
        let project_name = "mock-quick";
        let project_dir = tmp.path().join("specs").join(project_name);
        let responses = Arc::new(Mutex::new(VecDeque::from([String::from(
            "# Spec\n\n## Goals\n\n- Capture the product brief.\n\n## Architecture\n\n- Keep the first cut simple.\n",
        )])));

        let args = SpecNewArgs {
            description: Some("Build a mock quick spec".to_string()),
            quick: true,
            deep: false,
            output_dir: tmp.path().join("specs"),
            project_name: Some(project_name.to_string()),
            service: None,
            all: false,
            with_agents: false,
            only_agents: false,
            include: None,
            exclude: None,
            allow_login: false,
            browser_profile: None,
            timeout: None,
            stream: false,
            no_stream: false,
            browser_executable: None,
            from_features: None,
        };
        std::fs::create_dir_all(&project_dir).unwrap();

        args.run_quick_with_query(
            "Build a mock quick spec",
            "",
            &project_dir,
            &[provider_discovery::Provider::Agent {
                name: "mock".to_string(),
            }],
            &test_query_config(),
            &ah_lib,
            &move |_prompt, _providers, _config| {
                let responses = Arc::clone(&responses);
                async move {
                    vec![ProviderResult {
                        provider: "mock".to_string(),
                        content: responses.lock().unwrap().pop_front().unwrap(),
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

        let spec = std::fs::read_to_string(project_dir.join("Spec.md")).unwrap();
        let authoritative =
            std::fs::read_to_string(project_dir.join("Authoritative-Requirements.md")).unwrap();
        assert!(spec.contains("# Spec"));
        assert!(spec.contains("## Goals"));
        assert!(authoritative.contains("Build a mock quick spec"));
    }

    #[tokio::test]
    async fn test_spec_new_deep_hands_off_to_refine() {
        let tmp = tempfile::tempdir().unwrap();
        let ah_lib = AhLib::new(None, None);
        let project_name = "mock-deep";
        let project_dir = tmp.path().join("specs").join(project_name);
        let ledger_root = tmp.path().join(".spec-refinement");
        let responses = Arc::new(Mutex::new(VecDeque::from([
            String::from("# Product Requirements Document\n\n## Scope\n\n- Core flows.\n"),
            String::from("# Architecture\n\n## Components\n\n- API service.\n"),
            String::from("# API\n\n## Endpoints\n\n- `GET /health`.\n"),
        ])));

        let args = SpecNewArgs {
            description: Some("Build a mock deep spec".to_string()),
            quick: false,
            deep: true,
            output_dir: tmp.path().join("specs"),
            project_name: Some(project_name.to_string()),
            service: None,
            all: false,
            with_agents: false,
            only_agents: false,
            include: None,
            exclude: None,
            allow_login: false,
            browser_profile: None,
            timeout: None,
            stream: false,
            no_stream: false,
            browser_executable: None,
            from_features: None,
        };

        std::fs::create_dir_all(&project_dir).unwrap();
        let _ = crate::spec_authoritative::write_authoritative_requirements(
            &project_dir,
            "Build a mock deep spec",
            &[],
            &[],
        )
        .unwrap();

        args.run_deep_with_query(
            "Build a mock deep spec",
            "",
            &project_dir,
            project_name,
            &[provider_discovery::Provider::Agent {
                name: "mock".to_string(),
            }],
            &test_query_config(),
            &ah_lib,
            &move |_prompt, _providers, _config| {
                let responses = Arc::clone(&responses);
                async move {
                    vec![ProviderResult {
                        provider: "mock".to_string(),
                        content: responses.lock().unwrap().pop_front().unwrap(),
                        model: Some("mock-model".to_string()),
                        duration_ms: Some(1),
                        error: None,
                        conversation_id: None,
                    }]
                }
            },
            Some(&ledger_root),
        )
        .await
        .unwrap();

        assert!(project_dir.join("PRD.md").exists());
        assert!(project_dir.join("Architecture.md").exists());
        assert!(project_dir.join("API.md").exists());
        assert!(project_dir.join("Spec-Index.md").exists());
        assert!(!project_dir.join("Coherence-Review.md").exists());

        let ledger =
            std::fs::read_to_string(ledger_root.join(format!("{project_name}.milestones.org")))
                .unwrap();
        assert!(ledger.contains("Spec Refinement Ledger"));
        assert!(ledger.contains("Initial refinement bootstrap"));
    }

    fn test_query_config() -> QueryConfig {
        QueryConfig {
            timeout_secs: 1,
            stream: false,
            deep_research: true,
            thinking_level: ah_config_types::ask::ThinkingLevel::DeepThink,
            continuation: Default::default(),
            browser_engine: Default::default(),
            incognito: false,
            non_interactive: true,
        }
    }

    fn test_refine_args(root: &Path, reviewers: Vec<&str>) -> SpecRefineArgs {
        SpecRefineArgs {
            bundle_glob: None,
            loop_mode: SpecRefineLoopMode::Rigid,
            output_dir: root.join("specs"),
            project_name: Some("demo".to_string()),
            reviewers: Some(reviewers.into_iter().map(str::to_string).collect()),
            with_agents: false,
            only_agents: false,
            deep_research: true,
            deep_think: false,
            instant: false,
        }
    }

    fn seed_refine_project(root: &Path) -> PathBuf {
        let project_dir = root.join("specs").join("demo");
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::write(
            project_dir.join("Architecture.md"),
            "# Architecture\n\n## Reliability\n\n- Keep the first release simple.\n",
        )
        .unwrap();
        project_dir
    }

    fn mock_result(content: String) -> ProviderResult {
        ProviderResult {
            provider: "mock".to_string(),
            content,
            model: Some("mock-model".to_string()),
            duration_ms: Some(1),
            error: None,
            conversation_id: None,
        }
    }

    fn test_reviewers(specs: &[&str]) -> Vec<ResolvedReviewer> {
        specs
            .iter()
            .map(|spec| {
                let spec = parse_reviewer_spec(spec).unwrap();
                let slug_input = match &spec.persona {
                    Some(persona) => format!("{}-{persona}", spec.provider_name),
                    None => spec.provider_name.clone(),
                };
                let persona = spec.persona.clone().unwrap_or_else(|| "design reviewer".to_string());
                ResolvedReviewer {
                    distinct_perspective_key: match spec.persona {
                        Some(ref persona) => format!("{}:{persona}", spec.provider_name),
                        None => spec.provider_name.clone(),
                    },
                    artifact_slug: sanitize_artifact_slug(&slug_input),
                    provider: provider_discovery::Provider::Agent {
                        name: spec.provider_name,
                    },
                    persona,
                }
            })
            .collect()
    }

    fn init_git_repo(path: &Path) {
        use std::process::Command;

        assert!(
            Command::new("git")
                .arg("init")
                .arg("-q")
                .current_dir(path)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["config", "user.email", "spec-refine-test@example.invalid"])
                .current_dir(path)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["config", "user.name", "Spec Refine Test"])
                .current_dir(path)
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(path.join(".gitignore"), "target/\n").unwrap();
        assert!(
            Command::new("git")
                .args(["add", ".gitignore"])
                .current_dir(path)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["commit", "-m", "chore: seed repo"])
                .current_dir(path)
                .status()
                .unwrap()
                .success()
        );
    }

    fn git_output(repo: &Path, args: &[&str]) -> String {
        use std::process::Command;

        let output = Command::new("git").args(args).current_dir(repo).output().unwrap();
        assert!(output.status.success(), "git {:?} failed", args);
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }
}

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

use crate::cloud_coding::ProviderResult;
use crate::config::Config;
use crate::parallel_query::{self, QueryConfig};
use crate::provider_discovery::{self, SelectionMode};
use ah_lib_loader::AhLib;
use anyhow::{Context, Result};
use clap::{Args, Subcommand};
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
            Some(SpecCommand::Refine(args)) => args.run().await,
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

    /// Output directory where spec suites live.
    #[arg(long, default_value = "specs")]
    pub output_dir: PathBuf,

    /// Project name whose refinement ledger should be started or resumed.
    #[arg(long)]
    pub project_name: Option<String>,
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
            output_dir: self.output_dir.clone(),
            project_name: Some(project_name.to_string()),
        };
        refine_args.start_refinement(project_dir, ledger_root_override).await?;

        eprintln!(
            "\nSpec generation complete. {} documents written to {}",
            generated.len() + 1, // +1 for Spec-Index.md
            project_dir.display()
        );

        Ok(())
    }
}

impl SpecRefineArgs {
    pub async fn run(self) -> Result<()> {
        let project_name = self.project_name.clone().ok_or_else(|| {
            anyhow::anyhow!(
                "`ah spec refine` currently requires --project-name so it can create or resume \
                 the refinement ledger."
            )
        })?;
        let project_dir = self.output_dir.join(&project_name);
        self.start_refinement(&project_dir, None).await
    }

    async fn start_refinement(
        &self,
        project_dir: &Path,
        ledger_root_override: Option<&Path>,
    ) -> Result<()> {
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

        Ok(())
    }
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
}

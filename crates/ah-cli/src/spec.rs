// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah spec` -- Specification generation for new projects.
//!
//! Given a project description (and optionally a feature map from `ah research`),
//! this command generates a suite of specification documents:
//! PRD, Architecture, and API contracts.
//!
//! Two modes:
//! - `--quick` (default): Generates a single combined spec document in one AI pass.
//! - `--deep`: Generates individual spec documents with a coherence refinement pass.

use crate::cloud_coding::ProviderResult;
use crate::config::Config;
use crate::parallel_query::{self, QueryConfig};
use crate::provider_discovery::{self, SelectionMode};
use ah_lib_loader::AhLib;
use anyhow::{Context, Result};
use clap::Args;
use std::path::PathBuf;
use tracing::debug;

/// Arguments for the `ah spec` command.
#[derive(Args, Clone)]
#[command(
    about = "Generate a specification suite for a project",
    after_help = r#"EXAMPLES:
    # Quick spec from a project idea (default)
    ah spec "Build me a Figma clone"

    # Deep spec with refinement pass
    ah spec --deep "Build me a Figma clone"

    # Use features from ah research output
    ah spec --from-features specs/features/ "Build me a Figma clone"

    # Specify output directory and project name
    ah spec --project-name figma-clone --output-dir ./specs/ \
        "Build me a Figma clone"

    # Use a specific AI provider
    ah spec --service gemini "Build a task management app"

OUTPUT:
    Quick mode produces a single combined spec:
      specs/figma-clone/
      └── Spec.md

    Deep mode produces individual documents:
      specs/figma-clone/
      ├── Spec-Index.md
      ├── PRD.md
      ├── Architecture.md
      └── API.md
"#
)]
pub struct SpecArgs {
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

    /// Path to browser executable (bypasses Electron).
    #[arg(long, value_name = "PATH")]
    pub browser_executable: Option<std::path::PathBuf>,

    /// Input feature map directory (uses `ah research` output for context).
    #[arg(long, value_name = "DIR")]
    pub from_features: Option<PathBuf>,
}

impl SpecArgs {
    /// Default timeout for spec generation (10 minutes).
    const SPEC_TIMEOUT: u64 = 600;

    /// Execute the `ah spec` command.
    #[allow(clippy::disallowed_methods)]
    pub async fn run(self, config: &Config, ah_lib: &AhLib) -> Result<()> {
        let description = self.description.as_deref().ok_or_else(|| {
            anyhow::anyhow!(
                "No project description provided.\n\n\
                 Usage:\n  \
                 ah spec \"Build me a Figma clone\"\n  \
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
                 To allow guest/anonymous access:\n  \
                 ah spec --allow-login \"your project description\""
            );
        }

        debug!(
            providers = ?providers.iter().map(|p| p.name()).collect::<Vec<_>>(),
            "Selected providers for spec generation"
        );

        let query_config = QueryConfig {
            timeout_secs: timeout,
            stream,
            browser_executable: self
                .browser_executable
                .clone()
                .or(ask_config.browser_executable.clone()),
            deep_research: true,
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
        eprintln!("Generating quick spec for: {}", description);
        eprintln!(
            "Using provider(s): {}",
            providers.iter().map(|p| p.name()).collect::<Vec<_>>().join(", ")
        );

        let prompt = match ah_lib.workflow("spec-generation.md") {
            Ok(template) => template
                .replace("{{PROJECT_DESCRIPTION}}", description)
                .replace("{{FEATURE_CONTEXT}}", feature_context),
            Err(e) => {
                eprintln!(
                    "Warning: failed to load spec-generation.md from ah-lib ({}), using inline prompt",
                    e
                );
                build_combined_spec_prompt(description, feature_context)
            }
        };
        let results = parallel_query::query_parallel(&prompt, providers, query_config).await;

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
        project_dir: &std::path::Path,
        providers: &[provider_discovery::Provider],
        query_config: &QueryConfig,
        ah_lib: &AhLib,
    ) -> Result<()> {
        eprintln!("Generating deep spec for: {}", description);
        eprintln!(
            "Using provider(s): {}",
            providers.iter().map(|p| p.name()).collect::<Vec<_>>().join(", ")
        );

        // Phase 1: Generate individual spec documents
        let spec_docs = [
            ("PRD.md", build_prd_prompt(description, feature_context)),
            (
                "Architecture.md",
                build_architecture_prompt(description, feature_context),
            ),
            ("API.md", build_api_prompt(description, feature_context)),
        ];

        let mut generated: Vec<(&str, String)> = Vec::new();

        for (filename, prompt) in &spec_docs {
            eprintln!("\nGenerating {}...", filename);
            let results = parallel_query::query_parallel(prompt, providers, query_config).await;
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

        // Phase 2: Coherence check and refinement
        eprintln!("\nRunning coherence check...");
        let coherence_prompt = match ah_lib.workflow("coherence-refinement.md") {
            Ok(template) => {
                // Build feature context from generated docs for coherence review
                let mut doc_context = String::new();
                for (name, content) in &generated {
                    doc_context.push_str(&format!(
                        "\n--- {} ---\n\n{}\n",
                        name,
                        if content.len() > 15000 {
                            &content[..15000]
                        } else {
                            content
                        }
                    ));
                }
                template.replace("{{FEATURE_CONTEXT}}", &doc_context)
            }
            Err(e) => {
                eprintln!(
                    "Warning: failed to load coherence-refinement.md from ah-lib ({}), using inline prompt",
                    e
                );
                build_coherence_prompt(description, &generated)
            }
        };
        let results =
            parallel_query::query_parallel(&coherence_prompt, providers, query_config).await;

        if let Ok(result) = first_successful_result(&results) {
            let coherence_path = project_dir.join("Coherence-Review.md");
            std::fs::write(&coherence_path, &result.content)
                .with_context(|| format!("Failed to write {}", coherence_path.display()))?;
            eprintln!("  Created: {}", coherence_path.display());

            eprintln!(
                "  Coherence review from {} ({})",
                result.provider,
                format_duration(result.duration_ms),
            );
        } else {
            eprintln!("  Warning: coherence check failed, skipping refinement");
        }

        // Phase 3: Generate Spec-Index.md
        let index_content = generate_spec_index(description, &generated);
        let index_path = project_dir.join("Spec-Index.md");
        std::fs::write(&index_path, &index_content)
            .with_context(|| format!("Failed to write {}", index_path.display()))?;
        eprintln!("  Created: {}", index_path.display());

        eprintln!(
            "\nSpec generation complete. {} documents written to {}",
            generated.len() + 2, // +2 for Coherence-Review.md and Spec-Index.md
            project_dir.display()
        );

        Ok(())
    }
}

// =============================================================================
// Prompt Builders
// =============================================================================

/// Build a prompt for a single combined spec document (quick mode).
fn build_combined_spec_prompt(description: &str, feature_context: &str) -> String {
    let feature_section = if feature_context.is_empty() {
        String::new()
    } else {
        format!(
            "\n\nThe following features have already been identified for this project:\n\n{}\n",
            feature_context
        )
    };

    format!(
        r#"Given the project: "{description}"
{feature_section}
Generate a comprehensive specification document including:

1. **Product Requirements**
   - User goals and personas
   - Core features and user stories
   - Constraints and assumptions
   - Success metrics

2. **Architecture**
   - System design overview
   - Component breakdown
   - Data model
   - Key design decisions and trade-offs

3. **API Contracts**
   - Endpoints (REST or GraphQL)
   - Request/response types
   - Authentication approach
   - Error handling conventions

Output as a well-structured markdown document with clear headings and sections."#
    )
}

/// Build a prompt for the PRD document (deep mode).
fn build_prd_prompt(description: &str, feature_context: &str) -> String {
    let feature_section = if feature_context.is_empty() {
        String::new()
    } else {
        format!(
            "\n\nThe following features have already been identified:\n\n{}\n",
            feature_context
        )
    };

    format!(
        r#"Given the project: "{description}"
{feature_section}
Generate a Product Requirements Document (PRD) covering:

1. **Overview** -- project vision and goals
2. **User Personas** -- who will use this and why
3. **User Stories** -- key user journeys (format: "As a <persona>, I want <goal> so that <benefit>")
4. **Feature Requirements** -- detailed feature list with priorities (P1=must-have through P5=nice-to-have)
5. **Non-Functional Requirements** -- performance, security, scalability, accessibility
6. **Constraints and Assumptions**
7. **Success Metrics** -- how to measure if the product is successful

Output as a well-structured markdown document."#
    )
}

/// Build a prompt for the Architecture document (deep mode).
fn build_architecture_prompt(description: &str, feature_context: &str) -> String {
    let feature_section = if feature_context.is_empty() {
        String::new()
    } else {
        format!(
            "\n\nThe following features have already been identified:\n\n{}\n",
            feature_context
        )
    };

    format!(
        r#"Given the project: "{description}"
{feature_section}
Generate an Architecture document covering:

1. **System Overview** -- high-level architecture diagram description
2. **Component Breakdown** -- each major component, its responsibility, and interfaces
3. **Data Model** -- core entities, relationships, and storage approach
4. **Technology Stack** -- recommended languages, frameworks, databases, and infrastructure
5. **Design Decisions** -- key trade-offs and rationale
6. **Security Architecture** -- authentication, authorization, data protection
7. **Deployment Architecture** -- environments, CI/CD, scaling strategy
8. **Cross-Cutting Concerns** -- logging, monitoring, error handling

Output as a well-structured markdown document."#
    )
}

/// Build a prompt for the API document (deep mode).
fn build_api_prompt(description: &str, feature_context: &str) -> String {
    let feature_section = if feature_context.is_empty() {
        String::new()
    } else {
        format!(
            "\n\nThe following features have already been identified:\n\n{}\n",
            feature_context
        )
    };

    format!(
        r#"Given the project: "{description}"
{feature_section}
Generate an API Contracts document covering:

1. **API Overview** -- style (REST/GraphQL/gRPC), versioning strategy, base URL conventions
2. **Authentication** -- auth mechanism, token format, header conventions
3. **Endpoints** -- for each endpoint:
   - HTTP method and path
   - Description
   - Request parameters/body (with types)
   - Response body (with types)
   - Status codes
   - Example request and response
4. **Common Types** -- shared data types and enums
5. **Error Handling** -- error response format, common error codes
6. **Rate Limiting** -- approach and limits
7. **Pagination** -- cursor or offset-based, response format

Output as a well-structured markdown document with code blocks for request/response examples."#
    )
}

/// Build a coherence check prompt that reviews all generated specs for contradictions.
fn build_coherence_prompt(description: &str, docs: &[(&str, String)]) -> String {
    let mut doc_sections = String::new();
    for (name, content) in docs {
        doc_sections.push_str(&format!(
            "\n\n--- {} ---\n\n{}\n",
            name,
            // Truncate very long docs to stay within reasonable token limits
            if content.len() > 15000 {
                &content[..15000]
            } else {
                content
            }
        ));
    }

    format!(
        r#"Given the project: "{description}"

The following specification documents have been generated:
{doc_sections}

Please review these documents for:

1. **Contradictions** -- any places where documents disagree with each other
2. **Gaps** -- important aspects mentioned in one document but missing from another
3. **Inconsistencies** -- naming differences, conflicting assumptions, mismatched data models
4. **Recommendations** -- specific corrections to resolve each issue

For each issue found, specify:
- Which documents are affected
- The specific contradiction or gap
- A recommended resolution

Output as a structured markdown document."#
    )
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

    out.push_str(
        "| [Coherence-Review.md](Coherence-Review.md) | Cross-document consistency review |\n",
    );
    out.push('\n');

    out
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_derive_project_name() {
        assert_eq!(derive_project_name("Build me a Figma clone"), "figma-clone");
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
    fn test_build_combined_spec_prompt_without_features() {
        let prompt = build_combined_spec_prompt("A todo app", "");
        assert!(prompt.contains("A todo app"));
        assert!(prompt.contains("Product Requirements"));
        assert!(prompt.contains("Architecture"));
        assert!(prompt.contains("API Contracts"));
        assert!(!prompt.contains("features have already been identified"));
    }

    #[test]
    fn test_build_combined_spec_prompt_with_features() {
        let prompt =
            build_combined_spec_prompt("A todo app", "- **Auth**: User login\n- **Tasks**: CRUD");
        assert!(prompt.contains("features have already been identified"));
        assert!(prompt.contains("Auth"));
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
        assert!(index.contains("Coherence-Review.md"));
    }
}

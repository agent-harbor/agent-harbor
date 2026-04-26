// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah plan` -- Milestone plan generation from specs and feature maps.
//!
//! Given a project description (and optionally specs from `ah spec` and/or a
//! feature map from `ah research`), this command generates a `.milestones.org`
//! file that follows the Milestone Files Specification.

use crate::cloud_coding::ProviderResult;
use crate::config::Config;
use crate::parallel_query::{self, QueryConfig};
use crate::provider_discovery::{self, SelectionMode};
use ah_lib_loader::AhLib;
use anyhow::{Context, Result};
use clap::Args;
use std::path::PathBuf;
use tracing::debug;

/// Arguments for the `ah plan` command.
#[derive(Args, Clone)]
#[command(
    about = "Generate a milestone plan from specs and features",
    after_help = r#"EXAMPLES:
    # Generate a plan from a project description
    ah plan "Build me a Figma clone"

    # Generate from existing specs
    ah plan --from-spec specs/figma-clone/ "Build me a Figma clone"

    # Generate from feature map
    ah plan --from-features specs/features/ "Build me a Figma clone"

    # Both specs and features
    ah plan --from-spec specs/figma-clone/ --from-features specs/features/ \
        "Build me a Figma clone"

    # Control number of milestones and output path
    ah plan --milestones 8 --output my-project.milestones.org "Build a task app"

    # Use a specific AI provider
    ah plan --service gemini "Build a task management app"

OUTPUT:
    Produces an org-mode milestone file:
      plan.milestones.org (default) or the path given by --output
"#
)]
pub struct PlanArgs {
    /// Project or task description.
    #[arg(trailing_var_arg = true)]
    pub description: Vec<String>,

    /// Input directory with specs to plan from (e.g. output of `ah spec`).
    #[arg(long, value_name = "DIR")]
    pub from_spec: Option<PathBuf>,

    /// Input feature map directory (e.g. output of `ah research`).
    #[arg(long, value_name = "DIR")]
    pub from_features: Option<PathBuf>,

    /// Output file path for the milestones file.
    #[arg(short, long, value_name = "FILE")]
    pub output: Option<PathBuf>,

    /// Target number of milestones.
    #[arg(long, default_value = "5")]
    pub milestones: usize,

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
}

impl PlanArgs {
    /// Default timeout for plan generation (10 minutes).
    const PLAN_TIMEOUT: u64 = 600;

    /// Execute the `ah plan` command.
    #[allow(clippy::disallowed_methods)]
    pub async fn run(self, config: &Config, ah_lib: &AhLib) -> Result<()> {
        let description = if self.description.is_empty() {
            None
        } else {
            Some(self.description.join(" "))
        };

        // At least one source of context is required.
        if description.is_none() && self.from_spec.is_none() && self.from_features.is_none() {
            anyhow::bail!(
                "No project description or input sources provided.\n\n\
                 Usage:\n  \
                 ah plan \"Build me a Figma clone\"\n  \
                 ah plan --from-spec specs/figma-clone/ \"A task management application\"\n  \
                 ah plan --from-features specs/features/ --milestones 8 \"My project\""
            );
        }

        let ask_config = config.ask().cloned().unwrap_or_default();
        let research_config = config.research().cloned().unwrap_or_default();

        // Resolve output path
        let output_path =
            self.output.clone().unwrap_or_else(|| PathBuf::from("plan.milestones.org"));

        // Resolve timeout
        let timeout = self
            .timeout
            .unwrap_or_else(|| research_config.timeout.unwrap_or(Self::PLAN_TIMEOUT));

        // Resolve streaming
        let stream = if self.stream {
            true
        } else if self.no_stream {
            false
        } else {
            research_config.stream_enabled()
        };

        // Load spec context if available
        let spec_context = if let Some(ref spec_dir) = self.from_spec {
            load_spec_context(spec_dir)?
        } else {
            String::new()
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
                 ah plan --only-agents \"your project description\"\n\n\
                 To allow guest/anonymous access:\n  \
                 ah plan --allow-login \"your project description\""
            );
        }

        debug!(
            providers = ?providers.iter().map(|p| p.name()).collect::<Vec<_>>(),
            "Selected providers for plan generation"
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

        eprintln!(
            "Generating milestone plan{}",
            description.as_deref().map(|d| format!(" for: {}", d)).unwrap_or_default()
        );
        eprintln!(
            "Using provider(s): {}",
            providers.iter().map(|p| p.name()).collect::<Vec<_>>().join(", ")
        );
        eprintln!("Target milestones: {}", self.milestones);

        let prompt = match ah_lib.workflow("milestone-planning.md") {
            Ok(template) => template
                .replace(
                    "{{PROJECT_DESCRIPTION}}",
                    description.as_deref().unwrap_or(""),
                )
                .replace("{{SPEC_CONTEXT}}", &spec_context)
                .replace("{{FEATURE_CONTEXT}}", &feature_context)
                .replace("{{MILESTONE_COUNT}}", &self.milestones.to_string()),
            Err(e) => {
                eprintln!(
                    "Warning: failed to load milestone-planning.md from ah-lib ({}), using inline prompt",
                    e
                );
                build_plan_prompt(
                    description.as_deref().unwrap_or(""),
                    &spec_context,
                    &feature_context,
                    self.milestones,
                )
            }
        };

        let results = parallel_query::query_parallel(&prompt, &providers, &query_config).await;
        let result = first_successful_result(&results)?;

        eprintln!(
            "Got response from {} ({})",
            result.provider,
            format_duration(result.duration_ms),
        );

        // Validate the output has basic milestone structure
        validate_milestones_output(&result.content)?;

        // Ensure parent directory exists
        if let Some(parent) = output_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).with_context(|| {
                    format!("Failed to create output directory: {}", parent.display())
                })?;
            }
        }

        std::fs::write(&output_path, &result.content)
            .with_context(|| format!("Failed to write {}", output_path.display()))?;

        eprintln!("  Created: {}", output_path.display());
        eprintln!("\nPlan generation complete.");

        Ok(())
    }
}

// =============================================================================
// Prompt Builder
// =============================================================================

/// Build the prompt for milestone plan generation.
fn build_plan_prompt(
    description: &str,
    spec_context: &str,
    feature_context: &str,
    milestones: usize,
) -> String {
    let mut context_sections = String::new();

    if !description.is_empty() {
        context_sections.push_str(&format!("\n\nProject description: \"{}\"\n", description));
    }

    if !spec_context.is_empty() {
        context_sections.push_str(&format!(
            "\n\nThe following specification documents have been written for this project:\n\n{}\n",
            spec_context
        ));
    }

    if !feature_context.is_empty() {
        context_sections.push_str(&format!(
            "\n\nThe following features have been identified for this project:\n\n{}\n",
            feature_context
        ));
    }

    format!(
        r#"Given this project/feature set:
{context_sections}

Create a milestone plan with {milestones} milestones in org-mode format.

For each milestone include:
- Name and description
- Deliverables as checkbox items
- Verification criteria (test specifications with pending status)
- Dependencies on other milestones
- Status (all start as planned)

Order the milestones by implementation dependency — foundational work first,
integration and polish last. Each milestone should be a coherent, testable unit
of work.

Output the milestones file in org-mode format following this EXACT template structure:

```
#+TITLE: <Project Name> Milestones

* Document
  :PROPERTIES:
  :next_steps: Begin M0 implementation
  :last_updated: 2026-04-25
  :current_milestone: M0
  :executive_summary: Initial plan generated — all milestones planned
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: <broad goals derived from the project description>
  :related_specs: <links to related specification files, or "None" if not applicable>
  :END:

  <Brief context and scope of the initiative — 2-3 sentences.>

* Milestones

** M0: <Milestone Name>
   :PROPERTIES:
   :status: planned
   :depends_on:
   :END:

*** Deliverables
    - [ ] Deliverable 1
    - [ ] Deliverable 2

*** Verification
    - test_name: <greppable_test_name>
      description: <what the test verifies>
      status: pending

** M1: <Next Milestone Name>
   :PROPERTIES:
   :status: planned
   :depends_on: M0
   :END:

*** Deliverables
    - [ ] ...

*** Verification
    - test_name: ...
      description: ...
      status: pending
```

IMPORTANT rules:
- Use EXACTLY the `:PROPERTIES:` / `:END:` drawer syntax shown above for all properties.
- Milestone IDs are M0, M1, M2, etc. — sequential starting from M0.
- `:depends_on:` lists space-separated milestone IDs that must complete first (empty for M0).
- Every milestone MUST have `*** Deliverables` and `*** Verification` subsections.
- Deliverables are checkbox items (`- [ ]`).
- Verification entries have `test_name`, `description`, and `status: pending`.
- Test names should use descriptive prefixes: `test_` for unit tests, `e2e_` for integration, `smoke_` for smoke tests.
- Do NOT include `*** Implementation Details`, `*** Key Source Files`, or `*** Outstanding Tasks` — those are populated later during implementation.
- Do NOT include any sections other than `* Document`, `* Introduction`, and `* Milestones`.
- Output ONLY the org-mode content, no markdown fences or explanatory text around it."#
    )
}

// =============================================================================
// Context Loaders
// =============================================================================

/// Load specification context from a directory of spec files (from `ah spec`).
fn load_spec_context(spec_dir: &std::path::Path) -> Result<String> {
    if !spec_dir.is_dir() {
        anyhow::bail!("Spec directory does not exist: {}", spec_dir.display());
    }

    let mut context = String::new();
    let mut entries: Vec<_> = std::fs::read_dir(spec_dir)
        .with_context(|| format!("Failed to read spec directory: {}", spec_dir.display()))?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "md" || ext == "org"))
        .collect();

    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = entry.path();
        let content = std::fs::read_to_string(&path)
            .with_context(|| format!("Failed to read spec file: {}", path.display()))?;

        let filename = path.file_name().and_then(|s| s.to_str()).unwrap_or("unknown");

        context.push_str(&format!("\n--- {} ---\n\n", filename));

        // Truncate very long docs to stay within reasonable token limits
        if content.len() > 15000 {
            context.push_str(&content[..15000]);
            context.push_str("\n[... truncated ...]\n");
        } else {
            context.push_str(&content);
        }
        context.push('\n');
    }

    Ok(context)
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

// =============================================================================
// Validation
// =============================================================================

/// Validate that the AI output looks like a valid milestones org-mode file.
#[allow(clippy::disallowed_methods)]
fn validate_milestones_output(content: &str) -> Result<()> {
    // Strip markdown code fences if the AI wrapped the output
    let content = content
        .strip_prefix("```org\n")
        .or_else(|| content.strip_prefix("```\n"))
        .unwrap_or(content);
    let content = content
        .strip_suffix("\n```")
        .or_else(|| content.strip_suffix("\n```\n"))
        .unwrap_or(content);

    let has_title = content.contains("#+TITLE:");
    let has_document = content.contains("* Document");
    let has_milestones_section = content.contains("* Milestones");
    let has_milestone_entry = content.contains("** M0:");
    let has_deliverables = content.contains("*** Deliverables");
    let has_verification = content.contains("*** Verification");

    let mut issues = Vec::new();

    if !has_title {
        issues.push("Missing #+TITLE header");
    }
    if !has_document {
        issues.push("Missing * Document section");
    }
    if !has_milestones_section {
        issues.push("Missing * Milestones section");
    }
    if !has_milestone_entry {
        issues.push("Missing ** M0: milestone entry");
    }
    if !has_deliverables {
        issues.push("Missing *** Deliverables subsection");
    }
    if !has_verification {
        issues.push("Missing *** Verification subsection");
    }

    if !issues.is_empty() {
        eprintln!(
            "Warning: Generated plan has structural issues:\n  - {}",
            issues.join("\n  - ")
        );
        eprintln!("The file has been written but may need manual corrections.");
    }

    // We write the file regardless — a partial plan is better than nothing.
    // The user can run `ah lint` to get detailed diagnostics.
    Ok(())
}

// =============================================================================
// Helpers
// =============================================================================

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
                "All providers failed to generate plan.\n{}",
                errors.join("\n")
            )
        })
}

/// Format an optional duration in milliseconds as a human-readable string.
fn format_duration(ms: Option<u64>) -> String {
    ms.map(|d| format!("{:.1}s", d as f64 / 1000.0))
        .unwrap_or_else(|| "?".to_string())
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_plan_prompt_basic() {
        let prompt = build_plan_prompt("A todo app", "", "", 5);
        assert!(prompt.contains("A todo app"));
        assert!(prompt.contains("5 milestones"));
        assert!(prompt.contains("#+TITLE:"));
        assert!(prompt.contains("* Document"));
        assert!(prompt.contains("*** Deliverables"));
        assert!(prompt.contains("*** Verification"));
    }

    #[test]
    fn test_build_plan_prompt_with_features() {
        let prompt = build_plan_prompt(
            "A todo app",
            "",
            "- **Auth**: User login\n- **Tasks**: CRUD",
            3,
        );
        assert!(prompt.contains("features have been identified"));
        assert!(prompt.contains("Auth"));
        assert!(prompt.contains("3 milestones"));
    }

    #[test]
    fn test_build_plan_prompt_with_specs() {
        let prompt = build_plan_prompt("A todo app", "--- Spec.md ---\nSome spec content", "", 5);
        assert!(prompt.contains("specification documents"));
        assert!(prompt.contains("Spec.md"));
    }

    #[test]
    fn test_validate_milestones_output_valid() {
        let content = r#"#+TITLE: Test Milestones

* Document
  :PROPERTIES:
  :next_steps: Begin M0
  :last_updated: 2026-04-25
  :current_milestone: M0
  :executive_summary: Initial plan
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Build a thing
  :related_specs: None
  :END:

* Milestones

** M0: Setup
   :PROPERTIES:
   :status: planned
   :depends_on:
   :END:

*** Deliverables
    - [ ] Project scaffold

*** Verification
    - test_name: test_scaffold_exists
      description: Verifies project scaffold
      status: pending
"#;
        // Should not produce an error
        validate_milestones_output(content).unwrap();
    }

    #[test]
    fn test_validate_milestones_output_empty() {
        // Empty content should still succeed (warnings only, not errors)
        validate_milestones_output("").unwrap();
    }

    #[test]
    fn test_validate_milestones_strips_code_fences() {
        let content = "```org\n#+TITLE: Test\n\n* Document\n* Milestones\n** M0: X\n*** Deliverables\n*** Verification\n```";
        validate_milestones_output(content).unwrap();
    }
}

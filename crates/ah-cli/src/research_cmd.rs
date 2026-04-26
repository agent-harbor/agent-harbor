// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah research` — Feature discovery for new projects.
//!
//! Given a project description (e.g., "Build me a Figma clone"), this command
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
use ah_lib_loader::AhLib;
use anyhow::{Context, Result};
use clap::Args;
use std::path::PathBuf;
use tracing::debug;

/// Arguments for the `ah research` command.
#[derive(Args, Clone)]
#[command(
    about = "Discover features for a new project",
    after_help = r#"EXAMPLES:
    # Discover features for a project idea
    ah research "Build me a Figma clone"

    # Specify output directory and project name
    ah research --project-name figma-clone --output-dir ./specs/features/ \
        "Build me a Figma clone"

    # Use a specific AI provider
    ah research --service gemini "Build a task management app"

    # Fan out to all providers (default)
    ah research --all "Build me a Figma clone"

OUTPUT:
    Creates org-mode feature files in the output directory:
      specs/features/
      ├── Feature-Index.org
      ├── canvas-rendering-engine.org
      ├── user-authentication.org
      └── ...
"#
)]
pub struct ResearchArgs {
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
}

impl ResearchArgs {
    /// Default timeout for feature discovery (10 minutes).
    const DISCOVERY_TIMEOUT: u64 = 600;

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

    /// Execute the `ah research` command.
    ///
    /// When legacy flags are detected, delegates to `ah ask --deep-research`.
    /// Otherwise, runs the feature discovery pipeline.
    #[allow(clippy::disallowed_methods)]
    pub async fn run(self, config: &Config, ah_lib: &AhLib) -> Result<()> {
        if self.is_legacy_mode() {
            return self.run_legacy(config).await;
        }

        self.run_feature_discovery(config, ah_lib).await
    }

    /// Legacy mode: delegate to `ah ask --deep-research` with deprecation notice.
    #[allow(clippy::disallowed_methods)]
    async fn run_legacy(self, config: &Config) -> Result<()> {
        eprintln!(
            "Note: `ah research` for deep research has been moved to `ah ask --deep-research`. \
             The `ah research` command is now for feature discovery."
        );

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
            deep_research: true,
            output: self.output,
            output_dir: self.output_dir,
            topic: self.topic,
            filename_template: self.filename_template,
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
                 ah research \"Build me a Figma clone\"\n  \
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

        // Build the feature discovery prompt (prefer ah-lib template, fall back to inline)
        let prompt = match ah_lib.workflow("feature-discovery.md") {
            Ok(template) => template.replace("{{PROJECT_DESCRIPTION}}", description),
            Err(e) => {
                eprintln!(
                    "Warning: failed to load feature-discovery.md from ah-lib ({}), using inline prompt",
                    e
                );
                build_feature_discovery_prompt(description)
            }
        };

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
                 To allow guest/anonymous access:\n  \
                 ah research --allow-login \"your project description\""
            );
        }

        debug!(
            providers = ?providers.iter().map(|p| p.name()).collect::<Vec<_>>(),
            "Selected providers for feature discovery"
        );

        eprintln!("Researching features for: {}", description);
        eprintln!(
            "Using provider(s): {}",
            providers.iter().map(|p| p.name()).collect::<Vec<_>>().join(", ")
        );

        // Query providers with the feature discovery prompt
        let query_config = QueryConfig {
            timeout_secs: timeout,
            stream,
            browser_executable: self
                .browser_executable
                .clone()
                .or(ask_config.browser_executable.clone()),
            deep_research: true,
        };

        let results = parallel_query::query_parallel(&prompt, &providers, &query_config).await;

        // Find the first successful result
        let successful_result = results
            .iter()
            .find(|r| r.error.is_none() && !r.content.is_empty())
            .ok_or_else(|| {
                let errors: Vec<_> = results
                    .iter()
                    .filter_map(|r| r.error.as_ref().map(|e| format!("[{}] {}", r.provider, e)))
                    .collect();
                anyhow::anyhow!(
                    "All providers failed to return features.\n{}",
                    errors.join("\n")
                )
            })?;

        eprintln!(
            "Got response from {} ({})",
            successful_result.provider,
            successful_result
                .duration_ms
                .map(|d| format!("{:.1}s", d as f64 / 1000.0))
                .unwrap_or_else(|| "?".to_string())
        );

        // Parse features from the response
        let features = parse_features(&successful_result.content)?;

        if features.is_empty() {
            anyhow::bail!(
                "No features could be parsed from the AI response.\n\
                 The raw response has been printed above for debugging."
            );
        }

        eprintln!("Discovered {} features", features.len());

        // Create output directory
        std::fs::create_dir_all(&output_dir).with_context(|| {
            format!(
                "Failed to create output directory: {}",
                output_dir.display()
            )
        })?;

        // Write feature files
        for feature in &features {
            let filename = feature.filename();
            let path = output_dir.join(&filename);
            let content = feature.to_org();
            std::fs::write(&path, &content)
                .with_context(|| format!("Failed to write {}", path.display()))?;
            eprintln!("  Created: {}", path.display());
        }

        // Generate Feature-Index.org
        let index_path = output_dir.join("Feature-Index.org");
        let index_content = generate_feature_index(description, &features);
        std::fs::write(&index_path, &index_content)
            .with_context(|| format!("Failed to write {}", index_path.display()))?;
        eprintln!("  Created: {}", index_path.display());

        eprintln!(
            "\nFeature discovery complete. {} features written to {}",
            features.len(),
            output_dir.display()
        );

        Ok(())
    }
}

// =============================================================================
// Feature Discovery Prompt
// =============================================================================

/// Build the prompt that asks the AI to enumerate features as JSON.
fn build_feature_discovery_prompt(description: &str) -> String {
    format!(
        r#"Given the project idea: "{description}"

List ALL features needed to build this product. Be comprehensive — include infrastructure, user-facing features, and developer tooling.

For each feature provide:
1. Name (short, descriptive, max 50 characters)
2. Description (1-2 sentences, max 280 characters)
3. Priority: P1 (must-have for MVP) through P5 (nice-to-have)
4. Complexity: trivial, low, medium, high, or very_high
5. Dependencies: which other features (by name) must be built first
6. Acceptance criteria: 5-8 testable criteria (each max 120 characters)

Output ONLY a JSON array of objects. Each object has these fields:
- "name": string
- "description": string
- "priority": string (P1-P5)
- "complexity": string
- "depends_on": array of strings (feature names)
- "acceptance_criteria": array of strings

Example output format:
```json
[
  {{
    "name": "User Authentication",
    "description": "Email/password and OAuth login with session management and secure token storage.",
    "priority": "P1",
    "complexity": "medium",
    "depends_on": [],
    "acceptance_criteria": [
      "Users can register with email and password",
      "Users can log in with Google OAuth",
      "Sessions persist across browser restarts",
      "Password reset via email works end-to-end",
      "Failed login attempts are rate-limited"
    ]
  }}
]
```

Output ONLY the JSON array, no other text before or after it."#
    )
}

// =============================================================================
// Feature Parsing
// =============================================================================

/// A parsed feature extracted from AI response.
#[derive(Debug, Clone)]
struct Feature {
    name: String,
    description: String,
    priority: String,
    complexity: String,
    depends_on: Vec<String>,
    acceptance_criteria: Vec<String>,
}

impl Feature {
    /// Convert the feature name to a kebab-case filename.
    fn filename(&self) -> String {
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
    fn basename(&self) -> String {
        let filename = self.filename();
        filename.strip_suffix(".org").unwrap_or(&filename).to_string()
    }

    /// Render this feature as an org-mode file.
    fn to_org(&self) -> String {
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

        format!(
            r#"#+TITLE: {name}

* Feature
  :PROPERTIES:
  :status: proposed
  :priority: {priority}
  :complexity: {complexity}
  :depends_on: {depends}
  :END:

{description}

* Acceptance Criteria

{criteria}
"#,
            name = self.name,
            priority = self.priority,
            complexity = self.complexity,
            depends = depends_str,
            description = self.description,
            criteria = criteria,
        )
    }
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
fn parse_features(content: &str) -> Result<Vec<Feature>> {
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

        features.push(Feature {
            name,
            description,
            priority,
            complexity,
            depends_on,
            acceptance_criteria,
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
        };
        let org = f.to_org();
        assert!(org.contains("#+TITLE: User Authentication"));
        assert!(org.contains(":status: proposed"));
        assert!(org.contains(":priority: P1"));
        assert!(org.contains("- [ ] Users can register with email"));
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
            },
            Feature {
                name: "Dashboard".to_string(),
                description: "Main page.".to_string(),
                priority: "P2".to_string(),
                complexity: "low".to_string(),
                depends_on: vec!["Auth".to_string()],
                acceptance_criteria: vec![],
            },
        ];
        let index = generate_feature_index("Test project", &features);
        assert!(index.contains("#+TITLE: Feature Index"));
        assert!(index.contains("Total features: 2"));
        assert!(index.contains("auth"));
    }
}

// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `/plan` workflow command resolver.
//!
//! Implements the iterative-planning workflow directive documented in
//! `specs/Public/Iterative-Planning.md` ("Workflow-command integration").
//! Unlike the generic single-line `/<cmd>` directives handled by
//! [`crate::WorkflowProcessor`], `/plan` captures a multi-line goal block:
//! the directive line carries optional `key=value` options, and the lines
//! following it (until the next workflow command or end of input) become
//! the goal text.
//!
//! The resolver substitutes placeholders into the outer-agent prompt
//! template (`ah-lib/workflows/iterative-planning/outer-agent.md`) and
//! produces a standard `CreateTaskRequest` body whose `prompt` field is
//! the substituted outer-agent prompt. The agent itself decides when to
//! stop iterating; no special REST mode is required.

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Path to the milestone-files format specification, surfaced into the
/// outer-agent prompt as `{{MILESTONES_SPEC_PATH}}`.
pub const MILESTONES_SPEC_PATH: &str = "ah-lib/specs/Milestones-Files.md";

/// Serialize a path as a forward-slash string regardless of host platform.
///
/// The `output`, `directory`, and `related-specs` fields of a `/plan`
/// request body are repository-relative POSIX paths that get substituted
/// into the outer-agent prompt template and compared byte-for-byte across
/// platforms (see `ip_m11_plan_action_tests::e2e_tui_plan_action_creates_task`
/// and `specs/Public/Iterative-Planning.md` "Output path"). On Windows,
/// `Path::join` introduces native `\` separators that would otherwise
/// leak into the JSON body. This helper normalises them to `/` so the
/// TUI and CLI emit identical bodies on every host.
pub fn path_to_posix_string(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Default directory under which inferred output paths live, mirroring
/// the CLI default for `ah plan --directory`.
pub const DEFAULT_OUTPUT_DIRECTORY: &str = "specs/Public";

/// Errors produced while resolving a `/plan` directive.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PlanResolverError {
    /// The text given to the resolver did not contain a `/plan` directive.
    #[error("no /plan directive found in input")]
    NoPlanDirective,

    /// The directive line contained a malformed `key=value` option (for
    /// example, missing `=`, empty key, etc.). The message names the bad
    /// token.
    #[error("malformed option on /plan directive: {0}")]
    MalformedOption(String),
}

/// Captured `/plan` block: the options on the directive line plus the
/// goal text that follows until the next workflow command or end of
/// description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanBlock {
    /// `key=value` options parsed from the directive line (e.g.
    /// `iterations=auto`, `output=specs/Public/X.milestones.org`).
    pub options: BTreeMap<String, String>,
    /// Goal text captured from the lines following the directive line,
    /// up to (but not including) the next workflow command line or end
    /// of input. Trimmed of leading and trailing whitespace; interior
    /// blank lines are preserved.
    pub goal: String,
}

/// Find and parse the first `/plan` block in `text`.
///
/// Recognises `/plan` only at the start of a line, with arbitrary
/// `key=value` arguments following it. The captured block stops at the
/// next line beginning with `/<name>` (any other workflow command) or at
/// the end of the input — whichever comes first.
///
/// Returns [`PlanResolverError::NoPlanDirective`] if no such directive
/// is found and [`PlanResolverError::MalformedOption`] if any option on
/// the directive line is unparseable.
pub fn capture_plan_block(text: &str) -> Result<PlanBlock, PlanResolverError> {
    let mut lines = text.lines().enumerate();
    let (directive_idx, directive_line) = loop {
        match lines.next() {
            Some((idx, line)) if is_plan_directive(line) => break (idx, line),
            Some(_) => continue,
            None => return Err(PlanResolverError::NoPlanDirective),
        }
    };
    let _ = directive_idx;

    // Parse options on the directive line (everything after the
    // `/plan` token, whitespace-separated `key=value` pairs).
    let directive_rest = directive_line.trim_start();
    let directive_rest = directive_rest
        .strip_prefix("/plan")
        .expect("is_plan_directive guarantees the prefix");
    let options = parse_options(directive_rest.trim())?;

    // Collect lines following the directive until the next workflow
    // command line or end of input.
    let mut goal_lines: Vec<&str> = Vec::new();
    for (_, line) in lines {
        if is_workflow_command_line(line) {
            break;
        }
        goal_lines.push(line);
    }
    let goal = goal_lines.join("\n").trim().to_string();

    Ok(PlanBlock { options, goal })
}

/// Resolve a captured [`PlanBlock`] against the outer-agent template and
/// build a standard `CreateTaskRequest` body.
///
/// Inputs:
/// - `block`: the captured directive options + goal text.
/// - `outer_agent_template`: the raw template content (typically
///   `ah-lib/workflows/iterative-planning/outer-agent.md`). Accepted as
///   a string so tests and embedded-loader callers share one code path.
/// - `repo_root`: the repository root used to fill `{{REPO_ROOT}}`. The
///   driver running on the backend supplies this; the CLI knows it from
///   the user's working tree.
///
/// Output: a [`ResolvedPlan`] containing the substituted prompt, the
/// resolved option values, and a JSON `CreateTaskRequest` body whose
/// `prompt` field carries the substituted outer-agent prompt. The agent
/// invoked with this prompt orchestrates the planning workflow itself
/// using its built-in tools.
pub fn resolve_plan(
    block: &PlanBlock,
    outer_agent_template: &str,
    repo_root: &str,
) -> ResolvedPlan {
    let iterations = block.options.get("iterations").cloned().unwrap_or_else(|| "auto".to_string());
    let output_path = block.options.get("output").cloned().unwrap_or_default();
    let related_specs: Vec<String> = block
        .options
        .get("related-specs")
        .map(|s| s.split(',').map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect())
        .unwrap_or_default();

    let outer_agent_prompt = substitute_placeholders(
        outer_agent_template,
        &block.goal,
        &output_path,
        &iterations,
        repo_root,
        &related_specs,
    );

    let request_body = json!({
        "prompt": outer_agent_prompt,
        "taskExecutor": {
            "engine": "agent-harbor",
        },
    });

    ResolvedPlan {
        prompt: outer_agent_prompt,
        iterations,
        output_path: PathBuf::from(output_path),
        request_body,
    }
}

/// Output of [`resolve_plan`].
#[derive(Debug, Clone)]
pub struct ResolvedPlan {
    /// The outer-agent prompt with placeholders substituted.
    pub prompt: String,
    /// Resolved `iterations` value (`"1"`, `"auto"`, or `"<N>"`).
    pub iterations: String,
    /// Resolved milestone output path (may be empty when not given on
    /// the directive line — inference happens at the CLI layer).
    pub output_path: PathBuf,
    /// `CreateTaskRequest` body for the standard task-creation flow.
    /// The `prompt` field carries the substituted outer-agent prompt;
    /// no special `taskExecutor.mode` is set.
    pub request_body: Value,
}

/// Substitute the placeholders the outer-agent template declares.
///
/// The placeholder names are documented in
/// `ah-lib/workflows/iterative-planning/README.md` and in the template
/// itself (see "Inputs" section). This is a raw `str::replace` pass —
/// no Tera/Handlebars dependency — matching the substitution style used
/// by `ah plan` for the milestone-planning template (see
/// `crates/ah-cli/src/plan.rs::run`).
fn substitute_placeholders(
    template: &str,
    goal: &str,
    output_path: &str,
    iterations: &str,
    repo_root: &str,
    related_specs: &[String],
) -> String {
    let related_specs_rendered = if related_specs.is_empty() {
        "(none)".to_string()
    } else {
        related_specs.join(", ")
    };
    template
        .replace("{{GOAL}}", goal)
        .replace("{{OUTPUT_PATH}}", output_path)
        .replace("{{ITERATIONS}}", iterations)
        .replace("{{REPO_ROOT}}", repo_root)
        .replace("{{MILESTONES_SPEC_PATH}}", MILESTONES_SPEC_PATH)
        .replace("{{RELATED_SPECS}}", &related_specs_rendered)
}

/// True if `line` is the `/plan` directive line.
fn is_plan_directive(line: &str) -> bool {
    let trimmed = line.trim_start();
    if !trimmed.starts_with("/plan") {
        return false;
    }
    // Disambiguate from a hypothetical `/plan-other` command: the
    // character after `/plan` must be end-of-line or whitespace.
    let rest = &trimmed[5..];
    rest.is_empty() || rest.starts_with(char::is_whitespace)
}

/// True if `line` is any `/<name>` workflow command line (used to
/// terminate the captured goal block).
fn is_workflow_command_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    if !trimmed.starts_with('/') {
        return false;
    }
    let after_slash = &trimmed[1..];
    // A line consisting only of `/` followed by nothing or whitespace is
    // not a workflow command; require at least one identifier character.
    matches!(
        after_slash.chars().next(),
        Some(c) if c.is_ascii_alphanumeric() || c == '_' || c == '-'
    )
}

/// Parse the `key=value` options that follow `/plan` on its directive
/// line. Whitespace-separated; values with embedded spaces are not
/// supported by this milestone's surface (no escaping; see IP-M4 spec).
fn parse_options(s: &str) -> Result<BTreeMap<String, String>, PlanResolverError> {
    let mut out = BTreeMap::new();
    if s.is_empty() {
        return Ok(out);
    }
    for token in s.split_whitespace() {
        let (k, v) = match token.split_once('=') {
            Some(kv) => kv,
            None => return Err(PlanResolverError::MalformedOption(token.to_string())),
        };
        if k.is_empty() {
            return Err(PlanResolverError::MalformedOption(token.to_string()));
        }
        out.insert(k.to_string(), v.to_string());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL_TEMPLATE: &str = "GOAL={{GOAL}}\n\
                                    OUTPUT_PATH={{OUTPUT_PATH}}\n\
                                    ITERATIONS={{ITERATIONS}}\n\
                                    REPO_ROOT={{REPO_ROOT}}\n\
                                    MILESTONES_SPEC_PATH={{MILESTONES_SPEC_PATH}}\n\
                                    RELATED_SPECS={{RELATED_SPECS}}";

    /// A task description with `/plan` followed by a goal paragraph and
    /// then another workflow command captures only the paragraph as the
    /// goal (the trailing `/other` line terminates the block).
    #[test]
    fn test_workflow_resolver_captures_plan_block() {
        let input = "/plan\n\
                     Add per-tenant Postgres sharding to the billing service.\n\
                     This includes the directory shard.\n\
                     /other\n\
                     Some other directive content.";
        let block = capture_plan_block(input).expect("captures block");
        assert_eq!(
            block.goal,
            "Add per-tenant Postgres sharding to the billing service.\n\
             This includes the directory shard."
        );
        assert!(block.options.is_empty());
    }

    /// `/plan iterations=3 output=specs/Public/X.milestones.org`
    /// produces an options map with both keys.
    #[test]
    fn test_workflow_resolver_parses_options() {
        let input = "/plan iterations=3 output=specs/Public/X.milestones.org\n\
                     Some goal text.";
        let block = capture_plan_block(input).expect("captures block");
        assert_eq!(block.options.get("iterations"), Some(&"3".to_string()));
        assert_eq!(
            block.options.get("output"),
            Some(&"specs/Public/X.milestones.org".to_string())
        );
        assert_eq!(block.options.len(), 2);
        assert_eq!(block.goal, "Some goal text.");
    }

    /// The resolved prompt contains the captured goal in place of
    /// `{{GOAL}}` and the options-derived values in their respective
    /// placeholders.
    #[test]
    fn test_workflow_resolver_substitutes_placeholders() {
        let input = "/plan iterations=auto output=specs/Public/X.milestones.org\n\
                     Add per-tenant Postgres sharding.";
        let block = capture_plan_block(input).expect("captures block");
        let resolved = resolve_plan(&block, MINIMAL_TEMPLATE, "/repo");
        assert!(
            resolved.prompt.contains("GOAL=Add per-tenant Postgres sharding."),
            "prompt missing substituted goal: {}",
            resolved.prompt
        );
        assert!(
            resolved.prompt.contains("OUTPUT_PATH=specs/Public/X.milestones.org"),
            "prompt missing output path: {}",
            resolved.prompt
        );
        assert!(
            resolved.prompt.contains("ITERATIONS=auto"),
            "prompt missing iterations value: {}",
            resolved.prompt
        );
        assert!(
            resolved.prompt.contains("REPO_ROOT=/repo"),
            "prompt missing repo root: {}",
            resolved.prompt
        );
        assert!(
            resolved
                .prompt
                .contains("MILESTONES_SPEC_PATH=ah-lib/specs/Milestones-Files.md"),
            "prompt missing milestones spec path: {}",
            resolved.prompt
        );
        assert_eq!(resolved.iterations, "auto");
        assert_eq!(
            resolved.output_path,
            PathBuf::from("specs/Public/X.milestones.org")
        );
    }

    /// The resulting REST request body has the substituted prompt and
    /// does NOT carry a `taskExecutor.mode` or `iterativePlanning`
    /// bundle. The agent itself orchestrates the planning workflow.
    #[test]
    fn test_workflow_resolver_emits_no_bundle() {
        let input = "/plan iterations=auto output=specs/Public/X.milestones.org\n\
                     A goal.";
        let block = capture_plan_block(input).expect("captures block");
        let resolved = resolve_plan(&block, MINIMAL_TEMPLATE, "/repo");

        let executor = resolved.request_body.get("taskExecutor").expect("taskExecutor present");

        assert!(
            executor.get("mode").is_none(),
            "taskExecutor.mode must not be set (the planning prompt is self-contained)"
        );
        assert!(
            executor.get("iterativePlanning").is_none(),
            "taskExecutor.iterativePlanning bundle must not be present"
        );

        let engine = executor.get("engine").and_then(|v| v.as_str());
        assert_eq!(engine, Some("agent-harbor"));

        // The `prompt` field carries the substituted outer-agent prompt.
        let prompt_field = resolved.request_body.get("prompt").and_then(|v| v.as_str()).unwrap();
        assert!(prompt_field.contains("GOAL=A goal."));
        assert!(prompt_field.contains("ITERATIONS=auto"));
    }

    /// No `/plan` directive in the input is reported as
    /// [`PlanResolverError::NoPlanDirective`].
    #[test]
    fn test_workflow_resolver_no_directive() {
        let input = "Just a task description.\nNo workflow directive.";
        let err = capture_plan_block(input).expect_err("no directive should error");
        assert_eq!(err, PlanResolverError::NoPlanDirective);
    }

    /// Goal block extends to end of input when no terminating workflow
    /// command follows.
    #[test]
    fn test_workflow_resolver_captures_until_eof() {
        let input = "/plan iterations=1\n\
                     Multi-line goal.\n\
                     With a second line.";
        let block = capture_plan_block(input).expect("captures block");
        assert_eq!(block.goal, "Multi-line goal.\nWith a second line.");
        assert_eq!(block.options.get("iterations"), Some(&"1".to_string()));
    }

    /// `/plan-other` is not confused with `/plan` (the directive line
    /// requires `/plan` followed by whitespace or end-of-line).
    #[test]
    fn test_workflow_resolver_distinguishes_similar_prefix() {
        let input = "/plan-other\nNot a plan goal.\n/plan\nReal goal.";
        let block = capture_plan_block(input).expect("captures block");
        assert_eq!(block.goal, "Real goal.");
    }

    /// Malformed options on the directive line (missing `=`) are
    /// reported with the offending token.
    #[test]
    fn test_workflow_resolver_malformed_option() {
        let input = "/plan iterations\nGoal text.";
        let err = capture_plan_block(input).expect_err("malformed option should error");
        match err {
            PlanResolverError::MalformedOption(tok) => assert_eq!(tok, "iterations"),
            other => panic!("expected MalformedOption, got {:?}", other),
        }
    }
}

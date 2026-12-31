// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manager Agent module for the AgentHarbor task handler.
//!
//! Builds an enriched startup prompt by combining:
//! - Strategy documentation and selection criteria
//! - Semantic search results from the workspace index
//! - Agent memory files from `.ah/memory/`
//! - The user's task prompt
//!
//! This replaces the TypeScript startup phase with a Rust-native prompt builder.

use super::sdk::{
    MEMORY_FILE_LIMIT_BYTES, MEMORY_RELATIVE_DIRECTORY, MEMORY_WORKSPACE_LIMIT_BYTES,
};
use crate::workspace_files::{Links, WorkspaceFiles};
use ah_semantic_index::{QueryOptions, RankedResult};
use std::path::Path;
use tracing::{debug, warn};

// =============================================================================
// Prompt Builder
// =============================================================================

/// Build the enriched manager/startup prompt.
///
/// Combines strategy documentation, repository context, semantic search results,
/// agent memory, and the user's task into a single prompt string.
pub fn build_manager_prompt(
    workspace_path: &str,
    task_prompt: &str,
    semantic_results: &[RankedResult],
    memory_files: &[(String, String)], // (filename, content)
) -> String {
    let mut sections = Vec::new();

    // --- Static section: strategy documentation ---
    sections.push(STRATEGY_DOCUMENTATION.to_string());

    // --- Repository context ---
    sections.push(format!(
        "\
# Repository Context

Workspace path: {workspace_path}
"
    ));

    // --- Relevant specifications (from semantic search) ---
    if !semantic_results.is_empty() {
        let mut spec_section = String::from(
            "# Relevant Specifications\n\n\
The following documents were found via semantic search and may be relevant to this task:\n\n",
        );

        for (i, result) in semantic_results.iter().enumerate() {
            spec_section.push_str(&format!(
                "## Result {} — {} (score: {:.2})\n\
                 Source: {}\n\n\
                 {}\n\n",
                i + 1,
                result.document.title,
                result.score,
                result.document.source_path,
                result.snippet,
            ));
        }

        sections.push(spec_section);
    }

    // --- Agent memory ---
    if !memory_files.is_empty() {
        let mut memory_section =
            String::from("# Agent Memory\n\nContents of `.ah/memory/` files:\n\n");

        for (filename, content) in memory_files {
            memory_section.push_str(&format!("## {filename}\n\n{content}\n\n"));
        }

        sections.push(memory_section);
    }

    // --- Task-specific section ---
    sections.push(format!(
        "\
# Task

{task_prompt}

# Instructions

1. Analyze the task against the strategy selection criteria above.
2. Consider the repository context, relevant specifications, and agent memory.
3. Select the most appropriate strategy.
4. Give your decision as the JSON object described above.
5. Provide clear reasoning for your choice.

Begin your analysis now.
"
    ));

    sections.join("\n")
}

// =============================================================================
// Memory Files
// =============================================================================

/// Load agent memory files from `{workspace}/.ah/memory/*.md`.
///
/// Returns a vec of (filename, content) pairs, sorted by name: the regular
/// files that no link leads to. One that is not UTF-8, cannot be read or is
/// over the limit of a memory file is left out with a line in the log, and so
/// is what would exceed the limit of the memory folder. Returns an empty vec if
/// the directory does not exist. It reads files: call it on the blocking pool.
pub fn load_memory_files(workspace_path: &Path) -> Vec<(String, String)> {
    let folder = Path::new(MEMORY_RELATIVE_DIRECTORY);
    let listed = WorkspaceFiles::open(workspace_path)
        .and_then(|workspace| Ok((workspace.list(folder)?, workspace)));
    let (mut names, workspace) = match listed {
        Ok(listed) => listed,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            debug!(workspace = %workspace_path.display(), "no .ah/memory directory found");
            return Vec::new();
        }
        Err(error) => {
            warn!(workspace = %workspace_path.display(), %error, "failed to read .ah/memory");
            return Vec::new();
        }
    };
    names.sort();

    let mut files: Vec<(String, String)> = Vec::new();
    let mut total = 0;
    for (name, _) in names {
        let path = folder.join(&name);
        if path.extension().is_none_or(|extension| extension != "md") {
            continue;
        }
        let content = workspace
            .read(&path, MEMORY_FILE_LIMIT_BYTES, Links::Refused, |_| true)
            .and_then(|bytes| String::from_utf8(bytes).map_err(std::io::Error::other));
        match content {
            Ok(content) if total + content.len() as u64 > MEMORY_WORKSPACE_LIMIT_BYTES => {
                warn!(file = %path.display(), "memory files over the folder's limit are left out");
                break;
            }
            Ok(content) => {
                debug!(file = %path.display(), "loaded memory file");
                total += content.len() as u64;
                files.push((name.to_string_lossy().into_owned(), content));
            }
            Err(error) => warn!(file = %path.display(), %error, "failed to read memory file"),
        }
    }

    files
}

// =============================================================================
// Semantic Index Query
// =============================================================================

/// Query the workspace's semantic index for documents relevant to the task.
///
/// Opens `.ah/semantic-index.db` if it exists and runs a hybrid search with
/// `embedding`, the daemon's configured provider (`None` ranks by keywords).
/// Returns an empty vec if no index exists or on any error.
pub async fn query_semantic_index(
    workspace_path: &str,
    task_prompt: &str,
    limit: usize,
    embedding: Option<ah_semantic_index::EmbeddingSettings>,
) -> Vec<RankedResult> {
    let workspace = Path::new(workspace_path);
    match ah_semantic_index::workspace_index(workspace).exists() {
        Ok(true) => {}
        Ok(false) => {
            debug!(%workspace_path, "no semantic index found");
            return Vec::new();
        }
        Err(error) => {
            warn!(%error, "semantic search failed");
            return Vec::new();
        }
    }

    let options = QueryOptions {
        limit: Some(limit),
        ..Default::default()
    };

    // The index lives in a workspace an agent can write: in the daemon the
    // read runs in the foreign-database helper (`query_index`, SDS3).
    match ah_semantic_index::query_index(ah_semantic_index::IndexQueryRequest {
        workspace: workspace.to_path_buf(),
        query: Some(task_prompt.to_owned()),
        options,
        embedding,
    })
    .await
    {
        Ok(answer) => {
            // The Manager's context is assembled without a person watching,
            // so a fallback to keywords is logged where an operator looks.
            if let Some(reason) = &answer.keyword_only {
                warn!(%reason, "semantic search for the manager prompt");
            }
            debug!(
                hits = answer.results.len(),
                query = %task_prompt.chars().take(80).collect::<String>(),
                "semantic search completed for manager prompt"
            );
            answer.results
        }
        Err(e) => {
            warn!(error = %e, "semantic search failed");
            Vec::new()
        }
    }
}

// =============================================================================
// Strategy Documentation (embedded in prompts)
// =============================================================================

const STRATEGY_DOCUMENTATION: &str = "\
# Execution Strategies

You are the Start-Up Agent for Agent Harbor's long-horizon task execution system.
Your role is to analyze incoming tasks and select the optimal execution strategy.

Select ONE of the following strategies based on your analysis:

## 1. ONE_OFF
**Simple, well-defined tasks completable in a single session.**
- Single file or small, localized change
- Clear, unambiguous requirements
- No planning document needed
- Estimated completion: < 1 hour

Select when: scope is narrow, requirements are unambiguous, no architectural decisions needed, change is isolated to 1-3 files.

## 2. PLANNING
**Complex tasks requiring structured development with milestones.**
- Creates a status.org file with milestones, deliverables, verification criteria
- Full loop execution (implementation -> coordinator -> reviews -> supervisor)
- Estimated completion: hours to days

Select when: task spans multiple files/systems, multiple milestones identifiable, requires coordination between components, verification criteria are testable.

## 3. RESEARCH
**Tasks requiring domain research before planning.**
- Conducts web search first, synthesizes findings
- Transitions to PLANNING with research context
- Estimated completion: hours to days (includes research time)

Select when: task involves unfamiliar technologies, implementation approach is uncertain, best practices need discovery, external documentation must be consulted.

## 4. CUSTOM
**Tasks that benefit from specialized iteration patterns.**
- Custom loop logic (bug hunt, security audit, spec validation, performance tuning, code migration)
- May have different stopping conditions
- Supports bounded (max iterations) or unbounded loops

Select when: task is exploratory, has natural iteration patterns, standard planning milestones don't fit, requires systematic codebase coverage.

## 5. SPEC_WRITING
**New products or complex features requiring specification before implementation.**
- Chains the from-scratch pipeline through its gates: `ah research discover` ->
  `ah research refine` (to the completeness gate) -> `ah spec new` ->
  `ah spec refine` (to the convergence gate) -> `ah plan`
- Each gate is the phase transition; `ah plan` refuses to enter planning until
  the feature catalog has passed completeness and the specs have passed
  convergence (`/quickspec` skips refinement, `/deepspec` refines to the gate)
- Automated specification writing (PRD, Architecture, etc.)
- Performs market research and technical research
- Upon completion (both gates passed) transitions to PLANNING
- Estimated completion: days to weeks

Select when: task describes a new product/major system, no existing spec covers the functionality, significant architectural decisions needed.

## Strategy Selection Matrix

| Criterion          | ONE_OFF        | PLANNING       | RESEARCH       | CUSTOM         | SPEC_WRITING    |
|--------------------|----------------|----------------|----------------|----------------|-----------------|
| Task scope         | Single feature | Multi-feature  | Unknown domain | Exploratory    | New product     |
| Estimated time     | < 1 hour       | Hours to days  | Research + impl| Variable       | Days to weeks   |
| Clear requirements | Yes            | Yes            | No             | Partially      | No (to define)  |
| Existing specs     | N/A            | Cover the task | Partial        | Partial        | No coverage     |
| Output             | Code changes   | Code + status  | Research + code| Variable       | Spec + code     |

# Manager SDK Tool Surface

When this manager session is launched by REST it receives only `AH_SDK_TOKEN`
and `AH_SDK_BASE_URL` for Agent Harbor API access. Use the
TaskOrchestrationSDK surface only:

- discover SDK capabilities
- spawn task-scoped sub-sessions
- subscribe to session events
- read task/session/milestone state
- read/write loop-state with ETag conflict handling
- append milestone entries
- read/write/append/search manager memory
- use context-files and feedback APIs already scoped to this task
- send outbound notifications with `channels.notify`

Do not create tasks or change infrastructure knobs such as agents, runtimes,
sandbox, fleet, executor hosts, user preferences, channel registrations, admin
state, credentials, or billing. Those choices were made before manager launch
and are intentionally unavailable through the SDK.

# Output Format

You MUST end your answer with a JSON object that holds your analysis.

```json
{
  \"strategy\": \"ONE_OFF | PLANNING | RESEARCH | CUSTOM | SPEC_WRITING\",
  \"reasoning\": \"Detailed explanation of why this strategy was selected\",
  \"planningHints\": {
    \"suggestedMilestones\": [\"M1: description\", \"M2: ...\"],
    \"estimatedComplexity\": \"low | medium | high\"
  },
  \"researchQuestions\": [\"question1\", \"question2\"]
}
```

Field requirements by strategy:
- **ONE_OFF**: Only `strategy` and `reasoning` required.
- **PLANNING**: Include `planningHints` with suggested milestones (3-7 items) and complexity.
- **RESEARCH**: Include `researchQuestions` (2-5 specific questions).
- **CUSTOM**: Include `strategy`, `reasoning`, and describe the iteration pattern.
- **SPEC_WRITING**: Include `strategy`, `reasoning`, and scope assessment.

Critical: Always give the JSON object. The `reasoning` field must explain your analysis.
";

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// Only regular memory files of the workspace come into the prompt.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn memory_files_for_the_prompt_come_from_the_workspace() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().expect("folder");
        let names = |workspace: &Path| {
            let files = load_memory_files(workspace);
            files.into_iter().map(|(name, _)| name).collect::<Vec<_>>()
        };
        let workspace = temp.path().join("workspace");
        assert!(names(&workspace).is_empty(), "no workspace");
        let memory = workspace.join(".ah/memory");
        std::fs::create_dir_all(memory.join("folder.md")).expect("folder");
        std::fs::write(memory.join("b.md"), "note b").expect("file");
        std::fs::write(memory.join("a.md"), "note a").expect("file");
        std::fs::write(memory.join("a.txt"), "no memory file").expect("file");
        std::fs::write(memory.join("bytes.md"), [0xff]).expect("file");
        let limit = MEMORY_FILE_LIMIT_BYTES as usize;
        std::fs::write(memory.join("full.md"), vec![b'x'; limit]).expect("file");
        std::fs::write(memory.join("larger.md"), vec![b'x'; limit + 1]).expect("file");
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(outside.join("memory")).expect("folder");
        std::fs::write(outside.join("memory/kept.md"), "outside").expect("file");
        symlink(outside.join("memory/kept.md"), memory.join("linked.md")).expect("link");
        symlink("a.md", memory.join("inside.md")).expect("link");
        let made = std::process::Command::new("mkfifo").arg(memory.join("pipe.md")).status();
        assert!(made.expect("mkfifo").success());
        assert_eq!(names(&workspace), ["a.md", "b.md", "full.md"]);
        assert_eq!(load_memory_files(&workspace)[0].1, "note a");

        for (index, link) in [".ah", ".ah/memory"].into_iter().enumerate() {
            let workspace = temp.path().join(format!("linked-{index}"));
            let place = workspace.join(link);
            std::fs::create_dir_all(place.parent().expect("folder")).expect("folder");
            let target = if index == 0 {
                outside.clone()
            } else {
                outside.join("memory")
            };
            symlink(target, &place).expect("link");
            assert!(place.join("kept.md").exists() || place.join("memory/kept.md").exists());
            assert!(names(&workspace).is_empty(), "{link} is a link");
        }
    }

    /// Together the memory files stay within the folder's limit.
    #[test]
    #[serial_test::parallel(env)]
    fn memory_files_for_the_prompt_have_a_limit_together() {
        let workspace = tempfile::tempdir().expect("folder");
        let memory = workspace.path().join(".ah/memory");
        std::fs::create_dir_all(&memory).expect("folder");
        let full = MEMORY_WORKSPACE_LIMIT_BYTES / MEMORY_FILE_LIMIT_BYTES;
        for number in 0..=full {
            let file = std::fs::File::create(memory.join(format!("{number:03}.md")));
            file.and_then(|file| file.set_len(MEMORY_FILE_LIMIT_BYTES)).expect("file");
        }
        assert_eq!(load_memory_files(workspace.path()).len() as u64, full);
    }
}

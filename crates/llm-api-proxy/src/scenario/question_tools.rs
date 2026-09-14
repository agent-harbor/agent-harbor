// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tracked third-party *question tools* (Agent-Request-Fixtures M2).
//!
//! Several Agent Harbor features — most importantly the Manager Agent replying
//! to an agent's question and the human Input-Required flow — depend on a
//! third-party agent **asking the user a question**. The agent-agnostic
//! [`agentQuestion`](../../../../specs/Public/Agent-Question-Automation.md) event
//! is translated to each supported agent's *concrete* question mechanism, and
//! that translation table is only honest if we watch the underlying tool
//! schemas for drift.
//!
//! This module names, per agent, the **question tool** whose schema the
//! [Agent-Request-Fixtures](../../../../specs/Public/Agent-Request-Fixtures.md)
//! corpus tracks, and provides the extraction used by the schema-change check:
//! pull just that tool's canonicalized definition out of a fixture's tool set so
//! a change to it surfaces as a fixture diff and prompts a revisit of the
//! Agent-Question-Automation translation/capability table.
//!
//! Only the LLM/network boundary is mocked elsewhere; this module is a pure
//! function over the committed tool-definition fixtures produced by
//! [`canonical_tool_definitions`](super::canonical_tool_definitions).

use serde_json::Value as JsonValue;

use crate::scenario::tool_profiles::DeclaredTools;

/// A supported agent's tracked question tool.
///
/// `agent` is the fixture directory key under the canonical `agent-requests/`
/// root (see [`agent_requests_base_dir`](super::agent_requests_base_dir)); the
/// same agent software may be recorded under more than one key (for example the
/// TUI build `claude-code` and the raw-model capture `claude`), so the mapping
/// keys on the fixture directory that actually carries the tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuestionTool {
    /// Fixture directory key (`agent-requests/<agent>/<version>/tools.json`).
    pub agent: &'static str,
    /// Human-facing agent/product label (for diagnostics and reports).
    pub label: &'static str,
    /// The exact tool name the agent declares for its structured question
    /// mechanism, as it appears in the captured tool definitions.
    pub tool_name: &'static str,
}

/// The canonical `{agent → question-tool name}` mapping.
///
/// Grounded in the survey in
/// [`Agent-Question-Automation.md`](../../../../specs/Public/Agent-Question-Automation.md):
///
/// - Claude Code — `AskUserQuestion`
/// - OpenAI Codex — `request_user_input`
/// - Gemini CLI — `ask_user`
/// - Cline — `ask_followup_question`
///
/// Continue, OpenCode(Go), and Aider have **no structured question tool** and are
/// deliberately absent (their question flows are policy gates / plain assistant
/// text / TUI-only), so there is nothing to track here for them.
///
/// An agent listed here does not require a fixture to *exist* yet (Cline is not
/// in the corpus); [`present_question_tools`] reports which of
/// these are actually captured, so absence is explicit rather than silent.
pub const TRACKED_QUESTION_TOOLS: &[QuestionTool] = &[
    QuestionTool {
        agent: "claude-code",
        label: "Claude Code",
        tool_name: "AskUserQuestion",
    },
    QuestionTool {
        agent: "codex",
        label: "OpenAI Codex",
        tool_name: "request_user_input",
    },
    QuestionTool {
        agent: "gemini-cli",
        label: "Gemini CLI",
        tool_name: "ask_user",
    },
    QuestionTool {
        agent: "cline",
        label: "Cline",
        tool_name: "ask_followup_question",
    },
];

/// Look up the tracked question tool for a fixture-directory agent key, if any.
pub fn question_tool_for_agent(agent: &str) -> Option<&'static QuestionTool> {
    TRACKED_QUESTION_TOOLS.iter().find(|q| q.agent == agent)
}

/// Extract the definition of `tool_name` from a fixture's canonicalized tool
/// definitions (the JSON array stored in `tools.json`, i.e. the output of
/// [`canonical_tool_definitions`](super::canonical_tool_definitions)).
///
/// Handles supported tool-array shapes via [`DeclaredTools::tool_entry_name`],
/// so it works whether the fixture used the Anthropic/Responses `name` shape or
/// the chat-completions/Gemini `function.name` shape. Structured
/// `type: "namespace"` entries are expanded through their `tools` arrays,
/// including nested namespaces, just as [`DeclaredTools`] expands them.
///
/// Traversal is deliberately structural: descriptions, schemas, examples, and
/// other object fields are never searched. A namespace whose `tools` field is
/// missing or is not an array invalidates the extraction, as do multiple
/// callable entries with the exact requested name. Both cases return `None`
/// rather than selecting a possibly false or ambiguous match.
///
/// Returns the unique tool entry as it appears in the fixture (already
/// canonicalized) — the value whose change *is* the schema change we want to
/// surface. `None` when the tool is absent or the declaration is malformed or
/// ambiguous.
pub fn extract_question_tool<'a>(
    tool_definitions: &'a JsonValue,
    tool_name: &str,
) -> Option<&'a JsonValue> {
    let mut pending: Vec<&JsonValue> = tool_definitions.as_array()?.iter().collect();
    let mut matched = None;

    while let Some(entry) = pending.pop() {
        if entry.get("type").and_then(JsonValue::as_str) == Some("namespace") {
            let children = entry.get("tools")?.as_array()?;
            pending.extend(children);
            continue;
        }

        if DeclaredTools::tool_entry_name(entry) == Some(tool_name)
            && matched.replace(entry).is_some()
        {
            return None;
        }
    }

    matched
}

/// Extract the JSON schema payload from a tracked question-tool entry.
///
/// Covers the schema locations used by the captured agent request fixtures:
/// Anthropic/Responses-style `input_schema`, top-level `parameters`, and
/// OpenAI/Gemini function tools under `function.parameters`.
pub fn extract_question_tool_schema(tool: &JsonValue) -> Option<&JsonValue> {
    tool.get("input_schema")
        .or_else(|| tool.get("parameters"))
        .or_else(|| tool.get("function").and_then(|f| f.get("parameters")))
}

/// Whether a fixture's tool definitions contain exactly one unambiguous
/// declaration of the given tracked question tool.
///
/// This preserves [`extract_question_tool`]'s fail-closed behavior for malformed
/// namespaces and duplicate exact names, so presence checks cannot disagree
/// with callers that subsequently extract the definition.
pub fn fixture_declares_question_tool(tool_definitions: &JsonValue, tool_name: &str) -> bool {
    extract_question_tool(tool_definitions, tool_name).is_some()
}

/// The tracked question tools that are actually present in `base_dir`, together
/// with the fixture path (`{agent}/{version}/tools.json`) each was found in.
///
/// Walks every version directory for each tracked agent and reports the first
/// fixture that declares the agent's question tool. This is how the M2 check
/// distinguishes "tracked and captured" from "tracked but not yet in the corpus"
/// (currently Cline) — absence is surfaced, not swallowed.
pub fn present_question_tools(base_dir: &std::path::Path) -> Vec<QuestionToolPresence> {
    TRACKED_QUESTION_TOOLS
        .iter()
        .map(|tracked| {
            let fixture_path = find_fixture_with_tool(base_dir, tracked.agent, tracked.tool_name);
            QuestionToolPresence {
                tool: *tracked,
                fixture_path,
            }
        })
        .collect()
}

/// The presence (or absence) of one tracked question tool in a fixture root.
#[derive(Debug, Clone)]
pub struct QuestionToolPresence {
    /// The tracked question tool this record is about.
    pub tool: QuestionTool,
    /// The fixture that declares the tool, if any was found.
    pub fixture_path: Option<std::path::PathBuf>,
}

impl QuestionToolPresence {
    /// Whether the tracked question tool was found in the corpus.
    pub fn is_present(&self) -> bool {
        self.fixture_path.is_some()
    }
}

/// Find the first `tools.json` under `<base_dir>/<agent>/*/` whose tool
/// definitions declare `tool_name`.
fn find_fixture_with_tool(
    base_dir: &std::path::Path,
    agent: &str,
    tool_name: &str,
) -> Option<std::path::PathBuf> {
    let agent_dir = base_dir.join(agent);
    let mut versions: Vec<std::path::PathBuf> = std::fs::read_dir(&agent_dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    // Deterministic order so the reported fixture is stable across runs.
    versions.sort();

    for version_dir in versions {
        let fixture = version_dir.join(super::AGENT_REQUEST_FIXTURE_FILE);
        let Ok(contents) = std::fs::read_to_string(&fixture) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<JsonValue>(&contents) else {
            continue;
        };
        if fixture_declares_question_tool(&value, tool_name) {
            return Some(fixture);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write as _;

    struct TestLog {
        path: std::path::PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .and_then(std::path::Path::parent)
                .expect("workspace root");
            let directory = workspace.join("target/test-logs/llm-api-proxy/question-tools");
            std::fs::create_dir_all(&directory).expect("create question-tool test log directory");
            let path = directory.join(format!(
                "{test_name}-{}-{}.log",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            let file = std::fs::File::create(&path).expect("create question-tool test log");
            Self { path, file }
        }

        fn record(&mut self, case: &str, definitions: &JsonValue, extracted: Option<&JsonValue>) {
            writeln!(
                self.file,
                "case={case}\ndefinitions={definitions:#}\nextracted={extracted:#?}\n"
            )
            .expect("write question-tool test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.path).map(|entry| entry.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    #[test]
    fn mapping_is_the_canonical_agent_question_set() {
        // The mapping matches the Agent-Question-Automation survey exactly.
        assert_eq!(
            question_tool_for_agent("claude-code").map(|q| q.tool_name),
            Some("AskUserQuestion")
        );
        assert_eq!(
            question_tool_for_agent("codex").map(|q| q.tool_name),
            Some("request_user_input")
        );
        assert_eq!(
            question_tool_for_agent("gemini-cli").map(|q| q.tool_name),
            Some("ask_user")
        );
        assert_eq!(
            question_tool_for_agent("cline").map(|q| q.tool_name),
            Some("ask_followup_question")
        );
        // Agents with no structured question tool are intentionally absent.
        assert!(question_tool_for_agent("opencode").is_none());
        assert!(question_tool_for_agent("aider").is_none());
        assert!(question_tool_for_agent("continue").is_none());
    }

    #[test]
    fn question_tool_extraction_preserves_top_level_and_nested_namespace_shapes() {
        let mut log = TestLog::new(
            "question_tool_extraction_preserves_top_level_and_nested_namespace_shapes",
        );

        // Anthropic/Responses shape.
        let anthropic = json!([
            {"name": "Bash", "description": "shell"},
            {"name": "AskUserQuestion", "input_schema": {"type": "object"}},
        ]);
        let extracted = extract_question_tool(&anthropic, "AskUserQuestion");
        log.record("top-level Anthropic/Responses", &anthropic, extracted);
        assert!(fixture_declares_question_tool(
            &anthropic,
            "AskUserQuestion"
        ));
        assert_eq!(
            extracted.and_then(extract_question_tool_schema),
            Some(&json!({"type": "object"}))
        );

        // Chat-completions `function.name` shape.
        let chat = json!([
            {"type": "function", "function": {"name": "request_user_input", "parameters": {"type": "object"}}},
        ]);
        let extracted = extract_question_tool(&chat, "request_user_input");
        log.record("top-level function.name", &chat, extracted);
        assert!(fixture_declares_question_tool(&chat, "request_user_input"));
        assert_eq!(
            extracted.and_then(extract_question_tool_schema),
            Some(&json!({"type": "object"}))
        );
        assert!(!fixture_declares_question_tool(&chat, "AskUserQuestion"));

        // `DeclaredTools` permits namespace entries to contain further
        // namespace entries, so fixture extraction must flatten the same shape.
        let nested = json!([{
            "type": "namespace",
            "name": "functions",
            "tools": [{
                "type": "namespace",
                "name": "interaction",
                "tools": [{
                    "type": "function",
                    "name": "request_user_input",
                    "parameters": {"type": "object", "properties": {}}
                }]
            }]
        }]);
        let extracted = extract_question_tool(&nested, "request_user_input");
        log.record("nested structured namespaces", &nested, extracted);
        assert_eq!(
            extracted.and_then(extract_question_tool_schema),
            Some(&json!({"type": "object", "properties": {}}))
        );
    }

    #[test]
    fn question_tool_extraction_reads_codex_0_153_4_functions_namespace() {
        let mut log =
            TestLog::new("question_tool_extraction_reads_codex_0_153_4_functions_namespace");
        let definitions: JsonValue = serde_json::from_str(include_str!(
            "../../../../agent-requests/codex/0.153.4/tools.json"
        ))
        .expect("Codex 0.153.4 tools fixture must be valid JSON");

        let extracted = extract_question_tool(&definitions, "request_user_input");
        log.record("committed Codex 0.153.4 fixture", &definitions, extracted);
        let tool = extracted
            .expect("request_user_input must be extracted from the Codex functions namespace");
        assert_eq!(
            tool.get("type").and_then(JsonValue::as_str),
            Some("function")
        );
        assert_eq!(
            tool.get("name").and_then(JsonValue::as_str),
            Some("request_user_input")
        );
        assert_eq!(
            extract_question_tool_schema(tool)
                .and_then(|schema| schema.get("properties"))
                .and_then(|properties| properties.get("questions"))
                .and_then(|questions| questions.get("type"))
                .and_then(JsonValue::as_str),
            Some("array")
        );
        assert_eq!(
            extract_question_tool(&definitions, "request_user_input_async")
                .and_then(|tool| tool.get("name"))
                .and_then(JsonValue::as_str),
            Some("request_user_input_async"),
            "exact matching must keep the synchronous and asynchronous tools distinct"
        );
    }

    #[test]
    fn question_tool_extraction_rejects_non_declaration_decoys() {
        let mut log = TestLog::new("question_tool_extraction_rejects_non_declaration_decoys");
        let decoys = json!([
            {
                "name": "safe_tool",
                "description": "Call request_user_input when clarification is needed",
                "input_schema": {
                    "title": "request_user_input",
                    "properties": {
                        "example": {
                            "default": {"name": "request_user_input"}
                        }
                    },
                    "examples": [{"name": "request_user_input"}]
                }
            },
            {
                "type": "metadata",
                "payload": {"name": "request_user_input"},
                "tools": [{"name": "request_user_input"}]
            },
            {
                "type": "namespace",
                "name": "functions",
                "description": "request_user_input",
                "tools": [{
                    "type": "function",
                    "name": "another_safe_tool",
                    "parameters": {
                        "properties": {
                            "request_user_input": {"type": "string"}
                        }
                    }
                }]
            }
        ]);

        let extracted = extract_question_tool(&decoys, "request_user_input");
        log.record(
            "description/schema/arbitrary-object decoys",
            &decoys,
            extracted,
        );
        assert!(
            extracted.is_none(),
            "only callable entries and structured namespace tools may match"
        );
    }

    #[test]
    fn question_tool_extraction_rejects_malformed_namespaces_and_duplicates() {
        let mut log =
            TestLog::new("question_tool_extraction_rejects_malformed_namespaces_and_duplicates");
        let malformed_namespaces = [
            json!([{"type": "namespace", "name": "request_user_input"}]),
            json!([{
                "type": "namespace",
                "name": "functions",
                "tools": {"name": "request_user_input"}
            }]),
            json!([{
                "type": "namespace",
                "name": "functions",
                "tools": "request_user_input"
            }]),
            json!([
                {"name": "request_user_input", "parameters": {"type": "object"}},
                {"type": "namespace", "name": "broken", "tools": null}
            ]),
        ];
        for (index, definitions) in malformed_namespaces.iter().enumerate() {
            let extracted = extract_question_tool(definitions, "request_user_input");
            log.record(
                &format!("malformed namespace {index}"),
                definitions,
                extracted,
            );
            assert!(
                extracted.is_none(),
                "malformed namespace {index} must invalidate extraction"
            );
            assert!(
                !fixture_declares_question_tool(definitions, "request_user_input"),
                "presence checks must fail closed for malformed namespace {index}"
            );
        }

        let duplicate = json!([
            {
                "type": "function",
                "name": "request_user_input",
                "parameters": {"type": "object"}
            },
            {
                "type": "namespace",
                "name": "functions",
                "tools": [{
                    "type": "function",
                    "function": {
                        "name": "request_user_input",
                        "parameters": {"type": "object"}
                    }
                }]
            }
        ]);
        let extracted = extract_question_tool(&duplicate, "request_user_input");
        log.record("duplicate exact name across shapes", &duplicate, extracted);
        assert!(
            extracted.is_none(),
            "duplicate exact tool declarations are ambiguous"
        );
        assert!(
            !fixture_declares_question_tool(&duplicate, "request_user_input"),
            "presence checks must not disagree with fail-closed extraction"
        );
    }
}

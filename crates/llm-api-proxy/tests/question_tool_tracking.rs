// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent-Request-Fixtures M2 verification: track third-party question tools.
//!
//! These fixtures record each supported agent's structured *question tool*
//! (Claude `AskUserQuestion`, Codex `request_user_input`, Gemini `ask_user`,
//! Cline `ask_followup_question`). This test proves two things:
//!
//! 1. Each supported agent's question-tool schema is *captured as a fixture* —
//!    the tool is found in that agent's committed `tools.json` — for every agent
//!    whose question tool is present in the corpus, and absence (Cline, not yet
//!    recorded) is surfaced explicitly rather than silently passing.
//! 2. A *schema change* to a tracked question tool surfaces as a fixture diff
//!    (via the ARF-M0 canonicalization + capture path), while a *volatile*
//!    non-schema change (system prompt, sampling params, key/tool ordering,
//!    `cache_control`) does NOT — so only material schema changes flag and
//!    prompt a revisit of the Agent-Question-Automation translation table.
//!
//! Only the LLM/network boundary is mocked (there is none here — the check is a
//! pure function over the committed fixtures + temp copies driven through the
//! real capture path).

use std::path::{Path, PathBuf};

use llm_api_proxy::scenario::question_tools::{
    TRACKED_QUESTION_TOOLS, extract_question_tool, extract_question_tool_schema,
    present_question_tools, question_tool_for_agent,
};
use llm_api_proxy::scenario::{
    AGENT_REQUEST_FIXTURE_FILE, canonical_tool_definitions, capture_agent_request,
    write_tool_definitions_fixture,
};
use serde_json::{Value as JsonValue, json};
use tempfile::TempDir;

/// Repository root (the crate lives at `<root>/crates/llm-api-proxy`).
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("crate is nested under <root>/crates/llm-api-proxy")
        .to_path_buf()
}

/// The committed canonical fixture root.
fn committed_fixtures_root() -> PathBuf {
    repo_root().join("agent-requests")
}

/// Read a committed fixture's canonicalized tool definitions.
fn read_fixture(path: &Path) -> JsonValue {
    let contents = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("failed to read fixture {}: {e}", path.display()));
    serde_json::from_str(&contents)
        .unwrap_or_else(|e| panic!("fixture {} is not valid JSON: {e}", path.display()))
}

/// Wrap canonicalized tool definitions back into a minimal request envelope so
/// they can be fed through the real capture path (`capture_agent_request` /
/// `write_tool_definitions_fixture`), which reads the `tools` array. The
/// envelope fields are exactly the volatile bits the capture path must ignore.
fn request_with_tools(tools: &JsonValue) -> JsonValue {
    json!({
        "model": "test-model",
        "system": "You are a helpful assistant. Today is 2026-07-02.",
        "messages": [{"role": "user", "content": "hi"}],
        "temperature": 0.7,
        "tools": tools,
    })
}

#[test]
fn test_question_tool_schema_tracked_per_agent() {
    // ------------------------------------------------------------------
    // Part 1: each supported agent's question-tool schema is captured as a
    // fixture (and absence is explicit).
    // ------------------------------------------------------------------
    let root = committed_fixtures_root();
    assert!(
        root.join("README.md").exists(),
        "must run against the committed canonical fixture root"
    );

    let presence = present_question_tools(&root);
    assert_eq!(
        presence.len(),
        TRACKED_QUESTION_TOOLS.len(),
        "every tracked question tool must be reported on"
    );

    // Agents whose question tool IS captured in the corpus today. For each, the
    // tool must be found in a real committed fixture and its schema extractable.
    let expected_present = ["claude-code", "codex", "gemini-cli"];
    // Agents that are tracked in the mapping but not yet recorded in the corpus.
    // Their absence must be surfaced (not silently treated as "no tool").
    let expected_absent = ["cline"];

    for record in &presence {
        let agent = record.tool.agent;
        if expected_present.contains(&agent) {
            let fixture_path = record.fixture_path.as_ref().unwrap_or_else(|| {
                panic!(
                    "{} question tool `{}` must be captured in a committed fixture",
                    record.tool.label, record.tool.tool_name
                )
            });
            let tools = read_fixture(fixture_path);
            let tool = extract_question_tool(&tools, record.tool.tool_name).unwrap_or_else(|| {
                panic!(
                    "fixture {} must declare the tracked question tool `{}`",
                    fixture_path.display(),
                    record.tool.tool_name
                )
            });
            // The captured tool must carry a real schema, not just a name — that
            // schema is what the change-detection watches.
            assert!(
                extract_question_tool_schema(tool).is_some(),
                "{} question tool `{}` must carry a schema in {}",
                record.tool.label,
                record.tool.tool_name,
                fixture_path.display()
            );
        } else if expected_absent.contains(&agent) {
            assert!(
                !record.is_present(),
                "{} is documented as not-yet-captured; if it now has a fixture, \
                 update expectations and revisit the Agent-Question-Automation table",
                record.tool.label
            );
        } else {
            panic!(
                "unexpected tracked agent `{}` — classify it as present or absent",
                agent
            );
        }
    }

    // Sanity: the mapping is keyed as documented.
    assert_eq!(
        question_tool_for_agent("claude-code").map(|q| q.tool_name),
        Some("AskUserQuestion")
    );

    // ------------------------------------------------------------------
    // Part 2: a schema change surfaces as a fixture diff; a volatile change
    // does not. Drive through the REAL capture path against a temp copy of a
    // committed fixture, so the material-change detection (ARF-M0) is exercised
    // end-to-end for a question tool.
    // ------------------------------------------------------------------
    // Use Claude's AskUserQuestion fixture as the representative tracked tool.
    let claude = question_tool_for_agent("claude-code").expect("claude-code is tracked");
    let claude_presence = presence
        .iter()
        .find(|p| p.tool.agent == "claude-code")
        .and_then(|p| p.fixture_path.clone())
        .expect("claude-code question fixture must exist");
    let committed_tools = read_fixture(&claude_presence);
    assert!(
        extract_question_tool(&committed_tools, claude.tool_name).is_some(),
        "baseline fixture must declare {}",
        claude.tool_name
    );

    let scratch = TempDir::new().unwrap();
    let base = scratch.path();
    let agent = "claude-code";
    let version = "m2-fixture";
    let fixture = base.join(agent).join(version).join(AGENT_REQUEST_FIXTURE_FILE);

    // Seed the scratch fixture from the committed canonicalized tools.
    let seed_request = request_with_tools(&committed_tools);
    let wrote = capture_agent_request(base, agent, version, &seed_request).unwrap();
    assert!(wrote, "first capture must record the fixture");
    let baseline_bytes = std::fs::read(&fixture).unwrap();

    // (a) A VOLATILE change — different system prompt, sampling params, tool
    // ordering, and a fresh `cache_control` marker on the question tool — must
    // NOT rewrite the fixture.
    let mut volatile_tools = committed_tools.clone();
    if let Some(arr) = volatile_tools.as_array_mut() {
        // Reverse ordering (a volatile array-order churn the canonicalizer sorts
        // back), and stamp a cache_control marker on the question tool.
        arr.reverse();
        for tool in arr.iter_mut() {
            if extract_question_tool(&JsonValue::Array(vec![tool.clone()]), claude.tool_name)
                .is_some()
            {
                tool["cache_control"] = json!({"type": "ephemeral"});
            }
        }
    }
    let mut volatile_request = request_with_tools(&volatile_tools);
    volatile_request["system"] = json!("A totally different system prompt on a later date.");
    volatile_request["temperature"] = json!(0.05);

    let rewrote = write_tool_definitions_fixture(&fixture, &volatile_request).unwrap();
    assert!(
        !rewrote,
        "a volatile non-schema change must NOT surface as a fixture diff"
    );
    assert_eq!(
        std::fs::read(&fixture).unwrap(),
        baseline_bytes,
        "the fixture bytes must be untouched by a volatile change"
    );

    // (b) A SCHEMA change to the tracked question tool MUST surface as a diff.
    let mut changed_tools = committed_tools.clone();
    let changed = mutate_question_tool_schema(&mut changed_tools, claude.tool_name);
    assert!(
        changed,
        "test must actually mutate the {} schema",
        claude.tool_name
    );
    // The canonicalized definitions genuinely differ now.
    let changed_request = request_with_tools(&changed_tools);
    assert_ne!(
        canonical_tool_definitions(&changed_request).unwrap(),
        canonical_tool_definitions(&seed_request).unwrap(),
        "the schema mutation must change the canonicalized tool definitions"
    );

    let rewrote = write_tool_definitions_fixture(&fixture, &changed_request).unwrap();
    assert!(
        rewrote,
        "a question-tool schema change MUST surface as a fixture diff"
    );
    let after = read_fixture(&fixture);
    let after_tool = extract_question_tool(&after, claude.tool_name)
        .expect("changed fixture still declares the question tool");
    assert!(
        after_tool.to_string().contains("m2_injected_schema_change"),
        "the refreshed fixture must reflect the schema change"
    );
    assert_ne!(
        std::fs::read(&fixture).unwrap(),
        baseline_bytes,
        "a schema change must rewrite the fixture bytes"
    );
}

/// Inject a material schema change into the named question tool's definition.
///
/// Adds a new property to the tool's schema (`input_schema`, top-level
/// `parameters`, or nested `function.parameters`). Returns whether a mutation
/// was applied. The marker string `m2_injected_schema_change` lets the test
/// assert the change round-tripped into the fixture.
fn mutate_question_tool_schema(tools: &mut JsonValue, tool_name: &str) -> bool {
    let Some(arr) = tools.as_array_mut() else {
        return false;
    };
    for tool in arr.iter_mut() {
        let is_target =
            tool.get("name").and_then(|n| n.as_str()).or_else(|| {
                tool.get("function").and_then(|f| f.get("name")).and_then(|n| n.as_str())
            }) == Some(tool_name);
        if !is_target {
            continue;
        }
        // Locate the schema object under either shape (decide the key without
        // holding overlapping mutable borrows of `tool`).
        let schema = if tool.get("input_schema").is_some() {
            tool.get_mut("input_schema")
        } else if tool.get("parameters").is_some() {
            tool.get_mut("parameters")
        } else {
            tool.get_mut("function").and_then(|f| f.get_mut("parameters"))
        };
        if let Some(schema) = schema {
            let props = schema
                .as_object_mut()
                .and_then(|o| o.entry("properties").or_insert_with(|| json!({})).as_object_mut());
            if let Some(props) = props {
                props.insert(
                    "m2_injected_schema_change".to_string(),
                    json!({"type": "string", "description": "material schema change under test"}),
                );
                return true;
            }
        }
    }
    false
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M4 verification: `verify_grok_session_format_documented`
//!
//! Ensures Grok-Build.md documents the on-disk session format with field-level
//! schema, annotated examples, fusion correlation, and resume semantics.

use std::fs;
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

fn read(path: &PathBuf) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn assert_contains(haystack: &str, needle: &str, context: &str) {
    assert!(
        haystack.contains(needle),
        "{context} must contain `{needle}`"
    );
}

/// Grok Build agent spec documents session file format (M4).
#[test]
fn verify_grok_session_format_documented() {
    let root = repo_root();
    let spec = read(&root.join("specs/Public/3rd-Party-Agents/Grok-Build.md"));
    let research = read(&root.join("specs/Research/Grok-Session-File-Format.md"));
    let fusion = read(&root.join("specs/Public/AHR-Event-Fusion.md"));

    // Section header
    assert_contains(&spec, "## Session File Format", "Grok-Build.md");

    // Per-session file roles
    for file in [
        "chat_history.jsonl",
        "events.jsonl",
        "updates.jsonl",
        "summary.json",
        "rewind_points.jsonl",
    ] {
        assert_contains(&spec, file, "Grok-Build.md session files");
    }

    // Session ID and cwd encoding
    assert_contains(&spec, "UUID v7", "Grok-Build.md session ID");
    assert_contains(&spec, "url-encoded", "Grok-Build.md cwd encoding");
    assert_contains(&spec, "%2F", "Grok-Build.md cwd encoding example");

    // Entry types and annotated examples (prettier may insert spaces after colons)
    for entry_type in [
        "\"type\": \"user\"",
        "\"type\": \"assistant\"",
        "\"type\": \"tool_result\"",
        "\"type\": \"reasoning\"",
        "tool_calls",
        "tool_call_id",
    ] {
        assert_contains(&spec, entry_type, "Grok-Build.md chat_history examples");
    }

    // Resume / fork semantics
    for flag in ["--resume", "--continue", "--fork-session", "--session-id"] {
        assert_contains(&spec, flag, "Grok-Build.md resume semantics");
    }

    // EventFusion correlation
    assert_contains(&spec, "EventFusionBuffer", "Grok-Build.md fusion");
    assert_contains(
        &spec,
        "tool_calls[].id",
        "Grok-Build.md tool_use_id extraction",
    );
    assert_contains(&spec, "tool_call_id", "Grok-Build.md tool result linkage");

    // Update timing
    assert_contains(&spec, "post-tool", "Grok-Build.md update timing");
    assert_contains(&spec, "updates.jsonl", "Grok-Build.md streaming updates");

    // Surgical trim
    assert_contains(&spec, "Surgical trim", "Grok-Build.md trim feasibility");

    // Research doc cross-link
    assert_contains(
        &spec,
        "Grok-Session-File-Format.md",
        "Grok-Build.md research link",
    );
    assert_contains(
        &research,
        "chat_history.jsonl",
        "Grok-Session-File-Format.md",
    );

    // AHR agent table row
    assert_contains(&fusion, "Grok Build", "AHR-Event-Fusion.md agent table");
    assert_contains(&fusion, "toolCallId", "AHR-Event-Fusion.md Grok row");
}

/// Grok Build manual MITM smoke harness is documented and routable (M17).
#[test]
fn verify_just_test_mitm_grok_documented() {
    let root = repo_root();
    let justfile = read(&root.join("Justfile"));
    let harness = read(&root.join("scripts/test_mitm_agent.py"));
    let transport = read(
        &root
            .join("specs/Public/3rd-Party-Agents/Monitoring-Transport-Trust-and-Proxy-Research.md"),
    );

    assert_contains(&justfile, "test-mitm-grok mode=\"ah\":", "Justfile");
    assert_contains(
        &justfile,
        "just test-mitm-agent grok \"{{mode}}\"",
        "Justfile grok target",
    );

    assert_contains(&harness, "AGENT_SPECS = AGENTS", "test_mitm_agent.py");
    assert_contains(&harness, "\"grok\": AgentSpec(", "test_mitm_agent.py");
    assert_contains(
        &harness,
        "default_host=\"cli-chat-proxy.grok.com\"",
        "test_mitm_agent.py grok host",
    );
    assert_contains(
        &harness,
        "redirector=\"native\"",
        "test_mitm_agent.py grok redirector",
    );

    assert_contains(&transport, "Grok Build", "Monitoring Transport Research");
    assert_contains(
        &transport,
        "cli-chat-proxy.grok.com",
        "Monitoring Transport Research Grok inference host",
    );
    assert_contains(
        &transport,
        "auth.x.ai",
        "Monitoring Transport Research Grok forward-only auth host",
    );
    assert_contains(
        &transport,
        "just test-mitm-grok [ah|mitmproxy-local|mitmproxy-connect]",
        "Monitoring Transport Research Grok smoke target",
    );
}

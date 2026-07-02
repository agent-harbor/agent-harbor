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

fn section_between<'a>(haystack: &'a str, start: &str, end: &str, context: &str) -> &'a str {
    let start_index = haystack
        .find(start)
        .unwrap_or_else(|| panic!("{context} must contain start marker `{start}`"));
    let after_start = &haystack[start_index..];
    let end_index = after_start
        .find(end)
        .unwrap_or_else(|| panic!("{context} must contain end marker `{end}`"));
    &after_start[..end_index]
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

#[test]
fn verify_probe_agent_credential_reload_grok() {
    let root = repo_root();
    let justfile = read(&root.join("Justfile"));
    let probe = read(&root.join("scripts/probe_agent_credential_reload.py"));
    let fault_doc = read(
        &root.join("specs/Public/Third-Party-Agents/Fault-Injection-and-Credential-Switching.md"),
    );

    assert_contains(
        &justfile,
        "for agent in codex claude qwen gemini opencode goose cursor copilot grok",
        "Justfile credential reload all target",
    );
    assert_contains(
        &justfile,
        "probe-agent-credential-reload agent timeout=\"90\"",
        "Justfile credential reload target",
    );

    for needle in [
        "\"grok\",",
        "PRIMARY_GROK_TOKEN",
        "ALTERNATE_GROK_TOKEN",
        "def grok_spec",
        "credential_writer=write_grok_auth",
        "subscription_protocol=\"xai-oauth-bearer\"",
        "\"grok\": [\"xai-auth-json-bearer\"]",
        "HTTPS_PROXY=http://{mitm_addr}",
        "spec = grok_spec(work_root, find_binary(\"grok\", args.agent_binary))",
    ] {
        assert_contains(
            &probe,
            needle,
            "probe_agent_credential_reload.py Grok support",
        );
    }

    for needle in [
        "just probe-agent-credential-reload grok 90",
        "Grok Build",
        "$GROK_HOME/auth.json",
        "xAI OAuth bearer",
        "Cached in memory",
        "proxy-side auth switching",
    ] {
        assert_contains(
            &fault_doc,
            needle,
            "Fault Injection Grok reload documentation",
        );
    }
}

#[test]
fn verify_credentials_management_grok_web_reauth_documented() {
    let root = repo_root();
    let credentials_doc = read(&root.join("specs/Public/Credentials-Management.md"));
    let web_reauth = read(&root.join("crates/ah-cli/src/credentials/web_reauth.rs"));

    let reauth_section = section_between(
        &credentials_doc,
        "### `ah credentials reauth <account-name>`",
        "### `ah credentials import <agent> [name]`",
        "Credentials-Management.md reauth section",
    );
    assert_contains(
        reauth_section,
        "supported for Codex, Claude Code, Cursor Agent, Gemini CLI, and Grok Build",
        "Credentials-Management.md web reauth supported-agent list",
    );
    assert_contains(
        reauth_section,
        "- Grok Build uses `grok login`",
        "Credentials-Management.md Grok web reauth bullet",
    );

    let grok_provider = section_between(
        &web_reauth,
        "AgentSoftware::Grok => Some(ProviderLogin",
        "        _ => None,",
        "web_reauth.rs Grok provider registration",
    );
    for origin in ["https://grok.com", "https://auth.x.ai", "https://x.ai"] {
        assert_contains(grok_provider, origin, "web_reauth.rs Grok provider origins");
        assert_contains(
            reauth_section,
            origin.strip_prefix("https://").expect("origin fixture uses https scheme"),
            "Credentials-Management.md Grok web reauth origins",
        );
    }
}

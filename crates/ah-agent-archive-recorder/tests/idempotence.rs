// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Idempotence test for the M5 recorder — the archive it produces must be
//! byte-identical across two consecutive runs against the SAME canned
//! request body. See `specs/Public/Multi-Version-Agent-Compatibility.
//! milestones.org` (M5, "Verification").

use std::fs;
use std::path::PathBuf;

use ah_agent_archive_recorder::{RecordOptions, record_archive};

/// A minimal Codex-style request body that carries a `tools` array. The
/// exact tool schemas don't matter for the idempotence check — what matters
/// is that the canonicalised output is stable across two runs.
fn canned_request_body() -> serde_json::Value {
    serde_json::json!({
        "model": "gpt-4o-mini",
        "stream": true,
        "messages": [
            { "role": "user", "content": "hello" }
        ],
        "tools": [
            // Deliberately non-alphabetical order so canonicalisation has
            // work to do (sort by canonical capability name).
            {
                "type": "function",
                "name": "shell_command",
                "description": "Runs a PowerShell command.",
                "parameters": {
                    "type": "object",
                    "required": ["command"],
                    "properties": {
                        "command": {
                            "type": "string",
                            "description": "The command to execute"
                        }
                    },
                    "additionalProperties": false
                },
                "cache_control": { "type": "ephemeral" }
            },
            {
                "type": "web_search",
                "external_web_access": true,
                "search_content_types": ["text", "image"]
            },
            {
                "type": "function",
                "name": "apply_patch",
                "description": "Applies a patch.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "patch": { "type": "string" }
                    },
                    "required": ["patch"],
                    "additionalProperties": false
                }
            }
        ]
    })
}

/// Set up a temp workspace + corpus fixture, invoke the recorder twice, and
/// assert both invocations produce byte-identical archives.
#[test]
fn recorder_is_byte_identical_across_two_runs() {
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace_root = temp.path();

    // Lay out the corpus at
    // <workspace>/crates/llm-api-proxy/tests/fixtures/
    // recorded-agent-requests/codex/9.9.9-test/request.json
    let tool_slug = "codex";
    let version = "9.9.9-test";
    let corpus_root: PathBuf = workspace_root
        .join("crates")
        .join("llm-api-proxy")
        .join("tests")
        .join("fixtures")
        .join("recorded-agent-requests");
    let request_dir = corpus_root.join(tool_slug).join(version);
    fs::create_dir_all(&request_dir).expect("mkdir corpus dir");
    let request_file = request_dir.join("request.json");
    fs::write(
        &request_file,
        serde_json::to_string_pretty(&canned_request_body()).unwrap(),
    )
    .expect("write canned request body");

    // Output archive dir — sibling of the corpus so we don't mutate the
    // real git-tracked `agent-requests/` tree while running.
    let output_root = workspace_root.join("agent-requests");

    let opts = RecordOptions {
        // The recorder normally verifies the installed CLI directory
        // exists; the unit test does not stand up an installed CLI, so
        // skip that gate. `just record-agent-archive` in production
        // leaves this off so a missing sync surfaces loudly.
        skip_install_check: true,
        corpus_dir: Some(corpus_root),
        output_dir: Some(output_root.clone()),
        ..RecordOptions::default()
    };

    // Run #1: write from scratch.
    let outcome1 = record_archive(workspace_root, tool_slug, version, &opts)
        .expect("first recorder run");
    assert!(outcome1.written, "first run must have written the archive");
    let bytes1 = fs::read(&outcome1.archive_path).expect("read first-run archive");

    // Run #2: same inputs, same outputs — write_atomic must short-circuit
    // and the on-disk bytes must be byte-identical.
    let outcome2 = record_archive(workspace_root, tool_slug, version, &opts)
        .expect("second recorder run");
    assert!(
        !outcome2.written,
        "second run must be a no-op (byte-identical): {}",
        outcome2.archive_path.display()
    );
    let bytes2 = fs::read(&outcome2.archive_path).expect("read second-run archive");

    assert_eq!(
        bytes1,
        bytes2,
        "recorder output drifted between runs — canonicalisation is not stable"
    );

    // Sanity: output is valid JSON, is an array, and contains all three
    // tools we fed in (name+description survived canonicalisation).
    let parsed: serde_json::Value =
        serde_json::from_slice(&bytes1).expect("archive must be valid JSON");
    let arr = parsed.as_array().expect("archive must be a JSON array");
    assert_eq!(arr.len(), 3, "expected 3 tools; got {}", arr.len());

    // `cache_control` must have been stripped by the canonicaliser.
    let json_text = String::from_utf8(bytes1.clone()).unwrap();
    assert!(
        !json_text.contains("cache_control"),
        "canonicalisation must strip cache_control decorations; got:\n{json_text}"
    );
}

/// A follow-on: feeding the recorder's OWN output back through as a
/// `--request-file` must be a no-op — otherwise `just record-agent-archive`
/// run against a freshly-canonicalised archive would spuriously report
/// churn.
#[test]
fn recorder_is_idempotent_when_reprocessing_its_own_output() {
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace_root = temp.path();
    let tool_slug = "claude-code";
    let version = "9.9.9-selfloop";

    // Seed via the corpus path (same as the first test).
    let corpus_root = workspace_root
        .join("crates")
        .join("llm-api-proxy")
        .join("tests")
        .join("fixtures")
        .join("recorded-agent-requests");
    let request_dir = corpus_root.join(tool_slug).join(version);
    fs::create_dir_all(&request_dir).unwrap();
    fs::write(
        request_dir.join("request.json"),
        serde_json::to_string_pretty(&canned_request_body()).unwrap(),
    )
    .unwrap();

    let output_root = workspace_root.join("agent-requests");

    let opts = RecordOptions {
        skip_install_check: true,
        corpus_dir: Some(corpus_root),
        output_dir: Some(output_root.clone()),
        ..RecordOptions::default()
    };

    let outcome_first = record_archive(workspace_root, tool_slug, version, &opts).unwrap();
    let first_bytes = fs::read(&outcome_first.archive_path).unwrap();

    // Now re-run the recorder with `--request-file` pointing at the
    // freshly-written archive. The library's canonicalise path wraps a
    // bare tools array into `{ "tools": [...] }` internally so this
    // "self-loop" must remain byte-stable.
    let selfloop_opts = RecordOptions {
        skip_install_check: true,
        request_file: Some(outcome_first.archive_path.clone()),
        output_dir: Some(output_root),
        ..RecordOptions::default()
    };
    let outcome_selfloop =
        record_archive(workspace_root, tool_slug, version, &selfloop_opts).unwrap();
    let selfloop_bytes = fs::read(&outcome_selfloop.archive_path).unwrap();

    assert_eq!(
        first_bytes, selfloop_bytes,
        "reprocessing the recorder's own output must be a byte-identical no-op"
    );
    assert!(
        !outcome_selfloop.written,
        "self-loop run must skip the write"
    );
}

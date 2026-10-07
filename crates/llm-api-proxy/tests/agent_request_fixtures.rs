// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent-Request-Fixtures M1 verification tests.
//!
//! These cover consolidated fixture storage and the capture command:
//!
//! - `test_single_canonical_fixture_root` — fixtures resolve to one canonical
//!   root, and scratch captures honor `LLM_API_PROXY_AGENT_REQUESTS_DIR` (a temp
//!   dir) without touching the committed fixtures.
//! - `e2e_capture_command_updates_canonical_fixtures` — the capture command
//!   records/refreshes fixtures in the canonical root and is a no-op when the
//!   tool definitions are unchanged.
//! - `committed_corpus_carries_no_personal_content` — the committed
//!   recorded-request corpus carries nothing from the machine that captured it.
//!
//! The `just capture-agent-request-fixtures` target is a thin wrapper around the
//! `capture-agent-request-fixtures` binary; to stay deterministic and avoid
//! depending on `just`/network being present in the sandbox, the e2e test drives
//! that binary directly (the same entrypoint the `just` target invokes).

use std::path::Path;
use std::process::Command;
use std::sync::Mutex;

use llm_api_proxy::request_recorder::personal_content_findings;
use llm_api_proxy::scenario::{
    AGENT_REQUEST_FIXTURE_FILE, agent_requests_base_dir, canonical_tool_definitions,
    capture_agent_request,
};
use serde_json::{Value as JsonValue, json};
use tempfile::TempDir;

/// Serializes the few tests that mutate the process-global
/// `LLM_API_PROXY_AGENT_REQUESTS_DIR`, so parallel test threads never observe a
/// half-set value.
static ENV_LOCK: Mutex<()> = Mutex::new(());

/// Repository root (the crate lives at `<root>/crates/llm-api-proxy`).
fn repo_root() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("crate is nested under <root>/crates/llm-api-proxy")
        .to_path_buf()
}

/// A representative captured request whose tool definitions we can canonicalize.
fn sample_request() -> JsonValue {
    json!({
        "model": "claude-3-5-sonnet",
        "system": "You are a helpful assistant. Today is 2026-07-02.",
        "messages": [{"role": "user", "content": "hi"}],
        "temperature": 0.7,
        "tools": [
            {
                "name": "Bash",
                "description": "Run a shell command",
                "input_schema": {
                    "type": "object",
                    "properties": {"command": {"type": "string"}}
                },
                "cache_control": {"type": "ephemeral"}
            },
            {
                "name": "Read",
                "description": "Read a file",
                "input_schema": {
                    "type": "object",
                    "properties": {"path": {"type": "string"}}
                }
            }
        ]
    })
}

#[test]
fn test_single_canonical_fixture_root() {
    let _guard = ENV_LOCK.lock().unwrap();

    // (1) With no override, the base dir resolves to exactly ONE canonical root:
    // the repository's `agent-requests/` directory. This is what makes "fixtures
    // resolve to one canonical root" true regardless of the process's cwd.
    std::env::remove_var("LLM_API_PROXY_AGENT_REQUESTS_DIR");
    let canonical = agent_requests_base_dir().expect("base dir resolves");
    assert_eq!(
        canonical,
        repo_root().join("agent-requests"),
        "unset LLM_API_PROXY_AGENT_REQUESTS_DIR must resolve to the single repo-canonical root"
    );
    assert!(
        canonical.join("README.md").exists(),
        "the canonical root must be the committed fixture dir (with its README)"
    );

    // (2) A scratch capture honoring LLM_API_PROXY_AGENT_REQUESTS_DIR writes into
    // the temp dir and NEVER touches the committed fixtures.
    let scratch = TempDir::new().unwrap();
    let scratch_root = scratch.path().join("agent-requests");
    std::env::set_var("LLM_API_PROXY_AGENT_REQUESTS_DIR", &scratch_root);

    let resolved = agent_requests_base_dir().expect("base dir resolves");
    assert_eq!(
        resolved, scratch_root,
        "the env override must redirect the base dir to the temp scratch root"
    );

    // Snapshot the committed root so we can prove it is untouched.
    let committed_before = fixture_snapshot(&canonical);

    let wrote =
        capture_agent_request(&resolved, "claude", "scratch-version", &sample_request()).unwrap();
    assert!(wrote, "a fresh scratch capture writes a fixture");

    let scratch_fixture = scratch_root
        .join("claude")
        .join("scratch-version")
        .join(AGENT_REQUEST_FIXTURE_FILE);
    assert!(
        scratch_fixture.exists(),
        "scratch capture must land in the temp dir at {}",
        scratch_fixture.display()
    );

    // The committed canonical root is byte-for-byte unchanged.
    let committed_after = fixture_snapshot(&canonical);
    assert_eq!(
        committed_before, committed_after,
        "scratch captures must not touch the committed fixtures"
    );
    assert!(
        !canonical
            .join("claude")
            .join("scratch-version")
            .join(AGENT_REQUEST_FIXTURE_FILE)
            .exists(),
        "scratch capture must not leak into the committed canonical root"
    );

    std::env::remove_var("LLM_API_PROXY_AGENT_REQUESTS_DIR");
}

#[test]
fn e2e_capture_command_updates_canonical_fixtures() {
    let _guard = ENV_LOCK.lock().unwrap();

    // Use Cargo's integration-test binary path for the exact entrypoint `just
    // capture-agent-request-fixtures` runs. nextest builds this binary before
    // the test body starts, so the test does not perform a nested workspace
    // `cargo build` while the full suite is already running.
    let bin = capture_binary();

    // A recorded-request corpus laid out as {agent}/{version}/request.json, plus
    // a throwaway fixture root — no committed files are touched.
    let workspace = TempDir::new().unwrap();
    let corpus = workspace.path().join("corpus");
    let out = workspace.path().join("agent-requests");

    let agent = "claude";
    let version = "9.9.9";
    let record_dir = corpus.join(agent).join(version);
    std::fs::create_dir_all(&record_dir).unwrap();
    std::fs::write(
        record_dir.join("request.json"),
        serde_json::to_string_pretty(&sample_request()).unwrap(),
    )
    .unwrap();

    let fixture = out.join(agent).join(version).join(AGENT_REQUEST_FIXTURE_FILE);

    // (1) First run RECORDS the fixture in the canonical (out) root.
    run_capture(&bin, &corpus, &out);
    assert!(
        fixture.exists(),
        "capture command must record the fixture at {}",
        fixture.display()
    );

    // The recorded fixture is the canonicalized tool definitions ONLY.
    let recorded: JsonValue =
        serde_json::from_str(&std::fs::read_to_string(&fixture).unwrap()).unwrap();
    let expected =
        canonical_tool_definitions(&sample_request()).expect("sample request declares tools");
    assert_eq!(
        recorded, expected,
        "the fixture must be the canonicalized tool definitions"
    );

    // (2) A second run with identical tool definitions is a NO-OP: the file's
    // mtime and bytes are unchanged.
    let bytes_before = std::fs::read(&fixture).unwrap();
    let mtime_before = std::fs::metadata(&fixture).unwrap().modified().unwrap();
    // Vary the volatile envelope (system prompt / sampling) but keep the tools.
    let mut volatile = sample_request();
    volatile["system"] = json!("Completely different system prompt, later date.");
    volatile["temperature"] = json!(0.1);
    std::fs::write(
        record_dir.join("request.json"),
        serde_json::to_string_pretty(&volatile).unwrap(),
    )
    .unwrap();

    run_capture(&bin, &corpus, &out);
    let bytes_after = std::fs::read(&fixture).unwrap();
    let mtime_after = std::fs::metadata(&fixture).unwrap().modified().unwrap();
    assert_eq!(
        bytes_before, bytes_after,
        "unchanged tool definitions must not rewrite the fixture"
    );
    assert_eq!(
        mtime_before, mtime_after,
        "a no-op capture must not touch the fixture file at all"
    );

    // (3) A genuine tool-definition change REFRESHES the fixture.
    let mut changed = sample_request();
    changed["tools"][0]["description"] = json!("Run a shell command (updated)");
    std::fs::write(
        record_dir.join("request.json"),
        serde_json::to_string_pretty(&changed).unwrap(),
    )
    .unwrap();

    run_capture(&bin, &corpus, &out);
    let bytes_changed = std::fs::read(&fixture).unwrap();
    assert_ne!(
        bytes_before, bytes_changed,
        "a real tool-definition change must refresh the fixture"
    );
    let refreshed: JsonValue = serde_json::from_slice(&bytes_changed).unwrap();
    assert_eq!(
        refreshed,
        canonical_tool_definitions(&changed).unwrap(),
        "the refreshed fixture must reflect the changed tool definitions"
    );
}

/// A stable, order-independent snapshot of every `tools.json` under `root`.
fn fixture_snapshot(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    collect_fixtures(root, root, &mut out);
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn collect_fixtures(base: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(|e| e.ok()) {
        let path = entry.path();
        if path.is_dir() {
            collect_fixtures(base, &path, out);
        } else if path.file_name().and_then(|n| n.to_str()) == Some(AGENT_REQUEST_FIXTURE_FILE) {
            let rel = path.strip_prefix(base).unwrap().to_string_lossy().to_string();
            out.push((rel, std::fs::read(&path).unwrap()));
        }
    }
}

/// Return the capture binary Cargo built for this integration test.
fn capture_binary() -> std::path::PathBuf {
    let candidate = std::path::PathBuf::from(env!("CARGO_BIN_EXE_capture-agent-request-fixtures"));
    assert!(
        candidate.exists(),
        "capture binary not found at {}",
        candidate.display()
    );
    candidate
}

fn run_capture(bin: &Path, corpus: &Path, out: &Path) {
    let status = Command::new(bin)
        .arg("--corpus")
        .arg(corpus)
        .arg("--out")
        .arg(out)
        // Ensure no ambient override leaks into the child process.
        .env_remove("LLM_API_PROXY_AGENT_REQUESTS_DIR")
        .status()
        .expect("failed to run capture binary");
    assert!(status.success(), "capture command exited with failure");
}

/// The committed recorded-request corpus must carry nothing from the machine
/// that captured it.
///
/// This is the gate, and it is a TEST rather than only a CI step on purpose:
/// the recorder refuses a leaking capture at the moment it is taken
/// (`extract_from_log` / `project_corpus`), but a fixture can also arrive by
/// hand — copied in per the manual recipe, or carried along by a rebase — and
/// the only thing that catches THAT is a scan of what is actually committed.
/// Without it the next capture silently reintroduces
/// `issues/2026-09-30-recorded-agent-request-fixtures-carry-personal-files.org`.
#[test]
fn committed_corpus_carries_no_personal_content() {
    let corpus = repo_root()
        .join("crates")
        .join("llm-api-proxy")
        .join("tests")
        .join("fixtures")
        .join("recorded-agent-requests");
    assert!(
        corpus.is_dir(),
        "recorded-request corpus missing at {}",
        corpus.display()
    );

    let mut requests = Vec::new();
    collect_requests(&corpus, &mut requests);
    assert!(
        !requests.is_empty(),
        "no request.json found under {} — the scan would pass vacuously",
        corpus.display()
    );

    let mut leaks = Vec::new();
    for request in &requests {
        let raw = std::fs::read_to_string(request)
            .unwrap_or_else(|e| panic!("read {}: {e}", request.display()));
        let body: JsonValue = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("parse {}: {e}", request.display()));
        let findings = personal_content_findings(&body);
        if !findings.is_empty() {
            let rel = request.strip_prefix(&corpus).unwrap_or(request);
            let detail = findings.iter().map(|f| format!("\n      - {f}")).collect::<String>();
            leaks.push(format!("\n  {}{detail}", rel.display()));
        }
    }

    assert!(
        leaks.is_empty(),
        "{} of {} committed capture fixtures carry content from the capturing \
         machine rather than from the project:{}\n\n\
         A capture must run with its workspace OUTSIDE $HOME so the agent's \
         instruction-file walk cannot reach personal configuration — see \
         docs/contributors/recording-agent-archives.md. Re-capture the affected \
         versions there; do not hand-edit the fixture.",
        leaks.len(),
        requests.len(),
        leaks.join(""),
    );
}

fn collect_requests(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<_> = entries.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_requests(&path, out);
        } else if path.file_name().and_then(|n| n.to_str()) == Some("request.json") {
            out.push(path);
        }
    }
}

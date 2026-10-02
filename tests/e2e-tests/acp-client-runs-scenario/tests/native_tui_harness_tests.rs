// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Native TUI Harness Tests (M12)
//!
//! These tests verify the NativeTuiHarness implementation that executes
//! scenarios through the agent's native terminal interface using PTY.
//!
//! # Test Strategy
//!
//! Unlike the ACP client tests which communicate via ACP JSON-RPC,
//! these tests verify harness infrastructure that:
//! - Spawns agents in their native TUI mode (not ACP mode)
//! - Uses PTY for terminal emulation
//! - Captures events via session file watching
//!
//! # Limitations
//!
//! - Requires actual agent binaries to be available (opencode-local, etc.)
//! - Session file watching depends on agent writing to expected locations
//! - Some agents may require interactive input not easily automated
//!
//! # Architecture
//!
//! The NativeTuiHarness uses:
//! - portable-pty for PTY creation and input
//! - LLM API Proxy for scenario playback
//! - SessionFileWatcher for event capture
//! - Event conversion from SessionFileEvent to TestEvent

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::native_tui_harness::{
    CLAUDE_NATIVE_SMOKE_MODEL, CODEX_NATIVE_SMOKE_MODEL, NativeTuiHarnessBuilder,
    QWEN_NATIVE_SMOKE_MODEL,
};
// Only the Nix-hosted Gemini pin puts the selected model on the wire verbatim,
// so only that arm names the selection constant. See
// `PinnedGeminiPackage::wire_model`.
#[cfg(unix)]
use acp_client_runs_scenario::native_tui_harness::GEMINI_NATIVE_SMOKE_MODEL;
use acp_client_runs_scenario::test_harness::{TestEvent, TestHarness};
use acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch;
use ah_core::agent_paths::{goose_isolated_path_root, goose_sessions_db_path_under_path_root};
use ah_rest_api_contract::SessionEvent;
use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::TempDir;
use tracing::info;
use uuid::Uuid;

/// Kept equal to `codex-default` in `nix/agent-versions.nix` by
/// [`assert_codex_version_matches_flake_pin`]. 0.153.4 is the first pinned Codex
/// that bootstraps a thread title beside the semantic turn, which is why
/// [`assert_codex_responses_request`] expects two logical requests; 0.154.0
/// keeps that shape.
const VERIFIED_CODEX_VERSION: &str = "0.154.0";
/// Kept equal to `goose-default` in `nix/agent-versions.nix` by
/// [`assert_goose_version_matches_flake_pin`]. Every live-Goose assertion is
/// written against this build first-hand: the `schema_version >= 8` floor on
/// its SQLite store, the startup paint the composer gate reads
/// (`NativeTuiHarness::goose_composer_ready_on_screen`), and the RA-Goose
/// `goose run --interactive --text` launch.
const VERIFIED_GOOSE_VERSION: &str = "1.50.1";
// Gemini is the one agent whose dev-shell build is NOT pinned by
// `nix/agent-versions.nix`: the Nix shell exposes `pkgs.gemini-cli` straight
// from the pinned nixpkgs (see `reviewCodingAgents` in
// `nix/package-sets/tools.nix`), so its identity is the exact store output
// below rather than an `agentVersions` attribute. On Windows there is no store
// and no `pkgs.gemini-cli`; the DIY sync installs `gemini-default` from
// `nix/agent-versions.nix` instead, so the Windows arm of
// [`current_packaged_gemini`] proves THAT pin. Both constants are therefore
// Nix-host-only.
#[cfg(unix)]
const VERIFIED_GEMINI_VERSION: &str = "0.40.1";
#[cfg(unix)]
const VERIFIED_GEMINI_BINARY: &str =
    "/nix/store/81qvf2m11bq43sr1svid7gvwhnppxk6f-gemini-cli-0.40.1/bin/gemini";
const QWEN_LIVE_TRANSCRIPT_LIMIT: u64 = 1024 * 1024;
const QWEN_TEST_CREDENTIAL: &str = "test-session";

struct PersistentTestLog {
    path: PathBuf,
}

#[derive(Debug, PartialEq)]
struct GooseDatabaseState {
    session_ids: Vec<String>,
    messages: Vec<(String, String, serde_json::Value)>,
}

#[derive(Debug, PartialEq)]
struct CopilotSessionState {
    events_path: PathBuf,
    event_count: usize,
    session_start: serde_json::Value,
    messages: Vec<(String, String)>,
}

#[derive(Debug)]
struct CodexRolloutState {
    path: PathBuf,
    session_meta: serde_json::Value,
    response_messages: Vec<(String, String)>,
    contents: String,
}

#[derive(Debug)]
struct ClaudeSessionState {
    path: PathBuf,
    session_id: String,
    version: String,
    semantic_messages: Vec<(String, String)>,
    bootstrap_record_types: Vec<String>,
    contents: String,
}

#[derive(Debug)]
struct GeminiSessionState {
    path: PathBuf,
    project_slug: String,
    project_marker: String,
    metadata: serde_json::Value,
    semantic_messages: Vec<(String, String)>,
    metadata_updates: Vec<serde_json::Value>,
    contents: String,
}

#[derive(Debug)]
struct QwenSessionState {
    path: PathBuf,
    session_id: String,
    runtime_status: serde_json::Value,
    semantic_messages: Vec<(String, String)>,
    system_record_subtypes: Vec<String>,
    record_count: usize,
    contents: String,
}

/// The exact Gemini build a live test is allowed to drive, plus the version it
/// was PROVEN to be. The version is threaded into the proxy-trace assertion
/// rather than hard-coded, because the pinned build differs by host: a Nix shell
/// serves `pkgs.gemini-cli` from the pinned nixpkgs, while the Windows DIY sync
/// installs `gemini-default` from `nix/agent-versions.nix`.
#[derive(Clone, Debug)]
struct PinnedGeminiPackage {
    version: String,
    launch: ResolvedAgentLaunch,
    /// The model this build puts ON THE WIRE for the pinned
    /// `--model GEMINI_NATIVE_SMOKE_MODEL` selection.
    ///
    /// Gemini routes every request through `ModelRouterService` before sending
    /// it, and its `resolveModel()` REWRITES an explicitly requested model:
    ///
    /// ```js
    /// if (useGemini3_5Flash && isFlashModel(resolved) && normalizedModel !== PREVIEW_GEMINI_FLASH_MODEL) {
    ///   return DEFAULT_GEMINI_FLASH_MODEL;
    /// }
    /// ```
    ///
    /// so gemini-cli 0.50.0 sends `gemini-3.5-flash` for the pinned
    /// `gemini-2.5-flash` selection, while still displaying the selection in its
    /// composer footer (verified first-hand: footer `/model gemini-2.5-flash`,
    /// captured proxy request `"model": "gemini-3.5-flash"`). gemini-cli 0.40.1
    /// predates that rewrite and sends the selection verbatim.
    ///
    /// This is per-host for the same reason [`Self::version`] is: the pinned
    /// build differs between a Nix shell and the Windows DIY sync. It stays an
    /// EXACT expected value on both — a build whose routing changes must fail
    /// this assertion, not slip past it.
    wire_model: &'static str,
}

/// The exact Qwen build a live test is allowed to drive.
///
/// `out_path` is the immutable directory the build came from — a `/nix/store`
/// output on Nix hosts, the DIY sync's `<InstallRoot>/qwen/<version>` install
/// directory on Windows — and is retained purely as failure evidence.
#[derive(Clone, Debug)]
struct PinnedQwenPackage {
    version: String,
    out_path: PathBuf,
    launch: ResolvedAgentLaunch,
}

fn collect_claude_session_paths(directory: &Path, paths: &mut Vec<PathBuf>) -> Result<()> {
    let metadata = match std::fs::symlink_metadata(directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("inspect isolated Claude session directory"),
    };
    anyhow::ensure!(
        metadata.is_dir() && !metadata.file_type().is_symlink(),
        "Claude session search root is not a real directory: {}",
        directory.display()
    );
    for entry in std::fs::read_dir(directory)
        .with_context(|| format!("read Claude session directory {}", directory.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_claude_session_paths(&path, paths)?;
        } else if file_type.is_file() && path.extension() == Some(std::ffi::OsStr::new("jsonl")) {
            paths.push(path);
        }
    }
    Ok(())
}

fn claude_message_text(message: &serde_json::Value) -> Result<String> {
    match message.get("content") {
        Some(serde_json::Value::String(content)) => Ok(content.clone()),
        Some(serde_json::Value::Array(parts)) => Ok(parts
            .iter()
            .filter(|part| part.get("type") == Some(&serde_json::json!("text")))
            .filter_map(|part| part.get("text"))
            .filter_map(serde_json::Value::as_str)
            .collect::<Vec<_>>()
            .join("\n")),
        _ => anyhow::bail!("Claude semantic message omitted string/text-array content"),
    }
}

fn read_claude_session_states(session_root: &Path) -> Result<Vec<ClaudeSessionState>> {
    let mut paths = Vec::new();
    collect_claude_session_paths(session_root, &mut paths)?;
    paths.sort();

    paths
        .into_iter()
        .map(|path| {
            let contents = std::fs::read_to_string(&path)
                .with_context(|| format!("read Claude transcript {}", path.display()))?;
            anyhow::ensure!(
                contents.ends_with('\n'),
                "Claude transcript has an incomplete trailing record: {}",
                path.display()
            );
            let expected_session_id = path
                .file_stem()
                .and_then(|name| name.to_str())
                .context("Claude transcript filename is not UTF-8")?
                .to_string();
            Uuid::parse_str(&expected_session_id)
                .context("Claude main transcript filename is not a session UUID")?;
            let mut version = None;
            // Semantic messages are collected with the record's own `timestamp`
            // and its physical line, then ordered by that pair below rather than
            // by file order alone.
            //
            // WHY: Claude Code appends a transcript in BATCHES, and the relative
            // flush order of two batches is not stable. A prompt submission
            // writes `file-history-snapshot` + `user` + its `attachment` rows;
            // turn completion writes `assistant` + `system`. On 2026-09-14 (log
            // `live-claude-current-session-captured-in-ahr-28860-b7b577cd-…`)
            // the completion batch reached the file BEFORE the submission batch,
            // so the bytes read `assistant` then `user` while every record's
            // `timestamp` and `parentUuid` chain still said user-then-assistant
            // (`user` 09:33:47.356Z, `parentUuid: null`; `assistant`
            // 09:33:47.814Z, chained to the user through its two attachments).
            // The same code passed on 2026-09-10 with the identical pinned
            // Claude 2.1.220, where the batches landed the other way round.
            //
            // Byte order is therefore not evidence of conversational order, and
            // asserting on it made a correct transcript fail. The record
            // timestamp is the transcript's own statement about ordering, so it
            // is what the assertion reads. The physical line index breaks ties
            // so the result stays a total order and fully deterministic.
            let mut semantic_messages: Vec<(
                chrono::DateTime<chrono::FixedOffset>,
                usize,
                String,
                String,
            )> = Vec::new();
            let mut bootstrap_record_types = Vec::new();
            for (line_index, line) in contents.lines().enumerate() {
                let record: serde_json::Value = serde_json::from_str(line).with_context(|| {
                    format!(
                        "parse Claude transcript {}:{}",
                        path.display(),
                        line_index + 1
                    )
                })?;
                if let Some(session_id) =
                    record.get("sessionId").and_then(serde_json::Value::as_str)
                {
                    anyhow::ensure!(
                        session_id == expected_session_id,
                        "Claude transcript mixed session IDs in {}",
                        path.display()
                    );
                }
                if let Some(record_version) =
                    record.get("version").and_then(serde_json::Value::as_str)
                {
                    match &version {
                        Some(existing) => anyhow::ensure!(
                            existing == record_version,
                            "Claude transcript mixed client versions in {}",
                            path.display()
                        ),
                        None => version = Some(record_version.to_string()),
                    }
                }

                let record_type = record
                    .get("type")
                    .and_then(serde_json::Value::as_str)
                    .context("Claude transcript record omitted type")?;
                match record_type {
                    "user" | "assistant" => {
                        anyhow::ensure!(
                            record.get("isSidechain").and_then(serde_json::Value::as_bool)
                                == Some(false),
                            "Claude main transcript semantic record omitted an explicit false \
                             sidechain marker"
                        );
                        let message = record
                            .get("message")
                            .context("Claude semantic record omitted message")?;
                        let role = message
                            .get("role")
                            .and_then(serde_json::Value::as_str)
                            .context("Claude semantic message omitted role")?;
                        anyhow::ensure!(
                            role == record_type,
                            "Claude record/message role mismatch: type={record_type} role={role}"
                        );
                        let text = claude_message_text(message)?;
                        if !text.is_empty() {
                            // Fail closed: a semantic record without its own
                            // timestamp would have no orderable position, and
                            // silently falling back to file order is exactly
                            // the ambiguity this ordering exists to remove.
                            let timestamp = record
                                .get("timestamp")
                                .and_then(serde_json::Value::as_str)
                                .context("Claude semantic record omitted timestamp")?;
                            let timestamp = chrono::DateTime::parse_from_rfc3339(timestamp)
                                .with_context(|| {
                                    format!(
                                        "Claude semantic record timestamp {timestamp:?} is not \
                                         RFC 3339 in {}:{}",
                                        path.display(),
                                        line_index + 1
                                    )
                                })?;
                            semantic_messages.push((timestamp, line_index, role.to_string(), text));
                        }
                    }
                    // These are current Claude bootstrap/control artifacts, not
                    // conversational messages. Keep their exact types as evidence
                    // and do not broadly discard unknown record shapes.
                    //
                    // `last-prompt` joined this list when Claude Code began
                    // emitting it. It is metadata, not conversation, and this
                    // tree already says so independently: the watcher classifies
                    // it as `SessionEntryType::Unknown` and
                    // `native_session_file_metadata_is_not_uploaded_as_rest_events`
                    // (`crates/ah-cli/src/server/in_vm_local_services.rs`) uses
                    // `last-prompt` as its worked example of a Claude metadata row
                    // that must NOT surface as a visible REST log event. Listing
                    // it here keeps the fail-closed arm below intact for genuinely
                    // new shapes rather than widening the match.
                    //
                    // `atis-latch` joined with Claude Code 2.1.272: bundle
                    // logic appends `{type:"atis-latch", atis:<string>,
                    // sessionId}` as a session-open latch (sibling of
                    // `isolation-latch`), replays it across fork/compaction,
                    // and compacts it `last-wins`. Session metadata, not
                    // conversation.
                    "mode"
                    | "permission-mode"
                    | "file-history-snapshot"
                    | "attachment"
                    | "ai-title"
                    | "system"
                    | "last-prompt"
                    | "queue-operation"
                    | "atis-latch" => {
                        bootstrap_record_types.push(record_type.to_string());
                    }
                    other => anyhow::bail!(
                        "unexpected Claude transcript record type {other:?} in {}",
                        path.display()
                    ),
                }
            }
            // Ordering on `(timestamp, line_index)` is a total order, so the
            // conversational sequence below is reproducible regardless of which
            // batch the filesystem flushed first.
            semantic_messages.sort_by(|left, right| (left.0, left.1).cmp(&(right.0, right.1)));
            let semantic_messages = semantic_messages
                .into_iter()
                .map(|(_, _, role, text)| (role, text))
                .collect::<Vec<_>>();
            Ok(ClaudeSessionState {
                path,
                session_id: expected_session_id,
                version: version.context("Claude transcript omitted client version")?,
                semantic_messages,
                bootstrap_record_types,
                contents,
            })
        })
        .collect()
}

/// A Claude transcript's conversational order is its records' own order, not
/// the order its batches happened to reach the disk.
///
/// Regression for the 2026-09-14 failure of
/// `live_claude_current_session_is_captured_in_ahr`: the turn-completion batch
/// (`assistant` + `system`) was flushed ahead of the prompt-submission batch
/// (`file-history-snapshot` + `user` + `attachment`s), and
/// [`read_claude_session_states`] reported the pair as assistant-then-user
/// purely because that is the byte order. Both fixtures below carry the SAME
/// records with the SAME timestamps and differ only in physical order, so a
/// reader that trusts byte order must disagree with itself between them.
#[test]
fn claude_semantic_order_follows_record_timestamps_not_batch_flush_order() {
    /// One `user`/`assistant` batch pair, verbatim in shape from the captured
    /// transcript of the failing run (timestamps and UUID chain included).
    fn transcript_lines(session_id: &str) -> (String, String, String, String, String, String) {
        let user = format!(
            r#"{{"type":"user","sessionId":"{session_id}","version":"2.1.220","isSidechain":false,"uuid":"f911356b-eef4-470d-a7a7-33d419451339","parentUuid":null,"timestamp":"2026-09-14T09:33:47.356Z","message":{{"role":"user","content":"What is 2+2?"}}}}"#
        );
        let assistant = format!(
            r#"{{"type":"assistant","sessionId":"{session_id}","version":"2.1.220","isSidechain":false,"uuid":"371322ea-59ba-4e80-ae79-517443e58393","parentUuid":"eb0c8112-0074-4ffe-b0e2-af12c88f4aff","timestamp":"2026-09-14T09:33:47.814Z","message":{{"role":"assistant","content":[{{"type":"text","text":"The answer is 4."}}]}}}}"#
        );
        let system = format!(
            r#"{{"type":"system","sessionId":"{session_id}","version":"2.1.220","timestamp":"2026-09-14T09:33:47.818Z"}}"#
        );
        let snapshot = format!(
            r#"{{"type":"file-history-snapshot","sessionId":"{session_id}","version":"2.1.220","timestamp":"2026-09-14T09:33:47.356Z"}}"#
        );
        let attachment = format!(
            r#"{{"type":"attachment","sessionId":"{session_id}","version":"2.1.220","timestamp":"2026-09-14T09:33:47.355Z"}}"#
        );
        let mode = format!(
            r#"{{"type":"mode","sessionId":"{session_id}","version":"2.1.220","timestamp":"2026-09-14T09:33:47.300Z"}}"#
        );
        (user, assistant, system, snapshot, attachment, mode)
    }

    let expected = vec![
        ("user".to_string(), "What is 2+2?".to_string()),
        ("assistant".to_string(), "The answer is 4.".to_string()),
    ];

    for (label, completion_batch_first) in [
        ("submission-batch-first", false),
        ("completion-batch-first", true),
    ] {
        let root = tempfile::tempdir().expect("create Claude transcript fixture root");
        let session_id = "c1376c20-0000-4000-8000-00000000abcd";
        let (user, assistant, system, snapshot, attachment, mode) = transcript_lines(session_id);
        let submission = [snapshot, user, attachment.clone(), attachment];
        let completion = [assistant, system];
        let mut lines = vec![mode];
        if completion_batch_first {
            lines.extend(completion);
            lines.extend(submission);
        } else {
            lines.extend(submission);
            lines.extend(completion);
        }
        let mut contents = lines.join("\n");
        contents.push('\n');
        std::fs::write(root.path().join(format!("{session_id}.jsonl")), &contents)
            .expect("write Claude transcript fixture");

        let states = read_claude_session_states(root.path()).expect("read fixture transcript");
        assert_eq!(states.len(), 1, "{label}: one fixture transcript");
        assert_eq!(
            states[0].semantic_messages, expected,
            "{label}: the conversational order must come from the records, not the byte order"
        );
    }
}

// ===========================================================================
// Pinned-agent identity
// ===========================================================================
//
// Every live test in this file must drive the build this repo PINS, never some
// arbitrary agent that happens to sit on `PATH`. That intent is
// platform-neutral; only the available PROOF is not.
//
// * On Nix hosts the dev shell puts a content-addressed store output on `PATH`,
//   so the store path itself names the exact build
//   (`/nix/store/<hash>-<pname>-<version>/bin/<tool>`). Those assertions are
//   unchanged below.
// * Windows has no store. `scripts/windows-devenv/windows-diy-sync.ps1`
//   installs every pinned version under `<InstallRoot>/<agent>/<version>/` and
//   `scripts/windows-devenv/env.ps1` publishes those directories in
//   `AH_INSTALLED_<AGENT>_VERSIONS`. The default version is exposed on `PATH`
//   either as a byte-for-byte `Copy-Item` of the install's executable
//   (`Install-ExeShim`, used for claude / codex) or as a generated `.cmd`
//   launcher that `call`s `node "<abs js entry>" %*` (used for the npm agents,
//   gemini / qwen). So the Windows arms prove identity by CONTENT and by
//   INSTALL CONTAINMENT plus the build's own `--version` self-report, which is
//   at least as strict as a store-path shape check: a store PREFIX check only
//   says "this file sits under a directory whose name contains the version",
//   whereas a SHA-256 match says "this file IS that build, byte for byte".

/// Parse the `<key> = "<value>";` scalar pins declared in
/// `nix/agent-versions.nix`, returning the file that was read plus EVERY match
/// so callers can assert the pin is unique rather than silently taking the
/// first.
///
/// `nix/agent-versions.nix` is the one place this repo declares which build of
/// each agent it targets: the Nix package set evaluates it as `agentVersions.*`
/// and the Windows DIY sync mirrors it into
/// `scripts/windows-devenv/toolchain-versions.env`. Reading the file directly
/// keeps the assertion grounded in the pin on every platform, and needs no
/// `nix` binary to do it.
fn nix_agent_version_pins(key: &str) -> Result<(PathBuf, Vec<String>)> {
    let versions_path =
        acp_client_runs_scenario::version_matrix::workspace_root().join("nix/agent-versions.nix");
    let versions = std::fs::read_to_string(&versions_path)
        .with_context(|| format!("read agent version pins {}", versions_path.display()))?;
    let pins = versions
        .lines()
        .filter_map(|line| {
            let (name, value) = line.trim().split_once('=')?;
            (name.trim() == key)
                .then(|| value.trim().trim_end_matches(';').trim().trim_matches('"').to_string())
        })
        .collect::<Vec<_>>();
    Ok((versions_path, pins))
}

/// The single, uniquely declared `<key>` pin from `nix/agent-versions.nix`.
fn unique_nix_agent_version_pin(key: &str, log: &PersistentTestLog) -> Result<String> {
    let (versions_path, pins) = nix_agent_version_pins(key)?;
    log.append(format!(
        "nix_version_pin_path={}\nnix_version_pin_key={key}\nnix_version_pins={pins:?}",
        versions_path.display()
    ))?;
    anyhow::ensure!(
        pins.len() == 1 && !pins[0].is_empty(),
        "{key} in {} was not a unique non-empty pin: {pins:?}; {}",
        versions_path.display(),
        log.failure_hint()
    );
    Ok(pins.into_iter().next().expect("validated exactly one pin"))
}

/// Copilot's dev-shell build is pinned differently per host, exactly like
/// Gemini's: a Nix shell serves `pkgs.github-copilot-cli` from the pinned
/// nixpkgs, while the Windows DIY sync installs the `copilot-default` pin from
/// `nix/agent-versions.nix`. Both arms are a hard pin — neither accepts
/// "whatever is on PATH" — and reading the Windows arm out of the repo's own pin
/// file makes an install that has drifted (or SELF-UPDATED in place, which is
/// what Copilot's auto-updater does) a visible failure rather than a silently
/// different build behind a version-pinned test.
#[cfg(unix)]
const VERIFIED_COPILOT_VERSION: &str = "1.0.40";

#[cfg(unix)]
fn pinned_copilot_version(_log: &PersistentTestLog) -> Result<String> {
    Ok(VERIFIED_COPILOT_VERSION.to_string())
}

#[cfg(windows)]
fn pinned_copilot_version(log: &PersistentTestLog) -> Result<String> {
    unique_nix_agent_version_pin("copilot-default", log)
}

/// Windows: the DIY-sync install directory holding `version` of `agent`, taken
/// from the semicolon-joined list `env_var` published by
/// `scripts/windows-devenv/env.ps1`.
///
/// An unset/empty list is a hard failure rather than a skip: the pinned install
/// is a prerequisite this host can actually provide, so the right response is to
/// provision it (enter the DIY dev shell / re-run the sync), not to quietly
/// stop asserting.
#[cfg(windows)]
fn pinned_install_dir(
    env_var: &str,
    agent: &str,
    version: &str,
    log: &PersistentTestLog,
) -> Result<PathBuf> {
    let published = std::env::var(env_var).unwrap_or_default();
    let entries = published
        .split(';')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    log.append(format!(
        "pinned_install_env={env_var}\npinned_install_agent={agent}\n\
         pinned_install_version={version}\npinned_install_entries={entries:?}"
    ))?;
    anyhow::ensure!(
        !entries.is_empty(),
        "{env_var} is unset or empty, so the pinned {agent} {version} install cannot be located. \
         Enter the Windows DIY dev shell (./env.ps1 republishes {env_var}) or run \
         scripts\\windows-devenv\\windows-diy-sync.ps1 to install it; {}",
        log.failure_hint()
    );
    let matched = entries
        .iter()
        .filter(|entry| entry.file_name().and_then(|name| name.to_str()) == Some(version))
        .collect::<Vec<_>>();
    anyhow::ensure!(
        matched.len() == 1 && matched[0].is_dir(),
        "{env_var} does not publish exactly one existing install directory for the pinned {agent} \
         {version}: {matched:?}. Align the DIY_* version list in \
         scripts\\windows-devenv\\toolchain-versions.env with nix/agent-versions.nix and re-run \
         scripts\\windows-devenv\\windows-diy-sync.ps1; {}",
        log.failure_hint()
    );
    dunce::canonicalize(matched[0])
        .with_context(|| format!("canonicalize pinned install dir {}", matched[0].display()))
}

/// Windows: SHA-256 of a file's contents, hex-encoded.
#[cfg(windows)]
fn sha256_file(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path)
        .with_context(|| format!("read {} for content identity", path.display()))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

/// Windows: prove the image a `PATH` lookup resolved is byte-identical to the
/// executable inside the pinned version's DIY install directory.
///
/// This is the Windows counterpart of the Nix arm's store-path assertion, and a
/// strictly stronger statement: it identifies the file by CONTENT rather than by
/// the shape of the directory it happens to live in.
#[cfg(windows)]
fn assert_windows_path_image_is_pinned_install(
    agent: &str,
    tool: &str,
    env_var: &str,
    version: &str,
    image: &Path,
    log: &PersistentTestLog,
) -> Result<()> {
    let install_dir = pinned_install_dir(env_var, agent, version, log)?;
    // Resolve through THE shared version-matrix resolver so this arm can never
    // fall behind the DIY-sync install layouts the record/resume/native-TUI
    // matrices already handle.
    let pinned = acp_client_runs_scenario::version_matrix::resolve_agent_launch_in_install(
        &install_dir,
        tool,
    )
    .with_context(|| {
        format!(
            "resolve the pinned {agent} {version} executable under {}",
            install_dir.display()
        )
    })?;
    let pinned_image = dunce::canonicalize(pinned.single_program_path()).with_context(|| {
        format!(
            "canonicalize pinned {agent} {version} image {}",
            pinned.single_program_path().display()
        )
    })?;
    let image_digest = sha256_file(image)?;
    let pinned_digest = sha256_file(&pinned_image)?;
    log.append(format!(
        "windows_pinned_install_dir={}\nwindows_pinned_image={}\nwindows_path_image={}\n\
         windows_path_image_sha256={image_digest}\nwindows_pinned_image_sha256={pinned_digest}",
        install_dir.display(),
        pinned_image.display(),
        image.display()
    ))?;
    anyhow::ensure!(
        image_digest == pinned_digest,
        "{agent} on PATH is not the pinned {version} build: {} (sha256 {image_digest}) is not \
         byte-identical to the pinned install image {} (sha256 {pinned_digest}). Re-run \
         scripts\\windows-devenv\\windows-diy-sync.ps1 so the PATH shim is refreshed from the \
         pinned install; {}",
        image.display(),
        pinned_image.display(),
        log.failure_hint()
    );
    Ok(())
}

/// Windows: prove a launch resolved inside a pinned install directory really
/// BINDS to that build, both structurally and behaviourally.
///
/// 1. **Structural.** The image that will execute — the JS entry for an npm
///    node-wrap, the binary itself for a native install — must live inside the
///    pinned install directory. The harness embeds that absolute path in the
///    launch it spawns, so no `PATH` lookup sits between the pin and the
///    process, which makes containment decisive about which files run.
/// 2. **Behavioural.** `<launch> --version` must report exactly `version`.
///
/// Mirrors `prove_pinned_launch_binds` in `tests/matrix_native_tui.rs`, which
/// pins the same DIY installs for the native-TUI question matrix. Unlike that
/// one, no "is `--version` install-discriminating?" fallback is needed here:
/// gemini and qwen are npm installs whose JS entry prints its own package
/// version, so a disagreement is always a real mis-bind.
#[cfg(windows)]
fn assert_windows_pinned_launch_binds(
    agent: &str,
    version: &str,
    install_dir: &Path,
    launch: &ResolvedAgentLaunch,
    log: &PersistentTestLog,
) -> Result<()> {
    let image = launch.single_program_path();
    let canonical_image = dunce::canonicalize(image)
        .with_context(|| format!("canonicalize pinned {agent} image {}", image.display()))?;
    let reported = acp_client_runs_scenario::version_matrix::probe_launch_version(launch);
    log.append(format!(
        "windows_pinned_launch_agent={agent}\nwindows_pinned_launch_version={version}\n\
         windows_pinned_launch={}\nwindows_pinned_launch_image={}\n\
         windows_pinned_install_dir={}\nwindows_pinned_launch_reported={reported:?}",
        launch.describe(),
        canonical_image.display(),
        install_dir.display()
    ))?;
    anyhow::ensure!(
        canonical_image.starts_with(install_dir),
        "pinned {agent} {version} launch `{}` would run {}, which is OUTSIDE the pinned install \
         dir {} — the test would exercise a different build than it reports; {}",
        launch.describe(),
        canonical_image.display(),
        install_dir.display(),
        log.failure_hint()
    );
    anyhow::ensure!(
        reported.as_deref() == Some(version),
        "pinned {agent} launch `{}` reported version {reported:?}, not the pinned {version}; {}",
        launch.describe(),
        log.failure_hint()
    );
    Ok(())
}

/// Windows: prove the `<tool>` a `PATH` lookup resolves is the SAME pinned build
/// the test drives, so a live test can never pass while the dev shell's default
/// agent is a different version. This is the Windows counterpart of the Nix
/// arm's `which(<tool>) == <the pinned store path>` equality.
///
/// The DIY sync exposes npm agents through a generated `.cmd` launcher that
/// `call`s `node "<abs js entry>" %*`, so the `PATH` entry NAMES the pinned
/// image rather than being it. Both shapes are accepted, and nothing else is.
#[cfg(windows)]
fn assert_windows_path_tool_is_pinned_launch(
    agent: &str,
    tool: &str,
    version: &str,
    launch: &ResolvedAgentLaunch,
    log: &PersistentTestLog,
) -> Result<()> {
    let resolved = which::which(tool)
        .with_context(|| format!("resolve packaged {agent} ({tool}) from PATH"))?;
    let canonical_resolved = dunce::canonicalize(&resolved)
        .with_context(|| format!("canonicalize PATH {tool} {}", resolved.display()))?;
    let pinned_image = dunce::canonicalize(launch.single_program_path())?;
    // A launcher shim is text; a native executable is not valid UTF-8 and reads
    // back as an empty string, which correctly fails the "names it" branch and
    // leaves the identity branch to decide. Windows paths are case-insensitive,
    // so the two spellings (one written by the sync, one produced by
    // `dunce::canonicalize`) are compared case-folded — that is path equality on
    // this platform, not a loosened match.
    let launcher_text = std::fs::read_to_string(&canonical_resolved).unwrap_or_default();
    let names_pinned_image = launcher_text
        .to_lowercase()
        .contains(&pinned_image.to_string_lossy().to_lowercase());
    log.append(format!(
        "windows_path_tool={tool}\nwindows_path_resolved={}\nwindows_pinned_image={}\n\
         windows_path_launcher_names_pinned_image={names_pinned_image}",
        canonical_resolved.display(),
        pinned_image.display()
    ))?;
    anyhow::ensure!(
        canonical_resolved == pinned_image || names_pinned_image,
        "{agent} on PATH ({}) is neither the pinned {version} image {} nor a launcher that runs \
         it, so the dev shell's default {tool} is a different build than this test pins. Align \
         scripts\\windows-devenv\\toolchain-versions.env with nix/agent-versions.nix and re-run \
         scripts\\windows-devenv\\windows-diy-sync.ps1; {}",
        canonical_resolved.display(),
        pinned_image.display(),
        log.failure_hint()
    );
    Ok(())
}

/// Nix hosts: the packaged Claude on `PATH` must be the pinned store output.
#[cfg(unix)]
fn assert_claude_path_image_is_pinned(
    version: &str,
    image: &Path,
    log: &PersistentTestLog,
) -> Result<()> {
    let expected_store_suffix = format!("-claude-code-{version}/bin/claude");
    let image_text = image.to_string_lossy();
    anyhow::ensure!(
        image.starts_with("/nix/store") && image_text.contains(&expected_store_suffix),
        "Claude on PATH is not the uniquely pinned Nix package {version}: {}; {}",
        image.display(),
        log.failure_hint()
    );
    Ok(())
}

/// Windows: the packaged Claude on `PATH` must be byte-identical to the pinned
/// version's DIY install image.
#[cfg(windows)]
fn assert_claude_path_image_is_pinned(
    version: &str,
    image: &Path,
    log: &PersistentTestLog,
) -> Result<()> {
    assert_windows_path_image_is_pinned_install(
        "Claude",
        "claude",
        "AH_INSTALLED_CLAUDE_CODE_VERSIONS",
        version,
        image,
        log,
    )
}

fn current_claude_flake_pin(log: &PersistentTestLog) -> Result<String> {
    let pin = unique_nix_agent_version_pin("claude-code-default", log)?;
    let claude_path = which::which("claude").context("resolve packaged Claude from PATH")?;
    let canonical_claude_path = dunce::canonicalize(&claude_path).with_context(|| {
        format!(
            "canonicalize packaged Claude executable {}",
            claude_path.display()
        )
    })?;
    // Ask the resolved build what it is BEFORE asserting anything, so a failure
    // leaves the version evidence in the persistent log instead of an empty file.
    let output = std::process::Command::new(&canonical_claude_path)
        .arg("--version")
        .output()
        .context("run packaged Claude --version")?;
    let installed_version = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    log.append(format!(
        "claude_pin={pin}\nclaude_path={}\ncanonical_claude_path={}\n\
         installed_version={installed_version:?}",
        claude_path.display(),
        canonical_claude_path.display()
    ))?;
    assert_claude_path_image_is_pinned(&pin, &canonical_claude_path, log)?;
    anyhow::ensure!(
        output.status.success() && installed_version.split_whitespace().any(|word| word == pin),
        "installed packaged Claude did not match unique flake pin {pin:?}; {}",
        log.failure_hint()
    );
    Ok(pin)
}

fn assert_claude_messages_request(
    contents: &str,
    pinned_version: &str,
    log: &PersistentTestLog,
) -> Result<()> {
    let requests = contents
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(serde_json::from_str::<serde_json::Value>)
        .collect::<serde_json::Result<Vec<_>>>()?
        .into_iter()
        .filter(|record| record["type"] == "request")
        .collect::<Vec<_>>();
    let request_ids = requests
        .iter()
        .filter_map(|request| request["request_id"].as_str())
        .collect::<std::collections::BTreeSet<_>>();
    let mut requests_by_id = std::collections::BTreeMap::<&str, Vec<serde_json::Value>>::new();
    for request in &requests {
        let request_id = request["request_id"]
            .as_str()
            .context("Claude proxy request omitted request_id")?;
        let mut canonical = request.clone();
        canonical
            .as_object_mut()
            .context("Claude proxy request record was not an object")?
            .remove("timestamp")
            .context("Claude proxy request record omitted capture timestamp")?;
        requests_by_id.entry(request_id).or_default().push(canonical);
    }
    log.append(format!(
        "parsed_claude_proxy_requests={requests:#?}\nrequest_ids={request_ids:#?}\n\
         requests_by_id={requests_by_id:#?}"
    ))?;

    let common_contract = |request: &serde_json::Value| {
        request["method"] == "POST"
            && request["path"] == "/v1/messages"
            && request["client_format"] == "Anthropic"
            && request["agent"] == "claude-code"
            && request["version"] == pinned_version
            && request["wire"] == "chat"
            && request["api_key"] == "test-session"
            && request["body"]["model"] == CLAUDE_NATIVE_SMOKE_MODEL
            && request["body"]["max_tokens"] == 32_000
            && request["body"]["stream"] == true
    };
    let title_requests = requests
        .iter()
        .filter(|request| {
            request["body"]["output_config"]["format"]["type"] == "json_schema"
                && request["body"]["output_config"]["format"]["schema"]["required"]
                    .as_array()
                    .is_some_and(|required| required.len() == 1 && required[0] == "title")
                && request["body"]["tools"].as_array().is_some_and(Vec::is_empty)
                && request["body"]["messages"].as_array().is_some_and(|messages| {
                    messages.iter().any(|message| {
                        message["role"] == "user"
                            && message["content"].as_array().is_some_and(|parts| {
                                parts.iter().any(|part| {
                                    part["type"] == "text"
                                        && part["text"].as_str().is_some_and(|text| {
                                            text.contains("<session>\nWhat is 2+2?\n</session>")
                                                && text.contains("Write the title")
                                        })
                                })
                            })
                    })
                })
        })
        .collect::<Vec<_>>();
    let turn_requests = requests
        .iter()
        .filter(|request| {
            request["body"]["output_config"]["format"].is_null()
                && request["body"]["tools"].as_array().is_some_and(|tools| !tools.is_empty())
                && request["body"]["messages"].as_array().is_some_and(|messages| {
                    messages.iter().any(|message| {
                        message["role"] == "user"
                            && (message["content"] == "What is 2+2?"
                                || message["content"].as_array().is_some_and(|parts| {
                                    parts.iter().any(|part| {
                                        part["type"] == "text" && part["text"] == "What is 2+2?"
                                    })
                                }))
                    })
                })
        })
        .collect::<Vec<_>>();
    anyhow::ensure!(
        requests.len() == 4
            && request_ids.len() == 2
            && requests.iter().all(common_contract)
            && requests_by_id
                .values()
                .all(|pair| { pair.len() == 2 && pair.windows(2).all(|rows| rows[0] == rows[1]) })
            && title_requests.len() == 2
            && title_requests[0]["request_id"] == title_requests[1]["request_id"]
            && turn_requests.len() == 2
            && turn_requests[0]["request_id"] == turn_requests[1]["request_id"]
            && title_requests[0]["request_id"] != turn_requests[0]["request_id"],
        "packaged Claude did not send exactly one title bootstrap and one semantic Messages \
         request, each as one identical observation/playback pair with no retry IDs; {}",
        log.failure_hint()
    );
    Ok(())
}

fn assert_current_claude_session(
    states: &[ClaudeSessionState],
    workspace: &Path,
    pinned_version: &str,
    log: &PersistentTestLog,
) -> Result<()> {
    log.append(format!(
        "claude_workspace={}\nclaude_session_states={states:#?}",
        workspace.display()
    ))?;
    anyhow::ensure!(
        states.len() == 1,
        "packaged Claude did not create exactly one isolated main transcript; {}",
        log.failure_hint()
    );
    let state = &states[0];
    let session_root = dunce::canonicalize(workspace)?.join(".claude/projects");
    anyhow::ensure!(
        state.path.starts_with(&session_root)
            && state.path.file_stem().and_then(|name| name.to_str())
                == Some(state.session_id.as_str())
            && state.version == pinned_version
            && state.semantic_messages
                == vec![
                    ("user".to_string(), "What is 2+2?".to_string()),
                    ("assistant".to_string(), "The answer is 4.".to_string()),
                ]
            && state.bootstrap_record_types.iter().any(|kind| kind == "mode")
            && state.bootstrap_record_types.iter().any(|kind| kind == "system"),
        "unexpected current Claude transcript identity, version, artifacts, or semantic turn; {}",
        log.failure_hint()
    );
    Ok(())
}

/// Nix hosts: the Gemini on `PATH` must be the exact `pkgs.gemini-cli` store
/// output the dev shell ships (see [`VERIFIED_GEMINI_BINARY`]).
#[cfg(unix)]
fn current_packaged_gemini(log: &PersistentTestLog) -> Result<PinnedGeminiPackage> {
    let resolved = which::which("gemini").context("resolve packaged Gemini from PATH")?;
    let canonical = dunce::canonicalize(&resolved)
        .with_context(|| format!("canonicalize packaged Gemini {}", resolved.display()))?;
    let output = std::process::Command::new(&canonical)
        .arg("--version")
        .output()
        .context("run packaged Gemini --version")?;
    let version_output = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    log.append(format!(
        "gemini_resolved={}\ngemini_canonical={}\nexpected_store_path={VERIFIED_GEMINI_BINARY:?}\n\
         gemini_version_status={}\ngemini_version_output={version_output:?}",
        resolved.display(),
        canonical.display(),
        output.status
    ))?;
    anyhow::ensure!(
        canonical == Path::new(VERIFIED_GEMINI_BINARY)
            && canonical.is_file()
            && output.status.success()
            && version_output.trim() == VERIFIED_GEMINI_VERSION,
        "Gemini on PATH was not the exact Nix-managed {VERIFIED_GEMINI_VERSION} package; {}",
        log.failure_hint()
    );
    Ok(PinnedGeminiPackage {
        version: VERIFIED_GEMINI_VERSION.to_string(),
        launch: ResolvedAgentLaunch::native(canonical),
        // 0.40.1 predates the flash-model rewrite; the selection reaches the
        // wire verbatim. See `PinnedGeminiPackage::wire_model`.
        wire_model: GEMINI_NATIVE_SMOKE_MODEL,
    })
}

/// Windows: there is no `/nix/store` and no `pkgs.gemini-cli`. The DIY sync
/// installs the `gemini-default` pin from `nix/agent-versions.nix` under
/// `<InstallRoot>/gemini/<version>/` as an npm package, so identity is proven
/// the equivalent way: the launch resolves inside the pinned install directory,
/// reports exactly the pinned version, and is the same build the dev shell's
/// `gemini` on `PATH` runs.
#[cfg(windows)]
fn current_packaged_gemini(log: &PersistentTestLog) -> Result<PinnedGeminiPackage> {
    let version = unique_nix_agent_version_pin("gemini-default", log)?;
    let install_dir = pinned_install_dir("AH_INSTALLED_GEMINI_VERSIONS", "Gemini", &version, log)?;
    let launch = acp_client_runs_scenario::version_matrix::resolve_agent_launch_in_install(
        &install_dir,
        "gemini",
    )
    .with_context(|| {
        format!(
            "resolve the pinned Gemini {version} launch under {}",
            install_dir.display()
        )
    })?;
    assert_windows_pinned_launch_binds("Gemini", &version, &install_dir, &launch, log)?;
    assert_windows_path_tool_is_pinned_launch("Gemini", "gemini", &version, &launch, log)?;
    // The `gemini-default` pin is 0.50.0, whose `resolveModel()` rewrites the
    // pinned flash selection on the wire. See `PinnedGeminiPackage::wire_model`.
    let wire_model = "gemini-3.5-flash";
    Ok(PinnedGeminiPackage {
        version,
        launch,
        wire_model,
    })
}

fn gemini_value_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Object(_) => value
            .get("text")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string(),
        serde_json::Value::Array(parts) => {
            parts.iter().map(gemini_value_text).collect::<Vec<_>>().join("")
        }
        _ => String::new(),
    }
}

fn read_current_gemini_session_states(workspace: &Path) -> Result<Vec<GeminiSessionState>> {
    let canonical_workspace = dunce::canonicalize(workspace)?;
    let gemini_dir = canonical_workspace.join(".gemini");
    let registry_path = gemini_dir.join("projects.json");
    let registry_metadata = std::fs::symlink_metadata(&registry_path).with_context(|| {
        format!(
            "inspect Gemini project registry {}",
            registry_path.display()
        )
    })?;
    anyhow::ensure!(
        registry_metadata.is_file() && !registry_metadata.file_type().is_symlink(),
        "Gemini project registry was not a real file: {}",
        registry_path.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        anyhow::ensure!(
            registry_metadata.nlink() == 1,
            "Gemini project registry was hard-linked: {}",
            registry_path.display()
        );
    }
    let registry: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&registry_path)?)?;
    let projects = registry
        .get("projects")
        .and_then(serde_json::Value::as_object)
        .context("Gemini project registry omitted projects object")?;
    // Gemini keys its registry (and writes its `.project_root` marker) through
    // `ProjectRegistry.normalizePath()`, which CASE-FOLDS the absolute path on
    // Windows. Looking the workspace up with the real-cased canonical spelling
    // misses there and reports "Gemini registry omitted the canonical
    // workspace" — see `ah_agents::gemini::gemini_project_key`.
    let workspace_key = ah_agents::gemini::gemini_project_key(&canonical_workspace);
    let workspace_key = workspace_key.as_str();
    let project_slug = projects
        .get(workspace_key)
        .and_then(serde_json::Value::as_str)
        .context("Gemini registry omitted the canonical workspace")?
        .to_string();
    anyhow::ensure!(
        projects.len() == 1
            && !project_slug.is_empty()
            && project_slug
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'),
        "Gemini registry did not own exactly one valid canonical project: {registry:#?}"
    );

    let project_dir = gemini_dir.join("tmp").join(&project_slug);
    let project_metadata = std::fs::symlink_metadata(&project_dir)?;
    anyhow::ensure!(
        project_metadata.is_dir()
            && !project_metadata.file_type().is_symlink()
            && dunce::canonicalize(&project_dir)? == project_dir,
        "Gemini project directory was not an owned real directory: {}",
        project_dir.display()
    );
    let marker_path = project_dir.join(".project_root");
    let marker_metadata = std::fs::symlink_metadata(&marker_path)?;
    anyhow::ensure!(
        marker_metadata.is_file() && !marker_metadata.file_type().is_symlink(),
        "Gemini project marker was not a real file: {}",
        marker_path.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        anyhow::ensure!(
            marker_metadata.nlink() == 1,
            "Gemini project marker was hard-linked: {}",
            marker_path.display()
        );
    }
    let project_marker = std::fs::read_to_string(&marker_path)?;
    anyhow::ensure!(
        project_marker.trim() == workspace_key,
        "Gemini project marker did not own the canonical workspace"
    );

    let chats = project_dir.join("chats");
    let chats_metadata = std::fs::symlink_metadata(&chats)?;
    anyhow::ensure!(
        chats_metadata.is_dir()
            && !chats_metadata.file_type().is_symlink()
            && dunce::canonicalize(&chats)? == chats,
        "Gemini chats directory was not an owned real directory: {}",
        chats.display()
    );
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(&chats)? {
        let entry = entry?;
        let path = entry.path();
        let file_name = entry.file_name();
        let file_name = file_name.to_string_lossy();
        if file_name.starts_with("session-") && file_name.ends_with(".jsonl") {
            anyhow::ensure!(
                entry.file_type()?.is_file(),
                "Gemini session candidate was not a real file: {}",
                path.display()
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                anyhow::ensure!(
                    entry.metadata()?.nlink() == 1,
                    "Gemini session candidate was hard-linked: {}",
                    path.display()
                );
            }
            paths.push(path);
        }
    }
    paths.sort();

    paths
        .into_iter()
        .map(|path| {
            let contents = std::fs::read_to_string(&path)?;
            anyhow::ensure!(
                contents.ends_with('\n'),
                "Gemini transcript had an incomplete trailing record: {}",
                path.display()
            );
            let mut lines = contents.lines();
            let metadata: serde_json::Value =
                serde_json::from_str(lines.next().context("Gemini transcript omitted metadata")?)?;
            let mut semantic_messages = Vec::new();
            let mut metadata_updates = Vec::new();
            for (line_index, line) in lines.enumerate() {
                let record: serde_json::Value = serde_json::from_str(line).with_context(|| {
                    format!(
                        "parse Gemini transcript {}:{}",
                        path.display(),
                        line_index + 2
                    )
                })?;
                if let Some(update) = record.get("$set") {
                    metadata_updates.push(update.clone());
                    continue;
                }
                match record.get("type").and_then(serde_json::Value::as_str) {
                    Some(kind @ ("user" | "gemini")) => {
                        let text = record.get("content").map(gemini_value_text).unwrap_or_default();
                        if !text.is_empty() {
                            semantic_messages.push((kind.to_string(), text));
                        }
                    }
                    Some("info" | "warning" | "error") => {}
                    other => anyhow::bail!(
                        "unexpected Gemini transcript record type {other:?} in {}",
                        path.display()
                    ),
                }
            }
            Ok(GeminiSessionState {
                path,
                project_slug: project_slug.clone(),
                project_marker: project_marker.trim().to_string(),
                metadata,
                semantic_messages,
                metadata_updates,
                contents,
            })
        })
        .collect()
}

fn assert_current_gemini_session(
    states: &[GeminiSessionState],
    workspace: &Path,
    log: &PersistentTestLog,
) -> Result<()> {
    log.append(format!(
        "gemini_workspace={}\ngemini_session_states={states:#?}",
        workspace.display()
    ))?;
    anyhow::ensure!(
        states.len() == 1,
        "packaged Gemini did not create exactly one owned main transcript; {}",
        log.failure_hint()
    );
    let state = &states[0];
    let canonical_workspace = dunce::canonicalize(workspace)?;
    let workspace_text = canonical_workspace
        .to_str()
        .context("canonical Gemini workspace was not UTF-8")?;
    // Two DIFFERENT spellings of the same workspace, and they must not be
    // swapped. `projectHash` is `sha256(Storage.getProjectRoot())` over the
    // UN-normalized cwd, i.e. the real-cased path; the `.project_root` marker is
    // written through `ProjectRegistry.normalizePath()`, which case-folds on
    // Windows. See `ah_agents::gemini::gemini_project_key`.
    let expected_hash = format!("{:x}", Sha256::digest(workspace_text.as_bytes()));
    let expected_marker = ah_agents::gemini::gemini_project_key(&canonical_workspace);
    let session_id = state
        .metadata
        .get("sessionId")
        .and_then(serde_json::Value::as_str)
        .context("Gemini transcript metadata omitted sessionId")?;
    let session_uuid = Uuid::parse_str(session_id)?;
    let file_name = state
        .path
        .file_name()
        .and_then(|name| name.to_str())
        .context("Gemini transcript filename was not UTF-8")?;
    anyhow::ensure!(
        state.path.starts_with(canonical_workspace.join(".gemini/tmp"))
            && !state.project_slug.is_empty()
            && state.project_marker == expected_marker
            && state.metadata["projectHash"] == expected_hash
            && state.metadata["kind"] == "main"
            && file_name.starts_with("session-")
            && file_name.ends_with(&format!("-{}.jsonl", &session_uuid.to_string()[..8]))
            && state.semantic_messages
                == vec![
                    ("user".to_string(), "What is 2+2?".to_string()),
                    ("gemini".to_string(), "The answer is 4.".to_string()),
                ]
            && state.contents.ends_with('\n')
            && !state.metadata_updates.is_empty()
            && state.metadata_updates.iter().all(|update| update
                .get("lastUpdated")
                .and_then(serde_json::Value::as_str)
                .is_some()),
        "unexpected Gemini registry, marker, session identity, or semantic turn; {}",
        log.failure_hint()
    );
    Ok(())
}

/// `expected_version` is the version [`current_packaged_gemini`] PROVED the
/// driven build to be — not a constant — because the pinned Gemini differs by
/// host (nixpkgs' `gemini-cli` on Nix, the `gemini-default` pin on Windows).
/// The proxy records whatever `<launch> --version` reported, so this still
/// pins the trace to one exact build.
fn assert_gemini_normalized_provider_request(
    contents: &str,
    expected_version: &str,
    expected_wire_model: &str,
    log: &PersistentTestLog,
) -> Result<()> {
    let requests = contents
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(serde_json::from_str::<serde_json::Value>)
        .collect::<serde_json::Result<Vec<_>>>()?
        .into_iter()
        .filter(|record| record["type"] == "request")
        .collect::<Vec<_>>();
    let request_ids = requests
        .iter()
        .filter_map(|request| request["request_id"].as_str())
        .collect::<std::collections::BTreeSet<_>>();
    let canonical_requests = requests
        .iter()
        .cloned()
        .map(|mut request| {
            request
                .as_object_mut()
                .context("Gemini request record was not an object")?
                .remove("timestamp")
                .context("Gemini request record omitted capture timestamp")?;
            Ok(request)
        })
        .collect::<Result<Vec<_>>>()?;
    log.append(format!(
        "parsed_gemini_proxy_requests={requests:#?}\nrequest_ids={request_ids:#?}\n\
         canonical_gemini_requests={canonical_requests:#?}"
    ))?;
    anyhow::ensure!(
        requests.len() == 2
            && request_ids.len() == 1
            && canonical_requests[0] == canonical_requests[1]
            && requests.iter().all(|request| {
                let body = &request["body"];
                request["agent"] == "gemini-cli"
                    && request["version"] == expected_version
                    && request["wire"] == "chat"
                    && request["method"] == "POST"
                    && request["path"] == "/v1/chat/completions"
                    && request["client_format"] == "OpenAI"
                    && request["scenario"] == "unknown"
                    && request["api_key"] == "test-session"
                    && body["model"] == expected_wire_model
                    && body.as_object().is_some_and(|body| {
                        let keys = body
                            .keys()
                            .map(String::as_str)
                            .collect::<std::collections::BTreeSet<_>>();
                        keys == std::collections::BTreeSet::from(["messages", "model", "tools"])
                    })
                    && body["messages"].as_array().is_some_and(|messages| {
                        messages.len() == 3
                            && messages[0]["role"] == "system"
                            && messages[1]["role"] == "user"
                            && messages[2]
                                == serde_json::json!({
                                    "role": "user",
                                    "content": "What is 2+2?"
                                })
                    })
                    && body["tools"].as_array().is_some_and(|tools| {
                        !tools.is_empty()
                            && tools.iter().all(|tool| {
                                tool["type"] == "function"
                                    && tool["function"]["name"]
                                        .as_str()
                                        .is_some_and(|name| !name.is_empty())
                            })
                    })
                    && request["tools"] == body["tools"]
            }),
        "packaged Gemini did not produce exactly one duplicated normalized playback request with the exact local contract; {}",
        log.failure_hint()
    );
    Ok(())
}

fn assert_gemini_native_provider_route(contents: &str, log: &PersistentTestLog) -> Result<()> {
    let native_generate_content_requests = contents
        .lines()
        .filter(|line| line.contains("Received Gemini GenerateContent request"))
        .count();
    log.append(format!(
        "gemini_proxy_process_log={contents:?}\n\
         native_generate_content_requests={native_generate_content_requests}"
    ))?;
    anyhow::ensure!(
        native_generate_content_requests == 1,
        "packaged Gemini did not reach exactly one native GenerateContent handler; {}",
        log.failure_hint()
    );
    Ok(())
}

/// Run `nix` in the workspace root. Nix-host only: there is no `nix` on Windows,
/// where [`current_packaged_qwen`] proves the same pin without it.
#[cfg(unix)]
fn run_nix(
    workspace_root: &Path,
    arguments: &[String],
    description: &str,
    log: &PersistentTestLog,
) -> Result<String> {
    let output = std::process::Command::new("nix")
        .args(arguments)
        .current_dir(workspace_root)
        .output()
        .with_context(|| format!("{description}: run nix"))?;
    let stdout = String::from_utf8(output.stdout).context("Nix stdout was not UTF-8")?;
    let stderr = String::from_utf8(output.stderr).context("Nix stderr was not UTF-8")?;
    log.append(format!(
        "nix_description={description}\nnix_arguments={arguments:?}\n\
         nix_status={}\nnix_stdout={stdout:?}\nnix_stderr={stderr:?}",
        output.status
    ))?;
    anyhow::ensure!(
        output.status.success(),
        "{description} failed; {}",
        log.failure_hint()
    );
    Ok(stdout)
}

/// Nix hosts: build the flake's default Qwen package and prove the flake's own
/// agent set selects exactly it.
#[cfg(unix)]
fn current_packaged_qwen(log: &PersistentTestLog) -> Result<PinnedQwenPackage> {
    let workspace_root = acp_client_runs_scenario::version_matrix::workspace_root();
    let system = run_nix(
        &workspace_root,
        &[
            "eval".to_string(),
            "--raw".to_string(),
            "--impure".to_string(),
            "--expr".to_string(),
            "builtins.currentSystem".to_string(),
        ],
        "resolve the current Nix system",
        log,
    )?;
    let system = system.trim();
    anyhow::ensure!(!system.is_empty(), "Nix returned an empty current system");
    let package_set = format!(".#legacyPackages.{system}");
    let version = run_nix(
        &workspace_root,
        &[
            "eval".to_string(),
            "--raw".to_string(),
            format!("{package_set}.agentVersions.qwen-default"),
        ],
        "evaluate the flake's default Qwen version",
        log,
    )?;
    let version = version.trim().to_owned();
    anyhow::ensure!(!version.is_empty(), "flake Qwen default version was empty");
    let built = run_nix(
        &workspace_root,
        &[
            "build".to_string(),
            "--no-link".to_string(),
            "--print-out-paths".to_string(),
            format!("{package_set}.qwen-default-package"),
        ],
        "build the flake's default Qwen package",
        log,
    )?;
    let built_paths = built.lines().filter(|line| !line.is_empty()).collect::<Vec<_>>();
    anyhow::ensure!(
        built_paths.len() == 1,
        "default Qwen build returned ambiguous outputs: {built_paths:?}; {}",
        log.failure_hint()
    );
    let out_path = PathBuf::from(built_paths[0]);
    let review_json = run_nix(
        &workspace_root,
        &[
            "eval".to_string(),
            "--json".to_string(),
            format!("{package_set}.reviewCodingAgents"),
            "--apply".to_string(),
            "agents: map (agent: agent.outPath) agents".to_string(),
        ],
        "evaluate reviewCodingAgents output paths",
        log,
    )?;
    let review_paths: Vec<String> =
        serde_json::from_str(&review_json).context("parse reviewCodingAgents output paths")?;
    let qwen_review_paths = review_paths
        .iter()
        .filter(|path| path.contains("-qwen-code-"))
        .collect::<Vec<_>>();
    anyhow::ensure!(
        qwen_review_paths == [out_path.to_string_lossy().as_ref()],
        "reviewCodingAgents did not select exactly the flake-default Qwen output: \
         default={} review_qwen={qwen_review_paths:?}; {}",
        out_path.display(),
        log.failure_hint()
    );

    let binary = out_path.join("bin/qwen");
    let metadata = std::fs::symlink_metadata(&binary)
        .with_context(|| format!("inspect flake-built Qwen executable {}", binary.display()))?;
    anyhow::ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink(),
        "flake-built Qwen executable was not a real file: {}; {}",
        binary.display(),
        log.failure_hint()
    );
    let output = std::process::Command::new(&binary)
        .arg("--version")
        .output()
        .context("run flake-built Qwen --version")?;
    let version_output = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let path_qwen = which::which("qwen").ok().and_then(|path| dunce::canonicalize(path).ok());
    log.append(format!(
        "qwen_flake_version={version}\nqwen_flake_output={}\nqwen_binary={}\n\
         qwen_path_diagnostic={path_qwen:?}\nqwen_version_status={}\n\
         qwen_version_output={version_output:?}",
        out_path.display(),
        binary.display(),
        output.status
    ))?;
    anyhow::ensure!(
        output.status.success() && version_output.trim() == version,
        "flake-built Qwen did not report the flake-default version {version:?}; {}",
        log.failure_hint()
    );
    Ok(PinnedQwenPackage {
        version,
        out_path,
        launch: ResolvedAgentLaunch::native(binary),
    })
}

/// Windows: there is no `nix` to evaluate the flake with, but the flake's
/// `agentVersions.qwen-default` attribute IS `nix/agent-versions.nix` — the same
/// file the DIY sync mirrors — so the pin is read from the identical source of
/// truth rather than approximated. Identity is then proven exactly as the Nix
/// arm proves it: the launch resolves inside the pinned install directory, that
/// build reports the pinned version, and the dev shell's `qwen` on `PATH` is the
/// same build.
///
/// The one assertion with no Windows counterpart is the `reviewCodingAgents`
/// check above, which is a statement about the FLAKE's package set (that its
/// agent bundle selects exactly the default Qwen output) rather than about the
/// build this test drives. It is a Nix-only invariant with a Nix-only home; the
/// substance of the enclosing tests — a real Qwen under a PTY, its owned
/// transcript, and its provider trace — runs here in full.
#[cfg(windows)]
fn current_packaged_qwen(log: &PersistentTestLog) -> Result<PinnedQwenPackage> {
    let version = unique_nix_agent_version_pin("qwen-default", log)?;
    let install_dir = pinned_install_dir("AH_INSTALLED_QWEN_VERSIONS", "Qwen", &version, log)?;
    let launch = acp_client_runs_scenario::version_matrix::resolve_agent_launch_in_install(
        &install_dir,
        "qwen",
    )
    .with_context(|| {
        format!(
            "resolve the pinned Qwen {version} launch under {}",
            install_dir.display()
        )
    })?;
    assert_windows_pinned_launch_binds("Qwen", &version, &install_dir, &launch, log)?;
    assert_windows_path_tool_is_pinned_launch("Qwen", "qwen", &version, &launch, log)?;
    Ok(PinnedQwenPackage {
        version,
        out_path: install_dir,
        launch,
    })
}

fn write_hostile_qwen_parent_env(workspace: &Path) -> Result<()> {
    std::fs::write(
        workspace.join(".env"),
        "OPENAI_API_KEY=ambient-credential-must-not-load\n\
         OPENAI_BASE_URL=https://ambient.invalid/v1\n\
         OPENAI_MODEL=ambient-model\n\
         HTTPS_PROXY=https://ambient-proxy.invalid\n\
         NO_COLOR=1\n",
    )
    .with_context(|| format!("seed hostile Qwen parent .env in {}", workspace.display()))
}

fn qwen_project_slug(workspace: &Path) -> Result<String> {
    let workspace = workspace.to_str().context("canonical Qwen workspace was not UTF-8")?;
    #[cfg(windows)]
    let workspace = workspace.to_lowercase();
    #[cfg(not(windows))]
    let workspace = workspace.to_owned();
    Ok(workspace
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '-'
            }
        })
        .collect())
}

fn read_owned_qwen_file(path: &Path, limit: u64, description: &str) -> Result<Vec<u8>> {
    let before = std::fs::symlink_metadata(path)?;
    anyhow::ensure!(
        before.is_file() && !before.file_type().is_symlink() && before.len() <= limit,
        "Qwen {description} was linked, special, or over the read bound: {}",
        path.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        anyhow::ensure!(before.nlink() == 1, "Qwen {description} was hard-linked");
    }
    // The Windows arms below go through `GetFileInformationByHandle` rather
    // than `std::os::windows::fs::MetadataExt`. Those accessors are nightly-only
    // behind `windows_by_handle`
    // (<https://github.com/rust-lang/rust/issues/63010>) so they do not build on
    // stable, and they only carry a value for handle-derived `Metadata` — the
    // `symlink_metadata` values compared here would be `None` on both sides,
    // making the check vacuously true. See `windows_file_identity`.
    #[cfg(windows)]
    let before_identity = {
        use acp_client_runs_scenario::native_tui_harness::{
            windows_file_identity, windows_open_no_follow,
        };
        let handle = windows_open_no_follow(path)?;
        let identity = windows_file_identity(&handle)?;
        anyhow::ensure!(
            identity.number_of_links == 1,
            "Qwen {description} was hard-linked"
        );
        identity
    };

    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path).with_context(|| {
        format!(
            "open Qwen {description} without following links: {}",
            path.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let opened = file.metadata()?;
        anyhow::ensure!(
            opened.dev() == before.dev() && opened.ino() == before.ino() && opened.nlink() == 1,
            "Qwen {description} identity changed while opening"
        );
    }
    #[cfg(windows)]
    {
        use acp_client_runs_scenario::native_tui_harness::windows_file_identity;
        let opened_identity = windows_file_identity(&file)?;
        anyhow::ensure!(
            opened_identity.volume_serial_number == before_identity.volume_serial_number
                && opened_identity.file_index == before_identity.file_index
                && opened_identity.number_of_links == 1,
            "Qwen {description} identity changed while opening"
        );
    }

    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() as u64 <= limit,
        "Qwen {description} exceeded its bounded read"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let after = std::fs::symlink_metadata(path)?;
        anyhow::ensure!(
            after.dev() == before.dev() && after.ino() == before.ino() && after.nlink() == 1,
            "Qwen {description} identity changed during its bounded read"
        );
    }
    #[cfg(windows)]
    {
        use acp_client_runs_scenario::native_tui_harness::{
            windows_file_identity, windows_open_no_follow,
        };
        let after_identity = windows_file_identity(&windows_open_no_follow(path)?)?;
        anyhow::ensure!(
            after_identity.volume_serial_number == before_identity.volume_serial_number
                && after_identity.file_index == before_identity.file_index
                && after_identity.number_of_links == 1,
            "Qwen {description} identity changed during its bounded read"
        );
    }
    Ok(bytes)
}

fn read_current_qwen_session_state(
    workspace: &Path,
    expected_session_id: &str,
    expected_version: &str,
) -> Result<QwenSessionState> {
    Uuid::parse_str(expected_session_id).context("Qwen launch session ID was not a UUID")?;
    let canonical_workspace = dunce::canonicalize(workspace)?;
    let qwen_dir = canonical_workspace.join(".qwen");
    let projects_dir = qwen_dir.join("projects");
    let project_dir = projects_dir.join(qwen_project_slug(&canonical_workspace)?);
    let chats_dir = project_dir.join("chats");
    for directory in [&qwen_dir, &projects_dir, &project_dir, &chats_dir] {
        let metadata = std::fs::symlink_metadata(directory)
            .with_context(|| format!("inspect Qwen state directory {}", directory.display()))?;
        anyhow::ensure!(
            metadata.is_dir()
                && !metadata.file_type().is_symlink()
                && dunce::canonicalize(directory)? == *directory,
            "Qwen state directory was linked or non-canonical: {}",
            directory.display()
        );
    }
    let project_entries = std::fs::read_dir(&projects_dir)?.collect::<std::io::Result<Vec<_>>>()?;
    let mut project_directories = Vec::new();
    let mut recorder_lease_files = Vec::new();
    for entry in project_entries {
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            project_directories.push(path);
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let digest = name
            .strip_prefix(".ah-recorder-workspace-")
            .and_then(|name| name.strip_suffix(".lock"));
        anyhow::ensure!(
            file_type.is_file()
                && !file_type.is_symlink()
                && digest.is_some_and(|digest| {
                    digest.len() == 24 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
                }),
            "Qwen projects root contained an unexpected entry: {}",
            path.display()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            anyhow::ensure!(
                entry.metadata()?.nlink() == 1,
                "Qwen recorder lease was hard-linked"
            );
        }
        recorder_lease_files.push(path);
    }
    anyhow::ensure!(
        project_directories == vec![project_dir.clone()] && recorder_lease_files.len() <= 1,
        "Qwen runtime contained an ambiguous project/lease set: projects={project_directories:?} \
         leases={recorder_lease_files:?}"
    );

    let path = chats_dir.join(format!("{expected_session_id}.jsonl"));
    let runtime_path = chats_dir.join(format!("{expected_session_id}.runtime.json"));
    let mut chat_entries = std::fs::read_dir(&chats_dir)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    chat_entries.sort();
    let mut expected_entries = vec![path.clone(), runtime_path.clone()];
    expected_entries.sort();
    anyhow::ensure!(
        chat_entries == expected_entries,
        "Qwen runtime contained an ambiguous transcript/sidecar set: {chat_entries:?}"
    );
    let runtime_bytes =
        read_owned_qwen_file(&runtime_path, QWEN_LIVE_TRANSCRIPT_LIMIT, "runtime sidecar")?;
    let runtime_status: serde_json::Value =
        serde_json::from_slice(&runtime_bytes).context("parse Qwen runtime sidecar")?;
    let runtime_object =
        runtime_status.as_object().context("Qwen runtime sidecar was not an object")?;
    let runtime_keys = runtime_object
        .keys()
        .map(String::as_str)
        .collect::<std::collections::BTreeSet<_>>();
    let expected_runtime_keys = std::collections::BTreeSet::from([
        "hostname",
        "pid",
        "qwen_version",
        "schema_version",
        "session_id",
        "started_at",
        "work_dir",
    ]);
    anyhow::ensure!(
        runtime_keys == expected_runtime_keys
            && runtime_status["schema_version"] == 1
            && runtime_status["pid"].as_u64().is_some_and(|pid| pid > 0)
            && runtime_status["session_id"] == expected_session_id
            && runtime_status["work_dir"] == canonical_workspace.to_string_lossy().as_ref()
            && runtime_status["hostname"].as_str().is_some_and(|hostname| !hostname.is_empty())
            && runtime_status["started_at"].as_f64().is_some_and(f64::is_finite)
            && runtime_status["qwen_version"] == expected_version,
        "Qwen runtime sidecar did not bind the exact session, workspace, and package version"
    );

    let bytes = read_owned_qwen_file(&path, QWEN_LIVE_TRANSCRIPT_LIMIT, "transcript")?;
    let contents = String::from_utf8(bytes).context("Qwen transcript was not UTF-8")?;
    anyhow::ensure!(
        contents.ends_with('\n'),
        "Qwen transcript ended with an incomplete record"
    );

    let workspace_text =
        canonical_workspace.to_str().context("canonical Qwen workspace was not UTF-8")?;
    let mut semantic_messages = Vec::new();
    let mut system_record_subtypes = Vec::new();
    let mut previous_uuid: Option<String> = None;
    let mut record_count = 0;
    for (line_index, line) in contents.lines().enumerate() {
        let record: serde_json::Value = serde_json::from_str(line).with_context(|| {
            format!(
                "parse Qwen transcript {}:{}",
                path.display(),
                line_index + 1
            )
        })?;
        record_count += 1;
        anyhow::ensure!(
            record["sessionId"] == expected_session_id
                && record["cwd"] == workspace_text
                && record["version"] == expected_version,
            "Qwen transcript mixed session, workspace, or version identity at record {}",
            line_index + 1
        );
        let record_uuid = record["uuid"].as_str().context("Qwen transcript record omitted uuid")?;
        Uuid::parse_str(record_uuid).context("Qwen transcript record uuid was invalid")?;
        match previous_uuid.as_deref() {
            None => anyhow::ensure!(
                record.get("parentUuid").is_some_and(serde_json::Value::is_null),
                "Qwen first record was not a lineage root"
            ),
            Some(parent) => anyhow::ensure!(
                record["parentUuid"] == parent,
                "Qwen transcript parent chain broke at record {}",
                line_index + 1
            ),
        }
        previous_uuid = Some(record_uuid.to_owned());
        let record_type = record["type"].as_str().context("Qwen transcript record omitted type")?;
        if record_type == "system" {
            let subtype =
                record["subtype"].as_str().context("Qwen system record omitted subtype")?;
            let payload_is_current = match subtype {
                "ui_telemetry" => record["systemPayload"]["uiEvent"].is_object(),
                "attribution_snapshot" => record["systemPayload"]["snapshot"].is_object(),
                "file_history_snapshot" => {
                    record["systemPayload"]["snapshots"].as_array().is_some_and(|snapshots| {
                        !snapshots.is_empty() && snapshots.iter().all(serde_json::Value::is_object)
                    })
                }
                _ => false,
            };
            anyhow::ensure!(
                record.get("message").is_none() && payload_is_current,
                "Qwen transcript contained an unexpected system record {subtype:?}"
            );
            system_record_subtypes.push(subtype.to_owned());
            continue;
        }
        let message = record.get("message").context("Qwen semantic record omitted message")?;
        let role = message["role"].as_str().context("Qwen semantic message omitted role")?;
        anyhow::ensure!(
            (record_type == "user" && role == "user")
                || (record_type == "assistant" && role == "model"),
            "Qwen semantic record/message role mismatch"
        );
        let text = message.get("parts").map(gemini_value_text).unwrap_or_default();
        anyhow::ensure!(!text.is_empty(), "Qwen semantic record had no text");
        semantic_messages.push((record_type.to_owned(), text));
    }
    Ok(QwenSessionState {
        path,
        session_id: expected_session_id.to_owned(),
        runtime_status,
        semantic_messages,
        system_record_subtypes,
        record_count,
        contents,
    })
}

fn assert_current_qwen_session(
    state: &QwenSessionState,
    expected_session_id: &str,
    log: &PersistentTestLog,
) -> Result<()> {
    log.append(format!("qwen_session_state={state:#?}"))?;
    let mut system_record_subtypes = state.system_record_subtypes.clone();
    system_record_subtypes.sort();
    anyhow::ensure!(
        state.session_id == expected_session_id
            && state.path.file_stem().and_then(|name| name.to_str()) == Some(expected_session_id)
            && state.runtime_status["session_id"] == expected_session_id
            && state.record_count == 5
            && state.semantic_messages
                == vec![
                    ("user".to_string(), "What is 2+2?".to_string()),
                    ("assistant".to_string(), "The answer is 4.".to_string()),
                ]
            && system_record_subtypes
                == [
                    "attribution_snapshot",
                    "file_history_snapshot",
                    "ui_telemetry",
                ]
            && state.contents.ends_with('\n'),
        "unexpected Qwen transcript identity, lineage, or semantic turn; {}",
        log.failure_hint()
    );
    Ok(())
}

fn assert_qwen_normalized_provider_request(
    contents: &str,
    expected_version: &str,
    log: &PersistentTestLog,
) -> Result<()> {
    let requests = contents
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(serde_json::from_str::<serde_json::Value>)
        .collect::<serde_json::Result<Vec<_>>>()?
        .into_iter()
        .filter(|record| record["type"] == "request")
        .collect::<Vec<_>>();
    let request_ids = requests
        .iter()
        .filter_map(|request| request["request_id"].as_str())
        .collect::<std::collections::BTreeSet<_>>();
    let canonical_requests = requests
        .iter()
        .cloned()
        .map(|mut request| {
            request
                .as_object_mut()
                .context("Qwen request record was not an object")?
                .remove("timestamp")
                .context("Qwen request record omitted capture timestamp")?;
            Ok(request)
        })
        .collect::<Result<Vec<_>>>()?;
    let redact = |request: &serde_json::Value| {
        let mut request = request.clone();
        request["api_key"] = "<redacted>".into();
        request
    };
    let redacted_requests = requests.iter().map(redact).collect::<Vec<_>>();
    let redacted_canonical_requests = canonical_requests.iter().map(redact).collect::<Vec<_>>();
    log.append(format!(
        "parsed_qwen_proxy_requests={redacted_requests:#?}\nrequest_ids={request_ids:#?}\n\
         canonical_qwen_requests={redacted_canonical_requests:#?}"
    ))?;
    anyhow::ensure!(
        requests.len() == 2
            && request_ids.len() == 1
            && canonical_requests[0] == canonical_requests[1]
            && requests.iter().all(|request| {
                let body = &request["body"];
                request["agent"] == "qwen"
                    && request["version"] == expected_version
                    && request["wire"] == "chat"
                    && request["method"] == "POST"
                    && request["path"] == "/v1/chat/completions"
                    && request["client_format"] == "OpenAI"
                    && request["api_key"] == QWEN_TEST_CREDENTIAL
                    && body["model"] == QWEN_NATIVE_SMOKE_MODEL
                    && body["stream"] == true
                    && body["messages"].as_array().is_some_and(|messages| {
                        messages.last().is_some_and(|message| {
                            message["role"] == "user"
                                && message
                                    .get("content")
                                    .and_then(serde_json::Value::as_array)
                                    .is_some_and(|parts| {
                                        parts.last().is_some_and(|part| {
                                            part["type"] == "text" && part["text"] == "What is 2+2?"
                                        }) && parts
                                            .iter()
                                            .filter(|part| part["text"] == "What is 2+2?")
                                            .count()
                                            == 1
                                    })
                        })
                    })
                    && serde_json::to_string(body).is_ok_and(|serialized| {
                        [
                            "ambient-credential-must-not-load",
                            "ambient.invalid",
                            "ambient-model",
                            "ambient-proxy.invalid",
                        ]
                        .iter()
                        .all(|marker| !serialized.contains(marker))
                    })
                    && body["tools"].as_array().is_some_and(|tools| {
                        !tools.is_empty()
                            && tools.iter().all(|tool| {
                                tool["type"] == "function"
                                    && tool["function"]["name"]
                                        .as_str()
                                        .is_some_and(|name| !name.is_empty())
                            })
                    })
                    && request["tools"] == body["tools"]
            }),
        "packaged Qwen did not produce one duplicated normalized local request with the exact prompt/model/route; {}",
        log.failure_hint()
    );
    Ok(())
}

fn assert_qwen_native_provider_route(contents: &str, log: &PersistentTestLog) -> Result<()> {
    let requests = contents
        .lines()
        .filter(|line| line.contains("Received OpenAI chat completion request"))
        .count();
    log.append(format!(
        "qwen_proxy_process_log={contents:?}\nroute_requests={requests}"
    ))?;
    anyhow::ensure!(
        requests == 1,
        "packaged Qwen did not reach exactly one local Chat Completions handler; {}",
        log.failure_hint()
    );
    Ok(())
}

fn collect_codex_rollout_paths(directory: &Path, paths: &mut Vec<PathBuf>) -> Result<()> {
    if !directory.is_dir() {
        return Ok(());
    }

    for entry in std::fs::read_dir(directory)
        .with_context(|| format!("read Codex session directory {}", directory.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_codex_rollout_paths(&path, paths)?;
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let file_name = entry.file_name();
        let file_name = file_name.to_string_lossy();
        if file_name.starts_with("rollout-") && file_name.ends_with(".jsonl") {
            paths.push(path);
        }
    }
    Ok(())
}

fn read_codex_rollout_states(session_root: &Path) -> Result<Vec<CodexRolloutState>> {
    let mut paths = Vec::new();
    collect_codex_rollout_paths(session_root, &mut paths)?;
    paths.sort();

    paths
        .into_iter()
        .map(|path| {
            let contents = std::fs::read_to_string(&path)
                .with_context(|| format!("read Codex rollout {}", path.display()))?;
            anyhow::ensure!(
                contents.ends_with('\n'),
                "Codex rollout has an incomplete trailing record: {}",
                path.display()
            );
            let mut session_meta = None;
            let mut response_messages = Vec::new();
            for (line_index, line) in contents.lines().enumerate() {
                if line.trim().is_empty() {
                    continue;
                }
                let record: serde_json::Value = serde_json::from_str(line).with_context(|| {
                    format!("parse Codex rollout {}:{}", path.display(), line_index + 1)
                })?;
                match record.get("type").and_then(serde_json::Value::as_str) {
                    Some("session_meta") => {
                        anyhow::ensure!(
                            session_meta.is_none(),
                            "duplicate session_meta in {}",
                            path.display()
                        );
                        session_meta = record.get("payload").cloned();
                    }
                    Some("response_item")
                        if record
                            .get("payload")
                            .and_then(|payload| payload.get("type"))
                            .and_then(serde_json::Value::as_str)
                            == Some("message") =>
                    {
                        let payload = &record["payload"];
                        let role = payload
                            .get("role")
                            .and_then(serde_json::Value::as_str)
                            .context("Codex response-item message omitted role")?;
                        let text = payload
                            .get("content")
                            .and_then(serde_json::Value::as_array)
                            .context("Codex response-item message omitted content array")?
                            .iter()
                            .filter_map(|item| item.get("text"))
                            .filter_map(serde_json::Value::as_str)
                            .collect::<Vec<_>>()
                            .join("\n");
                        if !text.is_empty() {
                            response_messages.push((role.to_string(), text));
                        }
                    }
                    _ => {}
                }
            }

            Ok(CodexRolloutState {
                path: path.clone(),
                session_meta: session_meta.with_context(|| {
                    format!("Codex rollout omitted session_meta: {}", path.display())
                })?,
                response_messages,
                contents,
            })
        })
        .collect()
}

fn is_codex_terminal_environment_context(content: &str) -> bool {
    const OPEN: &str = "<environment_context>";
    const CLOSE: &str = "</environment_context>";

    let content = content.trim_start();
    let starts_with_marker = content
        .get(..OPEN.len())
        .is_some_and(|candidate| candidate.eq_ignore_ascii_case(OPEN));
    let content = content.trim_end();
    let ends_with_marker = content
        .get(content.len().saturating_sub(CLOSE.len())..)
        .is_some_and(|candidate| candidate.eq_ignore_ascii_case(CLOSE));
    starts_with_marker && ends_with_marker
}

fn codex_semantic_messages(state: &CodexRolloutState) -> Vec<(&str, &str)> {
    state
        .response_messages
        .iter()
        .filter_map(|(role, content)| match role.as_str() {
            "user" if is_codex_terminal_environment_context(content) => None,
            "user" | "assistant" => Some((role.as_str(), content.as_str())),
            _ => None,
        })
        .collect()
}

fn assert_codex_responses_request(contents: &str, log: &PersistentTestLog) -> Result<()> {
    assert_codex_version_matches_flake_pin(log)?;
    let requests = contents
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(serde_json::from_str::<serde_json::Value>)
        .collect::<serde_json::Result<Vec<_>>>()?
        .into_iter()
        .filter(|record| record["type"] == "request")
        .collect::<Vec<_>>();
    let request_ids = requests
        .iter()
        .filter_map(|request| request["request_id"].as_str())
        .collect::<std::collections::BTreeSet<_>>();
    log.append(format!(
        "parsed_codex_proxy_requests={requests:#?}\nrequest_ids={request_ids:#?}"
    ))?;

    // The scenario proxy records the same generating request at its observation
    // and playback boundaries, so each logical request appears as a PAIR of rows
    // that must be byte-equivalent once their independent capture timestamps are
    // removed, and that must share one proxy request ID. Grouping by request ID
    // (rather than comparing adjacent rows) is what keeps that proof intact when
    // a turn issues more than one logical request: it still rejects arbitrary
    // duplicate or retry traffic, because every ID must carry exactly two rows.
    let mut requests_by_id = std::collections::BTreeMap::<&str, Vec<serde_json::Value>>::new();
    for request in &requests {
        let request_id = request["request_id"]
            .as_str()
            .context("Codex proxy request omitted request_id")?;
        let mut canonical = request.clone();
        canonical
            .as_object_mut()
            .context("Codex proxy request record was not an object")?
            .remove("timestamp")
            .context("Codex proxy request record omitted capture timestamp")?;
        requests_by_id.entry(request_id).or_default().push(canonical);
    }
    log.append(format!("requests_by_id={requests_by_id:#?}"))?;

    let common_contract = |request: &serde_json::Value| {
        request["method"] == "POST"
            && request["path"] == "/v1/responses"
            && request["client_format"] == "OpenAIResponses"
            && request["agent"] == "codex"
            && request["version"] == VERIFIED_CODEX_VERSION
            && request["wire"] == "chat"
            && request["api_key"] == "test-session"
            && request["body"]["model"] == CODEX_NATIVE_SMOKE_MODEL
            && request["body"]["stream"] == true
    };
    // Codex bootstraps a thread title alongside the semantic turn, exactly as
    // the packaged Claude does (see `assert_claude_messages_request`). The two
    // are told apart by structure, not by order: the title request constrains
    // the response to a one-property `title` JSON schema and offers NO tools,
    // while the turn request offers the agent's tool surface and carries the
    // user's prompt as `input_text` with no structured-output format.
    let title_requests = requests
        .iter()
        .filter(|request| {
            request["body"]["text"]["format"]["type"] == "json_schema"
                && request["body"]["text"]["format"]["schema"]["required"]
                    .as_array()
                    .is_some_and(|required| required.len() == 1 && required[0] == "title")
                && request["body"]["tools"].as_array().is_some_and(Vec::is_empty)
        })
        .collect::<Vec<_>>();
    let turn_requests = requests
        .iter()
        .filter(|request| {
            request["body"]["text"]["format"].is_null()
                && request["body"]["tools"].as_array().is_some_and(|tools| !tools.is_empty())
                && request["body"]["input"].as_array().is_some_and(|items| {
                    items.iter().any(|item| {
                        item["role"] == "user"
                            && item["content"].as_array().is_some_and(|content| {
                                content.iter().any(|part| {
                                    part["type"] == "input_text" && part["text"] == "What is 2+2?"
                                })
                            })
                    })
                })
        })
        .collect::<Vec<_>>();
    anyhow::ensure!(
        requests.len() == 4
            && request_ids.len() == 2
            && requests.iter().all(common_contract)
            && requests_by_id
                .values()
                .all(|pair| { pair.len() == 2 && pair.windows(2).all(|rows| rows[0] == rows[1]) })
            && title_requests.len() == 2
            && title_requests[0]["request_id"] == title_requests[1]["request_id"]
            && turn_requests.len() == 2
            && turn_requests[0]["request_id"] == turn_requests[1]["request_id"]
            && title_requests[0]["request_id"] != turn_requests[0]["request_id"],
        "packaged Codex did not send exactly one title bootstrap and one semantic Responses \
         request to the mock proxy, each as one identical observation/playback trace pair with \
         no retry IDs; {}",
        log.failure_hint()
    );
    Ok(())
}

/// The Codex these assertions describe must be the Codex that actually ran.
///
/// Comparing only the flake pin against [`VERIFIED_CODEX_VERSION`] proves the
/// two repo-side constants agree, and NOTHING about the binary on `PATH` — so
/// when `2315a6a59` bumped `DIY_CODEX_VERSION` to 0.153.4 without moving
/// `codex-default`, this check kept passing (0.144.1 == 0.144.1) while every
/// live Codex test was really driving 0.153.4. The failure then surfaced as an
/// unexplained Responses-request shape mismatch instead of "the installed Codex
/// is not the pinned one". The Claude, Gemini and Qwen arms already close that
/// gap (`assert_claude_path_image_is_pinned`,
/// `assert_windows_path_tool_is_pinned_launch`); Codex now does too.
fn assert_codex_version_matches_flake_pin(log: &PersistentTestLog) -> Result<()> {
    let pin = unique_nix_agent_version_pin("codex-default", log)?;
    log.append(format!(
        "codex_pin={pin}\nverified_version={VERIFIED_CODEX_VERSION}"
    ))?;
    anyhow::ensure!(
        pin == VERIFIED_CODEX_VERSION,
        "live Codex assertion version drifted from the unique flake pin: {pin:?}; {}",
        log.failure_hint()
    );
    #[cfg(windows)]
    {
        let resolved = which::which("codex").context("resolve packaged Codex from PATH")?;
        let image = dunce::canonicalize(&resolved)
            .with_context(|| format!("canonicalize PATH codex {}", resolved.display()))?;
        assert_windows_path_image_is_pinned_install(
            "Codex",
            "codex",
            "AH_INSTALLED_CODEX_VERSIONS",
            &pin,
            &image,
            log,
        )?;
    }
    Ok(())
}

fn assert_current_codex_rollout(
    states: &[CodexRolloutState],
    workspace: &Path,
    log: &PersistentTestLog,
) -> Result<()> {
    log.append(format!(
        "rollout_workspace={}\nrollout_states={states:#?}",
        workspace.display()
    ))?;
    anyhow::ensure!(
        states.len() == 1,
        "packaged Codex did not create exactly one isolated rollout; {}",
        log.failure_hint()
    );
    let state = &states[0];
    let session_root = workspace.join(".codex/sessions");
    anyhow::ensure!(
        state.path.starts_with(&session_root),
        "Codex rollout escaped isolated CODEX_HOME: {}; {}",
        state.path.display(),
        log.failure_hint()
    );
    let relative = state.path.strip_prefix(&session_root).with_context(|| {
        format!(
            "strip isolated Codex session root from {}; {}",
            state.path.display(),
            log.failure_hint()
        )
    })?;
    let components = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    anyhow::ensure!(
        components.len() == 4
            && components[0].len() == 4
            && components[1].len() == 2
            && components[2].len() == 2
            && components[3].starts_with("rollout-")
            && components[3].ends_with(".jsonl"),
        "Codex rollout did not use current sessions/YYYY/MM/DD/rollout-*.jsonl layout: {}; {}",
        state.path.display(),
        log.failure_hint()
    );
    // Compare the recorded working directory as a PATH, not as a spelling.
    // `std::fs::canonicalize` returns Windows paths in their `\\?\` VERBATIM
    // form, which no agent ever writes into its own metadata, so a string
    // comparison against it can only ever fail there — and the previous
    // `unwrap_or_else(|_| workspace)` fallback silently downgraded a
    // canonicalization failure into a comparison against a different spelling.
    // `dunce::canonicalize` keeps the plain `D:\...` shape on Windows and is
    // identical to `std::fs::canonicalize` on Unix (so macOS still resolves
    // `/var/folders/...` to `/private/var/folders/...`). Both sides are now
    // canonicalized and the result is required, which asserts the very same
    // thing — Codex recorded THIS workspace — without depending on which of the
    // directory's equivalent spellings each side happened to produce.
    let canonical_workspace = dunce::canonicalize(workspace).with_context(|| {
        format!(
            "canonicalize Codex rollout workspace {}; {}",
            workspace.display(),
            log.failure_hint()
        )
    })?;
    let recorded_cwd = state.session_meta["cwd"].as_str().with_context(|| {
        format!(
            "Codex session metadata omitted a string cwd; {}",
            log.failure_hint()
        )
    })?;
    let canonical_recorded_cwd = dunce::canonicalize(recorded_cwd).with_context(|| {
        format!(
            "canonicalize Codex-recorded cwd {recorded_cwd}; {}",
            log.failure_hint()
        )
    })?;
    anyhow::ensure!(
        canonical_recorded_cwd == canonical_workspace
            && state.session_meta["originator"] == "codex-tui"
            && state.session_meta["cli_version"] == VERIFIED_CODEX_VERSION
            && state.session_meta["model_provider"] == "agent_harbor",
        "unexpected packaged Codex {VERIFIED_CODEX_VERSION} session metadata \
         (recorded cwd {} vs workspace {}); {}",
        canonical_recorded_cwd.display(),
        canonical_workspace.display(),
        log.failure_hint()
    );
    anyhow::ensure!(
        state.response_messages.iter().any(|(role, _)| role == "developer")
            && state
                .response_messages
                .iter()
                .any(|(role, content)| role == "user"
                    && is_codex_terminal_environment_context(content)),
        "Codex rollout no longer contains the current synthesized context records; {}",
        log.failure_hint()
    );
    let semantic_messages = codex_semantic_messages(state);
    anyhow::ensure!(
        semantic_messages == vec![("user", "What is 2+2?"), ("assistant", "The answer is 4."),],
        "Codex rollout did not contain the exact ordered semantic turn; {}",
        log.failure_hint()
    );
    Ok(())
}

/// Report the version `binary` prints, as the single trimmed token it emits.
///
/// Goose answers `--version` with a bare `" 1.50.1"` — no product name — so the
/// whole trimmed line IS the version. Parsing it that way (instead of taking
/// the last whitespace-separated token of a longer banner) makes an upstream
/// change to the banner a visible failure rather than a silently-wrong match.
fn agent_reported_version(binary: &Path, log: &PersistentTestLog) -> Result<String> {
    let output = std::process::Command::new(binary)
        .arg("--version")
        .output()
        .with_context(|| format!("run {} --version", binary.display()))?;
    let stdout =
        String::from_utf8(output.stdout).context("agent --version stdout was not UTF-8")?;
    let stderr =
        String::from_utf8(output.stderr).context("agent --version stderr was not UTF-8")?;
    log.append(format!(
        "version_binary={}\nversion_status={}\nversion_stdout={stdout:?}\nversion_stderr={stderr:?}",
        binary.display(),
        output.status
    ))?;
    anyhow::ensure!(
        output.status.success(),
        "{} --version failed; {}",
        binary.display(),
        log.failure_hint()
    );
    Ok(stdout.trim().to_string())
}

/// The Goose the harness drives must be the Goose this repo pins.
///
/// `goose-default` in `nix/agent-versions.nix` named 1.50.1 and
/// `goose-versions."1.50.1"` was buildable, but the dev shell put
/// `pkgs.goose-cli` on `PATH` — 1.28.0 on the pinned nixpkgs, far below the
/// declared rolling window — and `goose-local` exec'd that same binary. So
/// every live-Goose assertion in this file described a build this repo does
/// not pin, and nothing failed when the two disagreed. The Claude, Codex,
/// Gemini and Qwen arms each close that gap already
/// (`assert_claude_path_image_is_pinned`,
/// `assert_codex_version_matches_flake_pin`, `current_packaged_gemini`,
/// `current_packaged_qwen`); Goose now does too.
///
/// Both entry points are checked because the harness uses both:
/// `native_tui_binary()` resolves the bare `goose` the native-TUI recorder
/// launches, and `resolve_binary()` resolves the `goose-local` wrapper the ACP
/// matrix prefers. A fix that pointed only one of them at the pin would leave
/// the other driving 1.28.0.
#[test]
fn goose_on_path_matches_flake_pin() -> Result<()> {
    let log = PersistentTestLog::new("goose-on-path-matches-flake-pin")?;
    // The native-TUI entry point and the pin/constant agreement.
    let pin = assert_goose_version_matches_flake_pin(&log)?;

    // The second entry point: `goose-local`, which the ACP matrix prefers. A
    // fix that pointed only one of them at the pin would leave the other
    // driving nixpkgs' build.
    let wrapper_path = AgentType::Goose
        .resolve_binary()
        .context("resolve the Goose binary the ACP matrix launches from PATH")?;
    log.append(format!("resolved_path={}", wrapper_path.display()))?;
    let reported = agent_reported_version(&wrapper_path, &log)?;
    anyhow::ensure!(
        reported == pin,
        "the ACP-matrix Goose on PATH is {reported:?}, not the goose-default pin {pin:?} \
         ({}); point it at goose-versions.${{agentVersions.goose-default}} in \
         nix/package-sets/tools.nix; {}",
        wrapper_path.display(),
        log.failure_hint()
    );
    Ok(())
}

/// The Goose a live test actually drives must be the Goose this repo pins AND
/// the one these assertions were written against. Returns that version.
///
/// Mirrors [`assert_codex_version_matches_flake_pin`], and closes the same two
/// gaps for Goose:
///
/// - Comparing only the pin against [`VERIFIED_GOOSE_VERSION`] would prove the
///   two repo-side constants agree and nothing about the binary on `PATH`.
/// - Comparing only the binary against the pin would let a pin bump silently
///   re-point every live Goose test at a build whose startup screen, SQLite
///   schema and launch surface nobody has looked at.
///
/// Both halves matter here specifically because this repo spent the whole
/// 1.44.0-1.50.1 window driving nixpkgs' 1.28.0 — out of the declared window
/// entirely — with no live Goose test in a position to notice.
fn assert_goose_version_matches_flake_pin(log: &PersistentTestLog) -> Result<String> {
    let pin = unique_nix_agent_version_pin("goose-default", log)?;
    log.append(format!(
        "goose_pin={pin}\nverified_version={VERIFIED_GOOSE_VERSION}"
    ))?;
    anyhow::ensure!(
        pin == VERIFIED_GOOSE_VERSION,
        "live Goose assertion version drifted from the unique flake pin: {pin:?}; re-capture \
         the startup screen and SQLite schema before moving VERIFIED_GOOSE_VERSION; {}",
        log.failure_hint()
    );

    let native = AgentType::Goose.native_tui_binary().context("Goose has a native TUI binary")?;
    let native_path = which::which(native)
        .with_context(|| format!("resolve native-TUI Goose binary {native:?} from PATH"))?;
    log.append(format!(
        "native_tui_binary={native}\nnative_tui_path={}",
        native_path.display()
    ))?;
    let reported = agent_reported_version(&native_path, log)?;
    anyhow::ensure!(
        reported == pin,
        "the native-TUI Goose on PATH is {reported:?}, not the goose-default pin {pin:?} \
         ({}); point it at goose-versions.${{agentVersions.goose-default}} in \
         nix/package-sets/tools.nix; {}",
        native_path.display(),
        log.failure_hint()
    );
    Ok(pin)
}

/// Whether a persisted Goose message is nothing but goose's own
/// `<turn-context>` orientation block.
///
/// Mirrors `GooseSessionWatcher::is_turn_context_envelope`, which is what the
/// AHR projection uses; the two must agree or this test would describe a
/// conversation the recorder never recorded.
fn goose_turn_context_message(content: &serde_json::Value) -> bool {
    let Some(blocks) = content.as_array() else {
        return false;
    };
    let mut saw_text = false;
    for block in blocks {
        let Some(text) = block.get("text").and_then(serde_json::Value::as_str) else {
            return false;
        };
        saw_text = true;
        let trimmed = text.trim();
        if !(trimmed.starts_with("<turn-context>") && trimmed.ends_with("</turn-context>")) {
            return false;
        }
    }
    saw_text
}

fn read_goose_database_state(database: &std::path::Path) -> Result<Option<GooseDatabaseState>> {
    if !database.is_file() {
        return Ok(None);
    }

    let connection = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("open Goose database {}", database.display()))?;
    let mut session_statement = connection
        .prepare("SELECT id FROM sessions ORDER BY created_at, id")
        .context("prepare Goose session query")?;
    let session_ids = session_statement
        .query_map([], |row| row.get::<_, String>(0))
        .context("query Goose sessions")?
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("read Goose session rows")?;
    drop(session_statement);

    let mut message_statement = connection
        .prepare(
            "SELECT session_id, role, content_json FROM messages \
             ORDER BY created_timestamp, id",
        )
        .context("prepare Goose message query")?;
    let stored_messages = message_statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .context("query Goose messages")?
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("read Goose message rows")?;
    let messages = stored_messages
        .into_iter()
        .map(|(session_id, role, content_json)| {
            let content = serde_json::from_str(&content_json)
                .with_context(|| format!("parse Goose {role} message content_json"))?;
            Ok((session_id, role, content))
        })
        .collect::<Result<Vec<_>>>()?;

    Ok(Some(GooseDatabaseState {
        session_ids,
        messages,
    }))
}

fn read_copilot_session_states(session_root: &std::path::Path) -> Result<Vec<CopilotSessionState>> {
    if !session_root.is_dir() {
        return Ok(Vec::new());
    }

    let mut states = Vec::new();
    for entry in std::fs::read_dir(session_root)
        .with_context(|| format!("read Copilot session root {}", session_root.display()))?
    {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let session_directory = entry.path();
        let events_path = session_directory.join("events.jsonl");
        if !events_path.is_file() {
            continue;
        }
        let session_id = session_directory
            .file_name()
            .and_then(|name| name.to_str())
            .context("Copilot session directory has no UTF-8 name")?;
        Uuid::parse_str(session_id)
            .with_context(|| format!("invalid Copilot session UUID directory {session_id:?}"))?;

        let contents = std::fs::read_to_string(&events_path)
            .with_context(|| format!("read Copilot event log {}", events_path.display()))?;
        anyhow::ensure!(
            contents.ends_with('\n'),
            "Copilot event log has an incomplete trailing record: {}",
            events_path.display()
        );
        let mut session_start = None;
        let mut messages = Vec::new();
        let mut event_count = 0;
        for (line_index, line) in contents.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            event_count += 1;
            let event: serde_json::Value = serde_json::from_str(line).with_context(|| {
                format!(
                    "parse Copilot event {}:{}",
                    events_path.display(),
                    line_index + 1
                )
            })?;
            let event_type = event.get("type").and_then(serde_json::Value::as_str);
            match event_type {
                Some("session.start") => {
                    anyhow::ensure!(
                        session_start.is_none(),
                        "duplicate session.start in {}",
                        events_path.display()
                    );
                    session_start = event.get("data").cloned();
                }
                Some(event_type @ ("user.message" | "assistant.message")) => {
                    let content = event
                        .get("data")
                        .and_then(|data| data.get("content"))
                        .and_then(serde_json::Value::as_str)
                        .with_context(|| {
                            format!(
                                "missing semantic content in {}:{}",
                                events_path.display(),
                                line_index + 1
                            )
                        })?;
                    if !content.is_empty() {
                        messages.push((event_type.to_string(), content.to_string()));
                    }
                }
                _ => {}
            }
        }
        states.push(CopilotSessionState {
            events_path,
            event_count,
            session_start: session_start.with_context(|| {
                format!(
                    "missing session.start in {}",
                    session_directory.join("events.jsonl").display()
                )
            })?,
            messages,
        });
    }
    states.sort_by(|left, right| left.events_path.cmp(&right.events_path));
    Ok(states)
}

impl PersistentTestLog {
    fn new(test_name: &str) -> Result<Self> {
        let directory =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/native-tui-live");
        std::fs::create_dir_all(&directory)
            .with_context(|| format!("create test log directory {}", directory.display()))?;
        let path = directory.join(format!(
            "{test_name}-{}-{}.log",
            std::process::id(),
            Uuid::new_v4()
        ));
        std::fs::write(&path, format!("test={test_name}\n"))
            .with_context(|| format!("initialize test log {}", path.display()))?;
        Ok(Self { path })
    }

    fn append(&self, content: impl AsRef<str>) -> Result<()> {
        let mut file = OpenOptions::new()
            .append(true)
            .open(&self.path)
            .with_context(|| format!("open test log {}", self.path.display()))?;
        writeln!(file, "{}", content.as_ref())
            .with_context(|| format!("append test log {}", self.path.display()))
    }

    fn failure_hint(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", self.path.display())
    }
}

impl Drop for PersistentTestLog {
    #[allow(clippy::disallowed_methods)] // Test output reports the full-log path and size.
    fn drop(&mut self) {
        println!("test log: {}", self.failure_hint());
    }
}

/// Initialize logging for tests
fn init_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .with_test_writer()
        .try_init();
}

/// Get the path to test scenarios
fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests")
        .join("scenarios")
}

/// Test: NativeTuiHarness can be created with a scenario file
///
/// This test verifies basic harness construction without attempting
/// to actually launch agents (which requires agent binaries).
#[tokio::test]
async fn test_native_tui_harness_creation() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_harness_creation");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    assert!(
        scenario_path.exists(),
        "Test scenario file not found: {}",
        scenario_path.display()
    );

    let harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::OpenCode)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .idle_timeout(Duration::from_secs(2))
        .build()
        .await?;

    info!("Harness created successfully");

    // Verify harness was created with correct configuration
    assert!(harness.last_stop_reason().is_none());

    info!("Test completed successfully");
    Ok(())
}

/// Test: NativeTuiHarness cleanup() succeeds
///
/// This test verifies that cleanup can be called multiple times without error.
#[tokio::test]
async fn test_native_tui_harness_cleanup() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_harness_cleanup");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    assert!(
        scenario_path.exists(),
        "Test scenario file not found: {}",
        scenario_path.display()
    );

    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::OpenCode)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await?;

    // Cleanup should succeed even if nothing was launched
    harness.cleanup().await?;

    // Cleanup should be idempotent
    harness.cleanup().await?;

    info!("Test completed successfully");
    Ok(())
}

/// Test: NativeTuiHarness last_stop_reason() tracking
///
/// This test verifies that last_stop_reason() correctly tracks state.
#[tokio::test]
async fn test_native_tui_harness_stop_reason_tracking() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_harness_stop_reason_tracking");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    assert!(
        scenario_path.exists(),
        "Test scenario file not found: {}",
        scenario_path.display()
    );

    let harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::OpenCode)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await?;

    // Before any operations, stop reason should be None
    assert!(harness.last_stop_reason().is_none());

    info!("Test completed successfully");
    Ok(())
}

/// Test: NativeTuiHarness rejects MockAgent
///
/// MockAgent does not have a native TUI mode, so the harness should reject it.
#[tokio::test]
async fn test_native_tui_harness_rejects_mock_agent() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_harness_rejects_mock_agent");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    assert!(
        scenario_path.exists(),
        "Test scenario file not found: {}",
        scenario_path.display()
    );

    let result = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::MockAgent)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await;

    assert!(
        result.is_err(),
        "MockAgent should not support native TUI mode"
    );

    let err_msg = match result {
        Ok(_) => unreachable!("result was asserted to be Err"),
        Err(error) => error.to_string(),
    };
    assert!(
        err_msg.contains("MockAgent") || err_msg.contains("native TUI"),
        "Error should mention MockAgent: {}",
        err_msg
    );

    info!("Test completed successfully");
    Ok(())
}

/// Test: NativeTuiHarnessBuilder configuration
///
/// This test verifies that the builder correctly sets all configuration options.
#[tokio::test]
async fn test_native_tui_harness_builder_configuration() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_harness_builder_configuration");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    assert!(
        scenario_path.exists(),
        "Test scenario file not found: {}",
        scenario_path.display()
    );

    // Test with all builder options
    let harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Codex)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(120))
        .idle_timeout(Duration::from_secs(10))
        .proxy_port(19999)
        .build()
        .await?;

    // Verify harness was created (harness is immutable for this check)
    assert!(harness.last_stop_reason().is_none());

    info!("Test completed successfully");
    Ok(())
}

/// Drive the exact installed Nix Gemini package through two independent direct
/// PTYs. Each fresh launch must preserve the punctuation-bearing prompt,
/// perform one local GenerateContent turn, own one canonical session, and
/// project the exact assistant response through the production watcher.
#[tokio::test(flavor = "multi_thread")]
async fn live_gemini_direct_pty_projects_owned_session_twice() -> Result<()> {
    let log = PersistentTestLog::new("live-gemini-direct-pty-owned-session-twice")?;
    let packaged_gemini = current_packaged_gemini(&log)?;
    let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
    anyhow::ensure!(
        scenario_path.is_file(),
        "live Gemini scenario is missing; {}",
        log.failure_hint()
    );

    for attempt in 1..=2 {
        let temp = TempDir::new().context("create isolated direct-PTY Gemini workspace")?;
        log.append(format!(
            "attempt={attempt}\nworkspace={}\nscenario={}\npackaged_gemini={}\n\
             packaged_gemini_version={}",
            temp.path().display(),
            scenario_path.display(),
            packaged_gemini.launch.describe(),
            packaged_gemini.version
        ))?;
        let mut harness = NativeTuiHarnessBuilder::new(scenario_path.clone())
            .agent_type(AgentType::Gemini)
            .working_dir(temp.path().to_path_buf())
            .timeout(Duration::from_secs(60))
            .idle_timeout(Duration::from_secs(8))
            .capture_terminal_output(true)
            .agent_launch_override(packaged_gemini.launch.clone())
            .build()
            .await
            .with_context(|| {
                format!(
                    "build direct-PTY Gemini harness attempt {attempt}; {}",
                    log.failure_hint()
                )
            })?;
        // `NativeTuiHarnessBuilder::build` routes EVERY PTY-driven agent except
        // OpenCode and Grok through the `ah agent record` wrapper on Windows, to
        // work around ConPTY returning EOF immediately on a directly opened PTY.
        // "Direct" therefore means "not recorder-backed" only on Unix; on
        // Windows the same transport necessarily runs under the recorder and
        // every other assertion in this test still applies unchanged. This is
        // the same platform-aware routing contract the Claude direct-PTY
        // regression below already pins.
        anyhow::ensure!(
            harness.is_using_recorder() == cfg!(windows),
            "Gemini direct-PTY routing changed: recorder={}, windows={}; {}",
            harness.is_using_recorder(),
            cfg!(windows),
            log.failure_hint()
        );

        let drive_result =
            tokio::time::timeout(Duration::from_secs(90), harness.send_prompt("What is 2+2?"))
                .await;
        let cleanup_result = harness.cleanup().await;
        let terminal_output = harness.get_captured_output();
        let session_states = read_current_gemini_session_states(temp.path());
        let request_log_path = temp.path().join("llm-api-proxy-requests.jsonl");
        let request_log = std::fs::read_to_string(&request_log_path);
        let proxy_process_log_path = temp.path().join("llm-api-proxy-process.log");
        let proxy_process_log = std::fs::read_to_string(&proxy_process_log_path);
        log.append(format!(
            "attempt={attempt}\ndrive_result={drive_result:#?}\n\
             cleanup_result={cleanup_result:#?}\nterminal_output={terminal_output:#?}\n\
             session_states={session_states:#?}\nrequest_log_path={}\nrequest_log={request_log:#?}\n\
             proxy_process_log_path={}\nproxy_process_log={proxy_process_log:#?}",
            request_log_path.display(),
            proxy_process_log_path.display()
        ))?;

        let events = drive_result
            .with_context(|| {
                format!(
                    "direct-PTY Gemini attempt {attempt} exceeded 90s; {}",
                    log.failure_hint()
                )
            })?
            .with_context(|| {
                format!(
                    "direct-PTY Gemini attempt {attempt} failed; {}",
                    log.failure_hint()
                )
            })?;
        cleanup_result.with_context(|| {
            format!(
                "clean up direct-PTY Gemini attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        let session_states = session_states.with_context(|| {
            format!(
                "inspect direct-PTY Gemini session attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        let request_log = request_log.with_context(|| {
            format!(
                "read direct-PTY Gemini request attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        let proxy_process_log = proxy_process_log.with_context(|| {
            format!(
                "read direct-PTY Gemini proxy process log attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        assert_gemini_normalized_provider_request(
            &request_log,
            &packaged_gemini.version,
            packaged_gemini.wire_model,
            &log,
        )?;
        assert_gemini_native_provider_route(&proxy_process_log, &log)?;
        assert_current_gemini_session(&session_states, temp.path(), &log)?;
        anyhow::ensure!(
            matches!(
                events.as_slice(),
                [TestEvent::Text { content, .. }] if content == "The answer is 4."
            ) && terminal_output.iter().any(|line| line.contains("What is 2+2?"))
                && terminal_output.iter().any(|line| line.contains("The answer is 4.")),
            "direct-PTY Gemini attempt {attempt} did not preserve/project the exact turn; {}",
            log.failure_hint()
        );
        log.append(format!("attempt={attempt}\nevents={events:#?}\nresult=ok"))?;
    }
    Ok(())
}

/// Run the same installed Gemini package behind `ah agent record`. The recorder
/// must launch the identical argv/environment contract, retain the terminal
/// stream, ingest the owned native session, and encode the exact ordered
/// UserInput/Thought semantic pair in the AHR.
#[tokio::test(flavor = "multi_thread")]
async fn live_gemini_owned_session_is_captured_in_ahr() -> Result<()> {
    let log = PersistentTestLog::new("live-gemini-owned-session-captured-in-ahr")?;
    let packaged_gemini = current_packaged_gemini(&log)?;
    let temp = TempDir::new().context("create isolated recorder-backed Gemini workspace")?;
    let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
    let ahr_path = temp.path().join("gemini-live.ahr");
    log.append(format!(
        "workspace={}\nscenario={}\npackaged_gemini={}\npackaged_gemini_version={}\nahr={}",
        temp.path().display(),
        scenario_path.display(),
        packaged_gemini.launch.describe(),
        packaged_gemini.version,
        ahr_path.display()
    ))?;
    anyhow::ensure!(
        scenario_path.is_file(),
        "live Gemini scenario is missing; {}",
        log.failure_hint()
    );

    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Gemini)
        .working_dir(temp.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .idle_timeout(Duration::from_secs(8))
        .use_recorder(true)
        .ahr_output_file(&ahr_path)
        .agent_launch_override(packaged_gemini.launch.clone())
        .build()
        .await
        .with_context(|| {
            format!(
                "build recorder-backed Gemini harness; {}",
                log.failure_hint()
            )
        })?;
    anyhow::ensure!(
        harness.is_using_recorder(),
        "Gemini recorder regression did not select recorder mode; {}",
        log.failure_hint()
    );
    let drive_result =
        tokio::time::timeout(Duration::from_secs(90), harness.send_prompt("What is 2+2?")).await;
    let cleanup_result = harness.cleanup().await;
    let session_states = read_current_gemini_session_states(temp.path());
    let request_log_path = temp.path().join("llm-api-proxy-requests.jsonl");
    let request_log = std::fs::read_to_string(&request_log_path);
    let proxy_process_log_path = temp.path().join("llm-api-proxy-process.log");
    let proxy_process_log = std::fs::read_to_string(&proxy_process_log_path);
    let ahr_result = ah_recorder::AhrReader::new(&ahr_path)
        .with_context(|| format!("open live Gemini AHR; {}", log.failure_hint()))
        .and_then(|mut reader| {
            reader
                .read_all_events()
                .with_context(|| format!("read live Gemini AHR; {}", log.failure_hint()))
        });
    log.append(format!(
        "drive_result={drive_result:#?}\ncleanup_result={cleanup_result:#?}\n\
         session_states={session_states:#?}\nrequest_log_path={}\nrequest_log={request_log:#?}\n\
         proxy_process_log_path={}\nproxy_process_log={proxy_process_log:#?}\n\
         ahr_result={ahr_result:#?}",
        request_log_path.display(),
        proxy_process_log_path.display()
    ))?;

    let events = drive_result
        .with_context(|| {
            format!(
                "recorder-backed Gemini drive exceeded 90s; {}",
                log.failure_hint()
            )
        })?
        .with_context(|| {
            format!(
                "recorder-backed Gemini drive failed; {}",
                log.failure_hint()
            )
        })?;
    cleanup_result
        .with_context(|| format!("clean up recorder-backed Gemini; {}", log.failure_hint()))?;
    let session_states = session_states.with_context(|| {
        format!(
            "inspect recorder-backed Gemini session; {}",
            log.failure_hint()
        )
    })?;
    let request_log = request_log.with_context(|| {
        format!(
            "read recorder-backed Gemini request; {}",
            log.failure_hint()
        )
    })?;
    let proxy_process_log = proxy_process_log.with_context(|| {
        format!(
            "read recorder-backed Gemini proxy process log; {}",
            log.failure_hint()
        )
    })?;
    let ahr_events = ahr_result?;
    assert_gemini_normalized_provider_request(
        &request_log,
        &packaged_gemini.version,
        packaged_gemini.wire_model,
        &log,
    )?;
    assert_gemini_native_provider_route(&proxy_process_log, &log)?;
    assert_current_gemini_session(&session_states, temp.path(), &log)?;
    anyhow::ensure!(
        matches!(
            events.as_slice(),
            [TestEvent::Text { content, .. }] if content == "The answer is 4."
        ),
        "recorder-backed Gemini projected incorrect events; {}",
        log.failure_hint()
    );

    let mut recorded_session_events = Vec::new();
    let mut terminal_data = Vec::new();
    for event in &ahr_events {
        match event {
            ah_recorder::AhrEvent::AgentEvent { payload, .. } => {
                recorded_session_events.push(
                    serde_json::from_slice::<SessionEvent>(payload).with_context(|| {
                        format!("parse live Gemini AHR agent event; {}", log.failure_hint())
                    })?,
                );
            }
            ah_recorder::AhrEvent::Data { data, .. } => terminal_data.extend_from_slice(data),
            _ => {}
        }
    }
    let terminal_text = String::from_utf8_lossy(&terminal_data);
    let recorded_agent_events = recorded_session_events
        .iter()
        .filter(|event| !matches!(event, SessionEvent::Orchestration(_)))
        .collect::<Vec<_>>();
    let ahr_size = std::fs::metadata(&ahr_path)?.len();
    log.append(format!(
        "events={events:#?}\nahr_size={ahr_size}\nterminal_data_bytes={}\n\
         recorded_session_events={recorded_session_events:#?}\n\
         recorded_agent_events={recorded_agent_events:#?}\n\
         terminal_has_prompt={}\nterminal_has_answer={}",
        terminal_data.len(),
        terminal_text.contains("What is 2+2?"),
        terminal_text.contains("The answer is 4.")
    ))?;
    anyhow::ensure!(
        ahr_size > 64
            && !terminal_data.is_empty()
            && terminal_text.contains("What is 2+2?")
            && terminal_text.contains("The answer is 4.")
            && recorded_agent_events.len() == 2
            && matches!(
                recorded_agent_events[0],
                SessionEvent::UserInput(input) if input.content == b"What is 2+2?"
            )
            && matches!(
                recorded_agent_events[1],
                SessionEvent::Thought(entry)
                    if entry.thought == b"The answer is 4." && entry.reasoning.is_none()
            ),
        "Gemini AHR did not contain the exact terminal and ordered UserInput/Thought evidence; {}",
        log.failure_hint()
    );
    log.append("result=ok")?;
    Ok(())
}

/// Exercise two independent fresh launches of the flake-default Qwen package
/// through direct PTYs. Each run must render and submit the punctuation-bearing
/// prompt, route one request locally, and project its launch-owned transcript.
#[tokio::test(flavor = "multi_thread")]
async fn live_qwen_direct_pty_projects_owned_session_twice() -> Result<()> {
    let log = PersistentTestLog::new("live-qwen-direct-pty-owned-session-twice")?;
    let packaged_qwen = current_packaged_qwen(&log)?;
    let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
    anyhow::ensure!(
        scenario_path.is_file(),
        "live Qwen scenario is missing; {}",
        log.failure_hint()
    );

    for attempt in 1..=2 {
        let temp = TempDir::new().context("create isolated direct-PTY Qwen workspace")?;
        write_hostile_qwen_parent_env(temp.path())?;
        let mut harness = NativeTuiHarnessBuilder::new(scenario_path.clone())
            .agent_type(AgentType::Qwen)
            .working_dir(temp.path().to_path_buf())
            .timeout(Duration::from_secs(60))
            .idle_timeout(Duration::from_secs(8))
            .capture_terminal_output(true)
            .agent_launch_override(packaged_qwen.launch.clone())
            .build()
            .await
            .with_context(|| {
                format!(
                    "build direct-PTY Qwen harness attempt {attempt}; {}",
                    log.failure_hint()
                )
            })?;
        let session_id = harness
            .qwen_session_id()
            .context("direct Qwen harness omitted launch session ID")?
            .to_owned();
        // See the Gemini direct-PTY regression: on Windows the harness routes
        // every PTY-driven agent except OpenCode / Grok through `ah agent
        // record` (the ConPTY EOF workaround), so "direct" means
        // "not recorder-backed" only on Unix.
        anyhow::ensure!(
            harness.is_using_recorder() == cfg!(windows),
            "Qwen direct-PTY routing changed: recorder={}, windows={}; {}",
            harness.is_using_recorder(),
            cfg!(windows),
            log.failure_hint()
        );
        log.append(format!(
            "attempt={attempt}\nworkspace={}\nscenario={}\nqwen_version={}\n\
             qwen_output={}\npackaged_qwen={}\nsession_id={session_id}",
            temp.path().display(),
            scenario_path.display(),
            packaged_qwen.version,
            packaged_qwen.out_path.display(),
            packaged_qwen.launch.describe()
        ))?;

        let drive_result =
            tokio::time::timeout(Duration::from_secs(90), harness.send_prompt("What is 2+2?"))
                .await;
        let cleanup_result = harness.cleanup().await;
        let terminal_output = harness.get_captured_output();
        let session_state =
            read_current_qwen_session_state(temp.path(), &session_id, &packaged_qwen.version);
        let request_log_path = temp.path().join("llm-api-proxy-requests.jsonl");
        let request_log = std::fs::read_to_string(&request_log_path);
        let proxy_process_log_path = temp.path().join("llm-api-proxy-process.log");
        let proxy_process_log = std::fs::read_to_string(&proxy_process_log_path);
        let request_log_result = request_log.as_ref().map(String::len);
        log.append(format!(
            "attempt={attempt}\ndrive_result={drive_result:#?}\ncleanup_result={cleanup_result:#?}\n\
             terminal_output={terminal_output:#?}\nsession_state={session_state:#?}\n\
             request_log_path={}\nrequest_log_result={request_log_result:?}\n\
             proxy_process_log_path={}\n\
             proxy_process_log={proxy_process_log:#?}",
            request_log_path.display(),
            proxy_process_log_path.display()
        ))?;

        let events = drive_result
            .with_context(|| {
                format!(
                    "direct-PTY Qwen attempt {attempt} exceeded 90s; {}",
                    log.failure_hint()
                )
            })?
            .with_context(|| {
                format!(
                    "direct-PTY Qwen attempt {attempt} failed; {}",
                    log.failure_hint()
                )
            })?;
        cleanup_result.with_context(|| {
            format!(
                "clean up direct-PTY Qwen attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        let session_state = session_state.with_context(|| {
            format!(
                "inspect direct-PTY Qwen transcript attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        let request_log = request_log.with_context(|| {
            format!(
                "read direct-PTY Qwen request attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        let proxy_process_log = proxy_process_log.with_context(|| {
            format!(
                "read direct-PTY Qwen proxy process log attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        assert_qwen_normalized_provider_request(&request_log, &packaged_qwen.version, &log)?;
        assert_qwen_native_provider_route(&proxy_process_log, &log)?;
        assert_current_qwen_session(&session_state, &session_id, &log)?;
        anyhow::ensure!(
            matches!(
                events.as_slice(),
                [TestEvent::Text { content, .. }] if content == "The answer is 4."
            ) && terminal_output.iter().any(|line| line.contains("What is 2+2?"))
                && terminal_output.iter().any(|line| line.contains("The answer is 4.")),
            "direct-PTY Qwen attempt {attempt} did not render and project the exact turn; {}",
            log.failure_hint()
        );
        log.append(format!("attempt={attempt}\nevents={events:#?}\nresult=ok"))?;
    }
    Ok(())
}

/// Run the same pinned Qwen package through the production recorder. The AHR
/// must contain terminal bytes and exactly one ordered UserInput/Thought pair
/// sourced from the launch-owned native transcript.
#[tokio::test(flavor = "multi_thread")]
async fn live_qwen_owned_session_is_captured_in_ahr() -> Result<()> {
    let log = PersistentTestLog::new("live-qwen-owned-session-captured-in-ahr")?;
    let packaged_qwen = current_packaged_qwen(&log)?;
    let temp = TempDir::new().context("create isolated recorder-backed Qwen workspace")?;
    write_hostile_qwen_parent_env(temp.path())?;
    let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
    let ahr_path = temp.path().join("qwen-live.ahr");
    anyhow::ensure!(
        scenario_path.is_file(),
        "live Qwen scenario is missing; {}",
        log.failure_hint()
    );
    let mut harness = NativeTuiHarnessBuilder::new(scenario_path.clone())
        .agent_type(AgentType::Qwen)
        .working_dir(temp.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .idle_timeout(Duration::from_secs(8))
        .use_recorder(true)
        .ahr_output_file(&ahr_path)
        .agent_launch_override(packaged_qwen.launch.clone())
        .build()
        .await
        .with_context(|| format!("build recorder-backed Qwen harness; {}", log.failure_hint()))?;
    let session_id = harness
        .qwen_session_id()
        .context("recorder Qwen harness omitted launch session ID")?
        .to_owned();
    anyhow::ensure!(
        harness.is_using_recorder(),
        "Qwen recorder regression did not select recorder mode; {}",
        log.failure_hint()
    );
    log.append(format!(
        "workspace={}\nscenario={}\nqwen_version={}\nqwen_output={}\n\
         packaged_qwen={}\nsession_id={session_id}\nahr={}",
        temp.path().display(),
        scenario_path.display(),
        packaged_qwen.version,
        packaged_qwen.out_path.display(),
        packaged_qwen.launch.describe(),
        ahr_path.display()
    ))?;

    let drive_result =
        tokio::time::timeout(Duration::from_secs(90), harness.send_prompt("What is 2+2?")).await;
    let cleanup_result = harness.cleanup().await;
    let session_state =
        read_current_qwen_session_state(temp.path(), &session_id, &packaged_qwen.version);
    let request_log_path = temp.path().join("llm-api-proxy-requests.jsonl");
    let request_log = std::fs::read_to_string(&request_log_path);
    let proxy_process_log_path = temp.path().join("llm-api-proxy-process.log");
    let proxy_process_log = std::fs::read_to_string(&proxy_process_log_path);
    let ahr_result = ah_recorder::AhrReader::new(&ahr_path)
        .with_context(|| format!("open live Qwen AHR; {}", log.failure_hint()))
        .and_then(|mut reader| {
            reader
                .read_all_events()
                .with_context(|| format!("read live Qwen AHR; {}", log.failure_hint()))
        });
    let request_log_result = request_log.as_ref().map(String::len);
    log.append(format!(
        "drive_result={drive_result:#?}\ncleanup_result={cleanup_result:#?}\n\
         session_state={session_state:#?}\nrequest_log_path={}\n\
         request_log_result={request_log_result:?}\n\
         proxy_process_log_path={}\nproxy_process_log={proxy_process_log:#?}\nahr_result={ahr_result:#?}",
        request_log_path.display(),
        proxy_process_log_path.display()
    ))?;

    let events = drive_result
        .with_context(|| {
            format!(
                "recorder-backed Qwen drive exceeded 90s; {}",
                log.failure_hint()
            )
        })?
        .with_context(|| format!("recorder-backed Qwen drive failed; {}", log.failure_hint()))?;
    cleanup_result
        .with_context(|| format!("clean up recorder-backed Qwen; {}", log.failure_hint()))?;
    let session_state = session_state.with_context(|| {
        format!(
            "inspect recorder-backed Qwen transcript; {}",
            log.failure_hint()
        )
    })?;
    let request_log = request_log
        .with_context(|| format!("read recorder-backed Qwen request; {}", log.failure_hint()))?;
    let proxy_process_log = proxy_process_log.with_context(|| {
        format!(
            "read recorder-backed Qwen proxy process log; {}",
            log.failure_hint()
        )
    })?;
    let ahr_events = ahr_result?;
    assert_qwen_normalized_provider_request(&request_log, &packaged_qwen.version, &log)?;
    assert_qwen_native_provider_route(&proxy_process_log, &log)?;
    assert_current_qwen_session(&session_state, &session_id, &log)?;
    anyhow::ensure!(
        matches!(
            events.as_slice(),
            [TestEvent::Text { content, .. }] if content == "The answer is 4."
        ),
        "recorder-backed Qwen projected incorrect events; {}",
        log.failure_hint()
    );

    let mut recorded_session_events = Vec::new();
    let mut terminal_data = Vec::new();
    for event in &ahr_events {
        match event {
            ah_recorder::AhrEvent::AgentEvent { payload, .. } => {
                recorded_session_events.push(
                    serde_json::from_slice::<SessionEvent>(payload).with_context(|| {
                        format!("parse live Qwen AHR agent event; {}", log.failure_hint())
                    })?,
                );
            }
            ah_recorder::AhrEvent::Data { data, .. } => terminal_data.extend_from_slice(data),
            _ => {}
        }
    }
    let terminal_text = String::from_utf8_lossy(&terminal_data);
    let recorded_agent_events = recorded_session_events
        .iter()
        .filter(|event| !matches!(event, SessionEvent::Orchestration(_)))
        .collect::<Vec<_>>();
    let ahr_size = std::fs::metadata(&ahr_path)?.len();
    log.append(format!(
        "events={events:#?}\nahr_size={ahr_size}\nterminal_data_bytes={}\n\
         terminal_has_prompt={}\nterminal_has_answer={}\n\
         recorded_session_events={recorded_session_events:#?}\n\
         recorded_agent_events={recorded_agent_events:#?}",
        terminal_data.len(),
        terminal_text.contains("What is 2+2?"),
        terminal_text.contains("The answer is 4.")
    ))?;
    anyhow::ensure!(
        ahr_size > 64
            && !terminal_data.is_empty()
            && terminal_text.contains("What is 2+2?")
            && terminal_text.contains("The answer is 4.")
            && recorded_agent_events.len() == 2
            && matches!(
                recorded_agent_events[0],
                SessionEvent::UserInput(input) if input.content == b"What is 2+2?"
            )
            && matches!(
                recorded_agent_events[1],
                SessionEvent::Thought(entry)
                    if entry.thought == b"The answer is 4." && entry.reasoning.is_none()
            ),
        "Qwen AHR did not contain exact terminal and ordered UserInput/Thought evidence; {}",
        log.failure_hint()
    );
    log.append("result=ok")?;
    Ok(())
}

/// Drive the installed Codex 0.144.1 TUI through the aggregate-default direct
/// PTY path twice. Each attempt must submit with terminal Enter, call the local
/// Responses proxy, persist the current isolated rollout shape, and project the
/// exact assistant response through the production Codex session watcher.
#[tokio::test(flavor = "multi_thread")]
async fn live_codex_direct_pty_projects_current_rollout_twice() -> Result<()> {
    let log = PersistentTestLog::new("live-codex-direct-pty-current-rollout-twice")?;
    let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
    anyhow::ensure!(
        scenario_path.is_file(),
        "live Codex scenario is missing; {}",
        log.failure_hint()
    );

    for attempt in 1..=2 {
        let temp = TempDir::new().context("create isolated direct-PTY Codex workspace")?;
        let session_root = temp.path().join(".codex/sessions");
        log.append(format!(
            "attempt={attempt}\nworkspace={}\nscenario={}\nsession_root={}",
            temp.path().display(),
            scenario_path.display(),
            session_root.display()
        ))?;

        // Keep aggregate defaults so Unix exercises the real PTY writer. The
        // existing Windows fallback remains recorder-backed by design.
        let mut harness = NativeTuiHarnessBuilder::new(scenario_path.clone())
            .agent_type(AgentType::Codex)
            .working_dir(temp.path().to_path_buf())
            .timeout(Duration::from_secs(60))
            .idle_timeout(Duration::from_secs(8))
            .build()
            .await
            .with_context(|| {
                format!(
                    "build direct-PTY Codex harness attempt {attempt}; {}",
                    log.failure_hint()
                )
            })?;
        anyhow::ensure!(
            harness.is_using_recorder() == cfg!(windows),
            "aggregate-default Codex routing changed: recorder={}, windows={}; {}",
            harness.is_using_recorder(),
            cfg!(windows),
            log.failure_hint()
        );

        let drive_result =
            tokio::time::timeout(Duration::from_secs(90), harness.send_prompt("What is 2+2?"))
                .await;
        // Hold every fallible result until cleanup has attempted to stop the
        // watcher, native Codex child, and mock proxy.
        let rollout_states_before_cleanup = read_codex_rollout_states(&session_root);
        let captured_terminal_output = harness.get_captured_output();
        let proxy_request_log =
            std::fs::read_to_string(temp.path().join("llm-api-proxy-requests.jsonl"));
        let rollout_log = match &rollout_states_before_cleanup {
            Ok(states) => states
                .iter()
                .map(|state| format!("rollout={}\n{}", state.path.display(), state.contents))
                .collect::<Vec<_>>()
                .join("\n"),
            Err(error) => format!("rollout_read_error={error:#}"),
        };
        let evidence_log_result = log.append(format!(
            "attempt={attempt}\ndrive_result={drive_result:#?}\n\
             captured_terminal_output={captured_terminal_output:#?}\n\
             proxy_request_log={proxy_request_log:#?}\n{rollout_log}"
        ));
        let cleanup_result = harness.cleanup().await;
        let cleanup_log_result = log.append(format!(
            "attempt={attempt}\ncleanup_result={cleanup_result:#?}"
        ));
        evidence_log_result?;
        cleanup_log_result?;

        let events = drive_result
            .with_context(|| {
                format!(
                    "direct-PTY Codex attempt {attempt} exceeded 90s; {}",
                    log.failure_hint()
                )
            })?
            .with_context(|| {
                format!(
                    "direct-PTY Codex attempt {attempt} failed; {}",
                    log.failure_hint()
                )
            })?;
        cleanup_result.with_context(|| {
            format!(
                "clean up direct-PTY Codex attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        let rollout_states_before_cleanup = rollout_states_before_cleanup.with_context(|| {
            format!(
                "inspect direct-PTY Codex rollout attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        let proxy_request_log = proxy_request_log.with_context(|| {
            format!(
                "read direct-PTY Codex Responses request attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        assert_codex_responses_request(&proxy_request_log, &log)?;
        assert_current_codex_rollout(&rollout_states_before_cleanup, temp.path(), &log)?;
        anyhow::ensure!(
            matches!(
                events.as_slice(),
                [TestEvent::Text { content, .. }] if content == "The answer is 4."
            ),
            "direct-PTY Codex attempt {attempt} returned incorrect projected events; {}",
            log.failure_hint()
        );
        log.append(format!("attempt={attempt}\nevents={events:#?}\nresult=ok"))?;
    }

    Ok(())
}

/// Run the installed Codex TUI behind `ah agent record`. This proves that
/// production recorder discovery follows the explicit isolated `CODEX_HOME`,
/// recognizes the current rollout path/format, and records only the exact
/// semantic UserInput/Thought pair in order.
#[tokio::test(flavor = "multi_thread")]
async fn live_codex_current_rollout_is_captured_in_ahr() -> Result<()> {
    let log = PersistentTestLog::new("live-codex-current-rollout-captured-in-ahr")?;
    let temp = TempDir::new().context("create isolated recorder-backed Codex workspace")?;
    let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
    let session_root = temp.path().join(".codex/sessions");
    let ahr_path = temp.path().join("codex-live.ahr");
    log.append(format!(
        "workspace={}\nscenario={}\nsession_root={}\nahr={}",
        temp.path().display(),
        scenario_path.display(),
        session_root.display(),
        ahr_path.display()
    ))?;
    anyhow::ensure!(
        scenario_path.is_file(),
        "live Codex scenario is missing; {}",
        log.failure_hint()
    );

    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Codex)
        .working_dir(temp.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .idle_timeout(Duration::from_secs(8))
        .use_recorder(true)
        .ahr_output_file(&ahr_path)
        .build()
        .await
        .with_context(|| {
            format!(
                "build recorder-backed Codex harness; {}",
                log.failure_hint()
            )
        })?;
    anyhow::ensure!(
        harness.is_using_recorder(),
        "Codex recorder regression did not select recorder mode; {}",
        log.failure_hint()
    );

    let drive_result =
        tokio::time::timeout(Duration::from_secs(90), harness.send_prompt("What is 2+2?")).await;
    let rollout_states_before_cleanup = read_codex_rollout_states(&session_root);
    let proxy_request_log =
        std::fs::read_to_string(temp.path().join("llm-api-proxy-requests.jsonl"));
    let rollout_log = match &rollout_states_before_cleanup {
        Ok(states) => states
            .iter()
            .map(|state| format!("rollout={}\n{}", state.path.display(), state.contents))
            .collect::<Vec<_>>()
            .join("\n"),
        Err(error) => format!("rollout_read_error={error:#}"),
    };
    let evidence_log_result = log.append(format!(
        "drive_result={drive_result:#?}\nproxy_request_log={proxy_request_log:#?}\n{rollout_log}"
    ));
    let cleanup_result = harness.cleanup().await;
    let cleanup_log_result = log.append(format!("cleanup_result={cleanup_result:#?}"));
    evidence_log_result?;
    cleanup_log_result?;

    let events = drive_result
        .with_context(|| {
            format!(
                "recorder-backed Codex drive exceeded 90s; {}",
                log.failure_hint()
            )
        })?
        .with_context(|| format!("recorder-backed Codex drive failed; {}", log.failure_hint()))?;
    cleanup_result
        .with_context(|| format!("clean up recorder-backed Codex; {}", log.failure_hint()))?;
    let rollout_states_before_cleanup = rollout_states_before_cleanup.with_context(|| {
        format!(
            "inspect recorder-backed Codex rollout; {}",
            log.failure_hint()
        )
    })?;
    let proxy_request_log = proxy_request_log.with_context(|| {
        format!(
            "read recorder-backed Codex Responses request; {}",
            log.failure_hint()
        )
    })?;
    assert_codex_responses_request(&proxy_request_log, &log)?;
    assert_current_codex_rollout(&rollout_states_before_cleanup, temp.path(), &log)?;
    anyhow::ensure!(
        matches!(
            events.as_slice(),
            [TestEvent::Text { content, .. }] if content == "The answer is 4."
        ),
        "recorder-backed Codex returned incorrect projected events; {}",
        log.failure_hint()
    );

    let mut reader = ah_recorder::AhrReader::new(&ahr_path)
        .with_context(|| format!("open live Codex AHR; {}", log.failure_hint()))?;
    let ahr_events = reader
        .read_all_events()
        .with_context(|| format!("read live Codex AHR; {}", log.failure_hint()))?;
    let mut recorded_session_events = Vec::new();
    for event in &ahr_events {
        if let ah_recorder::AhrEvent::AgentEvent { payload, .. } = event {
            recorded_session_events.push(
                serde_json::from_slice::<SessionEvent>(payload).with_context(|| {
                    format!("parse live Codex AHR agent event; {}", log.failure_hint())
                })?,
            );
        }
    }
    let recorded_agent_events = recorded_session_events
        .iter()
        .filter(|event| !matches!(event, SessionEvent::Orchestration(_)))
        .collect::<Vec<_>>();
    log.append(format!(
        "events={events:#?}\nahr_events={ahr_events:#?}\n\
         recorded_session_events={recorded_session_events:#?}\n\
         recorded_agent_events={recorded_agent_events:#?}"
    ))?;
    anyhow::ensure!(
        recorded_agent_events.len() == 2
            && matches!(
                recorded_agent_events[0],
                SessionEvent::UserInput(input) if input.content == b"What is 2+2?"
            )
            && matches!(
                recorded_agent_events[1],
                SessionEvent::Thought(entry)
                    if entry.thought == b"The answer is 4." && entry.reasoning.is_none()
            ),
        "Codex AHR native events were not the exact ordered UserInput/Thought pair; {}",
        log.failure_hint()
    );
    log.append("result=ok")?;
    Ok(())
}

/// Drive the uniquely pinned packaged Claude TUI twice through the same direct
/// PTY path used by the aggregate. Each run must start fresh, wait for the real
/// composer, submit with terminal Enter, and own exactly one isolated session.
#[tokio::test(flavor = "multi_thread")]
async fn live_claude_direct_pty_projects_current_session_twice() -> Result<()> {
    let log = PersistentTestLog::new("live-claude-direct-pty-current-session-twice")?;
    let pinned_version = current_claude_flake_pin(&log)?;
    let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
    anyhow::ensure!(
        scenario_path.is_file(),
        "live Claude scenario is missing; {}",
        log.failure_hint()
    );

    for attempt in 1..=2 {
        let temp = TempDir::new().context("create isolated direct-PTY Claude workspace")?;
        let session_root = dunce::canonicalize(temp.path())?.join(".claude/projects");
        log.append(format!(
            "attempt={attempt}\nworkspace={}\nscenario={}\nsession_root={}",
            temp.path().display(),
            scenario_path.display(),
            session_root.display()
        ))?;
        let mut harness = NativeTuiHarnessBuilder::new(scenario_path.clone())
            .agent_type(AgentType::ClaudeCode)
            .working_dir(temp.path().to_path_buf())
            .timeout(Duration::from_secs(60))
            .idle_timeout(Duration::from_secs(8))
            .build()
            .await
            .with_context(|| {
                format!(
                    "build direct-PTY Claude harness attempt {attempt}; {}",
                    log.failure_hint()
                )
            })?;
        anyhow::ensure!(
            harness.is_using_recorder() == cfg!(windows),
            "aggregate-default Claude routing changed: recorder={}, windows={}; {}",
            harness.is_using_recorder(),
            cfg!(windows),
            log.failure_hint()
        );

        let drive_result =
            tokio::time::timeout(Duration::from_secs(90), harness.send_prompt("What is 2+2?"))
                .await;
        let states_before_cleanup = read_claude_session_states(&session_root);
        let captured_terminal_output = harness.get_captured_output();
        let proxy_request_log =
            std::fs::read_to_string(temp.path().join("llm-api-proxy-requests.jsonl"));
        let transcript_log = match &states_before_cleanup {
            Ok(states) => states
                .iter()
                .map(|state| format!("transcript={}\n{}", state.path.display(), state.contents))
                .collect::<Vec<_>>()
                .join("\n"),
            Err(error) => format!("transcript_read_error={error:#}"),
        };
        let evidence_log_result = log.append(format!(
            "attempt={attempt}\ndrive_result={drive_result:#?}\n\
             captured_terminal_output={captured_terminal_output:#?}\n\
             proxy_request_log={proxy_request_log:#?}\n{transcript_log}"
        ));
        let cleanup_result = harness.cleanup().await;
        let cleanup_log_result = log.append(format!(
            "attempt={attempt}\ncleanup_result={cleanup_result:#?}"
        ));
        evidence_log_result?;
        cleanup_log_result?;

        let events = drive_result
            .with_context(|| {
                format!(
                    "direct-PTY Claude attempt {attempt} exceeded 90s; {}",
                    log.failure_hint()
                )
            })?
            .with_context(|| {
                format!(
                    "direct-PTY Claude attempt {attempt} failed; {}",
                    log.failure_hint()
                )
            })?;
        cleanup_result.with_context(|| {
            format!(
                "clean up direct-PTY Claude attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        let states_before_cleanup = states_before_cleanup.with_context(|| {
            format!(
                "inspect direct-PTY Claude transcript attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        let proxy_request_log = proxy_request_log.with_context(|| {
            format!(
                "read direct-PTY Claude Messages request attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        assert_claude_messages_request(&proxy_request_log, &pinned_version, &log)?;
        assert_current_claude_session(&states_before_cleanup, temp.path(), &pinned_version, &log)?;
        anyhow::ensure!(
            matches!(
                events.as_slice(),
                [TestEvent::Text { content, .. }] if content == "The answer is 4."
            ),
            "direct-PTY Claude attempt {attempt} returned incorrect projected events; {}",
            log.failure_hint()
        );
        log.append(format!("attempt={attempt}\nevents={events:#?}\nresult=ok"))?;
    }
    Ok(())
}

/// Run the packaged Claude TUI through the production `ah agent record` path.
/// The recorder must discover only the explicit canonical config root and fuse
/// exactly the semantic request/response pair into the AHR.
#[tokio::test(flavor = "multi_thread")]
async fn live_claude_current_session_is_captured_in_ahr() -> Result<()> {
    let log = PersistentTestLog::new("live-claude-current-session-captured-in-ahr")?;
    let pinned_version = current_claude_flake_pin(&log)?;
    let temp = TempDir::new().context("create isolated recorder-backed Claude workspace")?;
    let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
    let session_root = dunce::canonicalize(temp.path())?.join(".claude/projects");
    let ahr_path = temp.path().join("claude-live.ahr");
    log.append(format!(
        "workspace={}\nscenario={}\nsession_root={}\nahr={}",
        temp.path().display(),
        scenario_path.display(),
        session_root.display(),
        ahr_path.display()
    ))?;
    anyhow::ensure!(
        scenario_path.is_file(),
        "live Claude scenario is missing; {}",
        log.failure_hint()
    );

    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::ClaudeCode)
        .working_dir(temp.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .idle_timeout(Duration::from_secs(8))
        .use_recorder(true)
        .ahr_output_file(&ahr_path)
        .build()
        .await
        .with_context(|| {
            format!(
                "build recorder-backed Claude harness; {}",
                log.failure_hint()
            )
        })?;
    anyhow::ensure!(
        harness.is_using_recorder(),
        "Claude recorder regression did not select recorder mode; {}",
        log.failure_hint()
    );

    let drive_result =
        tokio::time::timeout(Duration::from_secs(90), harness.send_prompt("What is 2+2?")).await;
    let states_before_cleanup = read_claude_session_states(&session_root);
    let proxy_request_log =
        std::fs::read_to_string(temp.path().join("llm-api-proxy-requests.jsonl"));
    let transcript_log = match &states_before_cleanup {
        Ok(states) => states
            .iter()
            .map(|state| format!("transcript={}\n{}", state.path.display(), state.contents))
            .collect::<Vec<_>>()
            .join("\n"),
        Err(error) => format!("transcript_read_error={error:#}"),
    };
    let evidence_log_result = log.append(format!(
        "drive_result={drive_result:#?}\nproxy_request_log={proxy_request_log:#?}\n{transcript_log}"
    ));
    let cleanup_result = harness.cleanup().await;
    let cleanup_log_result = log.append(format!("cleanup_result={cleanup_result:#?}"));
    evidence_log_result?;
    cleanup_log_result?;

    let events = drive_result
        .with_context(|| {
            format!(
                "recorder-backed Claude drive exceeded 90s; {}",
                log.failure_hint()
            )
        })?
        .with_context(|| {
            format!(
                "recorder-backed Claude drive failed; {}",
                log.failure_hint()
            )
        })?;
    cleanup_result
        .with_context(|| format!("clean up recorder-backed Claude; {}", log.failure_hint()))?;
    let states_before_cleanup = states_before_cleanup.with_context(|| {
        format!(
            "inspect recorder-backed Claude transcript; {}",
            log.failure_hint()
        )
    })?;
    let proxy_request_log = proxy_request_log.with_context(|| {
        format!(
            "read recorder-backed Claude Messages request; {}",
            log.failure_hint()
        )
    })?;
    assert_claude_messages_request(&proxy_request_log, &pinned_version, &log)?;
    assert_current_claude_session(&states_before_cleanup, temp.path(), &pinned_version, &log)?;
    anyhow::ensure!(
        matches!(
            events.as_slice(),
            [TestEvent::Text { content, .. }] if content == "The answer is 4."
        ),
        "recorder-backed Claude returned incorrect projected events; {}",
        log.failure_hint()
    );

    let mut reader = ah_recorder::AhrReader::new(&ahr_path)
        .with_context(|| format!("open live Claude AHR; {}", log.failure_hint()))?;
    let ahr_events = reader
        .read_all_events()
        .with_context(|| format!("read live Claude AHR; {}", log.failure_hint()))?;
    let mut recorded_session_events = Vec::new();
    for event in &ahr_events {
        if let ah_recorder::AhrEvent::AgentEvent { payload, .. } = event {
            recorded_session_events.push(
                serde_json::from_slice::<SessionEvent>(payload).with_context(|| {
                    format!("parse live Claude AHR agent event; {}", log.failure_hint())
                })?,
            );
        }
    }
    // Orchestration records are recorder control-plane events. Claude's mode,
    // permission, attachment, title, and turn-duration bootstrap records are
    // filtered by the native session projector; no conversational event may be
    // discarded here.
    let recorded_agent_events = recorded_session_events
        .iter()
        .filter(|event| !matches!(event, SessionEvent::Orchestration(_)))
        .collect::<Vec<_>>();
    log.append(format!(
        "events={events:#?}\nahr_events={ahr_events:#?}\n\
         recorded_session_events={recorded_session_events:#?}\n\
         recorded_agent_events={recorded_agent_events:#?}"
    ))?;
    anyhow::ensure!(
        recorded_agent_events.len() == 2
            && matches!(
                recorded_agent_events[0],
                SessionEvent::UserInput(input) if input.content == b"What is 2+2?"
            )
            && matches!(
                recorded_agent_events[1],
                SessionEvent::Thought(entry)
                    if entry.thought == b"The answer is 4." && entry.reasoning.is_none()
            ),
        "Claude AHR native events were not the exact ordered UserInput/Thought pair; {}",
        log.failure_hint()
    );
    log.append("result=ok")?;
    Ok(())
}

/// Exercise the same aggregate-default `NativeTuiHarness::send_prompt` route:
/// direct PTY on Unix and the required recorder fallback on Windows. A created
/// `sessions.db` is not enough: the real packaged Goose must accept the terminal
/// submission, persist both messages, and project its assistant message through
/// the live watcher.
#[tokio::test(flavor = "multi_thread")]
async fn live_goose_direct_pty_send_prompt_projects_session_events() -> Result<()> {
    let log = PersistentTestLog::new("live-goose-direct-pty-send-prompt-projects-events")?;
    assert_goose_version_matches_flake_pin(&log)?;
    let temp = TempDir::new().context("create isolated direct-PTY Goose workspace")?;
    let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
    let database = goose_sessions_db_path_under_path_root(&goose_isolated_path_root(temp.path()));
    log.append(format!(
        "workspace={}\nscenario={}\ndatabase={}",
        temp.path().display(),
        scenario_path.display(),
        database.display()
    ))?;
    anyhow::ensure!(
        scenario_path.is_file(),
        "live Goose scenario is missing; {}",
        log.failure_hint()
    );

    // Deliberately retain the builder defaults for recorder/auto-answer. This
    // is the aggregate smoke path: a real PTY writer drives Goose directly on
    // Unix, while Windows takes the harness's required recorder fallback.
    // `send_prompt` returns only events projected by the session-file watcher.
    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Goose)
        .working_dir(temp.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .idle_timeout(Duration::from_secs(8))
        .build()
        .await
        .with_context(|| format!("build direct-PTY Goose harness; {}", log.failure_hint()))?;
    anyhow::ensure!(
        harness.is_using_recorder() == cfg!(windows),
        "aggregate-default Goose routing changed: recorder={}, windows={}; {}",
        harness.is_using_recorder(),
        cfg!(windows),
        log.failure_hint()
    );

    let drive_result =
        tokio::time::timeout(Duration::from_secs(90), harness.send_prompt("What is 2+2?")).await;
    let database_state_before_cleanup = read_goose_database_state(&database);
    // The proxy request log is the only record of what Goose actually asked
    // for. Without it, "the model returned an empty response" names the
    // symptom and nothing else; the Claude and Codex live tests already keep
    // theirs.
    let proxy_request_log =
        std::fs::read_to_string(temp.path().join("llm-api-proxy-requests.jsonl"));
    let evidence_log_result = log.append(format!(
        "database_state_before_cleanup={database_state_before_cleanup:#?}\n\
         proxy_request_log={proxy_request_log:#?}\n\
         drive_result={drive_result:#?}"
    ));
    let cleanup_result = harness.cleanup().await;
    let cleanup_log_result = log.append(format!("cleanup_result={cleanup_result:#?}"));
    evidence_log_result?;
    cleanup_log_result?;
    let events = drive_result
        .with_context(|| {
            format!(
                "direct-PTY Goose drive exceeded 90s; {}",
                log.failure_hint()
            )
        })?
        .with_context(|| format!("direct-PTY Goose drive failed; {}", log.failure_hint()))?;
    cleanup_result.with_context(|| format!("clean up direct-PTY Goose; {}", log.failure_hint()))?;
    let database_state_before_cleanup = database_state_before_cleanup
        .with_context(|| format!("inspect direct-PTY Goose database; {}", log.failure_hint()))?;

    let persisted_exact_pair = match database_state_before_cleanup.as_ref() {
        Some(state) if state.session_ids.len() == 1 => {
            let session_id = &state.session_ids[0];
            // goose 1.50.1 also persists its OWN `<turn-context>` row (current
            // time, working directory, todo reminder) as a separate `user`
            // message. goose's system prompt says of that block: "Use it to
            // stay oriented, but do not treat it as part of the user's
            // request", and the session watcher does not project it
            // (`GooseSessionWatcher::is_turn_context_envelope`). It is goose's
            // bookkeeping, not a conversational turn, so the CONVERSATION this
            // test describes is still exactly one prompt and one answer.
            let conversation = state
                .messages
                .iter()
                .filter(|(_, _, content)| !goose_turn_context_message(content))
                .cloned()
                .collect::<Vec<_>>();
            conversation
                == vec![
                    (
                        session_id.clone(),
                        "user".to_string(),
                        serde_json::json!([{ "type": "text", "text": "What is 2+2?" }]),
                    ),
                    (
                        session_id.clone(),
                        "assistant".to_string(),
                        serde_json::json!([{ "type": "text", "text": "The answer is 4." }]),
                    ),
                ]
        }
        _ => false,
    };
    anyhow::ensure!(
        persisted_exact_pair,
        "packaged Goose did not persist exactly one session with the exact ordered \
         direct-PTY user/assistant pair: {database_state_before_cleanup:#?}; {}",
        log.failure_hint()
    );
    anyhow::ensure!(
        matches!(
            events.as_slice(),
            [TestEvent::Text { content, .. }] if content == "The answer is 4."
        ),
        "direct-PTY Goose returned incorrect projected session events: {events:#?}; {}",
        log.failure_hint()
    );
    log.append(format!("events={events:#?}\nresult=ok"))?;
    Ok(())
}

/// Exercise the aggregate-default packaged Copilot route: direct PTY on Unix
/// and the required recorder fallback on Windows. Success requires both the
/// exact authoritative `events.jsonl` conversation and the exact assistant
/// event projected by the reusable Copilot session watcher.
#[tokio::test(flavor = "multi_thread")]
async fn live_copilot_direct_pty_send_prompt_projects_session_events() -> Result<()> {
    let log = PersistentTestLog::new("live-copilot-direct-pty-send-prompt-projects-events")?;
    let temp = TempDir::new().context("create isolated direct-PTY Copilot workspace")?;
    let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
    let session_root = temp.path().join(".copilot/session-state");
    log.append(format!(
        "workspace={}\nscenario={}\nsession_root={}",
        temp.path().display(),
        scenario_path.display(),
        session_root.display()
    ))?;
    anyhow::ensure!(
        scenario_path.is_file(),
        "live Copilot scenario is missing; {}",
        log.failure_hint()
    );

    // Retain the aggregate defaults. In particular, do not opt into the
    // recorder on Unix: this regression covers NativeTuiHarness's direct PTY
    // writer and send_prompt path, not a headless/prompt-mode substitute.
    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Copilot)
        .working_dir(temp.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .idle_timeout(Duration::from_secs(8))
        .build()
        .await
        .with_context(|| format!("build direct-PTY Copilot harness; {}", log.failure_hint()))?;
    anyhow::ensure!(
        harness.is_using_recorder() == cfg!(windows),
        "aggregate-default Copilot routing changed: recorder={}, windows={}; {}",
        harness.is_using_recorder(),
        cfg!(windows),
        log.failure_hint()
    );

    let drive_result =
        tokio::time::timeout(Duration::from_secs(90), harness.send_prompt("What is 2+2?")).await;
    // Inspect the live state before cleanup terminates Copilot. Keep every
    // fallible result until after cleanup so failures cannot leak the real CLI
    // or mock proxy process.
    let session_states_before_cleanup = read_copilot_session_states(&session_root);
    // The version the harness PROVED the launched Copilot to be, resolved by
    // running that exact launch under the exact isolated environment it is
    // driven in. Copilot re-execs the highest build it finds in any of its
    // package caches, so this — not the install directory's name — is what the
    // test actually drove.
    let launched_copilot_version = harness.copilot_version();
    let pinned_copilot_version = pinned_copilot_version(&log)?;
    let evidence_log_result = log.append(format!(
        "session_states_before_cleanup={session_states_before_cleanup:#?}\n\
         launched_copilot_version={launched_copilot_version:?}\n\
         pinned_copilot_version={pinned_copilot_version}\n\
         drive_result={drive_result:#?}"
    ));
    let cleanup_result = harness.cleanup().await;
    let cleanup_log_result = log.append(format!("cleanup_result={cleanup_result:#?}"));
    evidence_log_result?;
    cleanup_log_result?;
    anyhow::ensure!(
        launched_copilot_version.as_deref() == Some(pinned_copilot_version.as_str()),
        "the driven Copilot was not the pinned {pinned_copilot_version} build: \
         {launched_copilot_version:?}. Copilot self-updates its package cache in place, so \
         re-install the pin (scripts\\windows-devenv\\windows-diy-sync.ps1 on Windows) rather \
         than accepting the drifted build; {}",
        log.failure_hint()
    );

    let events = drive_result
        .with_context(|| {
            format!(
                "direct-PTY Copilot drive exceeded 90s; {}",
                log.failure_hint()
            )
        })?
        .with_context(|| format!("direct-PTY Copilot drive failed; {}", log.failure_hint()))?;
    cleanup_result
        .with_context(|| format!("clean up direct-PTY Copilot; {}", log.failure_hint()))?;
    let session_states_before_cleanup = session_states_before_cleanup.with_context(|| {
        format!(
            "inspect direct-PTY Copilot events.jsonl; {}",
            log.failure_hint()
        )
    })?;

    anyhow::ensure!(
        session_states_before_cleanup.len() == 1,
        "packaged Copilot did not persist exactly one isolated session: \
         {session_states_before_cleanup:#?}; {}",
        log.failure_hint()
    );
    let state = &session_states_before_cleanup[0];
    let ambient_session_root = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/nonexistent-ambient-home"))
        .join(".copilot/session-state");
    anyhow::ensure!(
        state.events_path.starts_with(&session_root)
            && !state.events_path.starts_with(&ambient_session_root),
        "Copilot state escaped the isolated test home: {}; {}",
        state.events_path.display(),
        log.failure_hint()
    );
    let persisted_session_id = state
        .events_path
        .parent()
        .and_then(std::path::Path::file_name)
        .and_then(|name| name.to_str())
        .context("persisted Copilot events.jsonl has no session UUID parent")?;
    anyhow::ensure!(
        state.event_count == 7
            && state.session_start["sessionId"] == persisted_session_id
            && state.session_start["producer"] == "copilot-agent"
            && state.session_start["copilotVersion"] == pinned_copilot_version.as_str()
            && state.session_start["context"]["cwd"] == temp.path().to_string_lossy().as_ref(),
        "unexpected packaged Copilot session.start metadata: {:#?}; {}",
        state.session_start,
        log.failure_hint()
    );
    anyhow::ensure!(
        state.messages
            == vec![
                ("user.message".to_string(), "What is 2+2?".to_string()),
                (
                    "assistant.message".to_string(),
                    "The answer is 4.".to_string()
                ),
            ],
        "packaged Copilot did not persist the exact ordered direct-PTY \
         request/response pair: {state:#?}; {}",
        log.failure_hint()
    );
    anyhow::ensure!(
        matches!(
            events.as_slice(),
            [TestEvent::Text { content, .. }] if content == "The answer is 4."
        ),
        "direct-PTY Copilot returned incorrect projected session events: {events:#?}; {}",
        log.failure_hint()
    );
    log.append(format!("events={events:#?}\nresult=ok"))?;
    Ok(())
}

/// Run the packaged Copilot TUI behind the production recorder. This covers
/// recorder-side root discovery and AHR fusion independently of the harness's
/// direct session watcher.
#[tokio::test(flavor = "multi_thread")]
async fn live_copilot_events_jsonl_is_captured_in_ahr() -> Result<()> {
    let log = PersistentTestLog::new("live-copilot-events-jsonl-is-captured-in-ahr")?;
    let temp = TempDir::new().context("create isolated recorder-backed Copilot workspace")?;
    let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
    let session_root = temp.path().join(".copilot/session-state");
    let ahr_path = temp.path().join("copilot-live.ahr");
    log.append(format!(
        "workspace={}\nscenario={}\nsession_root={}\nahr={}",
        temp.path().display(),
        scenario_path.display(),
        session_root.display(),
        ahr_path.display()
    ))?;
    anyhow::ensure!(
        scenario_path.is_file(),
        "live Copilot scenario is missing; {}",
        log.failure_hint()
    );

    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Copilot)
        .working_dir(temp.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .idle_timeout(Duration::from_secs(8))
        .use_recorder(true)
        .ahr_output_file(&ahr_path)
        .build()
        .await
        .with_context(|| {
            format!(
                "build recorder-backed Copilot harness; {}",
                log.failure_hint()
            )
        })?;

    let drive_result =
        tokio::time::timeout(Duration::from_secs(90), harness.send_prompt("What is 2+2?")).await;
    let states_before_cleanup = read_copilot_session_states(&session_root);
    let evidence_log_result = log.append(format!(
        "states_before_cleanup={states_before_cleanup:#?}\ndrive_result={drive_result:#?}"
    ));
    let cleanup_result = harness.cleanup().await;
    let cleanup_log_result = log.append(format!("cleanup_result={cleanup_result:#?}"));
    evidence_log_result?;
    cleanup_log_result?;

    let events = drive_result
        .with_context(|| {
            format!(
                "recorder-backed Copilot drive exceeded 90s; {}",
                log.failure_hint()
            )
        })?
        .with_context(|| {
            format!(
                "recorder-backed Copilot drive failed; {}",
                log.failure_hint()
            )
        })?;
    cleanup_result
        .with_context(|| format!("clean up recorder-backed Copilot; {}", log.failure_hint()))?;
    let states_before_cleanup = states_before_cleanup.with_context(|| {
        format!(
            "inspect recorder-backed Copilot events.jsonl; {}",
            log.failure_hint()
        )
    })?;
    anyhow::ensure!(
        states_before_cleanup.len() == 1
            && states_before_cleanup[0].messages
                == vec![
                    ("user.message".to_string(), "What is 2+2?".to_string()),
                    (
                        "assistant.message".to_string(),
                        "The answer is 4.".to_string()
                    ),
                ],
        "recorder-backed Copilot did not persist the exact isolated turn: {states_before_cleanup:#?}; {}",
        log.failure_hint()
    );
    anyhow::ensure!(
        events.iter().any(|event| matches!(
            event,
            TestEvent::Text { content, .. } if content == "The answer is 4."
        )),
        "recorder-backed Copilot watcher did not project the exact answer: {events:#?}; {}",
        log.failure_hint()
    );

    let mut reader = ah_recorder::AhrReader::new(&ahr_path)
        .with_context(|| format!("open live Copilot AHR; {}", log.failure_hint()))?;
    let ahr_events = reader
        .read_all_events()
        .with_context(|| format!("read live Copilot AHR; {}", log.failure_hint()))?;
    let mut recorded_session_events = Vec::new();
    for event in &ahr_events {
        if let ah_recorder::AhrEvent::AgentEvent { payload, .. } = event {
            recorded_session_events.push(
                serde_json::from_slice::<SessionEvent>(payload).with_context(|| {
                    format!("parse live Copilot AHR agent event; {}", log.failure_hint())
                })?,
            );
        }
    }
    let recorded_agent_events = recorded_session_events
        .iter()
        .filter(|event| !matches!(event, SessionEvent::Orchestration(_)))
        .collect::<Vec<_>>();
    log.append(format!(
        "events={events:#?}\nahr_events={ahr_events:#?}\nrecorded_session_events={recorded_session_events:#?}\nrecorded_agent_events={recorded_agent_events:#?}"
    ))?;
    anyhow::ensure!(
        recorded_agent_events.len() == 2
            && matches!(
                recorded_agent_events[0],
                SessionEvent::UserInput(input) if input.content == b"What is 2+2?"
            )
            && matches!(
                recorded_agent_events[1],
                SessionEvent::Thought(entry)
                    if entry.thought == b"The answer is 4." && entry.reasoning.is_none()
            ),
        "Copilot AHR native events were not the exact ordered request/response pair: {recorded_agent_events:#?}; {}",
        log.failure_hint()
    );
    log.append("result=ok")?;
    Ok(())
}

/// Run the packaged Goose through its real native TUI and production recorder.
/// The test must obtain its response from the current SQLite store, while the
/// recorder independently discovers that same store and persists the user
/// request into the resulting AHR agent-event stream.
#[tokio::test(flavor = "multi_thread")]
async fn live_goose_sqlite_session_is_captured_in_ahr() -> Result<()> {
    let log = PersistentTestLog::new("live-goose-sqlite-session-is-captured-in-ahr")?;
    assert_goose_version_matches_flake_pin(&log)?;
    let temp = TempDir::new().context("create isolated live Goose workspace")?;
    let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
    let ahr_path = temp.path().join("goose-live.ahr");
    let database = goose_sessions_db_path_under_path_root(&goose_isolated_path_root(temp.path()));
    let wal_path = database.with_file_name("sessions.db-wal");
    log.append(format!(
        "workspace={}\nscenario={}\ndatabase={}\nahr={}",
        temp.path().display(),
        scenario_path.display(),
        database.display(),
        ahr_path.display()
    ))?;
    anyhow::ensure!(
        scenario_path.is_file(),
        "live Goose scenario is missing; {}",
        log.failure_hint()
    );

    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Goose)
        .working_dir(temp.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .idle_timeout(Duration::from_secs(8))
        .use_recorder(true)
        .ahr_output_file(&ahr_path)
        .build()
        .await
        .with_context(|| format!("build live Goose harness; {}", log.failure_hint()))?;

    let drive_result =
        tokio::time::timeout(Duration::from_secs(90), harness.send_prompt("What is 2+2?")).await;
    let database_present_before_cleanup = database.is_file();
    let wal_present_before_cleanup = wal_path.is_file();
    // See the direct-PTY sibling: keep the wire record, because the workspace
    // is a TempDir and is gone by the time the failure is read.
    let proxy_request_log =
        std::fs::read_to_string(temp.path().join("llm-api-proxy-requests.jsonl"));
    log.append(format!(
        "database_present_before_cleanup={database_present_before_cleanup}\n\
         wal_present_before_cleanup={wal_present_before_cleanup}\n\
         proxy_request_log={proxy_request_log:#?}\n\
         drive_result={drive_result:#?}"
    ))?;
    let cleanup_result = harness.cleanup().await;
    let events = drive_result
        .with_context(|| format!("live Goose drive exceeded 90s; {}", log.failure_hint()))?
        .with_context(|| format!("live Goose drive failed; {}", log.failure_hint()))?;
    cleanup_result.with_context(|| format!("clean up live Goose; {}", log.failure_hint()))?;

    anyhow::ensure!(
        database_present_before_cleanup && database.is_file(),
        "packaged Goose did not create isolated sessions.db; {}",
        log.failure_hint()
    );
    anyhow::ensure!(
        wal_present_before_cleanup,
        "packaged Goose never exposed its sessions.db WAL while live; {}",
        log.failure_hint()
    );
    anyhow::ensure!(
        events.iter().any(|event| matches!(
            event,
            TestEvent::Text { content, .. } if content == "The answer is 4."
        )),
        "native watcher did not capture Goose's exact assistant response; {}",
        log.failure_hint()
    );

    let connection = Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("open packaged Goose sessions.db; {}", log.failure_hint()))?;
    let schema_version = connection
        .query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get::<_, i64>(0)
        })
        .with_context(|| format!("read Goose schema version; {}", log.failure_hint()))?;
    let session_count = connection
        .query_row("SELECT COUNT(*) FROM sessions", [], |row| {
            row.get::<_, i64>(0)
        })
        .with_context(|| format!("count Goose sessions; {}", log.failure_hint()))?;
    let message_count = connection
        .query_row("SELECT COUNT(*) FROM messages", [], |row| {
            row.get::<_, i64>(0)
        })
        .with_context(|| format!("count Goose messages; {}", log.failure_hint()))?;
    anyhow::ensure!(
        schema_version >= 8 && session_count == 1 && message_count >= 2,
        "unexpected packaged Goose SQLite state: schema={schema_version} sessions={session_count} messages={message_count}; {}",
        log.failure_hint()
    );

    let mut reader = ah_recorder::AhrReader::new(&ahr_path)
        .with_context(|| format!("open live Goose AHR; {}", log.failure_hint()))?;
    let ahr_events = reader
        .read_all_events()
        .with_context(|| format!("read live Goose AHR; {}", log.failure_hint()))?;
    let mut recorded_session_events = Vec::new();
    for event in &ahr_events {
        if let ah_recorder::AhrEvent::AgentEvent { payload, .. } = event {
            recorded_session_events.push(
                serde_json::from_slice::<SessionEvent>(payload).with_context(|| {
                    format!("parse live Goose AHR agent event; {}", log.failure_hint())
                })?,
            );
        }
    }
    // The recorder emits orchestration metadata through the same AHR envelope.
    // Exclude that control plane while requiring the native Goose projection to
    // contain exactly the request and response, with no extra agent events.
    let recorded_agent_events = recorded_session_events
        .iter()
        .filter(|event| !matches!(event, SessionEvent::Orchestration(_)))
        .collect::<Vec<_>>();
    log.append(format!(
        "schema_version={schema_version}\nsession_count={session_count}\n\
         message_count={message_count}\nevents={events:#?}\n\
         ahr_events={ahr_events:#?}\nrecorded_session_events={recorded_session_events:#?}\n\
         recorded_agent_events={recorded_agent_events:#?}"
    ))?;
    anyhow::ensure!(
        recorded_agent_events.len() == 2
            && matches!(
                recorded_agent_events[0],
                SessionEvent::UserInput(input) if input.content == b"What is 2+2?"
            )
            && matches!(
                recorded_agent_events[1],
                SessionEvent::Thought(entry)
                    if entry.thought == b"The answer is 4." && entry.reasoning.is_none()
            ),
        "Goose AHR native agent events were not the exact ordered request/response pair: {recorded_agent_events:#?}; {}",
        log.failure_hint()
    );
    log.append("result=ok")?;
    Ok(())
}

#[cfg(test)]
mod documentation_tests {
    use super::*;

    /// This test documents the NativeTuiHarness architecture without
    /// requiring any external dependencies to be available.
    #[tokio::test]
    async fn test_harness_architecture_documentation() {
        // NativeTuiHarness provides a TestHarness implementation that:
        //
        // 1. Creates a PTY using portable-pty
        // 2. Spawns the agent in native TUI mode (not ACP mode)
        // 3. Starts LLM API Proxy for scenario playback
        // 4. Monitors agent's session file using SessionFileWatcher
        // 5. Converts SessionFileEvent to TestEvent for unified assertions
        //
        // Key differences from ACP Client Harness:
        // - Agent runs in native TUI mode, not ACP mode
        // - Input is sent via PTY stdin, not ACP protocol
        // - Events come from session file watching, not ACP responses
        // - No direct ACP JSON-RPC communication
        //
        // Key differences from LocalTaskHarness:
        // - Uses PTY for terminal emulation
        // - Agent is spawned directly, not via TaskManager
        // - Session file watching instead of recording socket
        //
        // Architecture diagram:
        //
        // User Prompt -> PTY stdin -> Agent (Native TUI Mode)
        //                                  |
        //                                  +-- LLM API Proxy (scenario playback)
        //                                  |
        //                                  +-- Session File
        //                                         |
        //                                         v
        //                                  SessionFileWatcher
        //                                         |
        //                                         v
        //                                  SessionFileEvent -> TestEvent
        //
        // This architecture enables:
        // - Testing agent's native TUI behavior
        // - Verifying session file format compatibility
        // - Running scenarios without ACP infrastructure
        // - Comparing native TUI vs ACP mode behavior

        info!("NativeTuiHarness architecture documented");
    }
}

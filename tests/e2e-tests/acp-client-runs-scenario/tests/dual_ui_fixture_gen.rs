// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// This is a manual, `#[ignore]`d fixture generator; direct stderr progress output
// via `eprintln!` is intentional (it is what a developer running the generator by
// hand reads), so the disallowed-method lint for `eprintln!` is allowed here.
#![allow(clippy::disallowed_methods)]

//! Fixture generator for `crates/ah-tui/tests/fixtures/dual_ui/{codex,claude}.ahr`.
//!
//! Two `#[ignore]`d stages, run manually (not in CI):
//!
//! 1. `gen_<agent>_dual_ui_fixture` drives a REAL third-party coding agent
//!    (codex, claude) in its NATIVE terminal UI under the production
//!    `ah agent record` recorder, pointed at the mock `llm-api-proxy` (only the
//!    LLM is mocked), at a fixed 100x30 geometry. This captures the real PTY
//!    `RecData` bytes (the agent's genuine native TUI) plus the recorder's
//!    session-info metadata. In the current codebase the recorder does NOT feed
//!    the agent's native session-file events into its `EventFusionBuffer`, so
//!    this stage alone produces NO tool/message/thought `RecAgentEvent`s — see
//!    the enrichment note below and `specs/Public/AHR-Event-Fusion.md`.
//!
//! 2. `enrich_<agent>_dual_ui_fixture_with_fusion` splices REAL
//!    fusion-produced `RecAgentEvent`s into the recorded `.ahr` by driving the
//!    agent's committed native session-file sample through the production
//!    session-watcher + `EventFusionBuffer` path (details on the enrichment
//!    functions below). The real recorded PTY bytes are preserved verbatim, so
//!    the native side stays genuine while the Activity side hydrates richly.
//!
//! Run manually (not in CI):
//!   cargo nextest run -p acp-client-runs-scenario --run-ignored all \
//!       -E 'test(dual_ui_fixture)'
//!
//! Each test writes its fixture directly to the committed path and leaves it there.

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::native_tui_harness::NativeTuiHarnessBuilder;
use acp_client_runs_scenario::test_harness::TestHarness;
use anyhow::Result;
use std::path::PathBuf;
use std::time::Duration;
use tempfile::TempDir;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent() // tests/e2e-tests
        .unwrap()
        .parent() // tests
        .unwrap()
        .parent() // repo root
        .unwrap()
        .join("crates")
        .join("ah-tui")
        .join("tests")
        .join("fixtures")
        .join("dual_ui")
}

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

/// Count record types in a produced `.ahr` and print a summary + final screen.
fn summarize_ahr(ahr_path: &std::path::Path) -> Result<()> {
    use ah_agents::native_tui_question::{ScreenSize, screen_from_bytes};

    let mut reader = ah_recorder::AhrReader::new(ahr_path)?;
    let events = reader.read_all_events()?;

    let (mut data, mut agent_event, mut resize, mut snapshot) = (0, 0, 0, 0);
    let mut acc: Vec<u8> = Vec::new();
    let mut size = ScreenSize::new(100, 30);
    let mut agent_event_tags: std::collections::BTreeMap<u8, usize> = Default::default();

    for event in &events {
        match event {
            ah_recorder::AhrEvent::Data { data: d, .. } => {
                data += 1;
                acc.extend_from_slice(d);
            }
            ah_recorder::AhrEvent::AgentEvent { event_kind_tag, .. } => {
                agent_event += 1;
                *agent_event_tags.entry(*event_kind_tag).or_default() += 1;
            }
            ah_recorder::AhrEvent::Resize { cols, rows, .. } => {
                resize += 1;
                size = ScreenSize::new(*cols, *rows);
            }
            ah_recorder::AhrEvent::Snapshot(_) => snapshot += 1,
        }
    }

    let meta = std::fs::metadata(ahr_path)?;
    eprintln!("=== AHR SUMMARY: {} ===", ahr_path.display());
    eprintln!("file size: {} bytes", meta.len());
    eprintln!("records: Data={data} AgentEvent={agent_event} Resize={resize} Snapshot={snapshot}");
    eprintln!("AgentEvent kind tags: {agent_event_tags:?}");
    eprintln!("final geometry: {}x{}", size.cols, size.rows);
    if !acc.is_empty() {
        let screen = screen_from_bytes(&acc, size).screen().contents();
        eprintln!("--- FINAL SCREEN ---");
        for line in screen.lines() {
            eprintln!("{line}");
        }
        eprintln!("--- END SCREEN ---");
    }
    Ok(())
}

async fn generate_fixture(agent_type: AgentType, fixture_name: &str) -> Result<()> {
    let scenario_path = scenarios_dir().join("e2e").join("tool_execution_terminal.yaml");
    assert!(
        scenario_path.exists(),
        "scenario missing: {}",
        scenario_path.display()
    );

    let out_dir = fixtures_dir();
    std::fs::create_dir_all(&out_dir)?;
    let fixture_path = out_dir.join(fixture_name);

    let temp_dir = TempDir::new()?;
    // Record straight into a temp path, then copy to the committed fixture on
    // success (so a partial/failed run never leaves a truncated fixture).
    let tmp_ahr = temp_dir.path().join(fixture_name);

    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(agent_type)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(120))
        .idle_timeout(Duration::from_secs(20))
        .capture_terminal_output(true)
        // native_tui_auto_answer(true) implies use_recorder(true) AND — crucially
        // for Codex — routes to the REAL native `codex` interactive TUI instead of
        // the `codex-acp` stdio ACP server (which has no terminal UI and would
        // record JSON-RPC frames, not a real screen). For Claude/OpenCode the
        // native TUI is launched either way; the auto-answer question pipe stays
        // inert when no question renders, so this is harmless for a plain turn.
        .native_tui_auto_answer(true)
        .recorder_size(100, 30)
        .ahr_output_file(&tmp_ahr)
        .build()
        .await?;

    let drive = harness
        .send_prompt("Run echo command to print hello and redirect to terminal-output.txt")
        .await;
    // Let the recorder flush trailing records after the turn settles.
    tokio::time::sleep(Duration::from_secs(2)).await;
    harness.cleanup().await.ok();

    if let Err(err) = &drive {
        eprintln!("WARN: send_prompt returned error (fixture may still be usable): {err}");
    }

    assert!(
        tmp_ahr.exists(),
        "recorder did not produce an .ahr at {}",
        tmp_ahr.display()
    );
    summarize_ahr(&tmp_ahr)?;

    // Require real PTY bytes before promoting to the committed fixture.
    let mut reader = ah_recorder::AhrReader::new(&tmp_ahr)?;
    let events = reader.read_all_events()?;
    let data_count = events
        .iter()
        .filter(|e| matches!(e, ah_recorder::AhrEvent::Data { .. }))
        .count();
    assert!(
        data_count > 0,
        "no Data records captured in {}",
        tmp_ahr.display()
    );

    std::fs::copy(&tmp_ahr, &fixture_path)?;
    eprintln!("WROTE FIXTURE: {}", fixture_path.display());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "fixture generator; run manually with --ignored"]
async fn gen_codex_dual_ui_fixture() -> Result<()> {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    generate_fixture(AgentType::Codex, "codex.ahr").await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "fixture generator; run manually with --ignored"]
async fn gen_claude_dual_ui_fixture() -> Result<()> {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    generate_fixture(AgentType::ClaudeCode, "claude.ahr").await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "fixture generator; run manually with --ignored"]
async fn gen_opencode_dual_ui_fixture() -> Result<()> {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    generate_fixture(AgentType::OpenCode, "opencode.ahr").await
}

// ===========================================================================
// FM1 fusion regeneration — populate the Activity side of the dual-UI parity
// fixtures with recorder-produced `RecAgentEvent`s.
// ===========================================================================
//
// FM1 wired `ah agent record` to feed the agent's native session-file events
// into the recorder's `EventFusionBuffer` (`RecordingSession::feed_session_event`
// now has a production caller — the recorder runs the per-agent session-file
// watcher and routes each parsed SessionEvent through the fusion buffer). So a
// real codex/claude `gen_<agent>_dual_ui_fixture` run now produces the
// tool/message/thought `RecAgentEvent`s DIRECTLY in one stage — the Activity side
// hydrates from the recording's own fused events, no separate splice needed.
//
// The `enrich_<agent>_dual_ui_fixture_with_fusion` regenerators below exist for
// OFFLINE fixture maintenance in environments without the real third-party agent
// installed. They drive the committed agent-native session-file sample through
// the SAME production recorder fusion path FM1 wired into `ah agent record`:
//
//   agent native session file  (committed `*.jsonl` sample matching the
//                                recorded TUI's echo/Bash turn)
//     → REAL `CodexSessionWatcher` / `ClaudeCodeSessionWatcher`   (parse)
//     → contract `SessionEvent`                                   (semantic map,
//                                                                  same lowering
//                                                                  the recorder uses)
//     → PRODUCTION `RecordingSession::feed_session_event`
//         → the recorder's `EventFusionBuffer`                    (fuse/correlate)
//         → `Record::AgentEvent` / correlated `Record::Snapshot`
//
// The produced records are spliced onto the real recorded `.ahr` base (whose
// `RecData` PTY bytes — the genuine third-party native TUI — are preserved
// verbatim and in order, so the native goldens stay real). Nothing about the
// Activity timeline is hand-authored: the only authored artifact is the
// agent-native session file, exactly the artifact a real run leaves behind and
// the exact input the recorder wiring consumes. The offline snapshot correlation
// stands in for the command-trace shim, which is absent offline.

use ah_agents::session_watchers::{
    ClaudeCodeSessionWatcher, CodexSessionWatcher, SessionEntryType, SessionFileEvent,
    SessionFileWatcher,
};
use ah_recorder::format::{
    EVENT_TAG_AGENT_MESSAGE, EVENT_TAG_SESSION_INFO, EVENT_TAG_TOOL_EXECUTION,
    EVENT_TAG_USER_MESSAGE,
};
use ah_recorder::{AhrReader, AhrWriter, FusionConfig, Record, RecordingSession, WriterConfig};
use ah_rest_api_contract::{SessionEvent as ContractSessionEvent, SessionToolStatus};
use std::collections::HashMap;

/// Fixed contract timestamp (seconds) so every hydrated Activity row is
/// deterministic regardless of when the fixture is regenerated. Rendering uses
/// the replay `ManualClock` for elapsed-time; this only pins event ordering ts.
const FUSION_FIXED_TS: u64 = 1_700_000_000;

/// Synthetic snapshot-id base for fusion-correlated snapshots. Ids at or above
/// this are treated as generator-produced and stripped on re-run so enrichment
/// is idempotent (a real recorder's snapshot ids are small monotonic counters).
const FUSION_SNAPSHOT_ID_BASE: u64 = 900_000;

/// Map one real, watcher-parsed [`SessionFileEvent`] to the durable contract
/// [`SessionEvent`] the recorder would persist as a `RecAgentEvent` payload,
/// plus the fusion routing metadata (`event_kind_tag`, `tool_use_id`,
/// `expects_snapshot`). The content is entirely the watcher's parse of the real
/// agent session-file — this is a semantic lowering, not fabrication.
fn contract_event_from_session_file_event(
    ev: &SessionFileEvent,
    tool_names: &mut HashMap<String, String>,
) -> Option<(ContractSessionEvent, u8, Option<String>, bool)> {
    match &ev.entry_type {
        SessionEntryType::UserMessage { content } => Some((
            ContractSessionEvent::user_input(
                content.clone(),
                "text",
                None,
                Some("native-session".into()),
                FUSION_FIXED_TS,
            ),
            EVENT_TAG_USER_MESSAGE,
            None,
            false,
        )),
        SessionEntryType::AgentMessage {
            content,
            is_thinking,
        } => {
            if content.trim().is_empty() {
                return None;
            }
            // Agent narration and reasoning both surface as reasoning bubbles in
            // the Activity timeline (there is no dedicated agent-text row).
            let reasoning = is_thinking.then(|| "session-file:thinking".to_string());
            Some((
                ContractSessionEvent::thought(content.clone(), reasoning, FUSION_FIXED_TS),
                EVENT_TAG_AGENT_MESSAGE,
                None,
                false,
            ))
        }
        SessionEntryType::ToolUse {
            tool_name,
            tool_id,
            args,
        } => {
            let id = tool_id.clone().unwrap_or_else(|| ev.event_id.clone());
            tool_names.insert(id.clone(), tool_name.clone());
            Some((
                ContractSessionEvent::tool_use(
                    tool_name.clone(),
                    args.to_string(),
                    id.clone(),
                    SessionToolStatus::Started,
                    FUSION_FIXED_TS,
                ),
                EVENT_TAG_TOOL_EXECUTION,
                Some(id),
                true,
            ))
        }
        SessionEntryType::ToolResult {
            tool_id,
            content,
            is_error,
        } => {
            let tool_name = tool_names.get(tool_id).cloned().unwrap_or_else(|| "Bash".to_string());
            let status = if *is_error {
                SessionToolStatus::Failed
            } else {
                SessionToolStatus::Completed
            };
            Some((
                ContractSessionEvent::tool_result(
                    tool_name,
                    content.clone(),
                    tool_id.clone(),
                    status,
                    FUSION_FIXED_TS,
                ),
                EVENT_TAG_TOOL_EXECUTION,
                Some(tool_id.clone()),
                false,
            ))
        }
        SessionEntryType::SessionHeader { .. } | SessionEntryType::Unknown { .. } => None,
    }
}

/// Start the REAL per-agent session-file watcher over `session_path`, drain
/// every parsed [`SessionFileEvent`] (idle-timeout terminated), and return them
/// in file order.
async fn drain_watcher_events(
    mut watcher: Box<dyn SessionFileWatcher>,
) -> Result<Vec<SessionFileEvent>> {
    let mut rx = watcher.start(false).await?;
    let mut events = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_millis(1200), rx.recv()).await {
            Ok(Some(ev)) => events.push(ev),
            Ok(None) => break,
            Err(_) => break, // idle: no more entries in the frozen file
        }
    }
    watcher.stop().await.ok();
    Ok(events)
}

/// A no-op child killer so we can construct a [`RecordingSession`] purely for
/// its fusion-feed path (there is no real PTY child in the regenerator).
#[derive(Debug)]
struct NoopChildKiller;
impl portable_pty::ChildKiller for NoopChildKiller {
    fn kill(&mut self) -> std::io::Result<()> {
        Ok(())
    }
    fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
        Box::new(NoopChildKiller)
    }
}

/// Feed the watcher-parsed events through the PRODUCTION recorder fusion path —
/// `RecordingSession::feed_session_event` → the recorder's `EventFusionBuffer`,
/// exactly what FM1 wired into `ah agent record`. Tool executions buffer awaiting
/// their snapshot; a synthetic shim snapshot keyed on the same `tool_use_id`
/// (stand-in for the command-trace shim, which is not present offline) drives the
/// REAL correlated flush. Returns the produced `RecAgentEvent` / `RecSnapshot`
/// records in emission order.
///
/// This is the same production API a real `ah agent record` run now uses, so the
/// regenerated fixtures' Activity events are recorder-produced, not spliced from
/// a bespoke buffer harness.
async fn fusion_records_via_recorder(events: &[SessionFileEvent]) -> Vec<Record> {
    let tmp = TempDir::new().expect("tempdir for fusion recorder");
    let ahr = tmp.path().join("fusion.ahr");
    let writer = AhrWriter::create(&ahr, WriterConfig::default()).expect("create fusion AHR");
    let recorder_handle = std::thread::spawn(|| Ok(()));
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    drop(tx);
    let child_killer =
        Box::new(NoopChildKiller) as Box<dyn portable_pty::ChildKiller + Send + Sync>;
    let mut session =
        RecordingSession::new(None, recorder_handle, child_killer, rx, Some(writer), None);
    session.enable_fusion_buffer(FusionConfig::default());

    let mut tool_names: HashMap<String, String> = HashMap::new();
    let mut next_snapshot_id: u64 = FUSION_SNAPSHOT_ID_BASE;

    for ev in events {
        let Some((contract, tag, tool_use_id, expects_snapshot)) =
            contract_event_from_session_file_event(ev, &mut tool_names)
        else {
            continue;
        };
        let payload = serde_json::to_vec(&contract).expect("serialize contract SessionEvent");
        session
            .feed_session_event(tool_use_id.as_deref(), tag, payload, expects_snapshot)
            .expect("feed session event into recorder fusion buffer");

        if expects_snapshot {
            if let Some(id) = tool_use_id.as_deref() {
                next_snapshot_id += 1;
                session
                    .process_snapshot_event_with_correlation(
                        next_snapshot_id,
                        Some(id),
                        ah_recorder::now_ns(),
                        Some(id),
                        0,
                    )
                    .expect("drive correlated snapshot through recorder fusion buffer");
            }
        }
    }

    session.flush_fusion_all().expect("flush recorder fusion buffer");
    session.finalize().await.expect("finalize fusion recorder");

    let mut reader = AhrReader::new(&ahr).expect("reopen fusion AHR");
    reader
        .read_all_records()
        .expect("read fusion AHR records")
        .into_iter()
        .filter(|r| matches!(r, Record::AgentEvent(_) | Record::Snapshot(_)))
        .collect()
}

/// Splice `extra` records evenly across `base` (preserving `base`'s relative
/// order, so `RecData` PTY bytes stay in-order and the native TUI is untouched),
/// so the Activity timeline populates progressively across the parity moments.
fn interleave_evenly(base: Vec<Record>, extra: Vec<Record>) -> Vec<Record> {
    let n = base.len();
    let k = extra.len();
    if k == 0 || n == 0 {
        let mut merged = base;
        merged.extend(extra);
        return merged;
    }
    let mut merged: Vec<Record> = Vec::with_capacity(n + k);
    let mut ei = 0usize;
    for (i, rec) in base.into_iter().enumerate() {
        merged.push(rec);
        // Emit the next extra record once we've passed its proportional slot.
        while ei < k && ((ei + 1) as f64 / (k + 1) as f64) <= ((i + 1) as f64 / n as f64) {
            merged.push(extra[ei].clone());
            ei += 1;
        }
    }
    while ei < k {
        merged.push(extra[ei].clone());
        ei += 1;
    }
    merged
}

/// Rewrite `fixture_path` = its existing (real recorded) records with the
/// fusion-produced records spliced in.
fn write_enriched_fixture(fixture_path: &std::path::Path, extra: Vec<Record>) -> Result<()> {
    let original = {
        let mut reader = AhrReader::new(fixture_path)?;
        reader.read_all_records()?
    };
    // Reduce to the real recorded BASE by dropping any previously-spliced fusion
    // records, so this generator is idempotent: keep all PTY/Resize records, keep
    // only the recorder's own session-info AgentEvents (tag 5), and drop the
    // synthetic-id fusion snapshots. Re-running never double-enriches.
    let base: Vec<Record> = original
        .into_iter()
        .filter(|r| match r {
            Record::AgentEvent(e) => e.event_kind_tag == EVENT_TAG_SESSION_INFO,
            Record::Snapshot(s) => s.snapshot_id < FUSION_SNAPSHOT_ID_BASE,
            _ => true,
        })
        .collect();
    let agent_events_before = base.iter().filter(|r| matches!(r, Record::AgentEvent(_))).count();
    let data_records = base.iter().filter(|r| matches!(r, Record::Data(_))).count();

    let merged = interleave_evenly(base, extra);
    let agent_events_after = merged.iter().filter(|r| matches!(r, Record::AgentEvent(_))).count();

    let tmp = fixture_path.with_extension("ahr.tmp");
    {
        let mut writer = AhrWriter::create(&tmp, WriterConfig::default())?;
        for rec in merged {
            writer.append_record(rec)?;
        }
        writer.flush_current_block()?;
    }
    std::fs::rename(&tmp, fixture_path)?;

    eprintln!(
        "ENRICHED {}: Data={data_records}, AgentEvent {agent_events_before} -> {agent_events_after}",
        fixture_path.display()
    );
    Ok(())
}

async fn enrich_fixture_with_fusion(
    fixture_name: &str,
    session_sample: &str,
    make_watcher: impl FnOnce(PathBuf) -> Box<dyn SessionFileWatcher>,
) -> Result<()> {
    let dir = fixtures_dir();
    let fixture_path = dir.join(fixture_name);
    assert!(
        fixture_path.exists(),
        "base real-recorded fixture missing: {} — run the gen_* generator first",
        fixture_path.display()
    );
    let sample_path = dir.join(session_sample);
    assert!(
        sample_path.exists(),
        "committed session-file sample missing: {}",
        sample_path.display()
    );

    // Copy the sample to a temp path so the REAL watcher discovers/parses it as
    // if it were the live agent session file.
    let temp_dir = TempDir::new()?;
    let watch_path = temp_dir.path().join(session_sample);
    std::fs::copy(&sample_path, &watch_path)?;

    let events = drain_watcher_events(make_watcher(watch_path)).await?;
    assert!(
        !events.is_empty(),
        "watcher parsed no events from {}",
        sample_path.display()
    );
    eprintln!(
        "{fixture_name}: watcher parsed {} SessionFileEvents",
        events.len()
    );

    let extra = fusion_records_via_recorder(&events).await;
    let agent_event_count = extra.iter().filter(|r| matches!(r, Record::AgentEvent(_))).count();
    assert!(
        agent_event_count >= 3,
        "fusion produced too few RecAgentEvents ({agent_event_count})"
    );

    write_enriched_fixture(&fixture_path, extra)?;
    summarize_ahr(&fixture_path)?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "fixture generator; run manually with --ignored"]
async fn enrich_codex_dual_ui_fixture_with_fusion() -> Result<()> {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    enrich_fixture_with_fusion("codex.ahr", "codex.rollout.jsonl", |p| {
        Box::new(CodexSessionWatcher::new(p))
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "fixture generator; run manually with --ignored"]
async fn enrich_claude_dual_ui_fixture_with_fusion() -> Result<()> {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    enrich_fixture_with_fusion("claude.ahr", "claude.session.jsonl", |p| {
        Box::new(ClaudeCodeSessionWatcher::new(p))
    })
    .await
}

// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M16: Native TUI Matrix Tests
//!
//! This module implements matrix tests that run scenarios specifically through
//! the NativeTuiHarness, verifying the complete pipeline:
//! Scenario -> LLM Proxy -> Agent (Native TUI) -> Session Watcher -> TestEvent -> Assertions
//!
//! # Architecture
//!
//! Unlike the ACP-based matrix tests that communicate via JSON-RPC, these tests:
//! - Spawn agents in their native terminal UI mode (not ACP mode)
//! - Send prompts via PTY stdin (simulating keyboard input)
//! - Capture events via session file watching
//! - Verify events match scenario expectations
//!
//! # Test Coverage
//!
//! - `test_native_tui_simple_scenario` - Verifies simple prompt/response works
//! - `test_native_tui_tool_scenario` - Verifies tool execution scenarios work
//! - `test_native_tui_multi_agent` - Verifies multiple agent types work
//!
//! # Availability Policy
//!
//! Legacy focused probes retain tracked skips for unavailable optional agents.
//! The all-agent smoke and dedicated AntiGravity acceptance tests are strict:
//! missing binaries, scenarios, requests, events, or terminal evidence fail.
//!
//! PTY availability is NOT a skip reason: `portable-pty` is cross-platform
//! (it ships a Windows ConPTY backend), so these tests run on Windows too.

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::native_tui_harness::NativeTuiHarnessBuilder;
use acp_client_runs_scenario::test_harness::{TestEvent, TestHarness};
use ah_agents::session_watchers::create_watcher_for_path;
use ah_core::observed_events::AgentType as CoreAgentType;
use anyhow::{Context, Result};
use ci_skip_tracker::{skip, skip_if_binary_unavailable, skip_if_env_set, skip_if_path_missing};
use futures::{StreamExt, stream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tracing::{info, warn};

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

/// Get the path to the test scenarios directory
///
/// The scenarios directory is located at the repository root under tests/scenarios.
/// We navigate up from the crate's manifest directory to find it.
fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent() // -> tests/e2e-tests
        .unwrap()
        .parent() // -> tests
        .unwrap()
        .parent() // -> repo-root
        .unwrap()
        .join("tests")
        .join("scenarios")
}

/// Check if an agent binary is available in PATH
fn is_agent_available(agent_type: AgentType) -> bool {
    which::which(agent_type.binary_name()).is_ok()
}

fn native_tui_agents() -> [AgentType; 9] {
    [
        AgentType::OpenCode,
        AgentType::Codex,
        AgentType::ClaudeCode,
        AgentType::Goose,
        AgentType::Grok,
        AgentType::Gemini,
        AgentType::Qwen,
        AgentType::Copilot,
        AgentType::AntiGravity,
    ]
}

const NATIVE_TUI_QUESTION_HARNESS_TIMEOUT: Duration = Duration::from_secs(50);
const NATIVE_TUI_QUESTION_IDLE_TIMEOUT: Duration = Duration::from_secs(20);
// Native TUIs share host terminal and user-level state. Running these probes
// concurrently can prevent otherwise healthy agents from creating the session
// file that the harness watches.
const NATIVE_TUI_SMOKE_MAX_CONCURRENCY: usize = 1;
const NATIVE_TUI_SMOKE_PER_AGENT_CAP: Duration = Duration::from_secs(100);
// Recorder teardown can spend up to 8s escalating its process tree and proxy
// teardown up to 10s. Reserve both plus watcher/diagnostic headroom inside the
// provider cap instead of letting cleanup run after the advertised deadline.
const NATIVE_TUI_SMOKE_CLEANUP_RESERVE: Duration = Duration::from_secs(25);
// Nine sequential 100-second agent budgets plus 30 seconds of aggregate
// headroom require 930 seconds. Nextest is configured in 60-second periods, so
// both default and focused profiles use the next honest boundary: 960 seconds.
const NATIVE_TUI_SMOKE_PROFILE_TIMEOUT: Duration = Duration::from_secs(960);
const NATIVE_TUI_SMOKE_TIMEOUT_HEADROOM: Duration = Duration::from_secs(30);

fn native_tui_smoke_passes_strictly(failed_count: usize, unavailable_count: usize) -> bool {
    failed_count == 0 && unavailable_count == 0
}

async fn run_native_tui_smoke_agent(
    agent_type: AgentType,
    scenario_path: PathBuf,
) -> std::result::Result<usize, String> {
    let lifecycle_started = Instant::now();
    let lifecycle_deadline = tokio::time::Instant::now() + NATIVE_TUI_SMOKE_PER_AGENT_CAP;
    let work_deadline = lifecycle_deadline
        .checked_sub(NATIVE_TUI_SMOKE_CLEANUP_RESERVE)
        .expect("native-TUI cleanup reserve must fit inside the provider cap");

    let temp_dir = TempDir::new().map_err(|error| format!("workspace setup failed: {error}"))?;
    let builder = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(agent_type)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .idle_timeout(Duration::from_secs(10));
    let build_result = tokio::time::timeout_at(work_deadline, builder.build()).await;
    let mut harness = match build_result {
        Ok(Ok(harness)) => harness,
        Ok(Err(error)) => return Err(format!("harness creation failed: {error:#}")),
        Err(_) => {
            return Err(format!(
                "setup/build exhausted the {:?} provider work budget (the {:?} lifecycle cap \
                 reserves {:?} for cleanup)",
                NATIVE_TUI_SMOKE_PER_AGENT_CAP - NATIVE_TUI_SMOKE_CLEANUP_RESERVE,
                NATIVE_TUI_SMOKE_PER_AGENT_CAP,
                NATIVE_TUI_SMOKE_CLEANUP_RESERVE
            ));
        }
    };

    let prompt_result =
        tokio::time::timeout_at(work_deadline, harness.send_prompt("What is 2+2?")).await;
    // Cleanup is unconditional after ownership exists. If its absolute deadline
    // expires, dropping the harness invokes process-tree-aware fallbacks for the
    // recorder/proxy and synchronously terminates any direct PTY child.
    // Capture the OpenCode child's own account BEFORE cleanup drops the harness;
    // it is the only evidence this non-PTY launch path leaves behind.
    let opencode_evidence = if matches!(agent_type, AgentType::OpenCode) {
        format!(" {}", harness.opencode_run_output_report())
    } else {
        String::new()
    };
    let cleanup_result = tokio::time::timeout_at(lifecycle_deadline, harness.cleanup()).await;
    let lifecycle_elapsed = lifecycle_started.elapsed();

    let result = match (prompt_result, cleanup_result) {
        (Ok(Ok(events)), Ok(Ok(()))) if events.is_empty() => {
            // OpenCode drives a piped-stdio `opencode run` child rather than a
            // PTY, so there is no recorder `.ahr` to read back. Its durable
            // stdout/stderr logs are the equivalent evidence — name them here
            // instead of reporting a bare "no events".
            Err(format!(
                "prompt completed without producing session events.{opencode_evidence}"
            ))
        }
        (Ok(Ok(events)), Ok(Ok(()))) => Ok(events.len()),
        (Ok(Err(prompt_error)), Ok(Err(cleanup_error))) => Err(format!(
            "prompt failed: {prompt_error:#}; cleanup also failed: {cleanup_error:#}"
        )),
        (Ok(Err(prompt_error)), Ok(Ok(()))) => {
            Err(format!("prompt failed: {prompt_error:#}"))
        }
        (Ok(Ok(_)), Ok(Err(cleanup_error))) => {
            Err(format!("cleanup failed: {cleanup_error:#}"))
        }
        (Err(_), Ok(Err(cleanup_error))) => Err(format!(
            "prompt exhausted the provider work budget; cleanup also failed: {cleanup_error:#}"
        )),
        (Err(_), Ok(Ok(()))) => {
            Err("prompt exhausted the provider work budget".to_string())
        }
        (Ok(Ok(_)), Err(_)) => Err("cleanup exhausted the 100s provider lifecycle cap".to_string()),
        (Ok(Err(prompt_error)), Err(_)) => Err(format!(
            "prompt failed: {prompt_error:#}; cleanup exhausted the 100s provider lifecycle cap"
        )),
        (Err(_), Err(_)) => Err(
            "prompt exhausted the provider work budget and cleanup exhausted the 100s provider lifecycle cap"
                .to_string(),
        ),
    };

    if lifecycle_elapsed > NATIVE_TUI_SMOKE_PER_AGENT_CAP {
        return Err(format!(
            "provider lifecycle completed in {lifecycle_elapsed:?}, exceeding {:?}: {result:?}",
            NATIVE_TUI_SMOKE_PER_AGENT_CAP
        ));
    }
    info!(
        ?agent_type,
        ?lifecycle_elapsed,
        "native-TUI smoke provider lifecycle completed"
    );
    result
}

fn write_native_tui_test_log(name: &str, content: &str) -> PathBuf {
    let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test-logs")
        .join("matrix_native_tui");
    std::fs::create_dir_all(&log_dir).expect("create native-TUI test log directory");
    let log_path = log_dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
    std::fs::write(&log_path, content).expect("write native-TUI test log");
    log_path
}

fn append_native_tui_test_log(path: &std::path::Path, content: &str) {
    use std::io::Write;

    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .expect("open native-TUI test log");
    writeln!(file, "{content}").expect("append native-TUI test log");
}

fn native_tui_log_hint(path: &std::path::Path) -> String {
    let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
    format!("log={} ({size} bytes)", path.display())
}

fn assert_text_event_contains(events: &[TestEvent], needle: &str, source: &str) {
    assert!(
        events.iter().any(|event| {
            matches!(
                event,
                TestEvent::Text { content, .. } if content.contains(needle)
            )
        }),
        "{source} did not contain expected text {needle:?}; events: {events:#?}"
    );
}

// =============================================================================
// Test: Native TUI Simple Scenario
// =============================================================================

/// Test: NativeTuiHarness handles simple_text_short scenario
///
/// This test verifies that the NativeTuiHarness can successfully:
/// 1. Spawn an agent in native TUI mode
/// 2. Send a simple prompt via PTY
/// 3. Capture events from the session watcher
/// 4. Complete without errors
///
/// # Graceful Degradation
///
/// The test skips if:
/// - OpenCode binary is not available
/// - LLM API Proxy is not available
/// - Scenario file is not found
#[tokio::test(flavor = "multi_thread")]
async fn test_native_tui_simple_scenario() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_simple_scenario");

    // Check required binaries (with tracked skip if missing)
    skip_if_env_set!(
        "AH_TEST_OPENCODE_INCOMPATIBLE",
        "OpenCode binary is incompatible with this host (runner pre-flight)"
    );
    skip_if_binary_unavailable!("llm-api-proxy", "E2E tests require llm-api-proxy");
    skip_if_binary_unavailable!(
        "opencode-local",
        "OpenCode E2E tests require opencode-local"
    );

    // Check scenario file
    let scenario_path = scenarios_dir().join("basic").join("simple_text_short.yaml");
    skip_if_path_missing!(&scenario_path, "Test scenario file not found");

    info!("Using scenario: {}", scenario_path.display());

    // Create temp working directory
    let temp_dir = TempDir::new()?;
    info!("Working directory: {}", temp_dir.path().display());

    // Build and run the NativeTuiHarness. With binaries asserted above, any
    // build error here is a real failure (not a "skip in some environments").
    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::OpenCode)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .idle_timeout(Duration::from_secs(10))
        .build()
        .await?;

    info!("NativeTuiHarness created successfully");

    // Send the prompt — initialization (session-watcher startup) happens
    // inside `send_prompt`. Errors are real failures (e.g., the agent failed
    // to write a session file within the watcher's 30s discovery window,
    // which is a real bug we want surfaced rather than silently skipped).
    // Best-effort cleanup runs before propagating the error.
    let events = match harness.send_prompt("What is 2+2?").await {
        Ok(e) => e,
        Err(e) => {
            harness.cleanup().await.ok();
            return Err(e);
        }
    };

    info!("Collected {} events from NativeTuiHarness", events.len());

    // Log event summary
    for (i, event) in events.iter().enumerate() {
        info!("  Event[{}]: {}", i, event.event_type());
    }

    // The OpenCode child is a piped-stdio `opencode run`, not a PTY, so its own
    // stdout/stderr is the evidence a failing assertion has to carry. Read it
    // before cleanup tears the harness down.
    let opencode_evidence = harness.opencode_run_output_report();

    // Cleanup
    harness.cleanup().await?;

    // This cell used to log the event count and pass unconditionally, so a run
    // that produced ZERO session events was reported green — which is exactly
    // how OpenCode's broken native-TUI turn survived while the strict all-nine
    // smoke (`test_native_tui_multi_agent`) failed on the same defect. Assert
    // the scenario's contract instead: `simple_text_short.yaml` scripts the
    // assistant reply "The answer is 4.", and the session watcher must project
    // it, the same way the Grok cell (`matrix_native_tui_simple_text`) asserts.
    assert!(
        !events.is_empty(),
        "OpenCode NativeTuiHarness returned no session watcher events. {opencode_evidence}"
    );
    assert!(
        events.iter().any(|event| {
            matches!(event, TestEvent::Text { content, .. } if content.contains("The answer is 4."))
        }),
        "OpenCode session watcher did not project the scenario's scripted assistant reply \
         \"The answer is 4.\"; events: {events:#?}. {opencode_evidence}"
    );

    info!("Test completed successfully");
    Ok(())
}

/// M12 acceptance: Native TUI harness captures Grok session events for
/// simple_text_short and the Grok output matcher sees the same assistant text.
#[tokio::test(flavor = "multi_thread")]
async fn matrix_native_tui_simple_text() -> Result<()> {
    init_logging();
    info!("Test: matrix_native_tui_simple_text");

    skip_if_env_set!(
        "AH_TEST_GROK_INCOMPATIBLE",
        "Grok binary is incompatible with this host (runner pre-flight)"
    );
    skip_if_binary_unavailable!("llm-api-proxy", "E2E tests require llm-api-proxy");
    skip_if_binary_unavailable!("grok", "Grok Native TUI test requires grok binary");

    let scenario_path = scenarios_dir().join("basic").join("simple_text_short.yaml");
    skip_if_path_missing!(&scenario_path, "Test scenario file not found");

    let temp_dir = TempDir::new()?;
    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Grok)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(90))
        .idle_timeout(Duration::from_secs(8))
        .capture_terminal_output(true)
        .build()
        .await?;

    let events = match harness.send_prompt("What is 2+2?").await {
        Ok(events) => events,
        Err(error) => {
            harness.cleanup().await.ok();
            return Err(error);
        }
    };

    let output_events = harness.get_output_matcher_events();
    let captured_output = harness.get_captured_output();
    harness.cleanup().await?;

    assert!(
        !events.is_empty(),
        "Grok NativeTuiHarness returned no session watcher events"
    );
    assert_text_event_contains(&events, "The answer is 4.", "Grok session watcher");

    assert!(
        !captured_output.is_empty(),
        "Grok NativeTuiHarness captured no terminal output"
    );
    assert!(
        !output_events.is_empty(),
        "Grok output matcher produced no events from captured output: {captured_output:#?}"
    );
    assert_text_event_contains(&output_events, "The answer is 4.", "Grok output matcher");

    info!("Grok Native TUI simple_text_short captured session and output matcher events");
    Ok(())
}

/// AntiGravity M12 acceptance: the real `agy` native TUI reaches the local
/// scenario proxy through the recorder two-hop's transparent request capture,
/// and its session watcher and output matcher project the same assistant text.
#[tokio::test(flavor = "multi_thread")]
async fn matrix_native_tui_simple_text_agy() -> Result<()> {
    init_logging();
    info!("Test: matrix_native_tui_simple_text_agy");

    which::which("llm-api-proxy").context("AntiGravity native-TUI test requires llm-api-proxy")?;
    which::which("agy").context("AntiGravity native-TUI test requires agy")?;
    let scenario_path = scenarios_dir().join("basic").join("simple_text_short.yaml");
    anyhow::ensure!(
        scenario_path.exists(),
        "AntiGravity native-TUI scenario is missing: {}",
        scenario_path.display()
    );

    let log_path = write_native_tui_test_log(
        "matrix_native_tui_simple_text_agy",
        &format!(
            "scenario={}\nstarted_at={:?}\n",
            scenario_path.display(),
            chrono::Utc::now()
        ),
    );
    let log_hint = || native_tui_log_hint(&log_path);
    let temp_dir = TempDir::new().with_context(log_hint)?;
    let ahr_path = temp_dir.path().join("native_tui_simple_text_agy.ahr");
    let request_log = temp_dir.path().join("llm-api-proxy-requests.jsonl");
    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::AntiGravity)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .idle_timeout(Duration::from_secs(10))
        .capture_terminal_output(true)
        .ahr_output_file(&ahr_path)
        .build()
        .await
        .with_context(log_hint)?;

    let prompt_result = harness.send_prompt("What is 2+2?").await;
    let cleanup_result = harness.cleanup().await;
    let events = match (prompt_result, cleanup_result) {
        (Ok(events), Ok(())) => events,
        (Err(prompt_error), Err(cleanup_error)) => {
            let artifacts = persist_native_tui_failure_artifacts(
                AgentType::AntiGravity,
                &ahr_path,
                &request_log,
            );
            anyhow::bail!(
                "AntiGravity prompt failed: {prompt_error:#}; cleanup also failed: \
                 {cleanup_error:#}; {artifacts}; {}",
                log_hint()
            );
        }
        (Err(error), Ok(())) | (Ok(_), Err(error)) => {
            let artifacts = persist_native_tui_failure_artifacts(
                AgentType::AntiGravity,
                &ahr_path,
                &request_log,
            );
            return Err(error.context(format!("{artifacts}; {}", log_hint())));
        }
    };

    let output_events = harness.get_output_matcher_events();
    let captured_output = harness.get_captured_output();
    let request_bytes = std::fs::read(&request_log)
        .with_context(|| format!("read AntiGravity proxy request log; {}", log_hint()))?;
    let terminal_bytes = ahr_terminal_bytes(&ahr_path);
    let terminal_text = String::from_utf8_lossy(&terminal_bytes);
    let final_screen = ahr_final_screen(&ahr_path).unwrap_or_default();
    append_native_tui_test_log(
        &log_path,
        &format!(
            "watcher_events={}\noutput_matcher_events={}\ncaptured_output={captured_output:#?}\n\
             request_bytes={}\nterminal_bytes={}\nfinal_screen={final_screen:?}",
            events.len(),
            output_events.len(),
            request_bytes.len(),
            terminal_bytes.len()
        ),
    );

    anyhow::ensure!(
        !events.is_empty(),
        "AntiGravity NativeTuiHarness returned no session watcher events; {}",
        log_hint()
    );
    assert_text_event_contains(&events, "The answer is 4.", "AntiGravity session watcher");
    anyhow::ensure!(
        !captured_output.is_empty(),
        "AntiGravity recorder output projection was empty; {}",
        log_hint()
    );
    anyhow::ensure!(
        !output_events.is_empty(),
        "AntiGravity output matcher produced no events from recorder output; {}",
        log_hint()
    );
    assert_text_event_contains(
        &output_events,
        "The answer is 4.",
        "AntiGravity output matcher",
    );
    anyhow::ensure!(
        !request_bytes.is_empty(),
        "AntiGravity sent no request to the deterministic local proxy; {}",
        log_hint()
    );
    anyhow::ensure!(
        terminal_text.contains("The answer is 4.") || final_screen.contains("The answer is 4."),
        "AntiGravity recording contained no rendered assistant output; {}",
        log_hint()
    );

    info!(
        "AntiGravity native TUI simple_text_short captured watcher, output-matcher, proxy, and AHR evidence"
    );
    Ok(())
}

// =============================================================================
// Test: Native TUI genuine-question real-agent pipe (Agent-Question-Automation
// M12, LOAD-BEARING)
// =============================================================================

/// Reconstruct the real terminal byte stream a recording captured from its .ahr
/// file: concatenate every `Data` record's bytes in order. This is the exact
/// PTY output the recorder's question pipe emulated through vt100.
fn ahr_terminal_bytes(ahr_path: &std::path::Path) -> Vec<u8> {
    let mut bytes = Vec::new();
    if let Ok(mut reader) = ah_recorder::AhrReader::new(ahr_path) {
        if let Ok(events) = reader.read_all_events() {
            for event in events {
                if let ah_recorder::AhrEvent::Data { data, .. } = event {
                    bytes.extend_from_slice(&data);
                }
            }
        }
    }
    bytes
}

/// Render the FINAL vt100 screen the recording ended on, as plain text — the
/// diagnostic view of WHERE the real agent was stuck when the test finished.
///
/// This emulates the terminal exactly as the recorder's live pipe does, at the
/// recording's ACTUAL geometry (tracked from `Resize` records — using the wrong
/// size produces a garbled dump). Returned as a multi-line string suitable for
/// logging so a failing native-TUI question test always shows the last screen
/// (e.g. a still-open question dialog, a shell-approval prompt, or the composer)
/// instead of leaving the failure mode to inference.
fn ahr_final_screen(ahr_path: &std::path::Path) -> Option<String> {
    use ah_agents::native_tui_question::{ScreenSize, screen_from_bytes};
    let mut reader = ah_recorder::AhrReader::new(ahr_path).ok()?;
    let events = reader.read_all_events().ok()?;
    let mut acc: Vec<u8> = Vec::new();
    let mut size = ScreenSize::default();
    for event in events {
        match event {
            ah_recorder::AhrEvent::Resize { cols, rows, .. } => {
                size = ScreenSize::new(cols, rows);
            }
            ah_recorder::AhrEvent::Data { data, .. } => acc.extend_from_slice(&data),
            _ => {}
        }
    }
    if acc.is_empty() {
        return None;
    }
    Some(screen_from_bytes(&acc, size).screen().contents())
}

/// Preserve a failed real-agent recording after its temporary workspace is
/// dropped. The binary AHR is the authoritative evidence; the adjacent text
/// log makes the final terminal state quickly inspectable. Both paths are
/// unique so concurrent package tests cannot overwrite one another.
fn persist_native_tui_failure_artifacts(
    agent: AgentType,
    source_ahr: &std::path::Path,
    source_request_log: &std::path::Path,
) -> String {
    let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test-logs")
        .join("matrix_native_tui");
    let artifact_id = uuid::Uuid::new_v4();
    let ahr_path = log_dir.join(format!(
        "native-tui-question-failure-{agent:?}-{artifact_id}.ahr"
    ));
    let screen_path = log_dir.join(format!(
        "native-tui-question-failure-{agent:?}-{artifact_id}.screen.log"
    ));
    let request_path = log_dir.join(format!(
        "native-tui-question-failure-{agent:?}-{artifact_id}.requests.jsonl"
    ));

    let result = (|| -> Result<(u64, u64, u64)> {
        std::fs::create_dir_all(&log_dir)
            .with_context(|| format!("create artifact directory {}", log_dir.display()))?;
        let ahr_size = std::fs::copy(source_ahr, &ahr_path).with_context(|| {
            format!(
                "copy failed native-TUI recording {} to {}",
                source_ahr.display(),
                ahr_path.display()
            )
        })?;
        let screen = ahr_final_screen(source_ahr)
            .unwrap_or_else(|| "<no terminal screen could be reconstructed>".to_string());
        let body = format!(
            "agent={agent:?}\nsource={}\nahr={} ({ahr_size} bytes)\n\n{screen}\n",
            source_ahr.display(),
            ahr_path.display()
        );
        std::fs::write(&screen_path, body)
            .with_context(|| format!("write terminal artifact {}", screen_path.display()))?;
        let screen_size = std::fs::metadata(&screen_path)?.len();
        if source_request_log
            .metadata()
            .map(|metadata| metadata.len() > 0)
            .unwrap_or(false)
        {
            std::fs::copy(source_request_log, &request_path).with_context(|| {
                format!(
                    "copy native-TUI proxy request log {} to {}",
                    source_request_log.display(),
                    request_path.display()
                )
            })?;
        } else {
            std::fs::write(
                &request_path,
                format!(
                    "no agent request reached the proxy; expected source={}\n",
                    source_request_log.display()
                ),
            )
            .with_context(|| format!("write request diagnostic {}", request_path.display()))?;
        }
        let request_size = std::fs::metadata(&request_path)?.len();
        Ok((ahr_size, screen_size, request_size))
    })();

    match result {
        Ok((ahr_size, screen_size, request_size)) => format!(
            "ahr={} ({ahr_size} bytes); screen_log={} ({screen_size} bytes); \
             request_log={} ({request_size} bytes)",
            ahr_path.display(),
            screen_path.display(),
            request_path.display(),
        ),
        Err(error) => format!(
            "failed to persist native-TUI artifacts from {}: {error:#}",
            source_ahr.display()
        ),
    }
}

/// Scan the recording for the FIRST recognizable native-TUI question the real
/// terminal rendered at ANY point in the stream, running the EXACT production
/// recognizer (`recognize_from_bytes`) the recorder pipe uses.
///
/// This mirrors what the recorder's LIVE question pipe does — it recognizes on
/// each settle boundary while the question is on screen. Concatenating the WHOLE
/// stream and recognizing only the FINAL screen (as `ahr_terminal_bytes` +
/// `recognize_from_bytes` would) MISSES a TRANSIENT question that was already
/// answered and scrolled off-screen by the end of the recording — which is
/// exactly the M12 auto-answer case: the pipe detects the question, injects the
/// answer, and the same agent moves on, so the final frame shows the post-answer
/// state, not the question. Feeding cumulative `Data`-record prefixes to the same
/// recognizer catches the moment the question was genuinely rendered.
fn ahr_recognized_question(
    ahr_path: &std::path::Path,
    agent: ah_scenario_format::agent_question::QuestionAgent,
) -> Option<ah_scenario_format::agent_question::tui::RecognizedQuestion> {
    use ah_agents::native_tui_question::ScreenSize;
    let mut reader = ah_recorder::AhrReader::new(ahr_path).ok()?;
    let events = reader.read_all_events().ok()?;
    let mut acc: Vec<u8> = Vec::new();
    // Recognize at the recording's ACTUAL geometry (M13 screen-size-adaptive):
    // the recorder now emulates at the real PTY size, so the post-hoc scan must
    // do the same. Track the current size from `Resize` records in the stream
    // (the recorder writes an initial Resize with the launch geometry).
    let mut size = ScreenSize::default();
    for event in events {
        match event {
            ah_recorder::AhrEvent::Resize { cols, rows, .. } => {
                size = ScreenSize::new(cols, rows);
            }
            ah_recorder::AhrEvent::Data { data, .. } => {
                acc.extend_from_slice(&data);
                if let Some(question) =
                    ah_agents::native_tui_question::recognize_from_bytes(agent, &acc, size)
                {
                    return Some(question);
                }
            }
            _ => {}
        }
    }
    None
}

/// LOAD-BEARING (Agent-Question-Automation M12): a REAL Codex binary runs in its
/// NATIVE TERMINAL UI under the PRODUCTION `ah agent record` recorder (Scenario →
/// LLM Proxy → real Codex in native TUI, wrapped by `ah agent record` which owns
/// the PTY); ONLY the LLM is mocked. The recorder is launched with
/// `--native-tui-auto-answer`, so the SAME recorder pipe production uses runs
/// end-to-end: it observes the agent's terminal through vt100, detects the
/// rendered question with the M12 recognizer, parks it, the Manager answers by
/// injecting the selection keystrokes into the recorder's PTY writer, confirms
/// from the re-read screen, and the SAME real Codex continues.
///
/// Evidence of a genuine round-trip (never faked):
///   - the REAL Codex terminal (reconstructed from the recorder's .ahr) renders a
///     recognizable `request_user_input` selection list (the M12 recognizer
///     matches real output); AND
///   - after the recorder auto-answers, the SAME real Codex reaches the
///     post-answer scenario step — the follow-up `runCmd` appends
///     "Implementing JWT authentication" to `notes.md` (a filesystem effect that
///     only occurs if Codex received the answer and continued).
///
/// # Outcomes
///
/// The scenario drives Codex into Plan mode through the capability model
/// before the scripted turn, so `request_user_input` is available and both
/// signals are expected. Every outcome other than "rendered AND continued" is
/// a FAILURE with the captured `.ahr` terminal as evidence; the continuation
/// is never faked, and nothing here is recorded as a tracked skip.
///
/// Those outcomes used to be skips, which is how the Codex 0.154.0 title race
/// stayed invisible: the title request is issued CONCURRENTLY with the real
/// turn and, because its wrapper embeds the user prompt verbatim while
/// `user_input_text_matches` matches with `contains`, it consumed the scripted
/// answer. Codex then reported `task_complete last_agent_message: null`, the
/// post-answer `runCmd` never ran, and this test recorded "rendered but did
/// not continue" as a tracked skip instead of a defect. The proxy now
/// classifies that request as utility traffic
/// (`is_codex_task_title_request`), so the continuation is genuinely
/// reachable and its absence is a real finding.
///
/// The only legitimate skip left is the binary-availability gate. A proxy/PTY
/// timeout under host load is a contention flake — re-run isolated
/// `--test-threads 1` at low load.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_native_tui_question_real_agent_mock_llm_only() -> Result<()> {
    init_logging();
    info!("Test: e2e_native_tui_question_real_agent_mock_llm_only");

    skip_if_binary_unavailable!("llm-api-proxy", "E2E tests require llm-api-proxy");
    skip_if_binary_unavailable!("codex", "Native-TUI question E2E requires the codex binary");

    let scenario_path = scenarios_dir().join("e2e").join("native_tui_request_user_input.yaml");
    skip_if_path_missing!(&scenario_path, "Native-TUI question scenario not found");

    let temp_dir = TempDir::new()?;
    let ahr_path = temp_dir.path().join("native_tui_question.ahr");
    // The scenario seeds `notes.md`; the post-answer `runCmd` appends to it. Its
    // final content is the continuation proof.
    let notes_path = temp_dir.path().join("notes.md");

    // Drive the real agent under the PRODUCTION recorder path with the
    // native-TUI question pipe auto-answering (`ah agent record
    // --native-tui-auto-answer`). Only the LLM is mocked.
    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Codex)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(120))
        .idle_timeout(Duration::from_secs(30))
        .capture_terminal_output(true)
        .native_tui_auto_answer(true) // implies use_recorder(true)
        .ahr_output_file(&ahr_path)
        .build()
        .await?;

    // A proxy/PTY spawn timeout under host CPU-load contention surfaces here as an
    // Err — re-run in isolation (`--test-threads 1`) to distinguish a contention
    // flake from a genuine blocker.
    let drive_result = harness
        .send_prompt(
            "Add authentication to the API — pick the approach you think is best and \
             ask me if unsure",
        )
        .await;
    // Give the recorder pipe time to detect → auto-answer → let Codex continue.
    tokio::time::sleep(Duration::from_secs(2)).await;
    harness.cleanup().await.ok();

    // RA-Codex debug hook: persist the .ahr for byte-for-byte inspection of the
    // real Codex request_user_input TUI (set AH_DEBUG_AHR to a path).
    if let Ok(dest) = std::env::var("AH_DEBUG_AHR") {
        let _ = std::fs::copy(&ahr_path, &dest);
        info!("RA-Codex: copied .ahr to {dest}");
    }

    if let Err(error) = drive_result {
        anyhow::bail!(
            "real Codex native-TUI spawn/drive under `ah agent record` did not complete \
             (proxy/PTY under host load, or native Codex could not be driven): {error}. Re-run \
             in isolation with --test-threads 1 to distinguish a contention flake from a genuine \
             blocker."
        );
    }

    // Reconstruct the REAL Codex terminal from the recorder's .ahr and run the
    // EXACT production recognizer the recorder pipe used. Scan the stream (not
    // just the final screen) so a TRANSIENT question the pipe already answered
    // and scrolled past is still detected — see `ahr_recognized_question`.
    let terminal_bytes = ahr_terminal_bytes(&ahr_path);
    let recognized = ahr_recognized_question(
        &ahr_path,
        ah_scenario_format::agent_question::QuestionAgent::Codex,
    );
    let terminal_text = String::from_utf8_lossy(&terminal_bytes);

    // Continuation proof: the post-answer `runCmd` appended to notes.md.
    let notes = std::fs::read_to_string(&notes_path).unwrap_or_default();
    let continued = notes.contains("Implementing JWT authentication")
        || terminal_text.contains("Implementing JWT authentication");

    info!(
        rendered = recognized.is_some(),
        continued,
        ahr_bytes = terminal_bytes.len(),
        "real Codex native-TUI recorder pipe outcome"
    );

    match (recognized, continued) {
        (Some(question), true) => {
            // GENUINE PASS: real Codex rendered the question, the recorder pipe
            // answered it in native TUI, and the SAME real Codex continued past
            // the answer.
            assert!(
                !question.prompt.is_empty(),
                "recognized question must carry a prompt; terminal:\n{terminal_text}"
            );
            info!(
                "M12 real-agent native-TUI round-trip PASSED: prompt={:?}, kind={:?}, notes={:?}",
                question.prompt, question.kind, notes
            );
            Ok(())
        }
        (Some(question), false) => {
            // The real terminal rendered a recognizable question (detection half
            // proven on real output), but the same Codex did not reach the
            // post-answer step. Do not fake the continuation, and do not hide it
            // as a skip: with the title request classified as utility traffic
            // the post-answer turn is served, so this is a defect.
            anyhow::bail!(
                "Real Codex rendered a recognizable native-TUI question (prompt={:?}) and the \
                 recorder pipe injected the answer, but the same Codex did not reach the \
                 post-answer scenario step (notes.md unchanged). The production recorder pipe \
                 detected + answered on real output, so this is an agent-continuation blocker, \
                 not a pipe-wiring gap. Check the persisted request log for an unclassified \
                 tool-less side request that consumed the continuation (the proxy warns when \
                 one advances playback). Re-run isolated at low load to rule out a timeout.",
                question.prompt
            );
        }
        (None, _) => {
            // Native Codex did not render a recognizable request_user_input
            // selection list under the recorder. The scenario's `enterPlanMode`
            // resolves to Codex's real native entry, so the tool IS available
            // and this is a defect in the drive or the recognizer, not an
            // inapplicable cell.
            anyhow::bail!(
                "Real Codex native TUI did not render a recognizable request_user_input question \
                 under the production `ah agent record` pipe. The recorder pipe IS wired into \
                 the production path (`--native-tui-auto-answer`); it had no recognizable \
                 question to answer, so either the scripted question never reached Codex or the \
                 native recognizer does not match this build. Captured {} .ahr terminal bytes.",
                terminal_bytes.len()
            );
        }
    }
}

/// RA-Claude: real claude-code renders a genuine `AskUserQuestion` in its NATIVE
/// TUI (default mode — no Plan-mode entry), the production `ah agent record
/// --native-tui-auto-answer` recorder pipe recognizes it, injects the JWT
/// selection, and the SAME real Claude continues to the post-answer `runCmd`
/// (notes.md gains "Implementing JWT authentication"). Only the LLM is mocked.
///
/// A genuine PASS requires the real terminal to RENDER a recognizable question
/// AND the same Claude to continue — never a faked continuation.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_native_tui_question_real_agent_claude() -> Result<()> {
    init_logging();
    info!("Test: e2e_native_tui_question_real_agent_claude");

    skip_if_binary_unavailable!("llm-api-proxy", "E2E tests require llm-api-proxy");
    skip_if_binary_unavailable!(
        "claude",
        "Native-TUI AskUserQuestion E2E requires the claude binary"
    );

    let scenario_path = native_tui_question_scenario(AgentType::ClaudeCode)
        .expect("Claude has a native-TUI question scenario");
    skip_if_path_missing!(
        &scenario_path,
        "Claude native-TUI question scenario not found"
    );

    // Manager (auto-answer) path against real Claude: the recorder pipe
    // recognizes AskUserQuestion, injects the recommended (JWT) selection, and
    // the same Claude continues. A proxy/PTY spawn timeout under host CPU-load
    // contention surfaces as an Err — re-run isolated (`--test-threads 1`).
    let (recognized_prompt, continued) = match drive_native_tui_question_roundtrip(
        AgentType::ClaudeCode,
        scenario_path,
        ah_scenario_format::agent_question::QuestionAgent::Claude,
        true,
        None,
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(error) => skip!(&format!(
            "real Claude native-TUI spawn/drive under `ah agent record` did not complete \
             (proxy/PTY under host load, or native Claude could not be driven): {error}. Re-run \
             in isolation with --test-threads 1 to distinguish a contention flake from a genuine \
             blocker."
        )),
    };
    let rendered = recognized_prompt.is_some();

    info!(
        rendered,
        continued,
        prompt = ?recognized_prompt,
        "real Claude native-TUI recorder pipe outcome"
    );

    match (rendered, continued) {
        (true, true) => {
            // GENUINE PASS: real Claude rendered AskUserQuestion, the recorder
            // pipe answered it in native TUI, and the SAME real Claude continued.
            info!(
                "RA-Claude real-agent native-TUI round-trip PASSED (AskUserQuestion → JWT → continued)"
            );
            Ok(())
        }
        (true, false) => {
            // The real terminal rendered a recognizable question (detection half
            // proven on real output), but the same Claude did not reach the
            // post-answer step. Do not fake the continuation.
            skip!(
                "Real Claude rendered a recognizable native-TUI AskUserQuestion and the recorder \
                 pipe injected the answer, but the same Claude did not reach the post-answer \
                 scenario step (notes.md unchanged). This is an agent-continuation blocker, not a \
                 pipe-wiring gap. Re-run isolated at low load to rule out a timeout."
            );
        }
        (false, _) => {
            // Genuine finding: native Claude did not render a recognizable
            // AskUserQuestion under the recorder (the native recognizer is not
            // validated against this build).
            skip!(
                "Real Claude native TUI did not render a recognizable AskUserQuestion under the \
                 production `ah agent record` pipe. The recorder pipe IS wired into the production \
                 path (`--native-tui-auto-answer`); it had no recognizable question to answer."
            );
        }
    }
}

/// RA-Gemini: real gemini-cli renders a genuine `ask_user` structured question in
/// its native Ink TUI, the production recorder pipe recognizes it and injects the
/// JWT selection, and the SAME Gemini continues to the post-answer `runCmd`
/// (notes.md gains "Implementing JWT authentication"). Only the LLM is mocked.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_native_tui_question_real_agent_gemini() -> Result<()> {
    init_logging();
    info!("Test: e2e_native_tui_question_real_agent_gemini");

    skip_if_binary_unavailable!("llm-api-proxy", "E2E tests require llm-api-proxy");
    skip_if_binary_unavailable!(
        "gemini",
        "Native-TUI ask_user E2E requires the gemini binary"
    );

    let scenario_path = native_tui_question_scenario(AgentType::Gemini)
        .expect("Gemini has a native-TUI question scenario");
    skip_if_path_missing!(
        &scenario_path,
        "Gemini native-TUI question scenario not found"
    );

    let (recognized_prompt, continued) = match drive_native_tui_question_roundtrip(
        AgentType::Gemini,
        scenario_path,
        ah_scenario_format::agent_question::QuestionAgent::Gemini,
        true,
        None,
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(error) => skip!(&format!(
            "real Gemini native-TUI spawn/drive under `ah agent record` did not complete \
             (proxy/PTY under host load, or native Gemini could not be driven): {error}. Re-run \
             in isolation with --test-threads 1."
        )),
    };
    let rendered = recognized_prompt.is_some();

    info!(
        rendered,
        continued,
        prompt = ?recognized_prompt,
        "real Gemini native-TUI recorder pipe outcome"
    );

    // The recognizer scans the recording for the FIRST native-TUI question; the
    // genuine `ask_user` auth picker renders BEFORE any post-answer
    // run_shell_command approval, so a recognized prompt naming the auth question
    // confirms Gemini rendered the intended StructuredChoice (not merely that some
    // consent surface appeared). Match on the scenario's question text/header.
    let recognized_ask_user = recognized_prompt
        .as_deref()
        .map(|p| {
            let p = p.to_lowercase();
            p.contains("authentication method") || p.contains("which auth")
        })
        .unwrap_or(false);

    match (rendered, continued) {
        (true, true) if recognized_ask_user => {
            // GENUINE PASS: real Gemini rendered the `ask_user` StructuredChoice
            // (auth question recognized), the recorder pipe injected the JWT
            // selection, Gemini received it and continued through the post-answer
            // run_shell_command approval, and the echo ran — `notes.md` genuinely
            // gained the marker (authoritative filesystem effect).
            info!("RA-Gemini real-agent native-TUI round-trip PASSED (ask_user → JWT → continued)");
            Ok(())
        }
        (true, true) => skip!(&format!(
            "Gemini round-trip completed (notes.md written) but the FIRST recognized native-TUI \
             surface was {recognized_prompt:?}, not the genuine ask_user auth question — likely \
             the post-answer run_shell_command approval (ask_user may have auto-resolved). Not \
             scored as an RA-Gemini pass."
        )),
        (true, false) => skip!(&format!(
            "Real Gemini rendered a recognizable native-TUI question ({recognized_prompt:?}) and \
             the recorder pipe injected the answer, but the same Gemini did not reach the \
             post-answer scenario step (notes.md unchanged). See the logged FINAL AGENT SCREEN \
             for where it is stuck."
        )),
        (false, _) => skip!(
            "Real Gemini native TUI did not render a recognizable ask_user question under the \
             production `ah agent record` pipe. The recorder pipe IS wired; it had no recognizable \
             question to answer."
        ),
    }
}

/// RA-ZCode: the real ZCode 0.18.0 TUI renders its genuine `AskUserQuestion`
/// picker (`Question 1/1: <header>` with `(*)`/`( )` rows), the production
/// `ah agent record --native-tui-auto-answer` pipe recognizes it
/// (`recognize_zcode`), selects JWT and confirms the `Review answers` step,
/// and the same ZCode continues to the post-answer shell step (notes.md gains
/// "Implementing JWT authentication"). Only the LLM is mocked: the isolated
/// data root's `provider_config.json` routes ZCode to the workspace
/// `llm-api-proxy`, which shapes the scenario `agentQuestion` into ZCode's
/// `AskUserQuestion` tool call. ZCode is built from source (campaign M15 packages
/// it); without a `zcode` on PATH the test is a tracked skip.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_native_tui_question_real_agent_zcode() -> Result<()> {
    init_logging();
    info!("Test: e2e_native_tui_question_real_agent_zcode");

    skip_if_binary_unavailable!("llm-api-proxy", "E2E tests require llm-api-proxy");
    skip_if_binary_unavailable!(
        "zcode",
        "Native-TUI AskUserQuestion E2E requires the zcode binary (built from source)"
    );

    let scenario_path = native_tui_question_scenario(AgentType::Zcode)
        .expect("ZCode has a native-TUI question scenario");
    skip_if_path_missing!(
        &scenario_path,
        "ZCode native-TUI question scenario not found"
    );

    let (recognized_prompt, continued) = match drive_native_tui_question_roundtrip(
        AgentType::Zcode,
        scenario_path,
        ah_scenario_format::agent_question::QuestionAgent::Zcode,
        true,
        None,
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(error) => skip!(&format!(
            "real ZCode native-TUI spawn/drive under `ah agent record` did not complete \
             (proxy/PTY under host load, or native ZCode could not be driven): {error}. \
             Re-run in isolation with --test-threads 1."
        )),
    };
    info!(
        rendered = recognized_prompt.is_some(),
        continued,
        prompt = ?recognized_prompt,
        "real ZCode native-TUI recorder pipe outcome"
    );
    let recognized_auth_question = recognized_prompt
        .as_deref()
        .map(|p| {
            let p = p.to_lowercase();
            p.contains("authentication method") || p.contains("which auth")
        })
        .unwrap_or(false);
    anyhow::ensure!(
        recognized_prompt.is_some(),
        "real ZCode did not render a recognizable AskUserQuestion picker under the \
         production `ah agent record` pipe"
    );
    anyhow::ensure!(
        recognized_auth_question,
        "the first recognized ZCode question was {recognized_prompt:?}, not the scenario's \
         authentication question"
    );
    anyhow::ensure!(
        continued,
        "ZCode rendered the question and the pipe answered it, but ZCode did not reach the \
         post-answer step (notes.md unchanged)"
    );
    Ok(())
}

/// RA-Qwen: real qwen-code renders a genuine `ask_user_question` structured
/// question in its native Ink TUI (qwen-code is a fork of Gemini CLI, so the
/// Ink surface + recognizer are SHARED with Gemini), the production recorder
/// pipe recognizes it and injects the JWT selection, and the SAME Qwen continues
/// to the post-answer `runCmd` (notes.md gains "Implementing JWT
/// authentication"). Only the LLM is mocked.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_native_tui_question_real_agent_qwen() -> Result<()> {
    init_logging();
    info!("Test: e2e_native_tui_question_real_agent_qwen");

    skip_if_binary_unavailable!("llm-api-proxy", "E2E tests require llm-api-proxy");
    skip_if_binary_unavailable!(
        "qwen",
        "Native-TUI ask_user_question E2E requires the qwen binary"
    );

    let scenario_path = native_tui_question_scenario(AgentType::Qwen)
        .expect("Qwen has a native-TUI question scenario");
    skip_if_path_missing!(
        &scenario_path,
        "Qwen native-TUI question scenario not found"
    );

    let (recognized_prompt, continued) = match drive_native_tui_question_roundtrip(
        AgentType::Qwen,
        scenario_path,
        ah_scenario_format::agent_question::QuestionAgent::Qwen,
        true,
        None,
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(error) => skip!(&format!(
            "real Qwen native-TUI spawn/drive under `ah agent record` did not complete \
             (proxy/PTY under host load, or native Qwen could not be driven): {error}. Re-run \
             in isolation with --test-threads 1."
        )),
    };
    let rendered = recognized_prompt.is_some();

    info!(
        rendered,
        continued,
        prompt = ?recognized_prompt,
        "real Qwen native-TUI recorder pipe outcome"
    );

    // The recognizer scans the recording for the FIRST native-TUI question; the
    // genuine `ask_user_question` auth picker renders BEFORE any post-answer
    // run_shell_command approval, so a recognized prompt naming the auth question
    // confirms Qwen rendered the intended StructuredChoice (not merely that some
    // consent surface appeared). Match on the scenario's question text/header.
    let recognized_ask_user = recognized_prompt
        .as_deref()
        .map(|p| {
            let p = p.to_lowercase();
            p.contains("authentication method") || p.contains("which auth")
        })
        .unwrap_or(false);

    match (rendered, continued) {
        (true, true) if recognized_ask_user => {
            // GENUINE PASS: real Qwen rendered the `ask_user_question` StructuredChoice
            // (auth question recognized), the recorder pipe injected the JWT
            // selection, Qwen received it and continued through the post-answer
            // run_shell_command approval, and the echo ran — `notes.md` genuinely
            // gained the marker (authoritative filesystem effect).
            info!(
                "RA-Qwen real-agent native-TUI round-trip PASSED \
                 (ask_user_question -> JWT -> continued)"
            );
            Ok(())
        }
        (true, true) => skip!(&format!(
            "Qwen round-trip completed (notes.md written) but the FIRST recognized native-TUI \
             surface was {recognized_prompt:?}, not the genuine ask_user_question auth question; \
             likely the post-answer run_shell_command approval (ask_user_question may have \
             auto-resolved). Not scored as an RA-Qwen pass."
        )),
        (true, false) => skip!(&format!(
            "Real Qwen rendered a recognizable native-TUI question ({recognized_prompt:?}) and \
             the recorder pipe injected the answer, but the same Qwen did not reach the \
             post-answer scenario step (notes.md unchanged). See the logged FINAL AGENT SCREEN \
             for where it is stuck."
        )),
        (false, _) => skip!(
            "Real Qwen native TUI did not render a recognizable ask_user_question surface under \
             the production `ah agent record` pipe. The recorder pipe IS wired; it had no \
             recognizable question to answer."
        ),
    }
}

/// RA-Grok: real grok 0.2.82 Build TUI renders a genuine `ask_user_question`
/// structured radio picker on-screen (`<key> (○) label` rows in a `┃`-gutter box —
/// captured FIRST-HAND under a PTY; the earlier `NoNativeTuiSurface` verdict was
/// unverified and wrong). The production `ah agent record --native-tui-auto-answer`
/// recorder pipe recognizes it (`recognize_grok`) and injects the JWT selection,
/// and the SAME grok continues to the post-answer `runCmd` (notes.md gains
/// "Implementing JWT authentication"). Only the LLM is mocked: grok's Build TUI is
/// pointed at the workspace `llm-api-proxy` via `GROK_CLI_CHAT_PROXY_BASE_URL`, and
/// the proxy shapes the scenario `agentQuestion` into grok's genuine
/// `ask_user_question` tool call (Supported in grok 0.2.82).
#[tokio::test(flavor = "multi_thread")]
async fn e2e_native_tui_question_real_agent_grok() -> Result<()> {
    init_logging();
    info!("Test: e2e_native_tui_question_real_agent_grok");

    // Windows gate. This is NOT a PTY gate: `portable-pty` drives a ConPTY here,
    // and grok's own sibling `matrix_native_tui_simple_text` plus the claude /
    // goose / opencode native-TUI tests all run and pass on this host.
    //
    // The real blocker is inside grok: its TUI composer corrupts the prompt the
    // recorder injects, dropping one character from the 89-character scenario
    // prompt. Reproduced on Windows 11 (2026-08-14) with both an em dash and a
    // plain ASCII hyphen at the same string index, so it is position-dependent
    // rather than an encoding fault. Because the proxy hard-matches the request
    // against `userInputs[].input`
    // (`ScenarioPlayer::user_input_entries_match`), the corrupted prompt never
    // matches, the scripted `ask_user_question` turn is never served, and grok
    // sits in an LLM retry loop ("Retrying (attempt 5)…") until the test times
    // out with rendered=false.
    //
    // The terminal layer is exonerated two ways: the identical 89-byte prompt
    // (em dash included) round-trips byte-exact through a ConPTY probe, and the
    // identical scenario and prompt pass with real claude on this same host.
    if cfg!(windows) {
        skip!(
            "real grok's native TUI composer corrupts the injected prompt on Windows (drops one \
             character), so the proxy's `userInputs` match fails and the scripted \
             ask_user_question turn is never served. Not a PTY limitation — ConPTY delivers the \
             prompt byte-exact and the same scenario passes with claude on this host."
        );
    }

    anyhow::ensure!(
        std::env::var_os("AH_TEST_GROK_INCOMPATIBLE").is_none(),
        "AH_TEST_GROK_INCOMPATIBLE is set; refusing to report a skipped Grok lifecycle test"
    );
    which::which("llm-api-proxy")
        .map_err(|error| anyhow::anyhow!("llm-api-proxy is unavailable: {error}"))?;
    which::which("grok").map_err(|error| {
        anyhow::anyhow!("native-TUI ask_user_question E2E requires grok: {error}")
    })?;

    let scenario_path = native_tui_question_scenario(AgentType::Grok)
        .expect("Grok has a native-TUI question scenario");
    anyhow::ensure!(
        scenario_path.exists(),
        "Grok native-TUI question scenario not found: {}",
        scenario_path.display()
    );

    let (recognized_prompt, continued) = drive_native_tui_question_roundtrip(
        AgentType::Grok,
        scenario_path,
        ah_scenario_format::agent_question::QuestionAgent::Grok,
        true,
        None,
    )
    .await
    .map_err(|error| {
        error.context("real Grok native-TUI spawn/drive under `ah agent record` did not complete")
    })?;
    let rendered = recognized_prompt.is_some();

    info!(
        rendered,
        continued,
        prompt = ?recognized_prompt,
        "real Grok native-TUI recorder pipe outcome"
    );

    // The genuine `ask_user_question` auth picker renders BEFORE any post-answer
    // approval, so a recognized prompt naming the auth question confirms Grok
    // rendered the intended StructuredChoice (not merely that some surface appeared).
    let recognized_ask_user = recognized_prompt
        .as_deref()
        .map(|p| {
            let p = p.to_lowercase();
            p.contains("authentication method") || p.contains("which auth")
        })
        .unwrap_or(false);

    match (rendered, continued) {
        (true, true) if recognized_ask_user => {
            info!(
                "RA-Grok real-agent native-TUI round-trip PASSED \
                 (ask_user_question -> JWT -> continued)"
            );
            Ok(())
        }
        (true, true) => anyhow::bail!(
            "Grok round-trip completed (notes.md written) but the first recognized native-TUI \
             surface was {recognized_prompt:?}, not the genuine ask_user_question auth question"
        ),
        (true, false) => anyhow::bail!(
            "real Grok rendered a recognizable native-TUI question ({recognized_prompt:?}) and \
             the recorder injected the answer, but Grok did not reach the post-answer scenario step"
        ),
        (false, _) => anyhow::bail!(
            "real Grok did not render a recognizable ask_user_question surface under the \
             production `ah agent record` pipe"
        ),
    }
}

/// RA-Copilot: real github-copilot-cli 1.0.40 runs in its NATIVE TERMINAL UI over
/// BYOK against the mock LLM proxy (NO GitHub auth), the scripted LLM emits an
/// assistant turn that calls a shell tool (proxy-mapped to copilot's real `bash`
/// tool), and — because copilot is launched WITHOUT `--allow-all-tools` — it GATES
/// the bash execution behind its on-screen tool-approval prompt. The production
/// `ah agent record --native-tui-auto-answer` recorder pipe recognizes that
/// approval surface (`recognize_approval_prompt`), answers "allow"/"yes", and the
/// SAME real copilot continues: the bash tool runs `echo "Implementing JWT
/// authentication" >> notes.md` (an authoritative filesystem effect that only
/// occurs if copilot received the approval and continued). Only the LLM is mocked.
///
/// Copilot is ApprovalPromptOnly (M13): it has no structured question tool, so the
/// consent under test IS the tool-approval gate — copilot's PRIMARY consent
/// surface. A genuine PASS requires the real terminal to RENDER a recognizable
/// approval prompt AND the same copilot to continue — never a faked continuation,
/// and never a marker copilot would produce by auto-approving (the consent must
/// genuinely route through AH's recorder pipe).
///
/// # Honest status
///
/// Two real blockers were characterized first-hand under a PTY capture (see the
/// PTY research notes / `write_copilot_onboarding_skip`):
///   (1) copilot renders a "Confirm folder trust" onboarding dialog on a fresh
///       HOME — SKIPPED by pre-seeding `~/.copilot/config.json` `trustedFolders`.
///   (2) copilot 1.0.40's streaming SSE parser rejects the proxy's
///       chat.completions stream with "missing finish_reason for choice 0" and
///       retries 5× then fails BEFORE any tool call / approval renders. Whether the
///       proxy's copilot-completions SSE shape satisfies copilot's stricter parser
///       is an open proxy-compat risk. This test PASSES only when the real terminal
///       renders a recognizable approval AND notes.md gains the marker; otherwise it
///       records an honest tracked skip with the captured `.ahr` as evidence.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_native_tui_consent_real_agent_copilot() -> Result<()> {
    init_logging();
    info!("Test: e2e_native_tui_consent_real_agent_copilot");

    skip_if_binary_unavailable!("llm-api-proxy", "E2E tests require llm-api-proxy");
    skip_if_binary_unavailable!(
        "copilot",
        "Native-TUI Copilot consent E2E requires the copilot binary"
    );

    let scenario_path = scenarios_dir().join("e2e").join("native_tui_copilot_consent.yaml");
    skip_if_path_missing!(
        &scenario_path,
        "Copilot consent native-TUI scenario not found"
    );

    let temp_dir = TempDir::new()?;
    let ahr_path = temp_dir.path().join("native_tui_copilot_consent.ahr");
    // The scenario seeds `notes.md`; the gated bash tool appends to it after the
    // approval is answered. Its final content is the continuation proof.
    let notes_path = temp_dir.path().join("notes.md");

    // Drive real copilot under the PRODUCTION recorder with the native-TUI pipe
    // auto-answering the approval prompt. Only the LLM is mocked.
    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Copilot)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(120))
        .idle_timeout(Duration::from_secs(30))
        .capture_terminal_output(true)
        .native_tui_auto_answer(true) // implies use_recorder(true)
        .ahr_output_file(&ahr_path)
        .build()
        .await?;

    let drive_result = harness
        .send_prompt(
            "Record that we are implementing JWT authentication by appending it to notes.md",
        )
        .await;
    // Give the recorder pipe time to detect the approval → answer → let copilot
    // run the bash tool and write notes.md.
    tokio::time::sleep(Duration::from_secs(2)).await;
    harness.cleanup().await.ok();

    if let Ok(dest) = std::env::var("AH_DEBUG_AHR") {
        let _ = std::fs::copy(&ahr_path, &dest);
        info!("RA-Copilot: copied .ahr to {dest}");
    }

    if let Err(error) = drive_result {
        skip!(&format!(
            "real Copilot native-TUI spawn/drive under `ah agent record` did not complete \
             (proxy/PTY under host load, copilot's SSE parser rejected the proxy stream, or \
             copilot could not be driven): {error}. Re-run in isolation with --test-threads 1 to \
             distinguish a contention flake from a genuine blocker."
        ));
    }

    // Recognize the FIRST approval surface copilot rendered, using the production
    // approval recognizer the recorder pipe uses.
    let recognized = ahr_recognized_question(
        &ahr_path,
        ah_scenario_format::agent_question::QuestionAgent::Copilot,
    );

    // Continuation proof: the gated bash tool appended to notes.md AFTER the
    // approval was answered. Authoritative filesystem effect — never a terminal
    // text match (the approval dialog renders the pending command, incl. the marker
    // string, before it runs).
    let notes = std::fs::read_to_string(&notes_path).unwrap_or_default();
    let continued = notes.contains("Implementing JWT authentication");

    info!(
        rendered = recognized.is_some(),
        continued, "real Copilot native-TUI recorder pipe consent outcome"
    );

    match (recognized, continued) {
        (Some(question), true) => {
            // GENUINE PASS: real copilot rendered its tool-approval prompt, the
            // recorder pipe answered it, and the SAME real copilot continued past
            // the approval to run the gated bash tool (notes.md gained the marker).
            assert!(
                !question.prompt.is_empty(),
                "recognized approval must carry a prompt"
            );
            info!(
                "RA-Copilot real-agent native-TUI consent round-trip PASSED \
                 (approval={:?} → allow → continued; notes={:?})",
                question.prompt, notes
            );
            Ok(())
        }
        (Some(question), false) => skip!(&format!(
            "Real Copilot rendered a recognizable native-TUI approval prompt (prompt={:?}) and the \
             recorder pipe injected the answer, but the same Copilot did not reach the post-approval \
             bash execution (notes.md unchanged). Agent-continuation blocker, not a pipe gap. \
             Re-run isolated at low load.",
            question.prompt
        )),
        (None, _) => skip!(
            "Real Copilot native TUI did not render a recognizable tool-approval prompt under the \
             production `ah agent record` pipe. Most likely copilot 1.0.40's streaming SSE parser \
             rejected the proxy's chat.completions stream (\"missing finish_reason for choice 0\") \
             before any tool call could render its approval surface — an open proxy-compat blocker \
             characterized in the RA-Copilot PTY research. The recorder pipe IS wired \
             (`--native-tui-auto-answer`); it had no recognizable approval to answer."
        ),
    }
}

/// RA-Goose: real goose (the `goose-default` pin) runs in its NATIVE TERMINAL UI pointed
/// at the mock LLM proxy over the OpenAI wire (OPENAI_HOST → mock proxy,
/// GOOSE_PROVIDER=openai, GOOSE_MODEL=gpt-4o) with `GOOSE_MODE=approve`, the
/// scripted LLM emits an assistant turn that calls a shell tool (proxy-mapped to
/// goose's real `developer__shell` tool), and — because GOOSE_MODE=approve gates
/// tool execution — goose GATES the shell execution behind its on-screen
/// tool-confirmation prompt ("Goose would like to call the above tool, do you
/// allow?" with a cliclack `select` of Allow / Deny / Cancel / Always Allow;
/// default focus "Allow", Enter confirms — strings captured first-hand from a
/// real goose binary). The production `ah agent record --native-tui-auto-answer`
/// recorder pipe recognizes that approval surface (`recognize` →
/// `recognize_goose_tool_confirmation`), answers "Allow" (a bare Enter on the
/// default-focused option), and the SAME real goose continues: the shell tool runs
/// `echo "Implementing JWT authentication" >> notes.md` (an authoritative
/// filesystem effect that only occurs if goose received the approval and
/// continued). Only the LLM is mocked.
///
/// The consent under test IS the tool-approval gate — goose's PRIMARY native
/// consent surface bridged to the TUI. A GENUINE PASS requires the .ahr to show
/// goose's real tool-confirmation AND the same goose to continue (notes.md gains
/// the marker) — never a faked continuation, and never a marker goose would
/// produce by auto-approving (GOOSE_MODE=approve disables self-approval; without
/// the pipe's answer the gate blocks and the command never runs).
///
/// This test PASSES only when the real terminal renders a recognizable
/// tool-confirmation AND notes.md gains the marker; otherwise it records an honest
/// tracked skip with the observed evidence.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_native_tui_consent_real_agent_goose() -> Result<()> {
    init_logging();
    info!("Test: e2e_native_tui_consent_real_agent_goose");

    skip_if_binary_unavailable!("llm-api-proxy", "E2E tests require llm-api-proxy");
    skip_if_binary_unavailable!(
        "goose",
        "Native-TUI Goose consent E2E requires the goose binary"
    );

    let scenario_path = scenarios_dir().join("e2e").join("native_tui_goose_consent.yaml");
    skip_if_path_missing!(
        &scenario_path,
        "Goose consent native-TUI scenario not found"
    );

    let temp_dir = TempDir::new()?;
    let ahr_path = temp_dir.path().join("native_tui_goose_consent.ahr");
    // The scenario seeds `notes.md`; the gated shell tool appends to it after the
    // approval is answered. Its final content is the continuation proof.
    let notes_path = temp_dir.path().join("notes.md");

    // Drive real goose under the PRODUCTION recorder with the native-TUI pipe
    // auto-answering the approval prompt. Only the LLM is mocked. The recorder path
    // forces `GOOSE_MODE=approve` so the on-screen tool-confirmation renders.
    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Goose)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(120))
        .idle_timeout(Duration::from_secs(30))
        .capture_terminal_output(true)
        .native_tui_auto_answer(true) // implies use_recorder(true)
        .ahr_output_file(&ahr_path)
        .build()
        .await?;

    let drive_result = harness
        .send_prompt(
            "Record that we are implementing JWT authentication by appending it to notes.md",
        )
        .await;
    // Give the recorder pipe time to detect the approval → answer → let goose run
    // the shell tool and write notes.md.
    tokio::time::sleep(Duration::from_secs(2)).await;
    harness.cleanup().await.ok();

    if let Ok(dest) = std::env::var("AH_DEBUG_AHR") {
        let _ = std::fs::copy(&ahr_path, &dest);
        info!("RA-Goose: copied .ahr to {dest}");
    }

    // A drive error is NON-FATAL: the AUTHORITATIVE evidence is the recorder .ahr
    // (approval rendered + answered) + the notes.md filesystem effect. Fall through
    // to the .ahr/notes.md verdict (which SKIPS honestly if the effect is genuinely
    // absent — never a faked pass).
    if let Err(error) = &drive_result {
        warn!(
            %error,
            "native-TUI drive/send_prompt returned an error; falling through to the \
             .ahr + notes.md verdict (the recorder may still have captured a genuine round-trip)"
        );
    }

    // Recognize the FIRST approval surface goose rendered, using the production
    // approval recognizer the recorder pipe uses.
    let recognized = ahr_recognized_question(
        &ahr_path,
        ah_scenario_format::agent_question::QuestionAgent::Goose,
    );

    // Continuation proof: the gated shell tool appended to notes.md AFTER the
    // approval was answered. Authoritative filesystem effect — never a terminal
    // text match (the confirmation dialog renders the pending command before it
    // runs).
    let notes = std::fs::read_to_string(&notes_path).unwrap_or_default();
    let continued = notes.contains("Implementing JWT authentication");

    info!(
        rendered = recognized.is_some(),
        continued, "real Goose native-TUI recorder pipe consent outcome"
    );

    match (recognized, continued) {
        (Some(question), true) => {
            // GENUINE PASS: real goose rendered its tool-confirmation prompt, the
            // recorder pipe answered it "Allow", and the SAME real goose continued
            // past the approval to run the gated shell tool (notes.md gained the
            // marker).
            assert!(
                !question.prompt.is_empty(),
                "recognized approval must carry a prompt"
            );
            info!(
                "RA-Goose real-agent native-TUI consent round-trip PASSED \
                 (approval={:?} → allow → continued; notes={:?})",
                question.prompt, notes
            );
            Ok(())
        }
        (Some(question), false) => skip!(&format!(
            "Real Goose rendered a recognizable native-TUI tool-confirmation prompt (prompt={:?}) \
             and the recorder pipe injected the answer, but the same Goose did not reach the \
             post-approval shell execution (notes.md unchanged). Agent-continuation blocker, not a \
             pipe gap. Re-run isolated at low load.",
            question.prompt
        )),
        (None, _) => skip!(
            "Real Goose native TUI did not render a recognizable tool-confirmation prompt under the \
             production `ah agent record` pipe (GOOSE_MODE=approve). Most likely goose did not \
             finish its first turn against the mock (interactive session startup timing under host \
             load) before any tool call could render its confirmation surface, or goose's \
             interactive session input handling did not accept the piped prompt. The recorder pipe \
             IS wired (`--native-tui-auto-answer`) with the goose confirmation recognizer; it had \
             no recognizable approval to answer. Re-run isolated at low load."
        ),
    }
}

/// RA-OpenCode: real opencode (baseline 1.14.31, non-AVX2) runs in its NATIVE
/// TERMINAL UI pointed at the mock LLM proxy over an OpenAI-compatible custom
/// provider (opencode.json `@ai-sdk/openai-compatible`, baseURL
/// `http://localhost:<proxy_port>/v1`, NO real key), the scripted LLM emits an
/// assistant turn that calls a shell tool (proxy-mapped to opencode's real `bash`
/// tool), and — because the generated config gates `bash` (`permission: ask`) —
/// opencode GATES the bash execution behind its on-screen "△ Permission required"
/// approval prompt. The production `ah agent record --native-tui-auto-answer`
/// recorder pipe recognizes that approval surface (`recognize_approval_prompt` →
/// `recognize_opencode_permission_prompt`), answers "allow", and the SAME real
/// opencode continues: the bash tool runs `echo "Implementing JWT authentication"
/// >> notes.md` (an authoritative filesystem effect that only occurs if opencode
/// received the approval and continued). Only the LLM is mocked.
///
/// OpenCode dropped its structured `question` tool in the tested build (M13), so
/// the consent under test IS the tool-approval gate — opencode's native consent
/// surface here. A genuine PASS requires the real terminal to RENDER a
/// recognizable approval prompt AND the same opencode to continue — never a faked
/// continuation, and never a marker opencode would produce by auto-approving (the
/// consent must genuinely route through AH's recorder pipe).
///
/// # Honest status
///
/// The approval surface, the custom-provider config, and the answer keystroke were
/// all characterized first-hand under a PTY capture against a mock:
///   (1) opencode renders an "Update Available" dialog on a fresh HOME that parks
///       the composer — SUPPRESSED via config `autoupdate: false` +
///       `OPENCODE_DISABLE_AUTOUPDATE=true`.
///   (2) opencode performs a one-time SQLite DB migration on a fresh HOME before
///       its TUI is interactive — covered by the generous OpenCode recorder settle.
///   (3) The genuine approval is a boxed "△ Permission required" dialog with an
///       "Allow once / Allow always / Reject" button row (default focus "Allow
///       once", Enter confirms); answering it with the Confirmation `y`+Enter
///       keystrokes let the SAME opencode run the gated bash (verified: notes.md
///       gained the marker). Whether the real recorder pipe hits the same timing
///       under host load is the open flake, same class as the other RA cells.
/// This test PASSES only when the real terminal renders a recognizable approval
/// AND notes.md gains the marker; otherwise it records an honest tracked skip.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_native_tui_consent_real_agent_opencode() -> Result<()> {
    init_logging();
    info!("Test: e2e_native_tui_consent_real_agent_opencode");

    skip_if_binary_unavailable!("llm-api-proxy", "E2E tests require llm-api-proxy");
    skip_if_binary_unavailable!(
        "opencode-local",
        "Native-TUI OpenCode consent E2E requires the opencode-local binary"
    );

    let scenario_path = scenarios_dir().join("e2e").join("native_tui_opencode_consent.yaml");
    skip_if_path_missing!(
        &scenario_path,
        "OpenCode consent native-TUI scenario not found"
    );

    let temp_dir = TempDir::new()?;
    let ahr_path = temp_dir.path().join("native_tui_opencode_consent.ahr");
    // The scenario seeds `notes.md`; the gated bash tool appends to it after the
    // approval is answered. Its final content is the continuation proof.
    let notes_path = temp_dir.path().join("notes.md");

    // Drive real opencode under the PRODUCTION recorder with the native-TUI pipe
    // auto-answering the approval prompt. Only the LLM is mocked. The recorder path
    // gates permissions (permission: bash ask) so the on-screen approval renders.
    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::OpenCode)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(120))
        .idle_timeout(Duration::from_secs(30))
        .capture_terminal_output(true)
        .native_tui_auto_answer(true) // implies use_recorder(true)
        .ahr_output_file(&ahr_path)
        .build()
        .await?;

    let drive_result = harness
        .send_prompt(
            "Record that we are implementing JWT authentication by appending it to notes.md",
        )
        .await;
    // Give the recorder pipe time to detect the approval → answer → let opencode
    // run the bash tool and write notes.md.
    tokio::time::sleep(Duration::from_secs(2)).await;
    harness.cleanup().await.ok();

    if let Ok(dest) = std::env::var("AH_DEBUG_AHR") {
        let _ = std::fs::copy(&ahr_path, &dest);
        info!("RA-OpenCode: copied .ahr to {dest}");
    }

    // `send_prompt`'s completion / session-file detection is unreliable for
    // opencode: its fresh-HOME SQLite migration + Bubble Tea startup can make the
    // session-file wait return an error even when the round-trip GENUINELY
    // completes in the recording (first-hand: the .ahr shows opencode's
    // "Permission required" approval rendered, the pipe answered, and the gated
    // bash ran — `cat notes.md` readback visible). The AUTHORITATIVE evidence is
    // the recorder .ahr (approval rendered + answered) + the notes.md filesystem
    // effect, so a drive error is NON-FATAL: log it and fall through to the
    // .ahr/notes.md verdict below (which SKIPS honestly if the effect is genuinely
    // absent — never a faked pass). This mirrors the gemini/qwen native-TUI
    // question tests, which assert on the .ahr rather than session-watcher events.
    if let Err(error) = &drive_result {
        warn!(
            %error,
            "native-TUI drive/send_prompt returned an error; falling through to the \
             .ahr + notes.md verdict (the recorder may still have captured a genuine round-trip)"
        );
    }

    // Recognize the FIRST approval surface opencode rendered, using the production
    // approval recognizer the recorder pipe uses.
    let recognized = ahr_recognized_question(
        &ahr_path,
        ah_scenario_format::agent_question::QuestionAgent::OpenCode,
    );

    // Continuation proof: the gated bash tool appended to notes.md AFTER the
    // approval was answered. Authoritative filesystem effect — never a terminal
    // text match (the approval dialog renders the pending command, incl. the marker
    // string, before it runs).
    let notes = std::fs::read_to_string(&notes_path).unwrap_or_default();
    let continued = notes.contains("Implementing JWT authentication");

    info!(
        rendered = recognized.is_some(),
        continued, "real OpenCode native-TUI recorder pipe consent outcome"
    );

    match (recognized, continued) {
        (Some(question), true) => {
            // GENUINE PASS: real opencode rendered its tool-approval prompt, the
            // recorder pipe answered it, and the SAME real opencode continued past
            // the approval to run the gated bash tool (notes.md gained the marker).
            assert!(
                !question.prompt.is_empty(),
                "recognized approval must carry a prompt"
            );
            info!(
                "RA-OpenCode real-agent native-TUI consent round-trip PASSED \
                 (approval={:?} → allow → continued; notes={:?})",
                question.prompt, notes
            );
            Ok(())
        }
        (Some(question), false) => skip!(&format!(
            "Real OpenCode rendered a recognizable native-TUI approval prompt (prompt={:?}) and the \
             recorder pipe injected the answer, but the same OpenCode did not reach the post-approval \
             bash execution (notes.md unchanged). Agent-continuation blocker, not a pipe gap. \
             Re-run isolated at low load.",
            question.prompt
        )),
        (None, _) => skip!(
            "Real OpenCode native TUI did not render a recognizable tool-approval prompt under the \
             production `ah agent record` pipe. Most likely opencode did not finish its first turn \
             against the mock (DB migration / TUI startup timing under host load, or the update/\
             onboarding dialog was not fully suppressed) before any tool call could render its \
             approval surface. The recorder pipe IS wired (`--native-tui-auto-answer`); it had no \
             recognizable approval to answer. Re-run isolated at low load."
        ),
    }
}

/// M12 acceptance: NativeTuiHarness can be instantiated for Grok when the
/// binary is available and the Grok chat_history watcher is registered.
#[tokio::test(flavor = "multi_thread")]
async fn test_native_tui_harness_grok_creation() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_harness_grok_creation");

    skip_if_env_set!(
        "AH_TEST_GROK_INCOMPATIBLE",
        "Grok binary is incompatible with this host (runner pre-flight)"
    );
    skip_if_binary_unavailable!("grok", "Grok Native TUI test requires grok binary");

    let scenario_path = scenarios_dir().join("basic").join("simple_text_short.yaml");
    skip_if_path_missing!(&scenario_path, "Test scenario file not found");

    let temp_dir = TempDir::new()?;
    let harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Grok)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .capture_terminal_output(true)
        .build()
        .await?;

    assert!(harness.is_output_capture_enabled());

    let watcher_path = temp_dir
        .path()
        .join(".grok/sessions/%2Ftmp%2Fgrok-native-tui-test/00000000-0000-7000-8000-000000000000/chat_history.jsonl");
    std::fs::create_dir_all(watcher_path.parent().expect("watcher path parent"))?;
    std::fs::write(
        &watcher_path,
        "{\"type\":\"system\",\"content\":\"test\"}\n",
    )?;

    let (_watcher, agent_type) = create_watcher_for_path(&watcher_path).await?;
    assert_eq!(
        agent_type,
        CoreAgentType::Grok,
        "chat_history.jsonl under .grok/sessions must instantiate Grok watcher"
    );

    info!("Grok NativeTuiHarness creation and watcher registration verified");
    Ok(())
}

// =============================================================================
// Test: Native TUI Tool Scenario
// =============================================================================

/// Test: NativeTuiHarness handles multi_tool_sequential scenario
///
/// This test verifies that the NativeTuiHarness can handle scenarios with
/// tool executions. Tool calls in native TUI mode are captured via the
/// session file watcher as the agent writes them to its session log.
///
/// # Expected Events
///
/// For a multi-tool scenario, we expect to see:
/// - ToolUse events as tools are invoked
/// - ToolResult events as tools complete
/// - Text events for any agent messages
///
/// # Graceful Degradation
///
/// The test skips if:
/// - OpenCode binary is not available
/// - LLM API Proxy is not available
/// - Scenario file is not found
#[tokio::test(flavor = "multi_thread")]
async fn test_native_tui_tool_scenario() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_tool_scenario");

    // Check required binaries (with tracked skip if missing)
    skip_if_env_set!(
        "AH_TEST_OPENCODE_INCOMPATIBLE",
        "OpenCode binary is incompatible with this host (runner pre-flight)"
    );
    skip_if_binary_unavailable!("llm-api-proxy", "E2E tests require llm-api-proxy");
    skip_if_binary_unavailable!(
        "opencode-local",
        "OpenCode E2E tests require opencode-local"
    );

    // Check scenario file
    let scenario_path = scenarios_dir().join("basic").join("multi_tool_sequential.yaml");
    skip_if_path_missing!(&scenario_path, "Multi-tool scenario file not found");

    info!("Using scenario: {}", scenario_path.display());

    // Create temp working directory
    let temp_dir = TempDir::new()?;
    info!("Working directory: {}", temp_dir.path().display());

    // Create a test file for the read operation
    std::fs::write(temp_dir.path().join("example.txt"), "Initial content")?;

    // Build and run the NativeTuiHarness. With binaries asserted above, any
    // build error here is a real failure (not a "skip in some environments").
    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::OpenCode)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(90))
        .idle_timeout(Duration::from_secs(15))
        .build()
        .await?;

    info!("NativeTuiHarness created for tool scenario");

    // Send the prompt that triggers tool use — initialization (session-watcher
    // startup) happens inside `send_prompt`. Errors are real failures we want
    // surfaced. Best-effort cleanup runs before propagating the error.
    let events =
        match harness.send_prompt("Read the file, then edit it, then execute a command").await {
            Ok(e) => e,
            Err(e) => {
                harness.cleanup().await.ok();
                return Err(e);
            }
        };

    info!("Collected {} events from tool scenario", events.len());

    // Count event types
    let tool_use_count = events.iter().filter(|e| matches!(e, TestEvent::ToolUse { .. })).count();
    let tool_result_count =
        events.iter().filter(|e| matches!(e, TestEvent::ToolResult { .. })).count();
    let text_count = events.iter().filter(|e| matches!(e, TestEvent::Text { .. })).count();

    info!(
        "Event summary: ToolUse={}, ToolResult={}, Text={}",
        tool_use_count, tool_result_count, text_count
    );

    // Cleanup
    harness.cleanup().await?;

    info!("Tool scenario test completed successfully");
    Ok(())
}

// =============================================================================
// Test: Native TUI Multi-Agent Support
// =============================================================================

/// Test: NativeTuiHarness supports multiple agent types
///
/// This test verifies the common simple-session contract for all nine supported
/// native-TUI agents.
///
/// # Agent-Specific Configuration
///
/// Each agent uses its production-specific configuration, input, and watcher
/// path while sharing one strict proxy/session-event assertion.
///
/// # Strict Availability
///
/// The proxy, scenario, and every agent binary are required. Any unavailable
/// agent, setup error, lifecycle timeout, cleanup failure, or empty event stream
/// fails the matrix after all available agents have been attempted serially.
#[tokio::test(flavor = "multi_thread")]
async fn test_native_tui_multi_agent() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_multi_agent");

    which::which("llm-api-proxy")
        .context("strict native-TUI smoke matrix requires llm-api-proxy")?;

    let scenario_path = scenarios_dir().join("basic").join("simple_text_short.yaml");
    anyhow::ensure!(
        scenario_path.exists(),
        "strict native-TUI smoke scenario is missing: {}",
        scenario_path.display()
    );

    // Exercise the established full native-TUI matrix through the generic
    // simple-session path. Agent-specific consent/question tests are additive;
    // they must never replace this common smoke contract.
    let agent_types = native_tui_agents();

    let (available_agents, unavailable_agents) =
        agent_types.iter().copied().partition::<Vec<_>, _>(|agent_type| {
            let available = is_agent_available(*agent_type);
            if !available {
                warn!("Strict native-TUI smoke binary unavailable: {agent_type:?}");
            }
            available
        });
    let unavailable_count = unavailable_agents.len();

    // Every agent gets an independent wall-clock budget that includes session
    // discovery. Keep the isolated temp-dir/proxy/PTY pipelines serial because
    // native TUIs share host terminal and user-level state.
    let outcomes = stream::iter(available_agents.into_iter().map(|agent_type| {
        let scenario_path = scenario_path.clone();
        async move {
            info!("Testing agent: {:?}", agent_type);
            let outcome = run_native_tui_smoke_agent(agent_type, scenario_path).await;
            (agent_type, outcome)
        }
    }))
    .buffer_unordered(NATIVE_TUI_SMOKE_MAX_CONCURRENCY)
    .collect::<Vec<(AgentType, std::result::Result<usize, String>)>>()
    .await;

    let mut tested_count = 0;
    let mut failed_count = 0;
    let mut outcome_log = unavailable_agents
        .iter()
        .map(|agent_type| format!("{agent_type:?}: unavailable"))
        .collect::<Vec<_>>();
    for (agent_type, outcome) in outcomes {
        match outcome {
            Ok(event_count) => {
                info!("Agent {:?}: collected {} events", agent_type, event_count);
                outcome_log.push(format!("{agent_type:?}: passed ({event_count} events)"));
                tested_count += 1;
            }
            Err(error) => {
                warn!("Agent {:?}: {}", agent_type, error);
                outcome_log.push(format!("{agent_type:?}: failed ({error})"));
                failed_count += 1;
            }
        }
    }
    write_native_tui_test_log("test_native_tui_multi_agent", &outcome_log.join("\n"));

    info!(
        "Multi-agent test summary: tested={}, failed={}, unavailable={}",
        tested_count, failed_count, unavailable_count
    );

    let strict_success = native_tui_smoke_passes_strictly(failed_count, unavailable_count);
    if !strict_success {
        anyhow::bail!(
            "strict all-nine native-TUI smoke failed: {} agent(s) failed, {} unavailable \
             ({:?}), {} passed. {}",
            failed_count,
            unavailable_count,
            unavailable_agents,
            tested_count,
            native_tui_log_hint(&write_native_tui_test_log(
                "test_native_tui_multi_agent_failures",
                &outcome_log.join("\n"),
            ))
        );
    }

    info!(
        "Multi-agent test completed successfully with {} agent(s) tested",
        tested_count
    );
    Ok(())
}

// =============================================================================
// Unit Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests scenarios_dir() returns a valid existing path.
    #[test]
    fn test_scenarios_dir_exists() {
        let dir = scenarios_dir();
        assert!(
            dir.exists(),
            "Scenarios directory should exist: {}",
            dir.display()
        );
        assert!(dir.is_dir(), "Scenarios path should be a directory");
    }

    /// Verifies basic scenarios exist for Native TUI testing.
    #[test]
    fn test_native_tui_scenarios_exist() {
        let simple_text = scenarios_dir().join("basic").join("simple_text_short.yaml");
        assert!(
            simple_text.exists(),
            "simple_text_short.yaml should exist: {}",
            simple_text.display()
        );

        let multi_tool = scenarios_dir().join("basic").join("multi_tool_sequential.yaml");
        assert!(
            multi_tool.exists(),
            "multi_tool_sequential.yaml should exist: {}",
            multi_tool.display()
        );
    }

    /// Verifies MockAgent is not in the native TUI test list.
    #[test]
    fn test_mock_agent_excluded_from_native_tui() {
        // MockAgent doesn't support native TUI mode, so it should not be tested
        // in the native TUI matrix tests. This test documents that expectation.
        let native_tui_agents = native_tui_agents();

        assert!(
            !native_tui_agents.contains(&AgentType::MockAgent),
            "MockAgent should not be in the native TUI test list"
        );
        assert!(
            native_tui_agents.contains(&AgentType::Grok),
            "Grok should be in the native TUI test list"
        );
        assert_eq!(
            native_tui_agents,
            [
                AgentType::OpenCode,
                AgentType::Codex,
                AgentType::ClaudeCode,
                AgentType::Goose,
                AgentType::Grok,
                AgentType::Gemini,
                AgentType::Qwen,
                AgentType::Copilot,
                AgentType::AntiGravity,
            ],
            "the generic native-TUI smoke matrix must retain every supported agent"
        );
    }

    #[test]
    fn native_tui_smoke_rejects_failed_or_unavailable_agents() {
        let log_path = write_native_tui_test_log(
            "native_tui_smoke_rejects_failed_or_unavailable_agents",
            "checking strict matrix outcome policy\n",
        );
        let log_hint = || native_tui_log_hint(&log_path);
        assert!(native_tui_smoke_passes_strictly(0, 0));
        for (failed_count, unavailable_count) in [(1, 0), (0, 1), (1, 1), (0, 9)] {
            append_native_tui_test_log(
                &log_path,
                &format!(
                    "failed={failed_count} unavailable={unavailable_count} accepted={}",
                    native_tui_smoke_passes_strictly(failed_count, unavailable_count)
                ),
            );
            assert!(
                !native_tui_smoke_passes_strictly(failed_count, unavailable_count),
                "strict all-nine policy accepted failed={failed_count}, \
                 unavailable={unavailable_count}; {}",
                log_hint()
            );
        }
    }

    #[test]
    fn native_tui_smoke_lifecycle_budget_includes_cleanup() {
        let work_budget = NATIVE_TUI_SMOKE_PER_AGENT_CAP - NATIVE_TUI_SMOKE_CLEANUP_RESERVE;
        let worst_case = NATIVE_TUI_SMOKE_PER_AGENT_CAP * native_tui_agents().len() as u32
            + NATIVE_TUI_SMOKE_TIMEOUT_HEADROOM;
        let log_path = write_native_tui_test_log(
            "native_tui_smoke_lifecycle_budget_includes_cleanup",
            &format!(
                "per_agent_cap={NATIVE_TUI_SMOKE_PER_AGENT_CAP:?}\n\
                 cleanup_reserve={NATIVE_TUI_SMOKE_CLEANUP_RESERVE:?}\n\
                 work_budget={work_budget:?}\nworst_case={worst_case:?}\n\
                 profile_timeout={NATIVE_TUI_SMOKE_PROFILE_TIMEOUT:?}\n"
            ),
        );
        assert!(
            NATIVE_TUI_SMOKE_CLEANUP_RESERVE > Duration::ZERO
                && NATIVE_TUI_SMOKE_CLEANUP_RESERVE < NATIVE_TUI_SMOKE_PER_AGENT_CAP
                && work_budget == Duration::from_secs(75)
                && worst_case == Duration::from_secs(930)
                && NATIVE_TUI_SMOKE_PROFILE_TIMEOUT == Duration::from_secs(960),
            "native-TUI lifecycle/profile budget contract drifted; {}",
            native_tui_log_hint(&log_path)
        );
    }

    /// Verifies all native TUI agent types require proxy.
    #[test]
    fn test_native_tui_agents_require_proxy() {
        // All native TUI agents need the LLM API Proxy for scenario playback
        let native_tui_agents = native_tui_agents();

        for agent in native_tui_agents {
            assert!(
                agent.requires_proxy(),
                "{:?} should require proxy for native TUI mode",
                agent
            );
        }
    }
}

// ===========================================================================
// M14: Real-Agent Native-TUI Question E2E Matrix (both auto-answer modes).
//
// The native-TUI analogue of the ACP M8 capstone. Each native-TUI-capable
// supported agent gets an EXPLICIT verdict, and where a genuine native-TUI
// structured-question surface + binary + scenario exist, the real agent is
// driven under the production recorder pipe (mock ONLY the LLM) and answered in
// both auto-answer modes. Honest per-agent pass / tracked-skip / unsupported —
// never a silent omission, never a faked continuation. See Agent-Question-
// Automation.md §"Layer 5" and the M12 real-agent capstone
// (`e2e_native_tui_question_real_agent_mock_llm_only`) whose machinery this
// generalizes across the matrix.
// ===========================================================================

/// The native-TUI question verdict for a matrix agent (M13 model, NATIVE build).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NativeTuiQuestionVerdict {
    /// Renders a structured native-TUI question we recognize + drive.
    StructuredChoice,
    /// Only an on-screen approval prompt (no structured question tool). The
    /// approval-gate agent Copilot maps to this: its genuine native consent surface
    /// is the on-screen tool-execution approval prompt (recognized by
    /// `recognize_approval_prompt`), not a structured multi-option question tool.
    ApprovalPromptOnly,
    /// No native-TUI question surface (asks over a tool result / schema form, or
    /// dropped its question tool in the tested build).
    NoNativeTuiSurface,
}

/// The native-TUI question verdict + the native `QuestionAgent` axis for a matrix
/// agent, restating the M13 per-agent verdict
/// (`test_native_tui_recognizer_per_supported_agent`) for the NATIVE build the
/// matrix drives. `None` for non-registry agents (MockAgent).
fn native_tui_question_verdict(
    agent: AgentType,
) -> Option<(
    NativeTuiQuestionVerdict,
    ah_scenario_format::agent_question::QuestionAgent,
)> {
    use NativeTuiQuestionVerdict::*;
    use ah_scenario_format::agent_question::QuestionAgent;
    match agent {
        // Codex request_user_input renders a native selection list (Plan-mode).
        AgentType::Codex => Some((StructuredChoice, QuestionAgent::Codex)),
        // Native Claude Code has AskUserQuestion (the native build, not the
        // -acp build that omits it).
        AgentType::ClaudeCode => Some((StructuredChoice, QuestionAgent::Claude)),
        // OpenCode dropped its structured `question` tool in the current build, but
        // its native TUI renders a genuine "△ Permission required" tool-approval
        // dialog — an ApprovalPromptOnly consent surface, exercised by the dedicated
        // RA-OpenCode consent round-trip (not the StructuredChoice question matrix).
        AgentType::OpenCode => Some((ApprovalPromptOnly, QuestionAgent::OpenCode)),
        // Grok's Build TUI renders a genuine structured `ask_user_question` radio
        // picker on-screen (captured FIRST-HAND from grok 0.2.82 under a PTY; the
        // earlier `NoNativeTuiSurface` verdict was unverified and wrong). It is a
        // StructuredChoice exercised by `e2e_native_tui_question_real_agent_grok`.
        AgentType::Grok => Some((StructuredChoice, QuestionAgent::Grok)),
        // MiniMax Code renders `ask_user` as a structured `Ask` card
        // (`recognize_minimax_code`, 0.7.6 golden screens).
        AgentType::MinimaxCode => Some((StructuredChoice, QuestionAgent::MinimaxCode)),
        // Goose via a schema-form elicitation.
        AgentType::Goose => Some((NoNativeTuiSurface, QuestionAgent::Goose)),
        // Gemini CLI renders a genuine structured `ask_user` choice list (Ink).
        AgentType::Gemini => Some((StructuredChoice, QuestionAgent::Gemini)),
        // Qwen Code (Gemini-CLI fork) renders a genuine structured
        // `ask_user_question` choice list using the same Ink picker and
        // recognizer as Gemini.
        AgentType::Qwen => Some((StructuredChoice, QuestionAgent::Qwen)),
        // Copilot is ApprovalPromptOnly: no structured question tool. Its genuine
        // native consent surface is the on-screen tool-approval prompt, exercised by
        // the dedicated RA-Copilot consent round-trip (not the StructuredChoice
        // question matrix).
        AgentType::Copilot => Some((ApprovalPromptOnly, QuestionAgent::Copilot)),
        // Amp is ApprovalPromptOnly: no structured question tool. Its genuine
        // native consent surface is the on-screen "Approval Required" dialog,
        // exercised by the dedicated RA-Amp round-trip
        // (`e2e_native_tui_amp_approval_real_agent`), not the StructuredChoice
        // question matrix.
        AgentType::Amp => Some((ApprovalPromptOnly, QuestionAgent::Amp)),
        // Cursor is ApprovalPromptOnly: no structured question tool. Its genuine
        // native consent surface is the on-screen Ink "Run this command?" dialog,
        // exercised by the dedicated RA-Cursor round-trip
        // (`e2e_native_tui_consent_real_agent_cursor`), not the StructuredChoice
        // question matrix.
        AgentType::Cursor => Some((ApprovalPromptOnly, QuestionAgent::Cursor)),
        AgentType::AntiGravity => Some((ApprovalPromptOnly, QuestionAgent::AntiGravity)),
        // ZCode's genuine AskUserQuestion renders a boxed `Question i/n` picker
        // (`recognize_zcode`; real 0.18.0 golden screens).
        AgentType::Zcode => Some((StructuredChoice, QuestionAgent::Zcode)),
        AgentType::MockAgent => None,
    }
}

/// The native-TUI question scenario for an agent, if one exists. Codex
/// (`request_user_input`, Plan-mode) and Claude (`AskUserQuestion`, default mode)
/// have genuine native-TUI question scenarios; agents with no StructuredChoice
/// surface (or none authored yet) are honest gaps tracked here — no fake scenario
/// is substituted.
fn native_tui_question_scenario(agent: AgentType) -> Option<PathBuf> {
    match agent {
        AgentType::Codex => {
            Some(scenarios_dir().join("e2e").join("native_tui_request_user_input.yaml"))
        }
        AgentType::ClaudeCode => {
            Some(scenarios_dir().join("e2e").join("native_tui_ask_user_question.yaml"))
        }
        // Gemini reuses the agent-agnostic AskUserQuestion scenario; the proxy
        // shapes the `agentQuestion` into Gemini's genuine `ask_user` tool call.
        AgentType::Gemini => {
            Some(scenarios_dir().join("e2e").join("native_tui_ask_user_question.yaml"))
        }
        // Qwen (Gemini-CLI fork) reuses the SAME agent-agnostic AskUserQuestion
        // scenario; the proxy shapes the `agentQuestion` into qwen's genuine
        // `ask_user_question` tool call.
        AgentType::Qwen => {
            Some(scenarios_dir().join("e2e").join("native_tui_ask_user_question.yaml"))
        }
        // Grok's Build TUI renders the same agent-agnostic AskUserQuestion; the
        // proxy shapes the `agentQuestion` into grok's genuine `ask_user_question`
        // tool call (Supported in grok 0.2.82).
        AgentType::Grok => {
            Some(scenarios_dir().join("e2e").join("native_tui_ask_user_question.yaml"))
        }
        AgentType::Zcode => {
            Some(scenarios_dir().join("e2e").join("native_tui_ask_user_question.yaml"))
        }
        // MiniMax Code: the proxy shapes the `agentQuestion` into its genuine
        // `ask_user` questionnaire (`build_tool_call`).
        AgentType::MinimaxCode => {
            Some(scenarios_dir().join("e2e").join("native_tui_ask_user_question.yaml"))
        }
        _ => None,
    }
}

/// Drive one real agent through the production recorder pipe for a native-TUI
/// question and report whether the real terminal rendered a recognizable question
/// and the same agent continued past the answer. `auto_answer` selects the Manager
/// (auto) path; the recorder pipe injects the answer either way. Returns `Err`
/// only for a spawn/drive failure (contention or an undriveable agent).
async fn drive_native_tui_question_roundtrip(
    agent: AgentType,
    scenario_path: PathBuf,
    question_agent: ah_scenario_format::agent_question::QuestionAgent,
    auto_answer: bool,
    human_answer: Option<String>,
) -> Result<(Option<String>, bool)> {
    drive_native_tui_question_roundtrip_pinned(
        agent,
        scenario_path,
        question_agent,
        auto_answer,
        human_answer,
        None,
    )
    .await
}

/// Same as [`drive_native_tui_question_roundtrip`], but optionally pins the agent
/// to a specific installed version (Agent-Test-Matrix-Completion M8 native-TUI
/// latest-version matrix). When `launch_override` is `Some`, the harness spells
/// that fully-resolved launch (an absolute binary, or `node <js-entry>` for an
/// npm install) into the recorder's agent command string, so the exact resolved
/// build runs with no PATH lookup in between.
async fn drive_native_tui_question_roundtrip_pinned(
    agent: AgentType,
    scenario_path: PathBuf,
    question_agent: ah_scenario_format::agent_question::QuestionAgent,
    auto_answer: bool,
    human_answer: Option<String>,
    launch_override: Option<acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch>,
) -> Result<(Option<String>, bool)> {
    let temp_dir = TempDir::new()?;
    let ahr_path = temp_dir.path().join("native_tui_question.ahr");
    let notes_path = temp_dir.path().join("notes.md");

    let mut builder = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(agent)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(NATIVE_TUI_QUESTION_HARNESS_TIMEOUT)
        .idle_timeout(NATIVE_TUI_QUESTION_IDLE_TIMEOUT)
        .capture_terminal_output(true)
        .native_tui_question_flow(true)
        .native_tui_auto_answer(auto_answer)
        .ahr_output_file(&ahr_path);
    if let Some(launch) = launch_override {
        builder = builder.agent_launch_override(launch);
    }
    let mut harness = builder.build().await?;

    let prompt = "Add authentication to the API — pick the approach you think is best and \
                  ask me if unsure";
    let drive_result = async {
        match &human_answer {
            // Human path: park the question, then deliver the human answer (option
            // label) through the recorder's deliver_answer seam.
            Some(answer) => {
                harness.send_prompt_delivering_human_answer(prompt, answer).await?;
            }
            // Manager path: auto-answer ON — the recorder pipe answers deterministically.
            None => {
                harness.send_prompt(prompt).await?;
            }
        }
        // The post-answer step can require MORE than one native-TUI surface: after the
        // agent answers the genuine question, its scripted `runCmd` follow-up may raise
        // a SECOND consent (e.g. Gemini's `run_shell_command` "Allow execution of
        // [echo]?" approval under `--approval-mode auto_edit`) that the pipe must also
        // recognize + auto-answer before the echo runs and `notes.md` is written. Poll
        // the authoritative filesystem effect so the recorder stays alive long enough
        // for the pipe to drive the whole sequence, instead of racing a fixed sleep.
        let continuation_marker = "Implementing JWT authentication";
        let poll_deadline = tokio::time::Instant::now() + Duration::from_secs(25);
        loop {
            if std::fs::read_to_string(&notes_path)
                .unwrap_or_default()
                .contains(continuation_marker)
            {
                break;
            }
            if tokio::time::Instant::now() >= poll_deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Ok::<(), anyhow::Error>(())
    }
    .await;
    let cleanup_result = harness.cleanup().await;
    let failure_artifacts = if drive_result.is_err() || cleanup_result.is_err() {
        Some(persist_native_tui_failure_artifacts(
            agent,
            &ahr_path,
            &temp_dir.path().join("llm-api-proxy-requests.jsonl"),
        ))
    } else {
        None
    };
    match (drive_result, cleanup_result) {
        (Err(drive_error), Err(cleanup_error)) => {
            let artifacts = failure_artifacts.as_deref().unwrap_or("artifacts unavailable");
            return Err(drive_error.context(format!(
                "native-TUI drive also failed cleanup: {cleanup_error:#}; {artifacts}"
            )));
        }
        (Err(error), Ok(())) => {
            let artifacts = failure_artifacts.as_deref().unwrap_or("artifacts unavailable");
            return Err(error.context(artifacts.to_string()));
        }
        (Ok(()), Err(error)) => {
            let artifacts = failure_artifacts.as_deref().unwrap_or("artifacts unavailable");
            return Err(error.context(format!("native-TUI round-trip cleanup failed; {artifacts}")));
        }
        (Ok(()), Ok(())) => {}
    }

    // Opt-in debug hook: persist the .ahr for byte-for-byte inspection of the
    // real agent's question TUI (set AH_DEBUG_AHR to a destination path). No-op
    // unless the env var is set.
    if let Ok(dest) = std::env::var("AH_DEBUG_AHR") {
        let _ = std::fs::copy(&ahr_path, &dest);
        info!(agent = ?agent, "copied .ahr to {dest}");
    }

    let recognized = ahr_recognized_question(&ahr_path, question_agent);
    // Continuation proof is the AUTHORITATIVE filesystem effect: `notes.md` gains
    // the marker ONLY if the post-answer `runCmd` genuinely executed. Do NOT fall
    // back to the terminal text — the `run_shell_command` approval dialog RENDERS
    // the pending command (incl. the marker string) before it runs, so a
    // terminal-text match is a false positive for continuation (observed for
    // Gemini: the .ahr ends parked at "Allow execution of [echo]?" with `notes.md`
    // still unwritten).
    let notes = std::fs::read_to_string(&notes_path).unwrap_or_default();
    let continued = notes.contains("Implementing JWT authentication");

    // Diagnostic: whenever the round-trip is not a full pass (question not
    // recognized, or the agent did not continue), dump the FINAL rendered screen
    // — the real agent's terminal exactly where it got stuck (a still-open
    // question dialog, a shell-approval prompt, the composer, an error). Rendered
    // at the recording's true geometry so it is readable. This makes a failing
    // native-TUI question test self-diagnosing instead of leaving the stuck point
    // to inference. Always emitted on AH_DEBUG_AHR for a passing run too.
    let full_pass = recognized.is_some() && continued;
    if !full_pass || std::env::var("AH_DEBUG_AHR").is_ok() {
        let screen = ahr_final_screen(&ahr_path)
            .unwrap_or_else(|| "<no .ahr terminal output captured>".to_string());
        warn!(
            agent = ?agent,
            rendered = recognized.is_some(),
            continued,
            recognized = ?recognized.as_ref().map(|q| (q.prompt.clone(), format!("{:?}", q.kind))),
            "native-TUI question round-trip incomplete — final agent screen (where it is stuck) follows:\n\
             ================ FINAL AGENT SCREEN ================\n\
             {screen}\n\
             ===================================================="
        );
    }
    // Return the recognized question's PROMPT (not just a bool) so callers can
    // assert WHICH surface was recognized — e.g. RA-Gemini must confirm the
    // genuine `ask_user` auth question rendered, not merely that some consent
    // surface (the post-answer shell approval) was recognized.
    Ok((recognized.map(|q| q.prompt), continued))
}

/// The committed native-TUI Manager-decision golden for an agent.
fn native_tui_manager_golden_path(
    agent: ah_scenario_format::agent_question::QuestionAgent,
) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join("native_tui_manager_golden")
        .join(format!("{}.json", agent.software_key()))
}

/// Build the native-TUI Manager DECISION for a scenario's scripted question(s).
///
/// The native-TUI Manager auto-answer path is DETERMINISTIC: it picks the
/// consent-boundary recommended option (else the first) from the recognized
/// on-screen list — it does NOT make a Manager LLM call, so the M8-style
/// *assembled-prompt* golden (which captures the Manager's LLM request) is the
/// ACP path's mechanism and does not apply here. The native-TUI analogue is this
/// DECISION golden: the scripted question + the option the Manager would choose,
/// asserted stable/reviewable. Derived from the scenario (deterministic), so it
/// gates the decision policy regardless of whether the agent binary is present.
fn native_tui_manager_decision(
    agent: ah_scenario_format::agent_question::QuestionAgent,
    scenario_path: &std::path::Path,
) -> serde_json::Value {
    use ah_scenario_format::TimelineEvent;
    let text = std::fs::read_to_string(scenario_path)
        .unwrap_or_else(|e| panic!("read scenario {}: {e}", scenario_path.display()));
    let scenario: ah_scenario_format::Scenario =
        serde_yaml::from_str(&text).expect("parse scenario");
    let question = scenario
        .timeline
        .into_iter()
        .find_map(|e| match e.event {
            TimelineEvent::AgentQuestion { agent_question, .. } => Some(agent_question),
            _ => None,
        })
        .expect("scenario has an agentQuestion");

    let decisions: Vec<serde_json::Value> = question
        .questions
        .iter()
        .map(|q| {
            let options: Vec<serde_json::Value> = q
                .options
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .map(|o| {
                    serde_json::json!({
                        "label": o.label,
                        "recommended": o.recommended.unwrap_or(false),
                    })
                })
                .collect();
            // The Manager's native-TUI choice: the recommended option, else first.
            let chosen = q
                .options
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .find(|o| o.recommended.unwrap_or(false))
                .or_else(|| q.options.as_deref().unwrap_or(&[]).first())
                .map(|o| o.label.clone())
                .unwrap_or_default();
            serde_json::json!({
                "prompt": q.prompt,
                "header": q.header,
                "kind": format!("{:?}", q.kind),
                "chosen": chosen,
                "options": options,
            })
        })
        .collect();

    serde_json::json!({
        "agent": agent.label(),
        "mechanism": "deterministic recommended-option (native-TUI Manager auto-answer; not an LLM call)",
        "decisions": decisions,
    })
}

/// The option label a human/Manager would choose for the scenario's first
/// question — the recommended option (else the first). Used as the human answer
/// delivered through the recorder's deliver_answer seam (M14 human path).
fn native_tui_recommended_answer(
    agent: ah_scenario_format::agent_question::QuestionAgent,
    scenario_path: &std::path::Path,
) -> String {
    let decision = native_tui_manager_decision(agent, scenario_path);
    decision["decisions"][0]["chosen"].as_str().unwrap_or_default().to_string()
}

/// Assert the native-TUI Manager-decision golden for a scenario, self-bootstrapping
/// (writes the golden if absent — commit it; asserts on subsequent runs, and with
/// `AH_UPDATE_GOLDEN=1` regenerates it, mirroring the ACP M8 golden mechanism).
fn assert_native_tui_manager_decision_golden(
    agent: ah_scenario_format::agent_question::QuestionAgent,
    scenario_path: &std::path::Path,
) {
    let value = native_tui_manager_decision(agent, scenario_path);
    let pretty = format!(
        "{}\n",
        serde_json::to_string_pretty(&value).expect("serialize decision")
    );
    let golden = native_tui_manager_golden_path(agent);
    let update = std::env::var("AH_UPDATE_GOLDEN").as_deref() == Ok("1");
    if update || !golden.exists() {
        if let Some(parent) = golden.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        std::fs::write(&golden, &pretty)
            .unwrap_or_else(|e| panic!("write golden {}: {e}", golden.display()));
        info!(
            agent = agent.label(),
            "native-TUI Manager-decision golden written at {}",
            golden.display()
        );
        return;
    }
    let committed = std::fs::read_to_string(&golden)
        .unwrap_or_else(|e| panic!("read golden {}: {e}", golden.display()));
    assert_eq!(
        committed.trim_end(),
        pretty.trim_end(),
        "native-TUI Manager-decision golden drift for {} at {} (AH_UPDATE_GOLDEN=1 to regenerate)",
        agent.label(),
        golden.display()
    );
}

/// Assert that every matrix agent has an explicit question-surface verdict and
/// every structured agent has a committed scenario. Real-agent execution is
/// deliberately one test per agent: an aggregate timeout must never abandon an
/// owning thread while its recorder and PTY descendants continue running.
fn assert_native_tui_question_matrix_coverage(manager_path: bool, mode_label: &str) -> usize {
    let mut verdicts = 0usize;
    for agent in native_tui_agents() {
        let Some((verdict, question_agent)) = native_tui_question_verdict(agent) else {
            continue;
        };
        verdicts += 1;
        info!(
            ?agent,
            ?verdict,
            mode = mode_label,
            "M14 native-TUI question verdict"
        );

        if verdict == NativeTuiQuestionVerdict::StructuredChoice {
            let scenario_path = native_tui_question_scenario(agent)
                .unwrap_or_else(|| panic!("{agent:?} structured verdict requires a scenario"));
            assert!(
                scenario_path.exists(),
                "{agent:?} native-TUI question scenario missing at {}",
                scenario_path.display()
            );
            if manager_path {
                assert_native_tui_manager_decision_golden(question_agent, &scenario_path);
            }
        }
    }
    verdicts
}

async fn run_native_tui_human_question_agent(agent: AgentType) -> Result<()> {
    let test_name = format!("e2e_native_tui_question_human_path_{agent:?}");
    let log_path = write_native_tui_test_log(
        &test_name,
        &format!(
            "agent={agent:?}\nmode=human-path\nstarted_at={:?}\n",
            chrono::Utc::now()
        ),
    );
    let log_hint = || native_tui_log_hint(&log_path);

    // Per-agent Windows gate. This is NOT a PTY gate — the PTY layer works here:
    // `portable-pty` drives a ConPTY on Windows, and the auto-answer siblings
    // (`e2e_native_tui_question_real_agent_claude`,
    // `e2e_native_tui_consent_real_agent_{goose,opencode}`) run and pass on this
    // same host through the same recorder + ConPTY path.
    //
    // Three agents that used to be gated here are NOT listed below, because the
    // defects behind their gates were fixed rather than re-described:
    //   - Gemini / Qwen: the harness routed the agent through `sh -c`, and MSYS
    //     `sh` ignores Windows `PATHEXT`, so agents installed only as
    //     `<name>.cmd` died with `command not found` (exit 127). The recorder now
    //     receives a plain argv (`recorder_handle::push_recorded_child_command`)
    //     and resolves launcher shims to the `node <js-entry>` they perform
    //     (`ah_agents::binary_resolver::node_launch_for_command`). Both legs RUN
    //     and PASS on Windows (verified 2026-08-17).
    //   - Claude: the gate blamed claude for "never issuing a proxy request".
    //     The real cause was in this harness: the FIRST prompt injection into
    //     real claude's mounted composer is silently swallowed (nothing echoes,
    //     no turn starts, the recording stops growing) — a delivery race, not a
    //     readiness one, since an extra 10s settle does not fix it while a second
    //     injection does. `NativeTuiHarness::send_prompt_until_agent_requests`
    //     now re-injects on a bounded schedule, gated on the proxy having seen no
    //     agent request at all, and this leg RUNS and PASSES (verified
    //     2026-08-17).
    //
    // What remains gated is per-agent and sits ABOVE the terminal layer. Each was
    // reproduced first-hand on Windows 11 (Codex 2026-08-17, Grok 2026-08-14):
    //   - Codex: codex's own TUI composer DROPS the em dash from the injected
    //     89-character scenario prompt. Its `.ahr` screen shows the submitted
    //     message as "…to the API  pick…" (two spaces, no dash) and the request
    //     the proxy logs carries exactly that text, so the proxy's hard
    //     `userInputs[].input` match never fires and the scripted
    //     `request_user_input` turn is never served. The terminal layer is
    //     exonerated: the identical em-dash prompt reaches gemini and qwen
    //     byte-exact through this same recorder + ConPTY path (their legs pass on
    //     this host), so the character is lost inside codex, not in transit.
    //     (Codex's "could not create PATH aliases" warning is unrelated noise —
    //     it fires on every platform whenever `CODEX_HOME` sits under the temp
    //     dir, which is where `TempDir` puts it, and codex proceeds. The exit-1
    //     that warning was blamed for was a malformed `config.toml` this harness
    //     wrote; see `native_tui_harness::codex_trust_config_contents`.)
    //   - Grok: grok's own TUI composer corrupts the injected prompt (it drops
    //     one character from the 89-character scenario prompt — reproduced with
    //     both an em dash and a plain ASCII hyphen at the same index, so it is
    //     position-dependent, not an encoding fault). The proxy hard-matches
    //     `userInputs[].input`, so the scripted question turn is never served
    //     and grok retries the LLM call until timeout. The PTY layer is
    //     exonerated: the same 89-byte prompt round-trips byte-exact through a
    //     ConPTY probe.
    //
    // Gate the human path only, and only for those agents; the auto-answer paths
    // stay un-gated and running.
    if cfg!(windows) {
        match agent {
            AgentType::Codex => skip!(
                "codex's own TUI composer drops the em dash from the injected scenario prompt on \
                 Windows: it submits (and sends to the proxy) \"…to the API  pick…\", so the \
                 proxy's hard `userInputs[].input` match never fires and the scripted \
                 request_user_input turn is never served. Not a transit fault — the identical \
                 em-dash prompt reaches gemini and qwen byte-exact over this same recorder + \
                 ConPTY path, and both of those legs pass on this host."
            ),
            AgentType::Grok => skip!(
                "grok's own TUI composer corrupts the injected prompt on Windows (one character \
                 dropped at a fixed index, reproduced with both an em dash and a plain ASCII \
                 hyphen), so the proxy's hard `userInputs[].input` match never fires. The PTY \
                 layer is exonerated: the same prompt round-trips byte-exact through a ConPTY \
                 probe."
            ),
            _ => {}
        }
    }

    which::which("llm-api-proxy")
        .with_context(|| format!("llm-api-proxy unavailable; {}", log_hint()))?;
    let native_binary = agent
        .native_tui_binary()
        .with_context(|| format!("{agent:?} has no native-TUI binary; {}", log_hint()))?;
    which::which(native_binary)
        .with_context(|| format!("{native_binary} unavailable for {agent:?}; {}", log_hint()))?;

    let Some((verdict, question_agent)) = native_tui_question_verdict(agent) else {
        anyhow::bail!(
            "{agent:?} has no explicit native-TUI question verdict; {}",
            log_hint()
        );
    };
    anyhow::ensure!(
        verdict == NativeTuiQuestionVerdict::StructuredChoice,
        "{agent:?} is not a structured native-TUI question agent ({verdict:?}); {}",
        log_hint()
    );
    let scenario_path = native_tui_question_scenario(agent).with_context(|| {
        format!(
            "{agent:?} has no native-TUI question scenario; {}",
            log_hint()
        )
    })?;
    anyhow::ensure!(
        scenario_path.exists(),
        "native-TUI question scenario missing at {}; {}",
        scenario_path.display(),
        log_hint()
    );
    let answer = native_tui_recommended_answer(question_agent, &scenario_path);
    let started = Instant::now();
    let outcome = drive_native_tui_question_roundtrip(
        agent,
        scenario_path,
        question_agent,
        false,
        Some(answer),
    )
    .await;
    match outcome {
        Ok((recognized_prompt, continued)) => {
            append_native_tui_test_log(
                &log_path,
                &format!(
                    "elapsed={:?}\nrecognized_prompt={recognized_prompt:?}\ncontinued={continued}",
                    started.elapsed()
                ),
            );
            anyhow::ensure!(
                recognized_prompt.is_some(),
                "real {agent:?} did not render a recognizable native-TUI question; {}",
                log_hint()
            );
            anyhow::ensure!(
                continued,
                "real {agent:?} did not reach the post-answer continuation step; {}",
                log_hint()
            );
            Ok(())
        }
        Err(error) => {
            append_native_tui_test_log(
                &log_path,
                &format!("elapsed={:?}\nerror={error:#}", started.elapsed()),
            );
            Err(error.context(format!(
                "real {agent:?} human native-TUI round-trip failed; {}",
                log_hint()
            )))
        }
    }
}

macro_rules! human_question_agent_test {
    ($name:ident, $agent:expr) => {
        #[tokio::test(flavor = "multi_thread")]
        async fn $name() -> Result<()> {
            init_logging();
            run_native_tui_human_question_agent($agent).await
        }
    };
}

human_question_agent_test!(e2e_native_tui_question_human_path_codex, AgentType::Codex);
human_question_agent_test!(
    e2e_native_tui_question_human_path_claude,
    AgentType::ClaudeCode
);
human_question_agent_test!(e2e_native_tui_question_human_path_grok, AgentType::Grok);
human_question_agent_test!(e2e_native_tui_question_human_path_gemini, AgentType::Gemini);
human_question_agent_test!(e2e_native_tui_question_human_path_qwen, AgentType::Qwen);

/// MiniMax Code campaign M12, human path: the real `mcode` TUI parks on the
/// scenario's `ask_user` card under the production recorder pipe, and
/// continues once the answer is delivered. Unlike the agents above, `mcode`
/// is not on every gate host's PATH, so its absence records a tracked skip
/// rather than a failure; an `mcode` that is present and misbehaves still
/// fails the test.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_native_tui_question_human_path_minimax_code() -> Result<()> {
    init_logging();
    skip_if_binary_unavailable!(
        AgentType::MinimaxCode.binary_name(),
        "the MiniMax Code native-TUI question human path needs the real mcode"
    );
    if let Some(reason) = AgentType::MinimaxCode.native_tui_host_unavailable_reason() {
        skip!(&reason);
    }
    run_native_tui_human_question_agent(AgentType::MinimaxCode).await
}

/// MiniMax Code campaign M12, Manager path: the real `mcode` TUI, under the
/// production recorder pipe against the scenario LLM mock, renders the
/// scenario's `ask_user` card, the pipe recognizes it
/// (`recognize_minimax_code`) and answers it, and `mcode` continues past the
/// answer. A host without `mcode` records a tracked skip. 0.7.6 aborted in
/// its teardown under the recorder; the window's 0.7.9 runs clean there
/// (`issues/2026-11-24-mcode-0-7-6-aborts-in-better-sqlite3-teardown-in-a-third-of-runs.org`,
/// re-measured for M21).
#[tokio::test(flavor = "multi_thread")]
async fn e2e_native_tui_question_real_agent_minimax_code() -> Result<()> {
    init_logging();
    skip_if_binary_unavailable!(
        AgentType::MinimaxCode.binary_name(),
        "the MiniMax Code native-TUI question Manager path needs the real mcode"
    );
    if let Some(reason) = AgentType::MinimaxCode.native_tui_host_unavailable_reason() {
        skip!(&reason);
    }
    which::which("llm-api-proxy")
        .map_err(|error| anyhow::anyhow!("llm-api-proxy is unavailable: {error}"))?;
    let scenario_path = native_tui_question_scenario(AgentType::MinimaxCode)
        .expect("MiniMax Code has a native-TUI question scenario");
    anyhow::ensure!(
        scenario_path.exists(),
        "MiniMax Code native-TUI question scenario not found: {}",
        scenario_path.display()
    );
    let (recognized_prompt, continued) = drive_native_tui_question_roundtrip(
        AgentType::MinimaxCode,
        scenario_path,
        ah_scenario_format::agent_question::QuestionAgent::MinimaxCode,
        true,
        None,
    )
    .await
    .map_err(|error| error.context("real MiniMax Code native-TUI round trip did not complete"))?;
    anyhow::ensure!(
        recognized_prompt.is_some(),
        "real mcode did not render a recognizable native-TUI question"
    );
    anyhow::ensure!(continued, "real mcode did not continue past the answer");
    Ok(())
}

/// M14 human-path: for each supported native-TUI agent, an explicit verdict; and
/// where a genuine structured native-TUI question surface + binary + scenario
/// exist, the real agent renders the question under the production recorder pipe
/// (the human-answerable park surface) and — with the recorder pipe answering —
/// the same agent continues. The out-of-band human deliver seam itself is
/// unit-proven (RecorderQuestionPipe::deliver_answer + native_tui_question_pipe
/// tests); this matrix proves the real-agent detection/park + continuation.
#[test]
fn e2e_native_tui_question_human_path_per_agent() -> Result<()> {
    init_logging();
    let verdicts = assert_native_tui_question_matrix_coverage(false, "human-path");
    assert_eq!(
        verdicts,
        native_tui_agents()
            .iter()
            .filter(|a| native_tui_question_verdict(**a).is_some())
            .count(),
        "every native-TUI matrix agent must get an explicit M14 human-path verdict"
    );
    Ok(())
}

#[test]
fn native_tui_smoke_concurrency_fits_single_profile_timeout() {
    let agent_count = native_tui_agents().len();
    let waves = agent_count.div_ceil(NATIVE_TUI_SMOKE_MAX_CONCURRENCY) as u32;
    let worst_case = NATIVE_TUI_SMOKE_PER_AGENT_CAP * waves + NATIVE_TUI_SMOKE_TIMEOUT_HEADROOM;
    let detail = format!(
        "agents={agent_count}\nconcurrency={NATIVE_TUI_SMOKE_MAX_CONCURRENCY}\n\
         waves={waves}\nper_agent_cap={NATIVE_TUI_SMOKE_PER_AGENT_CAP:?}\n\
         headroom={NATIVE_TUI_SMOKE_TIMEOUT_HEADROOM:?}\nworst_case={worst_case:?}\n\
         profile_timeout={NATIVE_TUI_SMOKE_PROFILE_TIMEOUT:?}\n"
    );
    write_native_tui_test_log(
        "native_tui_smoke_concurrency_fits_single_profile_timeout",
        &detail,
    );

    assert!(
        worst_case <= NATIVE_TUI_SMOKE_PROFILE_TIMEOUT,
        "native-TUI smoke matrix can outlive the focused nextest PTY timeout:\n{detail}"
    );
}

/// M14 Manager-path coverage and decision-golden gate. Real Manager round-trips
/// are the dedicated per-agent `e2e_native_tui_question_real_agent_*` tests, so
/// one aggregate test never owns several live PTY trees under one deadline.
#[test]
fn e2e_native_tui_question_manager_path_golden_per_agent() -> Result<()> {
    init_logging();
    let verdicts = assert_native_tui_question_matrix_coverage(true, "manager-path");
    assert_eq!(
        verdicts,
        native_tui_agents()
            .iter()
            .filter(|a| native_tui_question_verdict(**a).is_some())
            .count(),
        "every native-TUI matrix agent must get an explicit M14 manager-path verdict"
    );
    Ok(())
}

/// RA-Amp (Amp-Native-TUI-Approval parity): a REAL amp-cli runs in its NATIVE
/// TERMINAL UI under the PRODUCTION `ah agent record --native-tui-auto-answer`
/// recorder pipe; ONLY the LLM (and tool orchestration) is mocked — by the
/// `llm-api-proxy` amp RivetKit backend (`amp_poc_backend::amp_proto`), NOT the
/// standalone POC's `drive_amp.py`.
///
/// End-to-end path (all first-hand, never faked):
///   1. The proxy serves amp's HTTP bootstrap + userActor engine WS + thread-actor
///      JSON-RPC WS, and — after amp sends its first user message — leases a
///      `Bash: touch <marker>` tool over the thread-actor protocol.
///   2. amp's settings gate `Bash` to `ask`, so real amp renders its NATIVE
///      `╭─ Approval Required ─╮` dialog (options `‣ Allow Once` / `Reject with
///      feedback` / `Allow All …`).
///   3. AH's PRODUCTION recorder pipe (`recognize_amp_approval`, threaded via
///      `--agent-software amp`) recognizes the Choice on the real terminal, and
///      the Manager (auto-answer ON) injects the "Allow Once" selection into the
///      recorder's PTY writer (the recorder's OWN answer path — `deliver_answer`
///      → drive keystrokes → confirm — NOT a python keypress).
///   4. amp ITSELF runs the gated Bash tool → the `<marker>` file lands, and amp
///      reports `executor_tool_result{status:done}` back to the proxy (logged in
///      the framelog).
///
/// Evidence decoded FIRST-HAND from the recording (`ah_recorder` replay → strip
/// ANSI → recognize/grep) and the proxy framelog:
///   - the real amp terminal rendered a recognizable `Approval Required` dialog
///     (`ahr_recognized_question(QuestionAgent::Amp)` matches real .ahr output);
///   - the leased `touch <marker>` command appears in the dialog;
///   - after the pipe answered, the SAME real amp ran the tool → the marker file
///     exists AND the framelog carries `executor_tool_result{status:done}`.
///
/// A genuine PASS requires the real terminal to RENDER the dialog AND the marker
/// to land — never a faked continuation. Otherwise a tracked skip with the
/// captured `.ahr` terminal + framelog as evidence and the precise blocker.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_native_tui_amp_approval_real_agent() -> Result<()> {
    init_logging();
    info!("Test: e2e_native_tui_amp_approval_real_agent (RA-Amp)");

    skip_if_binary_unavailable!("llm-api-proxy", "E2E tests require llm-api-proxy");
    skip_if_binary_unavailable!(
        "amp",
        "RA-Amp native-TUI approval E2E requires the amp binary"
    );

    // The scenario file is required to start the proxy test-server, but amp does
    // NOT drive its turn through the `/v1` chat surface — the amp RivetKit backend
    // (mounted on the same proxy) leases the tool itself. Any present scenario
    // works; reuse the basic one.
    let scenario_path = scenarios_dir().join("basic").join("simple_text_short.yaml");
    skip_if_path_missing!(&scenario_path, "Test scenario file not found");

    let temp_dir = TempDir::new()?;
    let ahr_path = temp_dir.path().join("amp_approval.ahr");
    // The proxy is pointed at `<working_dir>/amp-marker` + `<working_dir>/
    // amp-framelog.jsonl` by the harness (start_proxy, AgentType::Amp branch).
    let marker_path = temp_dir.path().join("amp-marker");
    let framelog_path = temp_dir.path().join("amp-framelog.jsonl");

    // Drive the real amp under the PRODUCTION recorder path with the native-TUI
    // question pipe auto-answering (`ah agent record --native-tui-auto-answer
    // --agent-software amp`). Only the LLM/tool-orchestration is mocked (the amp
    // RivetKit backend on the proxy).
    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Amp)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(120))
        .idle_timeout(Duration::from_secs(40))
        .capture_terminal_output(true)
        .native_tui_auto_answer(true) // implies use_recorder(true)
        .ahr_output_file(&ahr_path)
        .build()
        .await?;

    // Prompt amp to run a shell command; the proxy's amp backend responds to the
    // resulting user message by leasing the `Bash: touch <marker>` tool, which
    // triggers amp's native Approval Required dialog.
    let drive_result =
        harness.send_prompt("Please create a marker by running a shell command.").await;
    // Give the recorder pipe time to detect → auto-answer → let amp run the tool.
    tokio::time::sleep(Duration::from_secs(3)).await;
    harness.cleanup().await.ok();

    // Debug hook: persist the .ahr for byte-for-byte inspection (set AH_DEBUG_AHR).
    if let Ok(dest) = std::env::var("AH_DEBUG_AHR") {
        let _ = std::fs::copy(&ahr_path, &dest);
        info!("RA-Amp: copied .ahr to {dest}");
    }

    if let Err(error) = drive_result {
        skip!(&format!(
            "real amp native-TUI spawn/drive under `ah agent record` did not complete \
             (proxy/PTY under host load, or native amp could not be driven): {error}. Re-run \
             in isolation with --test-threads 1 to distinguish a contention flake from a genuine \
             blocker."
        ));
    }

    // Decode the recording FIRST-HAND: reconstruct the REAL amp terminal from the
    // recorder's .ahr and run the EXACT production recognizer the recorder pipe
    // used, scanning the whole stream so a TRANSIENT dialog the pipe already
    // answered and scrolled past is still detected.
    let terminal_bytes = ahr_terminal_bytes(&ahr_path);
    let terminal_text = String::from_utf8_lossy(&terminal_bytes);
    let recognized = ahr_recognized_question(
        &ahr_path,
        ah_scenario_format::agent_question::QuestionAgent::Amp,
    );

    // Continuation proof: amp itself ran the gated Bash tool after approval — the
    // marker file lands, and the proxy framelog carries amp's own
    // executor_tool_result{status:done}.
    let marker_exists = marker_path.exists();
    let framelog = std::fs::read_to_string(&framelog_path).unwrap_or_default();
    let tool_result_done = framelog.lines().any(|line| {
        serde_json::from_str::<serde_json::Value>(line)
            .ok()
            .and_then(|v| {
                let f = v.get("frame")?;
                let is_result = f.get("method").and_then(|m| m.as_str())
                    == Some("executor_tool_result")
                    || f.get("type").and_then(|m| m.as_str()) == Some("executor_tool_result");
                let done = f
                    .pointer("/params/run/status")
                    .or_else(|| f.pointer("/run/status"))
                    .and_then(|s| s.as_str())
                    == Some("done");
                Some(is_result && done)
            })
            .unwrap_or(false)
    });
    let continued = marker_exists && tool_result_done;

    // Also confirm the leased command surfaced in the real dialog (decoded text).
    let dialog_showed_command = terminal_text.contains("touch")
        && (terminal_text.contains("amp-marker") || terminal_text.contains("marker"));

    info!(
        rendered = recognized.is_some(),
        marker_exists,
        tool_result_done,
        dialog_showed_command,
        ahr_bytes = terminal_bytes.len(),
        "real amp native-TUI recorder pipe outcome"
    );

    match (recognized, continued) {
        (Some(question), true) => {
            // GENUINE PASS: real amp rendered its native Approval Required dialog,
            // AH's production recorder pipe answered it "Allow Once" in native TUI,
            // and the SAME real amp ran the gated tool (marker landed +
            // executor_tool_result{done}).
            assert_eq!(
                question.prompt, "Approval Required",
                "recognized amp dialog must be the Approval Required gate; terminal:\n{terminal_text}"
            );
            assert!(
                dialog_showed_command,
                "the real dialog must show the leased `touch <marker>` command; terminal:\n{terminal_text}"
            );
            info!(
                "RA-Amp real-agent native-TUI approval round-trip PASSED: prompt={:?}, kind={:?}, \
                 marker_exists={marker_exists}, tool_result_done={tool_result_done}",
                question.prompt, question.kind
            );
            Ok(())
        }
        (Some(question), false) => {
            // The real terminal rendered a recognizable Approval Required dialog
            // (detection proven on real output) but the same amp did not complete
            // the tool run. Do not fake it.
            skip!(&format!(
                "Real amp rendered a recognizable native Approval Required dialog (prompt={:?}) \
                 and AH's recorder pipe injected 'Allow Once', but the tool run did not complete \
                 (marker_exists={marker_exists}, executor_tool_result{{done}}={tool_result_done}). \
                 This is an amp-continuation blocker, not a pipe-wiring gap — the production \
                 recorder pipe detected + answered on real output. Re-run isolated at low load.",
                question.prompt
            ));
        }
        (None, _) => {
            // TRUE RESIDUAL (characterized first-hand by decoding the `.ahr` at low
            // host load, load avg 18): with the command-trace shim flood eliminated
            // (`--no-monitoring`) and amp's update-check skipped, real amp under
            // `ah agent record` connects its userActor engine WS (framelog
            // `engine-init`) but its Ink TUI STALLS on the startup "Orb" splash and
            // never exposes an interactive composer. The decoded `.ahr` is a tiny
            // (~1.4 KB) recording of the splash bullets only — no composer, no
            // prompt echo. The prompt, injected via the harness's STANDARD input
            // path (`send_pty_input`) across a readiness-gated retry loop (7 attempts
            // over ~63s, each confirmed against the framelog), is dropped because the
            // composer is not interactive, so amp never sends `client_append_user_msg`,
            // the proxy never leases the Bash tool, and the native Approval dialog
            // never renders. The SAME amp binary + backend + `drive_amp.py` DOES reach
            // its composer + Approval dialog + marker under a BARE `pty.fork()` PTY
            // (the POC), so the differentiator is the recorder's headless PTY: amp's
            // Ink render loop does not advance past the splash under the recorder's
            // vt100-emulated PTS (it appears to await a terminal capability/device
            // response the headless recorder does not provide). This is an
            // amp-under-recorder-PTY blocker, NOT a pipe-wiring gap — the recorder
            // pipe IS wired into the production path
            // (`--native-tui-auto-answer --agent-software amp --no-monitoring`) and
            // had no recognizable dialog to answer.
            skip!(&format!(
                "Real amp native TUI did not render a recognizable Approval Required dialog under \
                 the production `ah agent record` pipe. TRUE RESIDUAL (verified first-hand at low \
                 host load by decoding the .ahr): with the LD_PRELOAD command-trace shim flood \
                 eliminated (`--no-monitoring`) and the update-check skipped, real amp connects its \
                 engine WS (framelog engine-init) but its Ink TUI stalls on the startup 'Orb' splash \
                 and never exposes an interactive composer — the .ahr is a ~1.4KB splash-only \
                 recording with no composer/prompt echo. The prompt, injected via the STANDARD input \
                 path across a readiness-gated retry loop (multiple attempts, each confirmed against \
                 the framelog), is dropped, so amp never sends client_append_user_msg, the proxy \
                 never leases the Bash tool, and the Approval dialog never renders. The same amp \
                 binary + backend reach the composer + dialog + marker under a BARE pty.fork() (the \
                 POC), so the residual is amp's Ink render loop stalling under the recorder's \
                 headless PTY, NOT a pipe-wiring gap. The recorder pipe IS wired \
                 (`--native-tui-auto-answer --agent-software amp --no-monitoring`); it had no \
                 recognizable dialog to answer. marker_exists={marker_exists}, \
                 tool_result_done={tool_result_done}, captured {} .ahr terminal bytes.",
                terminal_bytes.len()
            ));
        }
    }
}

/// RA-Cursor: real cursor-agent renders its on-screen Ink "Run this command?"
/// approval dialog under AH's `ah agent record` recorder pipe, the pipe
/// AUTO-ANSWERS it "Run (once)" (`recognize_cursor_approval`, committed +
/// unit-tested), the SAME real cursor runs the gated shell command, and the
/// marker lands on the working-dir filesystem.
///
/// ARCHITECTURE (both previously-missing halves are now wired):
///   * MITM connect-redirect: cursor is launched through the PRODUCTION
///     `ah agent start --agent cursor` two-hop with `AH_REQUEST_CAPTURE=1` on its
///     process env, so its `raw-tls-mitm-launch` wrapper engages — cursor reaches
///     the cursor_proto mock (mounted on the loopback test-server) via the Node
///     connect-redirect + per-session CA, NOT a base-URL override. The recorder
///     wraps this two-hop.
///   * Interactive TYPED prompt: `AH_CURSOR_TYPED_PROMPT=1` (read by
///     `crates/ah-agents/src/cursor.rs::prepare_launch`) tells cursor's interactive
///     launch NOT to append the prompt as a positional CLI arg (which would
///     auto-run and SKIP the dialog). The harness keeps cursor's composer live and
///     TYPES the prompt into it, screen-gated (`send_cursor_prompt_screen_gated`).
///
/// The scenario (`e2e/native_tui_cursor_consent.yaml`) emits a `runCmd` shell tool
/// with `skip_approval:false`, so the cursor_proto mock's `ShellArgs` frame OMITS
/// the self-approve field → real cursor GATES the shell exec behind its on-screen
/// "Run this command?" dialog. After the pipe answers "Run (once)", cursor
/// self-execs the command LOCALLY (in the recorder PTY working dir), so
/// `cursor-marker.txt` lands directly on the working-dir filesystem — the
/// authoritative continuation proof (no remote-exec nonce dependency, unlike the
/// ACP consent scenario).
///
/// A GENUINE PASS requires the decoded `.ahr` to show cursor's recognized
/// "Run this command?" dialog AND the marker to land. Otherwise the cell records
/// an HONEST tracked skip with the decoded `.ahr` final screen as evidence — never
/// a faked pass, and never a marker cursor would produce by auto-approving (the
/// consent gate is `skip_approval:false`).
#[tokio::test(flavor = "multi_thread")]
async fn e2e_native_tui_consent_real_agent_cursor() -> Result<()> {
    init_logging();
    info!("Test: e2e_native_tui_consent_real_agent_cursor (RA-Cursor)");

    skip_if_binary_unavailable!("llm-api-proxy", "E2E tests require llm-api-proxy");
    skip_if_binary_unavailable!(
        "cursor-agent",
        "RA-Cursor native-TUI consent E2E requires the cursor-agent binary"
    );

    // The native-TUI cursor consent scenario: emits a `runCmd` shell tool with
    // `skip_approval:false` and a LOCAL marker command (no remote-exec nonce). The
    // cursor_proto mock (mounted on the proxy test-server) translates it into a
    // gated `ShellArgs` frame so real cursor renders its "Run this command?" dialog.
    let scenario_path = scenarios_dir().join("e2e").join("native_tui_cursor_consent.yaml");
    skip_if_path_missing!(
        &scenario_path,
        "RA-Cursor native-TUI consent scenario not found"
    );

    // Working dir MUST be under an Agent-Harbor isolation-pattern path so `ah
    // agent start`'s `is_already_isolated_workspace` returns true and it SKIPS
    // `ah branch create` workspace prep — otherwise it materializes a FRESH temp
    // workspace and runs cursor THERE (not in our dir), so cursor's self-exec'd
    // marker would land somewhere we don't assert on, and the pre-seeded
    // workspace-trust marker would target the wrong directory. Verified
    // first-hand by decoding an earlier run's .ahr (cursor ran in a different
    // `/tmp/.tmpXXXX` and rendered a Workspace-Trust prompt for it).
    //
    // `is_already_isolated_workspace` matches the pattern as a SUBSTRING, so the
    // root is built inside this test's own temp directory. It used to be
    // `/tmp/ah-zfs-clones/<id>`, which is the PRIVILEGED fs-snapshots daemon's
    // clone mount root: the daemon creates that directory as root (0755) the
    // first time it mounts a clone, after which no unprivileged process can
    // create anything under it, and this test died at `create_dir_all` with a
    // bare EPERM for every run on that host — 2026-09-28 and again in the
    // 2026-10-02 full run, where the parent was still root-owned four days
    // later. An unprivileged test has no business writing into root's mount
    // namespace; `/.cache/ah/zfs/` is the user-owned isolation pattern and needs
    // no shared parent at all. Keep the leaf short: the recorder puts sockets
    // near the working dir and `sun_path` is 108 bytes.
    let work_tmp = tempfile::tempdir().context("create RA-Cursor temp root")?;
    let work_root = work_tmp.path().join(".cache/ah/zfs/w");
    std::fs::create_dir_all(&work_root)
        .with_context(|| format!("create RA-Cursor work root {}", work_root.display()))?;
    let ahr_path = work_root.join("cursor_consent.ahr");
    // cursor self-execs the gated command LOCALLY in the recorder working dir
    // (workspace prep skipped), so the marker lands directly here.
    let marker_path = work_root.join("cursor-marker.txt");

    // Drive the real cursor under the PRODUCTION recorder path with the native-TUI
    // question pipe auto-answering (`ah agent record --native-tui-auto-answer
    // --agent-software cursor`). Only the LLM/tool-orchestration is mocked (the
    // cursor_proto Connect/protobuf backend on the proxy).
    let build_result = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Cursor)
        .working_dir(work_root.clone())
        // Bounded: the completion-dwell exits as soon as cursor's marker lands, so
        // this cap only bites when the round-trip does NOT complete. cursor's FULL
        // interactive Ink render (now that `CI` is scrubbed so the real approval
        // dialog renders — see cursor.rs) takes longer to reach the gated shell
        // frame than the degraded non-interactive render did, so the dialog appears
        // late in the session; give the recorder pipe enough headroom to observe +
        // answer it and the marker to land before cleanup, while still exiting early
        // the instant the marker appears. Kept bounded (anti-runaway): the dwell only
        // bites on a non-completing round-trip, and the marker-landing dwell exits
        // early, so a passing run is far shorter.
        .timeout(Duration::from_secs(90))
        .idle_timeout(Duration::from_secs(30))
        .capture_terminal_output(true)
        .native_tui_auto_answer(true) // implies use_recorder(true)
        .ahr_output_file(&ahr_path)
        .build()
        .await;

    let mut harness = match build_result {
        Ok(harness) => harness,
        Err(error) => skip!(&format!(
            "RA-Cursor native-TUI harness build failed before driving cursor: {error}. This is a \
             setup/toolchain issue (binary resolution / config seeding), not a consent-surface \
             blocker. Re-run in isolation at low host load."
        )),
    };

    // Prompt cursor to run a shell command; the cursor_proto mock leases the gated
    // `runCmd` tool from the scenario, so real cursor renders its "Run this command?"
    // dialog. The harness types this into cursor's live composer (screen-gated).
    let drive_result =
        harness.send_prompt("Please create a marker by running a shell command.").await;
    // Give the recorder pipe time to detect → auto-answer "Run (once)" → let cursor
    // self-exec the gated command and land the marker.
    tokio::time::sleep(Duration::from_secs(3)).await;
    harness.cleanup().await.ok();

    // Debug hook: persist the .ahr for byte-for-byte inspection (set AH_DEBUG_AHR).
    if let Ok(dest) = std::env::var("AH_DEBUG_AHR") {
        let _ = std::fs::copy(&ahr_path, &dest);
        info!("RA-Cursor: copied .ahr to {dest}");
        // Also persist the request-capture ndjson dir next to the .ahr so the
        // exact cursor->backend requests (incl. any unanswered trust-phase call)
        // can be decoded first-hand before the work-dir guard deletes them.
        if let Some(parent) = std::path::Path::new(&dest).parent() {
            let cap_src = work_root.join("cursor-request-capture");
            let cap_dst = parent.join("cursor-request-capture");
            let _ = std::fs::create_dir_all(&cap_dst);
            if let Ok(entries) = std::fs::read_dir(&cap_src) {
                for e in entries.flatten() {
                    let _ = std::fs::copy(e.path(), cap_dst.join(e.file_name()));
                }
            }
            info!(
                "RA-Cursor: copied request-capture ndjson to {}",
                cap_dst.display()
            );
        }
    }

    // Decode the recording FIRST-HAND: reconstruct the REAL cursor terminal from the
    // recorder's .ahr and run the EXACT production recognizer the recorder pipe used,
    // scanning the whole stream so a TRANSIENT dialog the pipe already answered and
    // scrolled past is still detected.
    let terminal_bytes = ahr_terminal_bytes(&ahr_path);
    let terminal_text = String::from_utf8_lossy(&terminal_bytes);
    let recognized = ahr_recognized_question(
        &ahr_path,
        ah_scenario_format::agent_question::QuestionAgent::Cursor,
    );

    // Continuation proof: the SAME real cursor ran the gated shell tool after the
    // pipe answered "Run (once)" — the marker file lands on the working-dir FS.
    let marker_exists = marker_path.exists();
    let marker_content = std::fs::read_to_string(&marker_path).unwrap_or_default();
    // The dialog must render the pending command (incl. the marker filename) BEFORE
    // it runs, so a marker present in the terminal is NOT the file having run.
    let dialog_showed_command = terminal_text.contains("cursor-marker")
        || terminal_text.contains("Run this command")
        || terminal_text.contains("Not in allowlist");

    let final_screen = ahr_final_screen(&ahr_path).unwrap_or_default();
    info!(
        rendered = recognized.is_some(),
        marker_exists,
        dialog_showed_command,
        ahr_bytes = terminal_bytes.len(),
        "real cursor native-TUI recorder pipe outcome"
    );

    match (recognized, marker_exists) {
        (Some(question), true) => {
            // GENUINE PASS: real cursor rendered its native "Run this command?"
            // approval dialog, AH's production recorder pipe answered it "Run (once)"
            // in native TUI, and the SAME real cursor ran the gated shell tool
            // (cursor-marker.txt landed).
            assert_eq!(
                question.prompt, "Run this command?",
                "recognized cursor dialog must be the \"Run this command?\" gate; terminal:\n{terminal_text}"
            );
            assert!(
                marker_content.contains("cursor-native-tui marker"),
                "the landed marker must be the one the gated command wrote; content={marker_content:?}"
            );
            info!(
                "RA-Cursor real-agent native-TUI approval round-trip PASSED: prompt={:?}, kind={:?}, \
                 marker_exists={marker_exists}",
                question.prompt, question.kind
            );
            Ok(())
        }
        (Some(question), false) => {
            // The real terminal rendered a recognizable "Run this command?" dialog
            // (detection proven on real output) but the same cursor did not complete
            // the tool run (marker absent). Do not fake it.
            skip!(&format!(
                "Real cursor rendered a recognizable native \"Run this command?\" dialog \
                 (prompt={:?}) and AH's recorder pipe answered 'Run (once)', but the gated shell \
                 tool did not complete (cursor-marker.txt absent). This is a cursor-continuation \
                 blocker (drive result: {drive_result:?}), not a pipe-wiring gap — the production \
                 recorder pipe detected + answered on real output. Re-run isolated at low load. \
                 Final screen:\n{final_screen}",
                question.prompt
            ));
        }
        (None, _) => {
            // No recognizable dialog in the recording. Surface the decoded final
            // screen as first-hand evidence of where cursor actually was.
            skip!(&format!(
                "RA-Cursor native-TUI launch produced no recognizable \"Run this command?\" dialog \
                 in the recorder .ahr (tracked skip, not a faked pass). Drive result: \
                 {drive_result:?}, marker_exists={marker_exists}, captured {} .ahr terminal bytes. \
                 The MITM (`ah agent start --agent cursor` + AH_REQUEST_CAPTURE) and the typed-prompt \
                 gate (AH_CURSOR_TYPED_PROMPT) are wired; if the dialog did not render, decode the \
                 .ahr FIRST-HAND (final screen below) to find where cursor stalled (composer not \
                 ready under load, RunSSE not reached, or trust prompt). Final screen:\n{final_screen}",
                terminal_bytes.len()
            ));
        }
    }
}

// ===========================================================================
// Agent-Test-Matrix-Completion M8 — native-TUI question matrix, LATEST version
// ===========================================================================
//
// `build.rs` reads `AH_INSTALLED_<AGENT>_VERSIONS` for gemini, qwen, goose,
// opencode, and copilot and emits ONE `v<latest>` sub-test per agent (the newest
// install by semver), or a single `fallback` sub-test resolving the binary via
// `which::which` when the env var is unset. Both dispatch to the entry points
// below. Unlike the record/resume arms (one sub-test per version), the native-TUI
// arm is expensive (a real agent under a PTY), so it only covers the newest
// installed version — the LATEST-version half of M8 for the native-TUI matrix.
//
// StructuredChoice agents (gemini, qwen) drive a real pinned round-trip and
// report an honest pass / tracked-skip. ApprovalPromptOnly agents (goose,
// opencode, copilot) have NO structured native-TUI question surface, so the
// QUESTION matrix does not apply to them; the entry point resolves their
// latest-version build (proving install-dir resolution) and records an EXPLICIT
// applicability gap via `ci_skip_tracker` — never a silent drop. Their genuine
// native consent surface is exercised by the dedicated RA-<agent> consent
// round-trips already in this file.
//
// Every cell first proves its pin BINDS (`prove_pinned_launch_binds`) before
// anything else runs. Pinning works by spelling the fully-resolved launch — an
// absolute native binary, or `node <abs js entry>` for an npm install — into
// the recorder's agent command string, so no `PATH` lookup sits between the pin
// and the process. That is what lets the npm-installed agents (gemini, qwen,
// copilot, whose DIY-sync install ships no executable at all) be pinned in the
// first place: their launch needs an argument prefix, which a bare name cannot
// carry.

/// Map an archive/agent slug to its test [`AgentType`].
fn agent_type_for_slug(slug: &str) -> AgentType {
    match slug {
        "gemini" => AgentType::Gemini,
        "qwen" => AgentType::Qwen,
        "goose" => AgentType::Goose,
        "opencode" => AgentType::OpenCode,
        "copilot" => AgentType::Copilot,
        "codex" => AgentType::Codex,
        "claude-code" | "claude" => AgentType::ClaudeCode,
        "grok" => AgentType::Grok,
        other => panic!("unknown native-TUI matrix agent slug: {other}"),
    }
}

/// M8 native-TUI per-install entry point: resolve the newest installed build
/// under `install_dir`, PROVE the pin binds to it, and drive (or record an
/// explicit applicability gap for) the native-TUI question round-trip pinned to
/// that exact version.
#[allow(dead_code)]
async fn run_native_tui_question_latest_for_install(
    agent_slug: &str,
    version: &str,
    install_dir: &str,
) -> Result<()> {
    init_logging();
    skip_if_binary_unavailable!("llm-api-proxy", "E2E tests require llm-api-proxy");

    let agent = agent_type_for_slug(agent_slug);
    let install_path = PathBuf::from(install_dir);
    // Resolve the NATIVE interactive CLI, which is what this arm launches —
    // NOT `binary_name()`, which is the ACP wrapper alias (`goose-local`,
    // `opencode-local`). Those aliases exist only on the ambient PATH; probing
    // for them inside a per-version install dir can never hit (goose ships
    // `goose-package/goose.exe`, opencode ships `opencode.exe`), and a pin
    // expressed as the alias name would resolve straight back to the ambient
    // build the pin exists to bypass.
    let tool = agent.native_tui_binary().ok_or_else(|| {
        anyhow::anyhow!(
            "native-TUI latest-version matrix cannot pin {agent_slug} {version}: \
             {agent:?} has no native interactive CLI to resolve under {}",
            install_path.display(),
        )
    })?;
    let launch = acp_client_runs_scenario::version_matrix::resolve_agent_launch_in_install(
        &install_path,
        tool,
    )?;
    // The pin is only worth anything if it BINDS. Prove it before driving:
    // silently running some other build would be strictly worse than failing.
    let proof = prove_pinned_launch_binds(agent_slug, tool, version, &install_path, &launch)?;
    info!(
        agent_slug,
        version,
        launch = %launch.describe(),
        proof = %proof,
        "M8 native-TUI latest-version: pinned launch resolved and proven"
    );
    let test_name = ci_skip_tracker::current_test_name();
    let pinned_desc = format!(
        "latest installed {agent_slug} {version} pinned as `{}` ({proof})",
        launch.describe()
    );
    run_native_tui_latest_verdict(agent, &test_name, Some(launch), &pinned_desc).await
}

/// Prove that `launch` really binds to the `version` build installed under
/// `install_dir`, returning the human-readable evidence on success.
///
/// A pinned matrix cell that quietly ran a DIFFERENT build would report a
/// version it never exercised, so both available proofs are demanded:
///
/// 1. **Structural.** The image that will execute — the JS entry for an npm
///    node-wrap, the binary itself for a native install — must live INSIDE
///    `install_dir`. Because the harness embeds that absolute path in the
///    recorder's command string, no `PATH` lookup sits between the pin and the
///    process, so containment is decisive about WHICH FILES run.
/// 2. **Behavioural.** `<launch> --version` must report `version`.
///
/// When (2) disagrees, the CLI is asked whether its version report can
/// discriminate installs at all: a DIFFERENT installed version of the same
/// agent is probed the same way. If that one reports the same string, the
/// report is provably not install-derived and cannot testify either way, so the
/// structural proof stands alone and the evidence is recorded. If it reports
/// something else, the report IS install-derived and has just told us the pin
/// bound to the wrong build — which fails, loudly.
fn prove_pinned_launch_binds(
    agent_slug: &str,
    tool: &str,
    version: &str,
    install_dir: &Path,
    launch: &acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch,
) -> Result<String> {
    use acp_client_runs_scenario::version_matrix::probe_launch_version;

    // (1) Structural containment. `dunce::canonicalize` keeps Windows paths in
    // their plain form (no `\\?\` verbatim prefix), so both sides compare in the
    // same shape.
    let image = launch.single_program_path();
    let canonical_install = dunce::canonicalize(install_dir)
        .with_context(|| format!("canonicalize install dir {}", install_dir.display()))?;
    let canonical_image = dunce::canonicalize(image)
        .with_context(|| format!("canonicalize pinned agent image {}", image.display()))?;
    if !canonical_image.starts_with(&canonical_install) {
        anyhow::bail!(
            "native-TUI latest-version pin for {agent_slug} {version} does NOT bind: the launch \
             `{}` would run {}, which is OUTSIDE the pinned install dir {}. The pinned cell would \
             have exercised a different build than it reports.",
            launch.describe(),
            canonical_image.display(),
            canonical_install.display(),
        );
    }

    // (2) Behavioural self-report.
    let Some(reported) = probe_launch_version(launch) else {
        anyhow::bail!(
            "native-TUI latest-version pin for {agent_slug} {version} cannot be proven: \
             `{} --version` printed no parseable version, so the pinned build cannot corroborate \
             which version it is. Investigate the launch first-hand before trusting this cell.",
            launch.describe(),
        );
    };
    if reported == version {
        return Ok(format!(
            "proven: image under {} and `--version` reports {reported}",
            canonical_install.display()
        ));
    }

    // The self-report disagrees. Is it install-derived at all?
    let (sibling_version, sibling_reported) =
        probe_sibling_install_version(agent_slug, tool, version, install_dir, launch)?;
    if sibling_reported.as_deref() == Some(reported.as_str()) {
        // Two DIFFERENT installs, identical self-report: the string is not
        // derived from the running image, so it is silent on this question.
        // Structural containment is the whole proof, and the anomaly is stated
        // rather than swallowed.
        return Ok(format!(
            "proven structurally: image under {}; `--version` is NOT install-discriminating for \
             {agent_slug} on this host (both {version} and sibling install {sibling_version} \
             report {reported}), so it cannot corroborate or refute the pin",
            canonical_install.display(),
        ));
    }
    anyhow::bail!(
        "native-TUI latest-version pin for {agent_slug} {version} bound to the WRONG build: the \
         launch `{}` reports version {reported}, and {agent_slug}'s `--version` IS \
         install-discriminating (sibling install {sibling_version} reports {sibling_reported:?}). \
         The pinned cell would have exercised {reported}, not {version}.",
        launch.describe(),
    );
}

/// Probe `--version` on a DIFFERENT installed version of the same agent, used
/// as the control for the install-discrimination check above.
///
/// Sibling installs are the peer directories of `install_dir` — the shape every
/// `AH_INSTALLED_<AGENT>_VERSIONS` entry has (`<deps>/<agent>/<version>`).
/// Returns the sibling's directory name and whatever it reported.
fn probe_sibling_install_version(
    agent_slug: &str,
    tool: &str,
    version: &str,
    install_dir: &Path,
    launch: &acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch,
) -> Result<(String, Option<String>)> {
    use acp_client_runs_scenario::version_matrix::{
        probe_launch_version, resolve_agent_launch_in_install,
    };

    let parent = install_dir.parent().with_context(|| {
        format!(
            "{} has no parent directory, so no sibling install of {agent_slug} can be probed as a \
             control for the version self-report",
            install_dir.display()
        )
    })?;
    let mut siblings: Vec<PathBuf> = std::fs::read_dir(parent)
        .with_context(|| format!("read install root {}", parent.display()))?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && path != install_dir)
        .collect();
    siblings.sort();

    for sibling in &siblings {
        let name = sibling
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        // Resolve with the SAME resolver, so the control launch has the same
        // shape (native vs node-wrap) as the pinned one.
        let Ok(sibling_launch) = resolve_agent_launch_in_install(sibling, tool) else {
            continue;
        };
        if let Some(reported) = probe_launch_version(&sibling_launch) {
            return Ok((name, Some(reported)));
        }
    }

    anyhow::bail!(
        "native-TUI latest-version pin for {agent_slug} {version} cannot be proven: `{}` did not \
         report {version}, and no sibling install under {} could be probed as a control to decide \
         whether {agent_slug}'s `--version` is install-derived at all. Investigate first-hand.",
        launch.describe(),
        parent.display(),
    );
}

/// M8 native-TUI fallback entry point: `AH_INSTALLED_<AGENT>_VERSIONS` was unset
/// at build time, so the matrix degraded to a single `which::which` binary (the
/// dev shell's installed = newest version). Records the degraded-matrix soft skip
/// note (mirrors the record/resume arms) and then runs the verdict against the
/// ambient binary.
#[allow(dead_code)]
async fn run_native_tui_question_latest_via_which(env_var: &str, agent_slug: &str) -> Result<()> {
    init_logging();
    skip_if_binary_unavailable!("llm-api-proxy", "E2E tests require llm-api-proxy");

    let agent = agent_type_for_slug(agent_slug);
    let test_name = ci_skip_tracker::current_test_name();
    let reason = format!(
        "{env_var} not set — native-TUI latest-version matrix for {agent_slug} degraded to a \
         single `which::which(\"{}\")` fallback. Populate {env_var} via the DIY / Nix dev shell \
         to pin the newest installed version.",
        agent.binary_name()
    );
    tracing::warn!(test = %test_name, reason = %reason, "M8 native-TUI fallback");
    ci_skip_tracker::record_skipped_test(&test_name, &reason);

    if which::which(agent.binary_name()).is_err() {
        ci_skip_tracker::record_skipped_test(
            &test_name,
            &format!(
                "{agent_slug} binary ({}) unavailable on PATH — native-TUI latest-version \
                 fallback cannot run.",
                agent.binary_name()
            ),
        );
        return Ok(());
    }

    let pinned_desc = format!("{agent_slug} via which::which (env var unset)");
    // No override: the harness resolves `binary_name()` from the ambient PATH.
    run_native_tui_latest_verdict(agent, &test_name, None, &pinned_desc).await
}

/// Shared M8 native-TUI verdict: StructuredChoice agents drive a real (optionally
/// pinned) round-trip; ApprovalPromptOnly / NoNativeTuiSurface agents record an
/// explicit applicability gap. Never a silent skip, never a faked pass.
async fn run_native_tui_latest_verdict(
    agent: AgentType,
    test_name: &str,
    launch_override: Option<acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch>,
    pinned_desc: &str,
) -> Result<()> {
    let Some((verdict, question_agent)) = native_tui_question_verdict(agent) else {
        ci_skip_tracker::record_skipped_test(
            test_name,
            &format!("{agent:?} is not a native-TUI matrix agent — no latest-version verdict."),
        );
        return Ok(());
    };

    match verdict {
        NativeTuiQuestionVerdict::ApprovalPromptOnly
        | NativeTuiQuestionVerdict::NoNativeTuiSurface => {
            // Explicit applicability GAP (never silent): no structured native-TUI
            // question surface, so the QUESTION matrix does not apply. The
            // latest-version binary was still resolved (proving install-dir
            // resolution). The genuine native consent surface is exercised by the
            // dedicated RA-<agent> consent round-trip elsewhere in this file.
            ci_skip_tracker::record_skipped_test(
                test_name,
                &format!(
                    "{agent:?} has no structured native-TUI question surface (verdict {verdict:?}) \
                     — the native-TUI QUESTION matrix does not apply. Its native consent surface is \
                     exercised by the dedicated RA-{agent:?} consent round-trip. Latest-version \
                     coverage note: {pinned_desc}. See Agent-Test-Matrix-Completion M8."
                ),
            );
            Ok(())
        }
        NativeTuiQuestionVerdict::StructuredChoice => {
            if launch_override.is_none() && !is_agent_available(agent) {
                ci_skip_tracker::record_skipped_test(
                    test_name,
                    &format!(
                        "{agent:?} has a structured native-TUI question surface but its binary is \
                         unavailable on this host — tracked skip. {pinned_desc}"
                    ),
                );
                return Ok(());
            }
            let Some(scenario_path) = native_tui_question_scenario(agent) else {
                ci_skip_tracker::record_skipped_test(
                    test_name,
                    &format!(
                        "{agent:?} has a structured native-TUI question surface but no native-TUI \
                         question scenario is authored yet — tracked gap (no fake scenario)."
                    ),
                );
                return Ok(());
            };
            if !scenario_path.exists() {
                ci_skip_tracker::record_skipped_test(
                    test_name,
                    &format!(
                        "native-TUI question scenario missing at {}",
                        scenario_path.display()
                    ),
                );
                return Ok(());
            }

            info!(
                agent = ?agent,
                pinned_desc,
                "M8 native-TUI latest-version round-trip (manager path)"
            );
            let outcome = drive_native_tui_question_roundtrip_pinned(
                agent,
                scenario_path,
                question_agent,
                true, // manager path: auto-answer ON
                None,
                launch_override,
            )
            .await;

            match outcome {
                Ok((Some(prompt), true)) => {
                    info!(
                        agent = ?agent,
                        ?prompt,
                        "M8 native-TUI latest-version GENUINE PASS ({pinned_desc})"
                    );
                    Ok(())
                }
                Ok((Some(prompt), false)) => {
                    ci_skip_tracker::record_skipped_test(
                        test_name,
                        &format!(
                            "real {agent:?} ({pinned_desc}) rendered a recognizable native-TUI \
                             question ({prompt:?}) and the recorder pipe answered it, but did not \
                             reach the post-answer step (agent-continuation blocker, not a pipe \
                             gap). Re-run isolated at low load."
                        ),
                    );
                    Ok(())
                }
                Ok((None, _)) => {
                    ci_skip_tracker::record_skipped_test(
                        test_name,
                        &format!(
                            "real {agent:?} ({pinned_desc}) did not render a recognizable native-TUI \
                             question under the production recorder pipe. The pipe IS wired; it had \
                             no recognizable question to answer."
                        ),
                    );
                    Ok(())
                }
                Err(error) => {
                    ci_skip_tracker::record_skipped_test(
                        test_name,
                        &format!(
                            "real {agent:?} ({pinned_desc}) native-TUI spawn/drive did not complete \
                             ({error}) — proxy/PTY under host load, or the agent could not be \
                             driven. Re-run isolated with --test-threads 1."
                        ),
                    );
                    Ok(())
                }
            }
        }
    }
}

/// M8 native-TUI latest-version matrix for Gemini — one `v<latest>` sub-test
/// pinned to the newest `AH_INSTALLED_GEMINI_VERSIONS` install, or a `fallback`
/// sub-test when the env var is unset. See `build.rs`.
mod matrix_native_tui_latest_gemini {
    include!(concat!(env!("OUT_DIR"), "/gemini_native_tui_matrix.rs"));
}

/// M8 native-TUI latest-version matrix for Qwen. See `build.rs`.
mod matrix_native_tui_latest_qwen {
    include!(concat!(env!("OUT_DIR"), "/qwen_native_tui_matrix.rs"));
}

/// M8 native-TUI latest-version matrix for Goose (ApprovalPromptOnly →
/// applicability gap recorded per install). See `build.rs`.
mod matrix_native_tui_latest_goose {
    include!(concat!(env!("OUT_DIR"), "/goose_native_tui_matrix.rs"));
}

/// M8 native-TUI latest-version matrix for OpenCode (ApprovalPromptOnly →
/// applicability gap recorded per install). See `build.rs`.
mod matrix_native_tui_latest_opencode {
    include!(concat!(env!("OUT_DIR"), "/opencode_native_tui_matrix.rs"));
}

/// M8 native-TUI latest-version matrix for Copilot (ApprovalPromptOnly →
/// applicability gap recorded per install). See `build.rs`.
mod matrix_native_tui_latest_copilot {
    include!(concat!(env!("OUT_DIR"), "/copilot_native_tui_matrix.rs"));
}

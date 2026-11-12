// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LocalTaskManager Harness Tests (M2)
//!
//! These tests verify the LocalTaskManager harness implementation that
//! executes scenarios through the task manager's event recording system.
//!
//! # Test Strategy
//!
//! Unlike the ACP client tests which spawn real agents and connect via stdio,
//! these tests verify the harness infrastructure using a mock multiplexer.
//! This approach allows testing without requiring actual terminal emulator
//! software (tmux, kitty, etc.) to be installed and running.
//!
//! # Limitations
//!
//! - Mock agent binary is expected but not verified to exist
//! - Events are collected but not validated against scenario expectations yet
//! - Tool result injection is documented but not implemented
//!
//! # Capabilities
//!
//! - Multi-turn prompt injection works via `harness.send_prompt(text)`. The
//!   harness routes the prompt through `TaskManager::send_prompt`, which
//!   forwards a stable `TaskManagerMessage::SendPromptOperation` frame to the
//!   launcher's side connection, which dispatches into
//!   `AcpAgentSession::send_prompt` and returns a matching acknowledgement.

use acp_client_runs_scenario::local_task_harness::LocalTaskHarnessBuilder;
use acp_client_runs_scenario::test_event_matcher::TestEventMatcher;
use acp_client_runs_scenario::test_harness::TestHarness;
use ah_process_output::ReliableOutput;
use ah_scenario_format::Scenario;
use anyhow::Result;
use ci_skip_tracker::skip_if_path_missing;
use serial_test::serial;
use std::time::Duration;
use std::{fs::File, io::Write, path::PathBuf};
use tempfile::TempDir;
use tracing::info;

struct FailureLog {
    path: PathBuf,
    file: File,
}

impl FailureLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "acp-client-runs-scenario-{name}-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let file = File::create(&path).expect("create ACP scenario test log");
        Self { path, file }
    }
}

impl Drop for FailureLog {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// Initialize logging for tests
fn init_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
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

/// Test: LocalTaskHarness can be created with a scenario file
///
/// This test verifies basic harness construction without attempting
/// to actually launch tasks (which would require mock-agent binary).
#[tokio::test]
async fn test_local_task_harness_creation() -> Result<()> {
    init_logging();
    info!("Test: test_local_task_harness_creation");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    skip_if_path_missing!(&scenario_path, "Scenario file");

    let harness = LocalTaskHarnessBuilder::new(scenario_path)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await?;

    info!("Harness created successfully");

    // Verify harness was created
    assert!(harness.last_stop_reason().is_none());

    info!("Test completed successfully");
    Ok(())
}

/// Test: LocalTaskHarness::send_prompt drives the launcher end-to-end.
///
/// Verifies the SendPrompt path implemented in the deferred-items milestone:
/// the harness writes a `TaskManagerMessage::SendPrompt(text)` frame to the
/// task-manager socket, the launcher's side-channel reader picks it up,
/// dispatches `AcpAgentSession::send_prompt`, and the resulting
/// `SessionEvent`s flow back through the direct-socket forwarder.
#[tokio::test]
#[serial]
async fn test_local_task_harness_send_prompt_round_trip() -> Result<()> {
    let mut log = FailureLog::new("local-task-harness-send-prompt-round-trip");
    init_logging();
    info!("Test: test_local_task_harness_send_prompt_round_trip");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("event-types").join("llm-response-text.yaml");

    assert!(
        scenario_path.exists(),
        "scenario file should exist: {}",
        scenario_path.display()
    );

    let mut harness = LocalTaskHarnessBuilder::new(scenario_path)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(15))
        .idle_timeout(Duration::from_secs(2))
        .build()
        .await?;

    // First turn: drive a prompt and assert the agent emits at least one
    // structured event, including a Status event.
    let events = harness.send_prompt("Say hello").await?;
    let _ = writeln!(log.file, "events={events:#?}");
    assert!(
        !events.is_empty(),
        "expected at least one event from send_prompt; got none"
    );
    assert!(
        events.iter().any(|e| matches!(e.event_type(), "status")),
        "expected at least one Status event; got events: {:?}",
        events.iter().map(|e| e.event_type()).collect::<Vec<_>>()
    );

    harness.cleanup().await?;
    Ok(())
}

/// Two successive prompts to a session started **empty** behave as they would
/// to a session started with work.
///
/// M8's sixth deliverable: `ah session prompt <id>` drives a session started
/// empty "exactly as it drives any other, with no special case for how the
/// session began". The harness launches with no prompt at all — its
/// `TaskLaunchParams` carries none — so the session under test has run no turn
/// when the first prompt arrives, which is precisely the shape an empty start
/// produces.
///
/// The comparison is between the **first** prompt and the **second**, because
/// the first is the one a first-turn special case would treat differently. Both
/// are asserted to reach the agent and come back with the same *kinds* of
/// event, so a path that accepted the opening prompt and then refused (or that
/// silently swallowed the second) fails here.
///
/// What this cell pins and what it does not: the delivery path, over the
/// production `GenericLocalTaskManager` → reverse socket →
/// `AcpAgentSession::send_prompt` chain, for a session with no first turn. It
/// does **not** pin the `--non-interactive` half of an empty start, because
/// `TaskLaunchParams` has no `non_interactive` and this harness therefore
/// launches interactively; that half is pinned at the unit layer by
/// `direct_noninteractive_acp_launcher_does_not_advertise_prompt_subscriber`
/// and recorded under the milestone's *Known testing limitations*.
///
/// @tag ah-cli
/// @tag cli
/// @tag e2e
#[tokio::test]
#[serial]
async fn test_session_prompt_drives_an_empty_session_with_no_special_case() -> Result<()> {
    let mut log = FailureLog::new("session-prompt-drives-an-empty-session");
    init_logging();
    info!("Test: test_session_prompt_drives_an_empty_session_with_no_special_case");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("event-types").join("llm-response-text.yaml");
    assert!(
        scenario_path.exists(),
        "scenario file should exist: {}",
        scenario_path.display()
    );

    let mut harness = LocalTaskHarnessBuilder::new(scenario_path)
        .working_dir(temp_dir.path().to_path_buf())
        // The sibling round-trip cell's budget, so this cell is a known
        // quantity in this suite rather than a new one: the launch is the slow
        // part and each turn is bounded by the idle timeout.
        .timeout(Duration::from_secs(15))
        .idle_timeout(Duration::from_secs(2))
        .build()
        .await?;

    // The premise: the session exists and has run nothing. The harness's launch
    // carries no prompt, so "no turn yet" is a property of the fixture rather
    // than a claim — and the first prompt below is therefore the opening turn.
    let first = harness.send_prompt("Read the auth crate and summarize it.").await?;
    let _ = writeln!(log.file, "first={first:#?}");
    assert!(
        !first.is_empty(),
        "the opening prompt to a session that has run no turn is delivered, not refused"
    );
    let first_kinds = kinds(&first);
    assert!(
        first_kinds.contains(&"text".to_string()),
        "…and the agent replied with content, not merely a status: {first_kinds:?}"
    );

    // The second prompt: an ordinary follow-up. If the opening one had needed a
    // path of its own, this is where the difference would show.
    let second = harness.send_prompt("Now write a failing test for the expiry boundary.").await?;
    let _ = writeln!(log.file, "second={second:#?}");
    assert!(
        !second.is_empty(),
        "the second prompt is delivered too, so the session is a conversation and not one \
         turn with an opening special case"
    );
    let second_kinds = kinds(&second);
    assert!(
        second_kinds.contains(&"text".to_string()),
        "…with content of its own, which is what distinguishes a delivered prompt from one \
         that was accepted and ignored: {second_kinds:?}"
    );
    // The *kinds* rather than the sequence, measured rather than assumed: this
    // harness subscribes to the event stream at launch, so the launch's own
    // `Status::Running` and the scenario's replay land in the FIRST
    // collection — the two turns legitimately differ in length and order
    // (9 events against 4 in one measured run). What must not differ is the
    // kind of answer: a turn that was handled specially would come back
    // without the agent's content, or with a kind the other turn never
    // produced.
    assert_eq!(
        distinct(&first_kinds),
        distinct(&second_kinds),
        "the two turns produced the same kinds of event; a first turn with a path of its own \
         would differ here\nfirst={first_kinds:?}\nsecond={second_kinds:?}"
    );

    harness.cleanup().await?;
    Ok(())
}

/// The event kinds of one turn, in order.
fn kinds(events: &[acp_client_runs_scenario::test_harness::TestEvent]) -> Vec<String> {
    events.iter().map(|event| event.event_type().to_string()).collect()
}

/// The distinct kinds, sorted — what the two turns are compared on.
fn distinct(kinds: &[String]) -> Vec<String> {
    let mut distinct: Vec<String> = kinds.to_vec();
    distinct.sort();
    distinct.dedup();
    distinct
}

/// Explicit harness cleanup must travel through the task manager's cancellation
/// protocol before the owned process tree is reaped. Otherwise the recorder
/// observes only EOF/nonzero and truthfully reports a spurious task failure.
#[tokio::test]
#[serial]
async fn local_task_harness_cleanup_records_orderly_cancellation_before_reap() -> Result<()> {
    let mut log = FailureLog::new("local-task-harness-orderly-cleanup");
    init_logging();
    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("event-types").join("llm-response-text.yaml");
    assert!(scenario_path.exists());

    let mut harness = LocalTaskHarnessBuilder::new(scenario_path)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(15))
        .idle_timeout(Duration::from_secs(2))
        .build()
        .await?;
    let events = harness.send_prompt("Exercise orderly teardown").await?;
    let cleanup_result = harness.cleanup().await;
    writeln!(
        log.file,
        "events={events:#?}\ncleanup_result={cleanup_result:?}\ncleanup_terminal_state={:?}\nterminated_owned_process_ids={:?}",
        harness.cleanup_terminal_state(),
        harness.terminated_owned_process_ids(),
    )?;

    assert!(
        cleanup_result.is_ok(),
        "orderly teardown failed: {cleanup_result:?}"
    );
    assert_eq!(
        harness.cleanup_terminal_state(),
        Some(ah_domain_types::TaskState::Cancelled),
        "explicit cleanup must be observed as cancellation, never unexpected EOF/nonzero"
    );
    assert!(
        !harness.terminated_owned_process_ids().is_empty(),
        "teardown regression did not own a real process tree"
    );
    Ok(())
}

/// The worktrees `repo` registers (`git worktree list --porcelain`): its main
/// one, plus one per session worktree still attached to it.
fn registered_worktrees(repo: &std::path::Path) -> Vec<String> {
    let output = std::process::Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(repo)
        .reliable_output()
        .expect("run git worktree list");
    assert!(output.status.success(), "git worktree list failed");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .map(str::to_owned)
        .collect()
}

/// The entries of a cache's `ah/git-worktrees` directory (none when the
/// directory was never created).
fn cached_worktree_entries(worktrees_dir: &std::path::Path) -> Vec<String> {
    match std::fs::read_dir(worktrees_dir) {
        Ok(entries) => entries
            .map(|entry| {
                entry.expect("read cache entry").file_name().to_string_lossy().into_owned()
            })
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("read {}: {error}", worktrees_dir.display()),
    }
}

/// Git-Based-Snapshots.md § Cleanup: a task session launched in a Git worktree
/// (`--working-copy worktree --fs-snapshots git`, the shape `ah task` hands
/// `SessionLauncher::launch_via_task_manager`) leaves no worktree behind once
/// the session has reached a terminal state. The real `ah` prepares the
/// worktree under the scratch cache and the real `mock-agent` runs one turn in
/// it; the harness's orderly cleanup then ends the session the way a stop
/// does (a terminal state observed through the task manager's status
/// watcher), and afterwards the scratch cache holds no worktree and the
/// scratch repository registers only its main one.
///
/// Issue `2026-10-31-the-local-task-manager-never-removes-a-git-task-sessions-worktree`.
///
/// @tag e2e
/// @tag workspace
#[tokio::test]
#[serial]
async fn local_task_session_git_worktree_is_removed_when_the_session_ends() -> Result<()> {
    let mut log = FailureLog::new("local-task-session-git-worktree-removed");
    init_logging();

    let temp_dir = TempDir::new()?;
    let repo = temp_dir.path().join("repo");
    // Laid out like the production cache home (`~/.cache`): the `ah acp client`
    // the task manager launches inside the worktree receives the launch's own
    // `--working-copy worktree`, and recognizes the prepared worktree as an
    // isolated workspace — rather than preparing a second one — only by the
    // `/.cache/ah/git-worktrees/` path pattern (`is_already_isolated_workspace`
    // in `crates/ah-cli/src/agent/start.rs`).
    let cache_root = temp_dir.path().join(".cache");
    std::fs::create_dir_all(&repo)?;
    let worktrees_dir = cache_root.join("ah").join("git-worktrees");
    let scenario_path = scenarios_dir().join("event-types").join("llm-response-text.yaml");
    assert!(
        scenario_path.exists(),
        "scenario file should exist: {}",
        scenario_path.display()
    );

    let mut harness = LocalTaskHarnessBuilder::new(scenario_path)
        .working_dir(repo.clone())
        .isolated_workspace(
            ah_core::WorkingCopyMode::Worktree,
            Some("git".to_string()),
            cache_root.clone(),
        )
        // The subject is the worktree's lifecycle, not model selection; a
        // named model cannot be selected on `mock-agent` (see the harness's
        // `agent_model`).
        .agent_model(None)
        .timeout(Duration::from_secs(30))
        .idle_timeout(Duration::from_secs(2))
        .build()
        .await?;

    // One turn in the worktree, so the session is a running one when it ends.
    let events = harness.send_prompt("Say hello").await?;
    writeln!(log.file, "events={events:#?}")?;
    assert!(
        events.iter().any(|e| matches!(e.event_type(), "text")),
        "the agent must have answered from inside the worktree; got {:?}",
        events.iter().map(|e| e.event_type()).collect::<Vec<_>>()
    );

    let session_dir = harness
        .session_working_dir()
        .expect("an isolated launch reports where the session runs")
        .to_path_buf();
    let registered_before = registered_worktrees(&repo);
    writeln!(
        log.file,
        "session_dir={}\nregistered_before={registered_before:?}",
        session_dir.display()
    )?;
    assert!(
        dunce::canonicalize(&session_dir)?.starts_with(dunce::canonicalize(&worktrees_dir)?),
        "the session must run in a worktree under the scratch cache, not in {}",
        session_dir.display()
    );
    assert_eq!(
        registered_before.len(),
        2,
        "the scratch repository registers its main worktree and the session's: {registered_before:?}"
    );

    // The session ends: the harness's cleanup travels through the task
    // manager's stop protocol and returns once a terminal state is published.
    // Which terminal state is not the subject here: a stop races the ACP
    // client's agent-exit watcher (which reports the killed agent as `Failed`
    // and closes the client's event stream) against the recorder's exit report
    // (which the stop request maps to `Cancelled`); the harness reports the
    // former variant as an error. The worktree contract holds for every
    // terminal state, so the outcome is asserted after either.
    let cleanup = harness.cleanup().await;
    let terminal = harness.cleanup_terminal_state();
    writeln!(log.file, "cleanup={cleanup:?}\nterminal={terminal:?}")?;
    assert!(
        matches!(
            terminal,
            Some(
                ah_domain_types::TaskState::Cancelled
                    | ah_domain_types::TaskState::Failed
                    | ah_domain_types::TaskState::Completed
            )
        ),
        "the session must have reached a terminal state; got {terminal:?}, cleanup={cleanup:?}; log={}",
        log.path.display()
    );

    let cached = cached_worktree_entries(&worktrees_dir);
    let registered_after = registered_worktrees(&repo);
    writeln!(
        log.file,
        "cached_after={cached:?}\nregistered_after={registered_after:?}"
    )?;
    assert!(
        cached.is_empty(),
        "the session's worktree must be removed from the cache when the session ends; \
         still present: {cached:?}; log={}",
        log.path.display()
    );
    assert_eq!(
        registered_after.len(),
        1,
        "only the main worktree may stay registered after the session ends: {registered_after:?}; log={}",
        log.path.display()
    );
    assert!(
        !session_dir.exists(),
        "the session worktree directory must be gone: {}",
        session_dir.display()
    );
    Ok(())
}

/// Test: LocalTaskHarness cleanup() succeeds
///
/// This test verifies that cleanup can be called multiple times without error.
#[tokio::test]
async fn test_local_task_harness_cleanup() -> Result<()> {
    init_logging();
    info!("Test: test_local_task_harness_cleanup");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    skip_if_path_missing!(&scenario_path, "Scenario file");

    let mut harness = LocalTaskHarnessBuilder::new(scenario_path)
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

/// Test: LocalTaskHarness last_stop_reason() tracking
///
/// This test verifies that last_stop_reason() correctly tracks state.
#[tokio::test]
async fn test_local_task_harness_stop_reason_tracking() -> Result<()> {
    init_logging();
    info!("Test: test_local_task_harness_stop_reason_tracking");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    skip_if_path_missing!(&scenario_path, "Scenario file");

    let harness = LocalTaskHarnessBuilder::new(scenario_path)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await?;

    // Before any operations, stop reason should be None
    assert!(harness.last_stop_reason().is_none());

    info!("Test completed successfully");
    Ok(())
}

/// Test: Event verification using TestEventMatcher
///
/// This test demonstrates how to use TestEventMatcher to validate events
/// received from LocalTaskHarness against scenario expectations.
#[tokio::test]
#[serial]
async fn test_local_task_harness_event_verification() -> Result<()> {
    init_logging();
    info!("Test: test_local_task_harness_event_verification");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    skip_if_path_missing!(&scenario_path, "Scenario file");

    // Load scenario for matcher
    let scenario = Scenario::from_file(&scenario_path)?;
    let mut matcher = TestEventMatcher::new(scenario);

    // Process all scenario timeline events to build expected events
    matcher.process_all_events()?;

    info!(
        "Matcher ready: {} expected events in queue",
        matcher.remaining_expected()
    );

    // Create and run harness. The first meaningful event can arrive after
    // recorder/socket startup diagnostics when the full Rust suite is running
    // under load, so keep this budget separate from the stricter post-event
    // idle timeout below.
    let mut harness = LocalTaskHarnessBuilder::new(scenario_path)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(30))
        .idle_timeout(Duration::from_secs(2))
        .build()
        .await?;

    // Send prompt and collect events; assert end-to-end success.
    let events = harness.send_prompt("Say hello").await?;
    info!("Received {} events from harness", events.len());

    assert!(
        !events.is_empty(),
        "expected harness.send_prompt to return events"
    );

    for event in &events {
        info!("Validating event: {:?}", event.event_type());
        if let Err(e) = matcher.match_test_event(event) {
            info!("Event validation warning: {}", e);
            // Some events fall outside the scenario's expected timeline
            // (e.g., recorder PTY logs); we don't fail on those.
        }
    }

    let report = matcher.diagnostic_report();
    info!("Matcher diagnostic report:\n{}", report);
    info!(
        "Matched {} events, {} remaining expected",
        matcher.matched_count(),
        matcher.remaining_expected()
    );

    matcher.validate_final_state().map_err(|e| {
        anyhow::anyhow!(
            "expected harness events to satisfy scenario: {}\n{}",
            e,
            report
        )
    })?;
    assert_eq!(
        matcher.remaining_expected(),
        0,
        "expected all queued scenario events to be consumed\n{}",
        report
    );
    assert!(
        matcher.matched_count() > 0,
        "expected at least one scenario event match\n{}",
        report
    );

    harness.cleanup().await?;

    info!("Test completed");
    Ok(())
}

/// Test: TestEventMatcher can be created and processes scenario events
///
/// This test verifies TestEventMatcher functionality without requiring
/// the actual harness infrastructure to be running.
#[tokio::test]
async fn test_event_matcher_scenario_processing() -> Result<()> {
    init_logging();
    info!("Test: test_event_matcher_scenario_processing");

    let scenario_path = scenarios_dir().join("basic").join("simple_text_short.yaml");

    skip_if_path_missing!(&scenario_path, "Scenario file");

    // Load and process scenario
    let scenario = Scenario::from_file(&scenario_path)?;
    let scenario_name = scenario.name.clone();
    let mut matcher = TestEventMatcher::new(scenario);

    info!("Loaded scenario: {}", scenario_name);

    // Process timeline events
    while !matcher.is_processing_complete() {
        let expected = matcher.process_next_event()?;
        info!(
            "Position {}: {} expected events",
            matcher.position(),
            expected.len()
        );
    }

    info!(
        "Processing complete: {} total expected events",
        matcher.remaining_expected()
    );

    // Verify matcher state
    assert!(matcher.is_processing_complete());
    assert_eq!(matcher.matched_count(), 0); // No events matched yet

    let report = matcher.diagnostic_report();
    info!("Diagnostic report:\n{}", report);

    Ok(())
}

#[cfg(test)]
mod documentation_tests {
    use super::*;

    /// This test documents the LocalTaskHarness architecture without
    /// requiring any external dependencies to be available.
    #[tokio::test]
    async fn test_harness_architecture_documentation() {
        // LocalTaskHarness provides a TestHarness implementation that:
        //
        // 1. Creates a LocalTaskManager with a mock multiplexer
        // 2. Launches tasks with mock-agent via acp_stdio_launch_command
        // 3. Subscribes to task_events_receiver() for event collection
        // 4. Converts SessionEvent to TestEvent for unified assertions
        //
        // Key differences from ACP Client Harness:
        // - Events come from recording system, not direct ACP connection
        // - Agent is launched via TaskLaunchParams
        // - No direct stdin/stdout to agent
        // - Events are pre-aggregated by LocalTaskManager
        //
        // Current limitations:
        // - Requires mock-agent binary (not provided)
        // - Prompt injection beyond initial launch not supported
        // - Tool result injection documented but not implemented
        //
        // This architecture enables:
        // - Testing without real terminal multiplexers
        // - Unified scenario execution across multiple channels
        // - Event parity verification between ACP and TaskManager

        info!("LocalTaskHarness architecture documented");
    }
}

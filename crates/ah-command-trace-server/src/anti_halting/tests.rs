// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the anti-halting module.
//!
//! These tests verify the complete workflow of the anti-halting system,
//! including event emission, feedback generation, and detector integration.

use super::*;
use ah_process_output::ReliableOutput;
use std::fs::File;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// Per-test log file, named (with its size) in assertion messages.
struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-command-trace-server-test-logs");
        std::fs::create_dir_all(&dir).expect("create test log dir");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let path = dir.join(format!("{test}-{}-{nanos}.log", std::process::id()));
        let file = File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn line(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }
}

impl std::fmt::Display for TestLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        write!(f, "log={} ({size} bytes)", self.path.display())
    }
}

/// A real process that sleeps (and so makes no progress), killed and
/// reaped on drop. The monitor's diagnostic engine inspects real pids, so
/// tests that pass a deadline monitor one of these rather than a made-up pid.
struct Sleeper(Child);

impl Sleeper {
    fn spawn() -> Self {
        Self(
            Command::new("sleep")
                .arg("600")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn sleep"),
        )
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }
}

impl Drop for Sleeper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Poll `check_hang_conditions` until a check returns something the
/// caller acts on (anything but a diagnosis still running), at most
/// `within`.
fn check_until_decided(monitor: &mut AntiHaltingMonitor, within: Duration) -> Vec<HangCheckResult> {
    let deadline = Instant::now() + within;
    let mut results = Vec::new();
    while Instant::now() < deadline {
        if let Some(result) = monitor.check_hang_conditions().expect("check") {
            let decided = !matches!(result.action, HangAction::TriggerDiagnosis);
            results.push(result);
            if decided {
                return results;
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    results
}

/// Test that anti-halt triggers diagnosis on timeout.
#[test]
fn test_anti_halt_triggers() {
    // A conclusion persists its evidence bundle; keep that out of the source
    // tree.
    let evidence = tempfile::tempdir().expect("evidence dir");
    // Create a monitor with a very short timeout for testing
    let config = AntiHaltingConfig::default()
        .with_initial_timeout(Duration::from_millis(10))
        .with_progress_aware(false) // Disable progress extension for deterministic test
        .with_max_timeout_extensions(0) // No extensions
        .with_evidence_dir(evidence.path());

    let mut monitor = AntiHaltingMonitor::new(config);

    // Start monitoring a real, sleeping process.
    let sleeper = Sleeper::spawn();
    monitor.start_command(sleeper.pid(), "sleep 1000").ok();

    // Wait for timeout
    std::thread::sleep(Duration::from_millis(50));

    // Check for hang conditions
    let result = monitor.check_hang_conditions();
    assert!(result.is_ok());

    let check_result = result.ok().flatten();
    assert!(check_result.is_some());

    let hang_result = check_result.as_ref();
    assert!(hang_result.map(|r| &r.feedback.kind) == Some(&FeedbackKind::StuckProcess));
    assert_eq!(
        hang_result.map(|r| &r.action),
        Some(&HangAction::TriggerDiagnosis),
        "the deadline starts the diagnostic engine"
    );
    assert!(monitor.diagnosis_in_flight());
}

/// Test that SSE events are properly emitted.
#[test]
fn test_sse_events() {
    let (tx, mut rx) = mpsc::channel::<AntiHaltingEvent>(100);
    let emitter = ChannelEventEmitter::new(tx);

    let mut monitor = AntiHaltingMonitor::new(AntiHaltingConfig::default());
    monitor.set_event_emitter(Arc::new(emitter));

    // Start monitoring - should emit an event
    monitor.start_command(12345, "test command").ok();

    // Check for the event
    let event = rx.try_recv();
    assert!(event.is_ok());

    if let Ok(AntiHaltingEvent::ProgressMonitoringStarted { pid, .. }) = event {
        assert_eq!(pid, 12345);
    } else {
        panic!("Expected ProgressMonitoringStarted event");
    }

    // Stop monitoring - should emit another event
    monitor.stop_command(Some(0)).ok();

    let event = rx.try_recv();
    assert!(event.is_ok());

    if let Ok(AntiHaltingEvent::ProgressMonitoringStopped { pid, reason, .. }) = event {
        assert_eq!(pid, 12345);
        assert!(reason.contains("successfully"));
    } else {
        panic!("Expected ProgressMonitoringStopped event");
    }
}

/// Test that CI environment variables are detected for non-interactive mode.
#[test]
fn test_non_interactive_env() {
    // Test the non-interactive configuration
    let config = AntiHaltingConfig::non_interactive();

    assert!(config.non_interactive);
    assert_eq!(config.initial_timeout, Duration::from_secs(60));
    assert_eq!(config.max_output_lines, 5_000);
    assert_eq!(config.loop_threshold, 2);
}

/// Test that auto flags are correctly returned for each command.
#[test]
fn test_auto_flags() {
    // This tests the concept - actual implementation will be in ah-recorder
    let npm_flags = get_test_auto_flags("npm");
    assert!(npm_flags.contains(&"--yes"));

    let apt_flags = get_test_auto_flags("apt");
    assert!(apt_flags.contains(&"-y"));

    let pip_flags = get_test_auto_flags("pip");
    assert!(pip_flags.contains(&"--no-input"));

    let unknown_flags = get_test_auto_flags("unknown");
    assert!(unknown_flags.is_empty());
}

/// Helper function simulating auto flags (actual impl in ah-recorder).
fn get_test_auto_flags(command: &str) -> Vec<&'static str> {
    match command {
        "npm" => vec!["--yes"],
        "yarn" => vec!["--non-interactive"],
        "apt" | "apt-get" => vec!["-y", "--assume-yes"],
        "pip" => vec!["--no-input"],
        "docker" => vec!["--non-interactive"],
        _ => vec![],
    }
}

/// An [`EventEmitter`] that keeps everything it was given, for asserting on
/// what the monitor reported and — just as importantly — what it did not.
#[derive(Debug, Default, Clone)]
struct RecordingEmitter(Arc<std::sync::Mutex<Vec<AntiHaltingEvent>>>);

impl RecordingEmitter {
    fn events(&self) -> Vec<AntiHaltingEvent> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// Everything the behavioural classifier makes of what was emitted.
    fn behaviour(&self) -> Vec<ah_hang_diag::BehaviourEvent> {
        self.events().iter().filter_map(AntiHaltingEvent::behaviour_event).collect()
    }

    fn clear(&self) {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    }
}

impl EventEmitter for RecordingEmitter {
    fn emit(&self, event: AntiHaltingEvent) {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(event);
    }

    fn is_active(&self) -> bool {
        true
    }
}

/// A healthy session publishes **nothing**.
///
/// The three shapes the Agent Notification Channel M12 review measured at
/// the shipped defaults, each of which used to reach the session's queue as
/// a `trust: substrate` class-1 `loop.detected` — a line M4/M5/M6 inject
/// into the agent's own context, where a false positive is worse than
/// silence:
///
///  * `edit → cargo build` three times over — the agent changed the code
///    before every build;
///  * `cargo build` / `cargo test` alternating twice — what a working
///    session looks like, and under the spec's "A→B→A→B pattern >2 cycles"
///    besides;
///  * `read X → edit X → read X → edit X → read X` — the shape Claude
///    Code's read-before-edit contract forces on every multi-edit.
///
/// Each is run through the real monitor at the real defaults, and each must
/// conclude nothing at all.
/// A named way of driving a monitor, for the table-driven tests below.
type Shape<'a> = (&'a str, &'a dyn Fn(&mut AntiHaltingMonitor));

#[test]
fn a_healthy_session_is_never_concluded_as_a_loop() {
    let healthy: [Shape<'_>; 3] = [
        (
            "edit then build, three times",
            &|monitor: &mut AntiHaltingMonitor| {
                for _ in 0..3 {
                    monitor.record_file_write("/work/src/lib.rs");
                    monitor.record_command_action("cargo build");
                }
            },
        ),
        (
            "build and test, two cycles",
            &|monitor: &mut AntiHaltingMonitor| {
                for _ in 0..2 {
                    monitor.record_command_action("cargo build");
                    monitor.record_command_action("cargo test");
                }
            },
        ),
        (
            "read before every edit",
            &|monitor: &mut AntiHaltingMonitor| {
                for index in 0..3 {
                    monitor.record_file_read("/work/src/lib.rs");
                    if index < 2 {
                        monitor.record_file_write("/work/src/lib.rs");
                    }
                }
            },
        ),
    ];

    for (what, drive) in healthy {
        let emitter = RecordingEmitter::default();
        // The shipped configuration, not a tuned one: these are false
        // positives at the defaults or they are nothing.
        let mut monitor = AntiHaltingMonitor::new(AntiHaltingConfig::default());
        monitor.set_event_emitter(Arc::new(emitter.clone()));
        drive(&mut monitor);
        assert!(
            monitor.check_loop_detection().is_none(),
            "{what} is not a loop: {:#?}",
            emitter.events()
        );
        assert!(
            emitter.behaviour().is_empty(),
            "{what} publishes nothing: {:#?}",
            emitter.events()
        );
    }
}

/// …and the same shapes **without** the change in between still are loops.
///
/// The other half of the rule: the fix is "a change ends the run", not
/// "report less".
#[test]
fn the_same_shapes_without_a_change_are_still_loops() {
    use ah_hang_diag::{BehaviourEvent, BehaviourPattern};

    /// A [`Shape`] with the pattern it must be concluded as.
    type LoopingShape<'a> = (
        &'a str,
        BehaviourPattern,
        &'a dyn Fn(&mut AntiHaltingMonitor),
    );

    let looping: [LoopingShape<'_>; 3] = [
        (
            "three builds, nothing changed",
            BehaviourPattern::CommandLoop,
            &|monitor: &mut AntiHaltingMonitor| {
                for _ in 0..3 {
                    monitor.record_command_action("cargo build");
                }
            },
        ),
        (
            "three build/test cycles, nothing changed",
            BehaviourPattern::Oscillation,
            &|monitor: &mut AntiHaltingMonitor| {
                for _ in 0..3 {
                    monitor.record_command_action("cargo build");
                    monitor.record_command_action("cargo test");
                }
            },
        ),
        (
            "three reads, nothing changed",
            BehaviourPattern::ReadLoop,
            &|monitor: &mut AntiHaltingMonitor| {
                for _ in 0..3 {
                    monitor.record_file_read("/work/src/lib.rs");
                }
            },
        ),
    ];

    for (what, expected, drive) in looping {
        let emitter = RecordingEmitter::default();
        let mut monitor = AntiHaltingMonitor::new(AntiHaltingConfig::default());
        monitor.set_event_emitter(Arc::new(emitter.clone()));
        drive(&mut monitor);
        assert!(
            monitor.check_loop_detection().is_some(),
            "{what} is a loop: {:#?}",
            emitter.events()
        );
        assert!(
            matches!(
                emitter.behaviour().first(),
                Some(BehaviourEvent::LoopConcluded(conclusion))
                    if conclusion.pattern == expected
            ),
            "{what} is concluded as {expected:?}: {:#?}",
            emitter.events()
        );
    }
}

/// A write ends the run even when the agent goes straight back to the same
/// command: the window is "since the last change", not "the whole history".
#[test]
fn a_change_mid_run_resets_the_count_rather_than_only_delaying_it() {
    let emitter = RecordingEmitter::default();
    let mut monitor = AntiHaltingMonitor::new(AntiHaltingConfig::default());
    monitor.set_event_emitter(Arc::new(emitter.clone()));

    // Two builds, an edit, two more builds: four builds in all, and the
    // most the detector may count is two.
    monitor.record_command_action("cargo build");
    monitor.record_command_action("cargo build");
    assert!(
        monitor.check_loop_detection().is_none(),
        "two is under the threshold"
    );
    monitor.record_file_write("/work/src/lib.rs");
    monitor.record_command_action("cargo build");
    monitor.record_command_action("cargo build");
    assert!(
        monitor.check_loop_detection().is_none(),
        "the edit reset the count: {:#?}",
        emitter.events()
    );
    // One more, still unchanged: now it is three in this window.
    monitor.record_command_action("cargo build");
    assert!(
        monitor.check_loop_detection().is_some(),
        "three builds since the edit is a loop: {:#?}",
        emitter.events()
    );
}

/// `[anti_halting.loop_detector] oscillation_cycles` is honoured, and its
/// default is the spec's.
#[test]
fn the_oscillation_threshold_is_configurable_and_defaults_to_the_spec() {
    assert_eq!(
        AntiHaltingConfig::default().behaviour.oscillation_cycles,
        3,
        "the spec's \"A→B→A→B pattern >2 cycles\""
    );
    assert_eq!(
        AntiHaltingConfig::default().to_loop_detector_config().oscillation_cycles,
        3
    );

    let settings: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
        "loop_detector": { "oscillation_cycles": 2 },
    }))
    .expect("the table parses");
    let config = settings.to_monitor_config();
    assert_eq!(config.behaviour.oscillation_cycles, 2);
    assert_eq!(config.to_loop_detector_config().oscillation_cycles, 2);

    // At two, the two-cycle session the default spares is reported.
    let mut monitor = AntiHaltingMonitor::new(config);
    for _ in 0..2 {
        monitor.record_command_action("cargo build");
        monitor.record_command_action("cargo test");
    }
    assert!(
        monitor.check_loop_detection().is_some(),
        "an operator who lowers the threshold gets the lower threshold"
    );
}

/// A loop conclusion is reported **once** while it stands, and cleared when
/// the agent does something else.
///
/// The detector answers with the same pattern on every call for as long as
/// its history holds the repeats; turning that into a notification per
/// sampling interval is the failure this guards against. The clearing is the
/// other half: a standing line that is never withdrawn is worse than no line.
#[test]
fn a_standing_loop_is_concluded_once_and_cleared_when_the_agent_moves_on() {
    use ah_hang_diag::{BehaviourEvent, BehaviourPattern};

    let emitter = RecordingEmitter::default();
    let mut monitor = AntiHaltingMonitor::new(AntiHaltingConfig::default().with_loop_threshold(3));
    monitor.set_event_emitter(Arc::new(emitter.clone()));

    for _ in 0..3 {
        monitor.record_command_action("git status");
    }
    assert!(monitor.check_loop_detection().is_some());
    let concluded = emitter.behaviour();
    assert_eq!(concluded.len(), 1, "{:#?}", emitter.events());
    match &concluded[0] {
        BehaviourEvent::LoopConcluded(conclusion) => {
            assert_eq!(conclusion.pattern, BehaviourPattern::CommandLoop);
            assert_eq!(conclusion.repetitions, 3);
            assert_eq!(conclusion.delivery, ah_hang_diag::StallDelivery::Monitor);
        }
        other => panic!("a loop conclusion: {other:?}"),
    }

    // Still standing: nothing more is reported, however often it is checked.
    emitter.clear();
    for _ in 0..5 {
        assert!(monitor.check_loop_detection().is_some());
    }
    assert!(
        emitter.behaviour().is_empty(),
        "a standing loop is concluded once: {:#?}",
        emitter.events()
    );

    // The agent runs something else.
    monitor.record_command_action("cargo build");
    assert!(monitor.check_loop_detection().is_none());
    assert_eq!(
        emitter.behaviour(),
        vec![BehaviourEvent::LoopResolved],
        "{:#?}",
        emitter.events()
    );
}

/// A test command run again **after it passed** is a check, not a loop.
///
/// `specs/Agent-Anti-Halting.md` § "Agent Loop Detector" counts "same test
/// failures"; telling an agent off for re-running a test that works would
/// punish the one action that proves it made progress.
#[test]
fn a_test_command_that_passes_is_not_a_loop() {
    let emitter = RecordingEmitter::default();
    let mut monitor = AntiHaltingMonitor::new(
        // A command threshold high enough that only the test rule can fire.
        AntiHaltingConfig::default().with_loop_threshold(50),
    );
    monitor.set_event_emitter(Arc::new(emitter.clone()));

    for _ in 0..4 {
        monitor.record_test_run("cargo test -p auth", TestResult::Passed);
    }
    assert!(
        monitor.check_loop_detection().is_none(),
        "a passing test run again is progress: {:#?}",
        emitter.events()
    );
    assert!(emitter.behaviour().is_empty(), "{:#?}", emitter.events());

    // The same command failing the same way is the loop the spec names.
    for _ in 0..4 {
        monitor.record_test_run(
            "cargo test -p auth",
            TestResult::Failed {
                message: "exit code 101".to_string(),
            },
        );
    }
    let feedback = monitor.check_loop_detection().expect("a repeated failure is a loop");
    assert_eq!(feedback.kind, FeedbackKind::LoopDetected);
    assert!(
        matches!(
            emitter.behaviour().first(),
            Some(ah_hang_diag::BehaviourEvent::LoopConcluded(conclusion))
                if conclusion.pattern == ah_hang_diag::BehaviourPattern::TestLoop
        ),
        "{:#?}",
        emitter.events()
    );
}

/// A session with **no recent activity at all** is not a thinking stall, and
/// a `complete_stall` is detected and never published.
///
/// The two rules are the same objection twice. A thinking stall is the agent
/// still working and getting nowhere; an agent that has gone quiet is either
/// waiting for its human or finished, and nothing here can tell those apart.
/// So a conclusion needs activity inside `warning_timeout`, and the
/// classification for "nothing happened since the baseline" never reaches
/// the queue even when it does.
#[test]
fn a_complete_stall_is_detected_but_never_published() {
    use ah_hang_diag::BehaviourPattern;

    let emitter = RecordingEmitter::default();
    let mut monitor = AntiHaltingMonitor::new(
        AntiHaltingConfig::default().with_stall_timeout(Duration::from_millis(1)),
    );
    monitor.set_event_emitter(Arc::new(emitter.clone()));
    std::thread::sleep(Duration::from_millis(20));

    // Nothing has happened at all: not even detected.
    assert!(
        monitor.check_stall_detection().is_none(),
        "a session nobody is working in is not stalled: {:#?}",
        emitter.events()
    );
    assert!(emitter.events().is_empty(), "{:#?}", emitter.events());

    // Two reads — below the research-loop threshold — is activity without a
    // classification of its own: `complete_stall`, detected and reported to
    // the monitor's own observers, carrying no conclusion for the channel.
    for index in 0..2 {
        monitor.record_file_read(format!("/work/src/early{index}.rs"));
    }
    let feedback = monitor.check_stall_detection().expect("the agent is working and stuck");
    assert_eq!(feedback.kind, FeedbackKind::ThinkingStall);
    let reported: Vec<AntiHaltingEvent> = emitter
        .events()
        .into_iter()
        .filter(|event| matches!(event, AntiHaltingEvent::StallDetected { .. }))
        .collect();
    assert_eq!(reported.len(), 1, "{:#?}", emitter.events());
    assert!(
        matches!(
            &reported[0],
            AntiHaltingEvent::StallDetected { stall_type, conclusion: None, .. }
                if stall_type == BehaviourPattern::CompleteStall.code()
        ),
        "a complete stall reaches the log and the SSE stream, never the queue: {:#?}",
        emitter.events()
    );
    assert!(
        emitter.behaviour().is_empty(),
        "nothing to publish: {:#?}",
        emitter.events()
    );

    // Reading five files without writing anything **is** observed activity,
    // and is published.
    emitter.clear();
    for index in 0..5 {
        monitor.record_file_read(format!("/work/src/file{index}.rs"));
    }
    assert!(monitor.check_stall_detection().is_some());
    // The unpublished `complete_stall` is cleared first — it never became a
    // line, so the clearing withdraws nothing — and then the research loop
    // is concluded.
    assert!(
        matches!(
            emitter.behaviour().as_slice(),
            [
                ah_hang_diag::BehaviourEvent::StallResolved,
                ah_hang_diag::BehaviourEvent::StallConcluded(conclusion),
            ] if conclusion.pattern == BehaviourPattern::ResearchLoop
        ),
        "{:#?}",
        emitter.events()
    );
}

/// Meaningful progress — a file written, output produced, a new command —
/// moves the thinking-stall detector's baseline, and nothing else does.
///
/// The clock is the real one, so the margins are what make this a test
/// rather than a race: `PAST` is the time the test lets go by and `STALL`
/// the timeout it must have passed, and every "the clock restarted"
/// assertion is a *generous* bound (`STALL`, not a few milliseconds) on
/// time elapsed between two adjacent statements, plus the baseline moving
/// backwards, which no amount of scheduling delay can fake.
#[test]
fn only_meaningful_progress_moves_the_thinking_stall_baseline() {
    /// Longer than any pause this test should see between two statements.
    const STALL: Duration = Duration::from_millis(300);
    /// Comfortably past it, so a slow sleep can only overshoot.
    const PAST: Duration = Duration::from_millis(500);

    let mut monitor =
        AntiHaltingMonitor::new(AntiHaltingConfig::default().with_stall_timeout(STALL));
    std::thread::sleep(PAST);

    // Deliberation: model turns and reads change no counter, so the clock
    // keeps running.
    for _ in 0..3 {
        monitor.record_api_call();
    }
    monitor.update_workspace_progress(0, 0, 0);
    let deliberating = monitor.time_since_meaningful_change();
    assert!(
        deliberating >= STALL,
        "reading and thinking is not progress: {deliberating:?}"
    );
    assert!(monitor.check_stall_detection().is_some());

    // A file written is.
    monitor.update_workspace_progress(1, 0, 0);
    let after_a_write = monitor.time_since_meaningful_change();
    assert!(
        after_a_write < deliberating && after_a_write < STALL,
        "a file written restarts the clock: {after_a_write:?} after {deliberating:?}"
    );
    assert!(monitor.check_stall_detection().is_none());

    // And so is a new command, while a count that did not grow is not: the
    // caller counts only the runs that were not a repeat of the one before
    // (`ah_agents`' live monitor), so the same command again leaves it as
    // it was.
    std::thread::sleep(PAST);
    monitor.update_workspace_progress(1, 0, 1);
    let after_a_command = monitor.time_since_meaningful_change();
    assert!(
        after_a_command < STALL,
        "a command the agent had not run is progress: {after_a_command:?}"
    );
    std::thread::sleep(PAST);
    monitor.update_workspace_progress(1, 0, 1);
    let after_the_same_command = monitor.time_since_meaningful_change();
    assert!(
        after_the_same_command >= STALL,
        "the same command again is the loop detector's business, not progress: \
         {after_the_same_command:?}"
    );
}

/// `[anti_halting.loop_detector]` and `[anti_halting.thinking_stall]` are
/// honoured, key by key, and the keys the live monitor observes no signal
/// for are reported rather than silently accepted.
#[test]
fn the_behavioural_tables_are_honoured_and_their_unobserved_keys_reported() {
    let settings: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
        "loop_detector": {
            "enabled": true,
            "window_size": 7,
            "command_repeat_threshold": 4,
            "file_read_repeat_threshold": 5,
            "test_repeat_threshold": 6,
            "min_diff_percent": 20.0,
        },
        "thinking_stall": {
            "enabled": false,
            "warning_timeout": "90s",
            "stall_timeout": "3m",
            "track_file_edits": false,
            "track_tool_call_rate": false,
        },
    }))
    .expect("the two tables parse");
    let config = settings.to_monitor_config();
    assert!(config.loop_detection);
    assert_eq!(config.loop_threshold, 4);
    assert!(!config.stall_detection);
    assert_eq!(config.stall_timeout, Duration::from_secs(180));
    assert_eq!(
        config.behaviour.stall_warning_timeout,
        Duration::from_secs(90)
    );
    assert!(!config.behaviour.track_file_edits);
    assert!(!config.behaviour.track_tool_call_rate);

    let loops = config.to_loop_detector_config();
    assert_eq!(loops.history_depth, 7);
    assert_eq!(loops.command_loop_threshold, 4);
    assert_eq!(loops.read_loop_threshold, 5);
    assert_eq!(loops.test_loop_threshold, 6);
    assert!(
        (loops.similarity_threshold - 0.8).abs() < 1e-9,
        "20 % of allowed difference is a similarity floor of 0.8: {}",
        loops.similarity_threshold
    );

    // The keys the spec defines that the live monitor observes no signal
    // for say so, naming why; an unknown key is reported as unknown.
    let notices = settings_notices(&serde_json::json!({
        "thinking_stall": {
            "track_status_updates": true,
            "track_evidence_accumulation": true,
            "min_tool_call_rate": 0.5,
            "monitored_paths": ["src/**"],
            "excluded_paths": ["target/**"],
            "stall_timeout": "10m",
        },
        "loop_detector": { "min_diff_percent": 500.0, "nonsense": 1 },
    }));
    let keyed = |key: &str| {
        notices
            .iter()
            .find(|notice| notice.key == key)
            .map(|notice| notice.message.clone())
            .unwrap_or_else(|| panic!("{key} is reported: {notices:#?}"))
    };
    assert!(keyed("thinking_stall.track_status_updates").contains("milestone file"));
    assert!(keyed("thinking_stall.track_evidence_accumulation").contains("hang ladder"));
    assert!(keyed("thinking_stall.min_tool_call_rate").contains("baseline"));
    assert!(keyed("thinking_stall.monitored_paths").contains("scan of the workspace"));
    assert!(keyed("thinking_stall.excluded_paths").contains("monitored_paths"));
    assert!(keyed("loop_detector.min_diff_percent").contains("clamped"));
    assert!(keyed("loop_detector.nonsense").contains("not an [anti_halting] key"));
    assert!(
        !notices.iter().any(|notice| notice.key == "thinking_stall.stall_timeout"),
        "an honoured key is not reported: {notices:#?}"
    );
    // And neither table is still deferred to a later milestone.
    for table in ["loop_detector", "thinking_stall"] {
        assert!(
            !notices.iter().any(|notice| notice.key == table),
            "{table} is honoured, not deferred: {notices:#?}"
        );
    }
}

/// Test loop detection integration.
#[test]
fn test_loop_detection_integration() {
    let config = AntiHaltingConfig::default().with_loop_detection(true).with_loop_threshold(3);

    let mut monitor = AntiHaltingMonitor::new(config);

    // Record the same command 3 times
    for _ in 0..3 {
        monitor.start_command(1, "git status").ok();
        monitor.stop_command(Some(0)).ok();
    }

    // Should detect loop
    let feedback = monitor.check_loop_detection();
    assert!(feedback.is_some());

    if let Some(f) = feedback {
        assert_eq!(f.kind, FeedbackKind::LoopDetected);
        assert!(f.message.contains("git status"));
    }
}

/// Test output truncation feedback.
#[test]
fn test_output_truncation_feedback() {
    let config = AntiHaltingConfig::default()
        .with_max_output_lines(5)
        .with_head_lines(2)
        .with_tail_lines(2);

    let mut monitor = AntiHaltingMonitor::new(config);

    monitor.start_command(12345, "cat bigfile").ok();

    // Process more lines than the limit
    let mut truncated_feedback = None;
    for i in 0..20 {
        let line = format!("Line {i}\n");
        if let Ok(Some(feedback)) = monitor.process_output(line.as_bytes()) {
            truncated_feedback = Some(feedback);
            break;
        }
    }

    // Should have received truncation feedback
    assert!(truncated_feedback.is_some());

    if let Some(f) = truncated_feedback {
        assert_eq!(f.kind, FeedbackKind::OutputTruncated);
    }
}

/// The output a live session was printing when the guard's analysis panicked
/// on its em dash and aborted `ah` with the agent (2026-10-31).
const EM_DASH_OUTPUT: &[u8] =
    "> issuer — under `services.isonim-web.*`. The two can run on one machine and\n".as_bytes();

/// A panic in the guard's analysis when a command ends (where the analysis
/// runs) costs only the guard's report: the stop succeeds with a byte-count
/// summary and the monitor goes on monitoring the next command.
#[test]
fn a_panic_in_the_output_analysis_does_not_end_the_session() {
    use super::monitor::guard_panic_injection;

    let mut log = TestLog::new("a_panic_in_the_output_analysis_does_not_end_the_session");
    let mut monitor = AntiHaltingMonitor::new(AntiHaltingConfig::default());
    monitor.start_command(12345, "cat notes.md").expect("start");
    let taken = monitor.process_output(EM_DASH_OUTPUT);
    log.line(format!("process_output: {taken:?}"));
    assert!(matches!(taken, Ok(None)), "{log}");

    guard_panic_injection::arm("summarising");
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        monitor.stop_command(Some(0))
    }));
    log.line(format!("stop_command: {stopped:?}"));
    let summary = match stopped {
        Ok(Ok(summary)) => summary,
        other => panic!("the stop survives the analysis panic, got {other:?}: {log}"),
    };
    assert_eq!(summary.total_bytes, EM_DASH_OUTPUT.len(), "{log}");
    assert!(!monitor.is_monitoring(), "{log}");

    // The next command gets a guard of its own, which works.
    monitor.start_command(12346, "cat notes.md").expect("restart");
    assert!(
        matches!(monitor.process_output(EM_DASH_OUTPUT), Ok(None)),
        "{log}"
    );
    let summary = monitor.stop_command(Some(0)).expect("stop");
    assert_eq!(summary.head_lines.len(), 1, "{log}");
}

/// A panic while the guard takes a chunk retires the guard for that command
/// (logged once) instead of propagating: the chunk is still counted, later
/// chunks skip the guard, and the command stays monitored.
#[test]
fn a_panic_while_the_guard_takes_a_chunk_retires_only_the_guard() {
    use super::monitor::guard_panic_injection;

    let mut log = TestLog::new("a_panic_while_the_guard_takes_a_chunk_retires_only_the_guard");
    let mut monitor = AntiHaltingMonitor::new(AntiHaltingConfig::default());
    monitor.start_command(12345, "cat notes.md").expect("start");

    guard_panic_injection::arm("taking a chunk");
    let taken = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        monitor.process_output(EM_DASH_OUTPUT)
    }));
    log.line(format!("first chunk: {taken:?}"));
    assert!(
        matches!(taken, Ok(Ok(None))),
        "the chunk survives the panic: {log}"
    );
    assert!(monitor.is_monitoring(), "{log}");

    let taken = monitor.process_output(EM_DASH_OUTPUT);
    log.line(format!("second chunk: {taken:?}"));
    assert!(matches!(taken, Ok(None)), "{log}");

    let summary = monitor.stop_command(Some(0)).expect("stop");
    log.line(format!("summary: {summary:?}"));
    assert_eq!(summary.total_bytes, 2 * EM_DASH_OUTPUT.len(), "{log}");
    assert!(
        summary.head_lines.is_empty(),
        "the retired guard reported nothing: {log}"
    );
}

/// Test feedback from classification.
#[test]
fn test_feedback_from_classification() {
    use ah_hang_diag::{BlockedCategory, BlockedInfo, Classification};

    let classification = Classification::new(BlockedCategory::Interactive, 0.95)
        .with_evidence("Detected password prompt")
        .with_thread(BlockedInfo::new(12345, BlockedCategory::Interactive));

    let feedback = feedback_from_classification(&classification, 12345);

    assert_eq!(feedback.kind, FeedbackKind::StuckProcess);
    assert!(feedback.evidence.is_some());
    assert!(!feedback.suggestions.is_empty());
    assert_eq!(feedback.pid, Some(12345));
}

/// Test feedback from output summary.
#[test]
fn test_feedback_from_output_summary() {
    use std::path::PathBuf;

    let summary = ah_output_guard::OutputSummary {
        head_lines: vec!["Line 1".to_string(), "Line 2".to_string()],
        tail_lines: vec!["Line 99".to_string(), "Line 100".to_string()],
        total_lines: 100,
        total_bytes: 5000,
        truncated: true,
        redirect_path: Some(PathBuf::from("/tmp/output.log")),
        content_analysis: ah_output_guard::ContentAnalysis::default(),
    };

    let feedback = feedback_from_output_summary(&summary);

    assert_eq!(feedback.kind, FeedbackKind::OutputTruncated);
    assert!(feedback.message.contains("100"));
    assert!(feedback.message.contains("5000"));
    assert!(feedback.evidence.is_some());
    assert!(!feedback.suggestions.is_empty());
}

/// Test the complete monitoring workflow.
#[test]
fn test_complete_workflow() {
    let (tx, mut rx) = mpsc::channel::<AntiHaltingEvent>(100);
    let emitter = ChannelEventEmitter::new(tx);

    let config = AntiHaltingConfig::default()
        .with_initial_timeout(Duration::from_secs(60))
        .with_max_output_lines(100);

    let mut monitor = AntiHaltingMonitor::new(config);
    monitor.set_event_emitter(Arc::new(emitter));

    // 1. Start command
    let result = monitor.start_command(12345, "cargo test");
    assert!(result.is_ok());

    // Should have emitted start event
    assert!(rx.try_recv().is_ok());

    // 2. Process some output
    for i in 0..10 {
        let line = format!("Running test {i}...\n");
        let result = monitor.process_output(line.as_bytes());
        assert!(result.is_ok());
    }

    // 3. Record some related actions
    monitor.record_file_read("tests/test_example.rs");
    monitor.record_api_call();

    // 4. Check status (should be fine, not past deadline)
    let check = monitor.check_hang_conditions();
    assert!(check.is_ok());
    assert!(check.ok().flatten().is_none()); // Not past deadline

    // 5. Stop command
    let summary = monitor.stop_command(Some(0));
    assert!(summary.is_ok());

    // Should have emitted stop event
    assert!(rx.try_recv().is_ok());

    // 6. No longer monitoring
    assert!(!monitor.is_monitoring());
}

/// Test event serialization roundtrip.
#[test]
fn test_event_serialization_roundtrip() {
    let events = vec![
        AntiHaltingEvent::diagnostic_started(123, 1),
        AntiHaltingEvent::diagnostic_complete(123, "Interactive", 0.95, true),
        AntiHaltingEvent::timeout_extended(123, "output activity", 1000, 1),
        AntiHaltingEvent::output_truncated(123, 5000, 100000, Some("/tmp/out.log".into())),
        AntiHaltingEvent::feedback_generated("stuck", "Process stuck", true),
        AntiHaltingEvent::process_terminated(123, "timeout", Some(9)),
        AntiHaltingEvent::loop_detected("command_loop", 5, "git status"),
        AntiHaltingEvent::stall_detected("analysis_paralysis", 300),
    ];

    for event in events {
        let json = serde_json::to_string(&event);
        assert!(json.is_ok(), "Failed to serialize: {:?}", event);

        let json_str = json.ok().unwrap_or_default();
        let restored: Result<AntiHaltingEvent, _> = serde_json::from_str(&json_str);
        assert!(restored.is_ok(), "Failed to deserialize: {}", json_str);
    }
}

/// Test config conversion consistency.
#[test]
fn test_config_conversions() {
    let config = AntiHaltingConfig::default()
        .with_max_output_lines(500)
        .with_max_output_bytes(50000)
        .with_head_lines(20)
        .with_tail_lines(10)
        .with_loop_threshold(4)
        .with_stall_timeout(Duration::from_secs(120));

    // Test output guard config conversion
    let guard_config = config.to_output_guard_config();
    assert_eq!(guard_config.max_lines, 500);
    assert_eq!(guard_config.max_bytes, 50000);
    assert_eq!(guard_config.head_lines, 20);
    assert_eq!(guard_config.tail_lines, 10);

    // Test loop detector config conversion
    let loop_config = config.to_loop_detector_config();
    assert_eq!(loop_config.command_loop_threshold, 4);

    // Test stall detector config conversion
    let stall_config = config.to_stall_detector_config();
    assert_eq!(stall_config.stall_timeout, Duration::from_secs(120));
}

// ---------------------------------------------------------------------------
// The escalation ladder's conclusion (Agent Notification Channel M7)
// ---------------------------------------------------------------------------

/// A monitor wired the way the notification channel wires it: every event
/// goes through the production [`LadderEventForwarder`], so what arrives on
/// the receiver is exactly what the class-1 consumer would see.
fn monitor_with_ladder(
    config: AntiHaltingConfig,
) -> (
    AntiHaltingMonitor,
    tokio::sync::mpsc::UnboundedReceiver<ah_hang_diag::LadderEvent>,
) {
    let (forwarder, ladder) = LadderEventForwarder::channel();
    let mut monitor = AntiHaltingMonitor::new(config);
    monitor.set_event_emitter(Arc::new(forwarder));
    (monitor, ladder)
}

fn drain_ladder(
    ladder: &mut tokio::sync::mpsc::UnboundedReceiver<ah_hang_diag::LadderEvent>,
) -> Vec<ah_hang_diag::LadderEvent> {
    let mut events = Vec::new();
    while let Ok(event) = ladder.try_recv() {
        events.push(event);
    }
    events
}

/// Every regular file under `root`, recursively, but the evidence
/// directory's own `.gitignore`.
fn walk_files(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).expect("read evidence dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path != root.join(".gitignore") {
                files.push(path);
            }
        }
    }
    files
}

/// Concluding a stall persists the **redacted** bundle at an absolute path
/// and emits exactly one conclusion that references it — and a second
/// conclusion for the same command writes and emits nothing.
#[test]
fn test_conclude_stall_persists_a_redacted_bundle_and_concludes_once() {
    use ah_hang_diag::{
        BlockedCategory, Classification, DiagnosticLevel, HangEvidenceBundle, LadderEvent,
    };

    let evidence = tempfile::tempdir().expect("evidence dir");
    let (mut monitor, mut ladder) =
        monitor_with_ladder(AntiHaltingConfig::default().with_evidence_dir(evidence.path()));
    monitor.start_command(4242, "npm init").expect("start");
    let command_id = monitor.active_command_id().expect("command id").to_string();
    drain_ladder(&mut ladder);

    let bundle = HangEvidenceBundle::new(
        4242,
        Classification::new(BlockedCategory::Interactive, 0.95)
            .with_evidence("prompt printed: API_KEY=sk-live-0123456789abcdef0123"),
    )
    .with_diagnostic_level(DiagnosticLevel::L1);
    let diagnosis_id = bundle.diagnosis_id.clone();

    let conclusion = monitor.conclude_stall(bundle).expect("conclude");
    assert_eq!(conclusion.diagnosis_id, diagnosis_id);
    assert_eq!(conclusion.subject.command_id, command_id);
    assert_eq!(conclusion.category, BlockedCategory::Interactive);
    let path = conclusion.bundle_path.clone().expect("the bundle was persisted");
    assert!(
        path.is_absolute(),
        "the reference must resolve from any cwd: {path:?}"
    );
    let stored = std::fs::read_to_string(&path).expect("read the persisted bundle");
    assert!(stored.contains(&diagnosis_id));
    assert!(
        !stored.contains("sk-live-0123456789abcdef0123"),
        "the bundle is redacted before it is persisted: {stored}"
    );

    assert_eq!(
        drain_ladder(&mut ladder),
        vec![LadderEvent::Concluded(conclusion.clone())],
        "exactly one ladder event, and it is the conclusion",
    );

    // A second conclusion for the same command is not a second report: it
    // answers the first conclusion, writes no second bundle and emits nothing.
    let again = monitor
        .conclude_stall(HangEvidenceBundle::new(4242, Classification::unknown()))
        .expect("conclude again");
    assert_eq!(again, conclusion, "the first conclusion stands");
    let bundles: Vec<_> = walk_files(evidence.path());
    assert_eq!(bundles.len(), 1, "one bundle on disk: {bundles:?}");
    assert!(
        drain_ladder(&mut ladder).is_empty(),
        "and nothing is emitted the second time"
    );

    // Stopping the command resolves the conclusion it had.
    monitor.stop_command(None).expect("stop");
    assert_eq!(
        drain_ladder(&mut ladder),
        vec![LadderEvent::Resolved {
            subject: conclusion.subject.clone()
        }],
    );
}

/// A bundle that cannot be persisted does not suppress the conclusion: the
/// stall is reported with no reference rather than not at all.
#[test]
fn test_an_unpersistable_bundle_still_concludes_without_a_reference() {
    use ah_hang_diag::{Classification, HangEvidenceBundle, LadderEvent};

    let dir = tempfile::tempdir().expect("tempdir");
    // A regular file where the evidence directory should be.
    let blocked = dir.path().join("not-a-directory");
    std::fs::write(&blocked, b"occupied").expect("write blocker");
    let (mut monitor, mut ladder) =
        monitor_with_ladder(AntiHaltingConfig::default().with_evidence_dir(&blocked));
    monitor.start_command(7, "sleep 1000").expect("start");
    drain_ladder(&mut ladder);

    let conclusion = monitor
        .conclude_stall(HangEvidenceBundle::new(7, Classification::unknown()))
        .expect("the conclusion survives the persistence failure");
    assert!(conclusion.bundle_path.is_none());
    assert_eq!(
        drain_ladder(&mut ladder),
        vec![LadderEvent::Concluded(conclusion)]
    );
}

/// Run `git` in `dir` with no system or user configuration, logging the
/// invocation and its output to `log`; returns stdout and the exit status.
fn isolated_git(log: &mut TestLog, dir: &std::path::Path, args: &[&str]) -> (String, bool) {
    let output = Command::new("git")
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .reliable_output()
        .expect("run git");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    log.line(format!(
        "$ git {} (in {})\n{stdout}{}",
        args.join(" "),
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    ));
    (stdout, output.status.success())
}

/// Conclude a stall whose evidence directory is `working_copy/.ah/diagnostics`
/// and return the persisted bundle's path.
fn conclude_into(working_copy: &std::path::Path) -> PathBuf {
    use ah_hang_diag::{Classification, HangEvidenceBundle};

    let evidence_dir = working_copy.join(DEFAULT_EVIDENCE_DIR);
    let (mut monitor, _ladder) =
        monitor_with_ladder(AntiHaltingConfig::default().with_evidence_dir(&evidence_dir));
    monitor.start_command(31, "npm init").expect("start");
    let conclusion = monitor
        .conclude_stall(HangEvidenceBundle::new(31, Classification::unknown()))
        .expect("conclude");
    conclusion.bundle_path.expect("the bundle was persisted")
}

/// A bundle persisted into a Git working copy never shows in `git status`
/// and so is never committed — in an ordinary checkout and in a linked
/// worktree — while the rest of `.ah/` (the repository's own configuration)
/// stays visible to Git (`specs/Agent-Anti-Halting.md` § "Configuration").
#[test]
fn test_a_bundle_persisted_into_a_working_copy_is_kept_out_of_git() {
    let mut log = TestLog::new("bundle_kept_out_of_git");
    let root = tempfile::tempdir().expect("tempdir");
    let repo = root.path().join("repo");
    std::fs::create_dir_all(repo.join(".ah")).expect("create .ah");
    std::fs::write(repo.join(".ah/config.toml"), "[anti_halting]\n").expect("write config");
    let (_, ok) = isolated_git(&mut log, &repo, &["init", "-q", "-b", "main"]);
    assert!(ok, "git init: {log}");
    let (_, ok) = isolated_git(&mut log, &repo, &["add", ".ah/config.toml"]);
    assert!(ok, "git add: {log}");
    let (_, ok) = isolated_git(&mut log, &repo, &["commit", "-q", "-m", "config"]);
    assert!(ok, "git commit: {log}");
    let linked = root.path().join("linked");
    let linked_arg = linked.to_str().expect("utf-8 path");
    let (_, ok) = isolated_git(
        &mut log,
        &repo,
        &["worktree", "add", "-q", "-b", "side", linked_arg],
    );
    assert!(ok, "git worktree add: {log}");

    for working_copy in [&repo, &linked] {
        // An untracked file elsewhere in `.ah/` must stay visible.
        std::fs::write(working_copy.join(".ah/notes.toml"), "x = 1\n").expect("write notes");
        let bundle = conclude_into(working_copy);
        assert!(
            bundle.starts_with(working_copy) && bundle.is_file(),
            "the bundle is in the working copy: {bundle:?}"
        );

        let (status, ok) = isolated_git(
            &mut log,
            working_copy,
            &["status", "--porcelain", "--untracked-files=all"],
        );
        assert!(ok, "git status: {log}");
        assert_eq!(
            status.lines().collect::<Vec<_>>(),
            vec!["?? .ah/notes.toml"],
            "only the user's own untracked file is reported, never the bundle \
             ({}): {log}",
            working_copy.display()
        );
        let (ignored, _) = isolated_git(
            &mut log,
            working_copy,
            &[
                "status",
                "--porcelain",
                "--ignored",
                "--untracked-files=all",
            ],
        );
        let ignored: Vec<_> = ignored.lines().filter(|line| line.starts_with("!! ")).collect();
        assert!(
            !ignored.is_empty()
                && ignored.iter().all(|line| line.starts_with("!! .ah/diagnostics/")),
            "the evidence directory, and nothing else of .ah/, is ignored: {log}"
        );
        let (_, config_ignored) = isolated_git(
            &mut log,
            working_copy,
            &["check-ignore", "-q", ".ah/config.toml"],
        );
        assert!(!config_ignored, ".ah/config.toml is not ignored: {log}");
        // Adding everything stages nothing of the evidence directory.
        let (_, ok) = isolated_git(&mut log, working_copy, &["add", "-A"]);
        assert!(ok, "git add -A: {log}");
        let (staged, _) =
            isolated_git(&mut log, working_copy, &["diff", "--cached", "--name-only"]);
        assert_eq!(
            staged.lines().collect::<Vec<_>>(),
            vec![".ah/notes.toml"],
            "git add -A stages no evidence: {log}"
        );
    }
}

/// The ladder exhausting its extensions is the monitor's conclusion: the
/// diagnosis started at the deadline concludes — once — and every earlier
/// check only escalates.
#[test]
fn test_an_exhausted_ladder_concludes_once() {
    use ah_hang_diag::LadderEvent;

    let evidence = tempfile::tempdir().expect("evidence dir");
    let (mut monitor, mut ladder) = monitor_with_ladder(
        AntiHaltingConfig::default()
            .with_initial_timeout(Duration::from_millis(5))
            .with_progress_aware(false)
            .with_max_timeout_extensions(0)
            .with_evidence_dir(evidence.path()),
    );
    let sleeper = Sleeper::spawn();
    monitor.start_command(sleeper.pid(), "sleep 1000").expect("start");
    drain_ladder(&mut ladder);
    std::thread::sleep(Duration::from_millis(20));

    let results = check_until_decided(&mut monitor, Duration::from_secs(30));
    let last = results.last().expect("the deadline was acted on");
    assert_eq!(last.action, HangAction::Kill, "{results:?}");
    let conclusion = last.conclusion.clone().expect("the exhausted ladder concluded");
    assert!(conclusion.bundle_path.as_ref().is_some_and(|path| path.exists()));
    assert!(
        results[..results.len() - 1].iter().all(|r| r.conclusion.is_none()),
        "only the last check concludes: {results:?}"
    );

    let second = monitor.check_hang_conditions().expect("check").expect("still stuck");
    assert_eq!(second.action, HangAction::Kill);
    assert!(second.conclusion.is_none(), "a stall is concluded once");

    let events = drain_ladder(&mut ladder);
    assert_eq!(
        events.iter().filter(|event| event.is_conclusion()).count(),
        1,
        "{events:?}"
    );
    assert!(matches!(events.last(), Some(LadderEvent::Concluded(_))));
    assert!(
        events.iter().any(|event| matches!(
            event,
            LadderEvent::Escalating {
                step: ah_hang_diag::EscalationStep::DiagnosisStarted { .. },
                ..
            }
        )),
        "the engine's levels were relayed as escalation steps: {events:?}"
    );
}

/// Every monitor event is classified for the ladder, and only the
/// conclusion is a conclusion. Pins the exhaustive mapping a new variant must
/// pass through.
#[test]
fn test_every_monitor_event_is_classified_for_the_ladder() {
    use ah_hang_diag::{
        Classification, EscalationStep, HangEvidenceBundle, LadderEvent, StallConclusion,
        StallDelivery, StallSubject,
    };

    let escalating = [
        AntiHaltingEvent::diagnostic_started(1, 2),
        AntiHaltingEvent::diagnostic_complete(1, "INTR", 0.4, true),
        AntiHaltingEvent::timeout_extended(1, "output activity", 10, 3),
    ];
    for event in &escalating {
        assert!(
            matches!(
                event.ladder_event(),
                Some(LadderEvent::Escalating { pid: 1, .. })
            ),
            "{event:?} is an escalation step"
        );
    }
    assert_eq!(
        AntiHaltingEvent::diagnostic_started(1, 2).ladder_event(),
        Some(LadderEvent::Escalating {
            pid: 1,
            step: EscalationStep::DiagnosisStarted {
                level: ah_hang_diag::DiagnosticLevel::L2
            },
        })
    );

    let not_ladder = [
        AntiHaltingEvent::output_truncated(1, 5, 50, None),
        AntiHaltingEvent::feedback_generated("stuck", "Process stuck", true),
        AntiHaltingEvent::process_terminated(1, "timeout", Some(9)),
        AntiHaltingEvent::loop_detected("command_loop", 5, "git status"),
        AntiHaltingEvent::stall_detected("analysis_paralysis", 300),
        StallIncident::open("ses", "interactive").resume_confirmed(),
        AntiHaltingEvent::ProgressMonitoringStarted {
            pid: 1,
            command_id: "cmd-1".into(),
            timeout_secs: 30,
            timestamp_secs: 0,
        },
        // A stop serialized before command ids existed resolves nothing.
        AntiHaltingEvent::ProgressMonitoringStopped {
            pid: 1,
            command_id: String::new(),
            reason: "stopped".into(),
            timestamp_secs: 0,
        },
    ];
    for event in &not_ladder {
        assert_eq!(
            event.ladder_event(),
            None,
            "{event:?} is not a ladder event"
        );
    }

    let subject = StallSubject::new("cmd-1", 1);
    assert_eq!(
        AntiHaltingEvent::ProgressMonitoringStopped {
            pid: 1,
            command_id: "cmd-1".into(),
            reason: "stopped".into(),
            timestamp_secs: 0,
        }
        .ladder_event(),
        Some(LadderEvent::Resolved {
            subject: subject.clone()
        })
    );
    let conclusion = StallConclusion::from_bundle(
        subject,
        &HangEvidenceBundle::new(1, Classification::unknown()),
        None,
        Duration::ZERO,
        StallDelivery::Monitor,
    );
    let concluded = AntiHaltingEvent::StallConcluded {
        conclusion: conclusion.clone(),
        timestamp_secs: 0,
    };
    assert_eq!(concluded.event_type(), "stall_concluded");
    assert_eq!(
        concluded.ladder_event(),
        Some(LadderEvent::Concluded(conclusion.clone()))
    );
    // And the conclusion round-trips through the SSE serialization.
    let json = serde_json::to_string(&concluded).expect("serialize");
    let back: AntiHaltingEvent = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(back.ladder_event(), concluded.ladder_event());

    // A reminder (M11) restates the standing conclusion: its own ladder
    // outcome, never a second conclusion.
    let reminder = ah_hang_diag::StallReminder {
        diagnosis: conclusion,
        background_managed: false,
        reminder: 1,
        next_in: Duration::from_secs(120),
    };
    let reminded = AntiHaltingEvent::StallReminded {
        reminder: reminder.clone(),
        timestamp_secs: 0,
    };
    assert_eq!(reminded.event_type(), "stall_reminded");
    assert_eq!(reminded.pid(), Some(1));
    assert_eq!(
        reminded.ladder_event(),
        Some(LadderEvent::Reminded(reminder))
    );
    assert!(!reminded.ladder_event().is_some_and(|event| event.is_conclusion()));
    let json = serde_json::to_string(&reminded).expect("serialize");
    let back: AntiHaltingEvent = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(back.ladder_event(), reminded.ladder_event());
}

// ---------------------------------------------------------------------------
// The real diagnostic engine behind the deadline (Agent Notification Channel
// M10, phase 1)
// ---------------------------------------------------------------------------

/// Secret-shaped strings seeded into a stuck command's argv, environment and
/// output. None may survive into a persisted evidence bundle.
const ARGV_TOKEN: &str = "ghp_0123456789abcdefghijklmnopqrstuvwxyz";
const ARGV_PASSWORD: &str = "hunter2-from-argv";
const ENV_SECRET: &str = "sk-ant-api03-environment-secret-value";
const OUTPUT_KEY: &str = "AKIAIOSFODNN7EXAMPLE";

/// The minimum confidence `specs/Agent-Anti-Halting.md` § "macOS: confidence
/// by level" (and the fixture table for Linux) documents for each fixture's
/// category, and whether reaching that category needs the engine's L2
/// kernel stacks.
///
/// The last field matters only on Linux, where `/proc/<pid>/stack` is
/// readable only with `CAP_SYS_ADMIN`: a blocked fixture is still
/// classified from `/proc/<pid>/syscall` and `wchan` at L0/L1, but a busy
/// loop is in no syscall at all and only the stack-plus-CPU verdict names
/// it, so on a host without that capability its category is `Unknown` and
/// the bundle says why. See the gate in the test body.
const STUCK_FIXTURES: &[(
    &str,
    FixtureStdinKind,
    ah_hang_diag::BlockedCategory,
    f32,
    bool,
)] = &[
    (
        "hang_stdin_block",
        FixtureStdinKind::Pty,
        ah_hang_diag::BlockedCategory::Interactive,
        0.9,
        false,
    ),
    (
        "hang_deadlock",
        FixtureStdinKind::Null,
        ah_hang_diag::BlockedCategory::DeadlockOrContention,
        0.85,
        false,
    ),
    (
        "hang_busyloop_cpu",
        FixtureStdinKind::Null,
        ah_hang_diag::BlockedCategory::BusyLoop,
        0.9,
        true,
    ),
];

/// The highest confidence a busy-loop reading keeps when L2 could not
/// sample the stacks: it stays `Unknown` (`specs/Agent-Anti-Halting.md`
/// § "What a busy loop is"). See the gate in
/// `test_monitor_runs_real_hang_diagnostic_engine_on_stuck_process`.
const UNDECIDED_CONFIDENCE: f32 = 0.4;

/// `FixtureStdin` is not `const`-constructible from a table in another
/// crate's terms; this mirrors it.
#[derive(Debug, Clone, Copy)]
enum FixtureStdinKind {
    Pty,
    Null,
}

impl From<FixtureStdinKind> for ah_hang_diag_fixtures::FixtureStdin {
    fn from(kind: FixtureStdinKind) -> Self {
        match kind {
            FixtureStdinKind::Pty => Self::Pty,
            FixtureStdinKind::Null => Self::Null,
        }
    }
}

/// A real `ah-hang-diag-fixtures` binary stuck under the `AntiHaltingMonitor`
/// is diagnosed by the real `HangDiagnosticEngine` once its deadline passes:
/// the engine's levels reach the ladder only as escalation steps, the
/// category is classified with at least the platform's documented
/// confidence, and the stall is concluded once with a persisted evidence
/// bundle from which every seeded secret has been redacted.
///
/// @tag anti-halting
/// @tag agent-notification-channel
/// @spec specs/Agent-Anti-Halting.md
#[test]
fn test_monitor_runs_real_hang_diagnostic_engine_on_stuck_process() {
    use ah_hang_diag::{DiagnosticLevel, EscalationStep, HangEvidenceBundle, LadderEvent};
    use ah_hang_diag_fixtures::FixtureCommand;

    let mut log = TestLog::new("test_monitor_runs_real_hang_diagnostic_engine_on_stuck_process");
    for &(name, stdin, category, min_confidence, needs_stacks) in STUCK_FIXTURES {
        log.line(format!("=== {name}"));
        let fixture = FixtureCommand::new(name)
            .arg(format!("--token={ARGV_TOKEN}"))
            .arg("--password")
            .arg(ARGV_PASSWORD)
            .env("AH_FIXTURE_API_KEY", ENV_SECRET)
            .stdin(stdin.into())
            .spawn_ready(Duration::from_secs(15))
            .unwrap_or_else(|error| panic!("fixture {name}: {error} ({log})"));

        let evidence = tempfile::tempdir().expect("evidence dir");
        let (mut monitor, mut ladder) = monitor_with_ladder(
            AntiHaltingConfig::default()
                .with_initial_timeout(Duration::from_millis(200))
                .with_progress_aware(true)
                .with_max_timeout_extensions(2)
                .with_evidence_dir(evidence.path()),
        );
        monitor
            .start_command(fixture.pid(), format!("{name} --token={ARGV_TOKEN}"))
            .expect("start monitoring");
        monitor
            .process_output(format!("export AWS_ACCESS_KEY_ID={OUTPUT_KEY}\nPassword: ").as_bytes())
            .expect("output");
        drain_ladder(&mut ladder);
        std::thread::sleep(Duration::from_millis(250));

        let results = check_until_decided(&mut monitor, Duration::from_secs(30));
        let events = drain_ladder(&mut ladder);
        log.line(format!("results: {results:#?}\nladder: {events:#?}"));

        assert!(
            matches!(
                results.first().map(|r| &r.action),
                Some(HangAction::TriggerDiagnosis)
            ),
            "{name}: the deadline starts the engine: {log}"
        );
        let decided = results.last().unwrap_or_else(|| panic!("{name}: nothing decided: {log}"));
        assert_eq!(decided.action, HangAction::Kill, "{name}: {log}");
        let conclusion = decided
            .conclusion
            .clone()
            .unwrap_or_else(|| panic!("{name}: the engine's verdict was concluded: {log}"));
        // The engine's L2 reads kernel stacks from `/proc/<pid>/task/*/stack`.
        // The kernel creates those files for every process of this user and
        // refuses the read without CAP_SYS_ADMIN, so on an ordinary Linux
        // host `level2` reports itself unavailable and the category has to
        // come from L0/L1's `/proc/<pid>/syscall` and `wchan` alone. Those
        // still *name* every fixture's category here — what they cannot do
        // is raise a busy loop (which is in no syscall at all, so only L0's
        // CPU reading sees it) to the confidence the stacks would.
        //
        // Key the expectation to the SAME predicate the engine keys its
        // behaviour to, so this asserts something true on a capable host and
        // on a restricted one alike, without either guessing at the runner's
        // capability or dropping the assertion — the category is required
        // either way, and where the capability is missing the bundle must
        // also *say* L2 was unavailable.
        #[cfg(target_os = "linux")]
        let stacks_readable = ah_hang_diag::stack::linux::LinuxStackSampler::with_defaults()
            .can_sample(std::process::id());
        #[cfg(not(target_os = "linux"))]
        let stacks_readable = true;
        // A busy loop is concluded only on stacks that stay in one place, so
        // where they cannot be read the spin stays undecided, below
        // `UNDECIDED_CONFIDENCE`.
        let undecided = !stacks_readable && needs_stacks;
        let category = if undecided {
            log.line(format!(
                "{name}: /proc/<pid>/stack is unreadable here (no CAP_SYS_ADMIN), so L2 is \
                 degraded and the spin stays undecided"
            ));
            ah_hang_diag::BlockedCategory::Unknown
        } else {
            category
        };
        assert_eq!(conclusion.category, category, "{name}: {log}");

        // The engine ran level by level, and only the conclusion is one.
        let (conclusions, escalations): (Vec<_>, Vec<_>) =
            events.iter().partition(|event| event.is_conclusion());
        assert_eq!(
            conclusions.len(),
            1,
            "{name}: exactly one conclusion: {log}"
        );
        assert!(
            matches!(events.last(), Some(LadderEvent::Concluded(_))),
            "{name}: {log}"
        );
        assert!(
            escalations.iter().any(|event| matches!(
                event,
                LadderEvent::Escalating {
                    step: EscalationStep::DiagnosisStarted {
                        level: DiagnosticLevel::L0
                    },
                    ..
                }
            )),
            "{name}: L0 was relayed as an escalation step: {log}"
        );
        assert!(
            escalations.iter().all(|event| matches!(event, LadderEvent::Escalating { .. })),
            "{name}: {log}"
        );

        // The persisted bundle is the engine's, and is redacted.
        let path = conclusion
            .bundle_path
            .clone()
            .unwrap_or_else(|| panic!("{name}: the bundle was persisted: {log}"));
        let raw = std::fs::read_to_string(&path).expect("read the bundle");
        log.line(format!("bundle {}:\n{raw}", path.display()));
        let bundle: HangEvidenceBundle = serde_json::from_str(&raw).expect("parse the bundle");
        assert_eq!(bundle.classification.category, category, "{name}: {log}");
        if undecided {
            assert!(
                bundle.classification.confidence <= UNDECIDED_CONFIDENCE,
                "{name}: an undecided spin is at most {UNDECIDED_CONFIDENCE}: {} {log}",
                bundle.classification.confidence
            );
        } else {
            assert!(
                bundle.classification.confidence >= min_confidence,
                "{name}: confidence {} is below the documented {min_confidence}: {log}",
                bundle.classification.confidence
            );
        }
        assert_eq!(bundle.pid, fixture.pid(), "{name}: {log}");
        assert_eq!(
            bundle.platform.as_deref(),
            Some(std::env::consts::OS),
            "{name}: {log}"
        );
        assert!(
            bundle
                .levels
                .iter()
                .any(|level| level.level == DiagnosticLevel::L0 && level.outcome == "completed"),
            "{name}: {log}"
        );
        // Where the host cannot read kernel stacks, the bundle has to say
        // so: an `Unknown` with no recorded reason is a broken L2, not a
        // restricted host, and this is what tells the two apart.
        // Only for a fixture the ladder had to climb to L2 for: the others
        // stop early at L0/L1 with a confident, correct category, which is
        // the engine working as designed.
        if !stacks_readable && needs_stacks {
            assert!(
                bundle.levels.iter().any(|level| level.level == DiagnosticLevel::L2),
                "{name}: L2 is recorded in the bundle: {:?} {log}",
                bundle.levels
            );
            assert!(
                bundle.degraded
                    && bundle
                        .degradation_reasons
                        .iter()
                        .any(|note| note.contains("L2 unavailable")),
                "{name}: the bundle records why L2 could not sample: {:?} {log}",
                bundle.degradation_reasons
            );
        }
        assert!(
            bundle.process_tree.iter().any(|process| process.pid == fixture.pid()),
            "{name}: the process tree was captured: {log}"
        );
        assert!(
            bundle.output_sample.is_some(),
            "{name}: the command's output was sampled: {log}"
        );
        for secret in [ARGV_TOKEN, ARGV_PASSWORD, ENV_SECRET, OUTPUT_KEY] {
            assert!(
                !raw.contains(secret),
                "{name}: {secret:?} reached the persisted bundle: {log}"
            );
        }
        assert!(raw.contains("REDACTED"), "{name}: {log}");

        // Stopping the command resolves the conclusion.
        monitor.stop_command(None).expect("stop");
        assert_eq!(
            drain_ladder(&mut ladder),
            vec![LadderEvent::Resolved {
                subject: conclusion.subject.clone()
            }],
            "{name}: {log}"
        );
    }
}

/// A command doing work past its deadline is given more time, not
/// concluded: the engine's progress verdict becomes a deadline extension.
#[test]
fn test_a_progressing_command_gets_its_deadline_extended() {
    use ah_hang_diag::{EscalationStep, LadderEvent};
    use ah_hang_diag_fixtures::{FixtureCommand, FixtureStdin};

    let mut log = TestLog::new("test_a_progressing_command_gets_its_deadline_extended");
    let fixture = FixtureCommand::new("progress_download")
        .stdin(FixtureStdin::Null)
        .spawn_ready(Duration::from_secs(15))
        .unwrap_or_else(|error| panic!("fixture: {error}"));
    let evidence = tempfile::tempdir().expect("evidence dir");
    let (mut monitor, mut ladder) = monitor_with_ladder(
        AntiHaltingConfig::default()
            .with_initial_timeout(Duration::from_millis(100))
            .with_max_timeout_extensions(3)
            .with_evidence_dir(evidence.path()),
    );
    monitor.start_command(fixture.pid(), "curl -O big.bin").expect("start");
    drain_ladder(&mut ladder);

    // Progress, to the engine, is an observed file write
    // (`RecoveryAction::shows_progress`: a written file, or a clean exit).
    // `progress_download` signals READY *before* it creates its download
    // file, then writes 4 KiB every 50 ms, so `spawn_ready` returning means
    // nothing has been written yet. Sleeping 150 ms assumed a write had
    // landed by then; on a loaded x86_64-linux shard it had not, the engine's
    // verdict was "stalled", and the first decisive action -- the one
    // `check_until_decided` stops at -- was `Kill` (run 41657925477).
    //
    // So wait for the writing itself. Two increases in the file's length mean
    // the fixture is actively writing at the moment the check runs, which is
    // the precondition this test's name states and the only thing that makes
    // a progress verdict meaningful.
    let download = std::env::temp_dir()
        .join(format!("download_fixture_{}", fixture.pid()))
        .join("downloaded_file.bin");
    let writing = {
        let until = Instant::now() + Duration::from_secs(15);
        let mut last = 0u64;
        let mut increases = 0;
        loop {
            if let Ok(len) = std::fs::metadata(&download).map(|m| m.len()) {
                if len > last {
                    last = len;
                    increases += 1;
                }
            }
            if increases >= 2 {
                break true;
            }
            if Instant::now() >= until {
                break false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    assert!(
        writing,
        "the fixture must be writing before a progress verdict means anything: {}",
        download.display()
    );
    // Past the deadline, so the next check diagnoses rather than waits.
    std::thread::sleep(Duration::from_millis(150));

    let results = check_until_decided(&mut monitor, Duration::from_secs(20));
    let events = drain_ladder(&mut ladder);
    log.line(format!("{results:#?}\n{events:#?}"));
    assert!(
        matches!(
            results.last().map(|r| &r.action),
            Some(HangAction::ExtendDeadline(_))
        ),
        "a progressing command's deadline is extended, not concluded (last action {:?}): {log}",
        results.last().map(|r| &r.action)
    );
    assert!(results.iter().all(|r| r.conclusion.is_none()), "{log}");
    assert!(events.iter().all(|event| !event.is_conclusion()), "{log}");
    assert!(
        events.iter().any(|event| matches!(
            event,
            LadderEvent::Escalating {
                step: EscalationStep::DeadlineExtended { extension_count: 1 },
                ..
            }
        )),
        "{log}"
    );
    assert!(
        monitor.time_until_deadline().is_some(),
        "the deadline moved: {log}"
    );
}

/// A command whose process is gone when the deadline passes is not
/// concluded: there is no stall, and its end is on the way.
#[test]
fn test_a_vanished_process_is_not_concluded() {
    let evidence = tempfile::tempdir().expect("evidence dir");
    let (mut monitor, mut ladder) = monitor_with_ladder(
        AntiHaltingConfig::default()
            .with_initial_timeout(Duration::from_millis(300))
            .with_evidence_dir(evidence.path()),
    );
    let mut child = Command::new("true").spawn().expect("spawn true");
    let pid = child.id();
    let _ = child.wait();
    monitor.start_command(pid, "true").expect("start");
    std::thread::sleep(Duration::from_millis(350));

    let first = monitor.check_hang_conditions().expect("check").expect("past the deadline");
    assert_eq!(first.action, HangAction::TriggerDiagnosis);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut after = Vec::new();
    while monitor.diagnosis_in_flight() && Instant::now() < deadline {
        after.push(monitor.check_hang_conditions().expect("check"));
        std::thread::sleep(Duration::from_millis(10));
    }
    // The diagnosis found no process, concluded nothing, and re-armed the
    // deadline for a full timeout.
    assert!(!monitor.diagnosis_in_flight(), "{after:?}");
    assert!(after.iter().all(Option::is_none), "{after:?}");
    assert!(
        monitor
            .time_until_deadline()
            .is_some_and(|left| left > Duration::from_millis(100)),
        "the deadline was re-armed"
    );
    assert!(drain_ladder(&mut ladder).iter().all(|event| !event.is_conclusion()));
}

/// A process the engine cannot inspect at all is still concluded — with a
/// degraded bundle that says so — rather than silently never reported.
#[test]
fn test_an_uninspectable_process_concludes_with_a_degraded_bundle() {
    use ah_hang_diag::{BlockedCategory, EngineConfig, HangDiagnosticEngine, MockBackend};

    const PID: u32 = 4_000_123;
    let backend = MockBackend::new().with_process(PID, 1, "secretive").with_process_error(
        PID,
        ah_proc_inspect::InspectError::PermissionDenied("not ours".to_string()),
    );
    let engine = Arc::new(HangDiagnosticEngine::new(
        Arc::new(backend),
        EngineConfig::default(),
    ));
    let evidence = tempfile::tempdir().expect("evidence dir");
    let (forwarder, mut ladder) = LadderEventForwarder::channel();
    let mut monitor = AntiHaltingMonitor::with_engine(
        AntiHaltingConfig::default()
            .with_initial_timeout(Duration::from_millis(5))
            .with_evidence_dir(evidence.path()),
        engine,
    );
    monitor.set_event_emitter(Arc::new(forwarder));
    monitor.start_command(PID, "secretive --flag").expect("start");
    std::thread::sleep(Duration::from_millis(20));

    let results = check_until_decided(&mut monitor, Duration::from_secs(10));
    let conclusion = results
        .last()
        .and_then(|r| r.conclusion.clone())
        .unwrap_or_else(|| panic!("{results:?}"));
    assert_eq!(conclusion.category, BlockedCategory::Unknown);
    assert!(conclusion.degraded);
    let raw = std::fs::read_to_string(conclusion.bundle_path.expect("persisted")).expect("read");
    assert!(raw.contains("could not inspect"), "{raw}");
    assert_eq!(
        drain_ladder(&mut ladder).iter().filter(|e| e.is_conclusion()).count(),
        1
    );
}

/// A diagnosis that overruns its hard cap (a platform read that never
/// returns) is abandoned after a grace period, and the stall is concluded on
/// degraded evidence rather than never.
#[test]
fn test_an_overrunning_diagnosis_is_abandoned_and_concluded() {
    use ah_hang_diag::{
        BlockedCategory, DiagnosticLevel, EngineConfig, HangDiagnosticEngine, MockBackend,
        engine::LevelFindings,
    };

    const PID: u32 = 4_000_321;
    let backend = MockBackend::new().with_process(PID, 1, "wedged").with_overrunning_level(
        PID,
        DiagnosticLevel::L0,
        LevelFindings::default(),
        Duration::from_secs(60),
    );
    let engine = Arc::new(HangDiagnosticEngine::new(
        Arc::new(backend),
        EngineConfig::default().with_total_budget(Duration::from_millis(100)),
    ));
    let evidence = tempfile::tempdir().expect("evidence dir");
    let (forwarder, mut ladder) = LadderEventForwarder::channel();
    let mut monitor = AntiHaltingMonitor::with_engine(
        AntiHaltingConfig::default()
            .with_initial_timeout(Duration::from_millis(5))
            .with_evidence_dir(evidence.path()),
        engine,
    );
    monitor.set_event_emitter(Arc::new(forwarder));
    monitor.start_command(PID, "wedged").expect("start");
    std::thread::sleep(Duration::from_millis(20));

    let started = Instant::now();
    let results = check_until_decided(&mut monitor, Duration::from_secs(20));
    let conclusion = results
        .last()
        .and_then(|r| r.conclusion.clone())
        .unwrap_or_else(|| panic!("the stall was concluded: {results:?}"));
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "abandoned after budget + grace, not after the wedged level: {:?}",
        started.elapsed()
    );
    assert_eq!(conclusion.category, BlockedCategory::Unknown);
    assert!(conclusion.degraded);
    assert!(!monitor.diagnosis_in_flight());
    let raw = std::fs::read_to_string(conclusion.bundle_path.expect("persisted")).expect("read");
    assert!(raw.contains("did not finish"), "{raw}");
    assert_eq!(
        drain_ladder(&mut ladder).iter().filter(|e| e.is_conclusion()).count(),
        1
    );
}

/// `[anti_halting.diagnostics] store_artifacts = false` concludes the stall
/// without persisting a bundle.
#[test]
fn test_store_artifacts_disabled_concludes_without_a_bundle() {
    use ah_hang_diag::{Classification, HangEvidenceBundle};

    let evidence = tempfile::tempdir().expect("evidence dir");
    let diagnostics = DiagnosticsConfig {
        store_artifacts: false,
        ..DiagnosticsConfig::default()
    };
    let mut monitor = AntiHaltingMonitor::new(
        AntiHaltingConfig::default()
            .with_evidence_dir(evidence.path())
            .with_diagnostics(diagnostics),
    );
    monitor.start_command(7, "sleep 1000").expect("start");
    let conclusion = monitor
        .conclude_stall(HangEvidenceBundle::new(7, Classification::unknown()))
        .expect("conclude");
    assert!(conclusion.bundle_path.is_none());
    assert!(walk_files(evidence.path()).is_empty());
}

// ---------------------------------------------------------------------------
// `[anti_halting.process_timeouts]`: the delivery of each conclusion and the
// exponential-backoff reminders (Agent Notification Channel M11)
// ---------------------------------------------------------------------------

const PT_ORG: &str = "org-m11";
const PT_SESSION: &str = "ses_m11";

/// A real, migrated session queue armed the way a process running the monitor
/// arms it (class 1 only), with the production class-1 consumer publishing
/// into it.
struct SessionQueue {
    queue: ah_notification_routing::AgentEventQueue,
    channel: ah_notification_routing::AntiHaltingChannel,
    _store: ah_notification_routing::NotificationStore,
    _dir: tempfile::TempDir,
}

async fn session_queue() -> SessionQueue {
    use ah_notification_routing::{
        AdmissionAllowlist, AgentEventQueue, AgentSessionProgress, AntiHaltingChannel,
        NotificationStore, register_anti_halting_producer,
    };
    let dir = tempfile::tempdir().expect("queue dir");
    let store = NotificationStore::open_at_url(&format!(
        "sqlite:{}",
        dir.path().join("queue.sqlite").display()
    ))
    .await
    .expect("open and migrate the session queue");
    let mut allowlist = AdmissionAllowlist::new();
    register_anti_halting_producer(&mut allowlist);
    let queue = AgentEventQueue::new(store.pool().clone(), allowlist);
    let channel = AntiHaltingChannel::new(
        AgentSessionProgress::new(queue.clone(), "executor:m11"),
        PT_ORG,
        PT_SESSION,
        PT_SESSION,
    );
    SessionQueue {
        queue,
        channel,
        _store: store,
        _dir: dir,
    }
}

/// Hand every ladder event forwarded so far to the production consumer, the
/// way `AntiHaltingChannel::run` does, and return what it did with each.
async fn publish_pending(
    channel: &ah_notification_routing::AntiHaltingChannel,
    ladder: &mut tokio::sync::mpsc::UnboundedReceiver<ah_hang_diag::LadderEvent>,
) -> Vec<ah_notification_routing::LadderOutcome> {
    let mut outcomes = Vec::new();
    while let Ok(event) = ladder.try_recv() {
        outcomes.push(channel.observe(&event).await.expect("observe a ladder event"));
    }
    outcomes
}

/// A reader of the session's queue that keeps its position across reads —
/// what `ah agent notifications` does with `read_from` and its cursor.
#[derive(Default)]
struct LiveReader {
    cursor: ah_notification_routing::EventId,
}

impl LiveReader {
    async fn read(
        &mut self,
        queue: &ah_notification_routing::AgentEventQueue,
    ) -> Vec<ah_notification_routing::NotificationEvent> {
        let events = queue
            .read_from(PT_ORG, PT_SESSION, self.cursor)
            .await
            .expect("read the session's queue");
        if let Some(last) = events.last() {
            self.cursor = last.id;
        }
        events
    }
}

/// A diagnostic engine whose backend scripts `pid` as blocked on `category`
/// at L1 (confident enough to stop the ladder there), instantly.
fn scripted_engine(
    pid: u32,
    category: ah_hang_diag::BlockedCategory,
) -> Arc<ah_hang_diag::HangDiagnosticEngine> {
    use ah_hang_diag::engine::LevelFindings;
    use ah_hang_diag::{
        Classification, DiagnosticLevel, EngineConfig, HangDiagnosticEngine, MockBackend,
    };
    let backend = MockBackend::new().with_process(pid, 1, "npm").with_level(
        pid,
        DiagnosticLevel::L1,
        LevelFindings::classified(Classification::new(category, 0.95)),
        Duration::ZERO,
    );
    Arc::new(HangDiagnosticEngine::new(
        Arc::new(backend),
        EngineConfig::default(),
    ))
}

/// A monitor of `pid` on a scripted engine, whose ladder events go through the
/// production forwarder, concluding at the first check past a 5 ms deadline.
fn process_timeout_monitor(
    pid: u32,
    process_timeouts: ProcessTimeouts,
    evidence: &std::path::Path,
) -> (
    AntiHaltingMonitor,
    tokio::sync::mpsc::UnboundedReceiver<ah_hang_diag::LadderEvent>,
) {
    process_timeout_monitor_with_deadline(pid, process_timeouts, evidence, Duration::from_millis(5))
}

/// [`process_timeout_monitor`] whose ladder's deadline (`base_timeout`) is
/// `deadline`.
fn process_timeout_monitor_with_deadline(
    pid: u32,
    process_timeouts: ProcessTimeouts,
    evidence: &std::path::Path,
    deadline: Duration,
) -> (
    AntiHaltingMonitor,
    tokio::sync::mpsc::UnboundedReceiver<ah_hang_diag::LadderEvent>,
) {
    let (forwarder, ladder) = LadderEventForwarder::channel();
    let mut monitor = AntiHaltingMonitor::with_engine(
        AntiHaltingConfig::default()
            .with_initial_timeout(deadline)
            .with_max_timeout_extensions(0)
            .with_evidence_dir(evidence)
            .with_process_timeouts(process_timeouts),
        scripted_engine(pid, ah_hang_diag::BlockedCategory::Interactive),
    );
    monitor.set_event_emitter(Arc::new(forwarder));
    (monitor, ladder)
}

/// Check until a check returns a reminder (the first due check starts the
/// re-diagnosis on the engine's thread; a later one finds it finished).
fn check_until_reminded(
    monitor: &mut AntiHaltingMonitor,
    within: Duration,
) -> Option<ah_hang_diag::StallReminder> {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if let Some(reminder) = monitor
            .check_hang_conditions()
            .expect("check")
            .and_then(|result| result.reminder)
        {
            return Some(reminder);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    None
}

/// Phase 1 of `test_process_timeouts_mode_selects_monitor_vs_auto_background`
/// (M11): the delivery `[anti_halting.process_timeouts]` resolves for each
/// command, recorded on its conclusion, and the `monitor` path publishing a
/// class-1 event. The in-band (`auto_background`) takeover itself — synthetic
/// exit code 119 and `[AH-ANTI-HALT]` in the tool result — needs the M11
/// phase-2b detachment transport.
///
/// The resolution matrix: explicit `monitor` and `auto_background`; `auto`
/// against the capability record's answer for a **foreground** command —
/// Claude Code verified (its `Monitor` output waits for a foreground tool
/// call) → `auto_background`, a record whose agent acts during a foreground
/// command → `monitor`, an unverified version or an unknown agent →
/// `auto_background`; and a command launched in the background → `monitor`
/// whatever the mode, since no tool call waits on it.
#[tokio::test]
async fn test_process_timeouts_resolve_the_delivery_and_monitor_publishes() {
    use ah_hang_diag::{LadderEvent, StallDelivery};
    use ah_notification_routing::{LadderOutcome, NO_EVENT_SEEN, STALL_CONCLUDED};

    let mut log = TestLog::new("process_timeouts_resolve_the_delivery");
    let claude_code_verified = ForegroundDeliveryCapability {
        acts_during_foreground_command: false,
        basis: "claude_code 2.1.272: its Monitor output waits until a foreground tool call returns"
            .into(),
    };
    let acts_during_foreground = ForegroundDeliveryCapability {
        acts_during_foreground_command: true,
        basis: "a verified stream tool whose output reaches the agent during a foreground command"
            .into(),
    };
    let unverified_version = ForegroundDeliveryCapability {
        acts_during_foreground_command: false,
        basis: "claude_code reported version 2.1.139, outside its verified 2.1.140..=2.1.300"
            .into(),
    };
    let unknown_agent =
        ForegroundDeliveryCapability::unknown_agent("the recorded agent is unknown");
    let foreground = CommandLaunch::Foreground;
    let background = CommandLaunch::Background {
        evidence: "the agent reported its output file: /tmp/claude/tasks/b1.output".into(),
    };
    let policy = |mode: ProcessTimeoutMode| {
        ProcessTimeoutSettings {
            mode,
            ..ProcessTimeoutSettings::default()
        }
        .validated()
        .0
    };
    use ProcessTimeoutMode::{Auto, AutoBackground, Monitor};
    let in_band = (AutoBackground, StallDelivery::InBand);
    let on_queue = (Monitor, StallDelivery::Monitor);
    let cases: [(
        ProcessTimeoutMode,
        &CommandLaunch,
        &ForegroundDeliveryCapability,
        _,
    ); 14] = [
        // Explicit modes.
        (Monitor, &foreground, &claude_code_verified, on_queue),
        (Monitor, &background, &claude_code_verified, on_queue),
        (AutoBackground, &foreground, &claude_code_verified, in_band),
        (
            AutoBackground,
            &foreground,
            &acts_during_foreground,
            in_band,
        ),
        // `auto` against the capability record, foreground.
        (Auto, &foreground, &claude_code_verified, in_band),
        (Auto, &foreground, &acts_during_foreground, on_queue),
        (Auto, &foreground, &unverified_version, in_band),
        (Auto, &foreground, &unknown_agent, in_band),
        // Background-launched: always the queue.
        (Auto, &background, &claude_code_verified, on_queue),
        (Auto, &background, &unverified_version, on_queue),
        (Auto, &background, &unknown_agent, on_queue),
        (Auto, &background, &acts_during_foreground, on_queue),
        (AutoBackground, &background, &claude_code_verified, on_queue),
        (AutoBackground, &background, &unknown_agent, on_queue),
    ];
    for (mode, launch, capability, (expected_mode, expected_delivery)) in cases {
        let resolved = policy(mode).resolve(launch, capability);
        log.line(format!(
            "{mode} × {launch:?} × {}: {resolved:?}",
            capability.basis
        ));
        assert_eq!(
            (resolved.mode, resolved.delivery),
            (expected_mode, expected_delivery),
            "mode = {mode}, {launch:?}, {}: {log}",
            capability.basis
        );
        assert!(!resolved.reason.is_empty());
        if matches!(mode, Auto) && matches!(launch, CommandLaunch::Foreground) {
            assert!(
                resolved.reason.contains(&capability.basis),
                "an `auto` decision names the capability it rests on: {}",
                resolved.reason
            );
        }
    }

    // The resolved delivery is what the conclusion records, and the `monitor`
    // path reaches the queue as a class-1 event through the production
    // consumer while the in-band one adds nothing to it.
    let queue = session_queue().await;
    let evidence = tempfile::tempdir().expect("evidence dir");
    for (pid, capability, expected) in [
        (4_100_201, &acts_during_foreground, StallDelivery::Monitor),
        (4_100_202, &claude_code_verified, StallDelivery::InBand),
    ] {
        let resolved = policy(Auto).resolve(&foreground, capability);
        let (mut monitor, mut ladder) = process_timeout_monitor(pid, policy(Auto), evidence.path());
        monitor.set_stall_delivery(resolved.delivery);
        monitor.start_command(pid, "npm init").expect("start");
        std::thread::sleep(Duration::from_millis(20));
        let conclusion = check_until_decided(&mut monitor, Duration::from_secs(10))
            .last()
            .and_then(|result| result.conclusion.clone())
            .unwrap_or_else(|| panic!("pid {pid} is concluded: {log}"));
        assert_eq!(
            conclusion.delivery, expected,
            "pid {pid}: the conclusion records the delivery resolved for its command: {log}"
        );
        let mut forwarded = Vec::new();
        while let Ok(event) = ladder.try_recv() {
            forwarded.push(event);
        }
        let concluded = forwarded
            .iter()
            .find_map(|event| match event {
                LadderEvent::Concluded(conclusion) => Some(conclusion.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("the conclusion is forwarded: {forwarded:?}"));
        assert_eq!(concluded.delivery, expected, "{log}");
        let outcome = queue
            .channel
            .observe(&LadderEvent::Concluded(concluded))
            .await
            .expect("observe");
        log.line(format!("pid {pid}: {outcome:?}"));
        match expected {
            StallDelivery::Monitor => assert!(
                matches!(&outcome, LadderOutcome::Published(event)
                    if event.kind.as_str() == STALL_CONCLUDED
                        && event.summary.contains(&format!("pid {pid}"))),
                "{outcome:?} {log}"
            ),
            StallDelivery::InBand => {
                assert_eq!(outcome, LadderOutcome::DeliveredInBand, "{log}")
            }
        }
    }
    let events = queue.queue.read_from(PT_ORG, PT_SESSION, NO_EVENT_SEEN).await.expect("read");
    log.line(format!("queue: {events:#?}"));
    assert_eq!(
        events.len(),
        1,
        "only the `monitor` conclusion is on the queue: {log}"
    );
    assert!(events[0].summary.contains("pid 4100201"), "{log}");
    assert_eq!(events[0].trust, ah_notification_routing::Trust::Substrate);
}

/// `monitor` delivery's exponential backoff, on fake time: while a concluded
/// command stays alive, reminders follow the conclusion after 60 s, 2 m, 4 m,
/// 8 m, 16 m and then every 30 m (`min(initial_timeout ×
/// backoff_multiplier^k, max_notification_interval)`, the spec's defaults) —
/// none a second early. Each is a fresh re-diagnosis appended as one
/// `process.timeout` line that **replaces** the standing entry (`supersedes`
/// the conclusion, then each previous reminder) with the updated elapsed
/// time. A live reader (`ah agent notifications`'s cursor) gets each reminder once;
/// a late reader — streaming from the start, or draining as a hook does —
/// gets only the latest standing entry. When the command is killed, that
/// entry is retracted.
#[tokio::test]
async fn test_process_timeout_monitor_emits_exponential_backoff_notifications() {
    use ah_hang_diag::StallDelivery;
    use ah_notification_routing::{
        LadderOutcome, NO_EVENT_SEEN, PROCESS_TIMEOUT, RETRACTION_SOURCE, ReminderPublished,
        STALL_CONCLUDED,
    };

    const PID: u32 = 4_100_111;
    let mut log = TestLog::new("process_timeout_monitor_backoff");
    let queue = session_queue().await;
    let evidence = tempfile::tempdir().expect("evidence dir");
    let clock = ManualClock::new();
    let (mut monitor, mut ladder) = process_timeout_monitor(
        PID,
        ProcessTimeoutSettings {
            mode: ProcessTimeoutMode::Monitor,
            ..ProcessTimeoutSettings::default()
        }
        .validated()
        .0,
        evidence.path(),
    );
    monitor.set_clock(Arc::new(clock.clone()));
    monitor.set_stall_delivery(StallDelivery::Monitor);
    monitor.start_command(PID, "npm init").expect("start");
    std::thread::sleep(Duration::from_millis(20));

    let conclusion = check_until_decided(&mut monitor, Duration::from_secs(10))
        .last()
        .and_then(|result| result.conclusion.clone())
        .unwrap_or_else(|| panic!("the command is concluded: {log}"));
    publish_pending(&queue.channel, &mut ladder).await;
    let mut live = LiveReader::default();
    let first = live.read(&queue.queue).await;
    log.line(format!("conclusion line: {first:#?}"));
    assert_eq!(first.len(), 1, "{log}");
    assert_eq!(first[0].kind.as_str(), STALL_CONCLUDED, "{log}");
    let mut standing = first[0].id;
    let mut previous_bundle = conclusion.bundle_path.clone();

    let minutes = |m: u64| Duration::from_secs(60 * m);
    let intervals = [
        minutes(1),
        minutes(2),
        minutes(4),
        minutes(8),
        minutes(16),
        minutes(30),
        minutes(30),
    ];
    let mut since_conclusion = Duration::ZERO;
    for (k, interval) in intervals.iter().enumerate() {
        let number = u32::try_from(k + 1).expect("small");
        // A second before it is due: nothing is sent, nothing is started.
        clock.advance(*interval - Duration::from_secs(1));
        let early = monitor.check_hang_conditions().expect("check");
        assert!(
            early.as_ref().is_some_and(|result| result.reminder.is_none()),
            "reminder {number} is not sent before it is due: {early:?} {log}"
        );
        assert!(!monitor.diagnosis_in_flight(), "{log}");
        assert!(
            publish_pending(&queue.channel, &mut ladder).await.is_empty(),
            "{log}"
        );
        assert!(live.read(&queue.queue).await.is_empty(), "{log}");

        // Due: a fresh diagnosis, one reminder.
        clock.advance(Duration::from_secs(1));
        since_conclusion += *interval;
        let reminder = check_until_reminded(&mut monitor, Duration::from_secs(10))
            .unwrap_or_else(|| panic!("reminder {number} is sent when due: {log}"));
        log.line(format!("reminder {number}: {reminder:#?}"));
        assert_eq!(reminder.reminder, number, "{log}");
        assert_eq!(
            reminder.next_in,
            intervals.get(k + 1).copied().unwrap_or(minutes(30)),
            "the next interval: {log}"
        );
        assert_eq!(
            reminder.diagnosis.stalled_for,
            conclusion.stalled_for + since_conclusion,
            "the reminder states the updated elapsed time: {log}"
        );
        assert_eq!(reminder.diagnosis.subject, conclusion.subject, "{log}");
        assert_eq!(reminder.diagnosis.delivery, StallDelivery::Monitor);
        assert!(
            reminder.diagnosis.bundle_path.is_some()
                && reminder.diagnosis.bundle_path != previous_bundle
                && reminder.diagnosis.diagnosis_id != conclusion.diagnosis_id,
            "each reminder rests on a fresh, persisted diagnosis: {log}"
        );
        previous_bundle = reminder.diagnosis.bundle_path.clone();

        // The re-diagnosis's levels are escalation steps (published as
        // nothing); the reminder is the one outcome that publishes.
        let outcomes: Vec<LadderOutcome> = publish_pending(&queue.channel, &mut ladder)
            .await
            .into_iter()
            .filter(|outcome| *outcome != LadderOutcome::Escalation)
            .collect();
        assert!(
            matches!(
                outcomes.as_slice(),
                [LadderOutcome::Reminded(ReminderPublished::Replaced(replaced))]
                    if replaced.replaced.id == standing
            ),
            "the reminder replaces the standing entry {standing}: {outcomes:?} {log}"
        );
        let lines = live.read(&queue.queue).await;
        log.line(format!("live reader after reminder {number}: {lines:#?}"));
        assert_eq!(
            lines.len(),
            1,
            "one line per reminder for a live reader: {log}"
        );
        let line = &lines[0];
        assert_eq!(line.kind.as_str(), PROCESS_TIMEOUT, "{log}");
        assert_eq!(
            line.supersedes,
            Some(standing),
            "it withdraws the entry it replaces: {log}"
        );
        assert!(!line.retracted, "{log}");
        assert!(
            line.summary.contains(&format!("reminder {number},"))
                && line.summary.contains(&format!("pid {PID}")),
            "{}: {log}",
            line.summary
        );
        let bundle = reminder.diagnosis.bundle_path.as_ref().expect("persisted");
        assert_eq!(
            line.follow_up.as_deref(),
            Some(format!("ah agent evidence show {}", bundle.display()).as_str()),
            "{log}"
        );
        standing = line.id;
    }

    // A reader attaching now is handed only the latest standing entry — by
    // `ah agent notifications` from the start, and by a hook's first drain alike.
    let late = queue.queue.read_from(PT_ORG, PT_SESSION, NO_EVENT_SEEN).await.expect("read");
    log.line(format!("late reader: {late:#?}"));
    assert_eq!(
        late.len(),
        1,
        "a late reader sees only the latest entry: {log}"
    );
    assert_eq!(late[0].id, standing, "{log}");
    assert_eq!(late[0].kind.as_str(), PROCESS_TIMEOUT, "{log}");
    assert!(!late[0].retracted, "{log}");
    let drained = queue
        .queue
        .drain_for_reader(PT_ORG, PT_SESSION, "late-hook", 100)
        .await
        .expect("drain");
    assert_eq!(drained.events, late, "{log}");
    assert_eq!(drained.remaining, 0, "{log}");

    // The process is killed: its end retracts the standing reminder, and no
    // reminder follows.
    monitor.stop_command(None).expect("stop");
    let outcomes = publish_pending(&queue.channel, &mut ladder).await;
    assert!(
        matches!(
            outcomes.as_slice(),
            [LadderOutcome::Retracted(retraction)] if retraction.superseded.id == standing
        ),
        "{outcomes:?} {log}"
    );
    let lines = live.read(&queue.queue).await;
    log.line(format!("live reader after the kill: {lines:#?}"));
    assert_eq!(lines.len(), 1, "{log}");
    assert_eq!(lines[0].supersedes, Some(standing), "{log}");
    assert_eq!(lines[0].source, RETRACTION_SOURCE, "{log}");
    let after = queue.queue.read_from(PT_ORG, PT_SESSION, NO_EVENT_SEEN).await.expect("read");
    assert_eq!(
        after.len(),
        2,
        "the withdrawn entry and its retraction: {after:#?} {log}"
    );
    assert!(after[0].retracted && after[0].id == standing, "{log}");
    assert_eq!(after[1].supersedes, Some(standing), "{log}");
    clock.advance(minutes(60));
    assert!(
        monitor.check_hang_conditions().is_err(),
        "nothing is monitored any more"
    );
    assert!(
        publish_pending(&queue.channel, &mut ladder).await.is_empty(),
        "{log}"
    );
}

/// `[anti_halting.process_timeouts] initial_timeout` paces the reminders, never
/// the conclusion (`specs/Agent-Anti-Halting.md` § "Process Timeout Delivery
/// and Periodic Backoff"): with a 1 ms `initial_timeout` and the ladder's
/// deadline (`base_timeout`) ten minutes away, nothing is concluded or
/// reminded however far the reminder clock moves; with a 5 ms deadline and an
/// hour's `initial_timeout`, the stall is concluded at the deadline and its
/// first reminder is due an hour after the conclusion.
#[test]
fn test_initial_timeout_paces_reminders_not_the_conclusion() {
    let evidence = tempfile::tempdir().expect("evidence dir");
    let policy = |initial: &str| {
        let mut settings = ProcessTimeoutSettings::default();
        settings.apply_override("initial_timeout", initial).expect("a duration");
        settings.validated().0
    };

    // A short reminder interval does not bring the conclusion forward.
    const EARLY: u32 = 4_100_301;
    let clock = ManualClock::new();
    let (mut far, mut ladder) = process_timeout_monitor_with_deadline(
        EARLY,
        policy("1ms"),
        evidence.path(),
        Duration::from_secs(600),
    );
    far.set_clock(Arc::new(clock.clone()));
    far.start_command(EARLY, "npm init").expect("start");
    // Real time past the 1 ms interval too: the deadline is the ladder's.
    std::thread::sleep(Duration::from_millis(20));
    for _ in 0..5 {
        clock.advance(Duration::from_secs(3600));
        assert!(
            far.check_hang_conditions().expect("check").is_none(),
            "nothing happens before the ladder's deadline"
        );
    }
    assert!(far.concluded().is_none());
    assert_eq!(far.reminders_sent(), None);
    assert!(drain_ladder(&mut ladder).is_empty());

    // A long reminder interval does not delay it either.
    const LATE: u32 = 4_100_302;
    let clock = ManualClock::new();
    let (mut monitor, _ladder) = process_timeout_monitor(LATE, policy("1h"), evidence.path());
    monitor.set_clock(Arc::new(clock.clone()));
    monitor.start_command(LATE, "npm init").expect("start");
    std::thread::sleep(Duration::from_millis(20));
    let concluded_at = clock.now();
    let conclusion = check_until_decided(&mut monitor, Duration::from_secs(10))
        .last()
        .and_then(|result| result.conclusion.clone());
    assert!(
        conclusion.is_some(),
        "the stall is concluded at the 5 ms deadline"
    );
    assert_eq!(
        monitor.next_reminder_due(),
        Some(concluded_at + Duration::from_secs(3600)),
        "the first reminder is due initial_timeout after the conclusion"
    );
}

/// Agent Notification Channel M11 phase 2a — the parts of `auto_background`
/// that exist before the detachment transport (phase 2b).
///
/// Beside phase 1's resolution matrix
/// ([`test_process_timeouts_resolve_the_delivery_and_monitor_publishes`]): a
/// command resolved to `monitor` publishes one class-1 `stall.concluded` to the
/// queue and takes nothing over, while for a command resolved to
/// `auto_background` the `[AH-ANTI-HALT]` block a transport would return as its
/// tool output is rendered (synthetic exit code 119, the interaction commands)
/// and a real process tree handed to the
/// [`ah_background_proc::BackgroundProcessManager`] is contained and reaped at
/// session end.
///
/// This is **not** the milestone's
/// `test_process_timeouts_mode_selects_monitor_vs_auto_background`: nothing
/// here detaches a command from a parent waiting on it, because no transport
/// can yet (`ah_agents`' `CommandTakeover` seam has no implementation until
/// phase 2b). That test, which must show a real command's waiting parent
/// released with exit 119 and the block while the tree keeps running, is
/// written with the transport.
///
/// Unix-only: process-tree containment (and `ah-test-process-tree`) exist only
/// there.
#[cfg(unix)]
#[tokio::test]
async fn test_auto_background_block_and_containment_without_a_transport() {
    use ah_background_proc::{AntiHaltBlock, BackgroundProcessManager, SYNTHETIC_EXIT_CODE};
    use ah_hang_diag::{LadderEvent, StallDelivery};
    use ah_notification_routing::{LadderOutcome, NO_EVENT_SEEN, STALL_CONCLUDED};
    use ah_test_process_tree::ProcessTree;

    let mut log = TestLog::new("auto_background_block_and_containment_without_a_transport");

    // --- The selection matrix: monitor vs auto_background. ---
    let claude_code_verified = ForegroundDeliveryCapability {
        acts_during_foreground_command: false,
        basis: "claude_code 2.1.272: its Monitor output waits for a foreground tool call".into(),
    };
    let acts_during_foreground = ForegroundDeliveryCapability {
        acts_during_foreground_command: true,
        basis: "a verified stream tool that reaches the agent during a foreground command".into(),
    };
    let foreground = CommandLaunch::Foreground;
    let background = CommandLaunch::Background {
        evidence: "the agent reported it left running".into(),
    };
    use ProcessTimeoutMode::{Auto, AutoBackground, Monitor};
    let policy = |mode: ProcessTimeoutMode| {
        ProcessTimeoutSettings {
            mode,
            ..ProcessTimeoutSettings::default()
        }
        .validated()
        .0
    };
    let cases: [(
        ProcessTimeoutMode,
        &CommandLaunch,
        &ForegroundDeliveryCapability,
        StallDelivery,
    ); 6] = [
        (
            Monitor,
            &foreground,
            &claude_code_verified,
            StallDelivery::Monitor,
        ),
        (
            AutoBackground,
            &foreground,
            &claude_code_verified,
            StallDelivery::InBand,
        ),
        (
            Auto,
            &foreground,
            &claude_code_verified,
            StallDelivery::InBand,
        ),
        (
            Auto,
            &foreground,
            &acts_during_foreground,
            StallDelivery::Monitor,
        ),
        (
            AutoBackground,
            &background,
            &claude_code_verified,
            StallDelivery::Monitor,
        ),
        (
            Auto,
            &background,
            &claude_code_verified,
            StallDelivery::Monitor,
        ),
    ];
    for (mode, launch, capability, expected) in cases {
        let resolved = policy(mode).resolve(launch, capability);
        log.line(format!("{mode} × {launch:?}: {resolved:?}"));
        assert_eq!(
            resolved.delivery, expected,
            "mode {mode}, {launch:?}: {log}"
        );
    }

    // --- The `monitor` half: one class-1 conclusion on a real queue, no takeover. ---
    let queue = session_queue().await;
    let evidence = tempfile::tempdir().expect("evidence dir");
    let monitor_pid = 4_200_001;
    let (mut monitor, mut ladder) =
        process_timeout_monitor(monitor_pid, policy(Monitor), evidence.path());
    monitor.set_stall_delivery(StallDelivery::Monitor);
    monitor.start_command(monitor_pid, "pytest -x").expect("start");
    std::thread::sleep(Duration::from_millis(20));
    let monitor_conclusion = check_until_decided(&mut monitor, Duration::from_secs(10))
        .last()
        .and_then(|result| result.conclusion.clone())
        .unwrap_or_else(|| panic!("the monitor command is concluded: {log}"));
    assert_eq!(monitor_conclusion.delivery, StallDelivery::Monitor, "{log}");
    let mut forwarded = Vec::new();
    while let Ok(event) = ladder.try_recv() {
        forwarded.push(event);
    }
    let concluded = forwarded
        .iter()
        .find_map(|event| match event {
            LadderEvent::Concluded(conclusion) => Some(conclusion.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("the conclusion is forwarded: {forwarded:?}"));
    let outcome = queue
        .channel
        .observe(&LadderEvent::Concluded(concluded))
        .await
        .expect("observe");
    assert!(
        matches!(&outcome, LadderOutcome::Published(event)
            if event.kind.as_str() == STALL_CONCLUDED),
        "the monitor conclusion publishes to the queue: {outcome:?} {log}"
    );

    // --- The `auto_background` half: the [AH-ANTI-HALT] block (synthetic ---
    // exit 119) and a real tree handed to the manager, contained and reaped. ---
    let auto_resolved = policy(Auto).resolve(&foreground, &claude_code_verified);
    assert_eq!(auto_resolved.delivery, StallDelivery::InBand, "{log}");
    assert_eq!(auto_resolved.mode, AutoBackground, "{log}");

    let mut tree = ProcessTree::new("mode_selects_auto_background");
    let child = tree
        .spawn(std::process::Command::new("/bin/sh").args(["-c", "sleep 100000"]))
        .expect("spawn a real foreground command");
    let pid = child.id();

    // The tool output a phase-2b transport returns to the agent.
    let block = AntiHaltBlock {
        command: "sh -c 'sleep 100000'".to_string(),
        command_id: format!("cmd-{pid}"),
        pid,
        classification: "interactive".to_string(),
        confidence: Some(0.95),
        last_output: vec!["(waiting)".to_string()],
        auto_terminate_in: Duration::from_secs(5 * 60),
        alternatives: vec!["Run non-interactively: add --yes".to_string()],
        show_alternatives: true,
        // The tree above has no terminal (a bare `sh -c 'sleep …'`).
        on_pseudo_terminal: false,
    };
    let rendered = block.render();
    log.line(&rendered);
    assert_eq!(
        SYNTHETIC_EXIT_CODE, 119,
        "the synthetic exit code is 119: {log}"
    );
    assert!(rendered.starts_with("[AH-ANTI-HALT]"), "{log}");
    assert!(
        rendered
            .contains("Exit code: 119 (detached - still running, not a failure; do not re-run)"),
        "{log}"
    );
    assert!(rendered.contains(&format!("PID: {pid}")), "{log}");
    assert!(
        rendered.contains("CLASSIFICATION: interactive (confidence: 95%)"),
        "{log}"
    );
    assert!(
        rendered.contains(&format!("ah agent pty-snapshot cmd-{pid}")),
        "{log}"
    );
    assert!(
        rendered.contains(&format!("ah agent send-keys cmd-{pid}")),
        "{log}"
    );
    assert!(
        rendered.contains(&format!("ah agent kill cmd-{pid}")),
        "{log}"
    );

    // Handed to the manager (as a transport's surviving tree would be), the
    // real process keeps running, contained by it.
    let mut manager = BackgroundProcessManager::default();
    let id = manager
        .take_over(pid, block.command.clone(), None)
        .expect("take the hung tree over");
    assert_eq!(manager.taken_over_count(), 1, "the tree is managed: {log}");
    assert!(manager.is_taken_over(id), "{log}");

    // Session end terminates the taken-over tree.
    let survivors = manager.terminate_all();
    assert!(
        survivors.is_empty(),
        "session end terminates it: {survivors:?} {log}"
    );
    // Read from the process table, not through a `ps` subprocess: a `ps` that
    // cannot be run is no evidence of death, and this assertion would then
    // hold without checking anything (`ah_test_process_tree::state`).
    let gone = {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if ah_test_process_tree::pid_terminated(pid) {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    };
    assert!(
        gone,
        "the taken-over process must be killed at session end: {log}"
    );

    // Nothing but the monitor conclusion ever reached the queue.
    let events = queue.queue.read_from(PT_ORG, PT_SESSION, NO_EVENT_SEEN).await.expect("read");
    assert_eq!(
        events.len(),
        1,
        "only the monitor conclusion is on the queue: {events:#?} {log}"
    );
}

/// A scripted engine whose L1 sees `pid` executing with system calls, which a
/// progress-aware diagnosis reports as progress, with no progress window to
/// wait out. A diagnosis that is not progress-aware runs the whole (scripted,
/// instant) ladder instead and concludes on what it found.
fn progressing_engine(pid: u32) -> Arc<ah_hang_diag::HangDiagnosticEngine> {
    use ah_hang_diag::engine::LevelFindings;
    use ah_hang_diag::{DiagnosticLevel, EngineConfig, HangDiagnosticEngine, MockBackend};
    let backend = MockBackend::new().with_process(pid, 1, "cargo").with_level(
        pid,
        DiagnosticLevel::L1,
        LevelFindings {
            active: true,
            ..LevelFindings::default()
        },
        Duration::ZERO,
    );
    let config = EngineConfig {
        progress_window: Duration::ZERO,
        // The scripted process is not real: never probe it.
        capture_runtime_dumps: false,
        ..EngineConfig::default()
    };
    Arc::new(HangDiagnosticEngine::new(Arc::new(backend), config))
}

/// The evidence bundle a conclusion persisted, as stored.
fn persisted_bundle(conclusion: &ah_hang_diag::StallConclusion) -> String {
    let path = conclusion.bundle_path.as_ref().expect("the bundle was persisted");
    std::fs::read_to_string(path).expect("read the persisted bundle")
}

/// The monitor answers with the configuration it was built with and the
/// command it watches, as the command is started, renamed and stopped.
#[test]
fn test_monitor_reports_its_configuration_and_its_command() {
    let mut monitor = AntiHaltingMonitor::new(
        AntiHaltingConfig::default()
            .with_initial_timeout(Duration::from_secs(42))
            .with_max_timeout_extensions(7),
    );
    assert_eq!(monitor.config().initial_timeout, Duration::from_secs(42));
    assert_eq!(monitor.config().max_timeout_extensions, 7);

    assert_eq!(monitor.active_command(), None);
    monitor.start_command(4_100_401, "npm install").expect("start");
    assert_eq!(monitor.active_command(), Some("npm install"));
    monitor.update_command("npm install --verbose").expect("update");
    assert_eq!(monitor.active_command(), Some("npm install --verbose"));
    monitor.stop_command(Some(0)).expect("stop");
    assert_eq!(monitor.active_command(), None);
}

/// A command that shows progress past its deadline is given the configured
/// extension from then on: the checks that follow find its deadline ahead
/// and start no diagnosis.
#[test]
fn test_an_extended_deadline_holds_off_the_next_diagnosis() {
    const PID: u32 = 4_100_402;
    const EXTENSION: Duration = Duration::from_secs(600);
    let mut log = TestLog::new("test_an_extended_deadline_holds_off_the_next_diagnosis");
    let evidence = tempfile::tempdir().expect("evidence dir");
    let mut monitor = AntiHaltingMonitor::with_engine(
        AntiHaltingConfig::default()
            .with_initial_timeout(Duration::from_millis(5))
            .with_progress_aware(true)
            .with_max_timeout_extensions(3)
            .with_extension_increment(EXTENSION)
            .with_evidence_dir(evidence.path()),
        progressing_engine(PID),
    );
    monitor.start_command(PID, "cargo build").expect("start");
    std::thread::sleep(Duration::from_millis(20));

    let results = check_until_decided(&mut monitor, Duration::from_secs(10));
    log.line(format!("{results:#?}"));
    let decided = results.last().expect("the command passed its deadline");
    assert_eq!(
        decided.action,
        HangAction::ExtendDeadline(EXTENSION),
        "{log}"
    );
    assert!(decided.conclusion.is_none(), "{log}");

    for _ in 0..3 {
        let check = monitor.check_hang_conditions().expect("check");
        log.line(format!("after the extension: {check:?}"));
        assert!(check.is_none(), "the extended deadline is ahead {log}");
        assert!(!monitor.diagnosis_in_flight(), "{log}");
    }
    assert!(monitor.concluded().is_none(), "{log}");
}

/// A monitor configured without progress awareness never trades a stall for
/// an extension, however busy the command looks: its first diagnosis runs the
/// whole ladder and concludes — and, having extended nothing, says nothing
/// about extensions.
#[test]
fn test_progress_awareness_turned_off_concludes_at_the_first_deadline() {
    const PID: u32 = 4_100_403;
    let mut log =
        TestLog::new("test_progress_awareness_turned_off_concludes_at_the_first_deadline");
    let evidence = tempfile::tempdir().expect("evidence dir");
    let mut monitor = AntiHaltingMonitor::with_engine(
        AntiHaltingConfig::default()
            .with_initial_timeout(Duration::from_millis(5))
            .with_progress_aware(false)
            .with_max_timeout_extensions(3)
            .with_evidence_dir(evidence.path()),
        progressing_engine(PID),
    );
    monitor.start_command(PID, "cargo build").expect("start");
    std::thread::sleep(Duration::from_millis(20));

    let results = check_until_decided(&mut monitor, Duration::from_secs(10));
    log.line(format!("{results:#?}"));
    let conclusion = results
        .last()
        .and_then(|result| result.conclusion.clone())
        .unwrap_or_else(|| panic!("the first diagnosis concludes {log}"));
    assert_eq!(monitor.concluded(), Some(&conclusion), "{log}");
    let stored = persisted_bundle(&conclusion);
    log.line(&stored);
    assert!(
        !stored.contains("deadline extended"),
        "no extension was allowed, so none is reported {log}"
    );
}

/// Once the configured extensions are used up, the next diagnosis runs the
/// whole ladder and concludes, and the conclusion's evidence says the
/// deadline was extended to the maximum without the command completing.
#[test]
fn test_a_stall_concluded_after_the_last_extension_says_so() {
    const PID: u32 = 4_100_404;
    let mut log = TestLog::new("test_a_stall_concluded_after_the_last_extension_says_so");
    let evidence = tempfile::tempdir().expect("evidence dir");
    let mut monitor = AntiHaltingMonitor::with_engine(
        AntiHaltingConfig::default()
            .with_initial_timeout(Duration::from_millis(5))
            .with_progress_aware(true)
            .with_max_timeout_extensions(1)
            .with_extension_increment(Duration::from_millis(5))
            .with_evidence_dir(evidence.path()),
        progressing_engine(PID),
    );
    monitor.start_command(PID, "cargo build").expect("start");
    std::thread::sleep(Duration::from_millis(20));

    let extended = check_until_decided(&mut monitor, Duration::from_secs(10));
    log.line(format!("{extended:#?}"));
    assert!(
        matches!(
            extended.last().map(|result| &result.action),
            Some(HangAction::ExtendDeadline(_))
        ),
        "the first diagnosis sees progress {log}"
    );
    let concluded = check_until_decided(&mut monitor, Duration::from_secs(10));
    log.line(format!("{concluded:#?}"));
    let conclusion = concluded
        .last()
        .and_then(|result| result.conclusion.clone())
        .unwrap_or_else(|| panic!("the extensions are used up: the stall is concluded {log}"));
    let stored = persisted_bundle(&conclusion);
    log.line(&stored);
    assert!(
        stored.contains("deadline extended 1 time(s), the configured maximum"),
        "{log}"
    );
}

/// A stall concluded at a prompt quotes the prompt: the engine is given the
/// command's own last output, and the monitor then answers with the
/// conclusion it reached.
#[test]
fn test_a_stall_concluded_at_a_prompt_quotes_the_commands_output() {
    const PID: u32 = 4_100_405;
    let mut log = TestLog::new("test_a_stall_concluded_at_a_prompt_quotes_the_commands_output");
    let evidence = tempfile::tempdir().expect("evidence dir");
    let mut monitor = AntiHaltingMonitor::with_engine(
        AntiHaltingConfig::default()
            .with_initial_timeout(Duration::from_millis(5))
            .with_max_timeout_extensions(0)
            .with_evidence_dir(evidence.path()),
        scripted_engine(PID, ah_hang_diag::BlockedCategory::Interactive),
    );
    monitor.start_command(PID, "npm init").expect("start");
    monitor
        .process_output(b"About to write package.json\nIs this OK? (y/N) ")
        .expect("output");
    std::thread::sleep(Duration::from_millis(20));
    assert!(monitor.concluded().is_none());

    let results = check_until_decided(&mut monitor, Duration::from_secs(10));
    log.line(format!("{results:#?}"));
    let conclusion = results
        .last()
        .and_then(|result| result.conclusion.clone())
        .unwrap_or_else(|| panic!("the stall is concluded {log}"));
    assert_eq!(monitor.concluded(), Some(&conclusion), "{log}");
    let stored = persisted_bundle(&conclusion);
    log.line(&stored);
    assert!(
        stored.contains("the last output looks like a prompt")
            && stored.contains("Is this OK? (y/N)"),
        "{log}"
    );
}

/// Stopping a command cancels the diagnosis running for it: the engine's
/// thread lets go of the engine promptly instead of finishing a level that
/// would otherwise keep it for two minutes.
#[test]
fn test_stopping_a_command_cancels_its_diagnosis() {
    use ah_hang_diag::engine::LevelFindings;
    use ah_hang_diag::{
        BlockedCategory, Classification, DiagnosticLevel, EngineConfig, HangDiagnosticEngine,
        MockBackend,
    };
    const PID: u32 = 4_100_406;
    let backend = MockBackend::new().with_process(PID, 1, "npm").with_level(
        PID,
        DiagnosticLevel::L2,
        LevelFindings::classified(Classification::new(BlockedCategory::Interactive, 0.95)),
        Duration::from_secs(120),
    );
    let engine_config = EngineConfig {
        total_budget: Duration::from_secs(600),
        level_budgets: [Duration::from_secs(600); 4],
        // The scripted process is not real: never probe it.
        capture_runtime_dumps: false,
        ..EngineConfig::default()
    };
    let engine = Arc::new(HangDiagnosticEngine::new(Arc::new(backend), engine_config));
    let evidence = tempfile::tempdir().expect("evidence dir");
    let mut monitor = AntiHaltingMonitor::with_engine(
        AntiHaltingConfig::default()
            .with_initial_timeout(Duration::from_millis(5))
            .with_max_timeout_extensions(0)
            .with_evidence_dir(evidence.path()),
        Arc::clone(&engine),
    );
    monitor.start_command(PID, "npm init").expect("start");
    std::thread::sleep(Duration::from_millis(20));
    let started = monitor.check_hang_conditions().expect("check");
    assert_eq!(
        started.map(|result| result.action),
        Some(HangAction::TriggerDiagnosis)
    );
    assert!(monitor.diagnosis_in_flight());
    assert_eq!(
        Arc::strong_count(&engine),
        3,
        "the diagnosis thread holds the engine"
    );

    monitor.stop_command(None).expect("stop");
    let deadline = Instant::now() + Duration::from_secs(30);
    while Arc::strong_count(&engine) > 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        Arc::strong_count(&engine),
        2,
        "the cancelled diagnosis ended and let go of the engine"
    );
}

/// One event logged inside [`capture_logs`]: its level and its fields, the
/// message among them as `message`.
#[derive(Debug, Clone)]
pub(super) struct LoggedEvent {
    pub(super) level: tracing::Level,
    pub(super) fields: std::collections::BTreeMap<&'static str, String>,
}

impl LoggedEvent {
    /// The value of the field `name`, if the event has one.
    pub(super) fn field(&self, name: &str) -> Option<&str> {
        self.fields.get(name).map(String::as_str)
    }
}

/// A `tracing` subscriber that keeps every event it is given.
struct LogCapture {
    events: Arc<std::sync::Mutex<Vec<LoggedEvent>>>,
}

impl tracing::Subscriber for LogCapture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        struct Fields(std::collections::BTreeMap<&'static str, String>);
        impl tracing::field::Visit for Fields {
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.0.insert(field.name(), value.to_string());
            }

            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.insert(field.name(), format!("{value:?}"));
            }
        }
        let mut fields = Fields(std::collections::BTreeMap::new());
        event.record(&mut fields);
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(LoggedEvent {
                level: *event.metadata().level(),
                fields: fields.0,
            });
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

/// Run `body` with a `tracing` subscriber of its own as this thread's
/// default, and return every event it logged, in order.
pub(super) fn capture_logs(body: impl FnOnce()) -> Vec<LoggedEvent> {
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let capture = LogCapture {
        events: Arc::clone(&events),
    };
    tracing::subscriber::with_default(capture, body);
    let logged = events.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    logged
}

/// The behavioural checks need ticking only while something can still change
/// with time alone: a stall standing, or an agent active within the warning
/// timeout. With no activity yet, with the agent quiet for longer than that,
/// or with stall detection off, they are decided.
#[test]
fn test_behavioural_checks_need_time_only_while_the_agent_was_recently_active() {
    let mut config = AntiHaltingConfig::default().with_stall_detection(true);
    config.behaviour.stall_warning_timeout = Duration::from_secs(3600);

    let mut monitor = AntiHaltingMonitor::new(config.clone());
    assert!(!monitor.checks_need_time(), "no activity yet");
    monitor.record_file_read("README.md");
    assert!(
        monitor.checks_need_time(),
        "the agent was active a moment ago"
    );
    monitor.reset_stall_baseline();
    assert!(
        !monitor.checks_need_time(),
        "a fresh baseline has no activity"
    );

    let mut quiet = config.clone();
    quiet.behaviour.stall_warning_timeout = Duration::from_millis(10);
    let mut monitor = AntiHaltingMonitor::new(quiet);
    monitor.record_file_read("README.md");
    std::thread::sleep(Duration::from_millis(30));
    assert!(
        !monitor.checks_need_time(),
        "quiet for longer than the warning timeout"
    );

    let mut monitor = AntiHaltingMonitor::new(config.with_stall_detection(false));
    monitor.record_file_read("README.md");
    assert!(!monitor.checks_need_time(), "stall detection is off");
}

/// `[anti_halting.thinking_stall] warning_timeout`: an agent without a
/// meaningful change for longer than it, but not yet for the stall timeout,
/// gets one advisory in the monitor's log — not one per check, and none
/// before the warning timeout.
#[test]
fn test_the_thinking_stall_warning_is_logged_once_past_its_timeout() {
    fn warnings(logged: &[LoggedEvent]) -> usize {
        logged
            .iter()
            .filter(|event| {
                event.level == tracing::Level::WARN
                    && event.field("operation") == Some("anti_halting_thinking_stall")
            })
            .count()
    }
    let mut config = AntiHaltingConfig::default()
        .with_stall_detection(true)
        .with_stall_timeout(Duration::from_secs(7200));

    config.behaviour.stall_warning_timeout = Duration::from_secs(3600);
    let mut early = AntiHaltingMonitor::new(config.clone());
    config.behaviour.stall_warning_timeout = Duration::from_millis(10);
    let mut late = AntiHaltingMonitor::new(config);
    std::thread::sleep(Duration::from_millis(30));

    let logged = capture_logs(|| {
        assert!(early.check_stall_detection().is_none());
        assert!(early.check_stall_detection().is_none());
    });
    assert_eq!(
        warnings(&logged),
        0,
        "before the warning timeout: {logged:#?}"
    );

    let logged = capture_logs(|| {
        assert!(late.check_stall_detection().is_none());
        assert!(late.check_stall_detection().is_none());
    });
    assert_eq!(
        warnings(&logged),
        1,
        "past the warning timeout: {logged:#?}"
    );
}

/// Feedback a behavioural check gives the agent is also published, as a
/// `feedback_generated` event carrying its message.
#[test]
fn test_loop_feedback_is_published_as_an_event() {
    let (sender, mut events) = mpsc::channel(64);
    let mut monitor = AntiHaltingMonitor::new(
        AntiHaltingConfig::default().with_loop_detection(true).with_loop_threshold(3),
    );
    monitor.set_event_emitter(ChannelEventEmitter::new_arc(sender));
    for _ in 0..3 {
        monitor.record_command_action("git status");
    }
    let feedback = monitor.check_loop_detection().expect("the repeat is a loop");

    let mut published = Vec::new();
    while let Ok(event) = events.try_recv() {
        published.push(event);
    }
    assert!(
        published.iter().any(|event| matches!(
            event,
            AntiHaltingEvent::FeedbackGenerated { summary, .. } if *summary == feedback.message
        )),
        "{published:#?}"
    );
}

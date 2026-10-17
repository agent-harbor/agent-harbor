// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the anti-halting module.
//!
//! These tests verify the complete workflow of the anti-halting system,
//! including event emission, feedback generation, and detector integration.

use super::*;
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

/// Every regular file under `root`, recursively.
fn walk_files(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).expect("read evidence dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else {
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
        Some(LadderEvent::Concluded(conclusion))
    );
    // And the conclusion round-trips through the SSE serialization.
    let json = serde_json::to_string(&concluded).expect("serialize");
    let back: AntiHaltingEvent = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(back.ladder_event(), concluded.ladder_event());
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
/// category.
const STUCK_FIXTURES: &[(&str, FixtureStdinKind, ah_hang_diag::BlockedCategory, f32)] = &[
    (
        "hang_stdin_block",
        FixtureStdinKind::Pty,
        ah_hang_diag::BlockedCategory::Interactive,
        0.9,
    ),
    (
        "hang_deadlock",
        FixtureStdinKind::Null,
        ah_hang_diag::BlockedCategory::DeadlockOrContention,
        0.85,
    ),
    (
        "hang_busyloop_cpu",
        FixtureStdinKind::Null,
        ah_hang_diag::BlockedCategory::BusyLoop,
        0.9,
    ),
];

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
    for &(name, stdin, category, min_confidence) in STUCK_FIXTURES {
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
        assert!(
            bundle.classification.confidence >= min_confidence,
            "{name}: confidence {} is below the documented {min_confidence}: {log}",
            bundle.classification.confidence
        );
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

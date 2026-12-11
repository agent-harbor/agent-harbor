// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session-file inspect-ahr <AHR> --prevented-halts [--json]`, the
//! developer tool of `specs/Prevented-Halts-Metric.md` § "The developer tool"
//! (Session-Analytics M7 D6).
//!
//! The tool runs the real `ah` binary on a real `.ahr` and is checked against
//! the publication the session's own host emits for that recording: the
//! `ah replay` host's [`ah_tui::replay::recording_prevented_halts`], which
//! folds the recording through `ah_analytics::SessionPreventedHalts` exactly
//! as the replay viewer does. The test never computes the expected totals the
//! way the tool does.
//!
//! The recording is written as the recorder records session events: each
//! contract `SessionEvent` becomes one `REC_AGENT_EVENT` record (its JSON
//! payload, its `session_event_kind_tag`) through the recorder's own
//! `AhrWriter`, and is read back through the recorder's reader — the same
//! route `published_level_carries_leaves_through_both_hosts` (M7 D3) built
//! its `.ahr` by. The zero case reads a recording a real Claude Code session
//! produced (`crates/ah-tui/tests/fixtures/dual_ui/claude.ahr`).
//!
//! Nothing is mocked.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ah_process_output::ReliableOutput;
use ah_rest_api_contract::{AwaitingInputKind, ProxyHoldReason, SessionDeliverer, SessionEvent};
use serde_json::{Value, json};

/// The recorded session's id, as its `session_metadata` event names it.
const SESSION_ID: &str = "sess-phm-d6";

/// The recorded session: every kind of episode the tool must show, recorded
/// as their producers record them.
///
/// - a hold whose held answer was a rate limit (its reason right after it);
/// - a deadlock recovered, then recorded again by a retried intervention (one
///   episode, not two);
/// - a hold whose reason arrives **later**, after other episodes: the fold
///   counts it as `proxy.rate_limit` first and moves it to `proxy.overload`
///   when the reason is read, so the tool must show its final leaf;
/// - a safety prompt answered behind the gate;
/// - a Manager continuation that answered a pending question.
fn recorded_session() -> Vec<SessionEvent> {
    let mut events = vec![SessionEvent::orchestration(
        "session_metadata".to_string(),
        Some(SESSION_ID.to_string()),
        None,
        None,
        1,
    )];
    events.extend(SessionEvent::proxy_rate_limit_absorbed_pair(
        "req-rate-limit",
        3,
        2_000,
        ProxyHoldReason::RateLimit,
        10,
    ));
    events.push(SessionEvent::anti_halting_resume_confirmed(
        "iv-deadlock",
        "deadlock",
        11,
    ));
    events.push(SessionEvent::anti_halting_resume_confirmed(
        "iv-deadlock",
        "deadlock",
        12,
    ));
    events.push(SessionEvent::proxy_rate_limit_absorbed(
        "req-overload",
        2,
        1_500,
        13,
    ));
    events.push(SessionEvent::anti_halting_resume_confirmed(
        "perm-1",
        ah_analytics::prevented_halts::leaf::SAFETY_PROMPT_STALL_TYPE,
        14,
    ));
    events.extend(SessionEvent::session_resumed_pair(
        SessionEvent::session_resumed(SessionDeliverer::Manager, 15),
        AwaitingInputKind::QuestionPending,
    ));
    events.push(SessionEvent::proxy_rate_limit_absorbed_reason(
        "req-overload",
        ProxyHoldReason::Overload,
        16,
    ));
    events
}

/// Write `events` to a real `.ahr` as the recorder records them.
fn write_recording(path: &Path, events: &[SessionEvent]) {
    use ah_recorder::format::{RecAgentEvent, Record, session_event_kind_tag};
    use ah_recorder::writer::{AhrWriter, WriterConfig};
    let mut writer =
        AhrWriter::create(path, WriterConfig::default().with_brotli_quality(0)).expect("create");
    for (index, event) in events.iter().enumerate() {
        writer
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                index as u64 + 1,
                index as u32,
                session_event_kind_tag(event),
                serde_json::to_vec(event).expect("event JSON"),
            )))
            .expect("agent event");
    }
    writer.finalize().expect("finalize the recording");
}

/// The publication the `ah replay` host emits for the recording at `path`, in
/// its JSON form (the shape the session channel delivers).
fn host_publication(path: &Path) -> Value {
    let replayed = ah_recorder::replay_ahr_file(path).expect("replay the recording");
    let publication = ah_tui::replay::recording_prevented_halts(&replayed.events);
    let json = serde_json::to_value(&publication).expect("publication JSON");
    assert_eq!(
        json["type"], "prevented_halts",
        "the replay host publishes the prevented-halts level: {json}"
    );
    json
}

/// `(leaf, count)` of a publication's or the tool's `leaves`, in order.
fn leaf_counts(value: &Value) -> Vec<(String, u64)> {
    value["leaves"]
        .as_array()
        .unwrap_or_else(|| panic!("no `leaves` array: {value}"))
        .iter()
        .map(|entry| {
            (
                entry["leaf"].as_str().expect("a leaf key").to_string(),
                entry["count"].as_u64().expect("a leaf count"),
            )
        })
        .collect()
}

/// Run `ah session-file inspect-ahr <path> --prevented-halts`, with `--json`
/// placed where the global flag goes when `json` is set.
fn inspect(path: &Path, json: bool) -> Output {
    let home = tempfile::tempdir().expect("AH_HOME");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
    cmd.args(["session-file", "inspect-ahr"]).arg(path).arg("--prevented-halts");
    if json {
        cmd.arg("--json");
    }
    cmd.env("AH_HOME", home.path())
        .env("AH_LOG_LEVEL", "error")
        .env_remove("AH_TASK_MANAGER_SOCKET");
    cmd.reliable_output().expect("run ah")
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Run the tool and require it to succeed.
fn inspect_ok(path: &Path, json: bool) -> String {
    let output = inspect(path, json);
    assert!(
        output.status.success(),
        "`ah session-file inspect-ahr --prevented-halts{}` failed ({}): stdout={} stderr={}",
        if json { " --json" } else { "" },
        output.status,
        stdout_of(&output),
        stderr_of(&output)
    );
    stdout_of(&output)
}

/// A recording of [`recorded_session`] in a fresh directory.
fn recorded_ahr() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("events.ahr");
    write_recording(&path, &recorded_session());
    (temp, path)
}

/// The tool's `--json` for [`recorded_session`], exactly.
fn golden() -> Value {
    json!({
        "session_id": SESSION_ID,
        "count": 5,
        "episodes": [
            {
                "timestamp": 10,
                "leaf": "proxy.rate_limit",
                "name": "Rate limit waited out",
                "source": "proxy_rate_limit",
                "dedup_key": ["req-rate-limit"],
            },
            {
                "timestamp": 11,
                "leaf": "stall.deadlock",
                "name": "Command deadlocked",
                "source": "anti_halting",
                "dedup_key": ["iv-deadlock"],
            },
            {
                "timestamp": 13,
                "leaf": "proxy.overload",
                "name": "Provider overload waited out",
                "source": "proxy_rate_limit",
                "dedup_key": ["req-overload"],
            },
            {
                "timestamp": 14,
                "leaf": "safety.prompt",
                "name": "Safety prompt answered",
                "source": "anti_halting",
                "dedup_key": ["perm-1"],
            },
            {
                "timestamp": 15,
                "leaf": "manager.answer",
                "name": "Question answered by the Manager",
                "source": "manager_resume",
                "dedup_key": ["15"],
            },
        ],
        "leaves": [
            { "leaf": "proxy.rate_limit", "name": "Rate limit waited out", "count": 1 },
            { "leaf": "proxy.overload", "name": "Provider overload waited out", "count": 1 },
            { "leaf": "manager.answer", "name": "Question answered by the Manager", "count": 1 },
            { "leaf": "stall.deadlock", "name": "Command deadlocked", "count": 1 },
            { "leaf": "safety.prompt", "name": "Safety prompt answered", "count": 1 },
        ],
    })
}

/// The tool's per-leaf totals for a recorded session with prevented halts
/// equal the session's last published `leaves`, and its `--json` is stable:
/// byte-identical across runs, and exactly the documented schema (the golden
/// in [`golden`]).
///
/// @spec specs/Prevented-Halts-Metric.md#the-developer-tool
/// @spec specs/CLI/session.md
/// @tag ah-cli
/// @tag integration
#[test]
fn inspect_ahr_prevented_halts_matches_publication() {
    let (_temp, path) = recorded_ahr();

    // PREMISE: the host publishes a non-trivial level for this recording,
    // with the late-refined hold already in its final leaf.
    let publication = host_publication(&path);
    assert_eq!(
        publication["count"].as_u64(),
        Some(5),
        "the host publishes five episodes: {publication}"
    );
    assert!(
        leaf_counts(&publication).contains(&("proxy.overload".to_string(), 1)),
        "the host publishes the late-refined hold as an overload: {publication}"
    );

    let first = inspect_ok(&path, true);
    let report: Value = serde_json::from_str(&first)
        .unwrap_or_else(|err| panic!("--json is not JSON ({err}): {first}"));
    assert_eq!(
        leaf_counts(&report),
        leaf_counts(&publication),
        "the tool's per-leaf totals equal the session's published leaves; tool={report} \
         publication={publication}"
    );
    assert_eq!(
        report["count"], publication["count"],
        "the tool's count equals the published count; tool={report} publication={publication}"
    );
    assert_eq!(
        report["episodes"].as_array().map(Vec::len),
        publication["count"].as_u64().map(|count| count as usize),
        "one listed episode per counted episode: {report}"
    );

    // Stable: the same bytes on a second run, and exactly the schema the
    // CLI reference documents.
    let second = inspect_ok(&path, true);
    assert_eq!(first, second, "--json is byte-identical across runs");
    assert_eq!(report, golden(), "--json matches the documented schema");
}

/// The text form lists every episode — time, leaf key and name, source event
/// and dedup key — and then the per-leaf totals written `<count> × <name>`.
/// The hold whose reason was recorded after other episodes shows its final
/// leaf, not the one it was first counted in.
///
/// @spec specs/Prevented-Halts-Metric.md#the-developer-tool
/// @tag ah-cli
/// @tag integration
#[test]
fn inspect_ahr_prevented_halts_text_lists_episodes_and_named_totals() {
    let (_temp, path) = recorded_ahr();
    let text = inspect_ok(&path, false);
    let lines: Vec<&str> = text.lines().collect();

    assert!(
        text.contains("Prevented halts: 5"),
        "the text names the total: {text}"
    );
    assert!(
        text.contains(&format!("session {SESSION_ID}")),
        "the text names the recorded session: {text}"
    );

    // Each episode on one line, with all five fields.
    for (time, key, name, source, dedup) in [
        (
            "10",
            "proxy.rate_limit",
            "Rate limit waited out",
            "proxy_rate_limit",
            "req-rate-limit",
        ),
        (
            "11",
            "stall.deadlock",
            "Command deadlocked",
            "anti_halting",
            "iv-deadlock",
        ),
        (
            "13",
            "proxy.overload",
            "Provider overload waited out",
            "proxy_rate_limit",
            "req-overload",
        ),
        (
            "14",
            "safety.prompt",
            "Safety prompt answered",
            "anti_halting",
            "perm-1",
        ),
        (
            "15",
            "manager.answer",
            "Question answered by the Manager",
            "manager_resume",
            "15",
        ),
    ] {
        let line = lines
            .iter()
            .find(|line| line.contains(&format!("dedup={dedup}")))
            .unwrap_or_else(|| panic!("no episode line for dedup key {dedup}: {text}"));
        for field in [
            format!("t={time}"),
            key.to_string(),
            name.to_string(),
            format!("source={source}"),
        ] {
            assert!(
                line.contains(&field),
                "episode {dedup} shows {field:?}: {line}"
            );
        }
    }

    // The late-refined hold shows its final leaf only.
    let refined = lines
        .iter()
        .find(|line| line.contains("dedup=req-overload"))
        .expect("the refined hold's line");
    assert!(
        !refined.contains("proxy.rate_limit") && !refined.contains("Rate limit waited out"),
        "the refined hold shows its final leaf, not the first: {refined}"
    );
    // The retried deadlock record is one episode.
    assert_eq!(
        lines.iter().filter(|line| line.contains("dedup=iv-deadlock")).count(),
        1,
        "a retried intervention is one episode: {text}"
    );

    // The totals follow the episodes, named, in the order of the leaf table.
    let totals_at = lines
        .iter()
        .position(|line| line.trim() == "Totals:")
        .unwrap_or_else(|| panic!("no Totals section: {text}"));
    let last_episode_at =
        lines.iter().rposition(|line| line.contains("dedup=")).expect("episode lines");
    assert!(
        totals_at > last_episode_at,
        "the totals come after the episodes: {text}"
    );
    let totals: Vec<&str> = lines[totals_at + 1..]
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .collect();
    assert_eq!(
        totals,
        vec![
            "1 × Rate limit waited out (proxy.rate_limit)",
            "1 × Provider overload waited out (proxy.overload)",
            "1 × Question answered by the Manager (manager.answer)",
            "1 × Command deadlocked (stall.deadlock)",
            "1 × Safety prompt answered (safety.prompt)",
        ],
        "named per-leaf totals: {text}"
    );
}

/// A real recording with no prevented halts reports zero, in both forms, and
/// agrees with the host's (zero) publication.
///
/// @spec specs/Prevented-Halts-Metric.md#the-developer-tool
/// @tag ah-cli
/// @tag integration
#[test]
fn inspect_ahr_prevented_halts_reports_zero_for_a_session_without_any() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../ah-tui/tests/fixtures/dual_ui/claude.ahr");
    let publication = host_publication(&path);
    assert_eq!(
        publication["count"].as_u64(),
        Some(0),
        "PREMISE: the host publishes zero for this real recording: {publication}"
    );

    let report: Value = serde_json::from_str(&inspect_ok(&path, true)).expect("--json is JSON");
    assert_eq!(report["count"], json!(0), "zero episodes: {report}");
    assert_eq!(report["episodes"], json!([]), "no episodes: {report}");
    assert_eq!(report["leaves"], json!([]), "no leaves: {report}");

    let text = inspect_ok(&path, false);
    assert!(
        text.contains("Prevented halts: 0"),
        "the text says zero: {text}"
    );
    assert!(
        !text.contains("dedup="),
        "the text lists no episode: {text}"
    );
}

/// A missing file and a file that is not an AHR recording fail with a clear
/// error naming the file, and a non-zero exit, in both forms. A 0-byte file
/// and one shorter than an AHR block header are not recordings either: the
/// reader alone would read them as an empty recording, and the tool would
/// report "0 prevented halts" for a file that holds no session at all.
///
/// @spec specs/Prevented-Halts-Metric.md#the-developer-tool
/// @tag ah-cli
/// @tag integration
#[test]
fn inspect_ahr_prevented_halts_fails_on_a_missing_or_corrupt_file() {
    let temp = tempfile::tempdir().expect("tempdir");
    let missing = temp.path().join("missing.ahr");
    let corrupt = temp.path().join("corrupt.ahr");
    std::fs::write(
        &corrupt,
        b"this is not an Agent Harbor recording, only some text\n",
    )
    .expect("write the corrupt file");
    let empty = temp.path().join("empty.ahr");
    std::fs::write(&empty, b"").expect("write the 0-byte file");
    let short = temp.path().join("short.ahr");
    std::fs::write(&short, b"AHR").expect("write the 3-byte file");

    for (path, expected) in [
        (&missing, "failed to open AHR recording"),
        (&corrupt, "failed to read AHR recording"),
        (&empty, "is not an AHR recording"),
        (&short, "is not an AHR recording"),
    ] {
        for json in [false, true] {
            let output = inspect(path, json);
            assert!(
                !output.status.success(),
                "{} must fail (json={json}): stdout={}",
                path.display(),
                stdout_of(&output)
            );
            let stderr = stderr_of(&output);
            assert!(
                stderr.contains(expected) && stderr.contains(&path.display().to_string()),
                "the error names the failure and the file (json={json}): {stderr}"
            );
            assert!(
                stdout_of(&output).trim().is_empty(),
                "a failure prints no report (json={json}): {}",
                stdout_of(&output)
            );
        }
    }
}

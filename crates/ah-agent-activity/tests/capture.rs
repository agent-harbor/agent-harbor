// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5 restart capture (Live-Upgrades.md § The restart capture, LU-AREQ9):
//! what the runner writes as `session.restart.capture` before a restart, with
//! its redaction and its per-class observability.

use ah_agent_activity::{
    ActivityItem, ActivityRecord, AgentIdentity, AgentReportCapture, CaptureInput, CaptureSources,
    Draft, Observed, RestartCapture, RestartCause, Ui,
};

const GITHUB_TOKEN: &str = "ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8";
const AWS_KEY: &str = "AKIAIOSFODNN7EXAMPLE";

/// The sources Claude Code declares (Live-Upgrades.md § Generic signals): the
/// relay keepers, the Monitor watchers and the screen are observed, the
/// scheduled wakeups are readable only through the transcript (assumption).
fn claude_code_sources() -> CaptureSources {
    CaptureSources {
        background: true,
        watchers: true,
        schedules: false,
        ui: true,
        queued_input: true,
    }
}

fn input(sources: CaptureSources) -> CaptureInput {
    CaptureInput {
        cause: RestartCause::Upgrade,
        captured_at: "2026-11-03T10:15:02Z".into(),
        runner_generation: 3,
        agent: AgentIdentity {
            software: "claude-code".into(),
            version: "2.1.312".into(),
        },
        sources,
        agent_report: AgentReportCapture {
            available: true,
            detail: "task list".into(),
        },
        discrepancies: 0,
        stale_age_ms: None,
    }
}

fn to_json(capture: &RestartCapture) -> serde_json::Value {
    serde_json::to_value(capture).expect("the capture serializes")
}

#[test]
fn capture_is_redacted() {
    let mut record = ActivityRecord::idle();
    record.background = Observed::Known(vec![ActivityItem {
        source: "relay-keeper".into(),
        pid: Some(3_349_414),
        command: Some(format!(
            "curl -H 'Authorization: {GITHUB_TOKEN}' https://example.test"
        )),
        ..Default::default()
    }]);
    record.queued_input = Observed::Known(vec![ActivityItem {
        source: "queued".into(),
        text: Some(format!("deploy with {AWS_KEY} please")),
        ..Default::default()
    }]);

    let capture = RestartCapture::capture(&record, &input(claude_code_sources()));
    let text = serde_json::to_string(&to_json(&capture)).unwrap();

    assert!(!text.contains(GITHUB_TOKEN), "{text}");
    assert!(!text.contains(AWS_KEY), "{text}");
    assert!(text.contains("[redacted]"), "{text}");
    assert!(text.contains("curl -H"), "the ordinary text stays: {text}");
}

#[test]
fn capture_lists_background_watchers_schedules_menus_queue_claude_code() {
    let mut record = ActivityRecord::idle();
    record.background = Observed::Known(vec![ActivityItem {
        source: "relay-keeper".into(),
        command: Some("just test-rust-package-focused ah-cli".into()),
        cwd: Some("~/work".into()),
        ..Default::default()
    }]);
    record.watchers = Observed::Known(vec![ActivityItem {
        source: "agent-child".into(),
        agent_kind: Some("Monitor".into()),
        command: Some("until grep -q RC= out; do sleep 5; done".into()),
        ..Default::default()
    }]);
    // The record holds a schedule list, but Claude Code's declaration says it
    // is not observable, so the capture must say so rather than report none.
    record.schedules = Observed::Known(vec![]);
    record.ui = Ui::Menu("rate-limit".into());
    record.queued_input = Observed::Known(vec![ActivityItem {
        source: "queued".into(),
        text: Some("next prompt".into()),
        ..Default::default()
    }]);

    let json = to_json(&RestartCapture::capture(
        &record,
        &input(claude_code_sources()),
    ));

    assert_eq!(json["kind"], "session.restart.capture");
    assert_eq!(json["cause"], "upgrade");
    assert_eq!(json["runner_generation"], 3);
    assert_eq!(json["agent"]["software"], "claude-code");
    assert_eq!(json["agent"]["version"], "2.1.312");
    assert_eq!(
        json["background"][0]["command"],
        "just test-rust-package-focused ah-cli"
    );
    assert_eq!(json["background"][0]["cwd"], "~/work");
    assert_eq!(json["watchers"][0]["agent_kind"], "Monitor");
    assert_eq!(json["agent_report"]["available"], true);
    assert_eq!(json["schedules"], "unobservable");
    assert_eq!(json["ui"]["menu"], "rate-limit");
    assert_eq!(json["queued_input"][0], "next prompt");
}

/// A class the declaration observes, but the record could not read, is also
/// recorded as unobservable, never as empty.
#[test]
fn unreadable_observable_class_is_recorded_as_unobservable() {
    let mut record = ActivityRecord::idle();
    record.watchers = Observed::Unobservable;
    let json = to_json(&RestartCapture::capture(
        &record,
        &input(claude_code_sources()),
    ));
    assert_eq!(json["watchers"], "unobservable");
}

/// The draft is the person's own text: it stays out of the uploaded capture
/// (Live-Upgrades.md § Safe checkpoint, Privacy).
#[test]
fn draft_is_kept_out_of_the_capture() {
    let mut record = ActivityRecord::idle();
    record.draft = Draft::Text("my half-typed secret plan".into());
    let text = serde_json::to_string(&to_json(&RestartCapture::capture(
        &record,
        &input(claude_code_sources()),
    )))
    .unwrap();
    assert!(!text.contains("half-typed"), "{text}");
}

/// Keyword-named assignments lose their whole value, including a keyword that
/// follows an underscore and a quoted value with spaces, which the detector's
/// word boundary and whitespace stop would otherwise leak part of.
#[test]
fn capture_redacts_keyword_assignments() {
    for (text, secret) in [
        ("DB_PASSWORD=hunter2 ./deploy.sh", "hunter2"),
        ("password=\"correct horse battery\" run", "correct horse"),
        ("{\"api_key\": \"abc123def\"}", "abc123def"),
    ] {
        let redacted = ah_agent_activity::redact_text(text);
        assert!(!redacted.contains(secret), "{redacted}");
        assert!(redacted.contains("[redacted]"), "{redacted}");
    }
}

/// A schedule is written with the spec's names: its `kind`, `at` and `prompt`.
#[test]
fn schedule_items_use_the_spec_field_names() {
    let mut record = ActivityRecord::idle();
    record.schedules = Observed::Known(vec![ActivityItem {
        source: "agent-report".into(),
        schedule_kind: Some("wakeup".into()),
        at: Some("10:40".into()),
        text: Some("check the CI run".into()),
        ..Default::default()
    }]);
    let sources = CaptureSources {
        schedules: true,
        ..claude_code_sources()
    };
    let json = to_json(&RestartCapture::capture(&record, &input(sources)));
    assert_eq!(json["schedules"][0]["kind"], "wakeup");
    assert_eq!(json["schedules"][0]["at"], "10:40");
    assert_eq!(json["schedules"][0]["prompt"], "check the CI run");
}

/// LU-M5: a planned restart's capture is the record at the stop, redacted, with
/// its cause; a class the declaration does not observe is "unobservable".
#[test]
fn at_stop_lists_background_redacted_and_names_the_cause() {
    use ah_agent_activity::{ActivityTracker, Observability, RestartCapture, RestartCause, Signal};
    let mut tracker = ActivityTracker::new(Observability::all());
    tracker.apply(Signal::BackgroundStarted {
        pid: 4242,
        command: "curl -H 'Authorization: token=hunter2secret' https://x".into(),
        cwd: Some("/work".into()),
    });
    let capture = RestartCapture::at_stop(
        &tracker,
        RestartCause::SupervisorRestart,
        "claude",
        "2.1.312",
        3,
        "2026-11-08T12:00:00Z",
    );
    let json = serde_json::to_value(&capture).unwrap();
    assert_eq!(json["kind"], "session.restart.capture");
    assert_eq!(json["cause"], "supervisor_restart");
    assert_eq!(json["runner_generation"], 3);
    assert_eq!(json["agent"]["version"], "2.1.312");
    assert_eq!(json["background"][0]["pid"], 4242);
    let command = json["background"][0]["command"].as_str().unwrap();
    assert!(!command.contains("hunter2secret"), "{command}");
    // Claude Code declares no schedule observation: not empty, unknown.
    assert_eq!(json["schedules"], "unobservable");
    // An agent the spec does not name observes nothing.
    let unknown = RestartCapture::at_stop(
        &tracker,
        RestartCause::Upgrade,
        "gemini",
        "1",
        1,
        "2026-11-08T12:00:00Z",
    );
    assert_eq!(
        serde_json::to_value(&unknown).unwrap()["background"],
        "unobservable"
    );
}

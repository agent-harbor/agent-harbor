// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5 activity discrepancies (Live-Upgrades.md § The agent's own report,
//! and discrepancies): when the generic signals and the agent's report
//! disagree, the event is logged and the more conservative value is used.

use ah_agent_activity::reconcile_running;

/// The verified example: Claude Code reported an auto-backgrounded task as
/// ended while AH's relay keeper still ran for 8 minutes.
#[test]
fn discrepancy_is_logged() {
    let (running, discrepancy) = reconcile_running(
        "background",
        true,
        false,
        "relay keeper pid 3349414 alive 8 min after the agent reported the task ended",
    );
    assert!(running, "a running tool in either source is running");

    let discrepancy = discrepancy.expect("a disagreement is logged");
    assert_eq!(discrepancy.field, "background");
    let json = serde_json::to_value(&discrepancy).unwrap();
    assert_eq!(json["kind"], "session.activity.discrepancy");
    assert_eq!(json["generic"], "running");
    assert_eq!(json["agent_report"], "ended");
}

#[test]
fn agent_reports_running_while_generic_signals_see_none_is_logged_and_running() {
    let (running, discrepancy) = reconcile_running("tool_executions", false, true, "detail");
    assert!(running);
    assert!(discrepancy.is_some());
}

#[test]
fn agreement_logs_nothing() {
    assert_eq!(
        reconcile_running("background", true, true, "x"),
        (true, None)
    );
    assert_eq!(
        reconcile_running("background", false, false, "x"),
        (false, None)
    );
}

/// The detail names commands and paths, so a secret in it is redacted before
/// the event is logged.
#[test]
fn discrepancy_detail_is_redacted() {
    let (_, discrepancy) = reconcile_running(
        "background",
        true,
        false,
        "keeper ran: curl -H 'Authorization: ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8'",
    );
    let text = serde_json::to_string(&discrepancy.expect("logged")).unwrap();
    assert!(!text.contains("ghp_A1b2"), "{text}");
}

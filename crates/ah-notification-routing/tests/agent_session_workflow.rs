// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Notification Channel M7 — `workflow.milestone_landed`.
//!
//! Validates specs/Agent-Notification-Channel.md § "2. Progress from sessions
//! this agent spawned": a multi-session workflow that declares a milestone
//! boundary publishes one class-2 line per landed milestone, coalesced so a
//! re-run gate does not repeat it, admitted only where its registrar armed it.
//! The end-to-end path — the real `ah review milestone` gate publishing into a
//! real monitor's queue — is `crates/ah-cli/tests/milestone_landed.rs`.
//!
//! @tag notifications
//! @tag agent-notification-channel
//! @tag integration
//! @spec specs/Agent-Notification-Channel.md

#[path = "support/agent_queue_harness.rs"]
mod support;

use std::path::Path;

use ah_notification_routing::{
    AdmissionAllowlist, AgentSessionProgress, InboundPublishError, LandedMilestone, NO_EVENT_SEEN,
    QueueError, Trust, WORKFLOW_MILESTONE_LANDED, register_workflow_milestone_producer,
};
use support::{QueueHarness, TestLog};

const ORG: &str = "org-1";
const PARENT: &str = "ses_parent";
const PLAN: &str = "/repo/milestones/2026-09-26-Agent-Notification-Channel.milestones.org";

async fn armed() -> (QueueHarness, AgentSessionProgress) {
    let mut allowlist = AdmissionAllowlist::new();
    register_workflow_milestone_producer(&mut allowlist);
    let harness = QueueHarness::with_allowlist(allowlist).await;
    let progress = AgentSessionProgress::new(harness.queue.clone(), "executor:builder-02");
    (harness, progress)
}

fn landed(milestone_id: &str) -> LandedMilestone<'_> {
    LandedMilestone {
        milestone_id,
        plan: Path::new(PLAN),
        run_session: Some("run_01JD8Z"),
    }
}

/// One line per landed milestone: a gate re-run over the same milestone
/// refreshes its line in place, the next milestone is a line of its own, and
/// the parent's `follow_up` is the plan's status.
///
/// @tag agent-notification-channel
#[tokio::test]
async fn test_milestone_landed_is_one_line_per_milestone() {
    let mut log = TestLog::new("milestone-landed-one-line-per-milestone");
    let (harness, progress) = armed().await;

    let first = progress
        .publish_milestone_landed(ORG, PARENT, &landed("M7"))
        .await
        .expect("publish M7");
    let again = progress
        .publish_milestone_landed(ORG, PARENT, &landed("M7"))
        .await
        .expect("re-publish M7");
    assert_eq!(again.id, first.id, "a re-run gate refreshes in place");
    progress
        .publish_milestone_landed(ORG, PARENT, &landed("M9"))
        .await
        .expect("publish M9");

    let events = harness
        .queue
        .read_from(ORG, PARENT, NO_EVENT_SEEN)
        .await
        .expect("read the parent's queue");
    log.record(format!("{events:#?}"));
    assert_eq!(events.len(), 2, "two milestones, two lines: {events:#?}");
    for (event, id) in events.iter().zip(["M7", "M9"]) {
        assert_eq!(event.kind.as_str(), WORKFLOW_MILESTONE_LANDED);
        assert_eq!(event.trust, Trust::Substrate);
        assert!(
            event.summary.starts_with(&format!(
                "milestone {id} of 2026-09-26-Agent-Notification-Channel.milestones.org landed"
            )),
            "{}",
            event.summary
        );
        assert!(
            event.summary.ends_with("(run run_01JD8Z)"),
            "{}",
            event.summary
        );
        assert_eq!(
            event.follow_up.as_deref(),
            Some(format!("ah milestone status {PLAN}").as_str())
        );
    }
}

/// Default-deny: a process that never armed the workflow registrar is
/// refused, and the refusal names the kind.
///
/// @tag agent-notification-channel
/// @tag security
#[tokio::test]
async fn test_milestone_landed_is_refused_where_its_detector_is_not_armed() {
    let _log = TestLog::new("milestone-landed-default-deny");
    let harness = QueueHarness::default_deny().await;
    let progress = AgentSessionProgress::new(harness.queue.clone(), "executor:builder-02");
    let refusal = progress
        .publish_milestone_landed(ORG, PARENT, &landed("M7"))
        .await
        .expect_err("default-deny");
    assert!(
        matches!(
            refusal,
            InboundPublishError::Queue(QueueError::Admission(_))
        ),
        "{refusal}"
    );
    assert!(refusal.to_string().contains(WORKFLOW_MILESTONE_LANDED));
}

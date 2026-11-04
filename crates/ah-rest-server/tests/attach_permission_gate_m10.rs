// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M10: the attach gate the terminal WebSocket actually applies.
//!
//! `attach_authz::decide` was already tested in isolation. What these add is
//! the composition the handler performs — membership role → grants → decision
//! — which is where the split can silently collapse: a matrix that granted
//! `executor.attach_terminal` to everyone who can read logs would leave
//! `decide` perfectly correct and the system wrong.

use ah_passthrough_protocol::attach::AttachMode;
use ah_passthrough_protocol::attach_authz::{AttachDecision, AttachDenial, AttachTarget, decide};
use ah_rest_server::handlers::sessions::{
    AUTO_READ_ONLY_REASON, attach_grants_for_role_for_test, resolve_auto_mode_for_role_for_test,
};

fn live_local_session(org: &str) -> AttachTarget {
    AttachTarget {
        org_id: org.to_string(),
        has_live_execution: true,
        executor: None,
    }
}

fn decide_for(role: Option<&str>, mode: AttachMode) -> AttachDecision {
    let grants = attach_grants_for_role_for_test(role);
    decide(mode, "org-1", &live_local_session("org-1"), &grants)
}

/// A viewer may watch a terminal and may not type into one.
#[test]
fn test_attach_terminal_permission_gates_write_not_read() {
    assert!(
        matches!(
            decide_for(Some("viewer"), AttachMode::ReadOnly),
            AttachDecision::Allow { .. }
        ),
        "a viewer must be able to watch: read_logs is observation"
    );
    match decide_for(Some("viewer"), AttachMode::ReadWrite) {
        AttachDecision::Deny(AttachDenial::AttachForbidden { .. }) => {}
        other => panic!(
            "a viewer must NOT be able to type into a live agent; got {other:?}. \
             Typing is control, and control is a separate verb."
        ),
    }
}

/// An operator may drive, which is what makes the viewer denial a SPLIT rather
/// than a blanket refusal.
#[test]
fn an_operator_may_attach_read_write() {
    assert!(
        matches!(
            decide_for(Some("operator"), AttachMode::ReadWrite),
            AttachDecision::Allow { .. }
        ),
        "without this, the viewer test would pass against a build that refuses everyone"
    );
}

/// Billing has no business watching an agent work.
#[test]
fn a_billing_admin_may_neither_watch_nor_drive() {
    for mode in [AttachMode::ReadOnly, AttachMode::ReadWrite] {
        assert!(
            matches!(
                decide_for(Some("billing_admin"), mode),
                AttachDecision::Deny(_)
            ),
            "a billing role must not reach a terminal at all ({mode:?})"
        );
    }
}

/// No role grants nothing — including the read-only mode.
#[test]
fn an_absent_role_cannot_attach_at_all() {
    // A context that never established a role must not acquire the ability to
    // watch somebody's agent by default. Local single-user requests are
    // assigned an explicit owner role upstream, so this is not that case.
    for mode in [AttachMode::ReadOnly, AttachMode::ReadWrite] {
        assert!(
            matches!(decide_for(None, mode), AttachDecision::Deny(_)),
            "an unresolved principal must be refused ({mode:?})"
        );
    }
    // And an owner, which is what a local request resolves to, can.
    assert!(
        matches!(
            decide_for(Some("owner"), AttachMode::ReadWrite),
            AttachDecision::Allow { .. }
        ),
        "an owner must still be able to attach, or local use would be broken"
    );
}

/// A principal in another tenant is told the session does not exist.
#[test]
fn a_cross_tenant_attach_is_indistinguishable_from_a_missing_session() {
    let grants = attach_grants_for_role_for_test(Some("owner"));
    let decision = decide(
        AttachMode::ReadOnly,
        "org-2",
        &live_local_session("org-1"),
        &grants,
    );
    // A 403 here would confirm the id exists, which is exactly what an
    // enumeration attempt is looking for.
    assert!(
        matches!(
            decision,
            AttachDecision::Deny(AttachDenial::SessionNotFound)
        ),
        "got {decision:?}; a foreign tenant must learn nothing about the id"
    );
}

/// Attaching to a session that has finished is a 409, not a 501.
///
/// The endpoint used to answer an ended session with "terminal streaming not
/// available for this session", which is the same thing it says when the
/// server has no task controller at all. Those are different situations and
/// lead to different next steps: one means "your build cannot do this", the
/// other means "the id was right, the moment has passed".
#[tokio::test]
async fn test_ws_terminal_rejects_an_ended_session_with_conflict() {
    use ah_rest_server::test_harness::rest_harness::RestHarness;
    use ah_rest_server::test_harness::test_controller::TestTaskController;
    use std::sync::Arc;

    let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let session_id = harness.create_session().await;

    // A live session attaches.
    let live =
        tokio_tungstenite::connect_async(&harness.terminal_ws_url(&session_id, "framing=binary"))
            .await;
    assert!(
        live.is_ok(),
        "a running session must still attach, or the test below proves nothing: {:?}",
        live.err().map(|e| e.to_string())
    );
    drop(live);

    harness
        .set_session_status(&session_id, ah_rest_api_contract::SessionStatus::Completed)
        .await;

    let refused =
        tokio_tungstenite::connect_async(&harness.terminal_ws_url(&session_id, "framing=binary"))
            .await;
    let error = match refused {
        Err(error) => error,
        Ok(_) => panic!("an ended session must not upgrade"),
    };
    let text = error.to_string();
    assert!(
        text.contains("409"),
        "an ended session must be refused as a conflict, not a 501 or a 500; got {text}"
    );
}

/// `mode=auto` (the WebUI panel) types for a role that may type and watches,
/// saying why, for one that may only watch — never a refusal for a viewer.
#[test]
fn auto_mode_types_when_permitted_and_watches_otherwise() {
    for role in ["owner", "operator"] {
        assert_eq!(
            resolve_auto_mode_for_role_for_test(Some(role)),
            (AttachMode::ReadWrite, None),
            "{role}"
        );
    }
    assert_eq!(
        resolve_auto_mode_for_role_for_test(Some("viewer")),
        (AttachMode::ReadOnly, Some(AUTO_READ_ONLY_REASON))
    );
    // And the mode it settles on is one the gate then allows.
    assert!(matches!(
        decide_for(
            Some("viewer"),
            resolve_auto_mode_for_role_for_test(Some("viewer")).0
        ),
        AttachDecision::Allow { .. }
    ));
    // A role that may not even watch is not upgraded by `auto`.
    assert_eq!(
        resolve_auto_mode_for_role_for_test(Some("billing_admin")).0,
        AttachMode::ReadOnly
    );
}

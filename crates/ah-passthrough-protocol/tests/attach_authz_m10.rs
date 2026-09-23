// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M10: the permission split, and refusals a user can act on.

use ah_passthrough_protocol::attach::AttachMode;
use ah_passthrough_protocol::attach_authz::{
    AttachDecision, AttachDenial, AttachGrants, AttachTarget, TargetExecutor, VERB_ATTACH_TERMINAL,
    VERB_READ_LOGS, decide, is_auditable,
};

fn local_session(org: &str) -> AttachTarget {
    AttachTarget {
        org_id: org.to_string(),
        has_live_execution: true,
        executor: None,
    }
}

fn remote_session(org: &str, reachable: bool, last_seen_ms: Option<u64>) -> AttachTarget {
    AttachTarget {
        org_id: org.to_string(),
        has_live_execution: true,
        executor: Some(TargetExecutor {
            device_name: "studio-mac".to_string(),
            reachable,
            last_seen_ms,
        }),
    }
}

/// Watching is not controlling.
#[test]
fn test_attach_terminal_permission_gates_write_not_read() {
    // A dashboard principal: may read logs, may not take control.
    let observer = AttachGrants {
        attach_terminal: false,
        read_logs: true,
    };
    let target = local_session("acme");

    // Read-only is granted on the observation verb alone.
    assert_eq!(
        decide(AttachMode::ReadOnly, "acme", &target, &observer),
        AttachDecision::Allow {
            mode: AttachMode::ReadOnly,
            verb: VERB_READ_LOGS
        }
    );

    // Read-write is REFUSED, not quietly downgraded. Handing someone a
    // terminal they believe they can type into is worse than telling them no.
    let denial = match decide(AttachMode::ReadWrite, "acme", &target, &observer) {
        AttachDecision::Deny(denial) => denial,
        other => panic!("rw without the control verb must be denied; got {other:?}"),
    };
    assert_eq!(
        denial,
        AttachDenial::AttachForbidden {
            required: VERB_ATTACH_TERMINAL
        }
    );
    assert_eq!(denial.status(), 403);
    assert_eq!(denial.code(), "attach_forbidden");
    assert!(
        denial.message().contains(VERB_ATTACH_TERMINAL),
        "the refusal must name the verb the user lacks; got {}",
        denial.message()
    );

    // An operator with the control verb gets read-write.
    let operator = AttachGrants {
        attach_terminal: true,
        read_logs: true,
    };
    assert_eq!(
        decide(AttachMode::ReadWrite, "acme", &target, &operator),
        AttachDecision::Allow {
            mode: AttachMode::ReadWrite,
            verb: VERB_ATTACH_TERMINAL
        }
    );

    // Neither verb: even watching is refused, and the message names the verb
    // that would have sufficed rather than the stronger one.
    let nobody = AttachGrants::default();
    let denial = match decide(AttachMode::ReadOnly, "acme", &target, &nobody) {
        AttachDecision::Deny(denial) => denial,
        other => panic!("expected a denial, got {other:?}"),
    };
    assert_eq!(
        denial,
        AttachDenial::AttachForbidden {
            required: VERB_READ_LOGS
        }
    );
}

/// An unreachable executor is named, with when it was last seen.
#[test]
fn test_ws_terminal_reports_unreachable_executor_with_context() {
    let operator = AttachGrants {
        attach_terminal: true,
        read_logs: true,
    };

    let denial = match decide(
        AttachMode::ReadWrite,
        "acme",
        &remote_session("acme", false, Some(42_000)),
        &operator,
    ) {
        AttachDecision::Deny(denial) => denial,
        other => panic!("an unreachable executor must deny rather than hang; got {other:?}"),
    };

    assert_eq!(denial.status(), 503);
    assert_eq!(denial.code(), "executor_unreachable");
    let message = denial.message();
    assert!(
        message.contains("studio-mac"),
        "name the machine; got {message}"
    );
    assert!(
        message.contains("42000"),
        "and when it was last seen; got {message}"
    );

    // With no last-seen recorded it still names the machine rather than
    // falling back to a bare "unavailable".
    let denial = match decide(
        AttachMode::ReadWrite,
        "acme",
        &remote_session("acme", false, None),
        &operator,
    ) {
        AttachDecision::Deny(denial) => denial,
        other => panic!("expected a denial, got {other:?}"),
    };
    assert!(denial.message().contains("studio-mac"));

    // A reachable one is allowed.
    assert!(matches!(
        decide(
            AttachMode::ReadWrite,
            "acme",
            &remote_session("acme", true, Some(1)),
            &operator
        ),
        AttachDecision::Allow { .. }
    ));
}

/// A principal in another tenant cannot attach, and learns nothing by trying.
#[test]
fn test_ws_terminal_cross_tenant_attach_is_denied() {
    // Fully privileged — in their OWN tenant. Grants do not cross the boundary.
    let privileged = AttachGrants {
        attach_terminal: true,
        read_logs: true,
    };
    let target = local_session("acme");

    for mode in [AttachMode::ReadOnly, AttachMode::ReadWrite] {
        let denial = match decide(mode, "globex", &target, &privileged) {
            AttachDecision::Deny(denial) => denial,
            other => panic!("cross-tenant attach must be denied; got {other:?}"),
        };
        // 404, NOT 403: a "forbidden" would confirm the id exists, letting an
        // outsider enumerate sessions by comparing the two answers.
        assert_eq!(
            denial,
            AttachDenial::SessionNotFound,
            "a cross-tenant probe must not be distinguishable from a missing session"
        );
        assert_eq!(denial.status(), 404);
    }

    // Tenancy is checked before reachability too, so the error cannot be used
    // to probe which of another tenant's machines are online.
    let denial = match decide(
        AttachMode::ReadWrite,
        "globex",
        &remote_session("acme", false, Some(7)),
        &privileged,
    ) {
        AttachDecision::Deny(denial) => denial,
        other => panic!("expected a denial, got {other:?}"),
    };
    assert_eq!(
        denial,
        AttachDenial::SessionNotFound,
        "an outsider must not learn that acme's machine is offline"
    );
}

/// A session with nothing running is a 409, distinct from a missing one.
#[test]
fn a_session_with_no_live_execution_is_distinct_from_a_missing_one() {
    let operator = AttachGrants {
        attach_terminal: true,
        read_logs: true,
    };
    let finished = AttachTarget {
        org_id: "acme".to_string(),
        has_live_execution: false,
        executor: None,
    };

    let denial = match decide(AttachMode::ReadWrite, "acme", &finished, &operator) {
        AttachDecision::Deny(denial) => denial,
        other => panic!("expected a denial, got {other:?}"),
    };
    assert_eq!(denial, AttachDenial::NoLiveExecution);
    assert_eq!(denial.status(), 409);

    // Permission is checked BEFORE liveness, so an unauthorized caller cannot
    // use the difference between 403 and 409 to learn whether a session is
    // running.
    let nobody = AttachGrants::default();
    let denial = match decide(AttachMode::ReadWrite, "acme", &finished, &nobody) {
        AttachDecision::Deny(denial) => denial,
        other => panic!("expected a denial, got {other:?}"),
    };
    assert!(matches!(denial, AttachDenial::AttachForbidden { .. }));
}

/// Every attach is audited, not only the refusals.
#[test]
fn every_attach_decision_is_auditable() {
    let operator = AttachGrants {
        attach_terminal: true,
        read_logs: true,
    };
    let allowed = decide(
        AttachMode::ReadWrite,
        "acme",
        &local_session("acme"),
        &operator,
    );
    let denied = decide(
        AttachMode::ReadWrite,
        "globex",
        &local_session("acme"),
        &operator,
    );

    // A log that recorded only denials answers "who was turned away" but not
    // "who got in" — the question that matters after an incident.
    assert!(
        is_auditable(&allowed),
        "an allowed attach must still be logged"
    );
    assert!(is_auditable(&denied));
}

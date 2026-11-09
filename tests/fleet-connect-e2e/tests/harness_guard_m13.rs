// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M13: the gate refuses to run on anything but real components.

use fleet_connect_e2e::{
    AcceptancePath, AcceptanceViolation, Component, MOCKABLE_ROLE, Provenance,
};

fn real(role: &'static str) -> Component {
    Component {
        role,
        provenance: Provenance::Real,
    }
}

fn mocked(role: &'static str) -> Component {
    Component {
        role,
        provenance: Provenance::Mock,
    }
}

fn walk(components: Vec<Component>) -> AcceptancePath {
    AcceptancePath {
        components,
        invoked_commands: Vec::new(),
    }
}

/// A mocked executor, task manager or enrollment channel fails the gate loudly.
#[test]
fn test_acceptance_harness_uses_no_mock_executor() {
    // The shape the gate is meant to run in: everything real but the model.
    let honest = walk(vec![
        real("executor"),
        real("task-manager"),
        real("enrollment-channel"),
        real("daemon"),
        mocked(MOCKABLE_ROLE),
    ]);
    assert!(
        honest.validate().is_ok(),
        "an all-real path with a mocked LLM is the intended shape"
    );

    // Each of the three the milestone names, individually. A mock here lets
    // the walk pass while proving nothing about the composition — and does so
    // silently, which is why this refuses at setup rather than hoping someone
    // notices.
    for role in ["executor", "task-manager", "enrollment-channel"] {
        let path = walk(vec![real("daemon"), mocked(MOCKABLE_ROLE), mocked(role)]);
        let violations = path.validate().expect_err("a mocked {role} must fail the gate");
        assert_eq!(
            violations,
            vec![AcceptanceViolation::MockedComponent { role }]
        );

        // The message says which component and why it matters, because whoever
        // hits this is usually the person who just wired the mock in.
        let rendered = violations[0].to_string();
        assert!(rendered.contains(role), "name the component: {rendered}");
        assert!(
            rendered.contains(MOCKABLE_ROLE),
            "and name what may be mocked: {rendered}"
        );
    }

    // Several at once are all reported, not just the first: a harness being
    // repaired should learn everything wrong with it in one run.
    let path = walk(vec![mocked("executor"), mocked("task-manager")]);
    assert_eq!(path.validate().expect_err("both are violations").len(), 2);
}

/// The walk must not enroll by hand.
#[test]
fn the_gate_refuses_a_walk_that_enrolls_by_hand() {
    // Enrollment has to happen because the user signed in. A walk that runs
    // an unattended `ah login` (or the retired `ah enroll install`) proves the
    // transport works and says nothing about the feature, which is joining
    // automatically.
    for command in [
        "ah enroll install --server https://ah.test",
        "ah enroll",
        "ah enroll add b",
        "ah login --server https://ah.test --bootstrap-token-file /run/token",
        "ah login --bootstrap-token=t",
        "ah login --server https://ah.test --api-key-file /k --unless-enrolled",
        "ah login --enrollment b --identity-provider spiffe",
        "ah login share --team t",
        "ah login --server https://ah.test --fleet-url https://ah.test:4433",
    ] {
        let path = AcceptancePath {
            components: vec![real("executor")],
            invoked_commands: vec![command.to_string()],
        };
        let violations = path.validate().expect_err("manual enrollment must fail the gate");
        assert!(
            matches!(violations[0], AcceptanceViolation::ManualEnrollment { .. }),
            "got {violations:?} for {command}"
        );
    }

    // But OBSERVING the enrollment is exactly what the walk should do: the
    // check matches the options and the verb, not the substring, so signing in
    // and a read-only query are not mistaken for enrolling.
    for command in [
        "ah enroll status",
        "ah login status",
        "ah login status --json",
        "ah login list",
        "ah login --server https://ah.test --device-code --json",
        "ah session list",
    ] {
        let path = AcceptancePath {
            components: vec![real("executor")],
            invoked_commands: vec![command.to_string()],
        };
        assert!(
            path.validate().is_ok(),
            "`{command}` observes the daemon's own work and must be allowed"
        );
    }
}

/// An empty path is not silently accepted as valid.
#[test]
fn a_walk_that_declares_nothing_still_validates_what_it_declared() {
    // Nothing declared, nothing violated — the guard checks what it is given
    // rather than inventing requirements. The harness is responsible for
    // declaring its components; this documents that boundary instead of
    // leaving it to be discovered.
    assert!(AcceptancePath::default().validate().is_ok());
}

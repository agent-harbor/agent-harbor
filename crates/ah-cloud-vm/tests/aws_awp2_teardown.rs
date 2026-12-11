// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AWP2: teardown verification (`specs/Cloud-VM-AWS-Account-Contract.md`,
//! AWC-AREQ5 L1 and "Teardown verification";
//! `milestones/2026-11-25-AWS-Provisioning-Contract.milestones.org`).
//!
//! Mocks (`allowed_mocks`): the recording STS and EC2 endpoints
//! (`support::aws_fakes`), which verify every signature and keep an
//! inventory: `TerminateInstances` deletes the instance's volume and
//! interface, unless the endpoint is made to keep the volume;
//! `DeleteSecurityGroup` is refused while an instance uses the group, or
//! always when the endpoint is made to refuse. The adapter, the session, the
//! launch and the verification are the production code.
//!
//! - `aws_teardown_proves_nothing_remains_and_reports_what_does`: with the
//!   endpoint behaving, the teardown deletes the run's security group and
//!   succeeds only once the final describe of every kind by the run tag
//!   returns nothing; with the endpoint keeping one volume, it retries, then
//!   fails naming the volume's id. Vacuity guard: every describe the
//!   verification made is filtered by this run's tag, and the final ones
//!   follow the group's deletion. Negative control: another run's instance,
//!   volume, interface and group are not touched.
//! - `aws_teardown_reports_a_security_group_it_cannot_delete_apart_from_the_instance`
//!   (the manager's condition of 2026-12-04): when the group cannot be
//!   deleted, the instance's termination still succeeds as it is, and the
//!   verification reports the group as remaining, with the delete's error,
//!   separately. Vacuity guard: the deletes were attempted and refused.
//!
//! Falsifying mutation (recorded in the milestone): skipping the final
//! describe lets the leaking case pass and turns the first test red.

#![cfg(unix)]

#[path = "support/contract_world.rs"]
mod contract_world;
mod support;

use std::collections::BTreeMap;
use std::time::Duration;

use ah_cloud_vm::aws::{AwsEc2Orchestrator, AwsLaunchOptions};
use ah_cloud_vm::aws_ledger::{LedgerContents, LedgerEvent, RunLedger};
use ah_cloud_vm::aws_tags::AwsLimits;
use ah_cloud_vm::aws_teardown::{RemainingResource, TeardownPolicy};
use ah_vm::VmOrchestrator;
use contract_world::{World, context, ingress, opts};
use support::{TestLog, requests_for};

/// Fast retries: the fake answers at once.
const POLICY: TeardownPolicy = TeardownPolicy {
    attempts: 3,
    first_backoff: Duration::from_millis(10),
    max_backoff: Duration::from_millis(40),
};

/// A launch of `run` through the shared adapter: the run's adapter and its
/// instance.
fn launch(world: &World, run: &str) -> (AwsEc2Orchestrator, String) {
    let launch = world
        .shared(
            "us-east-1",
            AwsLimits::default(),
            ingress(),
            AwsLaunchOptions::default(),
        )
        .for_launch(context(run))
        .unwrap();
    let vm = launch.create_vm(&opts()).expect("the launch");
    (launch, vm)
}

/// The run ledger of `run` ([`ah_cloud_vm::aws_ledger`]).
fn ledger(world: &World, run: &str) -> LedgerContents {
    RunLedger::new(world.ledger_dir.path(), run).read().expect("the run's ledger")
}

/// The ids the endpoint holds for `run`, by kind.
fn held(world: &World, run: &str) -> Vec<(String, String, String)> {
    world.ec2.with_inventory(|inv| {
        inv.resources
            .iter()
            .filter(|r| r.tags.get("ah:run").map(String::as_str) == Some(run))
            .map(|r| (r.kind.clone(), r.id.clone(), r.state.clone()))
            .collect()
    })
}

const DESCRIBES: &[&str] = &[
    "DescribeInstances",
    "DescribeVolumes",
    "DescribeNetworkInterfaces",
    "DescribeAddresses",
    "DescribeSnapshots",
    "DescribeImages",
    "DescribeSecurityGroups",
    "DescribeKeyPairs",
];

#[test]
fn aws_teardown_proves_nothing_remains_and_reports_what_does() {
    let log = TestLog::new("aws_teardown_proves_nothing_remains_and_reports_what_does");
    let world = World::new();
    let (other, _) = launch(&world, "lease-awp2-td-other");
    let other_before = held(&world, "lease-awp2-td-other");
    assert_eq!(
        other_before.len(),
        4,
        "instance, volume, interface, group: {other_before:?}"
    );
    drop(other);

    // Behaving: terminate, then verify.
    let (run, vm) = launch(&world, "lease-awp2-td-ok");
    let group = held(&world, "lease-awp2-td-ok")
        .into_iter()
        .find(|(kind, ..)| kind == "security-group")
        .map(|(_, id, _)| id)
        .expect("the run's group");
    // The run's ledger holds the group, recorded by its create call.
    let recorded = ledger(&world, "lease-awp2-td-ok");
    assert!(
        recorded.created().any(|r| r.kind == "security-group"
            && r.id == group
            && r.call == "CreateSecurityGroup"),
        "{recorded:#?}"
    );
    let from = world.ec2.requests().len();
    run.delete_vm(&vm, true).expect("terminate");
    let report = run.verify_run_teardown(&POLICY).expect("a contract adapter names its run");
    log.line(format!("behaving: {report:?}"));
    // ... and the verification's deletion closed it: nothing of the run is
    // open in its ledger any more (the instance, its volume and interface
    // were closed by the termination).
    let recorded = ledger(&world, "lease-awp2-td-ok");
    assert!(
        recorded.closed().any(|r| r.kind == "security-group"
            && r.id == group
            && r.call == "DeleteSecurityGroup"),
        "{recorded:#?}"
    );
    assert!(recorded.open().is_empty(), "{recorded:#?}");
    assert!(report.verified, "{}", report.summary());
    assert_eq!(
        report.attempts, 2,
        "the group was deleted after the first describe"
    );
    assert!(
        held(&world, "lease-awp2-td-ok")
            .iter()
            .all(|(kind, _, state)| kind == "instance" && state == "terminated")
    );
    let requests = world.ec2.requests()[from..].to_vec();
    let deletes = requests_for(&requests, "DeleteSecurityGroup");
    assert_eq!(deletes.len(), 1);
    assert_eq!(deletes[0]["GroupId"], group);
    // Vacuity guard: every describe is filtered by this run's tag, each kind
    // was described twice, and the final describes follow the deletion.
    let mut last_delete = 0;
    let mut final_describes = BTreeMap::new();
    for (i, form) in requests.iter().map(|r| support::parse_form(&r.body)).enumerate() {
        let action = form["Action"].clone();
        if action == "DeleteSecurityGroup" {
            last_delete = i;
        }
        if DESCRIBES.contains(&action.as_str()) {
            assert_eq!(
                form.get("Filter.1.Name").map(String::as_str),
                Some("tag:ah:run")
            );
            assert_eq!(
                form.get("Filter.1.Value.1").map(String::as_str),
                Some("lease-awp2-td-ok"),
                "{action}"
            );
            assert!(
                !form.contains_key("Filter.2.Name"),
                "{action}: only the run tag"
            );
            final_describes.insert(action, i);
        }
    }
    assert_eq!(
        final_describes.len(),
        DESCRIBES.len(),
        "{final_describes:?}"
    );
    for kind in DESCRIBES {
        assert_eq!(requests_for(&requests, kind).len(), 2, "{kind}");
        assert!(
            final_describes[*kind] > last_delete,
            "{kind} follows the deletion"
        );
    }

    // Leaking: the endpoint keeps the instance's volume.
    world.ec2.with_inventory(|inv| inv.keep_volumes_after_termination = true);
    let (run, vm) = launch(&world, "lease-awp2-td-leak");
    let volume = held(&world, "lease-awp2-td-leak")
        .into_iter()
        .find(|(kind, ..)| kind == "volume")
        .map(|(_, id, _)| id)
        .expect("the run's volume");
    let from = world.ec2.requests().len();
    run.delete_vm(&vm, true).expect("terminate");
    let report = run.verify_run_teardown(&POLICY).unwrap();
    log.line(format!("leaking: {report:?}"));
    assert!(!report.verified);
    assert_eq!(report.attempts, 3);
    assert_eq!(
        report.remaining,
        vec![RemainingResource {
            kind: "volume".into(),
            id: volume.clone(),
        }]
    );
    assert_eq!(
        requests_for(&world.ec2.requests()[from..], "DescribeVolumes").len(),
        3,
        "retried"
    );
    let err = report.into_result().expect_err("an unverified teardown fails");
    assert!(err.to_string().contains(&volume), "{err}");

    // Negative control: the other run is untouched by both teardowns.
    assert_eq!(held(&world, "lease-awp2-td-other"), other_before);
}

#[test]
fn aws_teardown_reports_a_security_group_it_cannot_delete_apart_from_the_instance() {
    let log = TestLog::new(
        "aws_teardown_reports_a_security_group_it_cannot_delete_apart_from_the_instance",
    );
    let world = World::new();
    world.ec2.with_inventory(|inv| inv.refuse_security_group_deletes = true);
    let (run, vm) = launch(&world, "lease-awp2-td-group");
    // The instance's own teardown result, as it is.
    run.delete_vm(&vm, true).expect("the instance's termination succeeds");
    let report = run.verify_run_teardown(&POLICY).unwrap();
    log.line(format!("{report:?}"));
    assert!(!report.verified);
    assert_eq!(report.remaining.len(), 1, "{report:?}");
    assert_eq!(report.remaining[0].kind, "security-group");
    assert!(
        report.errors.iter().any(|e| e.contains("DependencyViolation")),
        "{report:?}"
    );
    assert!(report.summary().contains(&report.remaining[0].id));
    // The instance is reported terminated, not remaining.
    assert!(!report.remaining.iter().any(|r| r.kind == "instance"));
    // The run's ledger keeps the group open, with each refused deletion
    // recorded as `teardown-failed`.
    let recorded = ledger(&world, "lease-awp2-td-group");
    let open: Vec<(&str, &str)> =
        recorded.open().iter().map(|r| (r.kind.as_str(), r.id.as_str())).collect();
    assert_eq!(
        open,
        [("security-group", report.remaining[0].id.as_str())],
        "{recorded:#?}"
    );
    assert_eq!(
        recorded
            .records
            .iter()
            .filter(|r| r.event == LedgerEvent::TeardownFailed
                && r.call == "DeleteSecurityGroup"
                && r.error.as_deref().is_some_and(|e| e.contains("DependencyViolation")))
            .count(),
        2,
        "{recorded:#?}"
    );
    assert!(
        held(&world, "lease-awp2-td-group")
            .iter()
            .any(|(kind, _, state)| kind == "instance" && state == "terminated")
    );
    // Vacuity guard: the deletes were attempted (each retry) and refused.
    assert_eq!(
        requests_for(&world.ec2.requests(), "DeleteSecurityGroup").len(),
        2,
        "attempted before each retry"
    );
}

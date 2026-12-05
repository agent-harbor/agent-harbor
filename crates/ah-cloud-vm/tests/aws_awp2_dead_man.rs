// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AWP2: the guest's own dead-man (`specs/Cloud-VM-AWS-Account-Contract.md`,
//! AWC-AREQ5 L2; `milestones/2026-11-25-AWS-Provisioning-Contract.milestones.org`,
//! `aws_instance_dead_man_terminates_at_the_deadline`).
//!
//! A contract launch of the plain base image goes through the production
//! adapter (`for_launch`, a minted session, `launch_plain_base`) against the
//! recording EC2 endpoint; the user data it sends is then booted, unchanged,
//! on a local QEMU/KVM VM of the pinned plain base image (Canonical's Ubuntu
//! 24.04, NSP7's harness `nsp7_support/vm.rs`) standing in for the instance.
//! No client talks to the VM after it starts: the user data's schedule alone
//! must power it off at the deadline, which on EC2, with the
//! `InstanceInitiatedShutdownBehavior=terminate` the launch carries, ends the
//! instance. QEMU exits when its guest powers off, so the VM's exit is the
//! power-off.
//!
//! - Vacuity guard: both VMs are shown running just before the first deadline
//!   (so the power-off is the schedule's, not an early failure).
//! - Negative control (the milestone's original one, "a launch without a
//!   deadline is refused", is stale since the manager's decision of
//!   2026-12-03: such a launch takes the request time plus
//!   `limits.max_deadline`): a VM whose user data carries a deadline three
//!   minutes later is still running at the first deadline, and powers off at
//!   its own; and each launch's schedule is the `ah:deadline` tag's value.
//! - Falsifying mutation (performed by hand, recorded in the milestone):
//!   removing the schedule from the dead-man's script leaves the first VM
//!   running past its deadline and turns the test red.
//!
//! allowed_mocks: the recording STS and EC2 endpoints (`support::aws_fakes`)
//! stand in for AWS, which costs money and cannot run here; the local VM
//! stands in for the EC2 instance. Gated like NSP7's VM tests
//! (`AH_NSP7_VM_GATE=1`, `just test-awp2-dead-man`); off the gate the test
//! prints `SKIP-LOUD … NOT RUN`, which is not a pass.

#![cfg(target_os = "linux")]

#[path = "support/contract_world.rs"]
mod contract_world;
mod support;

#[path = "../../ah-reprobuild-cache/tests/nsp7_support/vm.rs"]
mod vm;

use std::collections::BTreeMap;
use std::time::Duration;

use ah_cloud_vm::aws::AwsLaunchOptions;
use ah_cloud_vm::aws_tags::AwsLimits;
use chrono::{DateTime, Utc};
use contract_world::{
    World, access, context, deadline_tag, ingress, opts, scheduled_deadlines, spec_tags, user_data,
};
use support::TestLog;

/// How long after its deadline a VM may take to power off: the dead-man's
/// poll period, the guest's shutdown and QEMU's exit.
const POWER_OFF_WITHIN: Duration = Duration::from_secs(90);

fn gate(test: &str) -> bool {
    if std::env::var("AH_NSP7_VM_GATE").as_deref() == Ok("1") {
        return true;
    }
    vm::note(format!(
        "SKIP-LOUD {test}: NOT RUN. Set AH_NSP7_VM_GATE=1 (just test-awp2-dead-man) to boot \
         the local VM."
    ));
    false
}

/// A contract plain base launch with `deadline`, through the production
/// adapter: its `RunInstances` form.
fn launch(world: &World, lease: &str, deadline: DateTime<Utc>) -> BTreeMap<String, String> {
    let shared = world.shared(
        "us-east-1",
        AwsLimits::default(),
        ingress(),
        AwsLaunchOptions::default(),
    );
    let from = world.ec2.requests().len();
    shared
        .for_launch(context(lease))
        .unwrap()
        .with_deadline(deadline)
        .unwrap()
        .launch_plain_base(
            &opts(),
            &access(),
            &BTreeMap::new(),
            Some(lease),
            &AwsLaunchOptions::default(),
            // As the NSP7 bundle delivery asks; the contract overrides it.
            false,
        )
        .expect("the plain base launch");
    let runs = world.run_instances_since(from);
    assert_eq!(runs.len(), 1);
    runs.into_iter().next().unwrap()
}

fn sleep_until(at: DateTime<Utc>) {
    while Utc::now() < at {
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Wait until `vm` exits or `until` passes; whether it exited.
fn exits_by(vm: &mut vm::VmProcess, until: DateTime<Utc>) -> Option<DateTime<Utc>> {
    loop {
        if vm.exited().is_some() {
            return Some(Utc::now());
        }
        if Utc::now() >= until {
            return None;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn serial_tail(vm: &vm::VmProcess) -> String {
    let text = std::fs::read_to_string(vm.serial_log()).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(40)..].join("\n")
}

#[test]
fn aws_instance_dead_man_terminates_at_the_deadline() {
    let test = "aws_instance_dead_man_terminates_at_the_deadline";
    if !gate(test) {
        return;
    }
    let log = TestLog::new(test);
    // The pinned image first (downloaded once into the target directory), so
    // its download never eats into the deadlines.
    let _ = vm::base_image();
    let world = World::new();

    // Deadlines in the near future, whole seconds as the tag carries them:
    // time to boot, and a second VM three minutes later.
    let now: DateTime<Utc> = deadline_tag(Utc::now()).parse().unwrap();
    let first = now + chrono::Duration::seconds(210);
    let second = first + chrono::Duration::seconds(180);
    let mut docs = Vec::new();
    for (lease, deadline) in [
        ("lease-awp2-dm-first", first),
        ("lease-awp2-dm-second", second),
    ] {
        let form = launch(&world, lease, deadline);
        // The launch parameters carry the terminate-on-shutdown behaviour.
        assert_eq!(
            form.get("InstanceInitiatedShutdownBehavior").map(String::as_str),
            Some("terminate"),
            "{lease}"
        );
        let tag = spec_tags(&form, "instance")["ah:deadline"].clone();
        assert_eq!(tag, deadline_tag(deadline), "{lease}");
        let text = user_data(&form);
        // The schedule is the tag's value.
        assert_eq!(scheduled_deadlines(&text), vec![tag], "{lease}");
        log.line(format!("{lease} user data:\n{text}"));
        docs.push(text);
    }

    let mut first_vm = vm::VmProcess::start("awp2-dm-first", &docs[0], vm::free_port());
    let mut second_vm = vm::VmProcess::start("awp2-dm-second", &docs[1], vm::free_port());
    vm::note(format!(
        "[awp2] booted the stand-ins; deadlines {} and {}",
        deadline_tag(first),
        deadline_tag(second)
    ));

    // Vacuity guard: both are running just before the first deadline.
    sleep_until(first - chrono::Duration::seconds(15));
    assert!(
        first_vm.exited().is_none(),
        "the first VM stopped before its deadline:\n{}",
        serial_tail(&first_vm)
    );
    assert!(second_vm.exited().is_none(), "the second VM stopped early");
    log.line(format!("both running at {}", Utc::now()));

    // The first powers off at its deadline, with no client present.
    let off = exits_by(
        &mut first_vm,
        first + chrono::Duration::from_std(POWER_OFF_WITHIN).unwrap(),
    );
    log.line(format!("first VM exit: {off:?}"));
    let off = off.unwrap_or_else(|| {
        panic!(
            "the first VM is still running {}s past its deadline {}:\n{}",
            POWER_OFF_WITHIN.as_secs(),
            deadline_tag(first),
            serial_tail(&first_vm)
        )
    });
    assert!(off >= first - chrono::Duration::seconds(15), "{off}");

    // Negative control: the later deadline is still running at the first
    // one, and powers off at its own.
    assert!(
        second_vm.exited().is_none(),
        "the second VM (deadline {}) stopped at the first deadline",
        deadline_tag(second)
    );
    sleep_until(second - chrono::Duration::seconds(15));
    assert!(
        second_vm.exited().is_none(),
        "the second VM stopped before its deadline"
    );
    let off = exits_by(
        &mut second_vm,
        second + chrono::Duration::from_std(POWER_OFF_WITHIN).unwrap(),
    );
    log.line(format!("second VM exit: {off:?}"));
    assert!(
        off.is_some(),
        "the second VM is still running past its deadline:\n{}",
        serial_tail(&second_vm)
    );
}

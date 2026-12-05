// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AWP2: `ah` refuses a launch that would take the account's `ah:managed`
//! instances past `limits.instances` or their vCPUs past `limits.vcpus`,
//! counted from the account, before any create call (AWC-AREQ5 L5 as
//! amended). `specs/Cloud-VM-AWS-Account-Contract.md`,
//! `milestones/2026-11-25-AWS-Provisioning-Contract.milestones.org`.
//!
//! Mocks (`allowed_mocks`): AWS has no local mode for STS or EC2, so each is
//! the AWP1 recording endpoint (`support::aws_fakes`). Every request is
//! verified by recomputing its SigV4 signature; the EC2 one holds an account
//! of instances and answers `DescribeInstances` by EC2's filter rules, a page
//! at a time, and `DescribeInstanceTypes` with the published vCPU counts. The
//! adapter, the session minting (`web-identity`) and the count are the
//! production code, reached through the shared adapter's `for_launch` as the
//! daemon's launches reach it.
//!
//! `aws_launch_refuses_beyond_the_instance_and_vcpu_limits`: the account holds
//! instances other runs launched (no state of this process knows them) and
//! instances that must not count (unmanaged, `ah:managed=false`, stopped,
//! shutting down, terminated). A launch one instance past `limits.instances`
//! is refused, and so is one whose requested type's vCPUs take the total past
//! `limits.vcpus`, each with no create call and a diagnostic naming the limit;
//! a launch that reaches both limits exactly proceeds with its tags, and the
//! instance it created then counts against the next launch. Vacuity guard:
//! the endpoint saw the describe calls with the `ah:managed` and state
//! filters, over more than one page, and the instances counted are exactly
//! the seeded ones that should count.
//!
//! Falsifying mutations (performed by hand, recorded in the milestone file):
//! counting only this run's instances, admitting one instance past the limit,
//! and leaving out the requested type's vCPUs each turn the test red.

#![cfg(unix)]

mod support;

use std::collections::{BTreeMap, BTreeSet};

use ah_cloud_vm::aws::{AwsEc2Config, AwsEc2Orchestrator, AwsEnvironment};
use ah_cloud_vm::aws_session::{
    AwsCredentialConfig, AwsCredentialSource, AwsSessionContext, CredentialSelection,
    WebIdentityConfig,
};
use ah_cloud_vm::aws_tags::AwsLimits;
use ah_cloud_vm::{CloudOrchestrator, UserDataLaunch};
use ah_vm::{VmCreateOptions, VmError, VmId};
use support::aws_fakes::{Ec2Fake, StsFake, event_log, key_store};
use support::{TestLog, action_of, requests_for};

const ACCOUNT: &str = "123456789012";
const PROVISIONER_ROLE: &str = "arn:aws:iam::123456789012:role/ah-provisioner";
const OIDC_TOKEN: &str = "awp2-limits-oidc-token";
const OTHER_RUN: &str = "lease-awp2-another-run";

struct World {
    _sts: StsFake,
    ec2: Ec2Fake,
    _dir: tempfile::TempDir,
    shared: AwsEc2Orchestrator,
}

impl World {
    /// The daemon's shared adapter (`web-identity`) with `limits`.
    fn new(limits: AwsLimits) -> Self {
        let keys = key_store();
        let events = event_log();
        let sts = StsFake::start(keys.clone(), events.clone(), ACCOUNT);
        sts.allow_role(PROVISIONER_ROLE);
        sts.accept_web_identity_token(OIDC_TOKEN);
        let ec2 = Ec2Fake::start(keys, events);
        let dir = tempfile::tempdir().unwrap();
        let token_file = dir.path().join("oidc-token");
        std::fs::write(&token_file, OIDC_TOKEN).unwrap();
        let shared = AwsEc2Orchestrator::from_session_credentials(
            AwsEnvironment {
                endpoint_sts: Some(sts.url().to_string()),
                region: Some("us-east-1".to_string()),
                ..AwsEnvironment::default()
            },
            AwsEc2Config {
                endpoint_override: Some(ec2.url().to_string()),
                credential: AwsCredentialConfig {
                    selection: CredentialSelection::Session(AwsCredentialSource::WebIdentity),
                    role_arn: Some(PROVISIONER_ROLE.to_string()),
                    web_identity: WebIdentityConfig {
                        token_file: Some(token_file),
                        role_arn: None,
                    },
                    ..AwsCredentialConfig::default()
                },
                limits,
                ..AwsEc2Config::default()
            },
            None,
        )
        .expect("the shared adapter");
        Self {
            _sts: sts,
            ec2,
            _dir: dir,
            shared,
        }
    }

    /// One launch of `instance_type` as `lease`, through `for_launch`.
    fn launch(&self, lease: &str, instance_type: &str) -> Result<VmId, VmError> {
        let opts = VmCreateOptions {
            name: Some("ah-awp2-limits-vm"),
            image: "ami-0awp2limits",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: Vec::new(),
            ssh_user: None,
            cloud_init: None,
        };
        self.shared
            .for_launch(AwsSessionContext::for_launch(lease, None).expect("a valid context"))?
            .create_vm_with_user_data(
                &opts,
                &UserDataLaunch {
                    user_data: "#!/bin/sh\ntrue\n".into(),
                    flavor: Some(instance_type.into()),
                    terminate_on_guest_shutdown: true,
                },
                &BTreeMap::new(),
                &format!("client-token-{lease}"),
            )
    }

    fn run_instances(&self) -> usize {
        requests_for(&self.ec2.requests(), "RunInstances").len()
    }
}

/// The `DescribeInstances` requests made since `from` (an index into the
/// endpoint's records).
fn describes_since(ec2: &Ec2Fake, from: usize) -> Vec<BTreeMap<String, String>> {
    requests_for(&ec2.requests()[from..], "DescribeInstances")
}

/// The vacuity guard on one count: every `DescribeInstances` of it filtered
/// by `ah:managed=true` and the counted states, and the count paged.
fn assert_counted_from_the_account(log: &TestLog, ec2: &Ec2Fake, from: usize, what: &str) {
    let describes = describes_since(ec2, from);
    log.line(format!("{what}: DescribeInstances {describes:?}"));
    assert!(
        describes.len() >= 2,
        "{what}: the count read every page: {describes:?}"
    );
    for form in &describes {
        assert_eq!(
            form.get("Filter.1.Name").map(String::as_str),
            Some("tag:ah:managed")
        );
        assert_eq!(
            form.get("Filter.1.Value.1").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            form.get("Filter.2.Name").map(String::as_str),
            Some("instance-state-name")
        );
        let states: BTreeSet<&str> = (1..)
            .map_while(|n| form.get(&format!("Filter.2.Value.{n}")))
            .map(String::as_str)
            .collect();
        assert_eq!(states, ["pending", "running", "stopping"].into());
        assert!(
            !form.keys().any(|k| form[k] == "tag:ah:run"),
            "{what}: the count is not narrowed to a run: {form:?}"
        );
    }
    assert!(
        describes[1..].iter().all(|f| f.contains_key("NextToken")),
        "{what}: the later describes follow nextToken"
    );
}

#[test]
fn aws_launch_refuses_beyond_the_instance_and_vcpu_limits() {
    let log = TestLog::new("aws_launch_refuses_beyond_the_instance_and_vcpu_limits");
    // The launches below request types outside the default instance-type
    // allowlist (`[cloud.aws.limits] instance-types`, AWP2's launch
    // parameters), which is checked first and would refuse them before the
    // count: the operator's configuration admits them, so that what refuses
    // or admits each launch here is the instance and vCPU limits.
    let limits = AwsLimits {
        instances: 3,
        vcpus: 8,
        instance_types: ["t3.micro", "m5.xlarge", "m5.2xlarge"].map(String::from).to_vec(),
        ..AwsLimits::default()
    };
    let world = World::new(limits);
    // One instance a page, so the count must follow `nextToken`.
    world.ec2.set_page_size(1);
    world.ec2.record_launches();
    let managed = |run: &'static str| vec![("ah:managed", "true"), ("ah:run", run)];
    // Another run's instances (another host's, or this host's before a
    // restart): nothing local knows them, the account does.
    world.ec2.seed_instance("i-other-a", "m5.large", "running", &managed(OTHER_RUN));
    world
        .ec2
        .seed_instance("i-other-b", "t3.medium", "pending", &managed(OTHER_RUN));
    world.ec2.seed_instance(
        "i-other-c",
        "t3.micro",
        "stopping",
        &managed("lease-awp2-third"),
    );
    // Negative control: none of these count.
    world
        .ec2
        .seed_instance("i-unmanaged", "c5.4xlarge", "running", &[("Name", "prod")]);
    world.ec2.seed_instance(
        "i-managed-false",
        "m5.2xlarge",
        "running",
        &[("ah:managed", "false")],
    );
    world
        .ec2
        .seed_instance("i-stopped", "m5.2xlarge", "stopped", &managed(OTHER_RUN));
    world.ec2.seed_instance(
        "i-shutting",
        "m5.2xlarge",
        "shutting-down",
        &managed(OTHER_RUN),
    );
    world.ec2.seed_instance(
        "i-terminated",
        "m5.2xlarge",
        "terminated",
        &managed(OTHER_RUN),
    );

    // The doctor's view (AWP3): the limits and the counts.
    let from = world.ec2.requests().len();
    let usage = world.shared.limit_usage().expect("the usage");
    log.line(format!("usage: {usage:?}"));
    let ids: BTreeSet<&str> = usage.instances.iter().map(|i| i.instance_id.as_str()).collect();
    assert_eq!(ids, ["i-other-a", "i-other-b", "i-other-c"].into());
    assert_eq!((usage.instance_count(), usage.vcpu_count()), (3, 6));
    assert_eq!((usage.max_instances, usage.max_vcpus), (3, 8));
    assert_counted_from_the_account(&log, &world.ec2, from, "usage");

    // One instance past limits.instances: refused, no create call.
    let (from, creates) = (world.ec2.requests().len(), world.run_instances());
    let err = world.launch("lease-awp2-limits-1", "t3.micro").expect_err(
        "a fourth instance is past limits.instances = 3, counted from another run's three",
    );
    let text = err.to_string();
    log.line(format!("past limits.instances: {text}"));
    assert_eq!(world.run_instances(), creates, "no create call: {text}");
    assert!(text.contains("limits.instances = 3"), "{text}");
    assert!(text.contains("3 already count"), "{text}");
    assert!(text.contains("t3.micro"), "names the request: {text}");
    for id in ["i-other-a", "i-other-b", "i-other-c"] {
        assert!(text.contains(id), "names the counted {id}: {text}");
    }
    assert!(
        !text.contains("i-stopped") && !text.contains("i-unmanaged"),
        "{text}"
    );
    assert_counted_from_the_account(&log, &world.ec2, from, "launch 1");

    // Two count now (4 vCPUs). The requested type's vCPUs make the
    // difference: 8 more is past limits.vcpus = 8, refused with no create.
    world.ec2.set_state("i-other-c", "terminated");
    let (from, creates) = (world.ec2.requests().len(), world.run_instances());
    let err = world
        .launch("lease-awp2-limits-2", "m5.2xlarge")
        .expect_err("4 + 8 vCPUs is past limits.vcpus = 8");
    let text = err.to_string();
    log.line(format!("past limits.vcpus: {text}"));
    assert_eq!(world.run_instances(), creates, "no create call: {text}");
    assert!(text.contains("limits.vcpus = 8"), "{text}");
    assert!(text.contains("to 12"), "{text}");
    assert!(text.contains("4 vCPUs already count"), "{text}");
    assert!(text.contains("m5.2xlarge (8 vCPUs)"), "{text}");
    let types = requests_for(&world.ec2.requests()[from..], "DescribeInstanceTypes");
    assert!(
        types.iter().any(|f| f.values().any(|v| v == "m5.2xlarge")),
        "the requested type's vCPUs were looked up: {types:?}"
    );
    assert_counted_from_the_account(&log, &world.ec2, from, "launch 2");

    // Exactly at both limits (3 instances, 4 + 4 = 8 vCPUs): proceeds, and
    // its create carries the contract's tags.
    let creates = world.run_instances();
    let vm = world
        .launch("lease-awp2-limits-3", "m5.xlarge")
        .expect("a launch reaching both limits exactly proceeds");
    assert_eq!(
        world.run_instances(),
        creates + 1,
        "the create call was made"
    );
    let run = requests_for(&world.ec2.requests(), "RunInstances").pop().unwrap();
    log.line(format!("admitted RunInstances: {run:?}"));
    assert_eq!(
        run.get("InstanceType").map(String::as_str),
        Some("m5.xlarge")
    );
    let launched = world.ec2.instances().into_iter().find(|i| i.id == vm).unwrap();
    assert_eq!(
        launched.tags.get("ah:managed").map(String::as_str),
        Some("true")
    );
    assert_eq!(
        launched.tags.get("ah:run").map(String::as_str),
        Some("lease-awp2-limits-3")
    );

    // The instance it created counts against the next launch: refused.
    let creates = world.run_instances();
    let err = world
        .launch("lease-awp2-limits-4", "t3.micro")
        .expect_err("the account is at limits.instances again");
    log.line(format!("after the admitted launch: {err}"));
    assert_eq!(world.run_instances(), creates);
    assert!(err.to_string().contains("limits.instances = 3"), "{err}");
    assert!(err.to_string().contains(&vm), "{err}");

    // Every EC2 call was signed and accepted.
    assert!(world.ec2.signers().iter().all(Result::is_ok));
    let actions: Vec<String> = world.ec2.requests().iter().map(action_of).collect();
    log.line(format!("ec2 actions: {actions:?}"));
}

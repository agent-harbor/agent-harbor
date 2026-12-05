// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore bootcmd AAAAIK clientkeyclientkeyclientkey hostkeyhostkeyhostkeyhost EAAAAA Blbn Xktdj

//! AWP2: the contract's launch parameters (`specs/Cloud-VM-AWS-Account-Contract.md`,
//! "Launch parameters", AWC-AREQ5 L2 and L5;
//! `milestones/2026-11-25-AWS-Provisioning-Contract.milestones.org`).
//!
//! Mocks (`allowed_mocks`): AWS has no local mode for STS or EC2, so each is
//! the AWP1 recording endpoint (`support::aws_fakes`), which verifies every
//! request's SigV4 signature and keeps an inventory of what was created. The
//! vault is a real `ah_vault::Vault`; the adapter, session minting, tagging,
//! launch parameters and user data are the production code, reached through
//! the shared adapter's `for_launch` exactly as the daemon's launches are.
//! That the user data's schedule really powers a machine off is
//! `aws_instance_dead_man_terminates_at_the_deadline` (a real local VM).
//!
//! - `aws_contract_launch_terminates_and_schedules_the_dead_man_at_the_tag_deadline`:
//!   the session image's launch, the plain base launch (whose caller asks
//!   *not* to terminate on shutdown, as the NSP7 bundle delivery does) and a
//!   plain user-data script each send `InstanceInitiatedShutdownBehavior=terminate`,
//!   the root volume with `DeleteOnTermination=true`, the run's own security
//!   group, and user data whose dead-man is scheduled at exactly the
//!   `ah:deadline` tag's value; the session image's BI1 payload is still
//!   what its reader extracts. Vacuity guard: the three `RunInstances` are
//!   recorded and each carries one dead-man. Negative control: the same
//!   three launches on the legacy chain carry none of it.
//! - `aws_launch_refuses_outside_the_region_and_instance_type_allowlists`:
//!   an instance type or a region outside `[cloud.aws.limits]` is refused
//!   with a diagnostic naming the key, before any create call (before any
//!   EC2 call at all). Negative control: the same launch with the allowlist
//!   widened proceeds. Vacuity guard: the proceeding launch's creates are
//!   recorded.
//! - `aws_per_run_security_group_admits_the_configured_ingress_only`: the
//!   group is created with the contract's tags in the call, in the
//!   configured subnet's VPC, admitting TCP 22 from exactly the configured
//!   CIDRs; with no ingress it admits nothing and a plain base launch (which
//!   needs SSH) is refused before any AWS call naming
//!   `cloud.aws.network.ingress`; configured `security-group-ids` create
//!   none. Every created id (the group's too) is reported by the one
//!   create path's log line, which AWP2's ledger records from. Vacuity
//!   guard: the endpoint's inventory holds the group with the tags asserted.
//!
//! Falsifying mutations are recorded in the milestone file.

#![cfg(unix)]

#[path = "support/contract_world.rs"]
mod contract_world;
mod support;

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::{Arc, Mutex};

use ah_cloud_vm::CloudOrchestrator;
use ah_cloud_vm::UserDataLaunch;
use ah_cloud_vm::aws::{AwsEc2Orchestrator, AwsLaunchOptions};
use ah_cloud_vm::aws_launch_contract::AwsNetwork;
use ah_cloud_vm::aws_tags::AwsLimits;
use ah_vm::VmOrchestrator;
use chrono::Utc;
use contract_world::{
    CLIENT_KEY, INGRESS, INGRESS_V6, SESSION_ID, World, access, bootstrap, cloud_configs, context,
    deadline_tag, ingress, opts, scheduled_deadlines, spec_tags, user_data,
};
use support::{TestLog, requests_for};

/// Captures the `tracing` events a closure emits, as text.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
    type Writer = Capture;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

fn with_log<T>(f: impl FnOnce() -> T) -> (T, String) {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer(capture.clone())
        .finish();
    let out = tracing::subscriber::with_default(subscriber, f);
    let text = String::from_utf8_lossy(&capture.0.lock().unwrap()).to_string();
    (out, text)
}

/// Launch the three shapes through `orch`: the session image, the plain base
/// (asking not to terminate on shutdown, as the NSP7 bundle delivery does)
/// and a plain user-data script.
fn launch_three(orch: &AwsEc2Orchestrator, tags: &BTreeMap<String, String>) {
    orch.create_vm_with_idempotency(&opts(), &bootstrap(), tags, "token-awp2-image")
        .expect("the session image launch");
    orch.launch_plain_base(
        &opts(),
        &access(),
        tags,
        Some("token-awp2-plain"),
        &AwsLaunchOptions::default(),
        false,
    )
    .expect("the plain base launch");
    orch.create_vm_with_user_data(
        &opts(),
        &UserDataLaunch {
            user_data: "#!/bin/sh\necho awp2-job\n".into(),
            flavor: Some("t3.small".into()),
            terminate_on_guest_shutdown: false,
        },
        tags,
        "token-awp2-script",
    )
    .expect("the user-data launch");
}

#[test]
fn aws_contract_launch_terminates_and_schedules_the_dead_man_at_the_tag_deadline() {
    let log = TestLog::new(
        "aws_contract_launch_terminates_and_schedules_the_dead_man_at_the_tag_deadline",
    );
    let world = World::new();
    let shared = world.shared(
        "us-east-1",
        AwsLimits::default(),
        ingress(),
        AwsLaunchOptions::default(),
    );
    let deadline = Utc::now() + chrono::Duration::minutes(90);
    let launch = shared
        .for_launch(context("lease-awp2-deadman"))
        .unwrap()
        .with_deadline(deadline)
        .unwrap();
    let from = world.ec2.requests().len();
    launch_three(&launch, &BTreeMap::new());

    let runs = world.run_instances_since(from);
    // Vacuity guard: the three launches reached the endpoint.
    assert_eq!(runs.len(), 3, "three RunInstances");
    let groups = requests_for(&world.ec2.requests()[from..], "CreateSecurityGroup");
    assert_eq!(groups.len(), 3, "one per-run group per launch call");
    let run_group = world.ec2.with_inventory(|inv| {
        inv.resources
            .iter()
            .find(|r| r.kind == "security-group")
            .map(|r| r.id.clone())
            .expect("the run's group exists")
    });
    for (shape, form) in ["image", "plain base", "script"].iter().zip(&runs) {
        log.line(format!("{shape}: {form:?}"));
        assert_eq!(
            form.get("InstanceInitiatedShutdownBehavior").map(String::as_str),
            Some("terminate"),
            "{shape}: terminate on guest shutdown"
        );
        assert_eq!(
            form.get("BlockDeviceMapping.1.Ebs.DeleteOnTermination").map(String::as_str),
            Some("true"),
            "{shape}: the root volume is deleted on termination"
        );
        assert_eq!(
            form.get("BlockDeviceMapping.1.DeviceName").map(String::as_str),
            Some("/dev/xvda"),
            "{shape}: the mapping names the AMI's root device"
        );
        assert_eq!(
            form.get("SecurityGroupId.1"),
            Some(&run_group),
            "{shape}: the run's own security group"
        );
        assert!(!form.contains_key("SecurityGroupId.2"), "{shape}: only it");
        let tag = spec_tags(form, "instance")
            .get("ah:deadline")
            .cloned()
            .expect("the instance carries ah:deadline");
        assert_eq!(tag, deadline_tag(deadline), "{shape}");
        let text = user_data(form);
        log.line(format!("{shape} user data:\n{text}"));
        assert_eq!(
            scheduled_deadlines(&text),
            vec![tag.clone()],
            "{shape}: one dead-man, scheduled at the ah:deadline tag's value"
        );
    }
    // The session image's reader still finds the BI1 payload where it looks
    // (`write_files[0].content`, `bootstrap_from_carrier.rs`).
    let image_doc: serde_yaml::Value =
        serde_yaml::from_str(&cloud_configs(&user_data(&runs[0]))[0]).unwrap();
    let payload: serde_json::Value =
        serde_json::from_str(image_doc["write_files"][0]["content"].as_str().unwrap()).unwrap();
    assert_eq!(payload["vm_id"], "ah-awp2-launch-vm");
    // The plain base keeps its access document and its JSON form.
    let plain = user_data(&runs[1]);
    let plain_doc: serde_json::Value =
        serde_json::from_str(plain.strip_prefix("#cloud-config\n").unwrap()).unwrap();
    assert_eq!(plain_doc["ssh_authorized_keys"][0], CLIENT_KEY);
    // The script still runs, as its own part.
    assert!(user_data(&runs[2]).contains("#!/bin/sh\necho awp2-job\n"));

    // Negative control: the legacy chain applies none of the contract.
    let legacy = world.legacy(ingress());
    let from = world.ec2.requests().len();
    launch_three(&legacy, &BTreeMap::new());
    let runs = world.run_instances_since(from);
    assert_eq!(runs.len(), 3);
    assert!(requests_for(&world.ec2.requests()[from..], "CreateSecurityGroup").is_empty());
    for (shape, form) in ["image", "plain base", "script"].iter().zip(&runs) {
        assert!(scheduled_deadlines(&user_data(form)).is_empty(), "{shape}");
        assert!(!form.contains_key("SecurityGroupId.1"), "{shape}");
        assert!(
            !form.contains_key("BlockDeviceMapping.1.Ebs.DeleteOnTermination"),
            "{shape}"
        );
    }
    // As before the contract: the session image terminates, the plain base
    // and the script launches follow their callers (both asked not to).
    let terminate: Vec<Option<&str>> = runs
        .iter()
        .map(|f| f.get("InstanceInitiatedShutdownBehavior").map(String::as_str))
        .collect();
    assert_eq!(terminate, [Some("terminate"), None, None]);
}

#[test]
fn aws_launch_refuses_outside_the_region_and_instance_type_allowlists() {
    let log = TestLog::new("aws_launch_refuses_outside_the_region_and_instance_type_allowlists");
    let world = World::new();
    let large = AwsLaunchOptions {
        instance_type: Some("m5.xlarge".to_string()),
        ..AwsLaunchOptions::default()
    };

    // An instance type outside the default allowlist.
    let shared = world.shared(
        "us-east-1",
        AwsLimits::default(),
        ingress(),
        AwsLaunchOptions::default(),
    );
    let (before, creates) = (world.ec2.requests().len(), world.create_calls());
    let err = shared
        .for_launch(context("lease-awp2-type"))
        .unwrap()
        .create_vm_with_launch_options(&opts(), &bootstrap(), &BTreeMap::new(), None, &large)
        .expect_err("m5.xlarge is not allowed by default");
    log.line(format!("type: {err}"));
    assert!(
        err.to_string().contains("cloud.aws.limits.instance-types"),
        "{err}"
    );
    assert!(err.to_string().contains("m5.xlarge"), "{err}");
    assert_eq!(world.create_calls(), creates, "no create call");
    assert_eq!(world.ec2.requests().len(), before, "no EC2 call at all");

    // A region outside the allowlist.
    let elsewhere = world.shared(
        "eu-west-1",
        AwsLimits::default(),
        ingress(),
        AwsLaunchOptions::default(),
    );
    let before = world.ec2.requests().len();
    let err = elsewhere
        .for_launch(context("lease-awp2-region"))
        .unwrap()
        .create_vm(&opts())
        .expect_err("eu-west-1 is not allowed by default");
    log.line(format!("region: {err}"));
    assert!(
        err.to_string().contains("cloud.aws.limits.regions"),
        "{err}"
    );
    assert!(err.to_string().contains("eu-west-1"), "{err}");
    assert_eq!(world.ec2.requests().len(), before, "no EC2 call at all");

    // Negative control: the operator widens both, and the same launches
    // proceed; the vacuity guard is their recorded creates.
    let widened = AwsLimits {
        regions: vec!["us-east-1".into(), "eu-west-1".into()],
        instance_types: vec!["t3.medium".into(), "m5.xlarge".into()],
        ..AwsLimits::default()
    };
    let creates = world.create_calls();
    world
        .shared(
            "us-east-1",
            widened.clone(),
            ingress(),
            AwsLaunchOptions::default(),
        )
        .for_launch(context("lease-awp2-type-ok"))
        .unwrap()
        .create_vm_with_launch_options(&opts(), &bootstrap(), &BTreeMap::new(), None, &large)
        .expect("m5.xlarge once allowed");
    world
        .shared("eu-west-1", widened, ingress(), AwsLaunchOptions::default())
        .for_launch(context("lease-awp2-region-ok"))
        .unwrap()
        .create_vm(&opts())
        .expect("eu-west-1 once allowed");
    assert_eq!(
        world.create_calls() - creates,
        4,
        "two groups and two instances"
    );
}

#[test]
fn aws_per_run_security_group_admits_the_configured_ingress_only() {
    let log = TestLog::new("aws_per_run_security_group_admits_the_configured_ingress_only");
    let world = World::new();
    let in_subnet = AwsLaunchOptions {
        subnet_id: Some("subnet-0awp2".to_string()),
        ..AwsLaunchOptions::default()
    };
    let shared = world.shared("us-east-1", AwsLimits::default(), ingress(), in_subnet);
    let from = world.ec2.requests().len();
    let (vm, text) = with_log(|| {
        shared
            .for_launch(context("lease-awp2-sg"))
            .unwrap()
            .create_vm(&opts())
            .expect("the launch")
    });
    log.line(format!("launch log:\n{text}"));
    let requests = world.ec2.requests()[from..].to_vec();
    let created = requests_for(&requests, "CreateSecurityGroup");
    assert_eq!(created.len(), 1);
    let group_tags = spec_tags(&created[0], "security-group");
    assert_eq!(
        group_tags.get("ah:managed").map(String::as_str),
        Some("true")
    );
    assert_eq!(
        group_tags.get("ah:run").map(String::as_str),
        Some("lease-awp2-sg")
    );
    assert_eq!(
        group_tags.get("ah:session").map(String::as_str),
        Some(SESSION_ID)
    );
    assert!(group_tags.contains_key("ah:deadline") && group_tags.contains_key("ah:owner"));
    assert_eq!(
        created[0].get("VpcId").map(String::as_str),
        Some("vpc-0awp2")
    );
    let group = world.ec2.with_inventory(|inv| {
        let group = inv.resources.iter().find(|r| r.kind == "security-group").cloned();
        group.expect("the endpoint holds the group")
    });
    // Vacuity guard: the inventory's group carries what the call asked for.
    assert_eq!(group.tags, group_tags);
    // The rule: TCP 22 from exactly the configured CIDRs.
    let rules = requests_for(&requests, "AuthorizeSecurityGroupIngress");
    assert_eq!(rules.len(), 1);
    let mut expected: BTreeMap<String, String> = [
        ("Action", "AuthorizeSecurityGroupIngress"),
        ("Version", "2016-11-15"),
        ("IpPermissions.1.IpProtocol", "tcp"),
        ("IpPermissions.1.FromPort", "22"),
        ("IpPermissions.1.ToPort", "22"),
        ("IpPermissions.1.IpRanges.1.CidrIp", INGRESS),
        ("IpPermissions.1.Ipv6Ranges.1.CidrIpv6", INGRESS_V6),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    expected.insert("GroupId".to_string(), group.id.clone());
    assert_eq!(rules[0], expected);
    // The one create path reported every created id, the group's too.
    for (kind, id) in [
        ("security-group", group.id.as_str()),
        ("instance", vm.as_str()),
    ] {
        assert!(
            text.lines()
                .any(|l| l.contains("created a resource") && l.contains(kind) && l.contains(id)),
            "{kind} {id} reported: {text}"
        );
    }

    // No ingress: the group admits nothing.
    let closed = world.shared(
        "us-east-1",
        AwsLimits::default(),
        AwsNetwork::default(),
        AwsLaunchOptions::default(),
    );
    let from = world.ec2.requests().len();
    closed
        .for_launch(context("lease-awp2-closed"))
        .unwrap()
        .create_vm(&opts())
        .expect("the launch");
    let requests = world.ec2.requests()[from..].to_vec();
    assert_eq!(requests_for(&requests, "CreateSecurityGroup").len(), 1);
    assert!(requests_for(&requests, "AuthorizeSecurityGroupIngress").is_empty());

    // ... and a plain base launch, which needs SSH, is refused before any
    // AWS call, naming the key.
    let (from, sts) = (world.ec2.requests().len(), world.sts.issued().len());
    let err = closed
        .for_launch(context("lease-awp2-closed-plain"))
        .unwrap()
        .launch_plain_base(
            &opts(),
            &access(),
            &BTreeMap::new(),
            None,
            &AwsLaunchOptions::default(),
            true,
        )
        .expect_err("no ingress for an SSH-reached instance");
    log.line(format!("plain without ingress: {err}"));
    assert!(
        err.to_string().contains("cloud.aws.network.ingress"),
        "{err}"
    );
    assert_eq!(world.ec2.requests().len(), from, "no EC2 call");
    assert_eq!(world.sts.issued().len(), sts, "no STS call");

    // Configured groups (`network.mode = given`): none is created, and the
    // launch uses them.
    let given = world.shared(
        "us-east-1",
        AwsLimits::default(),
        AwsNetwork::default(),
        AwsLaunchOptions {
            security_group_ids: vec!["sg-0given".to_string()],
            ..AwsLaunchOptions::default()
        },
    );
    let from = world.ec2.requests().len();
    given
        .for_launch(context("lease-awp2-given"))
        .unwrap()
        .create_vm(&opts())
        .expect("the launch");
    let requests = world.ec2.requests()[from..].to_vec();
    assert!(requests_for(&requests, "CreateSecurityGroup").is_empty());
    let run = requests_for(&requests, "RunInstances");
    assert_eq!(
        run[0].get("SecurityGroupId.1").map(String::as_str),
        Some("sg-0given")
    );
}

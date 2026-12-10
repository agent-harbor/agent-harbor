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
//! - `aws_contract_launch_carries_the_configured_network_key_profile_and_disk`:
//!   a contract launch sends the configured subnet, security groups, key
//!   pair, instance profile and root volume size and encryption (next to the
//!   contract's `DeleteOnTermination`), an unconfigured one none of them, and
//!   a malformed reference is refused naming its key before any AWS call.
//! - `aws_launch_refuses_a_root_volume_over_the_volume_limit`: a root volume
//!   larger than `[cloud.aws.limits] volume-gib` (default 100 GiB), whether
//!   the host configures it (`root-volume-size-gb`) or the launch requests it
//!   (its launch options, or `disk_gb`), is refused with a diagnostic naming
//!   the key and no `CreateSecurityGroup` or `RunInstances` (no create call
//!   at all). A volume exactly at the limit is admitted, and so is the
//!   oversized one once the operator raises the limit. Vacuity guard: the
//!   admitted launches send `CreateSecurityGroup` and `RunInstances` with the
//!   requested `VolumeSize`. Negative control: the legacy chain, which mints
//!   no session, launches the oversized volume unchecked.
//! - `aws_launches_require_imdsv2_unless_the_operator_opts_out`: with no IMDS
//!   setting in `[cloud.aws]` or in the launch, the three launch shapes, through
//!   a minted session and on the legacy chain alike, send
//!   `MetadataOptions.HttpTokens=required` (IMDSv2) with
//!   `HttpPutResponseHopLimit=1` and `HttpEndpoint=enabled`
//!   (`specs/Cloud-VM-Adapters.md` § "Launch parameters";
//!   `Cloud-VM-Bootstrap-Wire.md` §3, AWS row). Vacuity guard: the six
//!   `RunInstances` are recorded, and the session image's `UserData` carries
//!   the enrollment token that IMDSv1 would hand to any unauthenticated
//!   request. Control: the explicit opt-out, `require-imdsv2 = false`, still
//!   launches with `HttpTokens=optional` and no hop limit, and logs one
//!   warning per launch (the default launches log none).
//!
//! Falsifying mutations are recorded in the milestone file (for the IMDSv2
//! test: in its own doc comment).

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
use support::{TestLog, action_of, requests_for};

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

/// The launch parameters of `Cloud-VM-Adapters.md`'s earlier open items
/// (subnet, security groups, key pair, instance profile and disk), on a
/// contract launch: what the contract's `network.mode = given`, its optional
/// guest instance profile and its volumes need. With all of them configured,
/// the launch's `RunInstances` carries the subnet, both configured groups
/// (and creates no per-run group), the key pair, the instance profile by ARN,
/// and the root volume's size and encryption on the same mapping as the
/// contract's `DeleteOnTermination=true`; with a public-IP choice the subnet
/// and groups move onto the network interface; a profile given by name is
/// sent as `IamInstanceProfile.Name`. Negative control: an unconfigured
/// launch carries none of them (its group is the per-run one, and its root
/// mapping only `DeleteOnTermination`). A malformed reference in a launch's
/// own options is refused naming its key before any AWS call (no STS, no
/// EC2 request). Vacuity guard: each launch's one `RunInstances` is
/// recorded, and every request of it passed the endpoint's signature check.
#[test]
fn aws_contract_launch_carries_the_configured_network_key_profile_and_disk() {
    let log =
        TestLog::new("aws_contract_launch_carries_the_configured_network_key_profile_and_disk");
    let world = World::new();
    let profile_arn = format!(
        "arn:aws:iam::{}:instance-profile/ah-guest",
        contract_world::ACCOUNT
    );
    let configured = AwsLaunchOptions {
        subnet_id: Some("subnet-0awp2".to_string()),
        security_group_ids: vec!["sg-0given1".to_string(), "sg-0given2".to_string()],
        key_name: Some("awp2-operator-key".to_string()),
        iam_instance_profile: Some(profile_arn.clone()),
        root_volume_size_gb: Some(40),
        root_volume_encrypted: Some(true),
        ..AwsLaunchOptions::default()
    };
    let launch_once = |options: AwsLaunchOptions, run: &str| -> BTreeMap<String, String> {
        let shared = world.shared("us-east-1", AwsLimits::default(), ingress(), options);
        let from = world.ec2.requests().len();
        let signed_before = world.ec2.signers().len();
        shared.for_launch(context(run)).unwrap().create_vm(&opts()).expect("the launch");
        let requests = world.ec2.requests()[from..].to_vec();
        let mut run_instances = requests_for(&requests, "RunInstances");
        assert_eq!(run_instances.len(), 1, "one RunInstances for {run}");
        assert!(
            world.ec2.signers()[signed_before..].iter().all(Result::is_ok),
            "every request of {run} is signed by its session"
        );
        let form = run_instances.remove(0);
        log.line(format!("{run}: {form:?}"));
        form
    };
    let field = |form: &BTreeMap<String, String>, key: &str| form.get(key).cloned();

    // Everything configured.
    let form = launch_once(configured.clone(), "lease-awp2-configured");
    for (key, value) in [
        ("SubnetId", "subnet-0awp2"),
        ("SecurityGroupId.1", "sg-0given1"),
        ("SecurityGroupId.2", "sg-0given2"),
        ("KeyName", "awp2-operator-key"),
        ("IamInstanceProfile.Arn", profile_arn.as_str()),
        ("BlockDeviceMapping.1.DeviceName", "/dev/xvda"),
        ("BlockDeviceMapping.1.Ebs.VolumeSize", "40"),
        ("BlockDeviceMapping.1.Ebs.Encrypted", "true"),
        ("BlockDeviceMapping.1.Ebs.DeleteOnTermination", "true"),
        ("InstanceInitiatedShutdownBehavior", "terminate"),
    ] {
        assert_eq!(field(&form, key).as_deref(), Some(value), "{key}: {form:?}");
    }
    assert!(!form.contains_key("SecurityGroupId.3"), "{form:?}");
    assert!(!form.contains_key("IamInstanceProfile.Name"), "{form:?}");
    assert!(
        !form.keys().any(|k| k.starts_with("BlockDeviceMapping.2")),
        "one root mapping: {form:?}"
    );
    assert!(
        world
            .ec2
            .with_inventory(|inv| !inv.resources.iter().any(|r| r.kind == "security-group")),
        "configured groups: no per-run group is created"
    );

    // A public-IP choice moves the subnet and the groups onto the interface;
    // a profile by name is sent by name.
    let form = launch_once(
        AwsLaunchOptions {
            associate_public_ip: Some(true),
            iam_instance_profile: Some("ah-guest".to_string()),
            ..configured.clone()
        },
        "lease-awp2-configured-public",
    );
    for (key, value) in [
        ("NetworkInterface.1.SubnetId", "subnet-0awp2"),
        ("NetworkInterface.1.SecurityGroupId.1", "sg-0given1"),
        ("NetworkInterface.1.SecurityGroupId.2", "sg-0given2"),
        ("NetworkInterface.1.AssociatePublicIpAddress", "true"),
        ("IamInstanceProfile.Name", "ah-guest"),
    ] {
        assert_eq!(field(&form, key).as_deref(), Some(value), "{key}: {form:?}");
    }
    assert!(
        !form.contains_key("SubnetId") && !form.contains_key("SecurityGroupId.1"),
        "{form:?}"
    );

    // Negative control: nothing configured, none of it sent.
    let form = launch_once(AwsLaunchOptions::default(), "lease-awp2-unconfigured");
    for key in [
        "SubnetId",
        "KeyName",
        "IamInstanceProfile.Arn",
        "IamInstanceProfile.Name",
        "BlockDeviceMapping.1.Ebs.VolumeSize",
        "BlockDeviceMapping.1.Ebs.Encrypted",
        "SecurityGroupId.2",
    ] {
        assert!(!form.contains_key(key), "{key}: {form:?}");
    }
    let per_run = world.ec2.with_inventory(|inv| {
        inv.resources
            .iter()
            .find(|r| r.kind == "security-group")
            .map(|r| r.id.clone())
            .expect("the unconfigured launch's per-run group")
    });
    assert_eq!(
        field(&form, "SecurityGroupId.1").as_deref(),
        Some(per_run.as_str())
    );
    assert_eq!(
        field(&form, "BlockDeviceMapping.1.Ebs.DeleteOnTermination").as_deref(),
        Some("true")
    );

    // A malformed reference in the launch's own options: refused naming its
    // key, before any AWS call.
    for (bad, key) in [
        (
            AwsLaunchOptions {
                subnet_id: Some("vpc-0awp2".to_string()),
                ..AwsLaunchOptions::default()
            },
            "cloud.aws.subnet-id",
        ),
        (
            AwsLaunchOptions {
                security_group_ids: vec!["default".to_string()],
                ..AwsLaunchOptions::default()
            },
            "cloud.aws.security-group-ids",
        ),
        (
            AwsLaunchOptions {
                iam_instance_profile: Some(format!(
                    "arn:aws:iam::{}:role/ah-guest",
                    contract_world::ACCOUNT
                )),
                ..AwsLaunchOptions::default()
            },
            "cloud.aws.iam-instance-profile",
        ),
    ] {
        let shared = world.shared("us-east-1", AwsLimits::default(), ingress(), bad);
        let (ec2_before, sts_before) = (world.ec2.requests().len(), world.sts.issued().len());
        let err = shared
            .for_launch(context("lease-awp2-malformed"))
            .unwrap()
            .create_vm(&opts())
            .expect_err("a malformed reference is refused");
        log.line(format!("refused: {err}"));
        assert!(err.to_string().contains(key), "{key}: {err}");
        assert_eq!(world.ec2.requests().len(), ec2_before, "no EC2 call: {err}");
        assert_eq!(world.sts.issued().len(), sts_before, "no STS call: {err}");
    }
}

/// How many `CreateSecurityGroup` and `RunInstances` requests the endpoint
/// saw from the `from`-th request on.
fn group_and_instance_creates(world: &World, from: usize) -> (usize, usize) {
    let requests = world.ec2.requests();
    let count = |action: &str| requests[from..].iter().filter(|r| action_of(r) == action).count();
    (count("CreateSecurityGroup"), count("RunInstances"))
}

#[test]
fn aws_launch_refuses_a_root_volume_over_the_volume_limit() {
    let log = TestLog::new("aws_launch_refuses_a_root_volume_over_the_volume_limit");
    let world = World::new();
    let limit = AwsLimits::default().volume_gib;
    assert_eq!(limit, 100, "the contract's default limits.volume_gib");
    let sized = |gib: u32| AwsLaunchOptions {
        root_volume_size_gb: Some(gib),
        ..AwsLaunchOptions::default()
    };
    let refused = |what: &str, err: ah_vm::VmError, from: usize, creates: usize| {
        log.line(format!("{what}: {err}"));
        let text = err.to_string();
        assert!(
            text.contains("cloud.aws.limits.volume-gib"),
            "{what}: {text}"
        );
        assert!(
            text.contains(&format!("{} GiB", limit + 1)),
            "{what}: {text}"
        );
        assert_eq!(
            group_and_instance_creates(&world, from),
            (0, 0),
            "{what}: no CreateSecurityGroup and no RunInstances"
        );
        assert_eq!(
            world.create_calls(),
            creates,
            "{what}: no create call at all"
        );
    };

    // Configured by the host: `[cloud.aws] root-volume-size-gb`.
    let configured_over = world.shared(
        "us-east-1",
        AwsLimits::default(),
        ingress(),
        sized(limit + 1),
    );
    let (from, creates) = (world.ec2.requests().len(), world.create_calls());
    let err = configured_over
        .for_launch(context("lease-awp2-volume-configured"))
        .unwrap()
        .create_vm(&opts())
        .expect_err("a configured volume over the limit");
    refused("configured", err, from, creates);

    // Requested by the launch: its own launch options, then `disk_gb`.
    let shared = world.shared(
        "us-east-1",
        AwsLimits::default(),
        ingress(),
        AwsLaunchOptions::default(),
    );
    let (from, creates) = (world.ec2.requests().len(), world.create_calls());
    let err = shared
        .for_launch(context("lease-awp2-volume-options"))
        .unwrap()
        .create_vm_with_launch_options(
            &opts(),
            &bootstrap(),
            &BTreeMap::new(),
            None,
            &sized(limit + 1),
        )
        .expect_err("a requested volume over the limit");
    refused("launch options", err, from, creates);
    let (from, creates) = (world.ec2.requests().len(), world.create_calls());
    let err = shared
        .for_launch(context("lease-awp2-volume-disk"))
        .unwrap()
        .create_vm(&ah_vm::VmCreateOptions {
            disk_gb: Some(limit + 1),
            ..opts()
        })
        .expect_err("a requested disk over the limit");
    refused("disk_gb", err, from, creates);

    // At the limit, the launch is admitted. Vacuity guard: it sends the
    // per-run group and the instance, with the volume asked for.
    let admitted = |orch: &AwsEc2Orchestrator, run: &str, gib: u32| {
        let from = world.ec2.requests().len();
        orch.for_launch(context(run))
            .unwrap()
            .create_vm(&ah_vm::VmCreateOptions {
                disk_gb: Some(gib),
                ..opts()
            })
            .unwrap_or_else(|e| panic!("{run}: {e}"));
        assert_eq!(
            group_and_instance_creates(&world, from),
            (1, 1),
            "{run}: one CreateSecurityGroup and one RunInstances"
        );
        let form = world.run_instances_since(from).remove(0);
        log.line(format!("{run}: {form:?}"));
        assert_eq!(
            form.get("BlockDeviceMapping.1.Ebs.VolumeSize").map(String::as_str),
            Some(gib.to_string().as_str()),
            "{run}: {form:?}"
        );
    };
    admitted(&shared, "lease-awp2-volume-at-limit", limit);
    let configured_at = world.shared("us-east-1", AwsLimits::default(), ingress(), sized(limit));
    admitted(
        &configured_at,
        "lease-awp2-volume-configured-at-limit",
        limit,
    );

    // The operator raises the limit (a compute-heavy host): the same
    // oversized volume is admitted.
    let raised = world.shared(
        "us-east-1",
        AwsLimits {
            volume_gib: 500,
            ..AwsLimits::default()
        },
        ingress(),
        AwsLaunchOptions::default(),
    );
    admitted(&raised, "lease-awp2-volume-raised", limit + 1);

    // Negative control: the legacy chain is untouched by the limit.
    let from = world.ec2.requests().len();
    world
        .legacy(ingress())
        .create_vm(&ah_vm::VmCreateOptions {
            disk_gb: Some(limit + 400),
            ..opts()
        })
        .expect("the legacy chain does not check limits.volume_gib");
    let form = world.run_instances_since(from).remove(0);
    assert_eq!(
        form.get("BlockDeviceMapping.1.Ebs.VolumeSize").map(String::as_str),
        Some("500"),
        "legacy: {form:?}"
    );
}

/// The instance metadata options of AWS launches: IMDSv2 unless the operator
/// opts out (`specs/Cloud-VM-Adapters.md` § "Launch parameters";
/// `Cloud-VM-Bootstrap-Wire.md` §3, AWS row: "IMDSv2 token required (set as
/// instance metadata option)"). A session's `UserData` carries its enrollment
/// token, and an instance with IMDSv1 enabled hands it to any unauthenticated
/// request, an SSRF-forged `GET` included. The opted-out launches log a
/// warning each; the default ones none.
///
/// Every launch runs under a subscriber of this test's own (`with_log`). The
/// warning is read from it, and a test thread without one must not be the
/// first to reach a `tracing` callsite: while exactly one other test holds a
/// scoped subscriber, tracing-core asks only the dispatcher of the thread
/// that reaches a new callsite first and, when that thread has none, caches
/// the callsite as disabled for every thread (`Rebuilder::JustOne`,
/// tracing-core 0.1.36 `callsite.rs`). Run without one, this test took the
/// log lines `aws_per_run_security_group_admits_the_configured_ingress_only`
/// reads.
///
/// Falsifying mutation (run once, 2026-12-10): sending the options only when
/// `require-imdsv2` is set, as before the fix, turns this test red.
#[test]
fn aws_launches_require_imdsv2_unless_the_operator_opts_out() {
    let log = TestLog::new("aws_launches_require_imdsv2_unless_the_operator_opts_out");
    const WARNING: &str = "allows IMDSv1";
    // `[cloud.aws]` read as the daemon reads it: a table naming no IMDS
    // setting, and the explicit opt-out.
    let unset = AwsLaunchOptions::from_config_table(&serde_json::json!({}))
        .expect("an empty [cloud.aws] table");
    assert_eq!(unset.require_imdsv2, None, "no IMDS setting");
    let opted_out =
        AwsLaunchOptions::from_config_table(&serde_json::json!({ "require-imdsv2": false }))
            .expect("[cloud.aws] require-imdsv2 = false");

    // The `MetadataOptions` a recorded `RunInstances` carries.
    let metadata = |form: &BTreeMap<String, String>| -> BTreeMap<String, String> {
        form.iter()
            .filter(|(k, _)| k.starts_with("MetadataOptions."))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    };
    let options = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    };
    let imdsv2 = options(&[
        ("MetadataOptions.HttpEndpoint", "enabled"),
        ("MetadataOptions.HttpPutResponseHopLimit", "1"),
        ("MetadataOptions.HttpTokens", "required"),
    ]);
    let imdsv1 = options(&[
        ("MetadataOptions.HttpEndpoint", "enabled"),
        ("MetadataOptions.HttpTokens", "optional"),
    ]);
    let shapes = ["session image", "plain base", "script"];

    // A session (the contract's minted credentials) and the legacy chain,
    // neither configured with an IMDS setting nor asked for one per launch.
    let world = World::new();
    let ((), text) = with_log(|| {
        let shared = world.shared("us-east-1", AwsLimits::default(), ingress(), unset);
        let session = shared.for_launch(context("lease-imdsv2-default")).unwrap();
        let legacy = world.legacy(ingress());
        for (path, orch) in [("minted session", &session), ("legacy chain", &legacy)] {
            let from = world.ec2.requests().len();
            launch_three(orch, &BTreeMap::new());
            let runs = world.run_instances_since(from);
            // Vacuity guard: the three launches reached the endpoint, the
            // first with the enrollment payload whose token IMDSv1 would
            // expose.
            assert_eq!(runs.len(), 3, "{path}: three RunInstances");
            assert!(
                user_data(&runs[0]).contains("bootstrap.jwt.token"),
                "{path}: the session image's UserData carries the enrollment token"
            );
            for (shape, form) in shapes.iter().zip(&runs) {
                log.line(format!("{path}, {shape}: {:?}", metadata(form)));
                assert_eq!(
                    metadata(form),
                    imdsv2,
                    "{path}, {shape}: a launch with no IMDS setting requires IMDSv2"
                );
            }
        }
    });
    log.line(format!("default launches' log:\n{text}"));
    assert!(!text.contains(WARNING), "no IMDSv1 warning: {text}");

    // Control: the explicit opt-out still launches with IMDSv1, and says so.
    // (A world of its own: the first one's instances count against
    // `limits.instances`.)
    let world = World::new();
    let ((), text) = with_log(|| {
        let session = world
            .shared("us-east-1", AwsLimits::default(), ingress(), opted_out)
            .for_launch(context("lease-imdsv2-opted-out"))
            .unwrap();
        let from = world.ec2.requests().len();
        launch_three(&session, &BTreeMap::new());
        let runs = world.run_instances_since(from);
        assert_eq!(runs.len(), 3, "opted out: three RunInstances");
        for (shape, form) in shapes.iter().zip(&runs) {
            log.line(format!("opted out, {shape}: {:?}", metadata(form)));
            assert_eq!(
                metadata(form),
                imdsv1,
                "{shape}: require-imdsv2 = false still launches with IMDSv1"
            );
        }
    });
    log.line(format!("opted-out launches' log:\n{text}"));
    assert_eq!(
        text.lines().filter(|l| l.contains("WARN") && l.contains(WARNING)).count(),
        3,
        "one IMDSv1 warning per opted-out launch: {text}"
    );
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP9: what `AwsEc2Orchestrator` puts on the wire for `RunInstances`, and
//! what it reads back from `DescribeInstances`.
//!
//! Mocks (`allowed_mocks`, NSP9 plan): the recording endpoint
//! (`ah_cloud_vm::mock_http::MockServer`, reached through the adapter's
//! endpoint override) stands in for EC2, which costs money and cannot run in
//! CI. Requests are asserted at the wire, **parsed** as the
//! `application/x-www-form-urlencoded` EC2 Query API body rather than
//! substring-matched, so the mock cannot hide a missing or misspelled
//! parameter; the canned `DescribeImages` / `DescribeInstances` responses are
//! shaped like the EC2 API reference's examples
//! (<https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_DescribeInstances.html>).
//! The requests are signed for real (a non-test key with a session token),
//! and the test recomputes the signature from the recorded bytes.
//!
//! Vacuity guards: the recorded `RunInstances` request is asserted present,
//! parsed and populated; each describe test asserts the describe call was
//! made. Negative controls: a default launch carries none of the optional
//! parameters, only the instance metadata options, which require IMDSv2 when
//! nothing names them (`specs/Cloud-VM-Adapters.md` § "Launch parameters");
//! a describe response without `ipAddress` yields no public IP.
//! Falsifying mutations (performed by hand during NSP9): omitting `KeyName`
//! turns the parameter test red; answering `get_vm` from a cached empty
//! value turns the describe test red. Passing `terminate_on_guest_shutdown:
//! false` in `create_with_image` again (the defect of
//! 2026-11-22, "an AWS session image launch does not terminate on guest
//! shutdown") turns the shutdown-behavior test red.

mod support;

use std::collections::BTreeMap;

use ah_cloud_bootstrap::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
};
use ah_cloud_vm::CloudOrchestrator;
use ah_cloud_vm::aws::{AwsCredentials, AwsEc2Config, AwsEc2Orchestrator, AwsLaunchOptions};
use ah_cloud_vm::aws_images::Ec2Image;
use ah_cloud_vm::mock_http::{CannedResponse, CapturedRequest, Method, MockServer};
use ah_cloud_vm::sigv4::{
    SessionTokenPlacement, SignableRequest, SignatureLocation, SigningCredentials, SigningParams,
};
use ah_vm::{VmCreateOptions, VmOrchestrator};
use support::{TestLog, action_of, parse_form, requests_for};

const KEY_ID: &str = "ASIANSP9WIREKEY";
const SECRET: &str = "nsp9-wire-secret";
const TOKEN: &str = "nsp9-wire-session-token";

fn creds() -> AwsCredentials {
    AwsCredentials {
        access_key_id: KEY_ID.to_string(),
        secret_access_key: SECRET.to_string(),
        session_token: Some(TOKEN.to_string()),
        region: "eu-west-3".to_string(),
        expiration: None,
    }
}

fn payload(vm_id: &str) -> BootstrapPayload {
    BootstrapPayload::new(
        vm_id,
        "org-nsp9",
        "proj-nsp9",
        CreatorCredential {
            ssh_authorized_key: String::new(),
            ssh_from_cidrs: vec![],
            ssh_user: "agent".to_string(),
            purpose: "nsp9".to_string(),
        },
        EnrollmentDetails {
            server_url: "https://ah.example.net:8443".to_string(),
            fleet_url: Some("https://ah.example.net:4433".to_string()),
            server_spiffe_id: "spiffe://ah.local/ah/serve/nsp9".to_string(),
            server_tls_pin_sha256: "ab".repeat(32),
            method: EnrollmentMethod::JwtToken,
            token: Some("jwt".to_string()),
            token_jti: Some("jti".to_string()),
            token_expires_at: None,
            iid_attestor: None,
            feature_set_hint: vec![],
        },
    )
}

fn opts<'a>(name: &'a str, image: &'a str, disk_gb: Option<u32>) -> VmCreateOptions<'a> {
    VmCreateOptions {
        name: Some(name),
        image,
        cpus: None,
        memory_mb: None,
        disk_gb,
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    }
}

/// The recording EC2 endpoint: dispatches on the parsed `Action`.
fn start_ec2(describe_instances: &'static str) -> MockServer {
    let server = MockServer::start();
    server.route(Method::Post, "/", move |req: &CapturedRequest| {
        let form = parse_form(&req.body);
        match form.get("Action").map(String::as_str) {
            // An `ImageId.1` lookup is answered for that AMI; the tag
            // search finds the AH base image.
            Some("DescribeImages") => CannedResponse::ok_xml(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<DescribeImagesResponse xmlns="http://ec2.amazonaws.com/doc/2016-11-15/">
  <requestId>59dbff89-35bd-4eac-99ed-be587EXAMPLE</requestId>
  <imagesSet>
    <item>
      <imageId>ami-0nsp9base</imageId>
      <architecture>arm64</architecture>
      <rootDeviceType>ebs</rootDeviceType>
      <rootDeviceName>/dev/xvda</rootDeviceName>
      <tagSet>
        <item><key>ah-name</key><value>agent-harbor-base-aarch64</value></item>
        <item><key>ah-arch</key><value>aarch64</value></item>
        <item><key>ah-channel</key><value>stable</value></item>
        <item><key>ah-version</key><value>2026.11.01</value></item>
      </tagSet>
    </item>
  </imagesSet>
</DescribeImagesResponse>"#
                    .replace(
                        "ami-0nsp9base",
                        form.get("ImageId.1").map(String::as_str).unwrap_or("ami-0nsp9base"),
                    ),
            ),
            Some("RunInstances") => CannedResponse::ok_xml(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<RunInstancesResponse xmlns="http://ec2.amazonaws.com/doc/2016-11-15/">
  <reservationId>r-1234567890abcdef0</reservationId>
  <instancesSet>
    <item>
      <instanceId>i-0nsp9launched</instanceId>
      <instanceState><code>0</code><name>pending</name></instanceState>
    </item>
  </instancesSet>
</RunInstancesResponse>"#,
            ),
            Some("DescribeInstances") => CannedResponse::ok_xml(describe_instances),
            other => CannedResponse::err(400, format!("unexpected action {other:?}")),
        }
    });
    server
}

fn orchestrator(server: &MockServer, launch: AwsLaunchOptions) -> AwsEc2Orchestrator {
    AwsEc2Orchestrator::new(
        creds(),
        AwsEc2Config {
            endpoint_override: Some(server.base_url.clone()),
            launch,
            ..AwsEc2Config::default()
        },
    )
    .unwrap()
}

/// Recompute the SigV4 signature of a recorded request from its bytes and
/// compare it with the one it carries.
fn assert_signed_with_token(req: &CapturedRequest, base_url: &str) {
    let auth = req.headers.get("authorization").expect("Authorization header");
    let signed_headers = auth
        .split("SignedHeaders=")
        .nth(1)
        .and_then(|s| s.split(',').next())
        .unwrap()
        .to_string();
    assert!(
        signed_headers.split(';').any(|h| h == "x-amz-security-token"),
        "token must be signed: {signed_headers}"
    );
    assert_eq!(
        req.headers.get("x-amz-security-token").map(String::as_str),
        Some(TOKEN)
    );
    let amz_date = req.headers.get("x-amz-date").expect("X-Amz-Date");
    let time = chrono::NaiveDateTime::parse_from_str(amz_date, "%Y%m%dT%H%M%SZ")
        .unwrap()
        .and_utc();
    let host = base_url.trim_start_matches("http://").to_string();
    let out = ah_cloud_vm::sigv4::sign(
        &SignableRequest {
            method: "POST".into(),
            path: "/".into(),
            headers: vec![
                ("Host".into(), host),
                (
                    "Content-Type".into(),
                    req.headers.get("content-type").cloned().unwrap_or_default(),
                ),
            ],
            body: req.body.clone(),
        },
        &SigningParams {
            credentials: SigningCredentials {
                access_key_id: KEY_ID,
                secret_access_key: SECRET,
                session_token: Some(TOKEN),
            },
            region: "eu-west-3",
            service: "ec2",
            time,
            normalize_path: true,
            sign_body: true,
            token_placement: SessionTokenPlacement::Signed,
            location: SignatureLocation::Headers,
        },
    );
    assert_eq!(
        Some(auth.as_str()),
        out.authorization(),
        "signature over the recorded bytes"
    );
}

/// The optional `RunInstances` parameters (field names or prefixes). The
/// instance metadata options (`MetadataOptions.`) are not among them: every
/// launch sends them, IMDSv2 unless `require-imdsv2 = false`.
const OPTIONAL_PREFIXES: &[&str] = &[
    "SubnetId",
    "SecurityGroupId.",
    "KeyName",
    "IamInstanceProfile.",
    "BlockDeviceMapping.",
    "NetworkInterface.",
];

#[test]
fn e2e_nsp9_run_instances_request_carries_every_parameter() {
    let log = TestLog::new("e2e_nsp9_run_instances_request_carries_every_parameter");
    let configured = AwsLaunchOptions {
        instance_type: Some("t3.large".into()),
        subnet_id: Some("subnet-0nsp9cfg".into()),
        security_group_ids: vec!["sg-0nsp9a".into(), "sg-0nsp9b".into()],
        key_name: Some("nsp9-config-key".into()),
        iam_instance_profile: Some("nsp9-session-profile".into()),
        root_volume_size_gb: Some(64),
        root_volume_encrypted: Some(true),
        architecture: Some("arm64".into()),
        require_imdsv2: Some(true),
        associate_public_ip: Some(true),
        plain_base_ah_binary: None,
    };

    // ---- Launch A: configured parameters + per-launch overrides. ----
    let server = start_ec2("<DescribeInstancesResponse/>");
    let orch = orchestrator(&server, configured.clone());
    let per_launch = AwsLaunchOptions {
        instance_type: Some("m7g.xlarge".into()),
        key_name: Some("nsp9-launch-key".into()),
        ..AwsLaunchOptions::default()
    };
    let mut tags = BTreeMap::new();
    tags.insert("ah-lease-id".to_string(), "lease-nsp9".to_string());
    tags.insert("ah-owner".to_string(), "deploy-nsp9".to_string());
    let id = orch
        .create_vm_with_launch_options(
            &opts("vm-nsp9-a", "default", Some(128)),
            &payload("vm-nsp9-a"),
            &tags,
            Some("op-token-nsp9"),
            &per_launch,
        )
        .expect("launch A");
    assert_eq!(id, "i-0nsp9launched");
    let captured = server.captured();
    for req in &captured {
        log.line(format!(
            "A: {} {}",
            action_of(req),
            String::from_utf8_lossy(&req.body)
        ));
        assert_signed_with_token(req, &server.base_url);
    }
    let images = requests_for(&captured, "DescribeImages");
    assert_eq!(images.len(), 1, "the base image was resolved once");
    assert_eq!(
        images[0].get("Filter.2.Name").map(String::as_str),
        Some("architecture")
    );
    assert_eq!(
        images[0].get("Filter.2.Value.1").map(String::as_str),
        Some("arm64")
    );
    let runs = requests_for(&captured, "RunInstances");
    // Vacuity guard: exactly one request, parsed, populated.
    assert_eq!(runs.len(), 1, "one RunInstances request");
    let run = &runs[0];
    assert!(
        run.len() > 20,
        "the parsed request carries its parameters: {run:?}"
    );
    let get = |k: &str| run.get(k).map(String::as_str);
    assert_eq!(get("ImageId"), Some("ami-0nsp9base"));
    assert_eq!(
        get("InstanceType"),
        Some("m7g.xlarge"),
        "per-launch type wins"
    );
    assert_eq!(
        get("KeyName"),
        Some("nsp9-launch-key"),
        "per-launch key wins"
    );
    assert_eq!(get("IamInstanceProfile.Name"), Some("nsp9-session-profile"));
    assert_eq!(get("NetworkInterface.1.DeviceIndex"), Some("0"));
    assert_eq!(
        get("NetworkInterface.1.AssociatePublicIpAddress"),
        Some("true")
    );
    assert_eq!(get("NetworkInterface.1.SubnetId"), Some("subnet-0nsp9cfg"));
    assert_eq!(
        get("NetworkInterface.1.SecurityGroupId.1"),
        Some("sg-0nsp9a")
    );
    assert_eq!(
        get("NetworkInterface.1.SecurityGroupId.2"),
        Some("sg-0nsp9b")
    );
    assert_eq!(
        get("SubnetId"),
        None,
        "the subnet sits on the interface, not twice"
    );
    assert_eq!(get("BlockDeviceMapping.1.DeviceName"), Some("/dev/xvda"));
    assert_eq!(
        get("BlockDeviceMapping.1.Ebs.VolumeSize"),
        Some("128"),
        "the launch's disk size wins over the configured 64"
    );
    assert_eq!(get("BlockDeviceMapping.1.Ebs.Encrypted"), Some("true"));
    assert_eq!(get("MetadataOptions.HttpTokens"), Some("required"));
    assert_eq!(get("MetadataOptions.HttpEndpoint"), Some("enabled"));
    assert_eq!(get("MetadataOptions.HttpPutResponseHopLimit"), Some("1"));
    assert_eq!(get("ClientToken"), Some("op-token-nsp9"));
    // Tags: Name, ah-vm-id, then the lease tags in key order.
    let tag_pairs: BTreeMap<&str, &str> = (1..=4)
        .map(|n| {
            (
                get(&format!("TagSpecification.1.Tag.{n}.Key")).expect("tag key"),
                get(&format!("TagSpecification.1.Tag.{n}.Value")).expect("tag value"),
            )
        })
        .collect();
    assert_eq!(get("TagSpecification.1.ResourceType"), Some("instance"));
    assert_eq!(tag_pairs.get("Name"), Some(&"vm-nsp9-a"));
    assert_eq!(tag_pairs.get("ah-vm-id"), Some(&"vm-nsp9-a"));
    assert_eq!(tag_pairs.get("ah-lease-id"), Some(&"lease-nsp9"));
    assert_eq!(tag_pairs.get("ah-owner"), Some(&"deploy-nsp9"));
    assert!(get("UserData").is_some_and(|u| !u.is_empty()));

    // ---- Launch B: no public-IP choice, ARN profile, explicit AMI. ----
    let server = start_ec2("<DescribeInstancesResponse/>");
    let orch = orchestrator(
        &server,
        AwsLaunchOptions {
            associate_public_ip: None,
            require_imdsv2: Some(false),
            iam_instance_profile: Some("arn:aws:iam::111122223333:instance-profile/nsp9".into()),
            ..configured.clone()
        },
    );
    orch.create_vm_with_launch_options(
        &opts("vm-nsp9-b", "ami-0explicit", None),
        &payload("vm-nsp9-b"),
        &BTreeMap::new(),
        None,
        &AwsLaunchOptions::default(),
    )
    .expect("launch B");
    let captured = server.captured();
    let images = requests_for(&captured, "DescribeImages");
    assert_eq!(
        images.first().and_then(|f| f.get("ImageId.1")).map(String::as_str),
        Some("ami-0explicit"),
        "an explicit AMI is described for its root device name"
    );
    let runs = requests_for(&captured, "RunInstances");
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    log.line(format!("B: {run:?}"));
    let get = |k: &str| run.get(k).map(String::as_str);
    assert_eq!(get("ImageId"), Some("ami-0explicit"));
    assert_eq!(get("InstanceType"), Some("t3.large"), "the configured type");
    assert_eq!(
        get("KeyName"),
        Some("nsp9-config-key"),
        "the configured key"
    );
    assert_eq!(get("SubnetId"), Some("subnet-0nsp9cfg"));
    assert_eq!(get("SecurityGroupId.1"), Some("sg-0nsp9a"));
    assert_eq!(get("SecurityGroupId.2"), Some("sg-0nsp9b"));
    assert!(!run.keys().any(|k| k.starts_with("NetworkInterface.")));
    assert_eq!(
        get("IamInstanceProfile.Arn"),
        Some("arn:aws:iam::111122223333:instance-profile/nsp9")
    );
    assert_eq!(get("BlockDeviceMapping.1.Ebs.VolumeSize"), Some("64"));
    assert_eq!(get("MetadataOptions.HttpTokens"), Some("optional"));
    assert_eq!(get("MetadataOptions.HttpEndpoint"), Some("enabled"));
    assert_eq!(get("MetadataOptions.HttpPutResponseHopLimit"), None);

    // ---- Negative control: a default launch carries none of them. ----
    let server = start_ec2("<DescribeInstancesResponse/>");
    let orch = orchestrator(&server, AwsLaunchOptions::default());
    orch.create_vm_with_launch_options(
        &opts("vm-nsp9-c", "ami-0plain", None),
        &payload("vm-nsp9-c"),
        &BTreeMap::new(),
        None,
        &AwsLaunchOptions::default(),
    )
    .expect("default launch");
    let captured = server.captured();
    assert!(
        requests_for(&captured, "DescribeImages").is_empty(),
        "nothing to look up for a plain explicit AMI"
    );
    let runs = requests_for(&captured, "RunInstances");
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    log.line(format!("C: {run:?}"));
    assert_eq!(run.get("ImageId").map(String::as_str), Some("ami-0plain"));
    assert_eq!(
        run.get("InstanceType").map(String::as_str),
        Some("t3.medium")
    );
    let optional: Vec<&String> = run
        .keys()
        .filter(|k| OPTIONAL_PREFIXES.iter().any(|p| k.starts_with(p)))
        .collect();
    assert!(
        optional.is_empty(),
        "a default launch sets no optional parameter: {optional:?}"
    );
    // ... but it requires IMDSv2: `require-imdsv2` is unset, which is not an
    // opt-out (the `UserData` carries the enrollment token).
    let metadata: BTreeMap<&str, &str> = run
        .iter()
        .filter(|(k, _)| k.starts_with("MetadataOptions."))
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    assert_eq!(
        metadata,
        BTreeMap::from([
            ("MetadataOptions.HttpEndpoint", "enabled"),
            ("MetadataOptions.HttpPutResponseHopLimit", "1"),
            ("MetadataOptions.HttpTokens", "required"),
        ]),
        "a default launch requires IMDSv2"
    );
}

/// A `DescribeInstances` response in the API reference's shape: one instance
/// with a public IP on arm64, one without, one terminated. The network
/// interface of the first carries a *different* private address and its own
/// association, so a parser that reads past the instance's own fields fails.
const DESCRIBE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<DescribeInstancesResponse xmlns="http://ec2.amazonaws.com/doc/2016-11-15/">
  <requestId>8f7724cf-496f-496e-8fe3-example</requestId>
  <reservationSet>
    <item>
      <reservationId>r-1234567890abcdef0</reservationId>
      <instancesSet>
        <item>
          <instanceId>i-0nsp9launched</instanceId>
          <imageId>ami-0nsp9base</imageId>
          <instanceState><code>16</code><name>running</name></instanceState>
          <instanceType>m7g.xlarge</instanceType>
          <privateIpAddress>10.0.1.17</privateIpAddress>
          <ipAddress>203.0.113.25</ipAddress>
          <architecture>arm64</architecture>
          <launchTime>2026-11-13T10:00:00.000Z</launchTime>
          <networkInterfaceSet>
            <item>
              <networkInterfaceId>eni-0nsp9</networkInterfaceId>
              <privateIpAddress>10.0.9.99</privateIpAddress>
              <association><publicIp>198.51.100.200</publicIp></association>
            </item>
          </networkInterfaceSet>
          <tagSet>
            <item><key>Name</key><value>vm-nsp9-a</value></item>
            <item><key>ah-vm-id</key><value>vm-nsp9-a</value></item>
          </tagSet>
        </item>
        <item>
          <instanceId>i-0nsp9private</instanceId>
          <instanceState><code>16</code><name>running</name></instanceState>
          <instanceType>t3.medium</instanceType>
          <privateIpAddress>10.0.1.18</privateIpAddress>
          <architecture>x86_64</architecture>
          <tagSet><item><key>ah-vm-id</key><value>vm-nsp9-p</value></item></tagSet>
        </item>
        <item>
          <instanceId>i-0nsp9gone</instanceId>
          <instanceState><code>48</code><name>terminated</name></instanceState>
          <architecture>x86_64</architecture>
          <tagSet><item><key>ah-vm-id</key><value>vm-nsp9-g</value></item></tagSet>
        </item>
      </instancesSet>
    </item>
  </reservationSet>
</DescribeInstancesResponse>"#;

#[test]
fn e2e_nsp9_describe_fills_public_ip() {
    let log = TestLog::new("e2e_nsp9_describe_fills_public_ip");
    let server = start_ec2(DESCRIBE);
    let orch = orchestrator(&server, AwsLaunchOptions::default());
    // Launch first, so an adapter that answered from what it remembered of
    // the launch (no public IP yet) would have something to answer with.
    let id = orch
        .create_vm_with_launch_options(
            &opts("vm-nsp9-a", "ami-0nsp9base", None),
            &payload("vm-nsp9-a"),
            &BTreeMap::new(),
            None,
            &AwsLaunchOptions::default(),
        )
        .expect("launch");
    assert_eq!(id, "i-0nsp9launched");

    let info = orch.get_vm(&id).expect("get_vm");
    log.line(format!("get_vm: {info:?}"));
    let describes = requests_for(&server.captured(), "DescribeInstances");
    assert_eq!(describes.len(), 1, "get_vm made a describe call");
    assert_eq!(
        describes[0].get("InstanceId.1").map(String::as_str),
        Some("i-0nsp9launched")
    );
    let ssh = info.ssh_endpoint.as_ref().expect("a public IP");
    assert_eq!(ssh.host, "203.0.113.25", "the instance's own ipAddress");
    assert_eq!(
        info.arch.as_deref(),
        Some("aarch64"),
        "EC2 arm64 is the VM layer's aarch64"
    );
    assert_eq!(info.name, "vm-nsp9-a");
    assert_eq!(info.state, ah_vm::VmState::Running);
    assert_eq!(
        orch.ssh_endpoint(&id).expect("ssh endpoint").host,
        "203.0.113.25"
    );

    // Negative control: no ipAddress, no public IP.
    let private = orch.get_vm(&"i-0nsp9private".to_string()).expect("get_vm private");
    assert!(
        private.ssh_endpoint.is_none(),
        "no public IP reported, none invented"
    );
    assert_eq!(private.arch.as_deref(), Some("x86_64"));
    assert!(orch.ssh_endpoint(&"i-0nsp9private".to_string()).is_err());

    let all = orch.list_vms().expect("list_vms");
    log.line(format!("list_vms: {all:?}"));
    let describes = requests_for(&server.captured(), "DescribeInstances");
    let last = describes.last().expect("list_vms made a describe call");
    assert_eq!(
        last.get("Filter.1.Name").map(String::as_str),
        Some("tag-key")
    );
    assert_eq!(
        last.get("Filter.1.Value.1").map(String::as_str),
        Some("ah-vm-id")
    );
    let by_id: BTreeMap<&str, &ah_vm::VmInfo> = all.iter().map(|v| (v.id.as_str(), v)).collect();
    assert_eq!(
        by_id.len(),
        2,
        "the terminated instance is left out: {all:?}"
    );
    assert_eq!(
        by_id["i-0nsp9launched"].ssh_endpoint.as_ref().map(|s| s.host.as_str()),
        Some("203.0.113.25")
    );
    assert_eq!(by_id["i-0nsp9launched"].arch.as_deref(), Some("aarch64"));
    assert!(by_id["i-0nsp9private"].ssh_endpoint.is_none());
}

/// Every enrollment (session image) launch entry point sends
/// `InstanceInitiatedShutdownBehavior=terminate`, so the in-guest TTL
/// backup's power-off terminates the instance and its volume
/// (`specs/Cloud-VM-Adapters.md` § "Running a session on a plain base
/// instance (CVA-AREQ3)", "Launching": "as for a session image").
#[test]
fn e2e_session_image_launches_terminate_on_guest_shutdown() {
    let log = TestLog::new("e2e_session_image_launches_terminate_on_guest_shutdown");
    type Launch = fn(&AwsEc2Orchestrator) -> Result<String, ah_vm::VmError>;
    let launches: [(&str, Launch); 4] = [
        ("create_vm_with_bootstrap", |orch| {
            orch.create_vm_with_bootstrap(
                &opts("vm-term-a", "ami-0term", None),
                &payload("vm-term-a"),
                &BTreeMap::new(),
            )
        }),
        ("create_vm_with_idempotency", |orch| {
            orch.create_vm_with_idempotency(
                &opts("vm-term-b", "ami-0term", None),
                &payload("vm-term-b"),
                &BTreeMap::new(),
                "op-token-term",
            )
        }),
        ("create_vm_with_launch_options", |orch| {
            orch.create_vm_with_launch_options(
                &opts("vm-term-c", "ami-0term", None),
                &payload("vm-term-c"),
                &BTreeMap::new(),
                Some("op-token-term"),
                &AwsLaunchOptions::default(),
            )
        }),
        ("create_vm_with_resolved_image", |orch| {
            let image = Ec2Image {
                image_id: "ami-0term".to_string(),
                root_device_name: Some("/dev/xvda".to_string()),
                ..Ec2Image::default()
            };
            orch.create_vm_with_resolved_image(
                &opts("vm-term-d", "ami-0term", None),
                &image,
                &payload("vm-term-d"),
                &BTreeMap::new(),
                Some("op-token-term"),
                &AwsLaunchOptions::default(),
            )
        }),
    ];
    for (name, launch) in launches {
        let server = start_ec2("<DescribeInstancesResponse/>");
        let orch = orchestrator(&server, AwsLaunchOptions::default());
        let id = launch(&orch).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(id, "i-0nsp9launched", "{name}");
        let captured = server.captured();
        let runs = requests_for(&captured, "RunInstances");
        // Vacuity guard: the launch reached the wire as one parsed request.
        assert_eq!(runs.len(), 1, "{name}: one RunInstances request");
        let run = &runs[0];
        log.line(format!("{name}: {run:?}"));
        assert_eq!(
            run.get("ImageId").map(String::as_str),
            Some("ami-0term"),
            "{name}"
        );
        assert!(
            run.get("UserData").is_some_and(|u| !u.is_empty()),
            "{name}: an enrollment launch carries the BI1 payload"
        );
        assert_eq!(
            run.get("InstanceInitiatedShutdownBehavior").map(String::as_str),
            Some("terminate"),
            "{name}: a session image launch terminates on guest shutdown"
        );
    }
}

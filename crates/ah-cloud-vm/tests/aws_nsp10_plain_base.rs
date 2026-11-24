// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore AKIANSP noble AAAAIK Blbn Xktdj EAAAAA clientkeyclientkeyclientkey hostkeyhostkeyhostkeyhost

//! NSP10 deliverable 3, the AWS launcher's half: the session image lookup
//! answers "none" only when EC2 answered, and the plain base launch asks for
//! the declared image and carries only the per-launch SSH access.
//!
//! `test_plain_base_launch_requests_the_declared_image_with_only_ssh_access`
//! drives `AwsEc2Orchestrator::find_session_image` and `launch_plain_base`
//! against a recording EC2 endpoint and asserts the requests: the session
//! image lookup (`Owner=self`), then `DescribeImages` of Canonical's
//! Ubuntu 24.04 series with the declared filters, then one `RunInstances` of
//! the newest image of it whose `UserData` is exactly the rendered access
//! document (no enrollment payload), tagged on instance and volumes. An
//! oversize access document is refused before any request; a lookup whose
//! request fails is an error, not "no image". The VM-backed end-to-end test
//! is `e2e_nsp10_plain_ami_plus_bundle_fallback_launch`
//! (`crates/ah-reprobuild-cache/tests/nsp10_plain_ami_bundle_fallback.rs`).
//!
//! Mocks (`allowed_mocks`): the recording endpoint
//! (`ah_cloud_vm::mock_http::MockServer`) stands in for EC2, which costs
//! money and cannot run here, as in the other NSP9/NSP10 tests. It serves a
//! fixed catalog and records every request; the server-side filters are
//! not modelled here (the end-to-end test's endpoint models them), so the
//! answer includes lookalikes and the launcher's own checks must pass them
//! over.

mod support;

use std::collections::BTreeMap;

use ah_cloud_vm::aws::{AwsCredentials, AwsEc2Config, AwsEc2Orchestrator, AwsLaunchOptions};
use ah_cloud_vm::aws_images::{PLAIN_BASE_OWNER, SessionImageLookup};
use ah_cloud_vm::aws_plain_base::{PlainBaseAccess, plain_base_user_data};
use ah_cloud_vm::mock_http::{CannedResponse, CapturedRequest, Method, MockServer};
use ah_vm::VmCreateOptions;
use base64::Engine as _;
use support::{parse_form, requests_for};

const PUBLIC: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIK0nsp10clientkeyclientkeyclientkeyAA nsp10";
const HOST: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIK0nsp10hostkeyhostkeyhostkeyhostAA host";

fn access(private_body: &str) -> PlainBaseAccess {
    PlainBaseAccess {
        authorized_key: PUBLIC.to_string(),
        host_private_key: format!(
            "-----BEGIN OPENSSH PRIVATE KEY-----\n{private_body}\n-----END OPENSSH PRIVATE KEY-----\n"
        ),
        host_public_key: HOST.to_string(),
    }
}

/// One `DescribeImages` item.
fn item(id: &str, owner: &str, name: &str, arch: &str, created: &str) -> String {
    format!(
        "<item><imageId>{id}</imageId><imageState>available</imageState>\
         <imageOwnerId>{owner}</imageOwnerId><architecture>{arch}</architecture>\
         <name>{name}</name><creationDate>{created}</creationDate>\
         <rootDeviceType>ebs</rootDeviceType><rootDeviceName>/dev/sda1</rootDeviceName>\
         <tagSet/></item>"
    )
}

fn images_xml(items: &[String]) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<DescribeImagesResponse xmlns="http://ec2.amazonaws.com/doc/2016-11-15/">
  <requestId>nsp10</requestId><imagesSet>{}</imagesSet>
</DescribeImagesResponse>"#,
        items.join("")
    )
}

/// The endpoint: no session image in the account; Canonical's series with
/// an older release and lookalikes (another owner, another architecture);
/// `fail_lookup` answers every `DescribeImages` with HTTP 500.
fn start_ec2(fail_lookup: bool) -> MockServer {
    let server = MockServer::start();
    server.route(Method::Post, "/", move |req: &CapturedRequest| {
        let form = parse_form(&req.body);
        match form.get("Action").map(String::as_str) {
            Some("DescribeImages") if fail_lookup => {
                CannedResponse::err(500, "InternalError: we encountered an internal error")
            }
            Some("DescribeImages") if form.get("Owner.1").map(String::as_str) == Some("self") => {
                CannedResponse::ok_xml(images_xml(&[]))
            }
            Some("DescribeImages") => {
                let series = "ubuntu/images/hvm-ssd-gp3/ubuntu-noble-24.04";
                CannedResponse::ok_xml(images_xml(&[
                    item(
                        "ami-0noble-old",
                        PLAIN_BASE_OWNER,
                        &format!("{series}-amd64-server-20260901"),
                        "x86_64",
                        "2026-09-01T10:00:00.000Z",
                    ),
                    item(
                        "ami-0noble-new",
                        PLAIN_BASE_OWNER,
                        &format!("{series}-amd64-server-20261017"),
                        "x86_64",
                        "2026-10-17T10:00:00.000Z",
                    ),
                    item(
                        "ami-0impostor",
                        "444455556666",
                        &format!("{series}-amd64-server-20261120"),
                        "x86_64",
                        "2026-11-20T10:00:00.000Z",
                    ),
                    item(
                        "ami-0noble-arm",
                        PLAIN_BASE_OWNER,
                        &format!("{series}-arm64-server-20261118"),
                        "arm64",
                        "2026-11-18T10:00:00.000Z",
                    ),
                ]))
            }
            Some("RunInstances") => CannedResponse::ok_xml(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<RunInstancesResponse xmlns="http://ec2.amazonaws.com/doc/2016-11-15/">
  <instancesSet><item><instanceId>i-0nsp10plain</instanceId>
    <instanceState><code>0</code><name>pending</name></instanceState></item></instancesSet>
</RunInstancesResponse>"#,
            ),
            other => CannedResponse::err(400, format!("unexpected action {other:?}")),
        }
    });
    server
}

fn orchestrator(server: &MockServer) -> AwsEc2Orchestrator {
    AwsEc2Orchestrator::new(
        AwsCredentials {
            access_key_id: "AKIANSP10PLAIN".to_string(),
            secret_access_key: "nsp10-plain-not-a-secret".to_string(),
            session_token: None,
            region: "eu-central-1".to_string(),
            expiration: None,
        },
        AwsEc2Config {
            endpoint_override: Some(server.base_url.clone()),
            ..AwsEc2Config::default()
        },
    )
    .expect("the adapter")
}

fn vm() -> VmCreateOptions<'static> {
    VmCreateOptions {
        name: Some("nsp10-plain"),
        image: "default",
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    }
}

/// @tag nsp10
#[test]
fn test_plain_base_launch_requests_the_declared_image_with_only_ssh_access() {
    let server = start_ec2(false);
    let orch = orchestrator(&server);

    // The account holds no session image: an answer, not an error.
    match orch.find_session_image("default", &AwsLaunchOptions::default()) {
        Ok(SessionImageLookup::Absent { reason }) => {
            assert!(reason.contains("no image tagged ah-name"), "{reason}")
        }
        other => panic!("{other:?}"),
    }
    // An explicit AMI is the caller's image, found without a request.
    let before = server.captured().len();
    assert!(matches!(
        orch.find_session_image("ami-0given", &AwsLaunchOptions::default()),
        Ok(SessionImageLookup::Found(image)) if image.image_id == "ami-0given"
    ));
    assert_eq!(server.captured().len(), before);

    let host_access = access("b3BlbnNzaC1rZXktdjEAAAAA-nsp10-host-secret");
    let tags = BTreeMap::from([("ah-lease-id".to_string(), "lease-nsp10".to_string())]);
    let launched = orch
        .launch_plain_base(
            &vm(),
            &host_access,
            &tags,
            Some("op-nsp10"),
            &AwsLaunchOptions::default(),
            false,
        )
        .expect("the plain base launch");
    assert_eq!(launched.instance_id, "i-0nsp10plain");
    assert_eq!(
        launched.image.image_id, "ami-0noble-new",
        "the newest of Canonical's series for the architecture"
    );

    let captured = server.captured();
    let describes = requests_for(&captured, "DescribeImages");
    assert_eq!(describes.len(), 2, "{describes:?}");
    let plain = &describes[1];
    let expected = [
        ("Owner.1", PLAIN_BASE_OWNER),
        ("Filter.1.Name", "name"),
        (
            "Filter.1.Value.1",
            "ubuntu/images/hvm-ssd-gp3/ubuntu-noble-24.04-amd64-server-*",
        ),
        ("Filter.2.Name", "architecture"),
        ("Filter.2.Value.1", "x86_64"),
        ("Filter.3.Name", "state"),
        ("Filter.3.Value.1", "available"),
        ("Filter.4.Name", "root-device-type"),
        ("Filter.4.Value.1", "ebs"),
        ("Filter.5.Name", "virtualization-type"),
        ("Filter.5.Value.1", "hvm"),
    ];
    for (key, value) in expected {
        assert_eq!(
            plain.get(key).map(String::as_str),
            Some(value),
            "{key}: {plain:?}"
        );
    }
    assert!(!plain.contains_key("IncludeDeprecated"));

    let runs = requests_for(&captured, "RunInstances");
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    assert_eq!(
        run.get("ImageId").map(String::as_str),
        Some("ami-0noble-new")
    );
    assert_eq!(run.get("ClientToken").map(String::as_str), Some("op-nsp10"));
    assert_eq!(
        run.get("TagSpecification.2.ResourceType").map(String::as_str),
        Some("volume"),
        "the volumes are tagged too"
    );
    let user_data = base64::engine::general_purpose::STANDARD
        .decode(run.get("UserData").expect("UserData"))
        .expect("base64");
    let user_data = String::from_utf8(user_data).expect("text");
    assert_eq!(
        user_data,
        plain_base_user_data(&host_access).expect("render")
    );
    assert!(user_data.len() <= ah_cloud_bootstrap::AWS_MAX_IN_BAND_USER_DATA_BYTES as usize);
    assert!(
        !user_data.contains("ah-bootstrap") && !user_data.contains("enrollment"),
        "no enrollment payload: {user_data}"
    );
    assert!(
        !run.contains_key("InstanceInitiatedShutdownBehavior"),
        "a delivery whose builds run over SSH keeps EC2's default: {run:?}"
    );

    // A session that runs on the instance terminates it on a guest-initiated
    // shutdown, as a session image's launch does (the in-guest TTL backup).
    let server = start_ec2(false);
    let orch = orchestrator(&server);
    orch.launch_plain_base(
        &vm(),
        &host_access,
        &tags,
        Some("op-nsp10-session"),
        &AwsLaunchOptions::default(),
        true,
    )
    .expect("the plain base session launch");
    let runs = requests_for(&server.captured(), "RunInstances");
    assert_eq!(runs.len(), 1);
    assert_eq!(
        runs[0].get("InstanceInitiatedShutdownBehavior").map(String::as_str),
        Some("terminate"),
        "{:?}",
        runs[0]
    );

    // Oversize access: refused before any EC2 request.
    let server = start_ec2(false);
    let orch = orchestrator(&server);
    let err = orch
        .launch_plain_base(
            &vm(),
            &access(&"A".repeat(9000)),
            &tags,
            None,
            &AwsLaunchOptions::default(),
            false,
        )
        .expect_err("an oversize document is refused");
    assert!(err.to_string().contains("in-band limit"), "{err}");
    assert!(server.captured().is_empty(), "nothing reached EC2");
}

/// A lookup that could not be made is an error: it never declares the
/// target as offering no image.
/// @tag nsp10
#[test]
fn test_a_failed_session_image_lookup_is_an_error_not_an_absence() {
    let server = start_ec2(true);
    let orch = orchestrator(&server);
    let err = orch
        .find_session_image("default", &AwsLaunchOptions::default())
        .expect_err("a failed DescribeImages is an error");
    assert!(err.to_string().contains("HTTP 500"), "{err}");
    let err = orch
        .find_session_image("not-an-image-reference", &AwsLaunchOptions::default())
        .expect_err("a malformed reference is an error");
    assert!(err.to_string().contains("neither an `ami-…` id"), "{err}");
}

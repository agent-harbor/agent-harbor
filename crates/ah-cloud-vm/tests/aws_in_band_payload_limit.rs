// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore inband inbandlimit inbandlaunched ASIAINBANDLIMITKEY unpadded

//! The AWS in-band payload limit: `AwsEc2Orchestrator` carries the bootstrap
//! payload in `UserData` only, and refuses one whose rendered cloud-config is
//! over 8 KiB before it sends EC2 anything (`specs/Cloud-VM-Bootstrap-Wire.md`
//! §3, AWS note: operator decision of 2026-11-16, which replaced the
//! second-stage pickup for AWS).
//!
//! - `aws_launch_refuses_a_payload_over_the_8_kib_in_band_limit`: a payload
//!   rendered at 8,193 bytes, and one at ~12 KiB (both under EC2's own 16 KiB,
//!   so the refusal is the new 8 KiB limit and not the platform ceiling, and
//!   both under the old renderer's base64 estimate, which would have launched
//!   them), are refused with an error naming the rendered size and the
//!   8,192-byte limit, and the endpoint records no request at all: no
//!   `DescribeImages`, no `RunInstances`.
//! - `aws_launch_at_the_8_kib_limit_goes_in_band`: a payload rendered at
//!   exactly 8,192 bytes launches; the one `RunInstances` request's
//!   `UserData` decodes to that exact cloud-config document (in band, not a
//!   second-stage descriptor).
//!
//! Mocks (`allowed_mocks`, NSP9/NSP10 plans): the recording endpoint
//! (`ah_cloud_vm::mock_http::MockServer`, reached through the adapter's
//! endpoint override) stands in for EC2, which costs money and cannot run in
//! CI. Requests are parsed as the EC2 Query API form body. The credentials
//! are a fixed non-AWS test key: no request leaves the host.
//!
//! Vacuity guards: each padded payload's rendered size is asserted to be the
//! intended one before the launch; the in-band test asserts exactly one
//! `RunInstances` request and decodes its `UserData`. Falsifying mutations
//! (performed by hand; see the NSP10 milestone note of 2026-11-16): raising
//! `AWS_MAX_IN_BAND_USER_DATA_BYTES` to 16 KiB turns the refusal test red
//! (the launch reaches `RunInstances`); comparing with `>=` instead of `>`
//! turns the at-the-limit test red; restoring second-stage support for AWS
//! turns both red.

mod support;

use std::collections::BTreeMap;

use ah_cloud_bootstrap::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod, base64_decode,
    render_cloud_init_yaml,
};
use ah_cloud_vm::aws::{AwsCredentials, AwsEc2Config, AwsEc2Orchestrator, AwsLaunchOptions};
use ah_cloud_vm::mock_http::{CannedResponse, CapturedRequest, Method, MockServer};
use ah_vm::VmCreateOptions;
use support::{TestLog, action_of, parse_form, requests_for};

/// The spec's limit, written out rather than taken from the crate constant,
/// so a change to the constant shows up as a launch that reaches EC2.
const LIMIT: usize = 8 * 1024;

/// A distinctive enrollment token, so the refusal can be checked not to echo
/// any part of the payload's secrets.
const ENROLLMENT_TOKEN: &str = "inbandlimit-enrollment-token-must-not-leak";

fn creds() -> AwsCredentials {
    AwsCredentials {
        access_key_id: "ASIAINBANDLIMITKEY".to_string(),
        secret_access_key: "in-band-limit-secret".to_string(),
        session_token: None,
        region: "eu-west-3".to_string(),
        expiration: None,
    }
}

fn base_payload(vm_id: &str) -> BootstrapPayload {
    BootstrapPayload::new(
        vm_id,
        "org-inband",
        "proj-inband",
        CreatorCredential {
            ssh_authorized_key: String::new(),
            ssh_from_cidrs: vec![],
            ssh_user: "agent".to_string(),
            purpose: "in-band limit".to_string(),
        },
        EnrollmentDetails {
            server_url: "http://ah.example.net:8080".to_string(),
            fleet_url: Some("https://ah.example.net:4433".to_string()),
            server_spiffe_id: "spiffe://ah.local/ah/serve/inband".to_string(),
            server_tls_pin_sha256: "ab".repeat(32),
            method: EnrollmentMethod::JwtToken,
            token: Some(ENROLLMENT_TOKEN.to_string()),
            token_jti: Some("jti".to_string()),
            token_expires_at: None,
            iid_attestor: None,
            feature_set_hint: vec![],
        },
    )
}

/// A payload whose rendered cloud-config document is exactly `target` bytes:
/// one padding entry in `feature_set_hint`, lengthened a byte at a time.
fn payload_rendered_at(vm_id: &str, target: usize) -> BootstrapPayload {
    let mut payload = base_payload(vm_id);
    payload.enrollment.feature_set_hint.push(String::new());
    let base = render_cloud_init_yaml(&payload).unwrap().len();
    assert!(
        base < target,
        "the unpadded payload ({base} bytes) is under {target}"
    );
    let mut pad = target - base;
    // A padding byte normally adds one rendered byte; walk until exact.
    loop {
        payload.enrollment.feature_set_hint[0] = "a".repeat(pad);
        let len = render_cloud_init_yaml(&payload).unwrap().len();
        match len.cmp(&target) {
            std::cmp::Ordering::Equal => return payload,
            std::cmp::Ordering::Less => pad += target - len,
            std::cmp::Ordering::Greater => {
                assert!(pad > 0, "cannot shrink the padding below zero");
                pad -= 1;
            }
        }
    }
}

fn opts(name: &str) -> VmCreateOptions<'_> {
    VmCreateOptions {
        name: Some(name),
        image: "ami-0inbandlimit",
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    }
}

/// The recording EC2 endpoint: answers `RunInstances`, refuses anything else.
fn start_ec2() -> MockServer {
    let server = MockServer::start();
    server.route(
        Method::Post,
        "/",
        |req: &CapturedRequest| match parse_form(&req.body).get("Action").map(String::as_str) {
            Some("RunInstances") => CannedResponse::ok_xml(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<RunInstancesResponse xmlns="http://ec2.amazonaws.com/doc/2016-11-15/">
  <reservationId>r-0inband</reservationId>
  <instancesSet>
    <item>
      <instanceId>i-0inbandlaunched</instanceId>
      <instanceState><code>0</code><name>pending</name></instanceState>
    </item>
  </instancesSet>
</RunInstancesResponse>"#,
            ),
            other => CannedResponse::err(400, format!("unexpected action {other:?}")),
        },
    );
    server
}

fn orchestrator(server: &MockServer) -> AwsEc2Orchestrator {
    AwsEc2Orchestrator::new(
        creds(),
        AwsEc2Config {
            endpoint_override: Some(server.base_url.clone()),
            ..AwsEc2Config::default()
        },
    )
    .unwrap()
}

#[test]
fn aws_launch_refuses_a_payload_over_the_8_kib_in_band_limit() {
    let log = TestLog::new("aws_launch_refuses_a_payload_over_the_8_kib_in_band_limit");
    for (vm_id, target) in [
        ("vm-inband-over-1", LIMIT + 1),
        ("vm-inband-over-12k", 12 * 1024),
    ] {
        let payload = payload_rendered_at(vm_id, target);
        let rendered = render_cloud_init_yaml(&payload).unwrap().len();
        // Vacuity guard: over the new limit, under EC2's own 16 KiB.
        assert_eq!(rendered, target);
        assert!(rendered > LIMIT && rendered < 16 * 1024);
        log.line(format!("{vm_id}: rendered {rendered} bytes"));

        let server = start_ec2();
        let result = orchestrator(&server).create_vm_with_launch_options(
            &opts(vm_id),
            &payload,
            &BTreeMap::new(),
            Some("op-token-inband"),
            &AwsLaunchOptions::default(),
        );
        log.line(format!("{vm_id}: {result:?}"));
        // The endpoint first: nothing may reach EC2, whatever the result.
        let captured = server.captured();
        for req in &captured {
            log.line(format!("{vm_id}: EC2 saw {}", action_of(req)));
        }
        assert!(
            requests_for(&captured, "RunInstances").is_empty(),
            "{vm_id}: no RunInstances request reached the endpoint"
        );
        assert!(
            captured.is_empty(),
            "{vm_id}: the refusal comes before any EC2 request"
        );
        let msg = result.expect_err("a payload over 8 KiB rendered is refused").to_string();
        assert!(
            msg.contains(&format!("{rendered} bytes rendered"))
                && msg.contains("8192-byte in-band limit")
                && msg.contains("second-stage pickup"),
            "the error names the rendered size and the 8 KiB limit: {msg}"
        );
        assert!(
            !msg.contains(ENROLLMENT_TOKEN) && !msg.contains("must-not-leak"),
            "the refusal does not echo the enrollment token: {msg}"
        );
    }
}

#[test]
fn aws_launch_at_the_8_kib_limit_goes_in_band() {
    let log = TestLog::new("aws_launch_at_the_8_kib_limit_goes_in_band");
    let payload = payload_rendered_at("vm-inband-at-limit", LIMIT);
    let expected = render_cloud_init_yaml(&payload).unwrap();
    assert_eq!(
        expected.len(),
        LIMIT,
        "the payload renders at exactly 8 KiB"
    );

    let server = start_ec2();
    let id = orchestrator(&server)
        .create_vm_with_launch_options(
            &opts("vm-inband-at-limit"),
            &payload,
            &BTreeMap::new(),
            Some("op-token-inband-at"),
            &AwsLaunchOptions::default(),
        )
        .expect("a payload of exactly 8 KiB rendered launches");
    assert_eq!(id, "i-0inbandlaunched");
    let runs = requests_for(&server.captured(), "RunInstances");
    assert_eq!(runs.len(), 1, "one RunInstances request");
    let user_data = runs[0].get("UserData").expect("RunInstances carries UserData");
    let decoded = String::from_utf8(base64_decode(user_data).unwrap()).unwrap();
    log.line(format!(
        "UserData: {} base64 bytes, {} decoded",
        user_data.len(),
        decoded.len()
    ));
    assert_eq!(
        decoded, expected,
        "UserData is the rendered cloud-config, in band"
    );
    assert!(
        !decoded.contains("second_stage"),
        "no second-stage descriptor"
    );
}

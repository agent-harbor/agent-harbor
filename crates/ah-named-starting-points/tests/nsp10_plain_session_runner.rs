// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore AKIANSP

//! NSP10 deliverable 5 (CVA-AREQ3; `specs/Cloud-VM-Adapters.md` § "Running a
//! session on a plain base instance"): a session on the plain base image
//! needs the static `ah` it installs, so a launch without
//! `[cloud.aws] plain-base-ah-binary`, or with one that names no usable
//! file, is refused before any EC2 request: no `DescribeImages`, no
//! `RunInstances`, and no key minted. The configured value (`[cloud.aws]`)
//! and a launch's own value are both honoured, the launch's winning.
//!
//! The positive path, and the checksum control after the copy, run on a
//! local VM in `crates/ah-cli/tests/nsp10_plain_ami_fallback.rs`.
//!
//! allowed_mocks: the recording endpoint (`ah_cloud_vm::mock_http`) stands
//! in for EC2, which costs money and cannot run here. It answers every
//! request with an error, so a request that reached it would also fail the
//! launch differently; the test asserts it received none.

use ah_cloud_bootstrap::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
};
use ah_cloud_vm::aws::{AwsCredentials, AwsEc2Config, AwsEc2Orchestrator, AwsLaunchOptions};
use ah_cloud_vm::mock_http::{CannedResponse, Method, MockServer};
use ah_named_starting_points::aws_delivery::{
    AwsDeliveryError, AwsSessionRequest, PlainSessionOptions, launch_aws_plain_session,
};
use ah_named_starting_points::delivery::DEFAULT_TARGET_STAGING;
use ah_named_starting_points::session_guest::{DEFAULT_PROVISIONING_STAGING, SessionGuestError};
use ah_vm::VmCreateOptions;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn endpoint() -> MockServer {
    let server = MockServer::start();
    server.route(Method::Post, "/", |_| {
        CannedResponse::err(500, "no request should reach EC2")
    });
    server
}

fn orchestrator(server: &MockServer, configured: AwsLaunchOptions) -> AwsEc2Orchestrator {
    AwsEc2Orchestrator::new(
        AwsCredentials {
            access_key_id: "AKIANSP10REFUSAL".to_string(),
            secret_access_key: "nsp10-refusal-not-a-secret".to_string(),
            session_token: None,
            region: "eu-central-1".to_string(),
            expiration: None,
        },
        AwsEc2Config {
            endpoint_override: Some(server.base_url.clone()),
            launch: configured,
            ..AwsEc2Config::default()
        },
    )
    .expect("the adapter")
}

fn payload() -> BootstrapPayload {
    BootstrapPayload::new(
        "vm-nsp10-refusal",
        "org-nsp10",
        "proj-nsp10",
        CreatorCredential {
            ssh_authorized_key: String::new(),
            ssh_from_cidrs: vec![],
            ssh_user: "agent".to_string(),
            purpose: "nsp10".to_string(),
        },
        EnrollmentDetails {
            server_url: "https://ah.example.net:8443".to_string(),
            fleet_url: None,
            server_spiffe_id: "spiffe://ah.local/ah/serve/nsp10".to_string(),
            server_tls_pin_sha256: "cd".repeat(32),
            method: EnrollmentMethod::JwtToken,
            token: Some("nsp10-refusal-token".to_string()),
            token_jti: Some("jti".to_string()),
            token_expires_at: None,
            iid_attestor: None,
            feature_set_hint: vec![],
        },
    )
}

fn launch(
    orchestrator: &AwsEc2Orchestrator,
    per_launch: &AwsLaunchOptions,
    work_dir: &Path,
) -> Result<(), AwsDeliveryError> {
    let bootstrap = payload();
    let tags = BTreeMap::new();
    launch_aws_plain_session(
        orchestrator,
        &AwsSessionRequest {
            region: "eu-central-1",
            vm: VmCreateOptions {
                name: Some("nsp10-refusal"),
                image: "default",
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: vec![],
                ssh_user: None,
                cloud_init: None,
            },
            bootstrap: &bootstrap,
            tags: &tags,
            idempotency_token: None,
            launch: per_launch,
        },
        &PlainSessionOptions {
            bundle: None,
            work_dir,
            ssh_port: 22,
            reachable_within: Duration::from_secs(5),
            provisioning_staging: DEFAULT_PROVISIONING_STAGING,
            bundle_staging: DEFAULT_TARGET_STAGING,
        },
    )
    .map(|_| ())
}

/// Without the setting, or with one naming no usable file, the launch is
/// refused naming the setting and sends nothing to EC2; a configured value
/// is read, and a launch's own value overrides it.
/// @tag nsp10
#[test]
fn nsp10_plain_session_without_its_ah_is_refused_before_any_ec2_request() {
    let dir = tempfile::tempdir().expect("dir");

    // Not configured anywhere.
    let server = endpoint();
    let work = dir.path().join("unset");
    let err = launch(
        &orchestrator(&server, AwsLaunchOptions::default()),
        &AwsLaunchOptions::default(),
        &work,
    )
    .expect_err("refused");
    assert!(
        matches!(
            err,
            AwsDeliveryError::SessionGuest(SessionGuestError::NoAhBinary)
        ),
        "{err}"
    );
    assert!(
        err.to_string().contains("[cloud.aws] plain-base-ah-binary is not set"),
        "the refusal names the setting: {err}"
    );
    assert!(server.captured().is_empty(), "no EC2 request at all");
    assert!(!work.exists(), "nothing was minted or exported");

    // Configured, but naming a file that is not there.
    let missing = dir.path().join("no-such-ah");
    let configured = AwsLaunchOptions {
        plain_base_ah_binary: Some(missing.clone()),
        ..AwsLaunchOptions::default()
    };
    let server = endpoint();
    let err = launch(
        &orchestrator(&server, configured.clone()),
        &AwsLaunchOptions::default(),
        &dir.path().join("missing"),
    )
    .expect_err("refused");
    let text = err.to_string();
    assert!(
        matches!(
            err,
            AwsDeliveryError::SessionGuest(SessionGuestError::AhBinary { .. })
        ) && text.contains(&missing.display().to_string()),
        "the configured value is the one checked: {text}"
    );
    assert!(server.captured().is_empty(), "no EC2 request at all");

    // A launch's own value wins over the configured one: here a directory.
    let server = endpoint();
    let err = launch(
        &orchestrator(&server, configured),
        &AwsLaunchOptions {
            plain_base_ah_binary: Some(PathBuf::from(dir.path())),
            ..AwsLaunchOptions::default()
        },
        &dir.path().join("directory"),
    )
    .expect_err("refused");
    assert!(err.to_string().contains("not a regular file"), "{err}");
    assert!(server.captured().is_empty(), "no EC2 request at all");

    // Vacuity guard: with a usable file the launch goes on to EC2 (which
    // refuses it here), so the refusals above are the setting's.
    let ah = dir.path().join("ah");
    std::fs::write(&ah, b"\x7fELF stand-in").expect("file");
    let server = endpoint();
    let err = launch(
        &orchestrator(&server, AwsLaunchOptions::default()),
        &AwsLaunchOptions {
            plain_base_ah_binary: Some(ah),
            ..AwsLaunchOptions::default()
        },
        &dir.path().join("usable"),
    )
    .expect_err("EC2 refuses");
    assert!(matches!(err, AwsDeliveryError::Launcher(_)), "{err}");
    assert!(!server.captured().is_empty(), "the launch reached EC2");
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the AWS EC2 adapter.
//!
//! Each test stands up a [`MockServer`] that masquerades as the EC2
//! Query API, drives the adapter through `create_vm_with_bootstrap` /
//! `start_vm` / `stop_vm` / `finalize_as_image` / `image_digest`, and
//! asserts that:
//!
//! - The right `Action=…` parameter was sent.
//! - The `UserData` parameter contains a base64-encoded
//!   cloud-init document (per BI1 §3 — AWS row).
//! - The expected tags (`ah-name`, `ah-channel`, `ah-version`,
//!   `ah-vm-id`) are attached.
//! - Errors at the EC2 layer surface as `VmError::OperationFailed`.

use ah_cloud_bootstrap::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
};
use ah_cloud_vm::aws::{AwsCredentials, AwsEc2Config, AwsEc2Orchestrator};
use ah_cloud_vm::mock_http::{CannedResponse, Method, MockServer};
use ah_cloud_vm::{CloudOrchestrator, ListFilter};
use ah_vm::{VmCreateOptions, VmError, VmOrchestrator, VmState};

fn test_creds() -> AwsCredentials {
    AwsCredentials {
        access_key_id: "TESTKEY".to_string(),
        secret_access_key: "TESTSECRET".to_string(),
        session_token: None,
        region: "us-east-1".to_string(),
        expiration: None,
    }
}

fn sample_bootstrap(vm_id: &str) -> BootstrapPayload {
    BootstrapPayload::new(
        vm_id,
        "acme",
        "prod",
        CreatorCredential {
            ssh_authorized_key: "ssh-ed25519 AAAA-test".to_string(),
            ssh_from_cidrs: vec![],
            ssh_user: "admin".to_string(),
            purpose: "break-glass".to_string(),
        },
        EnrollmentDetails {
            server_url: "https://ap.example.com".to_string(),
            fleet_url: None,
            server_spiffe_id: "spiffe://example.org/ah/serve".to_string(),
            server_tls_pin_sha256: "deadbeef".to_string(),
            method: EnrollmentMethod::IidAws,
            token: None,
            token_jti: None,
            token_expires_at: None,
            iid_attestor: None,
            feature_set_hint: vec!["browser.automation".to_string()],
        },
    )
}

fn run_instances_response(instance_id: &str) -> CannedResponse {
    CannedResponse::ok_xml(format!(
        r#"<?xml version="1.0"?>
        <RunInstancesResponse>
          <instancesSet>
            <item><instanceId>{instance_id}</instanceId></item>
          </instancesSet>
        </RunInstancesResponse>"#
    ))
}

#[test]
fn create_vm_with_bootstrap_attaches_base64_user_data() {
    let server = MockServer::start();
    server.route(Method::Post, "/", |_req| {
        run_instances_response("i-bootstrap")
    });

    let cfg = AwsEc2Config {
        endpoint_override: Some(server.base_url.clone()),
        ..AwsEc2Config::default()
    };
    let orch = AwsEc2Orchestrator::new(test_creds(), cfg).unwrap();

    let opts = VmCreateOptions {
        name: Some("integration-aws"),
        image: "ami-test",
        cpus: Some(4),
        memory_mb: None,
        disk_gb: None,
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    };
    let payload = sample_bootstrap("ah-int-01");
    let id = orch
        .create_vm_with_bootstrap(&opts, &payload, &std::collections::BTreeMap::new())
        .unwrap();
    assert_eq!(id, "i-bootstrap");

    let captured = server.captured();
    let body = String::from_utf8_lossy(&captured[0].body);
    // Confirm RunInstances + UserData.
    assert!(body.contains("Action=RunInstances"));
    assert!(body.contains("UserData="));
    // The UserData is base64; extract the value and verify it decodes
    // to a cloud-init YAML document.
    let user_data = body
        .split('&')
        .find_map(|p| p.strip_prefix("UserData="))
        .expect("UserData= present");
    // URL-decode + base64-decode.
    let url_decoded = urlencoding_decode(user_data);
    let decoded = base64_std_decode(&url_decoded);
    let yaml = String::from_utf8_lossy(&decoded);
    assert!(yaml.starts_with("#cloud-config"), "got: {yaml}");
    assert!(yaml.contains("/var/lib/ah/bootstrap.json"));
    // The embedded JSON must contain the vm_id and the IidAws method.
    assert!(yaml.contains("ah-int-01"));
    assert!(yaml.contains("iid_aws") || yaml.contains("IidAws"));
}

/// Durable-Execution-State-and-HA M2 / I2: the lease+owner tag map the
/// AH server passes to `create_vm_with_bootstrap` is stamped onto the
/// RunInstances request's `TagSpecifications`, so the reconciler can match
/// the created instance back to its lease by tag and enumerate everything
/// the deployment owns. This is the AWS proof case for invariant I2.
#[test]
fn create_vm_with_bootstrap_stamps_lease_and_owner_tags() {
    let server = MockServer::start();
    server.route(Method::Post, "/", |_req| run_instances_response("i-tagged"));

    let cfg = AwsEc2Config {
        endpoint_override: Some(server.base_url.clone()),
        ..AwsEc2Config::default()
    };
    let orch = AwsEc2Orchestrator::new(test_creds(), cfg).unwrap();

    let opts = VmCreateOptions {
        name: Some("tagged"),
        image: "ami-test",
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    };
    let payload = sample_bootstrap("ah-int-tags");

    // The exact tag map the M1 `lease_tags()` helper produces:
    // `ah-lease-id=<lease>` + `ah-owner=<deployment>`.
    let mut tags = std::collections::BTreeMap::new();
    tags.insert("ah-lease-id".to_string(), "lease-abc123".to_string());
    tags.insert("ah-owner".to_string(), "deploy-xyz".to_string());

    let id = orch.create_vm_with_bootstrap(&opts, &payload, &tags).unwrap();
    assert_eq!(id, "i-tagged");

    let captured = server.captured();
    let body = String::from_utf8_lossy(&captured[0].body).to_string();
    // RunInstances form-encodes `&`-separated key=value pairs; both the
    // tag key and the tag value must be present on the same numbered
    // TagSpecification entry. We assert the key/value pairs appear (the
    // exact numbering — 3 and 4 — follows the two built-in tags).
    assert!(body.contains("Action=RunInstances"), "got: {body}");
    assert!(
        body.contains("ah-lease-id") && body.contains("lease-abc123"),
        "RunInstances must carry the ah-lease-id tag (I2); got: {body}"
    );
    assert!(
        body.contains("ah-owner") && body.contains("deploy-xyz"),
        "RunInstances must carry the ah-owner tag (I2); got: {body}"
    );
    // Both must ride on the instance TagSpecification (ResourceType=instance).
    assert!(
        body.contains("TagSpecification.1.ResourceType=instance"),
        "tags must be stamped on the instance ResourceType; got: {body}"
    );
}

/// Durable-Execution-State-and-HA M3: `list_tagged` issues a
/// `DescribeInstances` with a server-side `tag:ah-owner=<deployment>` filter
/// and parses the `ah-lease-id`/`ah-owner` tags back out of each instance's
/// `<tagSet>`. The mock applies the server-side filter (as real EC2 does) so
/// only the owner-matching instance is returned; the test asserts the parsed
/// result carries the correct lease id and that the other-owner / untagged
/// instances do not appear.
#[test]
fn list_tagged_returns_only_owner_matching_with_parsed_lease() {
    let server = MockServer::start();
    server.route(Method::Post, "/", |req| {
        let body = String::from_utf8_lossy(&req.body);
        assert!(body.contains("Action=DescribeInstances"), "got: {body}");
        // The adapter must send the server-side owner filter.
        assert!(
            body.contains("tag%3Aah-owner") || body.contains("tag:ah-owner"),
            "DescribeInstances must carry tag:ah-owner filter; got: {body}"
        );
        // Real EC2 applies the filter server-side: return ONLY the
        // owner-matching instance. (The other-owner + untagged instances are
        // modeled by their absence from the filtered response.)
        CannedResponse::ok_xml(
            r#"<?xml version="1.0"?>
            <DescribeInstancesResponse>
              <reservationSet>
                <item>
                  <instancesSet>
                    <item>
                      <instanceId>i-owned-1</instanceId>
                      <instanceState><code>16</code><name>running</name></instanceState>
                      <tagSet>
                        <item><key>Name</key><value>ah-vm-a</value></item>
                        <item><key>ah-owner</key><value>deploy-xyz</value></item>
                        <item><key>ah-lease-id</key><value>lease-abc123</value></item>
                      </tagSet>
                    </item>
                  </instancesSet>
                </item>
              </reservationSet>
            </DescribeInstancesResponse>"#,
        )
    });

    let cfg = AwsEc2Config {
        endpoint_override: Some(server.base_url.clone()),
        ..AwsEc2Config::default()
    };
    let orch = AwsEc2Orchestrator::new(test_creds(), cfg).unwrap();

    let mut tags = std::collections::BTreeMap::new();
    tags.insert("ah-owner".to_string(), "deploy-xyz".to_string());
    let filter = ListFilter { tags };

    let found = orch.list_tagged(&filter).expect("list_tagged");
    assert_eq!(
        found.len(),
        1,
        "only the owner-matching instance, got: {found:?}"
    );
    let r = &found[0];
    assert_eq!(r.vm_id, "i-owned-1");
    assert_eq!(r.state, VmState::Running);
    assert_eq!(
        r.tags.get("ah-lease-id").map(String::as_str),
        Some("lease-abc123"),
        "the ah-lease-id tag must be parsed back out of the tagSet"
    );
    assert_eq!(
        r.tags.get("ah-owner").map(String::as_str),
        Some("deploy-xyz")
    );
}

/// The XML parser must isolate each instance's tags: a second, different-owner
/// instance present in the response (e.g. a mock that does NOT apply the
/// server-side filter) must NOT contribute its tags to the first, and the
/// reconciler-side owner match (done on the parsed `ah-owner` tag) selects only
/// the right one. This guards the per-instance tag bounding directly.
#[test]
fn list_tagged_isolates_tags_per_instance() {
    let server = MockServer::start();
    server.route(Method::Post, "/", |_req| {
        CannedResponse::ok_xml(
            r#"<?xml version="1.0"?>
            <DescribeInstancesResponse>
              <reservationSet>
                <item>
                  <instancesSet>
                    <item>
                      <instanceId>i-owned-1</instanceId>
                      <instanceState><name>running</name></instanceState>
                      <tagSet>
                        <item><key>ah-owner</key><value>deploy-xyz</value></item>
                        <item><key>ah-lease-id</key><value>lease-abc123</value></item>
                      </tagSet>
                    </item>
                    <item>
                      <instanceId>i-other-2</instanceId>
                      <instanceState><name>running</name></instanceState>
                      <tagSet>
                        <item><key>ah-owner</key><value>some-other-deploy</value></item>
                        <item><key>ah-lease-id</key><value>lease-zzz999</value></item>
                      </tagSet>
                    </item>
                    <item>
                      <instanceId>i-terminated-3</instanceId>
                      <instanceState><name>terminated</name></instanceState>
                      <tagSet>
                        <item><key>ah-owner</key><value>deploy-xyz</value></item>
                      </tagSet>
                    </item>
                  </instancesSet>
                </item>
              </reservationSet>
            </DescribeInstancesResponse>"#,
        )
    });

    let cfg = AwsEc2Config {
        endpoint_override: Some(server.base_url.clone()),
        ..AwsEc2Config::default()
    };
    let orch = AwsEc2Orchestrator::new(test_creds(), cfg).unwrap();
    let found = orch.list_tagged(&ListFilter::default()).expect("list_tagged");

    // Terminated instance dropped; the two live ones parsed with their OWN tags.
    assert_eq!(found.len(), 2, "terminated dropped, got: {found:?}");
    let owned = found.iter().find(|r| r.vm_id == "i-owned-1").expect("i-owned-1");
    assert_eq!(
        owned.tags.get("ah-owner").map(String::as_str),
        Some("deploy-xyz")
    );
    assert_eq!(
        owned.tags.get("ah-lease-id").map(String::as_str),
        Some("lease-abc123")
    );
    let other = found.iter().find(|r| r.vm_id == "i-other-2").expect("i-other-2");
    assert_eq!(
        other.tags.get("ah-owner").map(String::as_str),
        Some("some-other-deploy"),
        "second instance must keep its own owner, not leak the first's"
    );
    assert_eq!(
        other.tags.get("ah-lease-id").map(String::as_str),
        Some("lease-zzz999")
    );
}

#[test]
fn create_vm_picks_instance_type_from_cpus() {
    let server = MockServer::start();
    server.route(Method::Post, "/", |_req| run_instances_response("i-big"));

    let cfg = AwsEc2Config {
        endpoint_override: Some(server.base_url.clone()),
        ..AwsEc2Config::default()
    };
    let orch = AwsEc2Orchestrator::new(test_creds(), cfg).unwrap();

    let opts = VmCreateOptions {
        name: Some("big"),
        image: "ami-test",
        cpus: Some(8),
        memory_mb: None,
        disk_gb: None,
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    };
    let _ = orch.create_vm(&opts).unwrap();

    let body = String::from_utf8_lossy(&server.captured()[0].body).to_string();
    assert!(body.contains("InstanceType=m5.2xlarge"), "got: {body}");
}

#[test]
fn lifecycle_round_trip_dispatches_each_action() {
    let server = MockServer::start();
    server.route(Method::Post, "/", |_req| run_instances_response("i-life"));

    let cfg = AwsEc2Config {
        endpoint_override: Some(server.base_url.clone()),
        ..AwsEc2Config::default()
    };
    let orch = AwsEc2Orchestrator::new(test_creds(), cfg).unwrap();

    let opts = VmCreateOptions {
        name: Some("life"),
        image: "ami-life",
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    };
    let id = orch.create_vm(&opts).unwrap();
    orch.start_vm(&id).unwrap();
    orch.stop_vm(&id, true).unwrap();
    orch.delete_vm(&id, true).unwrap();

    let bodies: Vec<String> = server
        .captured()
        .iter()
        .map(|r| String::from_utf8_lossy(&r.body).to_string())
        .collect();
    // Confirm each action present at least once.
    let actions: Vec<&'static str> = vec![
        "RunInstances",
        "StartInstances",
        "StopInstances",
        "TerminateInstances",
    ];
    for action in &actions {
        assert!(
            bodies.iter().any(|b| b.contains(&format!("Action={action}"))),
            "missing Action={action}; got bodies: {bodies:?}"
        );
    }

    // The stop should have included Force=true.
    assert!(
        bodies
            .iter()
            .any(|b| b.contains("Action=StopInstances") && b.contains("Force=true")),
        "force flag missing from StopInstances"
    );
}

#[test]
fn finalize_as_image_tags_with_ah_name() {
    let server = MockServer::start();
    server.route(Method::Post, "/", |_req| {
        CannedResponse::ok_xml(
            r#"<?xml version="1.0"?>
            <CreateImageResponse>
              <imageId>ami-newgolden</imageId>
            </CreateImageResponse>"#,
        )
    });

    let cfg = AwsEc2Config {
        endpoint_override: Some(server.base_url.clone()),
        ..AwsEc2Config::default()
    };
    let orch = AwsEc2Orchestrator::new(test_creds(), cfg).unwrap();

    let new_ami = orch
        .finalize_as_image(&"i-src".to_string(), "agent-harbor-base-aarch64-2026.06.15")
        .unwrap();
    assert_eq!(new_ami, "ami-newgolden");

    let body = String::from_utf8_lossy(&server.captured()[0].body).to_string();
    assert!(body.contains("Action=CreateImage"));
    assert!(body.contains("InstanceId=i-src"));
    assert!(body.contains("Name=agent-harbor-base-aarch64-2026.06.15"));
    assert!(
        body.contains("TagSpecification.1.Tag.1.Key=ah-name"),
        "missing ah-name tag: {body}"
    );
}

#[test]
fn ec2_5xx_surfaces_as_operation_failed() {
    let server = MockServer::start();
    server.route(Method::Post, "/", |_req| CannedResponse {
        status: 500,
        body: "<Error><Message>throttled</Message></Error>".to_string(),
        content_type: "application/xml",
    });

    let cfg = AwsEc2Config {
        endpoint_override: Some(server.base_url.clone()),
        ..AwsEc2Config::default()
    };
    let orch = AwsEc2Orchestrator::new(test_creds(), cfg).unwrap();

    let opts = VmCreateOptions {
        name: Some("fail"),
        image: "ami-fail",
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    };
    match orch.create_vm(&opts) {
        Err(VmError::OperationFailed(msg)) => assert!(msg.contains("HTTP 500"), "got: {msg}"),
        other => panic!("expected OperationFailed, got {other:?}"),
    }
}

#[test]
fn cloud_id_is_stable() {
    let cfg = AwsEc2Config::default();
    let orch = AwsEc2Orchestrator::new(test_creds(), cfg).unwrap();
    assert_eq!(orch.cloud_id(), "aws-ec2");
    assert_eq!(orch.id(), "aws-ec2");
    assert_eq!(orch.name(), "AWS EC2");
}

// ---------------------------------------------------------------------------
// Helpers (in-test, not shared with the crate's public surface).
// ---------------------------------------------------------------------------

fn urlencoding_decode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'+' {
            out.push(' ');
            i += 1;
        } else if c == b'%' && i + 2 < bytes.len() {
            let hex = &s[i + 1..i + 3];
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v as char);
                i += 3;
            } else {
                out.push(c as char);
                i += 1;
            }
        } else {
            out.push(c as char);
            i += 1;
        }
    }
    out
}

fn base64_std_decode(s: &str) -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(s).unwrap_or_default()
}

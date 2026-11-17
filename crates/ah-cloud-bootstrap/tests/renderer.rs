// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]

//! BI1 verification — per-platform renderer round-trip + the AWS in-band
//! limit (AWS refuses an oversize payload; it has no second-stage
//! fall-back since the operator decision of 2026-11-16).
//!
//! See `milestones/Cloud-VM-Bootstrap-Wire.plan.org` §BI1.

use std::path::PathBuf;

use ah_cloud_bootstrap::{
    AWS_MAX_IN_BAND_USER_DATA_BYTES, BootstrapCarrier, BootstrapPayload, CreatorCredential,
    EnrollmentDetails, EnrollmentMethod, PickupTicket, Platform, RenderContext, RenderError,
    RenderedBootstrap, UserDataKind, base64_decode, nocloud, renderer_for,
};
use tempfile::TempDir;

fn sample_payload() -> BootstrapPayload {
    let creator = CreatorCredential {
        ssh_authorized_key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIH2example".to_string(),
        ssh_from_cidrs: vec!["203.0.113.0/24".to_string()],
        ssh_user: "admin".to_string(),
        purpose: "break-glass administrative recovery only".to_string(),
    };
    let enrollment = EnrollmentDetails {
        server_url: "https://ap.example.com".to_string(),
        fleet_url: None,
        server_spiffe_id: "spiffe://example.org/ah/serve".to_string(),
        server_tls_pin_sha256: "0a1b2c3d".to_string(),
        method: EnrollmentMethod::JwtToken,
        token: Some("eyJhbGciOi".to_string()),
        token_jti: Some("01HVZK74E8".to_string()),
        token_expires_at: Some("2026-06-10T13:15:00Z".to_string()),
        iid_attestor: None,
        feature_set_hint: vec!["browser.automation".to_string(), "vm.kvm".to_string()],
    };
    BootstrapPayload::new("ah-vm-01HVZK74E8", "acme", "prod", creator, enrollment)
}

/// Simulate the in-guest read path for a single rendered carrier and
/// recover the canonical [`BootstrapPayload`]. Mirrors §4 of
/// `Cloud-VM-Bootstrap-Wire.md` (cloud-init NoCloud path → fw_cfg →
/// virtio-fs share → Kubernetes Secret).
fn parse_in_guest(rendered: &RenderedBootstrap) -> BootstrapPayload {
    match rendered {
        RenderedBootstrap::UserData { bytes, kind } => {
            let raw = match kind {
                UserDataKind::Utf8 => bytes.clone(),
                UserDataKind::Base64 => {
                    base64_decode(std::str::from_utf8(bytes).expect("utf8")).expect("base64 decode")
                }
            };
            extract_bootstrap_from_cloud_init(&raw)
        }
        RenderedBootstrap::NoCloudIso { iso_bytes } => {
            let (_meta, user) = nocloud::parse_iso(iso_bytes).expect("parse iso");
            extract_bootstrap_from_cloud_init(&user)
        }
        RenderedBootstrap::VirtioFsShare { root, tag } => {
            assert_eq!(tag, "ah-bootstrap", "unexpected share tag");
            let path = root.join("bootstrap.json");
            let bytes = std::fs::read(&path).expect("read bootstrap.json");
            serde_json::from_slice(&bytes).expect("parse bootstrap.json")
        }
        RenderedBootstrap::FwCfgBlob { name, bytes } => {
            assert!(
                name.starts_with("opt/com.agent-harbor/"),
                "unexpected fw_cfg name: {name}"
            );
            serde_json::from_slice(bytes).expect("parse fw_cfg bytes")
        }
        RenderedBootstrap::K8sSecretNoCloud {
            base64_user_data, ..
        } => {
            let raw = base64_decode(base64_user_data).expect("k8s secret base64");
            extract_bootstrap_from_cloud_init(&raw)
        }
        RenderedBootstrap::SecondStageDescriptor { .. } => {
            panic!("expected an in-band payload, got a second-stage descriptor")
        }
    }
}

fn extract_bootstrap_from_cloud_init(bytes: &[u8]) -> BootstrapPayload {
    let text = std::str::from_utf8(bytes).expect("cloud-init utf8");
    let yaml_body = text.strip_prefix("#cloud-config\n").unwrap_or(text);
    let val: serde_yaml::Value = serde_yaml::from_str(yaml_body).expect("parse yaml");
    let content = val
        .get("write_files")
        .and_then(|v| v.as_sequence())
        .and_then(|s| s.first())
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .expect("write_files[0].content");
    serde_json::from_str(content).expect("parse bootstrap.json")
}

#[test]
fn renderer_round_trip_per_platform() {
    let payload = sample_payload();
    // Each platform that needs a stage_dir gets its own tempdir.
    let staging = TempDir::new().expect("tempdir");
    for platform in Platform::ALL {
        let renderer = renderer_for(*platform);
        let caps = renderer.caps();
        let stage_dir: Option<PathBuf> = match caps.bootstrap_carrier {
            BootstrapCarrier::SharedFolder => {
                Some(staging.path().join(format!("share-{}", platform.id())))
            }
            _ => None,
        };
        let ctx = RenderContext {
            stage_dir,
            pickup_ticket: None,
            k8s_namespace: Some("ah".to_string()),
            k8s_secret_name: Some(format!("ah-bs-{}", platform.id())),
        };
        let rendered = renderer
            .render(&payload, &ctx)
            .unwrap_or_else(|e| panic!("renderer for {} failed: {e}", platform.id()));

        // Assert the carrier variant matches the declared capability.
        match (&rendered, caps.bootstrap_carrier) {
            (RenderedBootstrap::UserData { .. }, BootstrapCarrier::UserData) => {}
            (RenderedBootstrap::NoCloudIso { .. }, BootstrapCarrier::NocloudIso) => {}
            (RenderedBootstrap::VirtioFsShare { .. }, BootstrapCarrier::SharedFolder) => {}
            (RenderedBootstrap::FwCfgBlob { .. }, BootstrapCarrier::FwCfg) => {}
            (RenderedBootstrap::K8sSecretNoCloud { .. }, BootstrapCarrier::K8sSecretNocloud) => {}
            (other, declared) => panic!(
                "{}: rendered variant {other:?} disagrees with declared carrier {declared:?}",
                platform.id()
            ),
        }

        // Verify carrier-specific well-formedness.
        match &rendered {
            RenderedBootstrap::UserData { bytes, kind } => {
                match kind {
                    UserDataKind::Base64 => {
                        let decoded = base64_decode(std::str::from_utf8(bytes).expect("utf8"))
                            .expect("base64 decode");
                        let text = std::str::from_utf8(&decoded).expect("inner utf8");
                        assert!(
                            text.starts_with("#cloud-config\n"),
                            "{}: cloud-init marker missing",
                            platform.id()
                        );
                        // YAML must parse.
                        let _: serde_yaml::Value =
                            serde_yaml::from_str(text.trim_start_matches("#cloud-config\n"))
                                .expect("parse cloud-init yaml");
                    }
                    UserDataKind::Utf8 => {
                        let text = std::str::from_utf8(bytes).expect("utf8");
                        assert!(
                            text.starts_with("#cloud-config\n"),
                            "{}: cloud-init marker missing",
                            platform.id()
                        );
                        let _: serde_yaml::Value =
                            serde_yaml::from_str(text.trim_start_matches("#cloud-config\n"))
                                .expect("parse cloud-init yaml");
                    }
                }
            }
            RenderedBootstrap::NoCloudIso { iso_bytes } => {
                // ISO9660 marker.
                assert_eq!(iso_bytes[16 * 2048], 1, "{}: PVD marker", platform.id());
                assert_eq!(
                    &iso_bytes[16 * 2048 + 1..16 * 2048 + 6],
                    b"CD001",
                    "{}: PVD id",
                    platform.id()
                );
                let (m, u) = nocloud::parse_iso(iso_bytes).expect("parse iso");
                assert!(!m.is_empty(), "{}: meta-data empty", platform.id());
                assert!(!u.is_empty(), "{}: user-data empty", platform.id());
            }
            RenderedBootstrap::VirtioFsShare { root, tag } => {
                assert_eq!(tag, "ah-bootstrap", "{}: unexpected tag", platform.id());
                let path = root.join("bootstrap.json");
                assert!(path.exists(), "{}: bootstrap.json missing", platform.id());
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
                    assert_eq!(mode, 0o444, "{}: bootstrap.json wrong mode", platform.id());
                }
            }
            RenderedBootstrap::FwCfgBlob { name, bytes } => {
                assert_eq!(
                    name,
                    "opt/com.agent-harbor/bootstrap",
                    "{}: fw_cfg name",
                    platform.id()
                );
                // Direct JSON parse.
                let _: BootstrapPayload =
                    serde_json::from_slice(bytes).expect("parse fw_cfg bytes");
            }
            RenderedBootstrap::K8sSecretNoCloud {
                secret_name,
                namespace,
                base64_user_data,
            } => {
                assert!(
                    !secret_name.is_empty(),
                    "{}: empty secret name",
                    platform.id()
                );
                assert_eq!(namespace, "ah", "{}: namespace", platform.id());
                let decoded = base64_decode(base64_user_data).expect("base64");
                let text = std::str::from_utf8(&decoded).expect("utf8");
                assert!(
                    text.starts_with("#cloud-config\n"),
                    "{}: K8s NoCloud cloud-init marker missing",
                    platform.id()
                );
            }
            RenderedBootstrap::SecondStageDescriptor { .. } => unreachable!(),
        }

        // Round-trip: parse the carrier the way the in-guest bootstrap
        // script would, and assert the recovered payload is byte-equal.
        let recovered = parse_in_guest(&rendered);
        assert_eq!(
            recovered,
            payload,
            "{}: in-guest round-trip mismatch",
            platform.id()
        );
    }
}

#[test]
fn aws_renderer_refuses_payload_over_the_in_band_limit() {
    // Cloud-VM-Bootstrap-Wire.md §3 (AWS note, operator decision
    // 2026-11-16): AWS never uses second-stage pickup. A payload whose
    // rendered cloud-config exceeds 8 KiB is refused, even when the caller
    // supplies a pickup ticket, and the error names the size and the limit.
    let mut payload = sample_payload();
    // Pad past 8 KiB but stay well under EC2's own 16 KiB, so the test
    // proves the 8 KiB in-band limit rather than the platform ceiling.
    for i in 0..120 {
        payload.enrollment.feature_set_hint.push(format!(
            "padding.feature.{i:04}.this.is.an.identifier.designed.to.fill.bytes"
        ));
    }
    let rendered_len = ah_cloud_bootstrap::render_cloud_init_yaml(&payload).unwrap().len();
    assert!(
        rendered_len > AWS_MAX_IN_BAND_USER_DATA_BYTES as usize && rendered_len < 16 * 1024,
        "padded payload must sit between the 8 KiB in-band limit and EC2's 16 KiB \
         (got {rendered_len} bytes)"
    );

    let renderer = renderer_for(Platform::Aws);
    assert!(
        !renderer.caps().bootstrap_supports_second_stage,
        "AWS must not advertise second-stage pickup"
    );
    assert_eq!(
        renderer.caps().bootstrap_max_user_data_bytes,
        AWS_MAX_IN_BAND_USER_DATA_BYTES
    );
    let ticket = PickupTicket {
        pickup_url: format!(
            "https://ap.example.com/api/v1/executors/bootstrap-pickup/{}",
            payload.vm_id
        ),
        pickup_token: "eyJhbGciOi.pickup.token".to_string(),
        pickup_token_expires_at: "2026-06-10T13:05:00Z".to_string(),
        server_tls_pin_sha256: "0a1b2c3d".to_string(),
    };
    let with_ticket = RenderContext {
        stage_dir: None,
        pickup_ticket: Some(ticket),
        k8s_namespace: None,
        k8s_secret_name: None,
    };
    for (label, ctx) in [
        ("with a pickup ticket", with_ticket),
        ("without one", RenderContext::default()),
    ] {
        let err = renderer
            .render(&payload, &ctx)
            .expect_err("an oversize AWS payload must be refused");
        match &err {
            RenderError::InBandPayloadTooLarge {
                platform,
                rendered_bytes,
                limit_bytes,
            } => {
                assert_eq!(*platform, "aws", "{label}");
                assert_eq!(
                    *rendered_bytes, rendered_len,
                    "{label}: exact rendered size"
                );
                assert_eq!(*limit_bytes, AWS_MAX_IN_BAND_USER_DATA_BYTES, "{label}");
            }
            other => panic!("{label}: expected InBandPayloadTooLarge, got {other:?}"),
        }
        let msg = err.to_string();
        assert!(
            msg.contains(&rendered_len.to_string()) && msg.contains("8192"),
            "{label}: the error names the size and the limit: {msg}"
        );
    }
}

#[test]
fn aws_renderer_normal_case_returns_user_data() {
    // Confirm the small-payload path: normal sample fits comfortably,
    // so the renderer emits UserData and NOT a second-stage descriptor.
    let payload = sample_payload();
    let renderer = renderer_for(Platform::Aws);
    let rendered = renderer
        .render(&payload, &RenderContext::default())
        .expect("render small payload");
    assert!(matches!(rendered, RenderedBootstrap::UserData { .. }));
}

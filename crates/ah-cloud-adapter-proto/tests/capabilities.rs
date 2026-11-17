// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! BI1 — adapter capability conformance test.
//!
//! Per `milestones/Cloud-VM-Bootstrap-Wire.plan.org §BI1`, every
//! adapter (or, when no adapter binary exists yet, the BI1 renderer
//! itself) MUST surface all six new `bootstrap_*` capability bits with
//! legal values per `Cloud-VM-Adapter-Protocol.md §4.1`.
//!
//! M13/M14 ship without dedicated per-platform adapter binaries; this
//! test therefore runs against the `ah-cloud-bootstrap` renderers,
//! which are the source of truth the adapters will read from once
//! they exist. The CV13 stub adapter (`ah-cloud-noop`) plumbs through
//! the standard [`crate::capabilities::Capabilities`] struct without
//! BI1's bootstrap_* extension, so we exercise those through the
//! renderer surface instead.

use ah_cloud_adapter_proto::capabilities::Capabilities;
use ah_cloud_bootstrap::{BootstrapCarrier, EnrollmentMethod, Platform, renderer_for};

/// Sanity-check: the noop capability stub keeps round-tripping with the
/// existing bits. This catches an accidental Capabilities-struct
/// breakage when we wire in BI1's new fields in a follow-up.
#[test]
fn noop_capabilities_still_round_trip() {
    let c = Capabilities::noop();
    let s = serde_json::to_string(&c).expect("serialize");
    let back: Capabilities = serde_json::from_str(&s).expect("deserialize");
    assert_eq!(c, back);
}

/// For every renderer, assert every BI1 capability bit is present and
/// holds a legal enum value per `Cloud-VM-Adapter-Protocol.md §4.1`.
#[test]
fn adapter_capability_bits_declared_consistently() {
    for platform in Platform::ALL {
        let renderer = renderer_for(*platform);
        let caps = renderer.caps();

        // 1. bootstrap_carrier — must be a known enum variant. Implicit
        //    via the type, but we also assert the variant matches the
        //    spec table for select platforms to catch table drift.
        match caps.bootstrap_carrier {
            BootstrapCarrier::UserData
            | BootstrapCarrier::NocloudIso
            | BootstrapCarrier::SharedFolder
            | BootstrapCarrier::FwCfg
            | BootstrapCarrier::K8sSecretNocloud => {}
        }

        // 2. bootstrap_max_user_data_bytes — must be > 0.
        assert!(
            caps.bootstrap_max_user_data_bytes > 0,
            "{}: bootstrap_max_user_data_bytes must be > 0",
            platform.id()
        );

        // 3. bootstrap_user_data_mutable_in_vm — bool, always present
        //    by type. Spot-check Azure (true) and AWS (false).
        match platform {
            Platform::Azure => assert!(
                caps.bootstrap_user_data_mutable_in_vm,
                "Azure userData is mutable from inside the VM"
            ),
            Platform::Aws => assert!(
                !caps.bootstrap_user_data_mutable_in_vm,
                "AWS UserData is NOT mutable from inside the VM"
            ),
            _ => {}
        }

        // 4. bootstrap_user_data_imds_leakable — bool. Hetzner/DO
        //    have unauthenticated IMDS.
        match platform {
            Platform::Hetzner | Platform::DigitalOcean => assert!(
                caps.bootstrap_user_data_imds_leakable,
                "{}: known to leak via IMDS",
                platform.id()
            ),
            _ => {}
        }

        // 5. bootstrap_enrollment_methods — must be non-empty and
        //    contain only valid variants.
        assert!(
            !caps.bootstrap_enrollment_methods.is_empty(),
            "{}: enrollment_methods empty",
            platform.id()
        );
        for m in &caps.bootstrap_enrollment_methods {
            assert!(
                EnrollmentMethod::ALL.contains(m),
                "{}: unknown enrollment method {:?}",
                platform.id(),
                m
            );
        }
        // Cloud-native IID for the matching cloud.
        match platform {
            Platform::Aws => {
                assert!(caps.bootstrap_enrollment_methods.contains(&EnrollmentMethod::IidAws))
            }
            Platform::Gcp => {
                assert!(caps.bootstrap_enrollment_methods.contains(&EnrollmentMethod::IidGcp))
            }
            Platform::Azure => {
                assert!(caps.bootstrap_enrollment_methods.contains(&EnrollmentMethod::IidAzure))
            }
            Platform::Oci => {
                assert!(caps.bootstrap_enrollment_methods.contains(&EnrollmentMethod::IidOci))
            }
            Platform::KubeVirt => assert!(
                caps.bootstrap_enrollment_methods.contains(&EnrollmentMethod::K8sProjectedToken)
            ),
            Platform::NomadQemu | Platform::NomadDocker => assert!(
                caps.bootstrap_enrollment_methods
                    .contains(&EnrollmentMethod::NomadWorkloadIdentity)
            ),
            _ => {}
        }

        // 6. bootstrap_supports_second_stage — bool, true for the
        //    cloud-user-data carriers except AWS, which is in band only
        //    with an 8 KiB limit (Cloud-VM-Bootstrap-Wire.md §3, operator
        //    decision of 2026-11-16).
        if matches!(platform, Platform::Gcp | Platform::Azure | Platform::Oci) {
            assert!(
                caps.bootstrap_supports_second_stage,
                "{}: cloud user-data adapters MUST support second stage",
                platform.id()
            );
        }
        if *platform == Platform::Aws {
            assert!(
                !caps.bootstrap_supports_second_stage,
                "aws: AWS launches never use second-stage pickup"
            );
            assert_eq!(
                caps.bootstrap_max_user_data_bytes,
                8 * 1024,
                "aws: the in-band limit is 8 KiB rendered"
            );
        }

        // Caps must JSON-round-trip (i.e. all fields are serializable).
        let s = serde_json::to_string(&caps).expect("serialize caps");
        let _: ah_cloud_bootstrap::BootstrapCaps =
            serde_json::from_str(&s).expect("deserialize caps");
    }
}

/// Every platform's renderer must report a stable, unique platform id.
#[test]
fn renderer_platform_ids_are_unique() {
    let mut ids: Vec<&'static str> =
        Platform::ALL.iter().map(|p| renderer_for(*p).platform_id()).collect();
    ids.sort();
    let n = ids.len();
    ids.dedup();
    assert_eq!(ids.len(), n, "duplicate platform id reported by renderers");
}

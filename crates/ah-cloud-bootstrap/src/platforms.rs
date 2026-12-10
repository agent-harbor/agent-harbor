// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stable identifiers for every platform BI1 supports.
//!
//! Each entry corresponds to one row of
//! `specs/Cloud-VM-Bootstrap-Wire.md §3`. The identifiers are
//! used by [`crate::renderer_for`] and by the capability-conformance
//! tests.
//!
//! Many adapters share a single carrier type and a near-identical wire
//! format; rather than create 17 separate Rust modules with copy-pasted
//! code we keep one module per carrier family ([`crate::adapters`])
//! and parameterise it with the per-platform [`PlatformSpec`]. The
//! [`PLATFORMS`] table is the source of truth.

use crate::{BootstrapCarrier, EnrollmentMethod};

/// Stable identifier for every platform BI1 supports. Used as both a
/// `&'static str` discriminator (returned from [`crate::Renderer::platform_id`])
/// and a key into the [`PLATFORMS`] table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Platform {
    /// AWS EC2.
    Aws,
    /// Google Compute Engine.
    Gcp,
    /// Microsoft Azure VM (Resource Manager).
    Azure,
    /// Oracle Cloud Infrastructure Compute.
    Oci,
    /// Hetzner Cloud.
    Hetzner,
    /// OVH Public Cloud (OpenStack Nova).
    Ovh,
    /// DigitalOcean.
    DigitalOcean,
    /// Generic OpenStack.
    OpenStack,
    /// KubeVirt (Kubernetes-native).
    KubeVirt,
    /// Nomad with the qemu driver.
    NomadQemu,
    /// Nomad with the docker / raw_exec driver.
    NomadDocker,
    /// Tart on macOS (Apple Silicon).
    Tart,
    /// Lima on macOS / Linux.
    Lima,
    /// QEMU local — small payload (uses fw_cfg).
    QemuFwcfg,
    /// QEMU local — large payload (uses NoCloud ISO).
    QemuNocloud,
    /// Microsoft Hyper-V (Linux guest).
    HyperVLinux,
    /// Microsoft Hyper-V (Windows guest).
    HyperVWindows,
    /// UTM on macOS (proxies QEMU).
    Utm,
}

impl Platform {
    /// All 17 platforms in canonical order (matches `Cloud-VM-Bootstrap-Wire.md §3`).
    pub const ALL: &'static [Self] = &[
        Self::Aws,
        Self::Gcp,
        Self::Azure,
        Self::Oci,
        Self::Hetzner,
        Self::Ovh,
        Self::DigitalOcean,
        Self::OpenStack,
        Self::KubeVirt,
        Self::NomadQemu,
        Self::NomadDocker,
        Self::Tart,
        Self::Lima,
        Self::QemuFwcfg,
        Self::QemuNocloud,
        Self::HyperVLinux,
        Self::HyperVWindows,
        Self::Utm,
    ];

    /// Stable identifier string.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Aws => "aws",
            Self::Gcp => "gcp",
            Self::Azure => "azure",
            Self::Oci => "oci",
            Self::Hetzner => "hetzner",
            Self::Ovh => "ovh",
            Self::DigitalOcean => "digitalocean",
            Self::OpenStack => "openstack",
            Self::KubeVirt => "kubevirt",
            Self::NomadQemu => "nomad_qemu",
            Self::NomadDocker => "nomad_docker",
            Self::Tart => "tart",
            Self::Lima => "lima",
            Self::QemuFwcfg => "qemu_fwcfg",
            Self::QemuNocloud => "qemu_nocloud",
            Self::HyperVLinux => "hyperv_linux",
            Self::HyperVWindows => "hyperv_windows",
            Self::Utm => "utm",
        }
    }
}

/// Per-platform static specification. Drives the carrier-family
/// renderers in [`crate::adapters`].
#[derive(Debug, Clone)]
pub struct PlatformSpec {
    /// Which platform.
    pub platform: Platform,
    /// Native carrier kind.
    pub carrier: BootstrapCarrier,
    /// Ceiling on user-data bytes the carrier delivers in-band. Above it a
    /// platform with [`Self::supports_second_stage`] switches to the
    /// second-stage descriptor; a platform without it refuses the payload.
    /// For an in-band-only `UserData` platform the ceiling is checked on
    /// the exact rendered cloud-config document, before any base64
    /// transport encoding (see [`crate::RenderError::InBandPayloadTooLarge`]).
    pub max_user_data_bytes: u32,
    /// True iff the cloud's user-data is mutable from inside the VM.
    pub user_data_mutable_in_vm: bool,
    /// True iff IMDS leaks user-data to arbitrary processes.
    pub user_data_imds_leakable: bool,
    /// True iff [`Self::user_data_imds_leakable`] is `false` only because the
    /// platform's launch requires an IMDS session token: without that launch
    /// setting the same IMDS hands user-data to unauthenticated requests.
    /// AWS sets it: its IMDSv1 answers any plain `GET`, an SSRF-forged one
    /// included, so the AWS adapter (`ah-cloud-vm`) takes its launch default
    /// from this field and sends `MetadataOptions.HttpTokens=required`
    /// (IMDSv2) unless the operator opts out explicitly
    /// (`require-imdsv2 = false`). See `Cloud-VM-Bootstrap-Wire.md` §3 (AWS
    /// row: "IMDSv2 token required (set as instance metadata option)") and
    /// `Cloud-VM-Adapter-Protocol.md` §3.2.3 (an IMDSv1 AWS launch leaks).
    pub imds_token_required_at_launch: bool,
    /// True iff the in-band user-data must be base64-encoded.
    pub user_data_base64: bool,
    /// Enrollment methods this platform's images support.
    pub enrollment_methods: &'static [EnrollmentMethod],
    /// True iff the adapter can fall back to second-stage pickup.
    pub supports_second_stage: bool,
}

/// The in-band limit on AWS `UserData`: 8 KiB of rendered cloud-config,
/// measured before the base64 encoding EC2's API applies.
///
/// `Cloud-VM-Bootstrap-Wire.md §3` (AWS note; operator decision of
/// 2026-11-16): AWS launches do not use second-stage pickup, so the
/// payload always travels in `UserData` and one rendered larger than this
/// is refused before any EC2 request. AWS's own hard limit is 16 KiB of
/// the same measure; the payload measured on a real launch is ~1.4 KiB.
pub const AWS_MAX_IN_BAND_USER_DATA_BYTES: u32 = 8 * 1024;

/// The 17-row mapping table from `Cloud-VM-Bootstrap-Wire.md §3`.
///
/// Order matches [`Platform::ALL`].
pub const PLATFORMS: &[PlatformSpec] = &[
    // AWS EC2 — `UserData` (base64 on the wire). IMDSv2 is required at
    // launch, not by the image: the AWS adapter sends
    // `MetadataOptions.HttpTokens=required` on every launch unless the
    // operator opts out (`require-imdsv2 = false`), and only so does the
    // `UserData`, enrollment token included, not leak through IMDS (an
    // IMDSv1 AWS launch leaks, Adapter-Protocol §3.2.3). `UserData` is NOT
    // mutable from inside the VM. In band only, within 8 KiB rendered
    // (below EC2's 16 KiB): AWS does not use second-stage pickup
    // (Bootstrap-Wire §3, operator decision 2026-11-16), so no AWS render
    // can emit a pickup descriptor.
    PlatformSpec {
        platform: Platform::Aws,
        carrier: BootstrapCarrier::UserData,
        max_user_data_bytes: AWS_MAX_IN_BAND_USER_DATA_BYTES,
        user_data_mutable_in_vm: false,
        user_data_imds_leakable: false,
        imds_token_required_at_launch: true,
        user_data_base64: true,
        enrollment_methods: &[EnrollmentMethod::IidAws, EnrollmentMethod::JwtToken],
        supports_second_stage: false,
    },
    // GCP Compute Engine — `metadata.items[user-data]` (utf-8, 256 KiB).
    PlatformSpec {
        platform: Platform::Gcp,
        carrier: BootstrapCarrier::UserData,
        max_user_data_bytes: 256 * 1024,
        user_data_mutable_in_vm: false,
        user_data_imds_leakable: false,
        imds_token_required_at_launch: false,
        user_data_base64: false,
        enrollment_methods: &[EnrollmentMethod::IidGcp, EnrollmentMethod::JwtToken],
        supports_second_stage: true,
    },
    // Azure RM — `customData` (base64, 64 KiB). Boot-only; not mutable
    // from inside the VM. `userData` IS mutable but we prefer customData.
    PlatformSpec {
        platform: Platform::Azure,
        carrier: BootstrapCarrier::UserData,
        max_user_data_bytes: 64 * 1024,
        user_data_mutable_in_vm: true,
        user_data_imds_leakable: false,
        imds_token_required_at_launch: false,
        user_data_base64: true,
        enrollment_methods: &[EnrollmentMethod::IidAzure, EnrollmentMethod::JwtToken],
        supports_second_stage: true,
    },
    // Oracle OCI — `user_data` (base64, 32 KiB).
    PlatformSpec {
        platform: Platform::Oci,
        carrier: BootstrapCarrier::UserData,
        max_user_data_bytes: 32 * 1024,
        user_data_mutable_in_vm: false,
        user_data_imds_leakable: false,
        imds_token_required_at_launch: false,
        user_data_base64: true,
        enrollment_methods: &[EnrollmentMethod::IidOci, EnrollmentMethod::JwtToken],
        supports_second_stage: true,
    },
    // Hetzner Cloud — `user_data` (utf-8, 32 KiB). No IMDS auth → image
    // MUST firewall IMDS.
    PlatformSpec {
        platform: Platform::Hetzner,
        carrier: BootstrapCarrier::UserData,
        max_user_data_bytes: 32 * 1024,
        user_data_mutable_in_vm: false,
        user_data_imds_leakable: true,
        imds_token_required_at_launch: false,
        user_data_base64: false,
        enrollment_methods: &[EnrollmentMethod::JwtToken],
        supports_second_stage: true,
    },
    // OVH Public Cloud — OpenStack Nova `user_data` (base64, 64 KiB).
    PlatformSpec {
        platform: Platform::Ovh,
        carrier: BootstrapCarrier::UserData,
        max_user_data_bytes: 64 * 1024,
        user_data_mutable_in_vm: false,
        user_data_imds_leakable: false,
        imds_token_required_at_launch: false,
        user_data_base64: true,
        enrollment_methods: &[EnrollmentMethod::JwtToken],
        supports_second_stage: true,
    },
    // DigitalOcean — `user_data` (utf-8, 64 KiB). IMDS unauthenticated.
    PlatformSpec {
        platform: Platform::DigitalOcean,
        carrier: BootstrapCarrier::UserData,
        max_user_data_bytes: 64 * 1024,
        user_data_mutable_in_vm: false,
        user_data_imds_leakable: true,
        imds_token_required_at_launch: false,
        user_data_base64: false,
        enrollment_methods: &[EnrollmentMethod::JwtToken],
        supports_second_stage: true,
    },
    // OpenStack — Nova `user_data` (base64, 64 KiB). Prefer
    // config_drive for SSRF isolation; not modeled at this layer.
    PlatformSpec {
        platform: Platform::OpenStack,
        carrier: BootstrapCarrier::UserData,
        max_user_data_bytes: 64 * 1024,
        user_data_mutable_in_vm: false,
        user_data_imds_leakable: false,
        imds_token_required_at_launch: false,
        user_data_base64: true,
        enrollment_methods: &[EnrollmentMethod::JwtToken],
        supports_second_stage: true,
    },
    // KubeVirt — Kubernetes Secret wrapping NoCloud user-data. Bound
    // by the Secret object size limit (~1 MiB).
    PlatformSpec {
        platform: Platform::KubeVirt,
        carrier: BootstrapCarrier::K8sSecretNocloud,
        max_user_data_bytes: 1024 * 1024,
        user_data_mutable_in_vm: false,
        user_data_imds_leakable: false,
        imds_token_required_at_launch: false,
        user_data_base64: true, // K8s Secret data is base64
        enrollment_methods: &[
            EnrollmentMethod::K8sProjectedToken,
            EnrollmentMethod::JwtToken,
        ],
        supports_second_stage: false,
    },
    // Nomad (qemu driver) — NoCloud seed.iso. No size ceiling.
    PlatformSpec {
        platform: Platform::NomadQemu,
        carrier: BootstrapCarrier::NocloudIso,
        max_user_data_bytes: u32::MAX,
        user_data_mutable_in_vm: false,
        user_data_imds_leakable: false,
        imds_token_required_at_launch: false,
        user_data_base64: false,
        enrollment_methods: &[
            EnrollmentMethod::NomadWorkloadIdentity,
            EnrollmentMethod::JwtToken,
        ],
        supports_second_stage: false,
    },
    // Nomad (docker/raw_exec) — mount path on host filesystem.
    PlatformSpec {
        platform: Platform::NomadDocker,
        carrier: BootstrapCarrier::SharedFolder,
        max_user_data_bytes: u32::MAX,
        user_data_mutable_in_vm: false,
        user_data_imds_leakable: false,
        imds_token_required_at_launch: false,
        user_data_base64: false,
        enrollment_methods: &[
            EnrollmentMethod::NomadWorkloadIdentity,
            EnrollmentMethod::JwtToken,
        ],
        supports_second_stage: false,
    },
    // Tart — virtio-fs share, host-only.
    PlatformSpec {
        platform: Platform::Tart,
        carrier: BootstrapCarrier::SharedFolder,
        max_user_data_bytes: u32::MAX,
        user_data_mutable_in_vm: false,
        user_data_imds_leakable: false,
        imds_token_required_at_launch: false,
        user_data_base64: false,
        enrollment_methods: &[EnrollmentMethod::JwtToken],
        supports_second_stage: false,
    },
    // Lima — cloud-init NoCloud user-data via `cloudInit.write_files`.
    PlatformSpec {
        platform: Platform::Lima,
        carrier: BootstrapCarrier::UserData,
        max_user_data_bytes: u32::MAX,
        user_data_mutable_in_vm: false,
        user_data_imds_leakable: false,
        imds_token_required_at_launch: false,
        user_data_base64: false,
        enrollment_methods: &[EnrollmentMethod::JwtToken],
        supports_second_stage: false,
    },
    // QEMU fw_cfg — small payloads (≤ 64 KiB).
    PlatformSpec {
        platform: Platform::QemuFwcfg,
        carrier: BootstrapCarrier::FwCfg,
        max_user_data_bytes: 64 * 1024,
        user_data_mutable_in_vm: false,
        user_data_imds_leakable: false,
        imds_token_required_at_launch: false,
        user_data_base64: false,
        enrollment_methods: &[EnrollmentMethod::JwtToken],
        supports_second_stage: false,
    },
    // QEMU NoCloud ISO — unbounded.
    PlatformSpec {
        platform: Platform::QemuNocloud,
        carrier: BootstrapCarrier::NocloudIso,
        max_user_data_bytes: u32::MAX,
        user_data_mutable_in_vm: false,
        user_data_imds_leakable: false,
        imds_token_required_at_launch: false,
        user_data_base64: false,
        enrollment_methods: &[EnrollmentMethod::JwtToken],
        supports_second_stage: false,
    },
    // Hyper-V (Linux guest) — NoCloud DVD.
    PlatformSpec {
        platform: Platform::HyperVLinux,
        carrier: BootstrapCarrier::NocloudIso,
        max_user_data_bytes: u32::MAX,
        user_data_mutable_in_vm: false,
        user_data_imds_leakable: false,
        imds_token_required_at_launch: false,
        user_data_base64: false,
        enrollment_methods: &[EnrollmentMethod::JwtToken],
        supports_second_stage: false,
    },
    // Hyper-V (Windows guest) — NoCloud DVD + unattend.xml.
    PlatformSpec {
        platform: Platform::HyperVWindows,
        carrier: BootstrapCarrier::NocloudIso,
        max_user_data_bytes: u32::MAX,
        user_data_mutable_in_vm: false,
        user_data_imds_leakable: false,
        imds_token_required_at_launch: false,
        user_data_base64: false,
        enrollment_methods: &[EnrollmentMethod::JwtToken],
        supports_second_stage: false,
    },
    // UTM — proxies to QEMU/Hypervisor.framework; pick fw_cfg.
    PlatformSpec {
        platform: Platform::Utm,
        carrier: BootstrapCarrier::FwCfg,
        max_user_data_bytes: 64 * 1024,
        user_data_mutable_in_vm: false,
        user_data_imds_leakable: false,
        imds_token_required_at_launch: false,
        user_data_base64: false,
        enrollment_methods: &[EnrollmentMethod::JwtToken],
        supports_second_stage: false,
    },
];

/// Look up the spec for `platform`. Panics only if the table is out of
/// sync with the enum, which the `platforms_table_is_in_canonical_order`
/// test catches at compile time.
pub fn spec_for(platform: Platform) -> &'static PlatformSpec {
    PLATFORMS
        .iter()
        .find(|p| p.platform == platform)
        .expect("PLATFORMS table out of sync with Platform enum")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platforms_table_is_in_canonical_order() {
        for (p, spec) in Platform::ALL.iter().zip(PLATFORMS.iter()) {
            assert_eq!(*p, spec.platform, "PLATFORMS row out of order");
        }
        assert_eq!(Platform::ALL.len(), PLATFORMS.len(), "missing platform row");
        // 18 rows: the §3 table has two QEMU rows (small/fw_cfg + large/NoCloud).
        // The plan-org's "17-platform" count collapses them into one slot;
        // we keep them as distinct platforms so the carrier choice is explicit.
        assert_eq!(
            PLATFORMS.len(),
            18,
            "expected 18 platform rows (17 platforms with QEMU split into fw_cfg + NoCloud)"
        );
    }

    /// The AWS row's `user_data_imds_leakable: false` holds only because
    /// IMDSv2 is required at launch (`Cloud-VM-Bootstrap-Wire.md` §3, AWS
    /// row: "IMDSv2 token required (set as instance metadata option)"): an
    /// IMDSv1 AWS instance hands its `UserData`, and the enrollment token in
    /// it, to any unauthenticated request (`Cloud-VM-Adapter-Protocol.md`
    /// §3.2.3, "IMDSv1 AWS"). The AWS adapter (`ah-cloud-vm`) takes its launch
    /// default from this row, so the row says so. Across the table: a row
    /// that needs the token at launch is a user-data row that claims not to
    /// leak. Control: the rows that leak (Hetzner and DigitalOcean, whose
    /// IMDS has no authentication at all) have no such launch setting.
    ///
    /// Falsifying mutation (run once, 2026-12-10): clearing the AWS row's
    /// `imds_token_required_at_launch` turns this test red (and the AWS
    /// adapter's default-launch tests with it).
    #[test]
    fn aws_user_data_is_not_imds_leakable_only_because_launches_require_imdsv2() {
        let aws = spec_for(Platform::Aws);
        assert!(
            aws.imds_token_required_at_launch,
            "AWS launches must require IMDSv2 (MetadataOptions.HttpTokens=required)"
        );
        assert!(
            !aws.user_data_imds_leakable,
            "AWS user data is not IMDS-leakable while launches require IMDSv2"
        );
        for spec in PLATFORMS {
            if spec.imds_token_required_at_launch {
                assert_eq!(
                    spec.carrier,
                    BootstrapCarrier::UserData,
                    "{}: only an IMDS user-data row needs an IMDS token at launch",
                    spec.platform.id()
                );
                assert!(
                    !spec.user_data_imds_leakable,
                    "{}: a row whose launch requires the IMDS token claims not to leak",
                    spec.platform.id()
                );
            }
        }
        for platform in [Platform::Hetzner, Platform::DigitalOcean] {
            let spec = spec_for(platform);
            assert!(
                spec.user_data_imds_leakable && !spec.imds_token_required_at_launch,
                "{}: unauthenticated IMDS, no launch-time token setting",
                platform.id()
            );
        }
    }

    #[test]
    fn every_platform_has_a_unique_id() {
        let mut ids: Vec<&str> = Platform::ALL.iter().map(|p| p.id()).collect();
        ids.sort();
        let n = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), n, "duplicate platform id");
    }
}

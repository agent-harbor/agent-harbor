// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Adapter-level [`BootstrapCarrier`] enum.
//!
//! Wraps the BI1 [`ah_cloud_bootstrap::RenderedBootstrap`] variants so
//! each cloud adapter can pick the right one based on
//! [`ah_cloud_bootstrap::Platform`] and ship the bytes via its native
//! cloud-SDK first-boot channel.
//!
//! The BI1 layer is responsible for producing the carrier; this layer
//! decides **which** carrier to ask for and **how** to attach the
//! resulting bytes to the cloud's `RunInstances`-equivalent request.

use ah_cloud_bootstrap::{
    BootstrapPayload, Platform, RenderContext, RenderError, RenderedBootstrap, UserDataKind,
    base64_encode, renderer_for, spec_for,
};

/// The shape of the bootstrap data after the BI1 renderer has
/// produced it.
///
/// Cloud adapters consume this enum: each variant matches one of the
/// platform's natural first-boot carriers. The adapter wraps the bytes
/// in the cloud SDK's `RunInstances` `UserData` / `metadata.items` /
/// `customData` / `metadata.user_data` slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootstrapCarrier {
    /// Inline `user_data` (AWS, GCP, Azure, OCI, Hetzner, OVH, DO,
    /// OpenStack). The bytes are either utf-8 (cloud-init YAML) or
    /// base64-encoded per the cloud's convention.
    UserData {
        /// The raw bytes to put in the cloud's `user_data` slot.
        bytes: Vec<u8>,
        /// Encoding the cloud SDK expects.
        kind: UserDataKind,
    },
    /// NoCloud seed.iso for hypervisors that can attach a CD-ROM. The
    /// adapter persists the ISO to a tempfile and passes its path
    /// alongside the boot command.
    NoCloudIso {
        /// ISO9660 image bytes.
        iso_bytes: Vec<u8>,
    },
    /// Read-only virtio-fs share (Tart, Nomad docker). The directory at
    /// `root` contains a single read-only `bootstrap.json` file.
    VirtioFsShare {
        /// Share tag (typically `ah-bootstrap`).
        tag: String,
        /// Host-side directory.
        root: std::path::PathBuf,
    },
    /// QEMU `fw_cfg` blob (QEMU small, UTM small).
    FwCfgBlob {
        /// fw_cfg name path.
        name: String,
        /// Raw bytes.
        bytes: Vec<u8>,
    },
    /// Kubernetes Secret wrapping NoCloud user-data (KubeVirt).
    K8sSecretNoCloud {
        /// Secret name.
        secret_name: String,
        /// Namespace.
        namespace: String,
        /// `userData` field, base64-encoded as Kubernetes expects.
        base64_user_data: String,
    },
    /// Second-stage pickup descriptor — emitted by BI1 when the
    /// payload would overflow the platform's user-data ceiling. The
    /// adapter wraps these bytes in whatever first-boot channel the
    /// platform supports.
    SecondStageDescriptor {
        /// Where the in-guest fetcher posts the pickup token.
        pickup_url: String,
        /// JSON bytes of the descriptor.
        json_bytes: Vec<u8>,
    },
}

impl BootstrapCarrier {
    /// Map a BI1 [`RenderedBootstrap`] into the adapter-level carrier.
    pub fn from_rendered(rendered: RenderedBootstrap) -> Self {
        match rendered {
            RenderedBootstrap::UserData { bytes, kind } => Self::UserData { bytes, kind },
            RenderedBootstrap::NoCloudIso { iso_bytes } => Self::NoCloudIso { iso_bytes },
            RenderedBootstrap::VirtioFsShare { tag, root } => Self::VirtioFsShare { tag, root },
            RenderedBootstrap::FwCfgBlob { name, bytes } => Self::FwCfgBlob { name, bytes },
            RenderedBootstrap::K8sSecretNoCloud {
                secret_name,
                namespace,
                base64_user_data,
            } => Self::K8sSecretNoCloud {
                secret_name,
                namespace,
                base64_user_data,
            },
            RenderedBootstrap::SecondStageDescriptor {
                pickup_url,
                json_bytes,
                ..
            } => Self::SecondStageDescriptor {
                pickup_url,
                json_bytes,
            },
        }
    }

    /// Convenience: when the carrier is `UserData`, return the bytes
    /// already encoded the way the cloud SDK expects (utf-8 string for
    /// utf-8 carriers, base64 string for base64 carriers). For all
    /// other variants returns `None`.
    pub fn user_data_string(&self) -> Option<String> {
        match self {
            Self::UserData { bytes, kind } => match kind {
                UserDataKind::Utf8 => String::from_utf8(bytes.clone()).ok(),
                UserDataKind::Base64 => Some(String::from_utf8_lossy(bytes).to_string()),
            },
            _ => None,
        }
    }

    /// Convenience: when the carrier is `UserData`, return the bytes
    /// base64-encoded regardless of the carrier's natural encoding —
    /// useful for clouds (Azure `customData`, OCI `user_data`) whose
    /// SDK ALWAYS expects base64.
    pub fn user_data_base64(&self) -> Option<String> {
        match self {
            Self::UserData { bytes, kind } => match kind {
                UserDataKind::Utf8 => Some(base64_encode(bytes)),
                UserDataKind::Base64 => Some(String::from_utf8_lossy(bytes).to_string()),
            },
            _ => None,
        }
    }
}

/// Combined return value for [`choose_carrier`]: the carrier itself
/// plus a flag indicating whether the cloud SDK expects the bytes
/// pre-encoded as base64 (e.g. AWS' `UserData` is base64 over the wire
/// even though cloud-init parses it as text).
pub struct CarrierPayload {
    /// The carrier the adapter should attach to the boot request.
    pub carrier: BootstrapCarrier,
    /// True iff the cloud's SDK wraps the bytes in base64.
    pub base64: bool,
}

/// Render `payload` into the natural carrier for `platform`, using
/// `ctx` for staging directories / pickup tickets / KubeVirt secret
/// metadata.
///
/// This is the primary entry point every cloud adapter calls before
/// dispatching to its native `RunInstances`-equivalent.
pub fn choose_carrier(
    platform: Platform,
    payload: &BootstrapPayload,
    ctx: &RenderContext,
) -> Result<CarrierPayload, RenderError> {
    let renderer = renderer_for(platform);
    let rendered = renderer.render(payload, ctx)?;
    let spec = spec_for(platform);
    Ok(CarrierPayload {
        carrier: BootstrapCarrier::from_rendered(rendered),
        base64: spec.user_data_base64,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use ah_cloud_bootstrap::{
        BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod, Platform,
        RenderContext,
    };

    fn sample_payload() -> BootstrapPayload {
        BootstrapPayload::new(
            "ah-vm-test",
            "acme",
            "prod",
            CreatorCredential {
                ssh_authorized_key: "ssh-ed25519 AAAAtest".to_string(),
                ssh_from_cidrs: vec![],
                ssh_user: "admin".to_string(),
                purpose: "test".to_string(),
            },
            EnrollmentDetails {
                server_url: "https://ap.example.com".to_string(),
                fleet_url: None,
                server_spiffe_id: "spiffe://example.org/ah/serve".to_string(),
                server_tls_pin_sha256: "deadbeef".to_string(),
                method: EnrollmentMethod::JwtToken,
                token: Some("token".to_string()),
                token_jti: None,
                token_expires_at: None,
                iid_attestor: None,
                feature_set_hint: vec![],
            },
        )
    }

    #[test]
    fn aws_carrier_is_userdata_base64() {
        let p = sample_payload();
        let ctx = RenderContext::default();
        let cp = choose_carrier(Platform::Aws, &p, &ctx).expect("render");
        assert!(cp.base64);
        match cp.carrier {
            BootstrapCarrier::UserData { kind, .. } => {
                assert_eq!(kind, UserDataKind::Base64);
            }
            other => panic!("expected UserData carrier, got {:?}", other),
        }
    }

    #[test]
    fn gcp_carrier_is_userdata_utf8() {
        let p = sample_payload();
        let ctx = RenderContext::default();
        let cp = choose_carrier(Platform::Gcp, &p, &ctx).expect("render");
        assert!(!cp.base64);
        match cp.carrier {
            BootstrapCarrier::UserData { kind, .. } => {
                assert_eq!(kind, UserDataKind::Utf8);
            }
            other => panic!("expected UserData carrier, got {:?}", other),
        }
    }

    #[test]
    fn hetzner_and_do_are_utf8_userdata() {
        let p = sample_payload();
        let ctx = RenderContext::default();
        for plat in &[Platform::Hetzner, Platform::DigitalOcean] {
            let cp = choose_carrier(*plat, &p, &ctx).expect("render");
            assert!(!cp.base64, "{:?} should NOT be base64", plat);
            match cp.carrier {
                BootstrapCarrier::UserData { kind, .. } => {
                    assert_eq!(kind, UserDataKind::Utf8);
                }
                other => panic!("expected UserData carrier, got {:?}", other),
            }
        }
    }

    #[test]
    fn azure_oci_ovh_openstack_are_base64_userdata() {
        let p = sample_payload();
        let ctx = RenderContext::default();
        for plat in &[
            Platform::Azure,
            Platform::Oci,
            Platform::Ovh,
            Platform::OpenStack,
        ] {
            let cp = choose_carrier(*plat, &p, &ctx).expect("render");
            assert!(cp.base64, "{:?} should be base64", plat);
        }
    }

    #[test]
    fn user_data_string_returns_some_for_userdata() {
        let p = sample_payload();
        let cp = choose_carrier(Platform::Hetzner, &p, &RenderContext::default()).unwrap();
        assert!(cp.carrier.user_data_string().is_some());
    }

    #[test]
    fn user_data_base64_normalizes_to_b64() {
        let p = sample_payload();
        let cp = choose_carrier(Platform::Hetzner, &p, &RenderContext::default()).unwrap();
        let b64 = cp.carrier.user_data_base64().unwrap();
        // base64 alphabet only.
        assert!(
            b64.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '=')
        );
    }
}

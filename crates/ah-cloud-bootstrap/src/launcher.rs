// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! First-boot UserData and image mapping of the one-click OSS-hub launchers
//! (`specs/One-Click-Cloud-Launchers.md` § Provider-Specific 1-Click Launchers
//! and § First-boot UserData).
//!
//! The launcher templates under `packaging/cloud-launchers/` (CloudFormation,
//! Deployment Manager, Terraform) each embed a cloud-config document. This
//! module is the reference those embedded documents are checked against: it
//! renders the same document from typed [`LauncherParams`], enforces the
//! platform's UserData ceiling and rejects values that could inject lines into
//! the environment files the document writes.
//!
//! # The parameter mapping is provisional and isolated
//!
//! The way a launcher's stack parameters reach the hub's NixOS options is
//! [`LauncherParams::nixos_tls_options`], and nothing else in this crate
//! knows an option name. Four of M2's spec amendments (nginx, ACME HTTP-01
//! only, a required ACME email, the internal-CA specifics) are awaiting an
//! operator decision; if they change, this one function and
//! [`LauncherParams::validate`] are what change.

use std::collections::BTreeMap;

use serde_yaml::{Mapping, Value};
use thiserror::Error;

use crate::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
    GUEST_BOOTSTRAP_JSON_PATH, Platform, RenderError, RenderedBootstrap, UserDataKind,
    base64_encode, spec_for,
};

/// Path of the environment file the hub's certificate unit reads
/// (`services.agent-harbor.fleet-hub.tls.internalCa.environmentFile`).
pub const HUB_TLS_ENV_PATH: &str = "/etc/ah/hub-tls.env";

/// Path of the environment file carrying the launcher's TLS parameters
/// (`AH_PUBLIC_DOMAIN`, `AH_ACME_EMAIL`, `AH_TLS_MODE`, the custom
/// certificate paths) for the image's first-boot unit.
pub const HUB_LAUNCHER_ENV_PATH: &str = "/etc/ah/hub-launcher.env";

/// File-system label of the `/var/lib/ah` data volume
/// (`dataVolume.device = "/dev/disk/by-label/ah-data"`).
pub const DATA_VOLUME_LABEL: &str = "ah-data";

/// Mountpoint of the data volume.
pub const DATA_VOLUME_MOUNT: &str = "/var/lib/ah";

/// Loopback server URL of a self-hosted hub's own first-boot payload.
const SELF_SERVER_URL: &str = "https://127.0.0.1";
/// Loopback fleet URL of a self-hosted hub's own first-boot payload.
const SELF_FLEET_URL: &str = "https://127.0.0.1:9443";
/// SPIFFE id a self-hosted hub presents.
pub const SELF_SPIFFE_ID: &str = "spiffe://agent-harbor.local/ah/serve";

/// CPU architecture of a launcher image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuArch {
    /// 64-bit x86.
    X86_64,
    /// 64-bit Arm.
    Arm64,
}

/// One row of the launcher image mapping: which image and machine type a
/// platform and architecture launch by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LauncherImage {
    /// The cloud.
    pub platform: Platform,
    /// The architecture of the image.
    pub arch: CpuArch,
    /// Default machine type for this image.
    pub default_machine_type: &'static str,
    /// What the template resolves to an image: an SSM parameter path (AWS), a
    /// GCE image-family name (GCP), a community-gallery image-definition path
    /// (Azure) or an OCI custom-image display name.
    pub image_ref: &'static str,
}

/// GCE image project that publishes the appliance image families
/// (provisional: the publishing project is not yet decided).
pub const GCP_IMAGE_PROJECT: &str = "agent-harbor-images";

/// The launcher image mapping. AWS resolves the AMI through a public SSM
/// parameter the image-publishing pipeline maintains (a CloudFormation
/// template cannot carry a per-region AMI table that stays current); GCP
/// resolves a public image family.
pub const LAUNCHER_IMAGES: &[LauncherImage] = &[
    LauncherImage {
        platform: Platform::Aws,
        arch: CpuArch::X86_64,
        default_machine_type: "t3.medium",
        image_ref: "/agent-harbor/oss-hub/ami/x86_64/latest",
    },
    LauncherImage {
        platform: Platform::Aws,
        arch: CpuArch::Arm64,
        default_machine_type: "t4g.medium",
        image_ref: "/agent-harbor/oss-hub/ami/arm64/latest",
    },
    LauncherImage {
        platform: Platform::Gcp,
        arch: CpuArch::X86_64,
        default_machine_type: "e2-standard-2",
        image_ref: "agent-harbor-oss-hub",
    },
    LauncherImage {
        platform: Platform::Gcp,
        arch: CpuArch::Arm64,
        default_machine_type: "t2a-standard-2",
        image_ref: "agent-harbor-oss-hub-arm64",
    },
    // Azure: Gen2 / Trusted Launch capable sizes; the Community Gallery image
    // definition holds one architecture, so there are two definitions
    // (amended M4). The gallery's public name is provisional.
    LauncherImage {
        platform: Platform::Azure,
        arch: CpuArch::X86_64,
        default_machine_type: "Standard_B2s_v2",
        image_ref: "/CommunityGalleries/agent-harbor-images/Images/AgentHarborOssHub/Versions/latest",
    },
    LauncherImage {
        platform: Platform::Azure,
        arch: CpuArch::Arm64,
        default_machine_type: "Standard_D2ps_v5",
        image_ref: "/CommunityGalleries/agent-harbor-images/Images/AgentHarborOssHub-arm64/Versions/latest",
    },
    // OCI: the shape decides the architecture; the custom image is looked up
    // by display name in the stack's compartment (an OCID is per region).
    LauncherImage {
        platform: Platform::Oci,
        arch: CpuArch::X86_64,
        default_machine_type: "VM.Standard.E4.Flex",
        image_ref: "agent-harbor-oss-hub-x86_64",
    },
    LauncherImage {
        platform: Platform::Oci,
        arch: CpuArch::Arm64,
        default_machine_type: "VM.Standard.A1.Flex",
        image_ref: "agent-harbor-oss-hub-arm64",
    },
];

/// The image a launcher for `platform` and `arch` boots, if one is mapped.
pub fn launcher_image(platform: Platform, arch: CpuArch) -> Option<&'static LauncherImage> {
    LAUNCHER_IMAGES.iter().find(|i| i.platform == platform && i.arch == arch)
}

/// The block device the data volume appears as, by platform. AWS exposes the
/// `/dev/sdf` attachment as a symlink (an NVMe device on Nitro instances);
/// GCP exposes a stable `google-<device_name>` link; Azure's udev rules link a
/// data disk by its LUN (`lun = 0`); an OCI paravirtualized attachment made
/// with `device = "/dev/oracleoci/oraclevdb"` appears under that name.
pub fn default_data_volume_device(platform: Platform) -> Option<&'static str> {
    match platform {
        Platform::Aws => Some("/dev/sdf"),
        Platform::Gcp => Some("/dev/disk/by-id/google-ah-data"),
        Platform::Azure => Some("/dev/disk/azure/scsi1/lun0"),
        Platform::Oci => Some("/dev/oracleoci/oraclevdb"),
        _ => None,
    }
}

/// TLS mode a launcher asks for. `Auto` leaves `tls.mode` unset, so the
/// module selects it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsModeParam {
    /// The module picks: custom, else acme, else internal-ca.
    Auto,
    /// Force ACME.
    Acme,
    /// Force the internal CA.
    InternalCa,
    /// Force the operator's certificate.
    Custom,
}

impl TlsModeParam {
    /// The spelling stack parameters and `AH_TLS_MODE` use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Acme => "acme",
            Self::InternalCa => "internal-ca",
            Self::Custom => "custom",
        }
    }
}

/// A launcher's stack parameters, as far as first boot is concerned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LauncherParams {
    /// Requested TLS mode.
    pub tls_mode: TlsModeParam,
    /// `AH_PUBLIC_DOMAIN`.
    pub public_domain: Option<String>,
    /// `AH_ACME_EMAIL`.
    pub acme_email: Option<String>,
    /// Addresses and names the internal-CA certificate must cover beyond the
    /// discovered ones, the instance's public IP first (`AH_TLS_SANS`).
    pub tls_sans: Vec<String>,
    /// Operator certificate chain path (custom mode).
    pub custom_certificate_file: Option<String>,
    /// Operator private-key path (custom mode).
    pub custom_key_file: Option<String>,
    /// Operator SSH public key for break-glass access.
    pub ssh_public_key: String,
    /// CIDRs SSH is limited to in `authorized_keys`.
    pub ssh_from_cidrs: Vec<String>,
    /// Instance identifier.
    pub vm_id: String,
}

/// Why launcher parameters were refused.
#[derive(Debug, Error)]
pub enum LauncherError {
    /// A value contains characters that could inject lines or variables into
    /// an environment file, or is empty where a value is required.
    #[error("launcher parameter {field}: {reason}")]
    BadValue {
        /// Parameter name.
        field: &'static str,
        /// What is wrong.
        reason: String,
    },
    /// The parameters do not describe a coherent TLS mode.
    #[error("launcher TLS parameters: {0}")]
    IncoherentTls(String),
    /// The platform has no launcher.
    #[error("no launcher for platform {0}")]
    NoLauncher(&'static str),
    /// Rendering the document failed, or it exceeds the platform's ceiling.
    #[error(transparent)]
    Render(#[from] RenderError),
}

/// One NixOS option assignment of the hub module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NixosOption {
    /// Option path below `services.agent-harbor.fleet-hub`.
    pub name: String,
    /// Value as a Nix expression.
    pub value: String,
}

fn nix_str(v: &str) -> String {
    // Validated values contain no quote, backslash or `$`, so no escaping.
    format!("\"{v}\"")
}

fn check_chars(field: &'static str, v: &str, extra: &str) -> Result<(), LauncherError> {
    if v.is_empty() {
        return Err(LauncherError::BadValue {
            field,
            reason: "empty".into(),
        });
    }
    if let Some(c) = v.chars().find(|c| !(c.is_ascii_alphanumeric() || extra.contains(*c))) {
        return Err(LauncherError::BadValue {
            field,
            reason: format!("character {c:?} is not allowed"),
        });
    }
    Ok(())
}

impl LauncherParams {
    /// Parameters for a launch with nothing configured (internal CA).
    pub fn new(vm_id: impl Into<String>, ssh_public_key: impl Into<String>) -> Self {
        Self {
            tls_mode: TlsModeParam::Auto,
            public_domain: None,
            acme_email: None,
            tls_sans: Vec::new(),
            custom_certificate_file: None,
            custom_key_file: None,
            ssh_public_key: ssh_public_key.into(),
            ssh_from_cidrs: Vec::new(),
            vm_id: vm_id.into(),
        }
    }

    /// The mode the hub module will run in: the same selection as the module
    /// (custom files, else a public domain, else the internal CA) unless one
    /// is forced.
    pub fn effective_mode(&self) -> TlsModeParam {
        match self.tls_mode {
            TlsModeParam::Auto => {
                if self.custom_certificate_file.is_some() {
                    TlsModeParam::Custom
                } else if self.public_domain.is_some() {
                    TlsModeParam::Acme
                } else {
                    TlsModeParam::InternalCa
                }
            }
            forced => forced,
        }
    }

    /// Refuse parameters that cannot be written safely or that the module
    /// would refuse at evaluation time (its assertions), so a bad stack fails
    /// before an instance exists.
    pub fn validate(&self) -> Result<(), LauncherError> {
        check_chars("vm_id", &self.vm_id, "-_.")?;
        if self.ssh_public_key.is_empty()
            || self.ssh_public_key.chars().any(|c| c.is_control())
            || !self.ssh_public_key.starts_with("ssh-")
                && !self.ssh_public_key.starts_with("ecdsa-")
                && !self.ssh_public_key.starts_with("sk-")
        {
            return Err(LauncherError::BadValue {
                field: "ssh_public_key",
                reason: "not a single-line OpenSSH public key".into(),
            });
        }
        if let Some(d) = &self.public_domain {
            check_chars("public_domain", d, ".-")?;
        }
        if let Some(e) = &self.acme_email {
            check_chars("acme_email", e, "@.+_-")?;
            if e.matches('@').count() != 1 {
                return Err(LauncherError::BadValue {
                    field: "acme_email",
                    reason: "not an email address".into(),
                });
            }
        }
        for s in &self.tls_sans {
            check_chars("tls_sans", s, ".:-_")?;
        }
        for c in &self.ssh_from_cidrs {
            check_chars("ssh_from_cidrs", c, ".:/")?;
        }
        for (field, p) in [
            ("custom_certificate_file", &self.custom_certificate_file),
            ("custom_key_file", &self.custom_key_file),
        ] {
            if let Some(p) = p {
                check_chars(field, p, "/.-_")?;
                if !p.starts_with('/') {
                    return Err(LauncherError::BadValue {
                        field,
                        reason: "must be an absolute path".into(),
                    });
                }
            }
        }
        if self.custom_certificate_file.is_some() != self.custom_key_file.is_some() {
            return Err(LauncherError::IncoherentTls(
                "custom certificate and key files are given together or not at all".into(),
            ));
        }
        match self.effective_mode() {
            TlsModeParam::Acme => {
                if self.public_domain.is_none() || self.acme_email.is_none() {
                    return Err(LauncherError::IncoherentTls(
                        "acme mode needs both a public domain and an ACME contact email".into(),
                    ));
                }
            }
            TlsModeParam::Custom => {
                if self.custom_certificate_file.is_none() {
                    return Err(LauncherError::IncoherentTls(
                        "custom mode needs the certificate and key files".into(),
                    ));
                }
            }
            TlsModeParam::InternalCa | TlsModeParam::Auto => {}
        }
        Ok(())
    }

    /// THE parameter mapping: the launcher's stack parameters as assignments
    /// to the options of `services.agent-harbor.fleet-hub.tls`
    /// (`nix/nixos-modules/ah-fleet-hub.nix`). Provisional until the M2
    /// amendments are decided; see the module header.
    pub fn nixos_tls_options(&self) -> Vec<NixosOption> {
        let mut out = Vec::new();
        let mut push = |name: &str, value: String| {
            out.push(NixosOption {
                name: name.to_string(),
                value,
            })
        };
        push("tls.enable", "true".into());
        if self.tls_mode != TlsModeParam::Auto {
            push("tls.mode", nix_str(self.tls_mode.as_str()));
        }
        if let Some(d) = &self.public_domain {
            push("tls.publicDomain", nix_str(d));
        }
        if let Some(e) = &self.acme_email {
            push("tls.acmeEmail", nix_str(e));
        }
        if let (Some(c), Some(k)) = (&self.custom_certificate_file, &self.custom_key_file) {
            push("tls.custom.certificateFile", nix_str(c));
            push("tls.custom.keyFile", nix_str(k));
        }
        if !self.tls_sans.is_empty() {
            let list: Vec<String> = self.tls_sans.iter().map(|s| nix_str(s)).collect();
            push(
                "tls.internalCa.extraSans",
                format!("[ {} ]", list.join(" ")),
            );
        }
        out
    }

    /// The hub's own first-boot [`BootstrapPayload`]: it enrolls over
    /// loopback with the platform's instance identity (the hub is its own
    /// server; there is no pin because its certificate does not exist yet).
    pub fn bootstrap_payload(&self, platform: Platform) -> Result<BootstrapPayload, LauncherError> {
        let method = match platform {
            Platform::Aws => EnrollmentMethod::IidAws,
            Platform::Gcp => EnrollmentMethod::IidGcp,
            Platform::Azure => EnrollmentMethod::IidAzure,
            Platform::Oci => EnrollmentMethod::IidOci,
            other => return Err(LauncherError::NoLauncher(other.id())),
        };
        Ok(BootstrapPayload::new(
            self.vm_id.clone(),
            "self-hosted",
            "default",
            CreatorCredential {
                ssh_authorized_key: self.ssh_public_key.clone(),
                ssh_from_cidrs: self.ssh_from_cidrs.clone(),
                ssh_user: "admin".to_string(),
                purpose: "operator break-glass administration of a self-hosted hub".to_string(),
            },
            EnrollmentDetails {
                server_url: SELF_SERVER_URL.to_string(),
                fleet_url: Some(SELF_FLEET_URL.to_string()),
                server_spiffe_id: SELF_SPIFFE_ID.to_string(),
                server_tls_pin_sha256: String::new(),
                method,
                token: None,
                token_jti: None,
                token_expires_at: None,
                iid_attestor: None,
                feature_set_hint: Vec::new(),
            },
        ))
    }

    /// Content of [`HUB_LAUNCHER_ENV_PATH`].
    pub fn launcher_env(&self) -> String {
        let g = |o: &Option<String>| o.clone().unwrap_or_default();
        format!(
            "AH_TLS_MODE={}\nAH_PUBLIC_DOMAIN={}\nAH_ACME_EMAIL={}\nAH_TLS_CUSTOM_CERT_FILE={}\nAH_TLS_CUSTOM_KEY_FILE={}\n",
            self.tls_mode.as_str(),
            g(&self.public_domain),
            g(&self.acme_email),
            g(&self.custom_certificate_file),
            g(&self.custom_key_file),
        )
    }

    /// Content of [`HUB_TLS_ENV_PATH`].
    pub fn tls_env(&self) -> String {
        format!("AH_TLS_SANS={}\n", self.tls_sans.join(","))
    }
}

/// Parse the `KEY=value` lines of an environment file.
pub fn parse_env_file(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn s(v: &str) -> Value {
    Value::String(v.to_string())
}

fn file_entry(path: &str, perms: &str, content: String) -> Value {
    let mut m = Mapping::new();
    m.insert(s("path"), s(path));
    m.insert(s("permissions"), s(perms));
    m.insert(s("owner"), s("root:root"));
    m.insert(s("content"), Value::String(content));
    Value::Mapping(m)
}

/// Render the launcher's cloud-config for `platform`: the bootstrap payload,
/// the two environment files and the data volume's file system.
///
/// Returns the exact document (before any transport encoding). Use
/// [`render_launcher_user_data`] for the carrier form.
pub fn render_launcher_cloud_config(
    platform: Platform,
    params: &LauncherParams,
) -> Result<String, LauncherError> {
    params.validate()?;
    let device =
        default_data_volume_device(platform).ok_or(LauncherError::NoLauncher(platform.id()))?;
    let payload = params.bootstrap_payload(platform)?;
    let json = serde_json::to_string(&payload).map_err(RenderError::SerializeJson)?;

    let mut doc = Mapping::new();
    doc.insert(
        s("write_files"),
        Value::Sequence(vec![
            file_entry(GUEST_BOOTSTRAP_JSON_PATH, "0600", json),
            file_entry(HUB_TLS_ENV_PATH, "0600", params.tls_env()),
            file_entry(HUB_LAUNCHER_ENV_PATH, "0644", params.launcher_env()),
        ]),
    );
    // `overwrite` is left at cloud-init's default (false): a volume that
    // already holds a file system (a retained volume re-attached to a new
    // instance) is never reformatted.
    let mut fs = Mapping::new();
    fs.insert(s("label"), s(DATA_VOLUME_LABEL));
    fs.insert(s("filesystem"), s("ext4"));
    fs.insert(s("device"), s(device));
    fs.insert(s("partition"), s("none"));
    doc.insert(s("fs_setup"), Value::Sequence(vec![Value::Mapping(fs)]));

    let yaml = serde_yaml::to_string(&Value::Mapping(doc)).map_err(RenderError::SerializeYaml)?;
    let text = format!("#cloud-config\n{yaml}");
    let limit = spec_for(platform).max_user_data_bytes as usize;
    if text.len() > limit {
        return Err(RenderError::InBandPayloadTooLarge {
            platform: platform.id(),
            rendered_bytes: text.len(),
            limit_bytes: limit as u32,
        }
        .into());
    }
    Ok(text)
}

/// Render the launcher's UserData in the platform's carrier form (base64 on
/// AWS, Azure and OCI, plain UTF-8 on GCP).
pub fn render_launcher_user_data(
    platform: Platform,
    params: &LauncherParams,
) -> Result<RenderedBootstrap, LauncherError> {
    let text = render_launcher_cloud_config(platform, params)?;
    Ok(if spec_for(platform).user_data_base64 {
        RenderedBootstrap::UserData {
            bytes: base64_encode(text.as_bytes()).into_bytes(),
            kind: UserDataKind::Base64,
        }
    } else {
        RenderedBootstrap::UserData {
            bytes: text.into_bytes(),
            kind: UserDataKind::Utf8,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIH2example";

    fn base() -> LauncherParams {
        LauncherParams::new("ah-hub-1", KEY)
    }

    #[test]
    fn mode_selection_matches_the_module() {
        let mut p = base();
        assert_eq!(p.effective_mode(), TlsModeParam::InternalCa);
        p.public_domain = Some("ah.example.com".into());
        assert_eq!(p.effective_mode(), TlsModeParam::Acme);
        p.custom_certificate_file = Some("/etc/c.pem".into());
        p.custom_key_file = Some("/etc/k.pem".into());
        assert_eq!(p.effective_mode(), TlsModeParam::Custom);
    }

    #[test]
    fn acme_requires_an_email() {
        let mut p = base();
        p.public_domain = Some("ah.example.com".into());
        assert!(matches!(p.validate(), Err(LauncherError::IncoherentTls(_))));
        p.acme_email = Some("ops@example.com".into());
        p.validate().unwrap();
    }

    #[test]
    fn values_cannot_inject_env_lines() {
        let mut p = base();
        p.public_domain = Some("a.example.com\nAH_TLS_MODE=custom".into());
        assert!(matches!(p.validate(), Err(LauncherError::BadValue { .. })));
        let mut p = base();
        p.tls_sans = vec!["1.2.3.4,evil".into()];
        assert!(p.validate().is_err());
        let mut p = base();
        p.custom_certificate_file = Some("/c.pem".into());
        assert!(matches!(p.validate(), Err(LauncherError::IncoherentTls(_))));
    }

    #[test]
    fn mapping_names_the_module_options() {
        let mut p = base();
        p.public_domain = Some("ah.example.com".into());
        p.acme_email = Some("ops@example.com".into());
        p.tls_sans = vec!["203.0.113.7".into()];
        let names: Vec<String> = p.nixos_tls_options().into_iter().map(|o| o.name).collect();
        assert_eq!(
            names,
            [
                "tls.enable",
                "tls.publicDomain",
                "tls.acmeEmail",
                "tls.internalCa.extraSans"
            ]
        );
    }

    #[test]
    fn azure_and_oci_launchers_are_mapped() {
        for (platform, method) in [(Platform::Azure, "iid_azure"), (Platform::Oci, "iid_oci")] {
            for arch in [CpuArch::X86_64, CpuArch::Arm64] {
                assert!(launcher_image(platform, arch).is_some());
            }
            assert!(default_data_volume_device(platform).is_some());
            let doc = render_launcher_cloud_config(platform, &base()).unwrap();
            assert!(doc.contains(method), "{doc}");
        }
    }

    #[test]
    fn user_data_is_small_and_per_carrier() {
        let mut p = base();
        p.tls_sans = vec!["203.0.113.7".into()];
        match render_launcher_user_data(Platform::Aws, &p).unwrap() {
            RenderedBootstrap::UserData { bytes, kind } => {
                assert_eq!(kind, UserDataKind::Base64);
                assert!(bytes.len() < 16 * 1024);
            }
            other => panic!("unexpected {other:?}"),
        }
        match render_launcher_user_data(Platform::Gcp, &p).unwrap() {
            RenderedBootstrap::UserData { kind, .. } => assert_eq!(kind, UserDataKind::Utf8),
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(
            render_launcher_user_data(Platform::Hetzner, &p),
            Err(LauncherError::NoLauncher(_))
        ));
    }
}

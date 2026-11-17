// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-platform [`Renderer`] implementations.
//!
//! BI1's spec table lists 17 platforms. Many of them differ only in
//! per-row metadata (size ceiling, base64-vs-utf-8, IMDS-leakable bit)
//! and share the same wire shape; folding them into one renderer per
//! carrier family keeps the code small without losing fidelity. The
//! [`renderer_for`] dispatch function maps every [`Platform`] to the
//! right family renderer parameterised by its [`PlatformSpec`].

use std::fs;
use std::io::Write;
use std::path::PathBuf;

use crate::{
    BootstrapCaps, BootstrapCarrier, BootstrapPayload, PickupTicket, Platform, PlatformSpec,
    RenderContext, RenderError, RenderedBootstrap, Renderer, UserDataKind, base64_encode,
    build_second_stage, estimate_rendered_size, render_cloud_init_yaml,
};

// ---------------------------------------------------------------------------
// UserData family — AWS / GCP / Azure / OCI / Hetzner / OVH / DO /
// OpenStack / Lima
// ---------------------------------------------------------------------------

/// Renderer for all platforms whose carrier is inline `user_data`.
///
/// The only per-platform differences are the size ceiling and whether
/// the bytes are base64-encoded — both come from [`PlatformSpec`].
pub struct UserDataRenderer {
    /// Platform-specific metadata (carrier, size ceiling, base64-vs-utf-8).
    pub spec: &'static PlatformSpec,
}

impl Renderer for UserDataRenderer {
    fn caps(&self) -> BootstrapCaps {
        spec_to_caps(self.spec)
    }

    fn platform_id(&self) -> &'static str {
        self.spec.platform.id()
    }

    fn render(
        &self,
        payload: &BootstrapPayload,
        ctx: &RenderContext,
    ) -> Result<RenderedBootstrap, RenderError> {
        if self.spec.supports_second_stage {
            // Compute the post-wrap size and fall back to second stage if it
            // would overflow the platform's user-data ceiling.
            let estimated = estimate_rendered_size(payload, self.spec.user_data_base64)?;
            if (estimated as u64) > self.spec.max_user_data_bytes as u64 {
                return emit_second_stage(self.spec, ctx);
            }
        }
        let yaml = render_cloud_init_yaml(payload)?;
        let bytes = yaml.into_bytes();
        // An in-band-only platform has no fallback, so its ceiling is a hard
        // refusal, checked on the exact rendered document (before base64)
        // rather than on the estimate above: the measure
        // `Cloud-VM-Bootstrap-Wire.md §3` states the AWS limit in.
        if !self.spec.supports_second_stage
            && (bytes.len() as u64) > self.spec.max_user_data_bytes as u64
        {
            return Err(RenderError::InBandPayloadTooLarge {
                platform: self.spec.platform.id(),
                rendered_bytes: bytes.len(),
                limit_bytes: self.spec.max_user_data_bytes,
            });
        }
        if self.spec.user_data_base64 {
            let encoded = base64_encode(&bytes);
            Ok(RenderedBootstrap::UserData {
                bytes: encoded.into_bytes(),
                kind: UserDataKind::Base64,
            })
        } else {
            Ok(RenderedBootstrap::UserData {
                bytes,
                kind: UserDataKind::Utf8,
            })
        }
    }
}

// ---------------------------------------------------------------------------
// NoCloud ISO family — Nomad qemu / QEMU large / Hyper-V Linux / Hyper-V Windows
// ---------------------------------------------------------------------------

/// Renderer that wraps the payload in a NoCloud seed.iso.
pub struct NocloudIsoRenderer {
    /// Platform-specific metadata.
    pub spec: &'static PlatformSpec,
}

impl Renderer for NocloudIsoRenderer {
    fn caps(&self) -> BootstrapCaps {
        spec_to_caps(self.spec)
    }

    fn platform_id(&self) -> &'static str {
        self.spec.platform.id()
    }

    fn render(
        &self,
        payload: &BootstrapPayload,
        _ctx: &RenderContext,
    ) -> Result<RenderedBootstrap, RenderError> {
        let user_data = render_cloud_init_yaml(payload)?.into_bytes();
        let meta_data = format!(
            "instance-id: {}\nlocal-hostname: {}\n",
            payload.vm_id, payload.vm_id
        )
        .into_bytes();
        let iso = crate::nocloud::build_iso(&meta_data, &user_data);
        Ok(RenderedBootstrap::NoCloudIso { iso_bytes: iso })
    }
}

// ---------------------------------------------------------------------------
// SharedFolder family — Tart / Nomad docker
// ---------------------------------------------------------------------------

/// Renderer that writes `bootstrap.json` (mode 0444) into a per-VM
/// directory and asks the adapter to mount it read-only.
pub struct SharedFolderRenderer {
    /// Platform-specific metadata.
    pub spec: &'static PlatformSpec,
    /// Mount tag the renderer reports in [`RenderedBootstrap::VirtioFsShare`].
    /// Typically `"ah-bootstrap"` per the spec; Nomad docker overrides.
    pub tag: &'static str,
}

impl Renderer for SharedFolderRenderer {
    fn caps(&self) -> BootstrapCaps {
        spec_to_caps(self.spec)
    }

    fn platform_id(&self) -> &'static str {
        self.spec.platform.id()
    }

    fn render(
        &self,
        payload: &BootstrapPayload,
        ctx: &RenderContext,
    ) -> Result<RenderedBootstrap, RenderError> {
        let root = ctx.stage_dir.clone().ok_or_else(|| {
            RenderError::Unsupported(
                "shared-folder renderer requires RenderContext::stage_dir".into(),
            )
        })?;
        fs::create_dir_all(&root)?;
        let json = payload.to_json_bytes()?;
        let path = root.join("bootstrap.json");
        let mut f = fs::File::create(&path)?;
        f.write_all(&json)?;
        f.flush()?;
        drop(f);
        // Mode 0444 — read-only from the guest side; the share itself
        // is also mounted ro=true.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o444))?;
        }
        Ok(RenderedBootstrap::VirtioFsShare {
            tag: self.tag.to_string(),
            root,
        })
    }
}

// ---------------------------------------------------------------------------
// fw_cfg family — QEMU small / UTM
// ---------------------------------------------------------------------------

/// Renderer that emits a QEMU `fw_cfg` blob.
pub struct FwCfgRenderer {
    /// Platform-specific metadata.
    pub spec: &'static PlatformSpec,
}

impl Renderer for FwCfgRenderer {
    fn caps(&self) -> BootstrapCaps {
        spec_to_caps(self.spec)
    }

    fn platform_id(&self) -> &'static str {
        self.spec.platform.id()
    }

    fn render(
        &self,
        payload: &BootstrapPayload,
        _ctx: &RenderContext,
    ) -> Result<RenderedBootstrap, RenderError> {
        let bytes = payload.to_json_bytes()?;
        if (bytes.len() as u64) > self.spec.max_user_data_bytes as u64 {
            return Err(RenderError::Unsupported(format!(
                "fw_cfg payload too large ({} > {}); use NoCloud ISO for large QEMU/UTM payloads",
                bytes.len(),
                self.spec.max_user_data_bytes
            )));
        }
        Ok(RenderedBootstrap::FwCfgBlob {
            name: "opt/com.agent-harbor/bootstrap".to_string(),
            bytes,
        })
    }
}

// ---------------------------------------------------------------------------
// Kubernetes Secret family — KubeVirt
// ---------------------------------------------------------------------------

/// Renderer that wraps NoCloud user-data in a Kubernetes Secret.
pub struct KubeVirtRenderer {
    /// Platform-specific metadata.
    pub spec: &'static PlatformSpec,
}

impl Renderer for KubeVirtRenderer {
    fn caps(&self) -> BootstrapCaps {
        spec_to_caps(self.spec)
    }

    fn platform_id(&self) -> &'static str {
        self.spec.platform.id()
    }

    fn render(
        &self,
        payload: &BootstrapPayload,
        ctx: &RenderContext,
    ) -> Result<RenderedBootstrap, RenderError> {
        let user_data = render_cloud_init_yaml(payload)?.into_bytes();
        let namespace = ctx.k8s_namespace.clone().unwrap_or_else(|| "default".to_string());
        let secret_name = ctx
            .k8s_secret_name
            .clone()
            .unwrap_or_else(|| format!("ah-bootstrap-{}", payload.vm_id));
        Ok(RenderedBootstrap::K8sSecretNoCloud {
            secret_name,
            namespace,
            base64_user_data: base64_encode(&user_data),
        })
    }
}

// ---------------------------------------------------------------------------
// Dispatch
// ---------------------------------------------------------------------------

/// Construct the renderer for `platform`. Returns a boxed trait object
/// so callers can hold a heterogeneous collection.
pub fn renderer_for(platform: Platform) -> Box<dyn Renderer + Send + Sync> {
    let spec = crate::spec_for(platform);
    match (platform, spec.carrier) {
        (Platform::Tart, _) => Box::new(SharedFolderRenderer {
            spec,
            tag: "ah-bootstrap",
        }),
        (Platform::NomadDocker, _) => Box::new(SharedFolderRenderer {
            spec,
            tag: "ah-bootstrap",
        }),
        (Platform::KubeVirt, _) => Box::new(KubeVirtRenderer { spec }),
        (_, BootstrapCarrier::NocloudIso) => Box::new(NocloudIsoRenderer { spec }),
        (_, BootstrapCarrier::FwCfg) => Box::new(FwCfgRenderer { spec }),
        (_, BootstrapCarrier::UserData) => Box::new(UserDataRenderer { spec }),
        (_, BootstrapCarrier::SharedFolder) => Box::new(SharedFolderRenderer {
            spec,
            tag: "ah-bootstrap",
        }),
        (_, BootstrapCarrier::K8sSecretNocloud) => Box::new(KubeVirtRenderer { spec }),
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn spec_to_caps(spec: &'static PlatformSpec) -> BootstrapCaps {
    BootstrapCaps {
        bootstrap_carrier: spec.carrier,
        bootstrap_max_user_data_bytes: spec.max_user_data_bytes,
        bootstrap_user_data_mutable_in_vm: spec.user_data_mutable_in_vm,
        bootstrap_user_data_imds_leakable: spec.user_data_imds_leakable,
        bootstrap_enrollment_methods: spec.enrollment_methods.to_vec(),
        bootstrap_supports_second_stage: spec.supports_second_stage,
    }
}

/// Emit a [`RenderedBootstrap::SecondStageDescriptor`] from the
/// renderer's [`RenderContext`].
fn emit_second_stage(
    spec: &'static PlatformSpec,
    ctx: &RenderContext,
) -> Result<RenderedBootstrap, RenderError> {
    if !spec.supports_second_stage {
        return Err(RenderError::Unsupported(format!(
            "{} does not support second-stage pickup; payload must fit in {} bytes",
            spec.platform.id(),
            spec.max_user_data_bytes
        )));
    }
    let ticket: &PickupTicket =
        ctx.pickup_ticket.as_ref().ok_or(RenderError::OversizeNoPickupTicket)?;
    let descriptor = build_second_stage(ticket);
    let json = descriptor.to_json_bytes()?;
    Ok(RenderedBootstrap::SecondStageDescriptor {
        pickup_url: descriptor.pickup_url.clone(),
        pickup_token: descriptor.pickup_token.clone(),
        server_tls_pin_sha256: descriptor.server_tls_pin_sha256.clone(),
        json_bytes: json,
    })
}

// ---------------------------------------------------------------------------
// Tart-specific helpers used by the ah-vm Tart backend at provision time.
// ---------------------------------------------------------------------------

/// Stage a Tart bootstrap virtio-fs share under `parent`, return the
/// directory path. The directory contains a single read-only file
/// `bootstrap.json`. The caller is responsible for adding
/// `--mount type=virtio-fs,tag=ah-bootstrap,source=<dir>,ro=true`
/// to the `tart run` argv.
///
/// This is a thin convenience around [`SharedFolderRenderer`] with the
/// canonical tag — the Tart backend uses it so callers don't have to
/// know about the renderer trait.
pub fn stage_tart_bootstrap(
    parent: &std::path::Path,
    vm_id: &str,
    payload: &BootstrapPayload,
) -> Result<PathBuf, RenderError> {
    let dir = parent.join(format!("ah-bootstrap-{vm_id}"));
    let renderer = SharedFolderRenderer {
        spec: crate::spec_for(Platform::Tart),
        tag: "ah-bootstrap",
    };
    let ctx = RenderContext {
        stage_dir: Some(dir.clone()),
        ..Default::default()
    };
    match renderer.render(payload, &ctx)? {
        RenderedBootstrap::VirtioFsShare { root, .. } => Ok(root),
        other => Err(RenderError::Unsupported(format!(
            "Tart renderer returned unexpected variant: {:?}",
            std::mem::discriminant(&other)
        ))),
    }
}

/// Render the `--mount` argv for `tart run` that the BI1 Tart adapter
/// passes alongside the staged share directory.
pub fn tart_mount_argv(stage_dir: &std::path::Path) -> String {
    format!(
        "--mount type=virtio-fs,tag=ah-bootstrap,source={},ro=true",
        stage_dir.display()
    )
}

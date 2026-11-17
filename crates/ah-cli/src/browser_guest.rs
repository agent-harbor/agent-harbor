// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Remote-guest dispatch helpers for `ah browser run-script --os <os>`.
//!
//! When `ah browser run-script` is asked to run against an operating system
//! other than the host's (e.g. `--os linux` on a macOS host), the command is
//! executed inside a **named, reusable** VM guest rather than the local
//! Electron/Playwright runtime. This module owns the VM-orchestration side of
//! that flow:
//!
//! - deciding whether guest dispatch is required for a requested `--os`
//!   ([`guest_dispatch_target`]);
//! - selecting a Linux-guest orchestrator that matches the host
//!   ([`create_linux_orchestrator`], mirroring
//!   `AgentStartArgs::create_vm_orchestrator`'s Linux-guest preference order);
//! - ensuring the named guest exists and is running, reusing it across
//!   invocations ([`ensure_guest_vm`] / [`ensure_linux_guest`]).
//!
//! The command-wiring (copying the script in, running `ah browser run-script`
//! inside the guest, and copying artifacts back) lives in
//! [`crate::browser`]; this module keeps the reusable, unit-testable pieces so
//! they can be exercised against [`ah_vm::mock::MockVmOrchestrator`] without a
//! real hypervisor.

use ah_process_output::ReliableOutput;
use std::path::PathBuf;
use std::process::Command;

use ah_domain_types::multi_os::OperatingSystem;
use ah_vm::{VmCreateOptions, VmError, VmId, VmOrchestrator, VmState};
use anyhow::{Context, Result, bail};

/// Default name of the reusable Linux browser guest. A stable name is what
/// makes the guest reusable across `ah browser run-script --os linux`
/// invocations: the first call creates it, later calls find it Running and
/// reuse it.
pub const DEFAULT_LINUX_GUEST_NAME: &str = "ah-browser-linux";

/// Base image the reusable Linux browser guest is created from.
///
/// This references the `ah-linux-nixos-base` disk by its canonical alias. When
/// the image is not yet present in the backend's store, [`ensure_guest_vm`]
/// materializes it via [`materialize_base_image`] before `create_vm`: the qcow2
/// is obtained from `$AH_BROWSER_GUEST_QCOW2` (the primary path on macOS, where
/// the disk is Linux-built and copied over) or, as a best-effort fallback, from
/// `nix build .#ah-linux-nixos-base-qemu-image`, then imported under this alias
/// via `orchestrator.import_image`.
pub const LINUX_GUEST_BASE_IMAGE: &str = "ah-linux-nixos-base";

/// The operating system the host is currently running.
pub fn host_operating_system() -> OperatingSystem {
    if cfg!(target_os = "macos") {
        OperatingSystem::Macos
    } else if cfg!(target_os = "windows") {
        OperatingSystem::Windows
    } else {
        OperatingSystem::Linux
    }
}

/// Decide whether a `--os` value requires guest dispatch.
///
/// Returns `Some(os)` when the command must be dispatched to a guest of `os`
/// (i.e. `os` was supplied and differs from the host OS). Returns `None` when
/// `--os` was omitted or equals the host OS, in which case the caller MUST run
/// the unchanged local code path.
pub fn guest_dispatch_target(os: Option<OperatingSystem>) -> Option<OperatingSystem> {
    match os {
        Some(os) if os != host_operating_system() => Some(os),
        _ => None,
    }
}

/// Ensure a named guest VM exists and is running, reusing it when possible.
///
/// This is the reuse/create decision, factored out so it can be unit-tested
/// against a mock orchestrator:
///
/// - `get_vm(name)` succeeds and the VM is `Running` -> reuse as-is.
/// - `get_vm(name)` succeeds but the VM is stopped/other -> `start_vm`.
/// - `get_vm(name)` fails with `NotFound` -> `create_vm` + `start_vm`.
///
/// Returns the resolved [`VmId`] (the guest name, which the backends treat as
/// the VM identifier for named VMs).
pub fn ensure_guest_vm(orchestrator: &dyn VmOrchestrator, name: &str, image: &str) -> Result<VmId> {
    // Resolve an existing guest by name. Real backends (Lima/Tart) treat a
    // named VM's name as its id, so `get_vm(name)` works directly; we also
    // scan `list_vms` by name so backends that mint their own ids (and the
    // in-memory mock used in tests) resolve the same guest consistently.
    let existing = match orchestrator.get_vm(&name.to_string()) {
        Ok(info) => Some(info),
        Err(VmError::NotFound(_)) => orchestrator
            .list_vms()
            .with_context(|| format!("listing VMs while resolving browser guest '{name}'"))?
            .into_iter()
            .find(|info| info.name == name),
        Err(err) => {
            return Err(err).with_context(|| format!("querying browser guest '{name}'"));
        }
    };

    if let Some(info) = existing {
        if info.state != VmState::Running {
            tracing::info!(vm = %name, state = %info.state, "starting existing browser guest");
            orchestrator
                .start_vm(&info.id)
                .with_context(|| format!("starting existing browser guest '{name}'"))?;
        } else {
            tracing::info!(vm = %name, "reusing running browser guest");
        }
        return Ok(info.id);
    }

    // The guest does not exist yet. Ensure its base image is present in the
    // backend's store before we try to create from it: on macOS the Lima
    // backend can only boot a stored qcow2 (there is no cloud registry for our
    // custom NixOS disk), so materialize-on-miss is what makes the first
    // `ah browser run-script --os linux` succeed.
    materialize_base_image(orchestrator, image).with_context(|| {
        format!("materializing base image '{image}' for browser guest '{name}'")
    })?;

    tracing::info!(vm = %name, image = %image, "creating browser guest");
    let opts = VmCreateOptions {
        name: Some(name),
        image,
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    };
    let id = orchestrator
        .create_vm(&opts)
        .with_context(|| format!("creating browser guest '{name}'"))?;
    orchestrator
        .start_vm(&id)
        .with_context(|| format!("starting browser guest '{name}'"))?;
    Ok(id)
}

/// Environment override pointing at a pre-built `ah-linux-nixos-base` qcow2.
///
/// This is the primary materialization source on macOS: the disk is
/// Linux-built (the flake output is `optionalAttrs isLinux`) and copied to the
/// mac, then this variable points [`materialize_base_image`] at it. It is also
/// what the hermetic tests use so no real build or boot happens.
pub const GUEST_QCOW2_ENV: &str = "AH_BROWSER_GUEST_QCOW2";

/// Ensure `image` is present in the orchestrator's image store, importing it
/// on a miss.
///
/// Returns early (no import) when the backend already reports the image. On a
/// miss it resolves a qcow2 source via [`resolve_guest_qcow2_source`] and calls
/// `orchestrator.import_image(source, image)` exactly once.
fn materialize_base_image(orchestrator: &dyn VmOrchestrator, image: &str) -> Result<()> {
    // `image_exists` consults the backend's image listing (Lima enumerates its
    // `~/.ah/lima-images` store; the mock consults its in-memory list).
    let present = orchestrator
        .image_exists(image)
        .with_context(|| format!("probing whether base image '{image}' is present"))?;
    if present {
        tracing::debug!(image = %image, "base image already present; skipping materialization");
        return Ok(());
    }

    let qcow2 = resolve_guest_qcow2_source(image)?;
    tracing::info!(image = %image, source = %qcow2.display(), "importing base image for browser guest");
    orchestrator
        .import_image(&qcow2, image)
        .with_context(|| format!("importing base image '{image}' from {}", qcow2.display()))?;
    Ok(())
}

/// Resolve the qcow2 disk for the `ah-linux-nixos-base` image.
///
/// Order:
/// 1. `$AH_BROWSER_GUEST_QCOW2` — a path to a pre-built qcow2 (primary on macOS).
/// 2. best-effort `nix build .#ah-linux-nixos-base-qemu-image` and use its
///    output path (only works when a Linux builder is configured).
fn resolve_guest_qcow2_source(image: &str) -> Result<PathBuf> {
    if let Ok(raw) = std::env::var(GUEST_QCOW2_ENV) {
        let path = PathBuf::from(&raw);
        if !path.exists() {
            bail!(
                "{GUEST_QCOW2_ENV} points at a missing path: {} \
                 (expected a pre-built {image} qcow2 disk)",
                path.display()
            );
        }
        return Ok(path);
    }

    // Fall back to building the flake output. This only succeeds on a host with
    // a Linux builder configured (the qcow2 output is Linux-built); on a plain
    // macOS host with no builder this fails, which we surface with guidance.
    tracing::info!(
        "no {GUEST_QCOW2_ENV} set; attempting `nix build .#ah-linux-nixos-base-qemu-image`"
    );
    let output = Command::new("nix")
        .args([
            "build",
            "--no-link",
            "--print-out-paths",
            ".#ah-linux-nixos-base-qemu-image",
        ])
        .reliable_output()
        .with_context(|| "spawning `nix build` for the ah-linux-nixos-base qcow2")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "could not build `.#ah-linux-nixos-base-qemu-image` (this requires a Linux \
             builder; on macOS set {GUEST_QCOW2_ENV} to a pre-built qcow2 instead): {}",
            stderr.trim()
        );
    }
    let out_path = String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("`nix build` produced no output path"))?;
    // The flake output is a directory containing the qcow2; `import_image`
    // resolves the disk inside it.
    Ok(out_path)
}

/// Construct an orchestrator capable of running a Linux guest on this host.
///
/// Mirrors the Linux-guest preference order used by
/// `AgentStartArgs::create_vm_orchestrator` (`crates/ah-cli/src/agent/start.rs`)
/// with `--vm-orchestrator auto --vm-guest-os linux`: Lima first on macOS, then
/// Tart's Linux-ARM variant; QEMU/KVM on Linux hosts.
pub fn create_linux_orchestrator() -> Result<Box<dyn VmOrchestrator>> {
    #[cfg(target_os = "macos")]
    {
        if let Ok(lima) = ah_vm::backends::lima::LimaOrchestrator::new() {
            if lima.is_available() {
                tracing::info!("using Lima VM orchestrator for Linux browser guest");
                return Ok(Box::new(lima));
            }
        }
        if let Ok(tart) = ah_vm::backends::tart::TartOrchestrator::new_linux_arm() {
            if tart.is_available() {
                tracing::info!("using Tart (Linux-ARM) VM orchestrator for Linux browser guest");
                return Ok(Box::new(tart));
            }
        }
        anyhow::bail!(
            "no Linux VM orchestrator available for `ah browser run-script --os linux`. \
             Install Lima (`brew install lima`) or Tart \
             (`brew install cirruslabs/cli/tart`)."
        );
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(qemu) = ah_vm::backends::qemu_kvm::QemuKvmOrchestrator::new() {
            if qemu.is_available() {
                tracing::info!("using QEMU/KVM VM orchestrator for Linux browser guest");
                return Ok(Box::new(qemu));
            }
        }
        anyhow::bail!(
            "no Linux VM orchestrator available for `ah browser run-script --os linux`. \
             Install qemu-system-* and qemu-img, and ensure /dev/kvm is available."
        );
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        anyhow::bail!(
            "`ah browser run-script --os linux` is not supported on this host platform yet"
        );
    }
}

/// Ensure the reusable Linux browser guest `name` exists and is running,
/// returning the orchestrator that owns it plus the resolved VM id.
///
/// The orchestrator is returned so the caller can drive `exec`/`copy_*` against
/// the same instance without reconstructing it.
pub fn ensure_linux_guest(name: &str) -> Result<(Box<dyn VmOrchestrator>, VmId)> {
    let orchestrator = create_linux_orchestrator()?;
    let vm_id = ensure_guest_vm(orchestrator.as_ref(), name, LINUX_GUEST_BASE_IMAGE)?;
    Ok((orchestrator, vm_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_vm::mock::MockVmOrchestrator;

    #[test]
    #[serial_test::parallel(env)]
    fn test_guest_dispatch_target_none_and_host_route_local() {
        // `--os` omitted -> local path.
        assert_eq!(guest_dispatch_target(None), None);
        // `--os <host>` -> local path (byte-for-byte unchanged behavior).
        let host = host_operating_system();
        assert_eq!(guest_dispatch_target(Some(host)), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_guest_dispatch_target_foreign_os_dispatches() {
        // Pick an OS that is guaranteed to differ from the host.
        let host = host_operating_system();
        let foreign = if host == OperatingSystem::Linux {
            OperatingSystem::Macos
        } else {
            OperatingSystem::Linux
        };
        assert_eq!(guest_dispatch_target(Some(foreign)), Some(foreign));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_ensure_linux_vm_reuses_named_guest() {
        let mock = MockVmOrchestrator::new().with_image(LINUX_GUEST_BASE_IMAGE);

        // First call: guest does not exist -> create + start.
        let id1 = ensure_guest_vm(&mock, DEFAULT_LINUX_GUEST_NAME, LINUX_GUEST_BASE_IMAGE)
            .expect("first ensure creates the guest");
        assert_eq!(
            mock.calls_for("create_vm").len(),
            1,
            "first call must create the guest"
        );
        assert_eq!(
            mock.calls_for("start_vm").len(),
            1,
            "first call must start the guest"
        );
        assert_eq!(mock.vm_count(), 1);

        // Second call: guest is Running -> reuse, no new create.
        let id2 = ensure_guest_vm(&mock, DEFAULT_LINUX_GUEST_NAME, LINUX_GUEST_BASE_IMAGE)
            .expect("second ensure reuses the guest");
        assert_eq!(id1, id2, "reused guest keeps the same VM id");
        assert_eq!(
            mock.calls_for("create_vm").len(),
            1,
            "second call must NOT create a new guest"
        );
        // Still running, so no extra start.
        assert_eq!(
            mock.calls_for("start_vm").len(),
            1,
            "reusing a running guest must not restart it"
        );
        assert_eq!(mock.vm_count(), 1, "reuse must not spawn additional guests");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_ensure_linux_vm_starts_stopped_guest() {
        let mock = MockVmOrchestrator::new().with_image(LINUX_GUEST_BASE_IMAGE);
        // Pre-create a named-but-stopped guest.
        let opts = VmCreateOptions {
            name: Some(DEFAULT_LINUX_GUEST_NAME),
            image: LINUX_GUEST_BASE_IMAGE,
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        };
        mock.create_vm(&opts).unwrap();
        mock.clear_calls();

        // Guest exists but is Stopped -> start it, do not create a new one.
        ensure_guest_vm(&mock, DEFAULT_LINUX_GUEST_NAME, LINUX_GUEST_BASE_IMAGE)
            .expect("ensure starts the stopped guest");
        assert_eq!(
            mock.calls_for("create_vm").len(),
            0,
            "must reuse the stopped guest"
        );
        assert_eq!(
            mock.calls_for("start_vm").len(),
            1,
            "must start the stopped guest"
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn test_ensure_guest_materializes_on_miss() {
        let _env = crate::test_env::EnvSnapshot::take();
        // A fixture qcow2 so `resolve_guest_qcow2_source` succeeds without any
        // real build or boot. The mock's `import_image` ignores file content.
        let fixture = std::env::temp_dir().join(format!(
            "ah-guest-fixture-{}-{}.qcow2",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&fixture, b"fake qcow2").unwrap();
        std::env::set_var(GUEST_QCOW2_ENV, &fixture);

        // Missing image -> ensure imports it exactly once, then creates+starts.
        let missing = MockVmOrchestrator::new();
        ensure_guest_vm(&missing, DEFAULT_LINUX_GUEST_NAME, LINUX_GUEST_BASE_IMAGE)
            .expect("ensure materializes the missing base image");
        assert_eq!(
            missing.calls_for("import_image").len(),
            1,
            "a missing base image must be imported exactly once"
        );
        assert_eq!(missing.calls_for("create_vm").len(), 1);
        assert_eq!(missing.calls_for("start_vm").len(), 1);

        // Already-present image -> ensure must NOT import.
        let present = MockVmOrchestrator::new().with_image(LINUX_GUEST_BASE_IMAGE);
        ensure_guest_vm(&present, DEFAULT_LINUX_GUEST_NAME, LINUX_GUEST_BASE_IMAGE)
            .expect("ensure reuses the present base image");
        assert_eq!(
            present.calls_for("import_image").len(),
            0,
            "a present base image must not be re-imported"
        );

        std::env::remove_var(GUEST_QCOW2_ENV);
        let _ = std::fs::remove_file(&fixture);
    }
}

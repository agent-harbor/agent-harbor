// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Logical image name -> fetch-source resolution for `ah vm images fetch`.
//!
//! The user-facing CLI (`ah vm images fetch macos-tahoe`) and the
//! VM orchestration crate share this small mapping table so callers
//! never have to spell out the full GHCR path / GitHub Releases URL.
//!
//! Each logical name resolves to a (registry-ref, fetch-tool) pair.
//! Today we wire seven images:
//!
//!   - `macos-tahoe`         (Tart, OCI on ghcr.io)      — M18.
//!   - `ubuntu-arm`          (Tart, OCI on ghcr.io)      — M19.
//!   - `windows-arm`         (Tarball, GitHub Releases)  — M20. UTM bundles are
//!     not OCI-distributable; we ship a versioned tar.zst instead.
//!     See `ah-vm-image-templates/docs/windows-arm-distribution.md`.
//!   - `alpine-zfs-x86_64`   (GhReleaseDisk, QCOW2)      — M21.
//!   - `alpine-zfs-aarch64`  (GhReleaseDisk, QCOW2)      — M21.
//!   - `ubuntu-zfs-x86_64`   (GhReleaseDisk, QCOW2)      — M21.
//!   - `ubuntu-zfs-aarch64`  (GhReleaseDisk, QCOW2)      — M21.
//!
//! The M21 ZFS goldens target libvirt/QEMU/Hyper-V/VirtualBox
//! consumers. They ship as QCOW2 (canonical) + VHD + VMDK on the
//! agent-harbor GitHub Releases page, with matching `.sha256`
//! sidecars. The `GhReleaseDisk` fetch tool documents that the
//! downloaded artifact is a bootable disk image (not a tarball to
//! extract), so downstream tooling can `cp`/`virsh vol-create-from`
//! directly without intermediate extraction.
//!
//! # Example
//!
//! ```
//! use ah_vm::images::{resolve, FetchTool};
//!
//! let r = resolve("macos-tahoe").unwrap();
//! assert_eq!(r.oci_ref, "ghcr.io/agent-harbor/macos-tahoe:latest");
//! assert!(matches!(r.fetch_tool, FetchTool::Tart));
//! ```

use std::collections::HashMap;
use std::sync::OnceLock;

/// Which CLI tool the caller should invoke to materialise the image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FetchTool {
    /// `tart pull <ref>` — Tart-managed Apple Silicon images.
    Tart,
    /// `docker pull <ref>` — generic OCI image (reserved for future use).
    Docker,
    /// `gh release download` + tar+zstd extract + UTM bundle import.
    ///
    /// Used for guests whose hypervisor (UTM, currently) does not
    /// expose an OCI distribution primitive. The caller is expected
    /// to:
    ///   1. `gh release download <tag> --repo <gh_repo> --pattern '<asset_pattern>'`
    ///   2. Verify the .sha256 sidecar.
    ///   3. `tar --use-compress-program=unzstd -xf <tarball> -C $UTM_VM_DIR`
    ///   4. `open -a UTM <bundle>` (or `utmctl import` once UTM ships it).
    Tarball,

    /// `gh release download` for a bootable disk image (QCOW2/VHD/VMDK).
    ///
    /// Used for the M21 Alpine/Ubuntu ZFS goldens. Same `gh release
    /// download` mechanics as `Tarball`, but the artifact is a single
    /// bootable disk file (not an archive to extract). The caller is
    /// expected to:
    ///   1. `gh release download <tag> --repo <gh_repo> --pattern '<asset_pattern>'`
    ///   2. Verify the `.sha256` sidecar.
    ///   3. Hand the file to the target hypervisor:
    ///      - libvirt: `virsh vol-create-as` + `virsh vol-upload`.
    ///      - QEMU: pass `-drive file=<path>,format=qcow2`.
    ///      - Hyper-V: import the matching `.vhd`.
    ///      - VirtualBox/VMware: import the matching `.vmdk`.
    GhReleaseDisk,
}

/// Resolved image-fetch coordinates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageRef {
    /// The logical AH name (e.g. `macos-tahoe`).
    pub logical: &'static str,
    /// The full OCI reference (registry/repo:tag) for `Tart`/`Docker`,
    /// OR the asset filename pattern for `Tarball`. The `oci_ref`
    /// name is preserved for source-compat with the M18 surface.
    pub oci_ref: &'static str,
    /// Which tool fetches it.
    pub fetch_tool: FetchTool,
    /// Short human-readable description (shown by `ah vm images list`).
    pub description: &'static str,
    /// For `FetchTool::Tarball`: the GitHub `owner/repo` whose
    /// releases host the tarball. Empty string for non-tarball
    /// entries.
    pub gh_repo: &'static str,
}

fn registry() -> &'static HashMap<&'static str, ImageRef> {
    static REGISTRY: OnceLock<HashMap<&'static str, ImageRef>> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut m = HashMap::new();
        // M18: AH-branded macOS Tahoe golden.
        m.insert(
            "macos-tahoe",
            ImageRef {
                logical: "macos-tahoe",
                oci_ref: "ghcr.io/agent-harbor/macos-tahoe:latest",
                fetch_tool: FetchTool::Tart,
                description: "AH-branded macOS Tahoe golden (Apple Silicon, ZFS + ah CLI).",
                gh_repo: "",
            },
        );
        // M19: AH-branded Ubuntu 24.04 ARM golden.
        m.insert(
            "ubuntu-arm",
            ImageRef {
                logical: "ubuntu-arm",
                oci_ref: "ghcr.io/agent-harbor/ubuntu-arm:latest",
                fetch_tool: FetchTool::Tart,
                description: "AH-branded Ubuntu 24.04 ARM golden (Apple Silicon, ZFS+Btrfs + ah CLI).",
                gh_repo: "",
            },
        );
        // M20: AH-branded Windows 11 ARM UTM bundle. Tarball-distributed.
        m.insert(
            "windows-arm",
            ImageRef {
                logical: "windows-arm",
                // For Tarball entries oci_ref is the asset *pattern*
                // matching the tarball name on the matching release tag.
                oci_ref: "ah-windows-arm-*.tar.zst",
                fetch_tool: FetchTool::Tarball,
                description: "AH-branded Windows 11 ARM UTM bundle (Apple Silicon via UTM/QEMU).",
                gh_repo: "agent-harbor/ah-vm-image-templates",
            },
        );
        // M21: Generic Alpine/Ubuntu ZFS-enabled goldens (Audience 2,
        // production AH users on libvirt/QEMU/Hyper-V/VirtualBox).
        // Distributed as QCOW2 (canonical) + VHD + VMDK via GitHub
        // Releases on the agent-harbor repo. The asset pattern below
        // matches the QCOW2 by default; downstream tooling that needs
        // VHD/VMDK substitutes the extension before calling
        // `gh release download`.
        m.insert(
            "alpine-zfs-x86_64",
            ImageRef {
                logical: "alpine-zfs-x86_64",
                oci_ref: "ah-alpine-zfs-x86_64-*.qcow2",
                fetch_tool: FetchTool::GhReleaseDisk,
                description: "AH-branded Alpine 3.20 x86_64 + ZFS workspace pool (libvirt/QEMU).",
                gh_repo: "agent-harbor/agent-harbor",
            },
        );
        m.insert(
            "alpine-zfs-aarch64",
            ImageRef {
                logical: "alpine-zfs-aarch64",
                oci_ref: "ah-alpine-zfs-aarch64-*.qcow2",
                fetch_tool: FetchTool::GhReleaseDisk,
                description: "AH-branded Alpine 3.20 aarch64 + ZFS workspace pool (libvirt/QEMU).",
                gh_repo: "agent-harbor/agent-harbor",
            },
        );
        m.insert(
            "ubuntu-zfs-x86_64",
            ImageRef {
                logical: "ubuntu-zfs-x86_64",
                oci_ref: "ah-ubuntu-zfs-x86_64-*.qcow2",
                fetch_tool: FetchTool::GhReleaseDisk,
                description: "AH-branded Ubuntu 24.04 LTS x86_64 + ZFS workspace pool (libvirt/QEMU).",
                gh_repo: "agent-harbor/agent-harbor",
            },
        );
        m.insert(
            "ubuntu-zfs-aarch64",
            ImageRef {
                logical: "ubuntu-zfs-aarch64",
                oci_ref: "ah-ubuntu-zfs-aarch64-*.qcow2",
                fetch_tool: FetchTool::GhReleaseDisk,
                description: "AH-branded Ubuntu 24.04 LTS aarch64 + ZFS workspace pool (libvirt/QEMU).",
                gh_repo: "agent-harbor/agent-harbor",
            },
        );
        m
    })
}

/// Look up a logical AH image name. Returns `None` for unknown names.
pub fn resolve(logical: &str) -> Option<&'static ImageRef> {
    registry().get(logical)
}

/// Enumerate every known logical image. Sorted by logical name for
/// deterministic CLI output.
pub fn list() -> Vec<&'static ImageRef> {
    let mut v: Vec<_> = registry().values().collect();
    v.sort_by_key(|r| r.logical);
    v
}

/// The shell command an `ah vm images fetch <name>` invocation should
/// run. Returns `None` if the logical name is unknown.
///
/// For `FetchTool::Tarball` the returned string is the `gh release
/// download` command for the *latest* release tag; the caller is
/// responsible for piping the result through extraction + UTM
/// registration. To pin to a specific tag, use `fetch_command_for_tag`.
pub fn fetch_command(logical: &str) -> Option<String> {
    let r = resolve(logical)?;
    Some(match r.fetch_tool {
        FetchTool::Tart => format!("tart pull {}", r.oci_ref),
        FetchTool::Docker => format!("docker pull {}", r.oci_ref),
        FetchTool::Tarball | FetchTool::GhReleaseDisk => format!(
            "gh release download --repo {} --pattern '{}' --pattern '{}.sha256'",
            r.gh_repo, r.oci_ref, r.oci_ref,
        ),
    })
}

/// Tarball-only variant: render the fetch command pinned to a specific
/// release tag. Returns `None` for non-Tarball entries (use
/// `fetch_command` for Tart/Docker — those already pull `:latest`
/// from the OCI ref).
pub fn fetch_command_for_tag(logical: &str, tag: &str) -> Option<String> {
    let r = resolve(logical)?;
    if !matches!(r.fetch_tool, FetchTool::Tarball | FetchTool::GhReleaseDisk) {
        return None;
    }
    Some(format!(
        "gh release download {} --repo {} --pattern '{}' --pattern '{}.sha256'",
        tag, r.gh_repo, r.oci_ref, r.oci_ref,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn ah_vm_images_resolve_macos_tahoe() {
        let r = resolve("macos-tahoe").expect("macos-tahoe is registered");
        assert_eq!(r.oci_ref, "ghcr.io/agent-harbor/macos-tahoe:latest");
        assert_eq!(r.fetch_tool, FetchTool::Tart);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ah_vm_images_resolve_ubuntu_arm() {
        let r = resolve("ubuntu-arm").expect("ubuntu-arm is registered");
        assert_eq!(r.fetch_tool, FetchTool::Tart);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ah_vm_images_resolve_windows_arm() {
        let r = resolve("windows-arm").expect("windows-arm is registered");
        assert_eq!(r.fetch_tool, FetchTool::Tarball);
        assert_eq!(r.gh_repo, "agent-harbor/ah-vm-image-templates");
        assert!(r.oci_ref.starts_with("ah-windows-arm-"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ah_vm_images_resolve_unknown_returns_none() {
        assert!(resolve("does-not-exist").is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ah_vm_images_fetch_command_uses_tart_for_macos_tahoe() {
        assert_eq!(
            fetch_command("macos-tahoe").as_deref(),
            Some("tart pull ghcr.io/agent-harbor/macos-tahoe:latest"),
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ah_vm_images_fetch_command_uses_gh_release_for_windows_arm() {
        let cmd = fetch_command("windows-arm").expect("windows-arm has a fetch command");
        assert!(
            cmd.starts_with("gh release download --repo agent-harbor/ah-vm-image-templates"),
            "expected gh-release-download prefix, got: {}",
            cmd,
        );
        assert!(cmd.contains("ah-windows-arm-*.tar.zst"));
        assert!(cmd.contains("ah-windows-arm-*.tar.zst.sha256"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ah_vm_images_fetch_command_for_tag_pins_release() {
        let cmd = fetch_command_for_tag("windows-arm", "v0.42.0")
            .expect("windows-arm has a tagged fetch command");
        assert!(cmd.starts_with("gh release download v0.42.0"));
        assert!(cmd.contains("agent-harbor/ah-vm-image-templates"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ah_vm_images_fetch_command_for_tag_only_works_on_tarball() {
        // macos-tahoe is Tart -> None.
        assert!(fetch_command_for_tag("macos-tahoe", "v0.42.0").is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ah_vm_images_list_is_sorted_and_nonempty() {
        let v = list();
        assert!(v.len() >= 7, "expected 7+ entries, got {}", v.len());
        let names: Vec<_> = v.iter().map(|r| r.logical).collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
    }

    // M21: Generic Alpine/Ubuntu ZFS goldens.
    #[test]
    #[serial_test::parallel(env)]
    fn ah_vm_images_resolve_alpine_zfs_x86_64() {
        let r = resolve("alpine-zfs-x86_64").expect("alpine-zfs-x86_64 is registered");
        assert_eq!(r.fetch_tool, FetchTool::GhReleaseDisk);
        assert_eq!(r.gh_repo, "agent-harbor/agent-harbor");
        assert!(r.oci_ref.contains("x86_64"));
        assert!(r.oci_ref.ends_with(".qcow2"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ah_vm_images_resolve_alpine_zfs_aarch64() {
        let r = resolve("alpine-zfs-aarch64").expect("alpine-zfs-aarch64 is registered");
        assert_eq!(r.fetch_tool, FetchTool::GhReleaseDisk);
        assert!(r.oci_ref.contains("aarch64"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ah_vm_images_resolve_ubuntu_zfs_x86_64() {
        let r = resolve("ubuntu-zfs-x86_64").expect("ubuntu-zfs-x86_64 is registered");
        assert_eq!(r.fetch_tool, FetchTool::GhReleaseDisk);
        assert!(r.oci_ref.contains("ubuntu"));
        assert!(r.oci_ref.contains("x86_64"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ah_vm_images_resolve_ubuntu_zfs_aarch64() {
        let r = resolve("ubuntu-zfs-aarch64").expect("ubuntu-zfs-aarch64 is registered");
        assert_eq!(r.fetch_tool, FetchTool::GhReleaseDisk);
        assert!(r.oci_ref.contains("aarch64"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ah_vm_images_fetch_command_uses_gh_release_for_zfs_goldens() {
        for name in [
            "alpine-zfs-x86_64",
            "alpine-zfs-aarch64",
            "ubuntu-zfs-x86_64",
            "ubuntu-zfs-aarch64",
        ] {
            let cmd =
                fetch_command(name).unwrap_or_else(|| panic!("{} missing fetch command", name));
            assert!(
                cmd.starts_with("gh release download --repo agent-harbor/agent-harbor"),
                "{}: unexpected fetch command: {}",
                name,
                cmd
            );
            assert!(cmd.contains(".qcow2"));
            assert!(cmd.contains(".qcow2.sha256"));
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ah_vm_images_fetch_command_for_tag_works_on_gh_release_disk() {
        let cmd = fetch_command_for_tag("alpine-zfs-x86_64", "v0.42.0")
            .expect("alpine-zfs-x86_64 supports tagged fetch");
        assert!(cmd.starts_with("gh release download v0.42.0"));
        assert!(cmd.contains("agent-harbor/agent-harbor"));
        assert!(cmd.contains("ah-alpine-zfs-x86_64-*.qcow2"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ah_vm_images_list_includes_all_four_zfs_goldens() {
        let names: Vec<_> = list().iter().map(|r| r.logical).collect();
        assert!(names.contains(&"alpine-zfs-x86_64"));
        assert!(names.contains(&"alpine-zfs-aarch64"));
        assert!(names.contains(&"ubuntu-zfs-x86_64"));
        assert!(names.contains(&"ubuntu-zfs-aarch64"));
    }
}

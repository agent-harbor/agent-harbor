// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Logical image name -> OCI ref resolution for `ah vm images fetch`.
//!
//! The user-facing CLI (`ah vm images fetch macos-tahoe`) and the
//! VM orchestration crate share this small mapping table so callers
//! never have to spell out the full GHCR path.
//!
//! Each logical name resolves to a (registry-ref, fetch-tool) pair.
//! Today only Tart-fetched images are wired; M19 + M20 will add the
//! Linux ARM and Windows ARM goldens with the same pattern.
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
}

/// Resolved image-fetch coordinates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageRef {
    /// The logical AH name (e.g. `macos-tahoe`).
    pub logical: &'static str,
    /// The full OCI reference (registry/repo:tag).
    pub oci_ref: &'static str,
    /// Which tool fetches it.
    pub fetch_tool: FetchTool,
    /// Short human-readable description (shown by `ah vm images list`).
    pub description: &'static str,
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
            },
        );
        // M19 placeholder — wired here so the registry surface is stable.
        m.insert(
            "ubuntu-arm",
            ImageRef {
                logical: "ubuntu-arm",
                oci_ref: "ghcr.io/agent-harbor/ubuntu-arm:latest",
                fetch_tool: FetchTool::Tart,
                description: "AH-branded Ubuntu 24.04 ARM golden (Apple Silicon, ZFS+Btrfs + ah CLI).",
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
pub fn fetch_command(logical: &str) -> Option<String> {
    let r = resolve(logical)?;
    Some(match r.fetch_tool {
        FetchTool::Tart => format!("tart pull {}", r.oci_ref),
        FetchTool::Docker => format!("docker pull {}", r.oci_ref),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ah_vm_images_resolve_macos_tahoe() {
        let r = resolve("macos-tahoe").expect("macos-tahoe is registered");
        assert_eq!(r.oci_ref, "ghcr.io/agent-harbor/macos-tahoe:latest");
        assert_eq!(r.fetch_tool, FetchTool::Tart);
    }

    #[test]
    fn ah_vm_images_resolve_ubuntu_arm() {
        let r = resolve("ubuntu-arm").expect("ubuntu-arm is registered");
        assert_eq!(r.fetch_tool, FetchTool::Tart);
    }

    #[test]
    fn ah_vm_images_resolve_unknown_returns_none() {
        assert!(resolve("does-not-exist").is_none());
    }

    #[test]
    fn ah_vm_images_fetch_command_uses_tart_for_macos_tahoe() {
        assert_eq!(
            fetch_command("macos-tahoe").as_deref(),
            Some("tart pull ghcr.io/agent-harbor/macos-tahoe:latest"),
        );
    }

    #[test]
    fn ah_vm_images_list_is_sorted_and_nonempty() {
        let v = list();
        assert!(v.len() >= 2);
        let names: Vec<_> = v.iter().map(|r| r.logical).collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
    }
}

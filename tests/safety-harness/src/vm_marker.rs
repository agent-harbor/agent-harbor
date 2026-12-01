// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Layer 1: the test runs inside a disposable machine.
//!
//! `just test-in-vm` (crates/ah-harness-vm, `test_isolation::local_vm`)
//! generates a fresh nonce for every run, writes it as root into
//! [`MARKER_PATH`] inside the guest, and exports the same nonce to the guest
//! test command as [`NONCE_ENV`]. A test proves it is in that guest by finding
//! both and checking they agree:
//!
//! - the marker lives on the guest's `/run` tmpfs, so it does not survive a
//!   reboot and is never part of an image;
//! - it and its directory are owned by root and not writable by the test user
//!   (who is not root, see layer 5), so the test cannot have forged it;
//! - the nonce is per run, so a marker left by a previous run, or an
//!   exported variable copied from a log, does not match;
//! - the kernel reports a hypervisor, so a host where somebody created the
//!   file by hand is still refused unless it is itself a virtual machine.
//!
//! None of these is satisfiable on a bare-metal development host by
//! accident. The checks read only; nothing is ever written here.

use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

/// Where the guest marker lives. Must match
/// `ah_harness_vm::test_isolation::SAFETY_MARKER_PATH` (asserted by a test in
/// that crate).
pub const MARKER_PATH: &str = "/run/ah-test-in-vm/safety-nonce";

/// Environment variable carrying the per-run nonce into the guest test
/// command. Must match `ah_harness_vm::test_isolation::SAFETY_NONCE_ENV`.
pub const NONCE_ENV: &str = "AH_TEST_IN_VM_SAFETY_NONCE";

/// Shortest accepted nonce, in hex digits (128 bits).
pub const MIN_NONCE_HEX_DIGITS: usize = 32;
/// Longest accepted nonce, in hex digits.
pub const MAX_NONCE_HEX_DIGITS: usize = 128;

/// Largest marker file read; a real one is a nonce and a newline.
const MAX_MARKER_BYTES: u64 = 4096;

/// Whether `nonce` has the shape `just test-in-vm` generates: lowercase hex
/// digits, between [`MIN_NONCE_HEX_DIGITS`] and [`MAX_NONCE_HEX_DIGITS`] long.
pub fn is_valid_nonce(nonce: &str) -> bool {
    (MIN_NONCE_HEX_DIGITS..=MAX_NONCE_HEX_DIGITS).contains(&nonce.len())
        && nonce.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Where the hypervisor evidence is read from. Injectable so the decision
/// can be tested positively on a bare-metal host.
#[derive(Debug, Clone)]
pub struct VirtualizationProbe {
    /// `/proc/cpuinfo`: on x86 a guest has the `hypervisor` CPU flag
    /// (CPUID leaf 1, ECX bit 31).
    pub cpuinfo: PathBuf,
    /// `/sys/class/dmi/id`: QEMU/KVM firmware reports itself in
    /// `sys_vendor` / `product_name` (the aarch64 ACPI guests have no CPU flag).
    pub dmi_dir: PathBuf,
    /// `/proc/device-tree/compatible`: QEMU's `virt` board on device-tree boots.
    pub device_tree_compatible: PathBuf,
}

impl Default for VirtualizationProbe {
    fn default() -> Self {
        Self {
            cpuinfo: PathBuf::from("/proc/cpuinfo"),
            dmi_dir: PathBuf::from("/sys/class/dmi/id"),
            device_tree_compatible: PathBuf::from("/proc/device-tree/compatible"),
        }
    }
}

/// DMI vendor/product strings of the hypervisors `just test-in-vm` uses.
const DMI_HYPERVISOR_NAMES: &[&str] = &["QEMU", "KVM"];

impl VirtualizationProbe {
    /// The evidence found, or why there is none.
    pub fn evidence(&self) -> Result<String, String> {
        if let Ok(cpuinfo) = std::fs::read_to_string(&self.cpuinfo) {
            let flagged = cpuinfo.lines().any(|line| {
                let mut parts = line.splitn(2, ':');
                let key = parts.next().unwrap_or("").trim();
                let value = parts.next().unwrap_or("");
                key == "flags" && value.split_whitespace().any(|flag| flag == "hypervisor")
            });
            if flagged {
                return Ok(format!("{}: hypervisor CPU flag", self.cpuinfo.display()));
            }
        }
        for name in ["sys_vendor", "product_name"] {
            let path = self.dmi_dir.join(name);
            if let Ok(value) = std::fs::read_to_string(&path) {
                if DMI_HYPERVISOR_NAMES.iter().any(|h| value.contains(h)) {
                    return Ok(format!("{}: {}", path.display(), value.trim()));
                }
            }
        }
        if let Ok(compatible) = std::fs::read(&self.device_tree_compatible) {
            if compatible.split(|b| *b == 0).any(|entry| entry == b"linux,dummy-virt") {
                return Ok(format!(
                    "{}: linux,dummy-virt",
                    self.device_tree_compatible.display()
                ));
            }
        }
        Err(format!(
            "no hypervisor evidence: no `hypervisor` flag in {}, no QEMU/KVM in {}, no \
             linux,dummy-virt in {}",
            self.cpuinfo.display(),
            self.dmi_dir.display(),
            self.device_tree_compatible.display()
        ))
    }
}

/// What layer 1 checks, and against what.
#[derive(Debug, Clone)]
pub struct VmMarkerSpec {
    /// The marker file.
    pub marker_path: PathBuf,
    /// The nonce the guest test command was given (`None` when unset).
    pub expected_nonce: Option<String>,
    /// The uid that must own the marker and its directory (root in a guest).
    pub required_owner_uid: u32,
    /// Where the hypervisor evidence comes from.
    pub virtualization: VirtualizationProbe,
}

impl VmMarkerSpec {
    /// The production check: [`MARKER_PATH`], the nonce from [`NONCE_ENV`],
    /// owned by root, on a machine with hypervisor evidence.
    pub fn from_environment() -> Self {
        Self {
            marker_path: PathBuf::from(MARKER_PATH),
            expected_nonce: std::env::var(NONCE_ENV).ok(),
            required_owner_uid: 0,
            virtualization: VirtualizationProbe::default(),
        }
    }
}

/// What a passing layer-1 check saw.
#[derive(Debug, Clone)]
pub struct VmMarkerEvidence {
    /// The marker file.
    pub marker_path: PathBuf,
    /// The first 8 hex digits of the nonce (enough to correlate with the
    /// harness log, not enough to replay it).
    pub nonce_prefix: String,
    /// The hypervisor evidence.
    pub virtualization: String,
}

impl VmMarkerEvidence {
    /// Whether the marker checked was the production one ([`MARKER_PATH`]),
    /// which is the only case in which layer 1 is actually in force.
    ///
    /// A stand-in marker ([`crate::fixtures::stand_in_vm_marker`]) passes
    /// every check above for the same reasons the real one does — it writes
    /// its own marker, its own `hypervisor` CPU flag, and is accepted only
    /// because the acting uid is overridden alongside it — so "marker ok"
    /// alone cannot tell the two apart. **Every macOS run is in that case**:
    /// nothing provisions a disposable macOS machine, and the probe's three
    /// sources (`/proc/cpuinfo`, `/sys/class/dmi/id`,
    /// `/proc/device-tree/compatible`) do not exist on it at all.
    pub fn is_production_marker(&self) -> bool {
        self.marker_path == Path::new(MARKER_PATH)
    }

    /// What a log line or an evidence record adds about *which* marker was
    /// checked: nothing for the production one, and an explicit `STANDING
    /// IN` for anything else.
    ///
    /// Layer 1 is the strongest layer here — it is what makes allowing a
    /// destructive command at all defensible — so its absence is the one
    /// that must never read as a pass. An unqualified `marker ok` did: it is
    /// what a macOS run printed, where there is no disposable machine to be
    /// on.
    pub fn standing_in_note(&self) -> String {
        if self.is_production_marker() {
            String::new()
        } else {
            format!(
                " — STANDING IN: not the production marker ({MARKER_PATH}), so this run is NOT \
                 on a disposable machine and layer 1 is NOT in force"
            )
        }
    }
}

/// Describe why `path` could be written by `acting_uid`, if it could. Group
/// and other write bits count regardless of membership; owning the file
/// counts because an owner can always `chmod` it. POSIX ACLs are not
/// consulted: the harness creates the marker without any.
fn writable_by(meta: &std::fs::Metadata, acting_uid: u32) -> Option<String> {
    if meta.uid() == acting_uid {
        return Some(format!("it is owned by the test user (uid {acting_uid})"));
    }
    if meta.mode() & 0o022 != 0 {
        return Some(format!(
            "its mode {:o} grants group or other write",
            meta.mode() & 0o7777
        ));
    }
    None
}

fn check_owned_not_writable(
    path: &Path,
    what: &str,
    expect_dir: bool,
    owner: u32,
    acting_uid: u32,
) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("the {what} {} is missing: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("the {what} {} is a symbolic link", path.display()));
    }
    if expect_dir && !meta.is_dir() {
        return Err(format!("the {what} {} is not a directory", path.display()));
    }
    if !expect_dir && !meta.is_file() {
        return Err(format!(
            "the {what} {} is not a regular file",
            path.display()
        ));
    }
    if meta.uid() != owner {
        return Err(format!(
            "the {what} {} is owned by uid {}, not uid {owner}",
            path.display(),
            meta.uid()
        ));
    }
    if let Some(why) = writable_by(&meta, acting_uid) {
        return Err(format!(
            "the {what} {} is writable by the test user: {why}",
            path.display()
        ));
    }
    Ok(())
}

/// Layer 1. `acting_uid` is the test process's effective uid.
pub fn check_vm_marker(spec: &VmMarkerSpec, acting_uid: u32) -> Result<VmMarkerEvidence, String> {
    let nonce = spec.expected_nonce.as_deref().ok_or_else(|| {
        format!(
            "{NONCE_ENV} is not set: this test runs only inside `just test-in-vm`, which \
             provisions a per-run marker in the guest"
        )
    })?;
    if !is_valid_nonce(nonce) {
        return Err(format!(
            "{NONCE_ENV} is not a {MIN_NONCE_HEX_DIGITS}-{MAX_NONCE_HEX_DIGITS} digit lowercase \
             hex nonce"
        ));
    }
    let parent = spec.marker_path.parent().ok_or_else(|| {
        format!(
            "the marker path {} has no parent",
            spec.marker_path.display()
        )
    })?;
    check_owned_not_writable(
        parent,
        "marker directory",
        true,
        spec.required_owner_uid,
        acting_uid,
    )?;
    check_owned_not_writable(
        &spec.marker_path,
        "marker",
        false,
        spec.required_owner_uid,
        acting_uid,
    )?;
    let meta = std::fs::metadata(&spec.marker_path)
        .map_err(|e| format!("stat {}: {e}", spec.marker_path.display()))?;
    if meta.len() > MAX_MARKER_BYTES {
        return Err(format!(
            "the marker {} is too large",
            spec.marker_path.display()
        ));
    }
    let content = std::fs::read_to_string(&spec.marker_path)
        .map_err(|e| format!("read {}: {e}", spec.marker_path.display()))?;
    if content.trim_end_matches('\n') != nonce {
        return Err(format!(
            "the marker {} does not hold this run's {NONCE_ENV}",
            spec.marker_path.display()
        ));
    }
    let virtualization = spec.virtualization.evidence()?;
    Ok(VmMarkerEvidence {
        marker_path: spec.marker_path.clone(),
        nonce_prefix: nonce[..8].to_string(),
        virtualization,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonce_shape() {
        assert!(is_valid_nonce(&"a".repeat(32)));
        assert!(is_valid_nonce(&"0123456789abcdef".repeat(4)));
        assert!(!is_valid_nonce(&"a".repeat(31)));
        assert!(!is_valid_nonce(&"a".repeat(129)));
        assert!(!is_valid_nonce(&"A".repeat(32)));
        assert!(!is_valid_nonce(&format!("{}g", "a".repeat(31))));
        assert!(!is_valid_nonce(""));
    }

    #[test]
    fn hypervisor_flag_is_found_only_in_the_flags_line() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cpuinfo = dir.path().join("cpuinfo");
        let probe = VirtualizationProbe {
            cpuinfo: cpuinfo.clone(),
            dmi_dir: dir.path().join("dmi"),
            device_tree_compatible: dir.path().join("compatible"),
        };
        std::fs::write(
            &cpuinfo,
            "model name\t: hypervisor-lookalike\nflags\t\t: fpu sse2\n",
        )
        .expect("write");
        assert!(probe.evidence().is_err());
        std::fs::write(&cpuinfo, "flags\t\t: fpu hypervisor sse2\n").expect("write");
        assert!(probe.evidence().is_ok());
    }

    /// The note is empty for the production marker and names the production
    /// path for anything else. Both directions matter: a note that were
    /// always printed would stop meaning anything, and one that were never
    /// printed is the gap it exists to close.
    #[test]
    fn only_the_production_marker_records_no_stand_in_note() {
        let production = VmMarkerEvidence {
            marker_path: PathBuf::from(MARKER_PATH),
            nonce_prefix: "01234567".to_string(),
            virtualization: "a hypervisor".to_string(),
        };
        assert!(production.is_production_marker());
        assert_eq!(production.standing_in_note(), "");

        let stand_in = VmMarkerEvidence {
            marker_path: PathBuf::from("/tmp/somewhere/safety-nonce"),
            ..production
        };
        assert!(!stand_in.is_production_marker());
        let note = stand_in.standing_in_note();
        assert!(note.contains("STANDING IN"), "{note}");
        assert!(note.contains(MARKER_PATH), "{note}");
        assert!(note.contains("NOT in force"), "{note}");
    }
}

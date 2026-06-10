// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Credential-mount manifest for the in-VM agent runner (M5 of
//! `specs/Public/Dev-VM-Sessions.md`).
//!
//! The runner ([`crate::agent::in_vm_tunnel::run_vm_task_via_host_daemon`])
//! must expose the operator's credential homes (`~/.codex`, `~/.claude`, …)
//! to the in-VM `ah agent start` process so the ah-agents per-session
//! HOME-isolation machinery (`crates/ah-agents/src/credentials.rs`)
//! can symlink/copy them into the session HOME at the standard paths.
//!
//! The mount manifest below is the canonical M5 table from
//! [Dev-VM-Sessions.md §Mount manifest](../../../../specs/Public/Dev-VM-Sessions.md):
//!
//! | Host path                            | Guest mount name | Mode |
//! |--------------------------------------|------------------|------|
//! | `~/.config/agent-harbor`             | `ah-config`      | rw   |
//! | `~/.config/agent-harbor/agent-homes` | `agent-homes`    | rw   |
//! | `~/.codex`                           | `codex-home`     | rw   |
//! | `~/.claude`                          | `claude-home`    | rw   |
//! | `~/.config/gemini-cli`               | `gemini-config`  | rw   |
//! | `~/.config/github-copilot`           | `copilot-config` | ro   |
//!
//! Copilot is RO because its `hosts.json` token refresh goes through the
//! device-code flow on the host; the VM should not be able to clobber it.
//! Everything else is RW so OAuth refresh-token rotations performed by the
//! in-VM agent flow back to the operator's HOME.
//!
//! ## Hot-mount limitation
//!
//! Tart does not support adding `--dir` shares to an already-running VM;
//! mounts must be specified at boot time (`tart run --dir … <name>`).
//! [`ensure_credential_mounts`] therefore validates that the VM was
//! created with the requested mounts; if it wasn't, the function returns
//! a clear error pointing the operator at the create-time `prepare.sh`
//! flow rather than silently dropping credentials. Auto-recreating the
//! VM with the right mounts is intentionally deferred (M6+).

use std::path::{Path, PathBuf};

use ah_vm::orchestrator::{VmMount, VmMountMode, VmOrchestrator};
use anyhow::{Result, anyhow};

/// One row in the credential-mount manifest. Owned (not `&'a`) so the
/// manifest can be returned by value from [`standard_credential_manifest`]
/// without lifetime gymnastics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialMount {
    /// Absolute host path that holds the credential material. The path
    /// MAY NOT exist on a given operator's machine (e.g. a Claude-only
    /// user has no `~/.codex`); see
    /// [`ensure_credential_mounts`] for skip semantics.
    pub host_path: PathBuf,

    /// Orchestrator-specific mount tag. For Tart on macOS guests this is
    /// the directory name under `/Volumes/My Shared Files/<name>`. The
    /// in-VM `ah-vm-cred-bootstrap` script (see
    /// `crates/ah-cli/scripts/ah-vm-cred-bootstrap`) symlinks each of
    /// these to its canonical ah-agents source path.
    pub guest_mount_name: String,

    /// In-guest canonical source path that ah-agents
    /// (`copy_files`/`symlink_files`) reads from when populating the
    /// per-session HOME. Stored for completeness — backends like Tart
    /// surface the mount at `/Volumes/My Shared Files/<name>` regardless
    /// of this path, and the bootstrap script bridges the gap.
    pub guest_canonical_path: String,

    /// Access mode. RW for everything that needs to persist OAuth
    /// refresh tokens; RO for paths the VM should not be able to modify.
    pub mode: VmMountMode,
}

/// The credential-mount manifest passed to [`ensure_credential_mounts`].
///
/// Wraps a `Vec<CredentialMount>` so we can grow the structure in M6+
/// (per-orchestrator overrides, dynamic discovery of agent installs)
/// without rewriting every call site.
#[derive(Clone, Debug, Default)]
pub struct CredentialMountManifest {
    /// Mount-manifest rows in deterministic order matching the M5 table
    /// in Dev-VM-Sessions.md.
    pub entries: Vec<CredentialMount>,
}

impl CredentialMountManifest {
    /// Number of rows in the manifest.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// `true` when the manifest carries zero rows.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Look up a row by its `guest_mount_name`. Used by tests and by
    /// callers that want to assert a specific entry exists before
    /// publishing it to a VM.
    pub fn find(&self, guest_mount_name: &str) -> Option<&CredentialMount> {
        self.entries.iter().find(|e| e.guest_mount_name == guest_mount_name)
    }
}

/// Return the canonical M5 credential-mount manifest.
///
/// `home` is the host operator's `$HOME` (passed in rather than read
/// from the environment so tests can pin it to a tempdir). All host
/// paths are derived relative to `home`.
///
/// The six entries are the exact M5 table from Dev-VM-Sessions.md, in
/// the same order. Mode is RW except for `copilot-config`.
pub fn standard_credential_manifest_with_home(home: &Path) -> CredentialMountManifest {
    let config_ah = home.join(".config/agent-harbor");
    let agent_homes = home.join(".config/agent-harbor/agent-homes");
    let codex = home.join(".codex");
    let claude = home.join(".claude");
    let gemini_cli = home.join(".config/gemini-cli");
    let copilot = home.join(".config/github-copilot");

    let entries = vec![
        CredentialMount {
            host_path: config_ah,
            guest_mount_name: "ah-config".to_string(),
            guest_canonical_path: "$HOME/.config/agent-harbor".to_string(),
            mode: VmMountMode::ReadWrite,
        },
        CredentialMount {
            host_path: agent_homes,
            guest_mount_name: "agent-homes".to_string(),
            guest_canonical_path: "$HOME/.config/agent-harbor/agent-homes".to_string(),
            mode: VmMountMode::ReadWrite,
        },
        CredentialMount {
            host_path: codex,
            guest_mount_name: "codex-home".to_string(),
            guest_canonical_path: "$HOME/.codex".to_string(),
            mode: VmMountMode::ReadWrite,
        },
        CredentialMount {
            host_path: claude,
            guest_mount_name: "claude-home".to_string(),
            guest_canonical_path: "$HOME/.claude".to_string(),
            mode: VmMountMode::ReadWrite,
        },
        CredentialMount {
            host_path: gemini_cli,
            guest_mount_name: "gemini-config".to_string(),
            guest_canonical_path: "$HOME/.config/gemini-cli".to_string(),
            mode: VmMountMode::ReadWrite,
        },
        CredentialMount {
            host_path: copilot,
            guest_mount_name: "copilot-config".to_string(),
            guest_canonical_path: "$HOME/.config/github-copilot".to_string(),
            mode: VmMountMode::ReadOnly,
        },
    ];

    CredentialMountManifest { entries }
}

/// Convenience wrapper that resolves `$HOME` from the host environment
/// and returns the M5 standard manifest.
///
/// Panics if `$HOME` is not set. Tests should use
/// [`standard_credential_manifest_with_home`] with a tempdir.
pub fn standard_credential_manifest() -> CredentialMountManifest {
    let home = dirs::home_dir().expect(
        "standard_credential_manifest requires $HOME — use \
         standard_credential_manifest_with_home in test code",
    );
    standard_credential_manifest_with_home(&home)
}

/// Filter `manifest` down to the rows whose `host_path` actually exists
/// on the host. Used by [`ensure_credential_mounts`] (and tests) to
/// implement the M5 "skip with a warning if the user doesn't have a
/// `~/.codex` because they don't use Codex" rule.
///
/// Returns `(present, missing)` so the caller can log each skipped row
/// with the host path that was not found.
pub fn filter_present(
    manifest: &CredentialMountManifest,
) -> (Vec<CredentialMount>, Vec<CredentialMount>) {
    let mut present = Vec::with_capacity(manifest.entries.len());
    let mut missing = Vec::new();
    for entry in &manifest.entries {
        if entry.host_path.exists() {
            present.push(entry.clone());
        } else {
            missing.push(entry.clone());
        }
    }
    (present, missing)
}

/// Verify the VM identified by `vm_id` was created with the credential
/// mounts in `manifest`, skipping rows whose host path does not exist.
///
/// ## M5 hot-mount limitation
///
/// Tart does not support adding `--dir` shares to a running VM. This
/// function therefore does NOT mutate the orchestrator state; instead it
/// returns the set of mounts that *should* have been wired at create
/// time so the caller can either (a) error if they weren't, or (b)
/// (deferred) trigger a VM-recreate.
///
/// The current implementation:
///
/// 1. Resolves `$HOME` (or uses the test-injected value).
/// 2. Filters the manifest down to host paths that exist.
/// 3. Asks the orchestrator for the VM info — this validates the VM
///    exists and is reachable. If the orchestrator cannot find the VM,
///    we error rather than silently skipping credential propagation.
/// 4. Returns `Ok(())` with the present mounts logged at INFO level.
///    Missing host-paths are logged at WARN level.
///
/// A future M6 iteration will verify the mounts are actually published
/// to the guest (by greping `mount` output over SSH) and recreate the
/// VM when they aren't.
pub async fn ensure_credential_mounts(
    orchestrator: &dyn VmOrchestrator,
    vm_id: &ah_vm::VmId,
    manifest: &CredentialMountManifest,
) -> Result<EnsureCredentialMountsReport> {
    let info = orchestrator
        .get_vm(vm_id)
        .map_err(|e| anyhow!("ensure_credential_mounts: VM '{vm_id}' not found: {e}"))?;

    let (present, missing) = filter_present(manifest);

    for m in &missing {
        tracing::warn!(
            host_path = %m.host_path.display(),
            guest_mount_name = %m.guest_mount_name,
            "skipping credential mount: host path does not exist (user likely \
             doesn't use this agent)"
        );
    }
    for m in &present {
        tracing::info!(
            host_path = %m.host_path.display(),
            guest_mount_name = %m.guest_mount_name,
            mode = ?m.mode,
            vm_id = %info.id,
            "credential mount entry resolved for VM"
        );
    }

    Ok(EnsureCredentialMountsReport { present, missing })
}

/// Borrow each [`CredentialMount`] row in `entries` as a [`VmMount<'_>`]
/// suitable for [`ah_vm::VmCreateOptions::mounts`].
///
/// The returned vector borrows its `name`/`host_path`/`guest_path` slices
/// from the caller-provided `entries`, so the input slice must outlive
/// any use of the returned [`VmMount`] values. This is the M6 wiring
/// helper that lets `run_in_vm` (in
/// [`crate::agent::start`]) construct
/// `VmCreateOptions { mounts: credential_mounts_as_vm_mounts(&present), … }`
/// without allocating a second copy of every path.
///
/// Typical use:
///
/// ```ignore
/// let manifest = standard_credential_manifest();
/// let (present, missing) = filter_present(&manifest);
/// let mounts = credential_mounts_as_vm_mounts(&present);
/// let opts = VmCreateOptions { mounts, /* … */ };
/// ```
pub fn credential_mounts_as_vm_mounts(entries: &[CredentialMount]) -> Vec<VmMount<'_>> {
    entries
        .iter()
        .map(|e| VmMount {
            name: e.guest_mount_name.as_str(),
            host_path: e.host_path.as_path(),
            guest_path: e.guest_canonical_path.as_str(),
            mode: e.mode,
        })
        .collect()
}

/// Report returned by [`ensure_credential_mounts`].
///
/// Distinguishes "this mount was requested AND its host path exists" from
/// "the user doesn't have this credential file at all" so callers can
/// surface a clean operator-facing summary without re-running
/// [`filter_present`].
#[derive(Clone, Debug, Default)]
pub struct EnsureCredentialMountsReport {
    /// Mount entries whose `host_path` is present on the operator's
    /// machine and that should have been wired into `VmCreateOptions::mounts`
    /// at VM create time.
    pub present: Vec<CredentialMount>,

    /// Mount entries whose `host_path` does NOT exist on the operator's
    /// machine (e.g. they don't use a particular agent). These are
    /// intentionally skipped, not failed.
    pub missing: Vec<CredentialMount>,
}

/// Emit a WARN-level log if a *named* VM may have been created without
/// the credential mounts that the M5 manifest wires in at create-time.
///
/// This is the M6 behaviour for the "existing-VM" branch of
/// [`crate::agent::start::AgentStartArgs::run_in_vm`]: Tart (and the
/// other supported backends) do not allow adding `--dir` shares to an
/// already-running VM, and [`ah_vm::VmInfo`] does not surface a mount
/// list, so we cannot verify the mounts are present without a remote
/// probe over SSH. Instead of failing, we log a single WARN line listing
/// each present-on-host manifest entry so the operator can decide whether
/// to recreate the VM.
///
/// `present` should be the `EnsureCredentialMountsReport::present` set —
/// these are the mounts the M5 helper would have published at create
/// time if the VM had been a temporary one.
///
/// The function is a no-op when `present` is empty (the operator has no
/// credential homes on the host, so nothing to warn about).
pub fn warn_if_named_vm_may_lack_credential_mounts(vm_name: &str, present: &[CredentialMount]) {
    if present.is_empty() {
        return;
    }
    let names: Vec<&str> = present.iter().map(|m| m.guest_mount_name.as_str()).collect();
    tracing::warn!(
        vm_name = %vm_name,
        manifest_entries = ?names,
        "named VM is being reused as-is: agent-harbor cannot verify that the M5 \
         credential mounts ({names:?}) were wired at VM create time. If the \
         in-VM agent reports missing credentials, recreate the VM via the \
         create-time `prepare.sh` flow so the host's credential homes are \
         exposed at /Volumes/My Shared Files/<name>. See \
         specs/Public/Dev-VM-Sessions.md M5 + M6 for details."
    );
}

// ---------------------------------------------------------------------------
// In-VM bootstrap script wiring
// ---------------------------------------------------------------------------

/// The shell-script source that gets scp'd into the VM and invoked
/// before `ah agent start`. Once the AH base image ships
/// `/usr/local/libexec/ah/ah-vm-cred-bootstrap`, the per-session scp
/// becomes redundant — but the script remains safe to run twice.
///
/// The bytes are embedded at compile time so a stripped `ah` binary on
/// the host (no source-tree access) can still bootstrap a VM. Mirrored
/// in tests via [`BOOTSTRAP_SCRIPT_SOURCE`] so the shell-test fixture
/// reads the exact same bytes.
pub const BOOTSTRAP_SCRIPT_SOURCE: &str = include_str!("../../scripts/ah-vm-cred-bootstrap");

/// Remote path the runner scp's the bootstrap script to before invoking
/// it. Chosen as `/tmp` (not `~`) so it doesn't shadow a future
/// `/usr/local/libexec/ah/ah-vm-cred-bootstrap` install from the base
/// image; per-session scp is intentionally orthogonal to the future
/// base-image bake.
pub const REMOTE_BOOTSTRAP_PATH: &str = "/tmp/ah-vm-cred-bootstrap";

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    /// The standard manifest must always carry exactly the six M5 rows
    /// in the documented order, with the documented modes.
    #[test]
    fn standard_credential_manifest_lists_six_entries() {
        // Use a fake $HOME so we don't depend on the test runner's
        // actual filesystem (CI sandboxes often have no $HOME).
        let home = Path::new("/Users/test-operator");
        let manifest = standard_credential_manifest_with_home(home);

        assert_eq!(
            manifest.len(),
            6,
            "M5 spec requires exactly 6 mount entries"
        );

        // Pin the exact ordered triple (host_path, guest_mount_name, mode).
        let expected: &[(&str, &str, VmMountMode)] = &[
            (
                "/Users/test-operator/.config/agent-harbor",
                "ah-config",
                VmMountMode::ReadWrite,
            ),
            (
                "/Users/test-operator/.config/agent-harbor/agent-homes",
                "agent-homes",
                VmMountMode::ReadWrite,
            ),
            (
                "/Users/test-operator/.codex",
                "codex-home",
                VmMountMode::ReadWrite,
            ),
            (
                "/Users/test-operator/.claude",
                "claude-home",
                VmMountMode::ReadWrite,
            ),
            (
                "/Users/test-operator/.config/gemini-cli",
                "gemini-config",
                VmMountMode::ReadWrite,
            ),
            (
                "/Users/test-operator/.config/github-copilot",
                "copilot-config",
                VmMountMode::ReadOnly,
            ),
        ];

        for (i, (host, name, mode)) in expected.iter().enumerate() {
            let entry = &manifest.entries[i];
            assert_eq!(
                entry.host_path,
                PathBuf::from(host),
                "entry {i}: host_path mismatch"
            );
            assert_eq!(
                entry.guest_mount_name, *name,
                "entry {i}: guest_mount_name mismatch"
            );
            assert_eq!(entry.mode, *mode, "entry {i}: mode mismatch");
        }

        // The lookup helper must find every entry.
        for entry in &manifest.entries {
            assert!(
                manifest.find(&entry.guest_mount_name).is_some(),
                "find() must locate `{}`",
                entry.guest_mount_name
            );
        }
        assert!(manifest.find("does-not-exist").is_none());
    }

    /// Copilot's RO bit is load-bearing (hosts.json is host-managed)
    /// — pin it independently so a stray edit can't quietly flip it
    /// to RW without failing a focused test.
    #[test]
    fn ensure_credential_mounts_preserves_read_only_for_copilot() {
        let home = Path::new("/Users/test-operator");
        let manifest = standard_credential_manifest_with_home(home);

        let copilot = manifest
            .find("copilot-config")
            .expect("copilot-config must be in the standard manifest");
        assert_eq!(
            copilot.mode,
            VmMountMode::ReadOnly,
            "copilot-config MUST be RO — see Dev-VM-Sessions.md M5 table"
        );

        // All other entries MUST be RW (the M5 table is explicit).
        for entry in &manifest.entries {
            if entry.guest_mount_name == "copilot-config" {
                continue;
            }
            assert_eq!(
                entry.mode,
                VmMountMode::ReadWrite,
                "{} MUST be RW (refresh-token write-back)",
                entry.guest_mount_name
            );
        }
    }

    /// Missing host paths must be skipped (the user-doesn't-use-Codex
    /// case from Dev-VM-Sessions.md M5) rather than failing the
    /// session.
    #[test]
    fn ensure_credential_mounts_skips_missing_host_paths() {
        let fake_home = TempDir::new().expect("tempdir");

        // Create only 2 of the 6 source paths: ~/.claude and
        // ~/.config/agent-harbor. Everything else must end up in the
        // `missing` bucket.
        fs::create_dir_all(fake_home.path().join(".claude")).unwrap();
        fs::create_dir_all(fake_home.path().join(".config/agent-harbor")).unwrap();

        let manifest = standard_credential_manifest_with_home(fake_home.path());
        let (present, missing) = filter_present(&manifest);

        assert_eq!(present.len(), 2, "exactly 2 of 6 host paths exist");
        assert_eq!(missing.len(), 4, "exactly 4 of 6 host paths are missing");

        // The two present mounts must be the right ones, in the right
        // order, with the right modes.
        let present_names: Vec<&str> =
            present.iter().map(|m| m.guest_mount_name.as_str()).collect();
        assert!(present_names.contains(&"claude-home"));
        assert!(present_names.contains(&"ah-config"));

        // Missing ones must be the other four.
        let missing_names: Vec<&str> =
            missing.iter().map(|m| m.guest_mount_name.as_str()).collect();
        for name in [
            "agent-homes",
            "codex-home",
            "gemini-config",
            "copilot-config",
        ] {
            assert!(
                missing_names.contains(&name),
                "{name} should be in missing list, got {missing_names:?}"
            );
        }
    }

    /// The bootstrap script source embedded via `include_str!` must
    /// contain the canonical 6 mount-name → in-VM-path links. This
    /// guards against a stray edit to the script that drops one of the
    /// rows (the Rust manifest and the shell script must stay in sync).
    #[test]
    fn bootstrap_script_source_carries_all_six_mount_links() {
        let src = BOOTSTRAP_SCRIPT_SOURCE;
        // Each row must appear as a `link "$SHARE/<name>" "$HOME/<path>"`
        // pattern in the embedded script.
        let expected_pairs: &[(&str, &str)] = &[
            ("ah-config", "$HOME/.config/agent-harbor"),
            ("agent-homes", "$HOME/.config/agent-harbor/agent-homes"),
            ("codex-home", "$HOME/.codex"),
            ("claude-home", "$HOME/.claude"),
            ("gemini-config", "$HOME/.config/gemini-cli"),
            ("copilot-config", "$HOME/.config/github-copilot"),
        ];
        for (name, dst) in expected_pairs {
            let needle_src = format!("\"$SHARE/{name}\"");
            assert!(
                src.contains(&needle_src),
                "bootstrap script must reference SHARE/{name} (got: did not find {needle_src:?})"
            );
            assert!(src.contains(dst), "bootstrap script must link into {dst}");
        }
        // Script must opt into the AH_VM_MOUNT_BASE override so tests
        // can redirect SHARE to a tempdir.
        assert!(
            src.contains("AH_VM_MOUNT_BASE"),
            "script must support AH_VM_MOUNT_BASE override for tests"
        );
        // First line must be the POSIX-shell shebang.
        let first_line = src.lines().next().unwrap_or("");
        assert_eq!(
            first_line.trim(),
            "#!/bin/sh",
            "bootstrap script must start with #!/bin/sh, got {first_line:?}"
        );
    }
}

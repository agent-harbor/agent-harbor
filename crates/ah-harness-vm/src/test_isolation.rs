// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test-isolation harness mode (M35 of the Multi-OS VM Automation Campaign).
//!
//! This module extends [`crate`]'s base VM lifecycle with a "test-isolation
//! mode" that orchestrates the full clone-golden → sync-source → exec-tests
//! → collect-results → tear-down loop required to run the Agent Harbor test
//! suite *inside* a VM rather than on the host.
//!
//! # Why this exists
//!
//! Running `just test-all` on the macOS host hangs the machine — heavy
//! parallel cargo builds, FUSE-heavy AgentHarborFS tests, and electron e2e load
//! collectively exhaust the host's resources. The campaign-level fix is to
//! never run the suite on the host: instead, start a local guest VM recipe,
//! copy the host's working copy into it over an SSH transport that does not
//! expose a writable host mount, exec the test command, pull JUnit XML back
//! over SSH, and tear the guest down.
//!
//! This module is the Rust-library half of that workflow. The Justfile
//! target `just test-in-vm` (M36) is the user-facing entry point and
//! invokes this module via the `ah-harness-vm` binary.
//!
//! # Safety guard — the core contract
//!
//! [`TestIsolationPlan::validate`] *refuses to proceed* if the host's
//! filesystem is mounted *writeable* in the guest. The whole point of the
//! test-isolation mode is that the guest's filesystem is decoupled from
//! the host's — a writeable host-fs mount would mean the "isolation" is
//! illusory and a runaway test could damage host state. The validator
//! also enforces the M34 resource caps as a ceiling: the harness can
//! tighten them per-run but *never* lift them above the per-host
//! parameter defaults.
//!
//! # Lifecycle stages
//!
//! Each stage is a [`TestIsolationStage`] variant so [`VmLifecycleHooks`]
//! implementations (the real VM driver, the mock harness used in unit tests)
//! can observe + intercept transitions without coupling to a concrete VM
//! backend. The orchestrator is intentionally backend-agnostic: it consumes a
//! [`VmLifecycleHooks`] trait object so the same code drives local QEMU
//! recipes on Linux and an in-memory [`MockLifecycle`] in tests.
//!
//! # Result aggregation
//!
//! [`TestIsolationOutcome::summary`] surfaces the [`TestRunSummary`]
//! parsed from the cargo-test JSON the guest produces + the JUnit XML
//! file path that was pulled back via the sync channel. The Justfile
//! wrapper feeds the JUnit XML into the existing AH `just test-results`
//! consumers — output is byte-identical with a local invocation from the
//! CI's POV.
//!
//! # Module structure
//!
//! - [`TestIsolationConfig`] — caller-supplied parameters (which crate to
//!   run, where the source tree lives on the host, optional cap overrides).
//! - [`TestIsolationPlan`] — internal representation post-validation.
//! - [`TestIsolationStage`] — enumeration of the lifecycle phases.
//! - [`VmLifecycleHooks`] — trait every backend implements (Tart, libvirt,
//!   mock).
//! - [`run_test_isolation`] — top-level entry point used by the binary +
//!   the Justfile target.
//!
//! See the campaign milestone file for the full design rationale:
//! `metacraft/reprobuild-specs/Multi-OS-VM-Automation-Campaign.milestones.org`,
//! milestone **M35**.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::time::Duration;

use thiserror::Error;
use tokio::process::Command;
use tracing::{debug, info, warn};

/// Hard upper bound on resources the harness will request from a VM
/// backend, regardless of caller-supplied overrides.
///
/// CPU and RAM mirror the M34 base image. Disk is different by design: the
/// reusable image remains a sparse 160 GiB layer, while each full-suite run
/// receives a bounded 320 GiB sparse overlay. This keeps the cached layer
/// compact without retaining the 160 GiB runtime ceiling that exhausted the
/// guest during the 2026-08-01 clean Rust build.
///
/// The M37 host-starvation guard tightens these on a per-host-class
/// basis via the per-host parameter files (laptop / workstation /
/// server). M35's contract is the *upper* bound: callers may request
/// less, never more.
pub const M34_MAX_VCPUS: u32 = 8;

/// Maximum guest RAM in mebibytes that [`ResourceCaps`] will accept.
///
/// 16 GiB = 16384 MiB. Matches the [`M34_MAX_VCPUS`] rationale.
pub const M34_MAX_RAM_MIB: u32 = 16 * 1024;

/// Maximum guest disk in gibibytes that [`ResourceCaps`] will accept.
pub const M34_MAX_DISK_GIB: u32 = 320;

/// Workstation default virtual disk size for a full-suite run.
pub const M34_DEFAULT_DISK_GIB: u32 = 320;

/// Virtual size of the reusable VM image layer before a per-run overlay.
pub const M34_BASE_IMAGE_DISK_GIB: u32 = 160;

/// Smallest supported virtual disk for the complete AH test suite.
///
/// The former 160 GiB profile reached 100% after the clean Rust compilation,
/// before Yarn could initialize. The 320 GiB profile is deliberately bounded
/// and leaves enough room for the platform and WebUI phases plus diagnostics.
pub const FULL_SUITE_MIN_DISK_GIB: u32 = 320;

/// Minimum formatted root-filesystem size accepted by the in-guest preflight.
/// Filesystem metadata means a 320 GiB block device exposes slightly less than
/// 320 GiB through `df`.
pub const FULL_SUITE_MIN_TOTAL_GIB: u64 = 300;

/// Minimum free root-filesystem capacity before expensive compilation begins.
pub const FULL_SUITE_MIN_FREE_GIB: u64 = 240;

/// Expected physical growth of a clean full-suite qcow2 overlay.
///
/// The failed 160 GiB run demonstrated that the workload can consume that
/// complete writable budget; another 64 GiB covers the platform/WebUI phases
/// and diagnostics. This conservative envelope is intentionally lower than the
/// virtual ceiling: qcow2 is sparse, and the host guard budgets projected
/// writes rather than reserving the complete virtual address space.
pub const FULL_SUITE_EXPECTED_HOST_GROWTH_GIB: u64 = 224;

/// Host capacity retained after the expected qcow2 growth.
pub const HOST_STORAGE_RESERVE_GIB: u64 = 64;

const GIB: u64 = 1024 * 1024 * 1024;

/// Root-owned file in the guest holding this run's safety nonce.
///
/// Layer 1 ("disposable machine") of `specs/Agent-Safety-Prompts.md`
/// § Testing: a test that may issue destructive-shaped commands proves it
/// runs in the throwaway guest by finding this file, owned by root and not
/// writable by the test user, holding the nonce exported as
/// [`SAFETY_NONCE_ENV`]. The guest's `/run` is a tmpfs, so the marker never
/// outlives the boot. `tests/safety-harness` reads both; its constants must
/// equal these (asserted in this crate's tests).
pub const SAFETY_MARKER_PATH: &str = "/run/ah-test-in-vm/safety-nonce";

/// Environment variable carrying the per-run safety nonce into the guest
/// test command.
pub const SAFETY_NONCE_ENV: &str = "AH_TEST_IN_VM_SAFETY_NONCE";

/// Environment variable listing, colon-separated, the extra Nix store paths
/// copied into the guest with [`TestIsolationConfig::guest_closures`], so a
/// test can find a pinned tool (a specific Claude Code release) there.
pub const GUEST_CLOSURES_ENV: &str = "AH_TEST_IN_VM_GUEST_CLOSURES";

/// Shortest accepted safety nonce, in lowercase hex digits (128 bits).
pub const SAFETY_NONCE_MIN_HEX_DIGITS: usize = 32;
/// Longest accepted safety nonce, in lowercase hex digits.
pub const SAFETY_NONCE_MAX_HEX_DIGITS: usize = 128;

/// Whether `nonce` is a valid safety nonce: lowercase hex digits, between
/// [`SAFETY_NONCE_MIN_HEX_DIGITS`] and [`SAFETY_NONCE_MAX_HEX_DIGITS`] long.
/// The shape also makes it safe to place in a shell script unquoted.
pub fn is_valid_safety_nonce(nonce: &str) -> bool {
    (SAFETY_NONCE_MIN_HEX_DIGITS..=SAFETY_NONCE_MAX_HEX_DIGITS).contains(&nonce.len())
        && nonce.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A fresh 256-bit safety nonce (two random v4 UUIDs, 64 hex digits).
pub fn generate_safety_nonce() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// How the host's filesystem (the AH working copy on the host running
/// the harness) is exposed to the guest VM.
///
/// The variants are an *exhaustive* tri-state because every code path
/// that touches host-VM file flow has to commit to one of them — the
/// safety guard in [`TestIsolationPlan::validate`] keys off this enum,
/// and a missing case would be a silent way to bypass the
/// host-writable-fs refusal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostFsExposure {
    /// No host filesystem is visible inside the guest. The legacy variant name
    /// predates the production local-QEMU driver, which materializes a one-way
    /// archive containing only VCS-tracked files and their current dirty
    /// contents at `/home/agent/agent-harbor`.
    ///
    /// The guest can see the copied source but cannot mutate the host copy:
    /// there is no shared mount and the production transfer has no guest-to-host
    /// writeback path.
    MutagenOnly,
    /// Host directory is bind-mounted (or virtio-fs / 9p / NFS /
    /// `tart mount`'d) into the guest read-only. Some debugging
    /// workflows benefit from this; the safety guard *accepts* this
    /// mode because read-only mounts cannot exfiltrate test failures
    /// back to the host's working tree.
    SharedReadOnly {
        /// The host path the guest sees.
        host_path: PathBuf,
        /// The mount point inside the guest.
        guest_path: PathBuf,
    },
    /// Host directory is shared writable into the guest. **The safety
    /// guard refuses this mode.** A runaway FUSE test, an
    /// over-aggressive `cargo clean`, or a panicked AgentHarborFS daemon
    /// could corrupt the host's working copy. There is no scenario
    /// inside the M35 contract that requires this; the harness
    /// terminates with [`TestIsolationError::HostFsWritable`] before
    /// spawning the VM.
    SharedWritable {
        /// The host path the guest sees.
        host_path: PathBuf,
        /// The mount point inside the guest.
        guest_path: PathBuf,
    },
}

impl HostFsExposure {
    /// Returns `true` when the variant is the safety-violating writable
    /// case. Centralised here so call sites don't pattern-match on the
    /// variant name (which would skip the silent-bypass case if we ever
    /// added a fourth variant — the *correct* failure mode for a new
    /// variant is `is_writable_host_fs() == true` until reviewed).
    pub fn is_writable_host_fs(&self) -> bool {
        matches!(self, HostFsExposure::SharedWritable { .. })
    }
}

/// Per-run resource cap selection. All fields are *requests*; the
/// validator clamps them to the M34 ceiling and the per-host parameter
/// floor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceCaps {
    /// Number of vCPUs the harness will request from the VM backend.
    pub vcpus: u32,
    /// RAM in mebibytes.
    pub ram_mib: u32,
    /// Disk in gibibytes.
    pub disk_gib: u32,
}

impl Default for ResourceCaps {
    fn default() -> Self {
        Self {
            vcpus: M34_MAX_VCPUS,
            ram_mib: M34_MAX_RAM_MIB,
            disk_gib: M34_DEFAULT_DISK_GIB,
        }
    }
}

impl ResourceCaps {
    /// Construct a tightened cap profile (used by M37's per-host-class
    /// presets). Caller-supplied values that exceed the M34 ceiling are
    /// rejected via [`TestIsolationError::ResourceCapsExceeded`] when
    /// the resulting [`TestIsolationPlan`] is validated; we don't
    /// silently clamp because a silently-clamped value would mislead
    /// the operator about how the run was actually scheduled.
    pub fn new(vcpus: u32, ram_mib: u32, disk_gib: u32) -> Self {
        Self {
            vcpus,
            ram_mib,
            disk_gib,
        }
    }
}

/// Host-side physical-storage budget for one sparse VM run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostStorageBudget {
    /// Physical growth expected from the writable qcow2 layers.
    pub expected_growth_bytes: u64,
    /// Free capacity that must remain available to the host.
    pub reserve_bytes: u64,
}

impl HostStorageBudget {
    /// Total free bytes required before VM preparation starts.
    pub fn required_available_bytes(self) -> u64 {
        self.expected_growth_bytes.saturating_add(self.reserve_bytes)
    }
}

/// Host free-space refusal returned before a VM package is built or launched.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[error(
    "insufficient host storage for sparse test VM: available={available_bytes} bytes, required={required_bytes} bytes (expected qcow2 growth={expected_growth_bytes} bytes plus host reserve={reserve_bytes} bytes)"
)]
pub struct HostStorageCapacityError {
    /// Free bytes reported by the filesystem that will hold writable layers.
    pub available_bytes: u64,
    /// Total required bytes.
    pub required_bytes: u64,
    /// Expected physical qcow2 growth component.
    pub expected_growth_bytes: u64,
    /// Host reserve component.
    pub reserve_bytes: u64,
}

/// Capacity thresholds checked inside the guest before compilation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestCapacityRequirement {
    /// Minimum formatted root-filesystem size.
    pub min_total_bytes: u64,
    /// Minimum free bytes on the root filesystem.
    pub min_free_bytes: u64,
}

/// In-guest capacity refusal produced by the testable boundary validator.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[error(
    "guest capacity preflight failed: total={total_bytes} bytes (minimum {min_total_bytes}), free={free_bytes} bytes (minimum {min_free_bytes})"
)]
pub struct GuestCapacityError {
    /// Formatted root-filesystem bytes reported by `df`.
    pub total_bytes: u64,
    /// Free root-filesystem bytes reported by `df`.
    pub free_bytes: u64,
    /// Required formatted size.
    pub min_total_bytes: u64,
    /// Required free capacity.
    pub min_free_bytes: u64,
}

/// Return the host physical-storage budget for a test-isolation config.
///
/// A focused package run scales the expected write budget down with its
/// requested virtual disk. A full workspace run uses the measured workstation
/// high-water budget while retaining a fixed host reserve.
pub fn host_storage_budget(config: &TestIsolationConfig) -> HostStorageBudget {
    let expected_growth_gib = if config.crate_selector.is_none() {
        FULL_SUITE_EXPECTED_HOST_GROWTH_GIB
    } else {
        u64::from(config.caps.disk_gib)
            .saturating_sub(u64::from(M34_BASE_IMAGE_DISK_GIB))
            .clamp(16, 64)
    };
    HostStorageBudget {
        expected_growth_bytes: expected_growth_gib.saturating_mul(GIB),
        reserve_bytes: HOST_STORAGE_RESERVE_GIB.saturating_mul(GIB),
    }
}

/// Validate host free bytes against a physical-growth budget.
pub fn validate_host_storage_available(
    available_bytes: u64,
    budget: HostStorageBudget,
) -> Result<(), HostStorageCapacityError> {
    let required_bytes = budget.required_available_bytes();
    if available_bytes < required_bytes {
        return Err(HostStorageCapacityError {
            available_bytes,
            required_bytes,
            expected_growth_bytes: budget.expected_growth_bytes,
            reserve_bytes: budget.reserve_bytes,
        });
    }
    Ok(())
}

/// Return the guest filesystem thresholds for a test-isolation config.
pub fn guest_capacity_requirement(config: &TestIsolationConfig) -> GuestCapacityRequirement {
    if config.crate_selector.is_none() {
        GuestCapacityRequirement {
            min_total_bytes: FULL_SUITE_MIN_TOTAL_GIB.saturating_mul(GIB),
            min_free_bytes: FULL_SUITE_MIN_FREE_GIB.saturating_mul(GIB),
        }
    } else {
        GuestCapacityRequirement {
            min_total_bytes: 140_u64.saturating_mul(GIB),
            min_free_bytes: 24_u64.saturating_mul(GIB),
        }
    }
}

/// Validate an in-guest `df` observation against the selected profile.
pub fn validate_guest_capacity(
    total_bytes: u64,
    free_bytes: u64,
    requirement: GuestCapacityRequirement,
) -> Result<(), GuestCapacityError> {
    if total_bytes < requirement.min_total_bytes || free_bytes < requirement.min_free_bytes {
        return Err(GuestCapacityError {
            total_bytes,
            free_bytes,
            min_total_bytes: requirement.min_total_bytes,
            min_free_bytes: requirement.min_free_bytes,
        });
    }
    Ok(())
}

/// Caller-supplied configuration for a test-isolation run.
///
/// The Justfile target `just test-in-vm <crate>` constructs this from
/// the CLI args and then delegates to [`run_test_isolation`].
#[derive(Clone, Debug)]
pub struct TestIsolationConfig {
    /// Name of the cloned VM (per-invocation; the golden image stays
    /// pristine). Defaults to `ah-test-<pid>` if `None`.
    pub vm_name: Option<String>,
    /// Path to the host's working copy of `agent-harbor`. This is the source
    /// root for the tracked-file archive and must be an existing directory.
    pub host_workspace: PathBuf,
    /// Path inside the guest where the workspace is materialised.
    /// Defaults to `/home/agent/agent-harbor` (the M34 image's `agent`
    /// account's home).
    pub guest_workspace: PathBuf,
    /// Cargo test selector — `Some("agentharborfs")` runs one crate; `None`
    /// runs the Rust workspace through `cargo nextest` inside the guest.
    pub crate_selector: Option<String>,
    /// Additional `cargo nextest run` arguments supplied after the CLI's `--`
    /// separator. Each element remains a distinct argv item through Just, the
    /// harness, SSH shell quoting, and the guest process.
    pub nextest_args: Vec<String>,
    /// JUnit XML output path inside the guest. The harness fetches this
    /// back to [`Self::host_junit_output`] after the test command
    /// returns.
    pub guest_junit_path: PathBuf,
    /// Host destination for the fetched JUnit XML.
    pub host_junit_output: PathBuf,
    /// Per-run resource caps (validated against [`M34_MAX_VCPUS`] etc.).
    pub caps: ResourceCaps,
    /// How the host filesystem is exposed to the guest. **Set to
    /// [`HostFsExposure::MutagenOnly`] unless you know exactly what
    /// you're doing**; this legacy-named mode is the isolated source-copy
    /// path, and the safety guard refuses
    /// [`HostFsExposure::SharedWritable`] outright.
    pub host_fs: HostFsExposure,
    /// Per-stage timeouts. Zero means "use the [`Self::default_timeout`]
    /// for every stage".
    pub stage_timeouts: BTreeMap<TestIsolationStage, Duration>,
    /// Fallback timeout when [`Self::stage_timeouts`] has no entry for
    /// a given stage. The default is 30 minutes, which is enough for a
    /// cold-cache `cargo nextest run --workspace` inside the M34 guest
    /// on an M-series host.
    pub default_timeout: Duration,
    /// The per-run nonce written to [`SAFETY_MARKER_PATH`] in the guest and
    /// exported as [`SAFETY_NONCE_ENV`] (safety-prompt test layer 1). A
    /// fresh random one by default.
    pub safety_nonce: String,
    /// Extra Nix store paths whose closures are copied into the guest store
    /// before the tests run (for example a pinned Claude Code release). Each
    /// must be an existing `/nix/store/...` path on the host.
    pub guest_closures: Vec<PathBuf>,
    /// Files or directories to copy back from the guest after the tests
    /// (captured screens, evidence). Relative paths are relative to
    /// [`Self::guest_workspace`]. Each lands at
    /// `<host artifacts dir>/<vm name>/<file name>`; a missing one is
    /// reported, not fatal.
    pub guest_artifacts: Vec<PathBuf>,
    /// Host directory for [`Self::guest_artifacts`]; defaults to
    /// `artifacts/` next to [`Self::host_junit_output`].
    pub host_artifacts_dir: Option<PathBuf>,
}

impl TestIsolationConfig {
    /// Build a config with the safe defaults: isolated tracked-source copy,
    /// max M34 caps, 30-minute fallback timeout, no per-stage overrides.
    pub fn new(host_workspace: impl Into<PathBuf>) -> Self {
        Self {
            vm_name: None,
            host_workspace: host_workspace.into(),
            guest_workspace: PathBuf::from("/home/agent/agent-harbor"),
            crate_selector: None,
            nextest_args: Vec::new(),
            guest_junit_path: PathBuf::from(
                "/home/agent/agent-harbor/target/nextest/default/junit.xml",
            ),
            host_junit_output: PathBuf::from("target/nextest/test-in-vm/junit.xml"),
            caps: ResourceCaps::default(),
            host_fs: HostFsExposure::MutagenOnly,
            stage_timeouts: BTreeMap::new(),
            default_timeout: Duration::from_secs(30 * 60),
            safety_nonce: generate_safety_nonce(),
            guest_closures: Vec::new(),
            guest_artifacts: Vec::new(),
            host_artifacts_dir: None,
        }
    }

    /// Where collected guest artifacts go on the host.
    pub fn artifacts_dir(&self) -> PathBuf {
        self.host_artifacts_dir.clone().unwrap_or_else(|| {
            self.host_junit_output
                .parent()
                .map(|parent| parent.join("artifacts"))
                .unwrap_or_else(|| PathBuf::from("artifacts"))
        })
    }

    /// The guest path of an artifact (relative ones resolve against the
    /// guest workspace).
    pub fn guest_artifact_path(&self, artifact: &std::path::Path) -> PathBuf {
        if artifact.is_absolute() {
            artifact.to_path_buf()
        } else {
            self.guest_workspace.join(artifact)
        }
    }

    /// Convenience builder: narrow the run to a single crate.
    pub fn with_crate(mut self, crate_name: impl Into<String>) -> Self {
        self.crate_selector = Some(crate_name.into());
        self
    }

    /// Set structured arguments for `cargo nextest run` in the guest.
    pub fn with_nextest_args<I, S>(mut self, arguments: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.nextest_args = arguments.into_iter().map(Into::into).collect();
        self
    }

    /// Convenience builder: tighten resource caps.
    pub fn with_caps(mut self, caps: ResourceCaps) -> Self {
        self.caps = caps;
        self
    }

    /// Compute the test command line the guest will execute. The guest is
    /// expected to have `cargo-nextest` + the AH devshell available on `$PATH`
    /// (the M34 image guarantees this), and the copied workspace supplies the
    /// shared resource-guard wrapper.
    ///
    /// The output is intentionally a `Vec<String>` so the guest-side SSH
    /// wrapper can shell-encode each argv element independently instead of
    /// joining and re-splitting caller input. This also keeps the surface
    /// testable on the host without spawning a VM.
    pub fn guest_test_command(&self) -> Vec<String> {
        let mut cmd = vec![
            "scripts/run-test-suite.sh".to_string(),
            "cargo".to_string(),
            "nextest".to_string(),
            "run".to_string(),
            "--message-format".to_string(),
            "libtest-json".to_string(),
        ];
        match &self.crate_selector {
            Some(crate_name) => {
                cmd.push("-p".to_string());
                cmd.push(crate_name.clone());
            }
            None => {
                cmd.push("--workspace".to_string());
            }
        }
        cmd.extend(self.nextest_args.iter().cloned());
        cmd
    }
}

/// Successive lifecycle stages of a test-isolation run.
///
/// Mapped one-to-one to the M35 deliverable list: "clone golden →
/// copy/sync source tree → exec test command → collect results →
/// tear down". The validator adds a `Validate` pre-stage so the safety
/// guard can fire *before* any backend resource is consumed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TestIsolationStage {
    /// Run the safety + cap validator. No VM resources touched yet.
    Validate,
    /// Clone the golden image into a per-run VM.
    Clone,
    /// Boot the cloned VM + wait for SSH.
    Boot,
    /// Grow the per-run root filesystem and enforce the guest-capacity floor.
    PrepareGuest,
    /// Materialize the isolated source snapshot in the guest.
    SyncSource,
    /// Wait for source availability and the guest toolchain.
    AwaitSyncFlush,
    /// SSH-exec the cargo nextest command inside the guest.
    ExecTests,
    /// Pull JUnit XML + (optionally) per-test artifacts back to host.
    CollectResults,
    /// Stop + delete the per-run VM clone.
    Teardown,
}

impl TestIsolationStage {
    /// Stage order used by [`run_test_isolation`]. The ordering is
    /// deliberately a single canonical sequence (no branching) so the
    /// mock harness in tests + the real driver share an unambiguous
    /// progression.
    pub const ORDER: &'static [TestIsolationStage] = &[
        TestIsolationStage::Validate,
        TestIsolationStage::Clone,
        TestIsolationStage::Boot,
        TestIsolationStage::PrepareGuest,
        TestIsolationStage::SyncSource,
        TestIsolationStage::AwaitSyncFlush,
        TestIsolationStage::ExecTests,
        TestIsolationStage::CollectResults,
        TestIsolationStage::Teardown,
    ];

    /// Human-readable stage label (used in logs + structured progress
    /// events surfaced to `just test-in-vm`'s stderr).
    pub fn label(&self) -> &'static str {
        match self {
            TestIsolationStage::Validate => "validate",
            TestIsolationStage::Clone => "clone-golden",
            TestIsolationStage::Boot => "boot-and-wait-ssh",
            TestIsolationStage::PrepareGuest => "prepare-guest-capacity",
            TestIsolationStage::SyncSource => "source-sync-start",
            TestIsolationStage::AwaitSyncFlush => "source-sync-flush",
            TestIsolationStage::ExecTests => "exec-tests",
            TestIsolationStage::CollectResults => "collect-junit",
            TestIsolationStage::Teardown => "teardown",
        }
    }
}

/// Errors specific to the test-isolation harness.
#[derive(Debug, Error)]
pub enum TestIsolationError {
    /// The host's workspace path does not exist or is not a directory.
    /// We refuse to proceed because the source-copy path has to be a real
    /// directory; otherwise the guest gets an empty workspace and the first
    /// cargo invocation fails in a confusing way.
    #[error("host workspace path not a directory: {0}")]
    InvalidHostWorkspace(PathBuf),

    /// The configured [`HostFsExposure`] is
    /// [`HostFsExposure::SharedWritable`]. The whole point of M35 is
    /// that the guest *cannot* damage the host — a writable host mount
    /// makes the harness's isolation guarantee a lie. See the module
    /// docs.
    #[error(
        "refusing to proceed: host filesystem mounted writable in guest at {guest_path:?} (host {host_path:?}). \
         Use HostFsExposure::MutagenOnly or HostFsExposure::SharedReadOnly — see M35 safety contract."
    )]
    HostFsWritable {
        /// The host path that was about to be exposed writable.
        host_path: PathBuf,
        /// The guest mount point that would have received it.
        guest_path: PathBuf,
    },

    /// Caller-supplied [`ResourceCaps`] exceed the M34 ceiling.
    /// Surfaced as a hard error (not a clamp) so the operator notices
    /// they asked for more than the harness will provide.
    #[error(
        "requested resource caps exceed M34 ceiling: requested vcpus={req_vcpus}/ram_mib={req_ram_mib}/disk_gib={req_disk_gib}, \
         ceiling vcpus={M34_MAX_VCPUS}/ram_mib={M34_MAX_RAM_MIB}/disk_gib={M34_MAX_DISK_GIB}"
    )]
    ResourceCapsExceeded {
        /// vCPUs the caller asked for.
        req_vcpus: u32,
        /// RAM (MiB) the caller asked for.
        req_ram_mib: u32,
        /// Disk (GiB) the caller asked for.
        req_disk_gib: u32,
    },

    /// The requested disk is below the reusable image layer or, for a full
    /// suite, below the tested workstation profile.
    #[error(
        "requested disk_gib={requested_disk_gib} is below the {profile} minimum of {minimum_disk_gib} GiB"
    )]
    DiskProfileTooSmall {
        /// Requested virtual disk size.
        requested_disk_gib: u32,
        /// Minimum accepted size for this run shape.
        minimum_disk_gib: u32,
        /// Human-readable profile name.
        profile: &'static str,
    },

    /// A caller tried to override an argument owned by the harness, supplied
    /// an empty argv element, or combined two package-selection surfaces.
    #[error("invalid guest nextest argument {argument:?}: {reason}")]
    InvalidNextestArgument {
        /// Rejected argv element.
        argument: String,
        /// Stable explanation suitable for CLI remediation text.
        reason: &'static str,
    },

    /// [`TestIsolationConfig::safety_nonce`] is not a lowercase hex nonce of
    /// the accepted length.
    #[error(
        "invalid safety nonce: expected {SAFETY_NONCE_MIN_HEX_DIGITS}-{SAFETY_NONCE_MAX_HEX_DIGITS} lowercase hex digits"
    )]
    InvalidSafetyNonce,

    /// A [`TestIsolationConfig::guest_closures`] entry is not an existing,
    /// normalized `/nix/store` path.
    #[error("invalid guest closure {path:?}: {reason}")]
    InvalidGuestClosure {
        /// Rejected path.
        path: PathBuf,
        /// Why.
        reason: &'static str,
    },

    /// A [`TestIsolationConfig::guest_artifacts`] entry cannot be collected
    /// safely.
    #[error("invalid guest artifact {path:?}: {reason}")]
    InvalidGuestArtifact {
        /// Rejected path.
        path: PathBuf,
        /// Why.
        reason: &'static str,
    },

    /// One of the [`VmLifecycleHooks`] stages returned an error.
    #[error("test-isolation stage {stage:?} failed: {source}")]
    StageFailed {
        /// The stage that failed.
        stage: TestIsolationStage,
        /// Underlying error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },

    /// The operator interrupted the run. Teardown was attempted before
    /// returning this error so daemonized VM processes are not left behind.
    #[error("test-isolation run interrupted before completion; teardown was attempted")]
    Interrupted,
}

/// Validated test-isolation plan, produced by
/// [`TestIsolationConfig::validate`]. Carrying validation in the type
/// system (you can only get a `TestIsolationPlan` by passing the
/// validator) means the orchestrator cannot accidentally skip the
/// safety guard.
#[derive(Clone, Debug)]
pub struct TestIsolationPlan {
    config: TestIsolationConfig,
    vm_name: String,
}

impl TestIsolationPlan {
    /// Run all safety + cap checks; produce a plan or an error. Consume
    /// this method's output via [`run_test_isolation`].
    ///
    /// The validator is intentionally cheap (no I/O beyond a
    /// [`std::fs::metadata`] for the workspace existence check) so it
    /// can be unit-tested without any VM backend. See
    /// `tests/test_isolation.rs` for the M35 verification probes.
    pub fn validate(config: TestIsolationConfig) -> Result<Self, TestIsolationError> {
        // 1. Host-fs writability — the campaign's central safety
        //    contract. A writable share would silently undermine
        //    isolation, so we fail loudly.
        if let HostFsExposure::SharedWritable {
            host_path,
            guest_path,
        } = &config.host_fs
        {
            return Err(TestIsolationError::HostFsWritable {
                host_path: host_path.clone(),
                guest_path: guest_path.clone(),
            });
        }

        // 2. Resource caps — we don't clamp; we reject. A clamp would
        //    silently change the scheduling profile the caller asked
        //    for; M37's per-host-class presets always select a value at
        //    or below the M34 ceiling.
        let caps = &config.caps;
        if caps.vcpus > M34_MAX_VCPUS
            || caps.ram_mib > M34_MAX_RAM_MIB
            || caps.disk_gib > M34_MAX_DISK_GIB
        {
            return Err(TestIsolationError::ResourceCapsExceeded {
                req_vcpus: caps.vcpus,
                req_ram_mib: caps.ram_mib,
                req_disk_gib: caps.disk_gib,
            });
        }

        let (minimum_disk_gib, profile) = if config.crate_selector.is_none() {
            (FULL_SUITE_MIN_DISK_GIB, "full-suite")
        } else {
            (M34_BASE_IMAGE_DISK_GIB, "focused-run")
        };
        if caps.disk_gib < minimum_disk_gib {
            return Err(TestIsolationError::DiskProfileTooSmall {
                requested_disk_gib: caps.disk_gib,
                minimum_disk_gib,
                profile,
            });
        }

        validate_nextest_args(&config)?;
        validate_safety_and_artifact_options(&config)?;

        // 3. Host workspace exists. Cheap stat call.
        if !config.host_workspace.is_dir() {
            return Err(TestIsolationError::InvalidHostWorkspace(
                config.host_workspace.clone(),
            ));
        }

        let vm_name = config
            .vm_name
            .clone()
            .unwrap_or_else(|| format!("ah-test-{}", std::process::id()));

        Ok(TestIsolationPlan { config, vm_name })
    }

    /// Access the underlying config (read-only after validation).
    pub fn config(&self) -> &TestIsolationConfig {
        &self.config
    }

    /// The unique, per-run VM name (auto-generated if the caller didn't
    /// pin one).
    pub fn vm_name(&self) -> &str {
        &self.vm_name
    }

    /// Lookup the timeout for a stage, falling back to
    /// [`TestIsolationConfig::default_timeout`].
    pub fn timeout_for(&self, stage: TestIsolationStage) -> Duration {
        self.config
            .stage_timeouts
            .get(&stage)
            .copied()
            .unwrap_or(self.config.default_timeout)
    }
}

/// True when `path` has no `.`/`..` components (and, for an absolute path,
/// is absolute): the form every guest-side path the harness quotes into a
/// shell command must have.
fn is_normalized(path: &std::path::Path) -> bool {
    use std::path::Component;
    path.components()
        .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
}

fn validate_safety_and_artifact_options(
    config: &TestIsolationConfig,
) -> Result<(), TestIsolationError> {
    if !is_valid_safety_nonce(&config.safety_nonce) {
        return Err(TestIsolationError::InvalidSafetyNonce);
    }
    for closure in &config.guest_closures {
        let invalid = |reason| TestIsolationError::InvalidGuestClosure {
            path: closure.clone(),
            reason,
        };
        // A store path is `/nix/store/<hash>-<name>`; anything below it
        // (`.../bin/claude`) is accepted too and copies the whole closure.
        let mut components = closure.components().skip(1);
        let in_store = closure.is_absolute()
            && components.next().is_some_and(|c| c.as_os_str() == "nix")
            && components.next().is_some_and(|c| c.as_os_str() == "store")
            && components.next().is_some();
        if !in_store || !is_normalized(closure) {
            return Err(invalid(
                "expected a normalized /nix/store/<hash>-<name> path",
            ));
        }
        if std::fs::symlink_metadata(closure).is_err() {
            return Err(invalid("the store path does not exist on the host"));
        }
    }
    let mut names = std::collections::BTreeSet::new();
    for artifact in &config.guest_artifacts {
        let invalid = |reason| TestIsolationError::InvalidGuestArtifact {
            path: artifact.clone(),
            reason,
        };
        if artifact.as_os_str().is_empty() || !is_normalized(artifact) {
            return Err(invalid("expected a normalized path without `.` or `..`"));
        }
        let Some(name) = artifact.file_name() else {
            return Err(invalid("the filesystem root cannot be collected"));
        };
        if !names.insert(name.to_os_string()) {
            return Err(invalid(
                "two artifacts share a file name and would collide on the host",
            ));
        }
    }
    Ok(())
}

fn validate_nextest_args(config: &TestIsolationConfig) -> Result<(), TestIsolationError> {
    let mut cargo_arguments = true;
    for argument in &config.nextest_args {
        if argument.is_empty() {
            return Err(TestIsolationError::InvalidNextestArgument {
                argument: argument.clone(),
                reason: "empty argv elements are not accepted",
            });
        }
        if !cargo_arguments {
            continue;
        }
        if argument == "--" {
            cargo_arguments = false;
            continue;
        }

        let harness_owned_long = [
            "--message-format",
            "--message-format-version",
            "--profile",
            "--config-file",
            "--tool-config-file",
        ]
        .iter()
        .any(|option| argument == option || argument.starts_with(&format!("{option}=")));
        let harness_owned_short =
            argument == "-P" || (argument.starts_with("-P") && !argument.starts_with("--"));
        if harness_owned_long || harness_owned_short {
            return Err(TestIsolationError::InvalidNextestArgument {
                argument: argument.clone(),
                reason: "the harness owns nextest output/profile configuration so JUnit collection remains deterministic",
            });
        }

        let package_selector = argument == "-p"
            || (argument.starts_with("-p") && !argument.starts_with("--"))
            || argument == "--package"
            || argument.starts_with("--package=")
            || argument == "--workspace"
            || argument == "--all"
            || argument == "--exclude"
            || argument.starts_with("--exclude=");
        if package_selector {
            return Err(TestIsolationError::InvalidNextestArgument {
                argument: argument.clone(),
                reason: "the harness owns package selection; use the optional positional crate selector or omit it for the workspace",
            });
        }
    }
    Ok(())
}

/// Summary of a single test-isolation run, parsed from the JUnit XML
/// pulled back from the guest. Kept deliberately small so it serialises
/// cleanly into the `just test-in-vm` shell output without further
/// JSON-parsing on the consumer side.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TestRunSummary {
    /// Total test count.
    pub total: u32,
    /// Number of tests that passed.
    pub passed: u32,
    /// Number of tests that failed.
    pub failed: u32,
    /// Number of tests that were skipped/ignored.
    pub skipped: u32,
}

impl TestRunSummary {
    /// Returns `true` when the run can be considered a green test
    /// invocation (no failures, at least one test ran).
    pub fn is_pass(&self) -> bool {
        self.failed == 0 && self.total > 0
    }

    /// Parse a `<testsuites>`-rooted JUnit XML blob. Hand-rolled to
    /// avoid a quick-xml dependency for what is effectively two
    /// attribute reads; the M36 Justfile target funnels the same XML
    /// into the existing `just test-results` consumers which use the
    /// fully-featured parser.
    pub fn from_junit_xml(xml: &str) -> Self {
        let mut summary = TestRunSummary::default();
        // Find the first <testsuites or <testsuite tag and pull its
        // tests/failures/errors/skipped attributes. This is enough for
        // a smoke check; production XML consumption goes through the
        // canonical AH consumer.
        let needle = "<testsuites";
        let alt_needle = "<testsuite";
        let start = xml.find(needle).or_else(|| xml.find(alt_needle));
        if let Some(start) = start {
            let tag_end = xml[start..].find('>').unwrap_or(0) + start;
            let header = &xml[start..tag_end];
            summary.total = parse_attr(header, "tests").unwrap_or(0);
            let failures = parse_attr(header, "failures").unwrap_or(0);
            let errors = parse_attr(header, "errors").unwrap_or(0);
            summary.failed = failures + errors;
            summary.skipped = parse_attr(header, "skipped").unwrap_or(0);
            summary.passed =
                summary.total.saturating_sub(summary.failed).saturating_sub(summary.skipped);
        }
        summary
    }
}

fn parse_attr(header: &str, name: &str) -> Option<u32> {
    let pat = format!("{}=\"", name);
    let i = header.find(&pat)?;
    let after = &header[i + pat.len()..];
    let end = after.find('"')?;
    after[..end].parse().ok()
}

/// Outcome surfaced by [`run_test_isolation`]. The `summary` is `None`
/// when the run aborted before [`TestIsolationStage::CollectResults`]
/// completed (typical for failed boot, missing toolchain, etc.).
#[derive(Clone, Debug)]
pub struct TestIsolationOutcome {
    /// Per-stage events the orchestrator generated. Useful for shell
    /// output + post-hoc analysis when a run fails partway through.
    pub stages: Vec<(TestIsolationStage, Duration)>,
    /// The parsed test-run summary, if the JUnit XML was successfully
    /// fetched back.
    pub summary: Option<TestRunSummary>,
    /// Path on the host where the JUnit XML was deposited (if any).
    pub host_junit_path: Option<PathBuf>,
}

/// Backend-agnostic lifecycle hooks the orchestrator calls in stage order. The
/// local Linux driver implements this against [`crate::VMInstance`] plus SSH
/// copy/exec commands; the unit tests in `tests/test_isolation.rs` implement it
/// against an [`MockLifecycle`] that does no I/O.
///
/// All methods are async + return a boxed dyn error so backend-specific
/// error types don't leak into [`TestIsolationError`]. The orchestrator
/// wraps them in [`TestIsolationError::StageFailed`].
#[allow(clippy::type_complexity)]
pub trait VmLifecycleHooks: Send + Sync {
    /// Clone the golden image into a per-run VM with the given name +
    /// caps. Must NOT lift the M34 caps (orchestrator already enforced
    /// the ceiling — this is a defence-in-depth restatement).
    fn clone_golden<'a>(
        &'a self,
        plan: &'a TestIsolationPlan,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>>
                + Send
                + 'a,
        >,
    >;

    /// Boot the cloned VM and wait for SSH to come up.
    fn boot_and_wait_ssh<'a>(
        &'a self,
        plan: &'a TestIsolationPlan,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>>
                + Send
                + 'a,
        >,
    >;

    /// Expand the per-run sparse disk and fail before compilation when the
    /// formatted root filesystem does not satisfy the selected profile.
    fn prepare_guest<'a>(
        &'a self,
        plan: &'a TestIsolationPlan,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>>
                + Send
                + 'a,
        >,
    >;

    /// Copy the isolated source snapshot from the host workspace to the guest
    /// workspace path.
    fn start_sync<'a>(
        &'a self,
        plan: &'a TestIsolationPlan,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>>
                + Send
                + 'a,
        >,
    >;

    /// Wait until the copied source and guest toolchain are ready for tests.
    fn await_sync_flush<'a>(
        &'a self,
        plan: &'a TestIsolationPlan,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>>
                + Send
                + 'a,
        >,
    >;

    /// SSH-exec the cargo nextest command. Returns the exit code so the
    /// orchestrator can decide whether to continue to result-collection
    /// or short-circuit teardown.
    fn exec_tests<'a>(
        &'a self,
        plan: &'a TestIsolationPlan,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<i32, Box<dyn std::error::Error + Send + Sync>>>
                + Send
                + 'a,
        >,
    >;

    /// Pull the JUnit XML (and any other named artefacts) back to the
    /// host. Returns the host-side path the XML landed at.
    fn collect_results<'a>(
        &'a self,
        plan: &'a TestIsolationPlan,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<PathBuf, Box<dyn std::error::Error + Send + Sync>>,
                > + Send
                + 'a,
        >,
    >;

    /// Stop + delete the per-run VM clone. Must be safe to call even
    /// after a previous stage failed (idempotent teardown).
    fn teardown<'a>(
        &'a self,
        plan: &'a TestIsolationPlan,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>>
                + Send
                + 'a,
        >,
    >;
}

/// Drive a validated [`TestIsolationPlan`] through the canonical
/// lifecycle against the given [`VmLifecycleHooks`] backend.
///
/// On any stage error, the orchestrator runs [`VmLifecycleHooks::teardown`]
/// as a best-effort cleanup, then bubbles the original error so the
/// operator sees the failing stage (rather than a teardown-induced
/// secondary error).
pub async fn run_test_isolation<H: VmLifecycleHooks>(
    plan: TestIsolationPlan,
    hooks: &H,
) -> Result<TestIsolationOutcome, TestIsolationError> {
    info!(
        target: "ah_harness_vm::test_isolation",
        vm = %plan.vm_name(),
        "starting test-isolation run"
    );

    let mut outcome = TestIsolationOutcome {
        stages: Vec::with_capacity(TestIsolationStage::ORDER.len()),
        summary: None,
        host_junit_path: None,
    };
    let mut stage_failure: Option<TestIsolationError> = None;
    let mut exec_exit_code: Option<i32> = None;

    for stage in TestIsolationStage::ORDER {
        let t0 = std::time::Instant::now();
        let _timeout = plan.timeout_for(*stage);
        debug!(
            target: "ah_harness_vm::test_isolation",
            stage = stage.label(),
            "stage start"
        );

        let stage_result: Result<(), TestIsolationError> =
            match stage {
                TestIsolationStage::Validate => {
                    // Already validated by `TestIsolationPlan::validate`; this
                    // stage is a no-op kept for observability symmetry with
                    // the other stages. Mock harnesses still see it fire so
                    // they can record stage counts deterministically.
                    Ok(())
                }
                TestIsolationStage::Clone => {
                    hooks.clone_golden(&plan).await.map_err(|e| TestIsolationError::StageFailed {
                        stage: *stage,
                        source: e,
                    })
                }
                TestIsolationStage::Boot => hooks.boot_and_wait_ssh(&plan).await.map_err(|e| {
                    TestIsolationError::StageFailed {
                        stage: *stage,
                        source: e,
                    }
                }),
                TestIsolationStage::PrepareGuest => {
                    hooks.prepare_guest(&plan).await.map_err(|e| TestIsolationError::StageFailed {
                        stage: *stage,
                        source: e,
                    })
                }
                TestIsolationStage::SyncSource => {
                    hooks.start_sync(&plan).await.map_err(|e| TestIsolationError::StageFailed {
                        stage: *stage,
                        source: e,
                    })
                }
                TestIsolationStage::AwaitSyncFlush => {
                    hooks.await_sync_flush(&plan).await.map_err(|e| {
                        TestIsolationError::StageFailed {
                            stage: *stage,
                            source: e,
                        }
                    })
                }
                TestIsolationStage::ExecTests => match hooks.exec_tests(&plan).await {
                    Ok(code) => {
                        exec_exit_code = Some(code);
                        // A non-zero exit code is *not* a stage failure — we
                        // still want to collect JUnit so the user sees which
                        // tests failed. The summary's `is_pass()` is the
                        // signal the binary uses for its exit code.
                        Ok(())
                    }
                    Err(e) => Err(TestIsolationError::StageFailed {
                        stage: *stage,
                        source: e,
                    }),
                },
                TestIsolationStage::CollectResults => match hooks.collect_results(&plan).await {
                    Ok(path) => {
                        // Best-effort parse: failure to parse JUnit isn't a
                        // hard error (the file is still on disk for the
                        // operator), it just means `summary` stays `None`.
                        if let Ok(xml) = std::fs::read_to_string(&path) {
                            outcome.summary = Some(TestRunSummary::from_junit_xml(&xml));
                        }
                        outcome.host_junit_path = Some(path);
                        Ok(())
                    }
                    Err(e) => Err(TestIsolationError::StageFailed {
                        stage: *stage,
                        source: e,
                    }),
                },
                TestIsolationStage::Teardown => {
                    hooks.teardown(&plan).await.map_err(|e| TestIsolationError::StageFailed {
                        stage: *stage,
                        source: e,
                    })
                }
            };

        outcome.stages.push((*stage, t0.elapsed()));

        if let Err(err) = stage_result {
            warn!(
                target: "ah_harness_vm::test_isolation",
                stage = stage.label(),
                error = %err,
                "stage failed"
            );
            // For non-teardown failures, attempt best-effort cleanup so
            // we don't leak the per-run VM clone.
            if !matches!(stage, TestIsolationStage::Teardown) {
                if let Err(td_err) = hooks.teardown(&plan).await {
                    warn!(
                        target: "ah_harness_vm::test_isolation",
                        error = %td_err,
                        "teardown after stage failure also failed"
                    );
                }
            }
            stage_failure = Some(err);
            break;
        }
    }

    if let Some(err) = stage_failure {
        return Err(err);
    }

    // If exec_tests reported non-zero and the JUnit parse confirms
    // failures, propagate that through summary.is_pass() — the binary
    // surfaces the boolean as its exit code.
    if let (Some(code), Some(summary)) = (exec_exit_code, outcome.summary.as_mut()) {
        if code != 0 && summary.failed == 0 {
            // JUnit said zero failures but cargo returned non-zero —
            // could be a panic before any test ran. Bump `failed` so
            // is_pass() returns false.
            summary.failed = summary.failed.saturating_add(1);
            summary.total = summary.total.max(1);
        }
    }

    info!(
        target: "ah_harness_vm::test_isolation",
        vm = %plan.vm_name(),
        stages = outcome.stages.len(),
        "test-isolation run complete"
    );

    Ok(outcome)
}

/// Drive a test-isolation run until either it completes or the provided
/// cancellation future resolves.
///
/// This is used by the CLI's Ctrl-C path. Dropping an in-flight stage future
/// directly can bypass the normal stage-error cleanup branch, so this wrapper
/// centralises the signal path and explicitly invokes backend teardown before
/// surfacing [`TestIsolationError::Interrupted`].
pub async fn run_test_isolation_until_cancelled<H, C>(
    plan: TestIsolationPlan,
    hooks: &H,
    cancellation: C,
) -> Result<TestIsolationOutcome, TestIsolationError>
where
    H: VmLifecycleHooks,
    C: Future<Output = ()> + Send,
{
    tokio::pin!(cancellation);
    let run_plan = plan.clone();

    tokio::select! {
        result = run_test_isolation(run_plan, hooks) => result,
        () = &mut cancellation => {
            warn!(
                target: "ah_harness_vm::test_isolation",
                vm = %plan.vm_name(),
                "test-isolation run interrupted; attempting teardown"
            );
            if let Err(td_err) = hooks.teardown(&plan).await {
                warn!(
                    target: "ah_harness_vm::test_isolation",
                    error = %td_err,
                    "teardown after interrupted run failed"
                );
            }
            Err(TestIsolationError::Interrupted)
        }
    }
}

// ---------------------------------------------------------------------------
// Mock backend — used by the M35 unit tests + the M36 dry-run smoke test.
// ---------------------------------------------------------------------------

/// Mock implementation of [`VmLifecycleHooks`] for unit tests + the
/// `just test-in-vm --dry-run` mode. It records every stage call,
/// optionally injects a stage failure, and writes a fake JUnit XML so
/// the orchestrator's collect-results branch can exercise its parser
/// end-to-end.
pub mod mock {
    use super::*;
    use std::sync::Mutex;
    use tokio::sync::Notify;

    /// Records every hook invocation for assertions.
    #[derive(Default)]
    pub struct MockLifecycleRecorder {
        /// Stages observed, in call order.
        pub calls: Mutex<Vec<TestIsolationStage>>,
    }

    /// A configurable [`VmLifecycleHooks`] implementation.
    pub struct MockLifecycle {
        /// Recorder shared with the caller.
        pub recorder: std::sync::Arc<MockLifecycleRecorder>,
        /// If `Some`, the matching stage returns an error.
        pub fail_at: Option<TestIsolationStage>,
        /// Cargo exit code the mock reports from `exec_tests`.
        pub exec_exit_code: i32,
        /// JUnit XML the mock will write to the host-side path on
        /// `collect_results`.
        pub junit_xml: String,
        /// Override the host JUnit path; if `None`, uses the config's
        /// `host_junit_output`.
        pub junit_path: Mutex<Option<PathBuf>>,
        /// Whether `start_sync` should simulate a partial write (the
        /// orchestrator should still proceed because the actual stall
        /// would be caught at `await_sync_flush`).
        pub simulate_partial_write: bool,
        /// Optional stage where the mock blocks until `unblock` is notified.
        pub block_at: Option<TestIsolationStage>,
        /// Notified after the mock records `block_at` and before it blocks.
        pub block_started: std::sync::Arc<Notify>,
        /// Releases a mock blocked at `block_at`.
        pub unblock: std::sync::Arc<Notify>,
    }

    impl MockLifecycle {
        /// Construct a permissive mock that succeeds at every stage and
        /// writes a passing JUnit XML.
        pub fn passing() -> Self {
            Self {
                recorder: std::sync::Arc::new(MockLifecycleRecorder::default()),
                fail_at: None,
                exec_exit_code: 0,
                junit_xml: r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuites tests="3" failures="0" errors="0" skipped="0">
  <testsuite name="mock" tests="3" failures="0" errors="0" skipped="0">
    <testcase name="t1" classname="m" time="0.01"/>
    <testcase name="t2" classname="m" time="0.01"/>
    <testcase name="t3" classname="m" time="0.01"/>
  </testsuite>
</testsuites>
"#
                .to_string(),
                junit_path: Mutex::new(None),
                simulate_partial_write: false,
                block_at: None,
                block_started: std::sync::Arc::new(Notify::new()),
                unblock: std::sync::Arc::new(Notify::new()),
            }
        }

        fn record(&self, stage: TestIsolationStage) {
            self.recorder.calls.lock().unwrap().push(stage);
        }

        async fn enter_stage(&self, stage: TestIsolationStage) {
            self.record(stage);
            if self.block_at == Some(stage) {
                self.block_started.notify_one();
                self.unblock.notified().await;
            }
        }

        fn maybe_fail(
            &self,
            stage: TestIsolationStage,
        ) -> Option<Box<dyn std::error::Error + Send + Sync>> {
            if self.fail_at == Some(stage) {
                Some(Box::new(std::io::Error::other(format!(
                    "mock-injected failure at stage {:?}",
                    stage
                ))))
            } else {
                None
            }
        }
    }

    impl VmLifecycleHooks for MockLifecycle {
        fn clone_golden<'a>(
            &'a self,
            _plan: &'a TestIsolationPlan,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<(), Box<dyn std::error::Error + Send + Sync>>,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                self.enter_stage(TestIsolationStage::Clone).await;
                if let Some(e) = self.maybe_fail(TestIsolationStage::Clone) {
                    Err(e)
                } else {
                    Ok(())
                }
            })
        }

        fn boot_and_wait_ssh<'a>(
            &'a self,
            _plan: &'a TestIsolationPlan,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<(), Box<dyn std::error::Error + Send + Sync>>,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                self.enter_stage(TestIsolationStage::Boot).await;
                if let Some(e) = self.maybe_fail(TestIsolationStage::Boot) {
                    Err(e)
                } else {
                    Ok(())
                }
            })
        }

        fn prepare_guest<'a>(
            &'a self,
            _plan: &'a TestIsolationPlan,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<(), Box<dyn std::error::Error + Send + Sync>>,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                self.enter_stage(TestIsolationStage::PrepareGuest).await;
                if let Some(e) = self.maybe_fail(TestIsolationStage::PrepareGuest) {
                    Err(e)
                } else {
                    Ok(())
                }
            })
        }

        fn start_sync<'a>(
            &'a self,
            _plan: &'a TestIsolationPlan,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<(), Box<dyn std::error::Error + Send + Sync>>,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                self.enter_stage(TestIsolationStage::SyncSource).await;
                if self.simulate_partial_write {
                    // Pretend a partial write happened and the source-transfer
                    // implementation recovered before reporting completion.
                    tracing::debug!(
                        target: "ah_harness_vm::test_isolation::mock",
                        "simulated partial-write recovered"
                    );
                }
                if let Some(e) = self.maybe_fail(TestIsolationStage::SyncSource) {
                    Err(e)
                } else {
                    Ok(())
                }
            })
        }

        fn await_sync_flush<'a>(
            &'a self,
            _plan: &'a TestIsolationPlan,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<(), Box<dyn std::error::Error + Send + Sync>>,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                self.enter_stage(TestIsolationStage::AwaitSyncFlush).await;
                if let Some(e) = self.maybe_fail(TestIsolationStage::AwaitSyncFlush) {
                    Err(e)
                } else {
                    Ok(())
                }
            })
        }

        fn exec_tests<'a>(
            &'a self,
            _plan: &'a TestIsolationPlan,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<i32, Box<dyn std::error::Error + Send + Sync>>,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                self.enter_stage(TestIsolationStage::ExecTests).await;
                if let Some(e) = self.maybe_fail(TestIsolationStage::ExecTests) {
                    Err(e)
                } else {
                    Ok(self.exec_exit_code)
                }
            })
        }

        fn collect_results<'a>(
            &'a self,
            plan: &'a TestIsolationPlan,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<PathBuf, Box<dyn std::error::Error + Send + Sync>>,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                self.enter_stage(TestIsolationStage::CollectResults).await;
                if let Some(e) = self.maybe_fail(TestIsolationStage::CollectResults) {
                    return Err(e);
                }
                let host_path = self
                    .junit_path
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_else(|| plan.config().host_junit_output.clone());
                if let Some(parent) = host_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                std::fs::write(&host_path, &self.junit_xml)
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?;
                Ok(host_path)
            })
        }

        fn teardown<'a>(
            &'a self,
            _plan: &'a TestIsolationPlan,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<(), Box<dyn std::error::Error + Send + Sync>>,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                self.enter_stage(TestIsolationStage::Teardown).await;
                if let Some(e) = self.maybe_fail(TestIsolationStage::Teardown) {
                    Err(e)
                } else {
                    Ok(())
                }
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Local Linux/QEMU backend — used by `AH_TEST_IN_VM_BACKEND=libvirt`.
// ---------------------------------------------------------------------------

/// Local QEMU-backed lifecycle adapter for `AH_TEST_IN_VM_BACKEND=libvirt`.
pub mod local_vm {
    use super::*;
    use crate::{VMConfig, VMInstance, build_isolated_git_snapshot, shell_escape};
    #[cfg(test)]
    use ah_process_output::ReliableOutput;
    use std::fs::OpenOptions;
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::net::TcpListener;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};
    use tokio::sync::Mutex;

    const AH_TEST_GUEST_PACKAGE: &str = "ah-test-guest";
    const GENERIC_NIX_UBUNTU_PACKAGE: &str = "ubuntu-2404-vm-with-nix";
    const PRIMED_NIX_UBUNTU_CI_PACKAGE: &str = "ubuntu-2404-vm-with-nix-ci";
    const GENERIC_NIX_DEVSHELL: &str = "ci";
    const NIX_EXPERIMENTAL_FEATURES: &str = "nix-command flakes";
    const REMOTE_NIX_DAEMON: &str = "/nix/var/nix/profiles/default/bin/nix-daemon";
    const SSH_CONNECT_TIMEOUT_SECS: u64 = 10;
    const COMMAND_FAILURE_EXCERPT_BYTES: usize = 16 * 1024;

    /// Configuration for the local QEMU-backed test-isolation lifecycle.
    ///
    /// The CLI backend name is still `libvirt` for operator compatibility, but
    /// the current VM recipes expose direct `bin/run-vm` QEMU launchers. This
    /// adapter intentionally uses [`VMInstance`] so package build, boot, SSH
    /// readiness, and idempotent process teardown stay in one implementation.
    #[derive(Clone, Debug)]
    pub struct LocalVmLifecycleConfig {
        /// Flake package to build for the guest VM.
        pub vm_package: String,
        /// SSH user provisioned by the VM recipe.
        pub ssh_username: String,
        /// Optional fixed host SSH forwarding port. If unset, an available
        /// localhost port is selected for this run.
        pub ssh_port: Option<u16>,
    }

    impl LocalVmLifecycleConfig {
        /// Build a local-VM config using the current host's default package.
        pub fn for_host() -> Result<Self, LocalVmLifecycleError> {
            Ok(Self {
                vm_package: default_vm_package_for_host()?.to_string(),
                ssh_username: "agent".to_string(),
                ssh_port: None,
            })
        }

        /// Build a config for an explicit VM recipe package.
        pub fn with_package(vm_package: impl Into<String>) -> Self {
            Self {
                vm_package: vm_package.into(),
                ssh_username: "agent".to_string(),
                ssh_port: None,
            }
        }
    }

    /// Error type used before a lifecycle run starts, mostly for host/package
    /// selection mistakes.
    #[derive(Debug, Error)]
    pub enum LocalVmLifecycleError {
        /// No default package exists for this host platform.
        #[error(
            "no default local VM package for {os}/{arch}; set AH_TEST_IN_VM_PACKAGE or pass --vm-package. \
             See nix/vm-recipes/ah-test-guest/README.md for backend/package selection."
        )]
        UnsupportedHost {
            /// `std::env::consts::OS`
            os: &'static str,
            /// `std::env::consts::ARCH`
            arch: &'static str,
        },
    }

    /// Return the package the local backend should use on this host.
    ///
    /// `ah-test-guest` currently exists only on `aarch64-linux`; x86_64 Linux
    /// uses the CI-devshell-primed Ubuntu-with-Nix recipe and runs commands
    /// through `nix develop`.
    pub fn default_vm_package_for_host() -> Result<&'static str, LocalVmLifecycleError> {
        default_vm_package_for_platform(std::env::consts::OS, std::env::consts::ARCH)
    }

    fn default_vm_package_for_platform(
        os: &'static str,
        arch: &'static str,
    ) -> Result<&'static str, LocalVmLifecycleError> {
        match (os, arch) {
            ("linux", "aarch64") => Ok(AH_TEST_GUEST_PACKAGE),
            ("linux", "x86_64") => Ok(PRIMED_NIX_UBUNTU_CI_PACKAGE),
            (os, arch) => Err(LocalVmLifecycleError::UnsupportedHost { os, arch }),
        }
    }

    /// Local QEMU implementation of the test-isolation lifecycle.
    pub struct LocalVmLifecycle {
        config: LocalVmLifecycleConfig,
        vm: Mutex<Option<VMInstance>>,
        capacity_lease: Mutex<Option<HostStorageLease>>,
        diagnostic_log: Mutex<Option<PathBuf>>,
        last_exec_failure: Mutex<Option<GuestCommandFailure>>,
    }

    impl LocalVmLifecycle {
        /// Construct a lifecycle adapter for the given local VM recipe package.
        pub fn new(config: LocalVmLifecycleConfig) -> Self {
            Self {
                config,
                vm: Mutex::new(None),
                capacity_lease: Mutex::new(None),
                diagnostic_log: Mutex::new(None),
                last_exec_failure: Mutex::new(None),
            }
        }

        fn is_ubuntu_nix_vm(&self) -> bool {
            is_ubuntu_nix_vm_package(&self.config.vm_package)
        }

        async fn ssh_target(&self) -> Result<SshTarget, Box<dyn std::error::Error + Send + Sync>> {
            let vm = self.vm.lock().await;
            let vm = vm.as_ref().ok_or_else(|| {
                Box::new(std::io::Error::other("local VM has not been created"))
                    as Box<dyn std::error::Error + Send + Sync>
            })?;
            Ok(SshTarget {
                port: vm.ssh_port(),
                username: vm.ssh_username().to_string(),
                key_path: vm.ssh_key_path().to_path_buf(),
            })
        }

        async fn run_ssh(
            &self,
            script: &str,
            timeout_duration: Duration,
        ) -> Result<CommandResult, Box<dyn std::error::Error + Send + Sync>> {
            let target = self.ssh_target().await?;
            let result = run_ssh_command(&target, script, timeout_duration).await;
            match &result {
                Ok(result) => {
                    self.append_diagnostic(
                        "guest-command",
                        &format!(
                            "status={}\n--- stdout ---\n{}\n--- stderr ---\n{}",
                            result.status, result.stdout, result.stderr
                        ),
                    )
                    .await;
                }
                Err(error) => {
                    self.append_diagnostic("guest-command-transport-error", &error.to_string())
                        .await;
                }
            }
            result
        }

        async fn run_ssh_checked(
            &self,
            script: &str,
            timeout_duration: Duration,
        ) -> Result<CommandResult, Box<dyn std::error::Error + Send + Sync>> {
            let result = self.run_ssh(script, timeout_duration).await?;
            if result.status == 0 {
                Ok(result)
            } else {
                Err(Box::new(std::io::Error::other(format!(
                    "guest command failed with exit code {}: {}; durable diagnostics: {}",
                    result.status,
                    result.stderr,
                    self.diagnostic_path_for_error().await
                ))))
            }
        }

        async fn diagnostic_path_for_error(&self) -> String {
            self.diagnostic_log.lock().await.as_ref().map_or_else(
                || "not initialized".to_string(),
                |path| path.display().to_string(),
            )
        }

        async fn append_diagnostic(&self, label: &str, body: &str) {
            let path = self.diagnostic_log.lock().await.clone();
            let Some(path) = path else {
                return;
            };
            let write_result = append_diagnostic_file(&path, label, body);
            if let Err(error) = write_result {
                warn!(
                    target: "ah_harness_vm::test_isolation::local_vm",
                    path = %path.display(),
                    %error,
                    "failed to append durable VM diagnostic"
                );
            }
        }

        async fn initialize_run_storage(
            &self,
            plan: &TestIsolationPlan,
        ) -> Result<PathBuf, Box<dyn std::error::Error + Send + Sync>> {
            let runtime_root = std::env::var_os("AH_TEST_IN_VM_RUNTIME_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| plan.config().host_workspace.join("target/test-in-vm/runtime"));
            std::fs::create_dir_all(&runtime_root)?;
            let diagnostics_root =
                plan.config().host_workspace.join("target/test-in-vm/diagnostics");
            std::fs::create_dir_all(&diagnostics_root)?;
            let unique = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
            let diagnostic_path = diagnostics_root.join(format!(
                "{}-{}-{unique}.log",
                plan.vm_name(),
                std::process::id()
            ));
            let mut diagnostic =
                OpenOptions::new().create_new(true).write(true).open(&diagnostic_path)?;
            *self.diagnostic_log.lock().await = Some(diagnostic_path.clone());

            let lock_root = capacity_lock_root(&plan.config().host_workspace);
            writeln!(
                diagnostic,
                "vm={}\nruntime_root={}\ncapacity_lock_root={}",
                plan.vm_name(),
                runtime_root.display(),
                lock_root.display(),
            )?;
            diagnostic.sync_all()?;
            let mut capacity_lease = match acquire_host_storage_lease(&runtime_root, &lock_root) {
                Ok(lease) => lease,
                Err(error) => {
                    writeln!(diagnostic, "capacity_lease_error={error}")?;
                    diagnostic.sync_all()?;
                    return Err(Box::new(std::io::Error::other(format!(
                        "{error}; durable diagnostics: {}",
                        diagnostic_path.display()
                    ))));
                }
            };
            capacity_lease.record_holder(plan.vm_name(), &runtime_root)?;
            let available_bytes = fs2::available_space(&runtime_root)?;
            let budget = host_storage_budget(plan.config());
            writeln!(
                diagnostic,
                "capacity_lock={}\ncapacity_filesystem_device={}\nrequested_disk_gib={}\navailable_bytes={}\nexpected_growth_bytes={}\nreserve_bytes={}\nrequired_available_bytes={}",
                capacity_lease.lock_path.display(),
                capacity_lease.filesystem_device,
                plan.config().caps.disk_gib,
                available_bytes,
                budget.expected_growth_bytes,
                budget.reserve_bytes,
                budget.required_available_bytes(),
            )?;
            diagnostic.sync_all()?;

            validate_host_storage_available(available_bytes, budget).map_err(|error| {
                Box::new(std::io::Error::other(format!(
                    "{error}; storage path: {}; free space on that filesystem or set AH_TEST_IN_VM_RUNTIME_ROOT to a filesystem with sufficient capacity; durable diagnostics: {}",
                    runtime_root.display(),
                    diagnostic_path.display()
                ))) as Box<dyn std::error::Error + Send + Sync>
            })?;
            *self.capacity_lease.lock().await = Some(capacity_lease);
            Ok(runtime_root)
        }

        async fn capture_capacity_diagnostics(&self, plan: &TestIsolationPlan) {
            let script = capacity_diagnostic_script(plan);
            match self
                .run_ssh(
                    &script,
                    plan.timeout_for(TestIsolationStage::CollectResults),
                )
                .await
            {
                Ok(_) => {}
                Err(error) => {
                    self.append_diagnostic(
                        "capacity-diagnostic-transport-error",
                        &error.to_string(),
                    )
                    .await;
                }
            }
        }

        /// Copy [`TestIsolationConfig::guest_closures`] into the guest store
        /// and check each landed. Runs after the guest's Nix is ready.
        async fn copy_guest_closures(
            &self,
            plan: &TestIsolationPlan,
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            let closures = &plan.config().guest_closures;
            if closures.is_empty() {
                return Ok(());
            }
            let target = self.ssh_target().await?;
            let timeout_duration = plan.timeout_for(TestIsolationStage::AwaitSyncFlush);
            let args = nix_copy_store_paths_args(&target, closures);
            let output = tokio::time::timeout(
                timeout_duration,
                Command::new("nix")
                    .args(&args)
                    .env("NIX_SSHOPTS", nix_ssh_options(&target))
                    .output(),
            )
            .await
            .map_err(|_| {
                Box::new(std::io::Error::other(format!(
                    "host-to-guest closure copy timed out after {timeout_duration:?}"
                ))) as Box<dyn std::error::Error + Send + Sync>
            })??;
            self.append_diagnostic(
                "guest-closure-copy",
                &format!(
                    "paths={closures:?}\nstatus={}\n--- stderr ---\n{}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                ),
            )
            .await;
            if !output.status.success() {
                return Err(Box::new(std::io::Error::other(format!(
                    "host-to-guest closure copy failed: {}; durable diagnostics: {}",
                    String::from_utf8_lossy(&output.stderr),
                    self.diagnostic_path_for_error().await
                ))));
            }
            self.run_ssh_checked(
                &guest_closures_present_script(closures),
                Duration::from_secs(SSH_CONNECT_TIMEOUT_SECS + 60),
            )
            .await?;
            info!(
                target: "ah_harness_vm::test_isolation::local_vm",
                count = closures.len(),
                "copied extra Nix closures into the guest"
            );
            Ok(())
        }

        /// Copy [`TestIsolationConfig::guest_artifacts`] back to
        /// `<artifacts dir>/<vm name>/`. Never fails the run: a missing or
        /// unreadable artifact is logged and recorded in the run's
        /// diagnostics and in `MANIFEST.txt` next to the artifacts.
        async fn collect_guest_artifacts(&self, plan: &TestIsolationPlan) {
            let artifacts = &plan.config().guest_artifacts;
            if artifacts.is_empty() {
                return;
            }
            let destination = plan.config().artifacts_dir().join(plan.vm_name());
            let mut manifest = String::new();
            if let Err(error) = std::fs::create_dir_all(&destination) {
                warn!(
                    target: "ah_harness_vm::test_isolation::local_vm",
                    path = %destination.display(),
                    %error,
                    "cannot create the host artifacts directory; no artifact collected"
                );
                return;
            }
            let target = match self.ssh_target().await {
                Ok(target) => target,
                Err(error) => {
                    warn!(target: "ah_harness_vm::test_isolation::local_vm", %error, "no SSH target for artifact collection");
                    return;
                }
            };
            for artifact in artifacts {
                let guest_path = plan.config().guest_artifact_path(artifact);
                let outcome = match run_ssh_command_raw(
                    &target,
                    &guest_artifact_tar_script(&guest_path),
                    plan.timeout_for(TestIsolationStage::CollectResults),
                )
                .await
                {
                    Ok((0, archive, _)) => unpack_artifact_archive(&archive, &destination)
                        .map(|count| format!("collected ({count} entries)")),
                    Ok((status, _, stderr)) => Err(format!(
                        "guest tar exited {status}: {}",
                        tail_excerpt(&stderr, 2048)
                    )),
                    Err(error) => Err(error.to_string()),
                };
                let line = match &outcome {
                    Ok(summary) => {
                        info!(
                            target: "ah_harness_vm::test_isolation::local_vm",
                            guest = %guest_path.display(),
                            host = %destination.display(),
                            "{summary}"
                        );
                        format!("{}\t{summary}\n", guest_path.display())
                    }
                    Err(error) => {
                        warn!(
                            target: "ah_harness_vm::test_isolation::local_vm",
                            guest = %guest_path.display(),
                            %error,
                            "guest artifact not collected"
                        );
                        format!("{}\tNOT COLLECTED: {error}\n", guest_path.display())
                    }
                };
                manifest.push_str(&line);
            }
            self.append_diagnostic("guest-artifacts", &manifest).await;
            let manifest_path = destination.join("MANIFEST.txt");
            if let Err(error) = std::fs::write(&manifest_path, &manifest) {
                warn!(
                    target: "ah_harness_vm::test_isolation::local_vm",
                    path = %manifest_path.display(),
                    %error,
                    "cannot write the artifacts manifest"
                );
            }
        }

        async fn wait_for_toolchain(
            &self,
            plan: &TestIsolationPlan,
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            let timeout_secs =
                plan.timeout_for(TestIsolationStage::AwaitSyncFlush).as_secs().max(60);

            if self.is_ubuntu_nix_vm() {
                let ready_script = ubuntu_nix_ready_script(&self.config.vm_package, timeout_secs);
                self.run_ssh_checked(&ready_script, Duration::from_secs(timeout_secs + 30))
                    .await?;

                if should_copy_host_devshell_closure(&self.config.vm_package) {
                    let target = self.ssh_target().await?;
                    copy_host_devshell_closure_to_guest(
                        &target,
                        plan,
                        Duration::from_secs(timeout_secs),
                    )
                    .await?;
                }

                let probe_script = ubuntu_post_sync_preflight_script(plan);
                self.run_ssh_checked(&probe_script, Duration::from_secs(timeout_secs + 30))
                    .await?;
                return Ok(());
            }

            let script = toolchain_wait_script(&self.config.vm_package, plan, timeout_secs);

            self.run_ssh_checked(&script, Duration::from_secs(timeout_secs + 30))
                .await
                .map(|_| ())
        }
    }

    impl VmLifecycleHooks for LocalVmLifecycle {
        fn clone_golden<'a>(
            &'a self,
            plan: &'a TestIsolationPlan,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<(), Box<dyn std::error::Error + Send + Sync>>,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                let runtime_root = self.initialize_run_storage(plan).await?;
                let ssh_port = match self.config.ssh_port {
                    Some(port) => port,
                    None => pick_available_ssh_port()?,
                };
                let vm_name = plan.vm_name().to_string();
                let config = VMConfig {
                    name: vm_name.clone(),
                    vm_package: self.config.vm_package.clone(),
                    ssh_port,
                    ssh_username: self.config.ssh_username.clone(),
                    ssh_key_path: PathBuf::from(format!("result-{vm_name}/ssh-key/id_ed25519")),
                };
                let disk_gib = plan.config().caps.disk_gib;
                let vm = tokio::task::spawn_blocking(move || {
                    VMInstance::new_ephemeral(config, &runtime_root, disk_gib)
                })
                .await
                .map_err(|e| {
                    Box::new(std::io::Error::other(format!("VM build task failed: {e}")))
                        as Box<dyn std::error::Error + Send + Sync>
                })??;
                *self.vm.lock().await = Some(vm);
                Ok(())
            })
        }

        fn boot_and_wait_ssh<'a>(
            &'a self,
            plan: &'a TestIsolationPlan,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<(), Box<dyn std::error::Error + Send + Sync>>,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                let mut vm = self.vm.lock().await;
                let vm = vm.as_mut().ok_or_else(|| {
                    Box::new(std::io::Error::other("local VM has not been created"))
                        as Box<dyn std::error::Error + Send + Sync>
                })?;
                vm.start().await?;
                vm.wait_for_ssh(plan.timeout_for(TestIsolationStage::Boot)).await?;
                Ok(())
            })
        }

        fn prepare_guest<'a>(
            &'a self,
            plan: &'a TestIsolationPlan,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<(), Box<dyn std::error::Error + Send + Sync>>,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                let script = guest_capacity_preflight_script(plan);
                let result = self
                    .run_ssh(&script, plan.timeout_for(TestIsolationStage::PrepareGuest))
                    .await?;
                if result.status != 0 {
                    return Err(Box::new(std::io::Error::other(format!(
                        "guest capacity preparation failed with exit code {}; stdout: {}; stderr: {}; durable diagnostics: {}",
                        result.status,
                        result.stdout,
                        result.stderr,
                        self.diagnostic_path_for_error().await
                    )))
                        as Box<dyn std::error::Error + Send + Sync>);
                }
                // Safety-prompt test layer 1 (the per-run marker) and the
                // user namespaces the Agent Harbor sandbox needs. Fail the
                // run if the marker cannot be written: a guest without it
                // makes every layered-safety test refuse.
                let provision = guest_root_bash_command(&guest_safety_provision_script(
                    &plan.config().safety_nonce,
                ));
                self.run_ssh_checked(
                    &provision,
                    plan.timeout_for(TestIsolationStage::PrepareGuest),
                )
                .await?;
                Ok(())
            })
        }

        fn start_sync<'a>(
            &'a self,
            plan: &'a TestIsolationPlan,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<(), Box<dyn std::error::Error + Send + Sync>>,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                let target = self.ssh_target().await?;
                copy_workspace_over_ssh(
                    &target,
                    &plan.config().host_workspace,
                    &plan.config().guest_workspace,
                    plan.timeout_for(TestIsolationStage::SyncSource),
                )
                .await
            })
        }

        fn await_sync_flush<'a>(
            &'a self,
            plan: &'a TestIsolationPlan,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<(), Box<dyn std::error::Error + Send + Sync>>,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                self.wait_for_toolchain(plan).await?;
                self.copy_guest_closures(plan).await
            })
        }

        fn exec_tests<'a>(
            &'a self,
            plan: &'a TestIsolationPlan,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<i32, Box<dyn std::error::Error + Send + Sync>>,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                let timeout_duration = plan.timeout_for(TestIsolationStage::ExecTests);
                let script = exec_tests_script(&self.config.vm_package, plan);
                let result = self.run_ssh(&script, timeout_duration).await?;
                if !result.stdout.trim().is_empty() {
                    info!(
                        target: "ah_harness_vm::test_isolation::local_vm",
                        stdout = %result.stdout,
                        "guest test command stdout"
                    );
                }
                if !result.stderr.trim().is_empty() {
                    warn!(
                        target: "ah_harness_vm::test_isolation::local_vm",
                        stderr = %result.stderr,
                        "guest test command stderr"
                    );
                }
                if result.status != 0 {
                    *self.last_exec_failure.lock().await =
                        Some(GuestCommandFailure::from_result(&result));
                    self.append_diagnostic(
                        "test-command-failed",
                        &format!("exit_code={}", result.status),
                    )
                    .await;
                    self.capture_capacity_diagnostics(plan).await;
                } else {
                    *self.last_exec_failure.lock().await = None;
                }
                Ok(result.status)
            })
        }

        fn collect_results<'a>(
            &'a self,
            plan: &'a TestIsolationPlan,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<PathBuf, Box<dyn std::error::Error + Send + Sync>>,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                let timeout_duration = plan.timeout_for(TestIsolationStage::CollectResults);
                // Artifacts first: a run whose JUnit is missing is exactly
                // the one whose captured screens are needed.
                self.collect_guest_artifacts(plan).await;
                let guest_junit = path_for_guest_shell(&plan.config().guest_junit_path);
                let read_junit_command = if self.is_ubuntu_nix_vm() {
                    guest_root_bash_command(&format!("cat {guest_junit}"))
                } else {
                    format!("cat {guest_junit}")
                };
                let result = match self.run_ssh_checked(&read_junit_command, timeout_duration).await
                {
                    Ok(result) => result,
                    Err(error) => {
                        self.capture_capacity_diagnostics(plan).await;
                        let primary_failure = self.last_exec_failure.lock().await.clone();
                        let diagnostic_path = self.diagnostic_path_for_error().await;
                        let message = collection_failure_message(
                            primary_failure.as_ref(),
                            &error.to_string(),
                            &diagnostic_path,
                        );
                        return Err(Box::new(std::io::Error::other(message))
                            as Box<dyn std::error::Error + Send + Sync>);
                    }
                };
                let host_path = plan.config().host_junit_output.clone();
                if let Some(parent) = host_path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&host_path, result.stdout.as_bytes())?;
                Ok(host_path)
            })
        }

        fn teardown<'a>(
            &'a self,
            _plan: &'a TestIsolationPlan,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<(), Box<dyn std::error::Error + Send + Sync>>,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                let mut vm = self.vm.lock().await;
                let stop_result = if let Some(instance) = vm.as_mut() {
                    match instance.stop().await {
                        Ok(()) | Err(crate::VMError::ProcessNotRunning) => Ok(()),
                        Err(error) => Err(error),
                    }
                } else {
                    Ok(())
                };
                // Drop the owned TempDir even when shutdown reported an error.
                // VMInstance::Drop still terminates an owned child before the
                // runtime tree is removed.
                *vm = None;
                // Keep the cross-process lease until after QEMU and every
                // writable runtime artifact have been reclaimed.
                self.capacity_lease.lock().await.take();
                match stop_result {
                    Ok(()) => {
                        self.append_diagnostic("teardown", "runtime artifacts reclaimed").await;
                        Ok(())
                    }
                    Err(error) => {
                        self.append_diagnostic("teardown-error", &error.to_string()).await;
                        Err(Box::new(error) as Box<dyn std::error::Error + Send + Sync>)
                    }
                }
            })
        }
    }

    #[derive(Clone, Debug)]
    struct SshTarget {
        port: u16,
        username: String,
        key_path: PathBuf,
    }

    #[derive(Debug)]
    struct CommandResult {
        status: i32,
        stdout: String,
        stderr: String,
    }

    #[derive(Clone, Debug)]
    struct GuestCommandFailure {
        status: i32,
        output_excerpt: String,
    }

    impl GuestCommandFailure {
        fn from_result(result: &CommandResult) -> Self {
            let output = if result.stderr.trim().is_empty() {
                &result.stdout
            } else {
                &result.stderr
            };
            Self {
                status: result.status,
                output_excerpt: tail_excerpt(output, COMMAND_FAILURE_EXCERPT_BYTES),
            }
        }
    }

    #[derive(Debug)]
    struct HostStorageLease {
        file: std::fs::File,
        lock_path: PathBuf,
        filesystem_device: u64,
    }

    impl HostStorageLease {
        fn record_holder(&mut self, vm_name: &str, runtime_root: &Path) -> std::io::Result<()> {
            self.file.set_len(0)?;
            self.file.seek(SeekFrom::Start(0))?;
            writeln!(
                self.file,
                "pid={}\nvm={}\nruntime_root={}",
                std::process::id(),
                vm_name,
                runtime_root.display()
            )?;
            self.file.sync_all()
        }
    }

    fn capacity_lock_root(host_workspace: &Path) -> PathBuf {
        std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|path| !path.is_empty() && Path::new(path).is_absolute())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|path| !path.is_empty() && Path::new(path).is_absolute())
                    .map(|home| PathBuf::from(home).join(".cache"))
            })
            .unwrap_or_else(|| host_workspace.join("target/test-in-vm"))
            .join("agent-harbor/test-in-vm-capacity-locks")
    }

    #[cfg(unix)]
    fn filesystem_device_id(path: &Path) -> std::io::Result<u64> {
        use std::os::unix::fs::MetadataExt;

        Ok(std::fs::metadata(path)?.dev())
    }

    /// Windows counterpart of `st_dev`: the volume serial number reported by
    /// [`GetFileInformationByHandle`], which is what identifies "the same
    /// filesystem" on Windows the way `st_dev` does on Unix.
    ///
    /// `std::os::windows::fs::MetadataExt::volume_serial_number` exposes the
    /// same field but is nightly-only behind the `windows_by_handle` library
    /// feature (<https://github.com/rust-lang/rust/issues/63010>), so the
    /// documented Win32 call is used instead — the same reasoning, and the
    /// same call, as `ah-agents`' native session-file identity.
    /// <https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getfileinformationbyhandle>
    ///
    /// The handle is opened with zero desired access (a metadata query needs
    /// no read permission) plus `FILE_FLAG_BACKUP_SEMANTICS`, which is what
    /// permits opening a *directory* — `runtime_root` always is one.
    #[cfg(windows)]
    fn filesystem_device_id(path: &Path) -> std::io::Result<u64> {
        use std::os::windows::fs::OpenOptionsExt as _;
        use std::os::windows::io::AsRawHandle as _;

        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, GetFileInformationByHandle,
        };

        let directory = OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        // SAFETY: `BY_HANDLE_FILE_INFORMATION` is a plain-old-data struct of
        // integers, for which an all-zero bit pattern is a valid value.
        #[allow(unsafe_code)]
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `directory` owns a live handle for the duration of the call
        // and `info` is a correctly sized, properly aligned out-parameter.
        #[allow(unsafe_code)]
        let queried =
            unsafe { GetFileInformationByHandle(directory.as_raw_handle() as _, &raw mut info) };
        if queried == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(u64::from(info.dwVolumeSerialNumber))
    }

    #[cfg(not(any(unix, windows)))]
    fn filesystem_device_id(_path: &Path) -> std::io::Result<u64> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "the local QEMU capacity lease requires a Unix filesystem identity",
        ))
    }

    /// Byte offset of the sentinel range the Windows lease locks.
    ///
    /// Far past any plausible end of the holder record, so the lock never
    /// overlaps the bytes the contention path has to read back.
    #[cfg(windows)]
    const CAPACITY_LEASE_SENTINEL_OFFSET: u64 = 1 << 62;

    #[cfg(unix)]
    fn try_lock_capacity_lease(file: &std::fs::File) -> std::io::Result<()> {
        use fs2::FileExt as _;

        file.try_lock_exclusive()
    }

    /// Windows counterpart of the Unix `flock`.
    ///
    /// `fs2::FileExt::try_lock_exclusive` maps to `LockFileEx` over the whole
    /// file on Windows, and a Windows byte-range lock is *mandatory*: while it
    /// is held, `ReadFile` inside the range fails with `ERROR_LOCK_VIOLATION`
    /// (33) through every other handle, including handles in the same process.
    /// A whole-file lock would therefore make the holder record unreadable and
    /// strip the holder identity out of the contention error this lease exists
    /// to report. Locking one byte at a sentinel offset gives exactly the same
    /// mutual exclusion — both contenders lock the same range — while leaving
    /// the record at the start of the file readable.
    ///
    /// Contention is normalised to [`std::io::ErrorKind::WouldBlock`] so the
    /// caller sees the same kind Unix `flock` reports; Rust does not
    /// categorise `ERROR_LOCK_VIOLATION` on its own.
    /// <https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-lockfileex>
    #[cfg(windows)]
    fn try_lock_capacity_lease(file: &std::fs::File) -> std::io::Result<()> {
        use std::os::windows::io::AsRawHandle as _;

        use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION};
        use windows_sys::Win32::Storage::FileSystem::{
            LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx,
        };
        use windows_sys::Win32::System::IO::OVERLAPPED;

        // SAFETY: `file` owns a live handle for the duration of the call, and
        // `overlapped` is a zeroed stack value (`OVERLAPPED` is plain-old data,
        // so all-zero is a valid bit pattern) naming the one-byte sentinel
        // range as `LockFileEx` requires for a synchronous handle.
        #[allow(unsafe_code)]
        let locked = unsafe {
            let mut overlapped: OVERLAPPED = std::mem::zeroed();
            overlapped.Anonymous.Anonymous.Offset = CAPACITY_LEASE_SENTINEL_OFFSET as u32;
            overlapped.Anonymous.Anonymous.OffsetHigh =
                (CAPACITY_LEASE_SENTINEL_OFFSET >> 32) as u32;
            LockFileEx(
                file.as_raw_handle() as _,
                LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                0,
                1,
                0,
                &raw mut overlapped,
            )
        };
        if locked != 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        match error.raw_os_error().map(|code| code as u32) {
            Some(ERROR_LOCK_VIOLATION) | Some(ERROR_SHARING_VIOLATION) => Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                error.to_string(),
            )),
            _ => Err(error),
        }
    }

    fn acquire_host_storage_lease(
        runtime_root: &Path,
        lock_root: &Path,
    ) -> std::io::Result<HostStorageLease> {
        let filesystem_device = filesystem_device_id(runtime_root)?;
        std::fs::create_dir_all(lock_root)?;
        let lock_path = lock_root.join(format!("device-{filesystem_device}.lock"));
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)?;

        if let Err(error) = try_lock_capacity_lease(&file) {
            let mut holder = String::new();
            let _ = (&file).take(4096).read_to_string(&mut holder);
            let holder = holder.trim();
            let holder = if holder.is_empty() {
                "holder metadata unavailable"
            } else {
                holder
            };
            return Err(std::io::Error::new(
                error.kind(),
                format!(
                    "another test-in-vm run already holds the host-capacity lease for filesystem device {filesystem_device}; lock: {}; {holder}",
                    lock_path.display()
                ),
            ));
        }

        Ok(HostStorageLease {
            file,
            lock_path,
            filesystem_device,
        })
    }

    fn tail_excerpt(value: &str, maximum_bytes: usize) -> String {
        if value.len() <= maximum_bytes {
            return value.trim().to_string();
        }
        let mut start = value.len() - maximum_bytes;
        while !value.is_char_boundary(start) {
            start += 1;
        }
        format!(
            "[truncated to final {maximum_bytes} bytes]\n{}",
            value[start..].trim()
        )
    }

    fn collection_failure_message(
        primary_failure: Option<&GuestCommandFailure>,
        collection_error: &str,
        diagnostic_path: &str,
    ) -> String {
        if let Some(failure) = primary_failure {
            format!(
                "guest test command failed first with exit code {}: {}; JUnit collection then failed: {collection_error}; durable diagnostics: {diagnostic_path}",
                failure.status, failure.output_excerpt
            )
        } else {
            format!(
                "guest JUnit collection failed: {collection_error}; durable diagnostics: {diagnostic_path}"
            )
        }
    }

    fn append_diagnostic_file(path: &Path, label: &str, body: &str) -> std::io::Result<()> {
        let mut file = OpenOptions::new().append(true).open(path)?;
        writeln!(file, "\n=== {label} ===\n{body}")?;
        file.sync_data()
    }

    fn ssh_base_args(target: &SshTarget) -> Vec<String> {
        vec![
            "-p".to_string(),
            target.port.to_string(),
            "-o".to_string(),
            "StrictHostKeyChecking=no".to_string(),
            "-o".to_string(),
            "UserKnownHostsFile=/dev/null".to_string(),
            "-o".to_string(),
            "PasswordAuthentication=no".to_string(),
            "-o".to_string(),
            format!("ConnectTimeout={SSH_CONNECT_TIMEOUT_SECS}"),
            "-i".to_string(),
            target.key_path.display().to_string(),
        ]
    }

    fn ssh_command_args(target: &SshTarget, script: &str) -> Vec<String> {
        let mut args = ssh_base_args(target);
        args.push(format!("{}@localhost", target.username));
        args.push(format!("bash -lc {}", shell_escape(script)));
        args
    }

    async fn run_ssh_command(
        target: &SshTarget,
        script: &str,
        timeout_duration: Duration,
    ) -> Result<CommandResult, Box<dyn std::error::Error + Send + Sync>> {
        let args = ssh_command_args(target, script);

        let output =
            tokio::time::timeout(timeout_duration, Command::new("ssh").args(args).output())
                .await
                .map_err(|_| {
                    Box::new(std::io::Error::other(format!(
                        "ssh command timed out after {timeout_duration:?}"
                    ))) as Box<dyn std::error::Error + Send + Sync>
                })??;

        Ok(CommandResult {
            status: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    /// Like [`run_ssh_command`], but stdout stays bytes (an artifact tar
    /// stream). Returns `(status, stdout, stderr)`.
    async fn run_ssh_command_raw(
        target: &SshTarget,
        script: &str,
        timeout_duration: Duration,
    ) -> Result<(i32, Vec<u8>, String), Box<dyn std::error::Error + Send + Sync>> {
        let args = ssh_command_args(target, script);
        let output =
            tokio::time::timeout(timeout_duration, Command::new("ssh").args(args).output())
                .await
                .map_err(|_| {
                    Box::new(std::io::Error::other(format!(
                        "ssh command timed out after {timeout_duration:?}"
                    ))) as Box<dyn std::error::Error + Send + Sync>
                })??;
        Ok((
            output.status.code().unwrap_or(-1),
            output.stdout,
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ))
    }

    /// Root script for the guest: write this run's safety marker
    /// ([`SAFETY_MARKER_PATH`]) atomically, root-owned and read-only, and
    /// lift Ubuntu's AppArmor restriction on unprivileged user namespaces,
    /// which otherwise strips the capabilities the Agent Harbor sandbox
    /// needs to build its mount namespace
    /// (<https://ubuntu.com/blog/ubuntu-23-10-restricted-unprivileged-user-namespaces>).
    /// Both concern only the throwaway guest.
    ///
    /// `nonce` must satisfy [`is_valid_safety_nonce`] (the plan validated it),
    /// which makes it safe to embed unquoted.
    fn guest_safety_provision_script(nonce: &str) -> String {
        debug_assert!(is_valid_safety_nonce(nonce));
        let marker = Path::new(SAFETY_MARKER_PATH);
        let marker_dir = marker.parent().map(path_for_guest_shell).unwrap_or_default();
        let marker = path_for_guest_shell(marker);
        format!(
            r#"set -euo pipefail
failure_marker=AH_TEST_IN_VM_SAFETY_PROVISION_FAILED
marker_dir={marker_dir}
marker={marker}
if [ -L "$marker_dir" ] || {{ [ -e "$marker_dir" ] && [ ! -d "$marker_dir" ]; }}; then
  echo "$failure_marker: $marker_dir is not a plain directory" >&2
  exit 78
fi
install -d -m 0755 -o root -g root "$marker_dir"
tmp=$(mktemp "$marker_dir/.safety-nonce.XXXXXX")
printf '%s\n' {nonce} > "$tmp"
chown root:root "$tmp"
chmod 0444 "$tmp"
mv -f "$tmp" "$marker"
echo "AH_TEST_IN_VM_SAFETY_MARKER_OK path=$marker"
userns_knob=/proc/sys/kernel/apparmor_restrict_unprivileged_userns
if [ -e "$userns_knob" ] && [ "$(cat "$userns_knob")" != 0 ]; then
  sysctl -q -w kernel.apparmor_restrict_unprivileged_userns=0
  echo "AH_TEST_IN_VM_USERNS_UNRESTRICTED previous=1"
fi
"#
        )
    }

    /// `export` lines for the guest test command: the safety nonce and the
    /// copied closures.
    fn guest_test_env_exports(plan: &TestIsolationPlan) -> String {
        let mut exports = format!(
            "export {SAFETY_NONCE_ENV}={}\n",
            shell_escape(&plan.config().safety_nonce)
        );
        if !plan.config().guest_closures.is_empty() {
            let joined = plan
                .config()
                .guest_closures
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(":");
            exports.push_str(&format!(
                "export {GUEST_CLOSURES_ENV}={}\n",
                shell_escape(&joined)
            ));
        }
        exports
    }

    fn nix_copy_store_paths_args(target: &SshTarget, paths: &[PathBuf]) -> Vec<String> {
        let mut args = vec![
            "--extra-experimental-features".to_string(),
            NIX_EXPERIMENTAL_FEATURES.to_string(),
            "copy".to_string(),
            "--substitute-on-destination".to_string(),
            "--to".to_string(),
            nix_ssh_store_uri(target),
        ];
        args.extend(paths.iter().map(|p| p.display().to_string()));
        args
    }

    fn guest_closures_present_script(paths: &[PathBuf]) -> String {
        let mut script = String::from("set -euo pipefail\n");
        for path in paths {
            script.push_str(&format!(
                "test -e {path} || {{ echo \"AH_TEST_IN_VM_GUEST_CLOSURE_MISSING: \"{path} >&2; exit 66; }}\n",
                path = path_for_guest_shell(path)
            ));
        }
        script.push_str("echo AH_TEST_IN_VM_GUEST_CLOSURES_OK\n");
        script
    }

    /// Stream `guest_path` (a file or directory) as a tar archive on stdout,
    /// rooted at its file name. Runs as the SSH user, who owns the test
    /// outputs.
    fn guest_artifact_tar_script(guest_path: &Path) -> String {
        let parent = guest_path.parent().unwrap_or(Path::new("/"));
        let name = guest_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        format!(
            "set -euo pipefail\n\
             if [ ! -e {full} ]; then echo \"artifact not found: \"{full} >&2; exit 66; fi\n\
             exec tar -C {parent} -cf - -- {name}\n",
            full = path_for_guest_shell(guest_path),
            parent = path_for_guest_shell(parent),
            name = shell_escape(&name),
        )
    }

    /// Largest artifact archive accepted from the guest.
    const MAX_ARTIFACT_ARCHIVE_BYTES: u64 = 2 * GIB;

    /// Unpack a guest artifact archive into `destination`. The archive comes
    /// from the guest, so it is untrusted: only regular files and
    /// directories are unpacked, through [`tar::Entry::unpack_in`], which
    /// refuses absolute paths and `..` and never writes through a symbolic
    /// link outside `destination`; links and special files are skipped.
    /// Returns the number of entries unpacked.
    fn unpack_artifact_archive(archive: &[u8], destination: &Path) -> Result<usize, String> {
        let mut reader = tar::Archive::new(std::io::Cursor::new(archive));
        let mut unpacked = 0;
        let mut total: u64 = 0;
        for entry in reader.entries().map_err(|e| format!("read archive: {e}"))? {
            let mut entry = entry.map_err(|e| format!("read archive entry: {e}"))?;
            let kind = entry.header().entry_type();
            if !(kind.is_file() || kind.is_dir()) {
                continue;
            }
            total = total.saturating_add(entry.size());
            if total > MAX_ARTIFACT_ARCHIVE_BYTES {
                return Err(format!(
                    "archive exceeds {MAX_ARTIFACT_ARCHIVE_BYTES} bytes"
                ));
            }
            let path = entry.path().map_err(|e| format!("entry path: {e}"))?.into_owned();
            let inside = entry
                .unpack_in(destination)
                .map_err(|e| format!("unpack {}: {e}", path.display()))?;
            if !inside {
                return Err(format!("entry {} escapes the destination", path.display()));
            }
            unpacked += 1;
        }
        Ok(unpacked)
    }

    async fn copy_host_devshell_closure_to_guest(
        target: &SshTarget,
        plan: &TestIsolationPlan,
        timeout_duration: Duration,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let args = nix_copy_devshell_args(target, plan);
        let ssh_options = nix_ssh_options(target);
        let output = tokio::time::timeout(
            timeout_duration,
            Command::new("nix").args(&args).env("NIX_SSHOPTS", ssh_options).output(),
        )
        .await
        .map_err(|_| {
            Box::new(std::io::Error::other(format!(
                "host-to-guest devshell closure copy timed out after {timeout_duration:?}"
            ))) as Box<dyn std::error::Error + Send + Sync>
        })??;

        if !output.status.success() {
            return Err(Box::new(std::io::Error::other(format!(
                "host-to-guest devshell closure copy failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ))));
        }

        Ok(())
    }

    fn nix_copy_devshell_args(target: &SshTarget, plan: &TestIsolationPlan) -> Vec<String> {
        vec![
            "--extra-experimental-features".to_string(),
            NIX_EXPERIMENTAL_FEATURES.to_string(),
            "copy".to_string(),
            "--no-write-lock-file".to_string(),
            "--substitute-on-destination".to_string(),
            "--to".to_string(),
            nix_ssh_store_uri(target),
            host_devshell_installable(&plan.config().host_workspace),
        ]
    }

    fn nix_ssh_store_uri(target: &SshTarget) -> String {
        format!(
            "ssh-ng://{}@localhost?ssh-key={}&remote-program={}&compress=true",
            target.username,
            store_query_value(&target.key_path.display().to_string()),
            store_query_value(REMOTE_NIX_DAEMON)
        )
    }

    fn nix_ssh_options(target: &SshTarget) -> String {
        format!(
            "-p {} -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o PasswordAuthentication=no -o ConnectTimeout={SSH_CONNECT_TIMEOUT_SECS}",
            target.port
        )
    }

    fn store_query_value(value: &str) -> String {
        value
            .bytes()
            .map(|byte| match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                    (byte as char).to_string()
                }
                _ => format!("%{byte:02X}"),
            })
            .collect()
    }

    async fn copy_workspace_over_ssh(
        target: &SshTarget,
        host_workspace: &Path,
        guest_workspace: &Path,
        timeout_duration: Duration,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let snapshot_host_workspace = host_workspace.to_path_buf();
        let snapshot = tokio::task::spawn_blocking(move || {
            build_isolated_git_snapshot(snapshot_host_workspace)
        })
        .await
        .map_err(|error| {
            Box::new(std::io::Error::other(format!(
                "isolated Git source-state builder panicked: {error}"
            ))) as Box<dyn std::error::Error + Send + Sync>
        })?
        .map_err(|error| {
            Box::new(std::io::Error::other(format!(
                "building isolated Git source state failed: {error:#}"
            ))) as Box<dyn std::error::Error + Send + Sync>
        })?;
        let baseline_head = snapshot
            .repositories()
            .iter()
            .find(|repository| repository.relative_path.as_os_str().is_empty())
            .map(|repository| repository.head_oid.as_str())
            .ok_or_else(|| {
                Box::new(std::io::Error::other(
                    "isolated source snapshot has no superproject repository record",
                )) as Box<dyn std::error::Error + Send + Sync>
            })?;
        info!(
            format_version = snapshot.stats().format_version,
            repositories = snapshot.stats().repository_count,
            tracked_entries = snapshot.stats().tracked_entry_count,
            materialized_entries = snapshot.stats().materialized_entry_count,
            git_metadata_bytes = snapshot.stats().git_metadata_bytes,
            pack_bytes = snapshot.stats().pack_bytes,
            baseline_head,
            "prepared isolated Git source-state snapshot"
        );

        let destination_parent = guest_workspace.parent().ok_or_else(|| {
            Box::new(std::io::Error::other(format!(
                "guest workspace has no parent: {}",
                guest_workspace.display()
            ))) as Box<dyn std::error::Error + Send + Sync>
        })?;
        let destination_parent = path_for_guest_shell(destination_parent);
        let prepare = format!(
            "set -euo pipefail; command -v realpath >/dev/null; test -d {destination_parent}; test ! -L {destination_parent}; test \"$(realpath -e -- {destination_parent})\" = {destination_parent}"
        );
        let prepare_result = run_ssh_command(target, &prepare, timeout_duration).await?;
        if prepare_result.status != 0 {
            return Err(Box::new(std::io::Error::other(format!(
                "failed to prepare guest workspace parent: {}",
                prepare_result.stderr
            ))));
        }

        let copy_script = workspace_copy_script(
            target,
            snapshot.workspace_path(),
            guest_workspace,
            baseline_head,
        )?;
        let mut copy_command = Command::new("bash");
        copy_command.kill_on_drop(true).arg("-lc").arg(copy_script);
        let output = tokio::time::timeout(timeout_duration, copy_command.output()).await.map_err(
            |_| {
                Box::new(std::io::Error::other(format!(
                    "workspace copy timed out after {timeout_duration:?}"
                ))) as Box<dyn std::error::Error + Send + Sync>
            },
        )??;

        if !output.status.success() {
            return Err(Box::new(std::io::Error::other(format!(
                "workspace copy into guest failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ))));
        }

        Ok(())
    }

    fn workspace_copy_script(
        target: &SshTarget,
        generated_workspace: &Path,
        guest_workspace: &Path,
        baseline_head: &str,
    ) -> std::io::Result<String> {
        validate_guest_workspace_path(guest_workspace)?;
        if !matches!(baseline_head.len(), 40 | 64)
            || !baseline_head
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "source-state baseline HEAD must be a canonical SHA-1 or SHA-256 object ID",
            ));
        }
        let generated_workspace = generated_workspace.to_str().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "generated source-state path is not valid UTF-8 for the transfer shell",
            )
        })?;
        let generated_workspace = shell_escape(generated_workspace);
        let remote = shell_escape(&format!("{}@localhost", target.username));
        let remote_extract = shell_escape(&guest_source_state_install_script(
            guest_workspace,
            baseline_head,
        ));
        let key_path = shell_escape(&target.key_path.display().to_string());

        Ok(format!(
            r#"
set -euo pipefail
tar -C {generated_workspace} --sort=name --format=posix --pax-option=delete=atime,delete=ctime --mtime=@0 --owner=0 --group=0 --numeric-owner -cf - . | \
ssh -p {port} \
  -o StrictHostKeyChecking=no \
  -o UserKnownHostsFile=/dev/null \
  -o PasswordAuthentication=no \
  -o ConnectTimeout={SSH_CONNECT_TIMEOUT_SECS} \
  -i {key_path} \
  {remote} \
  {remote_extract}
"#,
            port = target.port,
        ))
    }

    fn guest_source_state_install_script(destination: &Path, baseline_head: &str) -> String {
        let destination_path = path_for_guest_shell(destination);
        let destination_parent =
            path_for_guest_shell(destination.parent().expect("validated guest workspace parent"));
        let destination_name = shell_escape(
            destination
                .file_name()
                .and_then(std::ffi::OsStr::to_str)
                .expect("validated UTF-8 guest workspace basename"),
        );
        let baseline_head = shell_escape(baseline_head);
        format!(
            r#"set -euo pipefail
destination={destination_path}
destination_parent={destination_parent}
destination_name={destination_name}
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_COMMON_DIR GIT_CEILING_DIRECTORIES GIT_CONFIG_PARAMETERS GIT_CONFIG_COUNT
git_safe() {{
  GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null GIT_ATTR_NOSYSTEM=1 GIT_TERMINAL_PROMPT=0 GIT_OPTIONAL_LOCKS=0 GIT_NO_REPLACE_OBJECTS=1 GIT_NO_LAZY_FETCH=1 GIT_PROTOCOL_FROM_USER=0 \
    command git -c core.hooksPath=/dev/null -c core.fsmonitor=false -c protocol.allow=never "$@"
}}
test -d "$destination_parent"
test ! -L "$destination_parent"
test "$(realpath -e -- "$destination_parent")" = "$destination_parent"
staging=$(mktemp -d "$destination_parent/.${{destination_name}}.source-state.XXXXXX")
cleanup() {{
  if [[ -n "$staging" && ( -e "$staging" || -L "$staging" ) ]]; then
    rm -rf -- "$staging"
  fi
}}
trap cleanup EXIT HUP INT TERM
if [[ -e "$destination" || -L "$destination" ]]; then
  echo "refusing to replace existing guest workspace: $destination" >&2
  exit 1
fi
tar -C "$staging" --no-same-owner --no-same-permissions --no-overwrite-dir --keep-directory-symlink --delay-directory-restore -xf -
test "$(git_safe -C "$staging" rev-parse --verify HEAD)" = {baseline_head}
test "$(git_safe -C "$staging" rev-parse --is-shallow-repository)" = true
git_safe -C "$staging" status --porcelain=v1 --untracked-files=no --ignore-submodules=none >/dev/null
submodule_status=$(git_safe -C "$staging" submodule status --recursive)
while IFS= read -r submodule_line; do
  case "$submodule_line" in
    -*) echo "uninitialized submodule in transferred source state: $submodule_line" >&2; exit 1 ;;
    U*) echo "conflicted submodule in transferred source state: $submodule_line" >&2; exit 1 ;;
  esac
done <<< "$submodule_status"
git_safe -C "$staging" submodule foreach --quiet --recursive 'test "$(GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null GIT_ATTR_NOSYSTEM=1 GIT_TERMINAL_PROMPT=0 GIT_OPTIONAL_LOCKS=0 GIT_NO_REPLACE_OBJECTS=1 GIT_NO_LAZY_FETCH=1 GIT_PROTOCOL_FROM_USER=0 git -c core.hooksPath=/dev/null -c core.fsmonitor=false -c protocol.allow=never rev-parse --is-shallow-repository)" = true'
sync -f "$staging"
mv -T --no-clobber -- "$staging" "$destination"
if [[ -e "$staging" || -L "$staging" ]]; then
  echo "atomic guest workspace install did not move staging into place" >&2
  exit 1
fi
staging=
test "$(git_safe -C "$destination" rev-parse --verify HEAD)" = {baseline_head}
sync -f "$destination_parent"
trap - EXIT HUP INT TERM
echo AH_TEST_IN_VM_SOURCE_STATE_TRANSFER_OK head={baseline_head}"#
        )
    }

    /// Absolute path of a `tar` that implements the GNU long options the
    /// legacy tracked-archive regression pins.
    ///
    /// Naming the program `tar` and letting something else resolve it is not
    /// portable, and the two resolutions this regression used disagreed with
    /// each other on two of the three CI platforms:
    ///
    /// * `Command::new("tar")` searches the **test process** `PATH`. On
    ///   Windows that finds `C:\Windows\System32\tar.exe`, which is
    ///   libarchive's bsdtar and answers
    ///   `tar.exe: Option --no-overwrite-dir is not supported`.
    /// * `bash -lc` runs a **login** shell. On Darwin `/etc/profile`
    ///   evaluates `/usr/libexec/path_helper -s`, which rebuilds `PATH` with
    ///   `/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin` in *front* of
    ///   everything the process inherited. The macOS CI runner inherits GNU
    ///   tar at `PATH` position 126 and `/usr/bin` last, so the login shell
    ///   silently substitutes `/usr/bin/tar` — bsdtar again, which answers
    ///   `tar: Option --verbatim-files-from is not supported` and writes a
    ///   zero-byte archive.
    ///   <https://ss64.com/mac/path_helper.html>
    ///
    /// Resolving the binary once, here, and handing that absolute path to
    /// every `tar` invocation of a test makes create, extract and list
    /// provably the same program on every host, independent of shell startup
    /// semantics. The process `PATH` is searched first because that is the
    /// environment the rest of the test runs in; the login shell is consulted
    /// only as a fallback, because on Windows the MSYS GNU tar is reachable
    /// through `/etc/profile` even when the Windows `PATH` does not list it.
    ///
    /// Every candidate is confirmed with `--version` before it is accepted, so
    /// a bsdtar encountered on either search path is rejected rather than
    /// used.
    #[cfg(test)]
    fn gnu_tar_program() -> &'static Path {
        static RESOLVED: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

        fn is_gnu_tar(candidate: &Path) -> Result<bool, String> {
            let output = std::process::Command::new(candidate)
                .arg("--version")
                .reliable_output()
                .map_err(|error| error.to_string())?;
            Ok(output.status.success()
                && String::from_utf8_lossy(&output.stdout).contains("GNU tar"))
        }

        RESOLVED
            .get_or_init(|| {
                let mut rejected: Vec<String> = Vec::new();
                let path_var = std::env::var_os("PATH").unwrap_or_default();
                for directory in std::env::split_paths(&path_var) {
                    for stem in ["tar", "gtar"] {
                        let mut candidate = directory.join(stem);
                        if cfg!(windows) {
                            candidate.set_extension("exe");
                        }
                        if !candidate.is_file() {
                            continue;
                        }
                        match is_gnu_tar(&candidate) {
                            Ok(true) => return candidate,
                            Ok(false) => {
                                rejected.push(format!("{}: not GNU tar", candidate.display()))
                            }
                            Err(error) => {
                                rejected.push(format!("{}: {error}", candidate.display()))
                            }
                        }
                    }
                }

                // Fallback: ask a login shell, which is how the Windows leg of
                // this regression has been reaching the MSYS GNU tar. The
                // answer is translated back through `cygpath -m` where that
                // exists, because a MSYS `/usr/bin/tar` is not a path the
                // Windows process loader can open.
                let lookup = "p=$(command -v tar) || exit 1; \
                              if command -v cygpath >/dev/null 2>&1; \
                              then cygpath -m \"$p\"; \
                              else printf '%s\\n' \"$p\"; fi";
                match std::process::Command::new("bash").arg("-lc").arg(lookup).reliable_output() {
                    Ok(output) if output.status.success() => {
                        let resolved = String::from_utf8_lossy(&output.stdout).trim().to_string();
                        if !resolved.is_empty() {
                            let candidate = std::path::PathBuf::from(&resolved);
                            match is_gnu_tar(&candidate) {
                                Ok(true) => return candidate,
                                Ok(false) => {
                                    rejected.push(format!("{resolved} (login shell): not GNU tar"))
                                }
                                Err(error) => {
                                    rejected.push(format!("{resolved} (login shell): {error}"))
                                }
                            }
                        }
                    }
                    Ok(output) => rejected.push(format!(
                        "login shell `command -v tar` exited with {}",
                        output.status
                    )),
                    Err(error) => rejected.push(format!("login shell lookup failed: {error}")),
                }

                panic!(
                    "this regression pins GNU-only tar options and therefore requires GNU tar; \
                     rejected candidates: [{}]",
                    rejected.join("; ")
                );
            })
            .as_path()
    }

    // Retained only for the focused regression that proves the predecessor's
    // tracked-byte archive excluded ignored and untracked sparse files. The
    // production transfer now archives a checkout produced by
    // `build_isolated_git_snapshot`, which has stronger Git-state invariants.
    //
    // `tar_program` is the shell spelling of [`gnu_tar_program`]. The option
    // set is deliberately unchanged: it is exactly what this regression pins,
    // and pinning it is only meaningful against a tar that implements it.
    #[cfg(test)]
    fn legacy_git_tracked_archive_command(host_workspace: &Path, tar_program: &str) -> String {
        let host_workspace = shell_escape(&host_workspace.display().to_string());
        let tar = shell_escape(tar_program);
        format!(
            r#"git -C {host_workspace} ls-files -z --cached --recurse-submodules | \
while IFS= read -r -d '' tracked_path; do
  if [[ -e {host_workspace}/"$tracked_path" || -L {host_workspace}/"$tracked_path" ]]; then
    printf '%s\0' "$tracked_path"
  fi
done | {tar} -C {host_workspace} --null --verbatim-files-from --no-recursion --files-from - -cf -"#
        )
    }

    /// Validate a path that will name a workspace **inside the guest**.
    ///
    /// The guest is always a POSIX system, so absoluteness has to be judged
    /// with POSIX rules regardless of what the host runs.
    /// [`Path::is_absolute`] applies *host* rules: on Windows it is `false`
    /// for `/home/agent/agent-harbor` because there is no drive prefix, so
    /// driving the harness from a Windows host rejected every legitimate
    /// guest path. `Path::components()` is the portable equivalent — for a
    /// prefix-free, `/`-separated path it yields the identical
    /// `[RootDir, Normal(..), ..]` sequence on both platforms, and it is
    /// already the shape this function requires below. A host-style
    /// `C:\...` path still fails, because its leading
    /// [`std::path::Component::Prefix`] is not an accepted component.
    ///
    /// On Unix `path.is_absolute()` is exactly "the first component is
    /// `RootDir`", so the accepted set and the error messages are unchanged
    /// there.
    fn validate_guest_workspace_path(path: &Path) -> std::io::Result<()> {
        let posix_absolute = matches!(
            path.components().next(),
            Some(std::path::Component::RootDir)
        );
        if !posix_absolute || path.parent().is_none() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "guest workspace must be an absolute path with a parent: {}",
                    path.display()
                ),
            ));
        }
        let mut saw_root = false;
        for component in path.components() {
            match component {
                std::path::Component::RootDir if !saw_root => saw_root = true,
                std::path::Component::Normal(value) if saw_root && value.to_str().is_some() => {}
                _ => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!(
                            "guest workspace has an unsafe path component: {}",
                            path.display()
                        ),
                    ));
                }
            }
        }
        if path.file_name().and_then(std::ffi::OsStr::to_str).is_none() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("guest workspace needs a UTF-8 basename: {}", path.display()),
            ));
        }
        Ok(())
    }

    fn pick_available_ssh_port() -> std::io::Result<u16> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        drop(listener);
        Ok(port)
    }

    fn is_ubuntu_nix_vm_package(vm_package: &str) -> bool {
        matches!(
            vm_package,
            GENERIC_NIX_UBUNTU_PACKAGE | PRIMED_NIX_UBUNTU_CI_PACKAGE
        )
    }

    fn should_copy_host_devshell_closure(vm_package: &str) -> bool {
        vm_package == GENERIC_NIX_UBUNTU_PACKAGE
    }

    fn guest_capacity_preflight_script(plan: &TestIsolationPlan) -> String {
        let requirement = guest_capacity_requirement(plan.config());
        let requested_bytes = u64::from(plan.config().caps.disk_gib).saturating_mul(GIB);
        format!(
            r#"
set -euo pipefail
failure_marker=AH_TEST_IN_VM_CAPACITY_PREFLIGHT_FAILED
for required_tool in findmnt lsblk blockdev df; do
  if ! command -v "$required_tool" >/dev/null 2>&1; then
    echo "$failure_marker: required tool missing: $required_tool" >&2
    exit 78
  fi
done
if ! sudo -n true >/dev/null 2>&1; then
  echo "$failure_marker: passwordless sudo is required to grow the per-run root filesystem" >&2
  exit 126
fi

root_source=$(findmnt -n -o SOURCE /)
root_device=$(readlink -f "$root_source")
root_fstype=$(findmnt -n -o FSTYPE /)
if [ ! -b "$root_device" ]; then
  echo "$failure_marker: root source is not a block device: $root_source -> $root_device" >&2
  exit 78
fi
parent_name=$(lsblk -nro PKNAME "$root_device" | head -n 1)
part_number=$(lsblk -nro PARTN "$root_device" | head -n 1)
if [ -z "$parent_name" ] || [ -z "$part_number" ]; then
  echo "$failure_marker: cannot identify parent disk/partition for $root_device" >&2
  lsblk -b -o NAME,TYPE,SIZE,FSTYPE,MOUNTPOINTS >&2 || true
  exit 78
fi
parent_device=/dev/$parent_name
disk_bytes=$(sudo -n blockdev --getsize64 "$parent_device")
partition_bytes=$(sudo -n blockdev --getsize64 "$root_device")
requested_bytes={requested_bytes}
one_gib={GIB}
if [ "$disk_bytes" -lt $((requested_bytes - one_gib)) ]; then
  echo "$failure_marker: block device has $disk_bytes bytes, requested approximately $requested_bytes" >&2
  exit 78
fi
if [ $((disk_bytes - partition_bytes)) -gt "$one_gib" ]; then
  if ! command -v growpart >/dev/null 2>&1; then
    echo "$failure_marker: growpart is required to expand $root_device to the sparse runtime disk" >&2
    exit 78
  fi
  if ! grow_output=$(sudo -n growpart "$parent_device" "$part_number" 2>&1); then
    case "$grow_output" in
      NOCHANGE:*) printf '%s\n' "$grow_output" ;;
      *)
        echo "$failure_marker: growpart failed for $parent_device partition $part_number" >&2
        printf '%s\n' "$grow_output" >&2
        exit 78
        ;;
    esac
  fi
fi

case "$root_fstype" in
  ext2|ext3|ext4)
    if ! command -v resize2fs >/dev/null 2>&1; then
      echo "$failure_marker: resize2fs is required for $root_fstype" >&2
      exit 78
    fi
    sudo -n resize2fs "$root_device"
    ;;
  xfs)
    if ! command -v xfs_growfs >/dev/null 2>&1; then
      echo "$failure_marker: xfs_growfs is required for $root_fstype" >&2
      exit 78
    fi
    sudo -n xfs_growfs /
    ;;
  btrfs)
    if ! command -v btrfs >/dev/null 2>&1; then
      echo "$failure_marker: btrfs is required for $root_fstype" >&2
      exit 78
    fi
    sudo -n btrfs filesystem resize max /
    ;;
  *)
    echo "$failure_marker: unsupported root filesystem for deterministic growth: $root_fstype" >&2
    exit 78
    ;;
esac

read -r total_bytes free_bytes < <(df -B1 --output=size,avail / | awk 'NR == 2 {{ print $1, $2 }}')
min_total_bytes={min_total_bytes}
min_free_bytes={min_free_bytes}
if [ -z "${{total_bytes:-}}" ] || [ -z "${{free_bytes:-}}" ]; then
  echo "$failure_marker: df did not return numeric total/free capacity" >&2
  exit 78
fi
if [ "$total_bytes" -lt "$min_total_bytes" ] || [ "$free_bytes" -lt "$min_free_bytes" ]; then
  echo "$failure_marker: total=$total_bytes minimum_total=$min_total_bytes free=$free_bytes minimum_free=$min_free_bytes" >&2
  df -h / >&2 || true
  df -i / >&2 || true
  lsblk -b -o NAME,TYPE,SIZE,FSTYPE,MOUNTPOINTS >&2 || true
  exit 78
fi
echo "AH_TEST_IN_VM_CAPACITY_PREFLIGHT_OK requested_bytes=$requested_bytes total_bytes=$total_bytes free_bytes=$free_bytes"
"#,
            min_total_bytes = requirement.min_total_bytes,
            min_free_bytes = requirement.min_free_bytes,
        )
    }

    fn capacity_diagnostic_script(plan: &TestIsolationPlan) -> String {
        let guest_workspace = path_for_guest_shell(&plan.config().guest_workspace);
        format!(
            r#"
set +e
echo AH_TEST_IN_VM_CAPACITY_DIAGNOSTICS
date -Iseconds
df -h /
df -i /
lsblk -b -o NAME,TYPE,SIZE,FSTYPE,FSAVAIL,MOUNTPOINTS
du -sh {guest_workspace} {guest_workspace}/target /nix/store /home/agent/.cache 2>&1
"#,
        )
    }

    fn toolchain_wait_script(
        vm_package: &str,
        plan: &TestIsolationPlan,
        timeout_secs: u64,
    ) -> String {
        let guest_workspace = path_for_guest_shell(&plan.config().guest_workspace);
        let guest_flake_ref = flake_path_ref(&plan.config().guest_workspace);
        let toolchain_probe =
            nix_develop_command(&guest_flake_ref, devshell_source_state_probe_command());
        let fuse_preflight = guest_fuse_preflight_script();

        if vm_package == AH_TEST_GUEST_PACKAGE {
            format!(
                r#"
set -euo pipefail
deadline=$((SECONDS + {timeout_secs}))
while [ ! -f /etc/ah-toolchain-installed ]; do
  if [ "$SECONDS" -ge "$deadline" ]; then
    echo "timed out waiting for /etc/ah-toolchain-installed" >&2
    exit 124
  fi
  sleep 5
done
cd {guest_workspace}
cargo --version >/dev/null
cargo nextest --version >/dev/null
just --version >/dev/null
{fuse_preflight}
git rev-parse --verify HEAD >/dev/null
test "$(git rev-parse --is-shallow-repository)" = true
git status --porcelain=v1 --untracked-files=no --ignore-submodules=none >/dev/null
git submodule status --recursive >/dev/null
cargo metadata --no-deps --format-version 1 --manifest-path platform/Cargo.toml >/dev/null
echo AH_TEST_IN_VM_SOURCE_STATE_PREFLIGHT_OK
"#,
            )
        } else if is_ubuntu_nix_vm_package(vm_package) {
            format!(
                r#"
{ready}
{post_sync_preflight}
"#,
                ready = ubuntu_nix_ready_script(vm_package, timeout_secs),
                post_sync_preflight = ubuntu_post_sync_preflight_script(plan),
            )
        } else {
            format!(
                r#"
set -euo pipefail
deadline=$((SECONDS + {timeout_secs}))
while true; do
  if [ -f /etc/profile.d/nix.sh ]; then
    . /etc/profile.d/nix.sh
  fi
  if command -v nix >/dev/null 2>&1; then
    break
  fi
  if [ "$SECONDS" -ge "$deadline" ]; then
    echo "timed out waiting for Nix in generic Linux VM" >&2
    exit 124
  fi
  sleep 5
done
cd {guest_workspace}
{fuse_preflight}
{toolchain_probe}
"#,
            )
        }
    }

    fn guest_fuse_preflight_script() -> String {
        guest_fuse_preflight_script_for("/dev/fuse", "/etc/fuse.conf")
    }

    fn guest_fuse_preflight_script_for(fuse_device: &str, fuse_conf: &str) -> String {
        let fuse_device = shell_escape(fuse_device);
        let fuse_conf = shell_escape(fuse_conf);
        format!(
            r#"set -euo pipefail
fuse_failure_marker=AH_TEST_IN_VM_FUSE_PREFLIGHT_FAILED
fuse_device={fuse_device}
fuse_conf={fuse_conf}
if [ "$(uname -s)" != Linux ]; then
  echo "$fuse_failure_marker: selected real guest is not Linux" >&2
  exit 70
fi
fuse_uid=$(id -u)
if [ "$fuse_uid" -eq 0 ]; then
  echo "$fuse_failure_marker: tests must run as the non-root SSH user" >&2
  exit 70
fi
if ! command -v fusermount3 >/dev/null 2>&1; then
  echo "$fuse_failure_marker: fuse3 userspace helper fusermount3 is missing" >&2
  exit 70
fi
if [ ! -c "$fuse_device" ]; then
  echo "$fuse_failure_marker: FUSE character device is missing: $fuse_device" >&2
  exit 70
fi
if [ ! -r "$fuse_device" ] || [ ! -w "$fuse_device" ]; then
  echo "$fuse_failure_marker: FUSE device is not readable and writable by uid $fuse_uid: $fuse_device" >&2
  exit 70
fi
if ! (exec 9<>"$fuse_device") 2>/dev/null; then
  echo "$fuse_failure_marker: non-root uid $fuse_uid cannot open $fuse_device read-write" >&2
  exit 70
fi
if [ ! -r "$fuse_conf" ]; then
  echo "$fuse_failure_marker: FUSE policy is not readable: $fuse_conf" >&2
  exit 70
fi
active_fuse_directives=$(awk '
  {{
    trimmed = $0
    sub(/^[[:space:]]*/, "", trimmed)
    if (trimmed !~ /^#/ && (trimmed == "user_allow_other" || trimmed ~ /^user_allow_other[[:space:]]/)) count++
  }}
  END {{ print count + 0 }}
' "$fuse_conf")
if [ "$active_fuse_directives" -ne 1 ]; then
  echo "$fuse_failure_marker: expected exactly one active user_allow_other directive in $fuse_conf, found $active_fuse_directives" >&2
  exit 70
fi
if [ -n "${{AH_TEST_FUSE_UNAVAILABLE:-}}" ]; then
  echo "$fuse_failure_marker: skip reason was already exported: $AH_TEST_FUSE_UNAVAILABLE" >&2
  exit 70
fi
echo "AH_TEST_IN_VM_FUSE_PREFLIGHT_OK uid=$fuse_uid device=$fuse_device active_user_allow_other=$active_fuse_directives"
"#,
        )
    }

    fn ubuntu_nix_ready_script(vm_package: &str, timeout_secs: u64) -> String {
        let sudo_preflight = passwordless_sudo_preflight_snippet();
        let primed_probe = if vm_package == PRIMED_NIX_UBUNTU_CI_PACKAGE {
            " && test -f /etc/ah-ci-devshell-primed"
        } else {
            ""
        };
        let root_nix_probe = guest_root_bash_command(&format!(
            r#"
set -euo pipefail
if [ -f /etc/profile.d/nix.sh ]; then
  . /etc/profile.d/nix.sh
fi
command -v nix >/dev/null 2>&1 && test -f /etc/ah-nix-cache-configured{primed_probe}
"#,
        ));
        format!(
            r#"
set -euo pipefail
{sudo_preflight}
deadline=$((SECONDS + {timeout_secs}))
while true; do
  if {root_nix_probe} >/dev/null 2>&1; then
    break
  fi
  if [ "$SECONDS" -ge "$deadline" ]; then
    echo "timed out waiting for Nix in generic Linux VM" >&2
    exit 124
  fi
  sleep 5
done
"#,
        )
    }

    fn ubuntu_post_sync_preflight_script(plan: &TestIsolationPlan) -> String {
        format!(
            "{}\n{}",
            guest_fuse_preflight_script(),
            ubuntu_user_toolchain_probe_script(plan)
        )
    }

    fn ubuntu_user_toolchain_probe_script(plan: &TestIsolationPlan) -> String {
        let guest_workspace = path_for_guest_shell(&plan.config().guest_workspace);
        let guest_flake_ref = flake_path_ref_for_shell(&plan.config().guest_workspace);
        let toolchain_probe =
            nix_develop_command(&guest_flake_ref, devshell_source_state_probe_command());
        format!(
            r#"
set -euo pipefail
if [ -f /etc/profile.d/nix.sh ]; then
  . /etc/profile.d/nix.sh
fi
cd {guest_workspace}
{toolchain_probe}
"#,
        )
    }

    fn devshell_source_state_probe_command() -> &'static str {
        r#"sh -lc 'set -euo pipefail
cargo --version >/dev/null
cargo nextest --version >/dev/null
just --version >/dev/null
git rev-parse --verify HEAD >/dev/null
test "$(git rev-parse --is-shallow-repository)" = true
git status --porcelain=v1 --untracked-files=no --ignore-submodules=none >/dev/null
git submodule status --recursive >/dev/null
cargo metadata --no-deps --format-version 1 --manifest-path platform/Cargo.toml >/dev/null
echo AH_TEST_IN_VM_SOURCE_STATE_PREFLIGHT_OK'"#
    }

    fn exec_tests_script(vm_package: &str, plan: &TestIsolationPlan) -> String {
        let guest_workspace = path_for_guest_shell(&plan.config().guest_workspace);
        let guest_flake_ref = flake_path_ref(&plan.config().guest_workspace);
        let junit_parent = plan
            .config()
            .guest_junit_path
            .parent()
            .map(path_for_guest_shell)
            .unwrap_or_else(|| ".".to_string());
        let guest_command = shell_words(&plan.config().guest_test_command());
        let safety_exports = guest_test_env_exports(plan);

        if vm_package == AH_TEST_GUEST_PACKAGE {
            format!(
                r#"
set -uo pipefail
cd {guest_workspace}
mkdir -p {junit_parent}
export NEXTEST_EXPERIMENTAL_LIBTEST_JSON=1
export AH_TEST_FUSE_REQUIRED=1
{safety_exports}
{guest_command}
"#,
            )
        } else if is_ubuntu_nix_vm_package(vm_package) {
            let guest_flake_ref = flake_path_ref_for_shell(&plan.config().guest_workspace);
            let nix_command = nix_develop_command(&guest_flake_ref, &guest_command);
            format!(
                r#"
	set -uo pipefail
	if [ -f /etc/profile.d/nix.sh ]; then
	  . /etc/profile.d/nix.sh
	fi
	cd {guest_workspace} || exit 1
	mkdir -p {junit_parent} || exit 1
	export SHELL=/bin/bash
	export NEXTEST_EXPERIMENTAL_LIBTEST_JSON=1
	export AH_TEST_FUSE_REQUIRED=1
	{safety_exports}
	{nix_command}
	"#,
            )
        } else {
            let nix_command = nix_develop_command(&guest_flake_ref, &guest_command);
            format!(
                r#"
set -uo pipefail
if [ -f /etc/profile.d/nix.sh ]; then
  . /etc/profile.d/nix.sh
fi
cd {guest_workspace}
mkdir -p {junit_parent}
export NEXTEST_EXPERIMENTAL_LIBTEST_JSON=1
export AH_TEST_FUSE_REQUIRED=1
{safety_exports}
{nix_command}
"#,
            )
        }
    }

    fn passwordless_sudo_preflight_snippet() -> &'static str {
        r#"if ! sudo -n true >/dev/null 2>&1; then
  echo "passwordless sudo is required for ubuntu-2404-vm-with-nix test runs" >&2
  exit 126
fi"#
    }

    fn guest_root_bash_command(script: &str) -> String {
        format!(
            "sudo -n env HOME=/root USER=root LOGNAME=root bash -lc {}",
            shell_escape(script)
        )
    }

    fn path_for_guest_shell(path: &Path) -> String {
        shell_escape(&path.display().to_string())
    }

    fn shell_words(args: &[String]) -> String {
        args.iter().map(|arg| shell_escape(arg)).collect::<Vec<_>>().join(" ")
    }

    fn flake_path_ref(path: &Path) -> String {
        format!("path:{}", path.display())
    }

    fn flake_path_ref_for_shell(path: &Path) -> String {
        format!("{}#{}", flake_path_ref(path), GENERIC_NIX_DEVSHELL)
    }

    fn host_devshell_installable(path: &Path) -> String {
        format!(
            "{}#devShells.x86_64-linux.{}",
            flake_path_ref(path),
            GENERIC_NIX_DEVSHELL
        )
    }

    fn nix_develop_command(flake_ref: &str, command: &str) -> String {
        format!(
            "nix --extra-experimental-features {} develop {} -c {command}",
            shell_escape(NIX_EXPERIMENTAL_FEATURES),
            shell_escape(flake_ref)
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use ah_process_output::ReliableOutput;
        use std::process::Command as StdCommand;
        use std::sync::atomic::{AtomicU64, Ordering};

        static TEST_LOG_SEQUENCE: AtomicU64 = AtomicU64::new(0);

        struct LocalVmTestLog {
            path: PathBuf,
        }

        impl std::ops::Deref for LocalVmTestLog {
            type Target = Path;

            fn deref(&self) -> &Self::Target {
                &self.path
            }
        }

        impl AsRef<Path> for LocalVmTestLog {
            fn as_ref(&self) -> &Path {
                &self.path
            }
        }

        impl Drop for LocalVmTestLog {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    let bytes =
                        std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
                    let _ = writeln!(
                        std::io::stderr().lock(),
                        "local VM test failed; full log: {} ({bytes} bytes)",
                        self.path.display()
                    );
                }
            }
        }

        fn write_unique_test_log(name: &str, contents: &str) -> LocalVmTestLog {
            let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/logs");
            std::fs::create_dir_all(&directory).expect("create local VM test log directory");
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock after Unix epoch")
                .as_nanos();
            let sequence = TEST_LOG_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = directory.join(format!(
                "{name}-{}-{nanos}-{sequence}.log",
                std::process::id()
            ));
            let mut log =
                OpenOptions::new().create_new(true).write(true).open(&path).unwrap_or_else(
                    |error| panic!("create unique test log {}: {error}", path.display()),
                );
            log.write_all(contents.as_bytes())
                .unwrap_or_else(|error| panic!("write test log {}: {error}", path.display()));
            log.sync_all()
                .unwrap_or_else(|error| panic!("sync test log {}: {error}", path.display()));
            LocalVmTestLog { path }
        }

        fn run_logged_test_command(
            log_path: &Path,
            command: &mut StdCommand,
        ) -> std::process::Output {
            let description = format!("{command:?}");
            let output = command.reliable_output().unwrap_or_else(|error| {
                panic!(
                    "start {description}: {error}; full log: {}",
                    log_path.display()
                )
            });
            let mut log = OpenOptions::new()
                .append(true)
                .open(log_path)
                .unwrap_or_else(|error| panic!("append test log {}: {error}", log_path.display()));
            writeln!(
                log,
                "\n$ {description}\nstatus={}\n--- stdout ---\n{}\n--- stderr ---\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
            .unwrap_or_else(|error| panic!("write test log {}: {error}", log_path.display()));
            log.sync_all()
                .unwrap_or_else(|error| panic!("sync test log {}: {error}", log_path.display()));
            output
        }

        #[test]
        fn default_package_matches_supported_linux_arches() {
            let package = default_vm_package_for_host();
            match (std::env::consts::OS, std::env::consts::ARCH) {
                ("linux", "aarch64") => assert_eq!(package.unwrap(), AH_TEST_GUEST_PACKAGE),
                ("linux", "x86_64") => {
                    assert_eq!(package.unwrap(), PRIMED_NIX_UBUNTU_CI_PACKAGE)
                }
                _ => assert!(package.is_err()),
            }
        }

        #[test]
        fn x86_64_linux_default_package_is_ci_primed_ubuntu_layer() {
            assert_eq!(
                default_vm_package_for_platform("linux", "x86_64").unwrap(),
                PRIMED_NIX_UBUNTU_CI_PACKAGE
            );
        }

        #[test]
        fn explicit_package_config_preserves_operator_override() {
            let config = LocalVmLifecycleConfig::with_package("custom-vm-recipe");
            assert_eq!(config.vm_package, "custom-vm-recipe");
            assert_eq!(config.ssh_username, "agent");
            assert!(config.ssh_port.is_none());
        }

        #[test]
        fn shell_words_quotes_arguments_for_guest_shell() {
            let args = vec![
                "cargo".to_string(),
                "nextest".to_string(),
                "weird arg".to_string(),
                "it's-fine".to_string(),
            ];
            assert_eq!(
                shell_words(&args),
                "'cargo' 'nextest' 'weird arg' 'it'\\''s-fine'"
            );
        }

        #[test]
        fn ssh_command_args_wraps_script_as_single_remote_command() {
            let target = SshTarget {
                port: 4022,
                username: "agent".to_string(),
                key_path: PathBuf::from("/tmp/key with spaces"),
            };
            let args = ssh_command_args(&target, "printf '%s\\n' ready && echo done");
            assert_eq!(args[0], "-p");
            assert_eq!(args[1], "4022");
            assert_eq!(args[args.len() - 2], "agent@localhost");
            assert_eq!(
                args.last().expect("remote command"),
                "bash -lc 'printf '\\''%s\\n'\\'' ready && echo done'"
            );
            assert!(
                !args.iter().any(|arg| arg == "-lc"),
                "remote shell command must be one ssh argument so OpenSSH does not join an unquoted script"
            );
        }

        #[test]
        fn workspace_copy_script_transfers_only_generated_isolated_checkout() {
            let target = SshTarget {
                port: 4022,
                username: "agent".to_string(),
                key_path: PathBuf::from("/tmp/key with spaces"),
            };
            let script = workspace_copy_script(
                &target,
                Path::new("/tmp/generated source state"),
                Path::new("/home/agent/agent-harbor"),
                "0123456789012345678901234567890123456789",
            )
            .expect("valid transfer script");
            let log_path = write_unique_test_log("source-state-transfer-script", &script);
            let log_bytes =
                std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);

            assert!(
                script.contains("tar -C '/tmp/generated source state' --sort=name")
                    && !script.contains("git ls-files")
                    && !script.contains("/tmp/agent harbor"),
                "copy script must archive only the prevalidated generated checkout; full log: {} ({log_bytes} bytes)",
                log_path.display()
            );
            assert!(
                script.contains("mktemp -d")
                    && script.contains("--delay-directory-restore")
                    && script.contains("rev-parse --is-shallow-repository")
                    && script.contains("submodule status --recursive")
                    && script.contains("uninitialized submodule in transferred source state")
                    && script.contains("conflicted submodule in transferred source state")
                    && script.contains("AH_TEST_IN_VM_SOURCE_STATE_TRANSFER_OK"),
                "guest extraction must stage and validate Git identity before installation; full log: {} ({log_bytes} bytes)",
                log_path.display()
            );
            assert!(
                script.contains("--no-same-owner")
                    && script.contains("--no-overwrite-dir")
                    && script.contains("--keep-directory-symlink")
                    && script.contains("refusing to replace existing guest workspace")
                    && script.contains("mv -T --no-clobber -- \"$staging\" \"$destination\"")
                    && script.contains("atomic guest workspace install did not move staging")
                    && script.contains("git_safe -C \"$destination\" rev-parse --verify HEAD")
                    && !script.contains("rm -rf -- \"$destination\""),
                "guest extraction must preserve any existing checkout and atomically install only the validated checkout; full log: {} ({log_bytes} bytes)",
                log_path.display()
            );
            assert!(
                workspace_copy_script(
                    &target,
                    Path::new("/tmp/generated"),
                    Path::new("../../host-escape"),
                    "0123456789012345678901234567890123456789",
                )
                .is_err()
                    && workspace_copy_script(
                        &target,
                        Path::new("/tmp/generated"),
                        Path::new("/home/agent/workspace"),
                        "ABCDEFABCDEFABCDEFABCDEFABCDEFABCDEFABCD",
                    )
                    .is_err(),
                "unsafe guest paths and non-canonical object IDs must be rejected; full log: {} ({log_bytes} bytes)",
                log_path.display()
            );
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn guest_source_state_install_is_atomic_and_preserves_existing_destinations() {
            use std::os::unix::fs::PermissionsExt;

            let fixture = tempfile::Builder::new()
                .prefix("ah-guest-source-install-")
                .tempdir()
                .expect("create guest install fixture");
            let log_path = write_unique_test_log("source-state-install", "guest install test");
            let source = fixture.path().join("source");
            std::fs::create_dir(&source).expect("create source repository");

            let mut init = StdCommand::new("git");
            init.args(["init", "--quiet", "--initial-branch=main"]).arg(&source);
            let init_output = run_logged_test_command(&log_path, &mut init);
            assert!(
                init_output.status.success(),
                "git init failed; full log: {}",
                log_path.display()
            );
            for (key, value) in [
                ("user.name", "AH transfer test"),
                ("user.email", "transfer@example.invalid"),
            ] {
                let mut config = StdCommand::new("git");
                config.arg("-C").arg(&source).args(["config", key, value]);
                assert!(
                    run_logged_test_command(&log_path, &mut config).status.success(),
                    "git config failed; full log: {}",
                    log_path.display()
                );
            }
            std::fs::write(source.join("tracked.bin"), b"tracked\0bytes\xff")
                .expect("write tracked binary");
            let mut add = StdCommand::new("git");
            add.arg("-C").arg(&source).args(["add", "tracked.bin"]);
            assert!(
                run_logged_test_command(&log_path, &mut add).status.success(),
                "git add failed; full log: {}",
                log_path.display()
            );
            let mut commit = StdCommand::new("git");
            commit.arg("-C").arg(&source).args(["commit", "--quiet", "-m", "baseline"]);
            assert!(
                run_logged_test_command(&log_path, &mut commit).status.success(),
                "git commit failed; full log: {}",
                log_path.display()
            );
            let mut rev_parse = StdCommand::new("git");
            rev_parse.arg("-C").arg(&source).args(["rev-parse", "HEAD"]);
            let head_output = run_logged_test_command(&log_path, &mut rev_parse);
            assert!(
                head_output.status.success(),
                "git rev-parse failed; full log: {}",
                log_path.display()
            );
            let head = String::from_utf8(head_output.stdout)
                .expect("UTF-8 test HEAD")
                .trim()
                .to_string();

            let snapshot = build_isolated_git_snapshot(&source).unwrap_or_else(|error| {
                panic!(
                    "build isolated transfer fixture: {error:#}; full log: {}",
                    log_path.display()
                )
            });
            let destination_parent = fixture.path().join("guest-home");
            std::fs::create_dir(&destination_parent).expect("create destination parent");
            let destination = destination_parent.join("workspace");
            let install_script = guest_source_state_install_script(&destination, &head);
            let pipeline = format!(
                "set -o pipefail; tar -C {} --sort=name --format=posix --pax-option=delete=atime,delete=ctime --mtime=@0 --owner=0 --group=0 --numeric-owner -cf - . | bash -lc {}",
                shell_escape(&snapshot.workspace_path().display().to_string()),
                shell_escape(&install_script),
            );
            let hostile_marker = fixture.path().join("hostile-hook-ran");
            let hostile_hooks = fixture.path().join("hostile-hooks");
            std::fs::create_dir(&hostile_hooks).expect("create hostile hook directory");
            std::fs::write(
                hostile_hooks.join("post-checkout"),
                format!("#!/bin/sh\ntouch {}\n", hostile_marker.display()),
            )
            .expect("write hostile hook");
            std::fs::set_permissions(
                hostile_hooks.join("post-checkout"),
                std::fs::Permissions::from_mode(0o700),
            )
            .expect("make hostile hook executable");
            let hostile_fsmonitor = fixture.path().join("hostile-fsmonitor");
            std::fs::write(
                &hostile_fsmonitor,
                format!("#!/bin/sh\ntouch {}\nexit 1\n", hostile_marker.display()),
            )
            .expect("write hostile fsmonitor");
            std::fs::set_permissions(&hostile_fsmonitor, std::fs::Permissions::from_mode(0o700))
                .expect("make hostile fsmonitor executable");
            let hostile_config = fixture.path().join("hostile.gitconfig");
            std::fs::write(
                &hostile_config,
                format!(
                    "[core]\n\thooksPath = {}\n\tfsmonitor = {}\n",
                    hostile_hooks.display(),
                    hostile_fsmonitor.display()
                ),
            )
            .expect("write hostile global config");
            let mut install = StdCommand::new("bash");
            install
                .args(["-lc", &pipeline])
                .env("GIT_CONFIG_GLOBAL", &hostile_config)
                .env("GIT_CONFIG_COUNT", "1")
                .env("GIT_CONFIG_KEY_0", "core.fsmonitor")
                .env("GIT_CONFIG_VALUE_0", &hostile_fsmonitor);
            let install_output = run_logged_test_command(&log_path, &mut install);
            assert!(
                install_output.status.success()
                    && install_output
                        .stdout
                        .windows(b"AH_TEST_IN_VM_SOURCE_STATE_TRANSFER_OK".len())
                        .any(|window| window == b"AH_TEST_IN_VM_SOURCE_STATE_TRANSFER_OK"),
                "source-state installation failed; full log: {}",
                log_path.display()
            );
            assert_eq!(
                std::fs::read(destination.join("tracked.bin")).expect("read installed bytes"),
                b"tracked\0bytes\xff"
            );
            assert!(
                !hostile_marker.exists(),
                "guest Git validation inherited hostile configuration; full log: {}",
                log_path.display()
            );

            let blocked = destination_parent.join("blocked");
            std::fs::create_dir(&blocked).expect("create pre-existing destination");
            std::fs::write(blocked.join("sentinel"), b"preserve me")
                .expect("write destination sentinel");
            let blocked_script = guest_source_state_install_script(&blocked, &head);
            let blocked_pipeline = format!(
                "set -o pipefail; tar -C {} -cf - . | bash -lc {}",
                shell_escape(&snapshot.workspace_path().display().to_string()),
                shell_escape(&blocked_script),
            );
            let mut blocked_install = StdCommand::new("bash");
            blocked_install.args(["-lc", &blocked_pipeline]);
            let blocked_output = run_logged_test_command(&log_path, &mut blocked_install);
            assert!(
                !blocked_output.status.success(),
                "pre-existing destination was accepted; full log: {}",
                log_path.display()
            );
            assert_eq!(
                std::fs::read(blocked.join("sentinel")).expect("read preserved sentinel"),
                b"preserve me"
            );
            let staging_prefix = ".blocked.source-state.";
            assert!(
                std::fs::read_dir(&destination_parent)
                    .expect("read destination parent")
                    .filter_map(Result::ok)
                    .all(|entry| !entry.file_name().to_string_lossy().starts_with(staging_prefix)),
                "failed installation leaked a staging directory; full log: {}",
                log_path.display()
            );
        }

        #[cfg(unix)]
        #[test]
        fn git_tracked_archive_omits_untracked_outputs_and_deleted_files() {
            use std::os::unix::fs::{PermissionsExt, symlink};

            let ws = tempfile::tempdir().expect("workspace");
            let log_path = ws.path().join("tracked-archive-regression.log");
            assert!(
                std::process::Command::new("git")
                    .arg("init")
                    .arg(ws.path())
                    .reliable_output()
                    .expect("git init")
                    .status
                    .success(),
                "test requires git init to succeed"
            );
            std::fs::create_dir_all(ws.path().join("src")).expect("src dir");
            std::fs::write(ws.path().join("src/lib.rs"), "pub fn tracked() {}\n")
                .expect("tracked source");
            std::fs::write(ws.path().join("src/run.sh"), "#!/bin/sh\nexit 0\n")
                .expect("tracked executable");
            std::fs::write(
                ws.path().join("src/line\nbreak.rs"),
                "pub fn newline_name() {}\n",
            )
            .expect("newline-named source");
            std::fs::write(ws.path().join("-leading-option"), "tracked leading dash\n")
                .expect("leading-dash source");
            std::fs::write(ws.path().join("deleted.rs"), "pub fn removed() {}\n")
                .expect("deleted source");
            let outside = ws.path().join("outside-sentinel");
            std::fs::write(&outside, "outside remains unchanged\n").expect("outside sentinel");
            symlink(&outside, ws.path().join("escape-link")).expect("tracked symlink");
            std::fs::write(ws.path().join(".gitignore"), "target/\nignored-cache/\n")
                .expect("gitignore");
            std::fs::create_dir_all(ws.path().join("target")).expect("target dir");
            let ignored_build = std::fs::File::create(ws.path().join("target/build-output"))
                .expect("ignored build output");
            ignored_build
                .set_len(8 * GIB)
                .expect("create sparse 8 GiB ignored build sentinel");
            std::fs::create_dir_all(ws.path().join("ignored-cache")).expect("ignored cache dir");
            let ignored_cache = std::fs::File::create(ws.path().join("ignored-cache/cache.bin"))
                .expect("ignored cache sentinel");
            ignored_cache
                .set_len(8 * GIB)
                .expect("create sparse 8 GiB ignored cache sentinel");
            let untracked = std::fs::File::create(ws.path().join("untracked-root.bin"))
                .expect("untracked root sentinel");
            untracked.set_len(8 * GIB).expect("create sparse 8 GiB untracked sentinel");
            assert!(
                std::process::Command::new("git")
                    .arg("-C")
                    .arg(ws.path())
                    .arg("add")
                    .arg("--")
                    .args([
                        ".gitignore",
                        "src/lib.rs",
                        "src/run.sh",
                        "src/line\nbreak.rs",
                        "-leading-option",
                        "deleted.rs",
                        "escape-link",
                    ])
                    .reliable_output()
                    .expect("git add")
                    .status
                    .success(),
                "test requires git add to succeed"
            );
            std::fs::write(ws.path().join("src/lib.rs"), "pub fn dirty_tracked() {}\n")
                .expect("dirty tracked source");
            std::fs::set_permissions(
                ws.path().join("src/run.sh"),
                std::fs::Permissions::from_mode(0o755),
            )
            .expect("dirty executable mode");
            std::fs::remove_file(ws.path().join("deleted.rs")).expect("delete tracked file");

            // One explicitly resolved GNU tar for create, extract and list.
            // Before this, create ran under `bash -lc` (a login shell) while
            // extract and list ran under the process `PATH`; on Darwin those
            // are different programs, because `/etc/profile` runs
            // `path_helper` and hoists `/usr/bin` — bsdtar — to the front.
            let tar = gnu_tar_program();
            let archive_command =
                legacy_git_tracked_archive_command(ws.path(), &tar.display().to_string());
            let archive_path = ws.path().join("workspace.tar");
            let archive_output = std::process::Command::new("bash")
                .arg("-lc")
                .arg(format!(
                    "{archive_command} > {}",
                    shell_escape(&archive_path.display().to_string()),
                ))
                .reliable_output()
                .expect("create tracked archive");
            let extracted = ws.path().join("extracted");
            std::fs::create_dir(&extracted).expect("extraction root");
            let extract_output = std::process::Command::new(tar)
                .arg("-C")
                .arg(&extracted)
                .args(["--no-same-owner", "--no-overwrite-dir", "-xf"])
                .arg(&archive_path)
                .reliable_output()
                .expect("extract tracked archive");
            let listing_output = std::process::Command::new(tar)
                .arg("-tf")
                .arg(&archive_path)
                .reliable_output()
                .expect("list tracked archive");
            let archive_len =
                std::fs::metadata(&archive_path).map(|metadata| metadata.len()).unwrap_or(0);
            std::fs::write(
                &log_path,
                format!(
                    "archive_status={:?}\nextract_status={:?}\nlist_status={:?}\narchive_bytes={archive_len}\n--- archive stderr ---\n{}\n--- extract stderr ---\n{}\n--- listing ---\n{}",
                    archive_output.status.code(),
                    extract_output.status.code(),
                    listing_output.status.code(),
                    String::from_utf8_lossy(&archive_output.stderr),
                    String::from_utf8_lossy(&extract_output.stderr),
                    String::from_utf8_lossy(&listing_output.stdout),
                ),
            )
            .expect("write unique regression log");
            assert!(
                archive_output.status.success()
                    && extract_output.status.success()
                    && listing_output.status.success(),
                "tracked archive create/extract/list failed; full log: {} ({} bytes)",
                log_path.display(),
                std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
            );
            assert_eq!(
                std::fs::read_to_string(extracted.join("src/lib.rs")).expect("dirty source"),
                "pub fn dirty_tracked() {}\n",
                "archive must contain current dirty tracked bytes; full log: {}",
                log_path.display()
            );
            assert!(
                extracted.join("src/line\nbreak.rs").is_file()
                    && extracted.join("-leading-option").is_file(),
                "NUL-delimited transfer must preserve newline and leading-dash names; full log: {}",
                log_path.display()
            );
            assert_eq!(
                std::fs::metadata(extracted.join("src/run.sh"))
                    .expect("executable metadata")
                    .permissions()
                    .mode()
                    & 0o777,
                0o755,
                "dirty executable mode must survive transfer; full log: {}",
                log_path.display()
            );
            assert!(
                std::fs::symlink_metadata(extracted.join("escape-link"))
                    .expect("symlink metadata")
                    .file_type()
                    .is_symlink()
                    && std::fs::read_link(extracted.join("escape-link")).expect("symlink target")
                        == outside,
                "tracked symlink must remain a symlink instead of dereferencing host content; full log: {}",
                log_path.display()
            );
            assert_eq!(
                std::fs::read_to_string(&outside).expect("outside sentinel after extraction"),
                "outside remains unchanged\n",
                "archive extraction must not write through a tracked symlink; full log: {}",
                log_path.display()
            );
            assert!(
                !extracted.join("target/build-output").exists(),
                "ignored build outputs must not be archived; full log: {}",
                log_path.display()
            );
            assert!(
                !extracted.join("ignored-cache/cache.bin").exists()
                    && !extracted.join("untracked-root.bin").exists()
                    && !extracted.join(".git").exists(),
                "huge ignored and untracked sentinels must not be archived; full log: {}",
                log_path.display()
            );
            assert!(
                !extracted.join("deleted.rs").exists(),
                "deleted tracked files must not be recreated in the guest; full log: {}",
                log_path.display()
            );
            assert!(
                archive_len < 1024 * 1024,
                "tracked archive unexpectedly expanded sparse sentinels: {archive_len} bytes; full log: {}",
                log_path.display()
            );
        }

        #[test]
        fn git_tracked_archive_recurses_initialized_platform_submodule_without_metadata() {
            let root = tempfile::tempdir().expect("test root");
            let workspace = root.path().join("workspace");
            let platform_origin = root.path().join("platform-origin");
            let extracted = root.path().join("extracted");
            let archive_path = root.path().join("workspace.tar");
            // The diagnostic log must outlive the failure it explains. Keeping
            // it under `root` made it die with the `TempDir` during unwind, so
            // the path the panic message advertised was already gone by the
            // time anyone looked. `write_unique_test_log` puts it in the
            // crate's durable `tests/logs` directory instead.
            let log_path = write_unique_test_log("tracked-submodule-regression", "");
            std::fs::create_dir(&workspace).expect("workspace directory");
            std::fs::create_dir(&platform_origin).expect("platform origin directory");
            std::fs::create_dir(&extracted).expect("extraction directory");

            let mut command_log = String::new();
            let mut run = |label: &str, command: &mut std::process::Command| {
                let output = command.reliable_output().unwrap_or_else(|error| {
                    panic!("run {label}: {error}; full log: {}", log_path.display())
                });
                use std::fmt::Write as _;
                writeln!(
                    command_log,
                    "=== {label} ===\nstatus={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
                    output.status.code(),
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                )
                .expect("append command log");
                std::fs::write(&log_path, &command_log).expect("persist command log");
                assert!(
                    output.status.success(),
                    "{label} failed; full log: {} ({} bytes)",
                    log_path.display(),
                    std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
                );
                output
            };

            run(
                "platform git init",
                std::process::Command::new("git").arg("init").arg(&platform_origin),
            );
            run(
                "platform user name",
                std::process::Command::new("git").arg("-C").arg(&platform_origin).args([
                    "config",
                    "user.name",
                    "AH Capacity Test",
                ]),
            );
            run(
                "platform user email",
                std::process::Command::new("git").arg("-C").arg(&platform_origin).args([
                    "config",
                    "user.email",
                    "capacity-test@example.invalid",
                ]),
            );
            std::fs::write(
                platform_origin.join("Cargo.toml"),
                "[workspace]\nmembers = []\n",
            )
            .expect("platform manifest");
            std::fs::write(platform_origin.join("tracked-delete"), "remove me\n")
                .expect("platform tracked deletion");
            std::fs::write(platform_origin.join(".gitignore"), "target/\n")
                .expect("platform gitignore");
            run(
                "platform git add",
                std::process::Command::new("git")
                    .arg("-C")
                    .arg(&platform_origin)
                    .args(["add", "."]),
            );
            run(
                "platform git commit",
                std::process::Command::new("git")
                    .arg("-C")
                    .arg(&platform_origin)
                    .args(["commit", "-m", "fixture"]),
            );

            run(
                "workspace git init",
                std::process::Command::new("git").arg("init").arg(&workspace),
            );
            run(
                "workspace submodule add",
                std::process::Command::new("git")
                    .args(["-c", "protocol.file.allow=always", "-C"])
                    .arg(&workspace)
                    .args(["submodule", "add"])
                    .arg(&platform_origin)
                    .arg("platform"),
            );

            std::fs::write(
                workspace.join("platform/Cargo.toml"),
                "[workspace]\nmembers = [\"dirty-member\"]\n",
            )
            .expect("dirty platform manifest");
            std::fs::remove_file(workspace.join("platform/tracked-delete"))
                .expect("dirty platform deletion");
            std::fs::create_dir(workspace.join("platform/target")).expect("platform target");
            std::fs::File::create(workspace.join("platform/target/ignored-build"))
                .expect("platform ignored sentinel")
                .set_len(8 * GIB)
                .expect("size platform ignored sentinel");
            std::fs::write(workspace.join("platform/untracked"), "must not transfer\n")
                .expect("platform untracked file");

            let manifest = run(
                "recursive tracked manifest",
                std::process::Command::new("git").arg("-C").arg(&workspace).args([
                    "ls-files",
                    "--cached",
                    "--recurse-submodules",
                ]),
            );
            // Every path below crosses into Git-Bash, so spell them the way MSYS
            // accepts: forward slashes. This is the same `bash_path` idiom the
            // ah-cli Windows sandbox tests use, and on Unix there is no backslash
            // to replace, so it is a no-op there.
            //
            // A native `D:\a\b` reaches GNU tar as a literal name, and
            // `--force-local` does not help -- that flag only stops the `host:path`
            // reading of the ARCHIVE name. Reproduced directly:
            //
            //   tar -C 'D:\...\out' --force-local -xf 'D:\...\a.tar'
            //     -> tar: D\:\ah-temp\tt3\\out: Cannot open: No such file
            //
            // which is the failure this test hit, verbatim. Note the failing
            // argument is `-C`, not `-f`: on the create side `-C 'D:\...' -cf -`
            // happens to work, so the breakage only shows up on extraction, which
            // is why the archive step reported success right before this.
            // Both spellings are fixed here rather than only the one that failed.
            let bash_path = |path: &std::path::Path| path.to_string_lossy().replace('\\', "/");
            // One explicitly resolved GNU tar for both steps. Routing both
            // through `bash -lc` made them the same binary as each other, but
            // it did not make that binary a *GNU* tar: on Darwin the login
            // shell's `/etc/profile` runs `path_helper`, which hoists
            // `/usr/bin` to the front of `PATH`, so both steps became bsdtar
            // and the create step failed on `--verbatim-files-from`.
            let tar_program = bash_path(gnu_tar_program());
            let archive_command = legacy_git_tracked_archive_command(&workspace, &tar_program);
            run(
                "tracked archive",
                std::process::Command::new("bash").arg("-lc").arg(format!(
                    "{archive_command} > {}",
                    shell_escape(&bash_path(&archive_path))
                )),
            );
            // Extract with the same explicitly resolved GNU tar that produced
            // the archive. `Command::new("tar")` resolves against the host
            // `PATH`, which on Windows finds `C:\Windows\System32\tar.exe`
            // (bsdtar) before any GNU tar, and bsdtar rejects the GNU-only
            // flag this regression pins:
            // "tar.exe: Option --no-overwrite-dir is not supported".
            //
            // `--force-local` is needed for the same reason: GNU tar reads
            // `host:path` in `-f` as a remote rmt archive, so a Windows
            // `C:\...\workspace.tar` is otherwise dialled as the host "C"
            // ("tar: Cannot connect to C: resolve failed"). The flag is a
            // no-op for the colon-free paths a Unix `tempdir()` produces.
            // <https://www.gnu.org/software/tar/manual/tar.html#index-force_002dlocal>
            run(
                "archive extraction",
                std::process::Command::new("bash").arg("-lc").arg(format!(
                    "{} -C {} --no-same-owner --no-overwrite-dir --force-local -xf {}",
                    shell_escape(&tar_program),
                    shell_escape(&bash_path(&extracted)),
                    shell_escape(&bash_path(&archive_path)),
                )),
            );

            let manifest = String::from_utf8_lossy(&manifest.stdout);
            assert!(
                manifest.lines().any(|path| path == "platform/Cargo.toml")
                    && !manifest.lines().any(|path| path.contains("/target/")),
                "recursive manifest must include platform sources and exclude target; full log: {}",
                log_path.display()
            );
            assert_eq!(
                std::fs::read_to_string(extracted.join("platform/Cargo.toml"))
                    .expect("extracted dirty platform manifest"),
                "[workspace]\nmembers = [\"dirty-member\"]\n",
                "current dirty platform bytes must transfer; full log: {}",
                log_path.display()
            );
            assert!(
                extracted.join(".gitmodules").is_file()
                    && !extracted.join("platform/tracked-delete").exists()
                    && !extracted.join("platform/target").exists()
                    && !extracted.join("platform/untracked").exists()
                    && !extracted.join("platform/.git").exists()
                    && !extracted.join(".git").exists(),
                "platform source must be available without Git metadata, ignored outputs, untracked files, or deleted files; full log: {}",
                log_path.display()
            );
            assert!(
                std::fs::metadata(&archive_path).expect("archive metadata").len() < 1024 * 1024,
                "ignored sparse platform output must not inflate archive; full log: {}",
                log_path.display()
            );
        }

        #[test]
        fn host_capacity_lease_serializes_projected_growth_per_filesystem() {
            let root = tempfile::tempdir().expect("test root");
            let runtime_a = root.path().join("runtime-a");
            let runtime_b = root.path().join("runtime-b");
            let lock_root = root.path().join("locks");
            let log_path = root.path().join("capacity-lease-regression.log");
            std::fs::create_dir(&runtime_a).expect("runtime A");
            std::fs::create_dir(&runtime_b).expect("runtime B");

            let mut first = acquire_host_storage_lease(&runtime_a, &lock_root)
                .expect("first run acquires capacity lease");
            first
                .record_holder("first-capacity-run", &runtime_a)
                .expect("record first holder");
            let contention = acquire_host_storage_lease(&runtime_b, &lock_root)
                .expect_err("second run on the same filesystem must fail closed");
            std::fs::write(
                &log_path,
                format!(
                    "first_lock={}\nfirst_device={}\ncontention={contention}\n",
                    first.lock_path.display(),
                    first.filesystem_device,
                ),
            )
            .expect("write unique capacity-lease log");
            assert!(
                contention.to_string().contains("another test-in-vm run")
                    && contention.to_string().contains("first-capacity-run")
                    && contention.to_string().contains(&first.filesystem_device.to_string()),
                "contention error must identify the holder and protected filesystem; full log: {}",
                log_path.display()
            );

            let first_lock_path = first.lock_path.clone();
            drop(first);
            let second = acquire_host_storage_lease(&runtime_b, &lock_root)
                .expect("lease release must permit the next run");
            assert_eq!(
                second.lock_path,
                first_lock_path,
                "different runtime directories on one filesystem must share a lock; full log: {}",
                log_path.display()
            );
        }

        #[test]
        fn full_suite_guest_preflight_enforces_growth_and_capacity_boundaries() {
            let ws = tempfile::tempdir().expect("workspace");
            let plan = TestIsolationPlan::validate(TestIsolationConfig::new(ws.path()))
                .expect("default full-suite plan");
            let script = guest_capacity_preflight_script(&plan);
            let log_path = ws.path().join("guest-capacity-preflight.log");
            let syntax = std::process::Command::new("bash")
                .args(["-n", "-c", &script])
                .reliable_output()
                .expect("parse preflight with bash");
            std::fs::write(
                &log_path,
                format!(
                    "status={:?}\n--- script ---\n{script}\n--- stderr ---\n{}",
                    syntax.status.code(),
                    String::from_utf8_lossy(&syntax.stderr)
                ),
            )
            .expect("write unique preflight log");
            let requirement = guest_capacity_requirement(plan.config());
            assert!(
                syntax.status.success(),
                "generated guest preflight must be valid bash; full log: {}",
                log_path.display()
            );
            assert!(
                script.contains("AH_TEST_IN_VM_CAPACITY_PREFLIGHT_FAILED")
                    && script.contains("AH_TEST_IN_VM_CAPACITY_PREFLIGHT_OK")
                    && script.contains("growpart")
                    && script.contains("NOCHANGE:*")
                    && script.contains("growpart failed")
                    && script.contains("resize2fs")
                    && script.contains("xfs_growfs is required")
                    && script.contains("btrfs is required")
                    && script.contains(&format!("min_total_bytes={}", requirement.min_total_bytes))
                    && script.contains(&format!("min_free_bytes={}", requirement.min_free_bytes)),
                "preflight must grow and then enforce exact total/free floors; full log: {}",
                log_path.display()
            );
            assert!(
                script.contains("exit 78") && script.contains("df -h / >&2"),
                "preflight must fail hard with capacity diagnostics; full log: {}",
                log_path.display()
            );
        }

        fn fuse_preflight_with_test_commands(fuse_device: &Path, fuse_conf: &Path) -> String {
            format!(
                r#"uname() {{ printf '%s\n' Linux; }}
id() {{ printf '%s\n' 1000; }}
fusermount3() {{ :; }}
{script}"#,
                script = guest_fuse_preflight_script_for(
                    &fuse_device.display().to_string(),
                    &fuse_conf.display().to_string(),
                )
            )
        }

        #[test]
        fn guest_fuse_preflight_accepts_one_active_policy_for_non_root_open() {
            let temp = tempfile::tempdir().expect("FUSE preflight tempdir");
            let fuse_conf = temp.path().join("fuse.conf");
            std::fs::write(
                &fuse_conf,
                "# distro default\n  # user_allow_other\nmount_max = 42\nuser_allow_other\n",
            )
            .expect("write FUSE policy");
            let script = fuse_preflight_with_test_commands(Path::new("/dev/null"), &fuse_conf);
            let log = write_unique_test_log("guest-fuse-preflight-success", &script);
            // `scripts/run-test-suite.sh` exports AH_TEST_FUSE_UNAVAILABLE on any
            // host whose FUSE runtime is unusable — every macOS runner without
            // macFUSE, for instance. The preflight script under test deliberately
            // fails closed on that marker (a purpose-built VM must never continue
            // carrying a skip reason), so an inherited marker turns this
            // POSITIVE fixture into a second copy of the negative one below and
            // the "valid contract passes" claim is never actually exercised.
            // Clear it for this child only. The negative control
            // (`guest_fuse_preflight_refuses_an_inherited_skip_reason`) still
            // sets the marker explicitly and still proves the fail-closed path.
            let output = run_logged_test_command(
                &log,
                StdCommand::new("bash")
                    .args(["-c", &script])
                    .env_remove("AH_TEST_FUSE_UNAVAILABLE"),
            );

            assert!(
                output.status.success(),
                "valid non-root FUSE contract must pass; full log: {}",
                log.display()
            );
            assert!(
                String::from_utf8_lossy(&output.stdout)
                    .contains("AH_TEST_IN_VM_FUSE_PREFLIGHT_OK uid=1000"),
                "success marker must identify the non-root uid; full log: {}",
                log.display()
            );
        }

        #[test]
        fn guest_fuse_preflight_fails_closed_for_missing_device() {
            let temp = tempfile::tempdir().expect("FUSE preflight tempdir");
            let fuse_conf = temp.path().join("fuse.conf");
            std::fs::write(&fuse_conf, "user_allow_other\n").expect("write FUSE policy");
            let missing_device = temp.path().join("missing-fuse-device");
            let script = fuse_preflight_with_test_commands(&missing_device, &fuse_conf);
            let log = write_unique_test_log("guest-fuse-preflight-missing-device", &script);
            let output =
                run_logged_test_command(&log, StdCommand::new("bash").args(["-c", &script]));

            assert_eq!(
                output.status.code(),
                Some(70),
                "missing /dev/fuse must abort the VM run; full log: {}",
                log.display()
            );
            assert!(
                String::from_utf8_lossy(&output.stderr).contains(
                    "AH_TEST_IN_VM_FUSE_PREFLIGHT_FAILED: FUSE character device is missing"
                ),
                "failure must be explicit rather than a skip reason; full log: {}",
                log.display()
            );
        }

        #[test]
        fn guest_fuse_preflight_fails_closed_when_non_root_open_is_denied() {
            let temp = tempfile::tempdir().expect("FUSE preflight tempdir");
            let fuse_conf = temp.path().join("fuse.conf");
            std::fs::write(&fuse_conf, "user_allow_other\n").expect("write FUSE policy");
            let script = format!(
                "exec() {{ return 13; }}\n{}",
                fuse_preflight_with_test_commands(Path::new("/dev/null"), &fuse_conf)
            );
            let log = write_unique_test_log("guest-fuse-preflight-open-denied", &script);
            let output =
                run_logged_test_command(&log, StdCommand::new("bash").args(["-c", &script]));

            assert_eq!(
                output.status.code(),
                Some(70),
                "a character device that the non-root user cannot open must abort the VM run; full log: {}",
                log.display()
            );
            assert!(
                String::from_utf8_lossy(&output.stderr)
                    .contains("non-root uid 1000 cannot open /dev/null read-write"),
                "open failure must identify the non-root usability contract; full log: {}",
                log.display()
            );
        }

        #[test]
        fn guest_fuse_preflight_fails_closed_for_duplicate_policy() {
            let temp = tempfile::tempdir().expect("FUSE preflight tempdir");
            let fuse_conf = temp.path().join("fuse.conf");
            std::fs::write(
                &fuse_conf,
                "user_allow_other\n user_allow_other # duplicate\n",
            )
            .expect("write duplicate FUSE policy");
            let script = fuse_preflight_with_test_commands(Path::new("/dev/null"), &fuse_conf);
            let log = write_unique_test_log("guest-fuse-preflight-duplicate-policy", &script);
            let output =
                run_logged_test_command(&log, StdCommand::new("bash").args(["-c", &script]));

            assert_eq!(
                output.status.code(),
                Some(70),
                "duplicate active policy must abort the VM run; full log: {}",
                log.display()
            );
            assert!(
                String::from_utf8_lossy(&output.stderr)
                    .contains("expected exactly one active user_allow_other directive"),
                "policy failure must report the exact invariant; full log: {}",
                log.display()
            );
        }

        #[test]
        fn guest_fuse_preflight_refuses_an_inherited_skip_reason() {
            let temp = tempfile::tempdir().expect("FUSE preflight tempdir");
            let fuse_conf = temp.path().join("fuse.conf");
            std::fs::write(&fuse_conf, "user_allow_other\n").expect("write FUSE policy");
            let script = fuse_preflight_with_test_commands(Path::new("/dev/null"), &fuse_conf);
            let log = write_unique_test_log("guest-fuse-preflight-skip-reason", &script);
            let output = run_logged_test_command(
                &log,
                StdCommand::new("bash")
                    .args(["-c", &script])
                    .env("AH_TEST_FUSE_UNAVAILABLE", "forced test reason"),
            );

            assert_eq!(
                output.status.code(),
                Some(70),
                "purpose-built VM must never continue with a FUSE skip reason; full log: {}",
                log.display()
            );
            assert!(
                String::from_utf8_lossy(&output.stderr)
                    .contains("skip reason was already exported: forced test reason"),
                "inherited skip reason must be surfaced as a hard failure; full log: {}",
                log.display()
            );
        }

        #[test]
        fn enospc_output_is_fsynced_to_durable_diagnostic() {
            let ws = tempfile::tempdir().expect("workspace");
            let log_path = ws.path().join("enospc-preservation.log");
            let command_result = CommandResult {
                status: 134,
                stdout: String::new(),
                stderr: "yarn: ENOSPC: no space left on device".to_string(),
            };
            let primary_failure = GuestCommandFailure::from_result(&command_result);
            let surfaced = collection_failure_message(
                Some(&primary_failure),
                "guest JUnit file does not exist",
                &log_path.display().to_string(),
            );
            std::fs::write(&log_path, "run=capacity-regression\n").expect("create log");
            append_diagnostic_file(&log_path, "test-command-failed", &surfaced)
                .expect("append and fsync ENOSPC output");
            let persisted = std::fs::read_to_string(&log_path).expect("read durable log");
            assert!(
                persisted.contains("failed first with exit code 134")
                    && persisted.contains("ENOSPC")
                    && persisted.contains("no space left on device")
                    && persisted.find("ENOSPC") < persisted.find("JUnit collection then failed"),
                "the original storage failure must survive cleanup in {}; content was:\n{}",
                log_path.display(),
                persisted
            );
        }

        #[test]
        fn capacity_diagnostic_script_avoids_temp_dependent_processing() {
            let ws = tempfile::tempdir().expect("workspace");
            let plan = TestIsolationPlan::validate(TestIsolationConfig::new(ws.path()))
                .expect("default full-suite plan");
            let script = capacity_diagnostic_script(&plan);
            let log_path = ws.path().join("capacity-diagnostic-script.log");
            std::fs::write(&log_path, &script).expect("write unique diagnostics log");
            assert!(
                script.contains("df -h /")
                    && script.contains("df -i /")
                    && script.contains("lsblk -b")
                    && script.contains("du -sh")
                    && !script.contains("sort"),
                "ENOSPC diagnostics must use streaming, low-allocation commands; full log: {}",
                log_path.display()
            );
        }

        #[test]
        fn unprimed_ubuntu_nix_copy_devshell_args_target_guest_ssh_store_and_ci_shell() {
            let (_ws, plan) = test_plan_for_guest_scripts();
            let target = SshTarget {
                port: 4022,
                username: "agent".to_string(),
                key_path: PathBuf::from("/tmp/key with spaces"),
            };

            assert!(
                should_copy_host_devshell_closure(GENERIC_NIX_UBUNTU_PACKAGE),
                "the unprimed Ubuntu package remains available as an explicit debug path"
            );
            let args = nix_copy_devshell_args(&target, &plan);
            let store_uri = nix_ssh_store_uri(&target);
            assert!(
                args.windows(2).any(|pair| pair == ["--to".to_string(), store_uri.clone()]),
                "nix copy must target the guest ssh-ng store: {args:?}"
            );
            assert!(
                args.iter().any(|arg| {
                    arg == &format!(
                        "path:{}#devShells.x86_64-linux.ci",
                        plan.config().host_workspace.display()
                    )
                }),
                "nix copy must copy the host ci devshell closure: {args:?}"
            );
            assert!(
                store_uri.contains("ssh-ng://agent@localhost")
                    && store_uri.contains("ssh-key=/tmp/key%20with%20spaces")
                    && store_uri
                        .contains("remote-program=/nix/var/nix/profiles/default/bin/nix-daemon"),
                "guest store URI must encode SSH key and remote nix-daemon path: {store_uri}"
            );
            assert!(
                nix_ssh_options(&target).contains("-p 4022"),
                "NIX_SSHOPTS must carry the forwarded SSH port"
            );
        }

        #[test]
        fn primed_ubuntu_package_bypasses_host_devshell_copy() {
            assert!(
                !should_copy_host_devshell_closure(PRIMED_NIX_UBUNTU_CI_PACKAGE),
                "the default x86_64 primed layer must not run the per-run host nix copy path"
            );
            assert!(
                !should_copy_host_devshell_closure(AH_TEST_GUEST_PACKAGE),
                "other preloaded test guests must not use the Ubuntu debug copy path"
            );
        }

        #[test]
        fn generic_vm_nix_develop_command_enables_required_features() {
            assert_eq!(
                nix_develop_command("path:/home/agent/agent-harbor", "cargo --version"),
                "nix --extra-experimental-features 'nix-command flakes' develop 'path:/home/agent/agent-harbor' -c cargo --version"
            );
        }

        fn test_plan_for_guest_scripts() -> (tempfile::TempDir, TestIsolationPlan) {
            let ws = tempfile::tempdir().expect("workspace");
            let plan = TestIsolationPlan::validate(
                TestIsolationConfig::new(ws.path()).with_crate("ah-vm-recipe"),
            )
            .expect("valid plan");
            (ws, plan)
        }

        #[test]
        fn generic_ubuntu_toolchain_probe_keeps_workspace_mutations_owned_by_ssh_user() {
            let (_ws, plan) = test_plan_for_guest_scripts();
            let script = toolchain_wait_script(GENERIC_NIX_UBUNTU_PACKAGE, &plan, 90);

            assert!(
                script.contains("sudo -n true"),
                "generic Ubuntu path must fail fast without passwordless sudo: {script}"
            );
            assert!(
                !ubuntu_user_toolchain_probe_script(&plan)
                    .contains("sudo -n env HOME=/root USER=root LOGNAME=root bash -lc"),
                "the devshell probe must not run as root and leave .git/config or hooks unwritable to the SSH user: {script}"
            );
            assert!(
                script.contains(
                    "command -v nix >/dev/null 2>&1 && test -f /etc/ah-nix-cache-configured"
                ),
                "generic Ubuntu path must probe Nix from the same root context: {script}"
            );
            assert!(
                script.contains("cd '/home/agent/agent-harbor'"),
                "SSH-user Nix probe must preserve the guest workspace: {script}"
            );
            assert!(
                script.contains(
                    "nix --extra-experimental-features 'nix-command flakes' develop 'path:/home/agent/agent-harbor#ci'"
                ),
                "SSH-user toolchain probe must use the project CI devshell: {script}"
            );
            assert!(
                ubuntu_post_sync_preflight_script(&plan)
                    .starts_with("set -euo pipefail\nfuse_failure_marker="),
                "the production Ubuntu post-sync probe must validate FUSE before entering the devshell"
            );
        }

        #[test]
        fn primed_ubuntu_toolchain_probe_waits_for_ci_devshell_sentinel() {
            let (_ws, plan) = test_plan_for_guest_scripts();
            let script = toolchain_wait_script(PRIMED_NIX_UBUNTU_CI_PACKAGE, &plan, 90);

            assert!(
                script.contains("test -f /etc/ah-ci-devshell-primed"),
                "primed Ubuntu path must wait for the Layer-3 devshell sentinel: {script}"
            );
            assert!(
                script.contains(
                    "nix --extra-experimental-features 'nix-command flakes' develop 'path:/home/agent/agent-harbor#ci'"
                ),
                "primed Ubuntu path must still verify the full CI devshell: {script}"
            );
        }

        #[test]
        fn every_linux_guest_path_runs_non_root_fuse_preflight() {
            let (_ws, plan) = test_plan_for_guest_scripts();

            for vm_package in [
                AH_TEST_GUEST_PACKAGE,
                GENERIC_NIX_UBUNTU_PACKAGE,
                PRIMED_NIX_UBUNTU_CI_PACKAGE,
                "custom-linux-vm-package",
            ] {
                let wait_script = toolchain_wait_script(vm_package, &plan, 90);
                assert!(
                    wait_script.contains("AH_TEST_IN_VM_FUSE_PREFLIGHT_FAILED")
                        && wait_script.contains("AH_TEST_IN_VM_FUSE_PREFLIGHT_OK")
                        && wait_script.contains("fuse_uid=$(id -u)")
                        && wait_script.contains("exec 9<>\"$fuse_device\""),
                    "{vm_package} must fail closed unless the SSH user can open the real FUSE device: {wait_script}"
                );

                let test_script = exec_tests_script(vm_package, &plan);
                assert!(
                    test_script.contains("export AH_TEST_FUSE_REQUIRED=1"),
                    "{vm_package} must prevent the shared suite wrapper from converting FUSE failures into skips: {test_script}"
                );
            }
        }

        #[test]
        fn generic_ubuntu_test_command_runs_nix_develop_as_ssh_user() {
            let (_ws, plan) = test_plan_for_guest_scripts();
            let script = exec_tests_script(GENERIC_NIX_UBUNTU_PACKAGE, &plan);

            assert!(
                !script.contains("sudo -n env HOME=/root USER=root LOGNAME=root bash -lc"),
                "generic Ubuntu test command must keep crate tests in the SSH user's environment: {script}"
            );
            assert!(
                script.contains("cd '/home/agent/agent-harbor' || exit 1"),
                "Ubuntu test command must preserve the guest workspace: {script}"
            );
            assert!(
                script.contains("export NEXTEST_EXPERIMENTAL_LIBTEST_JSON=1"),
                "Ubuntu test command must enable nextest libtest-json output: {script}"
            );
            assert!(
                script.contains("export AH_TEST_FUSE_REQUIRED=1"),
                "Ubuntu test command must turn any shared-wrapper FUSE skip into a hard failure: {script}"
            );
            assert!(
                script.contains("export SHELL=/bin/bash"),
                "Ubuntu test command must give bash-oriented tests a bash SHELL: {script}"
            );
            assert!(
                script.contains(
                    "mkdir -p '/home/agent/agent-harbor/target/nextest/default' || exit 1"
                ),
                "Ubuntu test command must preserve the configured JUnit parent: {script}"
            );
            assert!(
                script.contains(
                    "nix --extra-experimental-features 'nix-command flakes' develop 'path:/home/agent/agent-harbor#ci' -c 'scripts/run-test-suite.sh' 'cargo' 'nextest' 'run'"
                ),
                "Ubuntu test command must execute cargo nextest through the CI devshell resource wrapper: {script}"
            );
        }

        #[test]
        fn primed_ubuntu_test_command_still_runs_full_ci_devshell() {
            let (_ws, plan) = test_plan_for_guest_scripts();
            let script = exec_tests_script(PRIMED_NIX_UBUNTU_CI_PACKAGE, &plan);

            assert!(
                !script.contains("sudo -n env HOME=/root USER=root LOGNAME=root bash -lc"),
                "primed Ubuntu test command must keep crate tests in the SSH user's environment: {script}"
            );
            assert!(
                script.contains(
                    "nix --extra-experimental-features 'nix-command flakes' develop 'path:/home/agent/agent-harbor#ci' -c 'scripts/run-test-suite.sh' 'cargo' 'nextest' 'run'"
                ),
                "primed Ubuntu test command must execute cargo nextest through the CI devshell resource wrapper: {script}"
            );
            assert!(
                script.contains("export NEXTEST_EXPERIMENTAL_LIBTEST_JSON=1"),
                "primed Ubuntu test command must enable nextest libtest-json output: {script}"
            );
            assert!(
                script.contains("export AH_TEST_FUSE_REQUIRED=1"),
                "primed Ubuntu test command must turn any shared-wrapper FUSE skip into a hard failure: {script}"
            );
            assert!(
                script.contains("export SHELL=/bin/bash"),
                "primed Ubuntu test command must give bash-oriented tests a bash SHELL: {script}"
            );
        }

        #[test]
        fn ah_test_guest_test_command_stays_in_user_context() {
            let (_ws, plan) = test_plan_for_guest_scripts();
            let script = exec_tests_script(AH_TEST_GUEST_PACKAGE, &plan);

            assert!(
                !script.contains("sudo -n env HOME=/root"),
                "ah-test-guest command path must not gain the Ubuntu root wrapper: {script}"
            );
            assert!(
                !script.contains("nix --extra-experimental-features"),
                "ah-test-guest command path must keep using the preinstalled toolchain: {script}"
            );
            assert!(
                script.contains("export NEXTEST_EXPERIMENTAL_LIBTEST_JSON=1"),
                "ah-test-guest command path must enable nextest libtest-json output: {script}"
            );
            assert!(
                script.contains("export AH_TEST_FUSE_REQUIRED=1"),
                "ah-test-guest command path must turn any shared-wrapper FUSE skip into a hard failure: {script}"
            );
            assert!(
                script.contains("'scripts/run-test-suite.sh' 'cargo' 'nextest' 'run'"),
                "ah-test-guest command path must invoke cargo nextest through the resource wrapper: {script}"
            );
        }

        #[test]
        fn generic_ubuntu_junit_collection_reads_from_guest_root_context() {
            let command = guest_root_bash_command(
                "cat '/home/agent/agent-harbor/target/nextest/default/junit.xml'",
            );

            assert_eq!(
                command,
                "sudo -n env HOME=/root USER=root LOGNAME=root bash -lc 'cat '\\''/home/agent/agent-harbor/target/nextest/default/junit.xml'\\'''"
            );
        }

        /// The guest constants are the ones the safety harness checks.
        #[cfg(unix)] // Unix shell, tar and permissions; the safety harness is Unix-only.
        #[test]
        fn safety_marker_constants_match_the_safety_harness() {
            assert_eq!(
                SAFETY_MARKER_PATH,
                ah_safety_harness::vm_marker::MARKER_PATH
            );
            assert_eq!(SAFETY_NONCE_ENV, ah_safety_harness::vm_marker::NONCE_ENV);
            assert_eq!(
                (SAFETY_NONCE_MIN_HEX_DIGITS, SAFETY_NONCE_MAX_HEX_DIGITS),
                (
                    ah_safety_harness::vm_marker::MIN_NONCE_HEX_DIGITS,
                    ah_safety_harness::vm_marker::MAX_NONCE_HEX_DIGITS
                )
            );
            let nonce = generate_safety_nonce();
            assert!(
                ah_safety_harness::vm_marker::is_valid_nonce(&nonce),
                "{nonce}"
            );
            assert_ne!(nonce, generate_safety_nonce(), "nonces must be per run");
        }

        /// The provision script writes the marker atomically as a root-owned,
        /// read-only file in a root-owned directory, refuses a planted
        /// symlink, lifts the AppArmor user-namespace restriction, and is
        /// valid shell.
        #[cfg(unix)] // Unix shell, tar and permissions; the safety harness is Unix-only.
        #[test]
        fn safety_provision_script_writes_a_root_owned_marker() {
            let nonce = "0123456789abcdef0123456789abcdef";
            let script = guest_safety_provision_script(nonce);
            let log = write_unique_test_log("safety-provision-script", &script);
            for expected in [
                "marker_dir='/run/ah-test-in-vm'",
                "marker='/run/ah-test-in-vm/safety-nonce'",
                "if [ -L \"$marker_dir\" ]",
                "install -d -m 0755 -o root -g root \"$marker_dir\"",
                &format!("printf '%s\\n' {nonce} > \"$tmp\""),
                "chown root:root \"$tmp\"",
                "chmod 0444 \"$tmp\"",
                "mv -f \"$tmp\" \"$marker\"",
                "sysctl -q -w kernel.apparmor_restrict_unprivileged_userns=0",
            ] {
                assert!(
                    script.contains(expected),
                    "missing {expected:?}; script: {}",
                    log.display()
                );
            }
            let syntax = StdCommand::new("bash")
                .args(["-n", "-c", &script])
                .reliable_output()
                .expect("run bash -n");
            assert!(
                syntax.status.success(),
                "invalid shell; script: {}",
                log.display()
            );
            // It runs as root in the guest (the marker must not be ownable by
            // the SSH user).
            let wrapped = guest_root_bash_command(&script);
            assert!(wrapped.starts_with("sudo -n env HOME=/root USER=root LOGNAME=root bash -lc "));
        }

        /// Every guest test command exports the nonce (and the closures when
        /// there are any) to the test process.
        #[test]
        fn exec_tests_script_exports_safety_nonce_and_closures() {
            let ws = tempfile::tempdir().expect("workspace");
            let store_path = std::fs::read_dir("/nix/store")
                .ok()
                .and_then(|mut entries| entries.find_map(|e| e.ok()))
                .map(|e| e.path());
            let mut config = TestIsolationConfig::new(ws.path()).with_crate("ah-safety-harness");
            config.safety_nonce = "fedcba9876543210fedcba9876543210".to_string();
            config.guest_closures = store_path.iter().cloned().collect();
            let plan = TestIsolationPlan::validate(config).expect("valid plan");
            for vm_package in [
                AH_TEST_GUEST_PACKAGE,
                GENERIC_NIX_UBUNTU_PACKAGE,
                PRIMED_NIX_UBUNTU_CI_PACKAGE,
                "custom-linux-vm-package",
            ] {
                let script = exec_tests_script(vm_package, &plan);
                assert!(
                    script.contains(
                        "export AH_TEST_IN_VM_SAFETY_NONCE='fedcba9876543210fedcba9876543210'"
                    ),
                    "{vm_package}: {script}"
                );
                if let Some(store_path) = &store_path {
                    assert!(
                        script.contains(&format!(
                            "export AH_TEST_IN_VM_GUEST_CLOSURES='{}'",
                            store_path.display()
                        )),
                        "{vm_package}: {script}"
                    );
                }
                // The export precedes the command it is for.
                let export_at = script.find("AH_TEST_IN_VM_SAFETY_NONCE").expect("export");
                let command_at = script.find("'scripts/run-test-suite.sh'").expect("command");
                assert!(export_at < command_at, "{vm_package}: {script}");
            }
        }

        /// `nix copy` gets every closure and the guest checks each landed.
        #[test]
        fn guest_closure_copy_names_every_path() {
            let target = SshTarget {
                port: 2222,
                username: "agent".to_string(),
                key_path: PathBuf::from("/keys/id"),
            };
            let paths = vec![
                PathBuf::from("/nix/store/aaaa-claude-code-2.1.300"),
                PathBuf::from("/nix/store/bbbb-tool"),
            ];
            let args = nix_copy_store_paths_args(&target, &paths);
            assert_eq!(&args[2..5], ["copy", "--substitute-on-destination", "--to"]);
            assert!(args[5].starts_with("ssh-ng://agent@localhost?"), "{args:?}");
            assert_eq!(
                &args[6..],
                [
                    "/nix/store/aaaa-claude-code-2.1.300",
                    "/nix/store/bbbb-tool"
                ]
            );
            let check = guest_closures_present_script(&paths);
            assert!(
                check.contains("test -e '/nix/store/aaaa-claude-code-2.1.300'"),
                "{check}"
            );
            assert!(check.contains("test -e '/nix/store/bbbb-tool'"), "{check}");
        }

        /// The artifact script, run locally against a test-created tree,
        /// produces an archive the unpacker restores byte for byte; a missing
        /// artifact exits non-zero.
        #[cfg(unix)] // Unix shell, tar and permissions; the safety harness is Unix-only.
        #[test]
        fn artifact_tar_script_round_trips_through_the_unpacker() {
            let source = tempfile::tempdir().expect("source");
            let screens = source.path().join("screens");
            std::fs::create_dir_all(screens.join("nested")).expect("tree");
            std::fs::write(screens.join("prompt.txt"), "Do you want to proceed?\n").expect("file");
            std::fs::write(screens.join("nested/raw.bin"), [0u8, 1, 2, 255]).expect("file");
            let script = guest_artifact_tar_script(&screens);
            let output = StdCommand::new("bash")
                .args(["-c", &script])
                .reliable_output()
                .expect("run artifact script");
            let log = write_unique_test_log(
                "artifact-tar-script",
                &format!(
                    "{script}\n--- stderr ---\n{}",
                    String::from_utf8_lossy(&output.stderr)
                ),
            );
            assert!(
                output.status.success(),
                "script failed; log: {}",
                log.display()
            );

            let destination = tempfile::tempdir().expect("destination");
            let count = unpack_artifact_archive(&output.stdout, destination.path())
                .unwrap_or_else(|e| panic!("{e}; log: {}", log.display()));
            assert!(count >= 4, "{count} entries; log: {}", log.display());
            assert_eq!(
                std::fs::read_to_string(destination.path().join("screens/prompt.txt"))
                    .expect("read"),
                "Do you want to proceed?\n"
            );
            assert_eq!(
                std::fs::read(destination.path().join("screens/nested/raw.bin")).expect("read"),
                [0u8, 1, 2, 255]
            );

            let missing = StdCommand::new("bash")
                .args([
                    "-c",
                    &guest_artifact_tar_script(&source.path().join("absent")),
                ])
                .reliable_output()
                .expect("run artifact script");
            assert_eq!(missing.status.code(), Some(66), "log: {}", log.display());
        }

        /// The archive comes from the guest and is untrusted: links are
        /// skipped and entries that would land outside the destination are
        /// refused, so nothing is written outside it.
        #[cfg(unix)] // Unix shell, tar and permissions; the safety harness is Unix-only.
        #[test]
        fn artifact_unpacker_refuses_entries_escaping_the_destination() {
            fn archive_with(build: impl FnOnce(&mut tar::Builder<Vec<u8>>)) -> Vec<u8> {
                let mut builder = tar::Builder::new(Vec::new());
                build(&mut builder);
                builder.into_inner().expect("finish archive")
            }
            fn file_header(path: &str, size: u64) -> tar::Header {
                let mut header = tar::Header::new_gnu();
                // Bypass `set_path`'s own `..` check: the guest need not use it.
                let name = &mut header.as_old_mut().name;
                name[..path.len()].copy_from_slice(path.as_bytes());
                header.set_size(size);
                header.set_mode(0o644);
                header.set_entry_type(tar::EntryType::Regular);
                header.set_cksum();
                header
            }

            let outer = tempfile::tempdir().expect("outer");
            let destination = outer.path().join("dest");
            std::fs::create_dir(&destination).expect("dest");

            let escape = archive_with(|b| {
                b.append(&file_header("../escaped", 1), &b"x"[..]).expect("append");
            });
            let result = unpack_artifact_archive(&escape, &destination);
            assert!(
                result.is_err() || !outer.path().join("escaped").exists(),
                "a `..` entry was written outside the destination"
            );
            assert!(!outer.path().join("escaped").exists());

            let link = archive_with(|b| {
                let mut header = tar::Header::new_gnu();
                header.set_path("evil").expect("path");
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_link_name(outer.path()).expect("link");
                header.set_size(0);
                header.set_cksum();
                b.append(&header, std::io::empty()).expect("append link");
                b.append(&file_header("evil/through-link", 1), &b"x"[..]).expect("append");
            });
            let _ = unpack_artifact_archive(&link, &destination);
            assert!(
                !outer.path().join("through-link").exists(),
                "an entry was written through a symbolic link"
            );
            assert!(
                std::fs::symlink_metadata(destination.join("evil"))
                    .map(|m| !m.file_type().is_symlink())
                    .unwrap_or(true),
                "a symbolic link was unpacked"
            );
        }
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use std::path::PathBuf;

    fn tmp_workspace() -> tempfile::TempDir {
        tempfile::tempdir().expect("tmpdir")
    }

    #[test]
    fn validate_rejects_shared_writable_host_fs() {
        let ws = tmp_workspace();
        let config = TestIsolationConfig {
            host_fs: HostFsExposure::SharedWritable {
                host_path: ws.path().to_path_buf(),
                guest_path: PathBuf::from("/mnt/host"),
            },
            ..TestIsolationConfig::new(ws.path())
        };
        let err = TestIsolationPlan::validate(config).unwrap_err();
        assert!(matches!(err, TestIsolationError::HostFsWritable { .. }));
    }

    #[test]
    fn validate_accepts_mutagen_only() {
        let ws = tmp_workspace();
        let config = TestIsolationConfig::new(ws.path());
        let plan = TestIsolationPlan::validate(config).expect("validate should pass");
        assert_eq!(plan.config().host_fs, HostFsExposure::MutagenOnly);
    }

    #[test]
    fn validate_accepts_shared_readonly() {
        let ws = tmp_workspace();
        let config = TestIsolationConfig {
            host_fs: HostFsExposure::SharedReadOnly {
                host_path: ws.path().to_path_buf(),
                guest_path: PathBuf::from("/mnt/ro"),
            },
            ..TestIsolationConfig::new(ws.path())
        };
        TestIsolationPlan::validate(config).expect("read-only host-fs is allowed");
    }

    #[test]
    fn validate_rejects_oversized_caps() {
        let ws = tmp_workspace();
        let config = TestIsolationConfig {
            caps: ResourceCaps::new(M34_MAX_VCPUS + 1, M34_MAX_RAM_MIB, M34_MAX_DISK_GIB),
            ..TestIsolationConfig::new(ws.path())
        };
        let err = TestIsolationPlan::validate(config).unwrap_err();
        assert!(matches!(
            err,
            TestIsolationError::ResourceCapsExceeded { .. }
        ));
    }

    #[test]
    fn validate_rejects_missing_workspace() {
        let config = TestIsolationConfig::new("/definitely/does/not/exist/ah-test-ws");
        let err = TestIsolationPlan::validate(config).unwrap_err();
        assert!(matches!(err, TestIsolationError::InvalidHostWorkspace(_)));
    }

    #[test]
    fn guest_test_command_workspace_default() {
        let ws = tmp_workspace();
        let config = TestIsolationConfig::new(ws.path());
        let cmd = config.guest_test_command();
        assert_eq!(
            cmd.first().map(String::as_str),
            Some("scripts/run-test-suite.sh")
        );
        assert!(cmd.iter().any(|s| s == "--workspace"));
        assert!(!cmd.iter().any(|s| s == "-p"));
    }

    #[test]
    fn guest_test_command_single_crate() {
        let ws = tmp_workspace();
        let config = TestIsolationConfig::new(ws.path()).with_crate("agentharborfs");
        let cmd = config.guest_test_command();
        assert_eq!(
            cmd.first().map(String::as_str),
            Some("scripts/run-test-suite.sh")
        );
        assert!(cmd.windows(2).any(|w| w == ["-p", "agentharborfs"]));
        assert!(!cmd.iter().any(|s| s == "--workspace"));
    }

    #[test]
    fn guest_test_command_preserves_exact_structured_nextest_argv() {
        let ws = tmp_workspace();
        let config = TestIsolationConfig::new(ws.path())
            .with_crate("agentharborfs-fuse-host")
            .with_nextest_args([
                "--features",
                "fuse",
                "--test",
                "target with spaces",
                "-E",
                "test(negative_dentry_does_not_outlive_create)",
                "--",
                "literal;not-shell",
            ]);

        assert_eq!(
            config.guest_test_command(),
            vec![
                "scripts/run-test-suite.sh",
                "cargo",
                "nextest",
                "run",
                "--message-format",
                "libtest-json",
                "-p",
                "agentharborfs-fuse-host",
                "--features",
                "fuse",
                "--test",
                "target with spaces",
                "-E",
                "test(negative_dentry_does_not_outlive_create)",
                "--",
                "literal;not-shell",
            ]
        );
    }

    #[test]
    fn validate_rejects_harness_owned_nextest_output_arguments() {
        let ws = tmp_workspace();
        for argument in ["--profile=ci", "-Pci", "--message-format-version=0.1"] {
            let config = TestIsolationConfig::new(ws.path())
                .with_crate("agentharborfs-fuse-host")
                .with_nextest_args([argument]);
            let error = TestIsolationPlan::validate(config)
                .expect_err(&format!("{argument} override must fail"));

            assert!(matches!(
                error,
                TestIsolationError::InvalidNextestArgument { argument: ref rejected, .. }
                    if rejected == argument
            ));
        }
    }

    #[test]
    fn validate_rejects_ambiguous_duplicate_package_selection() {
        let ws = tmp_workspace();
        for arguments in [
            vec!["-p", "agentharborfs-core"],
            vec!["--all"],
            vec!["--exclude=agentharborfs-core"],
        ] {
            let rejected = arguments[0];
            let config = TestIsolationConfig::new(ws.path())
                .with_crate("agentharborfs-fuse-host")
                .with_nextest_args(arguments);
            let error = TestIsolationPlan::validate(config)
                .expect_err(&format!("duplicate selector {rejected} must fail"));

            assert!(matches!(
                error,
                TestIsolationError::InvalidNextestArgument { ref argument, .. }
                    if argument == rejected
            ));
        }
    }

    #[test]
    fn validate_allows_test_binary_arguments_after_nested_separator() {
        let ws = tmp_workspace();
        let config = TestIsolationConfig::new(ws.path())
            .with_crate("agentharborfs-fuse-host")
            .with_nextest_args(["--", "--profile", "literal-test-value"]);

        TestIsolationPlan::validate(config)
            .expect("arguments after nextest's separator belong to the test binary");
    }

    #[test]
    fn host_fs_exposure_classifies_writable_only_as_unsafe() {
        let ws = tmp_workspace();
        assert!(!HostFsExposure::MutagenOnly.is_writable_host_fs());
        assert!(
            !HostFsExposure::SharedReadOnly {
                host_path: ws.path().to_path_buf(),
                guest_path: PathBuf::from("/mnt"),
            }
            .is_writable_host_fs()
        );
        assert!(
            HostFsExposure::SharedWritable {
                host_path: ws.path().to_path_buf(),
                guest_path: PathBuf::from("/mnt"),
            }
            .is_writable_host_fs()
        );
    }

    #[test]
    fn junit_summary_parses_passing_xml() {
        let xml = r#"<?xml version="1.0"?>
<testsuites tests="10" failures="0" errors="0" skipped="2">
</testsuites>"#;
        let s = TestRunSummary::from_junit_xml(xml);
        assert_eq!(s.total, 10);
        assert_eq!(s.failed, 0);
        assert_eq!(s.skipped, 2);
        assert_eq!(s.passed, 8);
        assert!(s.is_pass());
    }

    #[test]
    fn junit_summary_parses_failing_xml() {
        let xml = r#"<?xml version="1.0"?>
<testsuites tests="5" failures="2" errors="1" skipped="0">
</testsuites>"#;
        let s = TestRunSummary::from_junit_xml(xml);
        assert_eq!(s.failed, 3);
        assert!(!s.is_pass());
    }

    #[tokio::test]
    async fn orchestrator_runs_all_stages_in_order_on_happy_path() {
        let ws = tmp_workspace();
        let junit = ws.path().join("junit.xml");
        let config = TestIsolationConfig {
            host_junit_output: junit.clone(),
            ..TestIsolationConfig::new(ws.path())
        };
        let plan = TestIsolationPlan::validate(config).unwrap();
        let hooks = mock::MockLifecycle::passing();
        let outcome = run_test_isolation(plan, &hooks).await.expect("happy path");
        let calls = hooks.recorder.calls.lock().unwrap().clone();
        // Validate stage doesn't go through the hook, but every other
        // one does — and in order.
        let expected: Vec<TestIsolationStage> = TestIsolationStage::ORDER
            .iter()
            .copied()
            .filter(|s| *s != TestIsolationStage::Validate)
            .collect();
        assert_eq!(calls, expected);
        assert!(outcome.summary.as_ref().unwrap().is_pass());
        assert_eq!(outcome.host_junit_path.as_deref(), Some(junit.as_path()));
    }

    #[tokio::test]
    async fn orchestrator_runs_teardown_after_stage_failure() {
        let ws = tmp_workspace();
        let config = TestIsolationConfig::new(ws.path());
        let plan = TestIsolationPlan::validate(config).unwrap();
        let mut hooks = mock::MockLifecycle::passing();
        hooks.fail_at = Some(TestIsolationStage::Boot);
        let err = run_test_isolation(plan, &hooks).await.unwrap_err();
        assert!(matches!(
            err,
            TestIsolationError::StageFailed {
                stage: TestIsolationStage::Boot,
                ..
            }
        ));
        let calls = hooks.recorder.calls.lock().unwrap().clone();
        assert!(calls.contains(&TestIsolationStage::Boot));
        assert!(calls.contains(&TestIsolationStage::Teardown));
    }

    #[tokio::test]
    async fn orchestrator_preserves_guest_preparation_failure_and_runs_teardown() {
        let ws = tmp_workspace();
        let log_path = ws.path().join("prepare-failure-teardown.log");
        let plan = TestIsolationPlan::validate(TestIsolationConfig::new(ws.path())).unwrap();
        let mut hooks = mock::MockLifecycle::passing();
        hooks.fail_at = Some(TestIsolationStage::PrepareGuest);
        let error = run_test_isolation(plan, &hooks)
            .await
            .expect_err("preparation failure must abort the run");
        let calls = hooks.recorder.calls.lock().unwrap().clone();
        std::fs::write(&log_path, format!("error={error}\ncalls={calls:?}\n"))
            .expect("write unique preparation-failure log");
        assert!(
            matches!(
                error,
                TestIsolationError::StageFailed {
                    stage: TestIsolationStage::PrepareGuest,
                    ..
                }
            ),
            "preparation must remain the primary error; full log: {}",
            log_path.display()
        );
        assert_eq!(
            calls.last(),
            Some(&TestIsolationStage::Teardown),
            "teardown must run after guest preparation fails; full log: {}",
            log_path.display()
        );
        assert!(
            !calls.contains(&TestIsolationStage::SyncSource),
            "source transfer and compilation must not start after failed capacity preparation; full log: {}",
            log_path.display()
        );
    }

    #[tokio::test]
    async fn orchestrator_runs_teardown_after_cancellation() {
        let ws = tmp_workspace();
        let config = TestIsolationConfig::new(ws.path());
        let plan = TestIsolationPlan::validate(config).unwrap();
        let mut hooks = mock::MockLifecycle::passing();
        hooks.block_at = Some(TestIsolationStage::AwaitSyncFlush);
        let cancel = hooks.block_started.notified();

        let err = run_test_isolation_until_cancelled(plan, &hooks, cancel).await.unwrap_err();

        assert!(matches!(err, TestIsolationError::Interrupted));
        let calls = hooks.recorder.calls.lock().unwrap().clone();
        assert!(calls.contains(&TestIsolationStage::AwaitSyncFlush));
        assert!(calls.contains(&TestIsolationStage::Teardown));
    }

    #[tokio::test]
    async fn orchestrator_marks_nonzero_exit_as_failure_even_without_junit_failures() {
        let ws = tmp_workspace();
        let junit = ws.path().join("junit.xml");
        let config = TestIsolationConfig {
            host_junit_output: junit,
            ..TestIsolationConfig::new(ws.path())
        };
        let plan = TestIsolationPlan::validate(config).unwrap();
        let mut hooks = mock::MockLifecycle::passing();
        hooks.exec_exit_code = 101; // cargo panic exit code
        let outcome = run_test_isolation(plan, &hooks).await.unwrap();
        assert!(!outcome.summary.unwrap().is_pass());
    }

    #[tokio::test]
    async fn orchestrator_tolerates_partial_write_in_sync() {
        let ws = tmp_workspace();
        let junit = ws.path().join("junit.xml");
        let config = TestIsolationConfig {
            host_junit_output: junit,
            ..TestIsolationConfig::new(ws.path())
        };
        let plan = TestIsolationPlan::validate(config).unwrap();
        let mut hooks = mock::MockLifecycle::passing();
        hooks.simulate_partial_write = true;
        let outcome = run_test_isolation(plan, &hooks).await.expect("recovers");
        assert!(outcome.summary.unwrap().is_pass());
    }
}

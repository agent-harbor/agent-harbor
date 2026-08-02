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
//! parallel cargo builds, FUSE-heavy AgentFS tests, and electron e2e load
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
    /// over-aggressive `cargo clean`, or a panicked AgentFS daemon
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
    /// Cargo test selector — `Some("agentfs")` runs one crate; `None`
    /// runs the full heavy suite (`just test-all` inside the guest).
    pub crate_selector: Option<String>,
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
            guest_junit_path: PathBuf::from(
                "/home/agent/agent-harbor/target/nextest/default/junit.xml",
            ),
            host_junit_output: PathBuf::from("target/nextest/test-in-vm/junit.xml"),
            caps: ResourceCaps::default(),
            host_fs: HostFsExposure::MutagenOnly,
            stage_timeouts: BTreeMap::new(),
            default_timeout: Duration::from_secs(30 * 60),
        }
    }

    /// Convenience builder: narrow the run to a single crate.
    pub fn with_crate(mut self, crate_name: impl Into<String>) -> Self {
        self.crate_selector = Some(crate_name.into());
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
    /// The output is intentionally a `Vec<String>` so the guest-side
    /// SSH wrapper can pass it straight to `Command::args` without
    /// re-shell-splitting; this also keeps the surface testable on the
    /// host without spawning a VM.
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
    use crate::{VMConfig, VMInstance, shell_escape};
    use fs2::FileExt;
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

                let probe_script = generic_ubuntu_toolchain_probe_script(plan);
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
            Box::pin(async move { self.wait_for_toolchain(plan).await })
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

    #[cfg(not(unix))]
    fn filesystem_device_id(_path: &Path) -> std::io::Result<u64> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "the local QEMU capacity lease requires a Unix filesystem identity",
        ))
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

        if let Err(error) = file.try_lock_exclusive() {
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
        let destination = path_for_guest_shell(guest_workspace);
        let prepare = format!("set -euo pipefail; rm -rf {destination}; mkdir -p {destination}");
        let prepare_result = run_ssh_command(target, &prepare, timeout_duration).await?;
        if prepare_result.status != 0 {
            return Err(Box::new(std::io::Error::other(format!(
                "failed to prepare guest workspace: {}",
                prepare_result.stderr
            ))));
        }

        let copy_script = workspace_copy_script(target, host_workspace, guest_workspace);
        let output = tokio::time::timeout(
            timeout_duration,
            Command::new("bash").arg("-lc").arg(copy_script).output(),
        )
        .await
        .map_err(|_| {
            Box::new(std::io::Error::other(format!(
                "workspace copy timed out after {timeout_duration:?}"
            ))) as Box<dyn std::error::Error + Send + Sync>
        })??;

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
        host_workspace: &Path,
        guest_workspace: &Path,
    ) -> String {
        let archive_command = git_tracked_archive_command(host_workspace);
        let destination = path_for_guest_shell(guest_workspace);
        let remote = shell_escape(&format!("{}@localhost", target.username));
        let remote_extract = shell_escape(&format!(
            "tar -C {destination} --no-same-owner --no-overwrite-dir -xf -"
        ));
        let key_path = shell_escape(&target.key_path.display().to_string());

        format!(
            r#"
set -euo pipefail
{archive_command} | \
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
        )
    }

    fn git_tracked_archive_command(host_workspace: &Path) -> String {
        let host_workspace = shell_escape(&host_workspace.display().to_string());
        format!(
            r#"if ! git -C {host_workspace} rev-parse --show-toplevel >/dev/null 2>&1; then
  echo "host workspace is not a Git worktree: {host_workspace}" >&2
  exit 125
fi
git -C {host_workspace} ls-files -z --cached --recurse-submodules | \
while IFS= read -r -d '' tracked_path; do
  if [[ -e {host_workspace}/"$tracked_path" || -L {host_workspace}/"$tracked_path" ]]; then
    printf '%s\0' "$tracked_path"
  fi
done | \
tar -C {host_workspace} \
  --null \
  --verbatim-files-from \
  --no-recursion \
  --files-from - \
  -cf -"#
        )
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
        let toolchain_probe = nix_develop_command(
            &guest_flake_ref,
            "sh -lc 'cargo --version >/dev/null && cargo nextest --version >/dev/null && just --version >/dev/null'",
        );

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
"#,
            )
        } else if is_ubuntu_nix_vm_package(vm_package) {
            format!(
                r#"
{ready}
{probe}
"#,
                ready = ubuntu_nix_ready_script(vm_package, timeout_secs),
                probe = generic_ubuntu_toolchain_probe_script(plan),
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
{toolchain_probe}
"#,
            )
        }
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

    fn generic_ubuntu_toolchain_probe_script(plan: &TestIsolationPlan) -> String {
        let guest_workspace = path_for_guest_shell(&plan.config().guest_workspace);
        let guest_flake_ref = flake_path_ref_for_shell(&plan.config().guest_workspace);
        let toolchain_probe = nix_develop_command(
            &guest_flake_ref,
            "sh -lc 'cargo --version >/dev/null && cargo nextest --version >/dev/null && just --version >/dev/null'",
        );
        guest_root_bash_command(&format!(
            r#"
set -euo pipefail
if [ -f /etc/profile.d/nix.sh ]; then
  . /etc/profile.d/nix.sh
fi
cd {guest_workspace}
{toolchain_probe}
"#,
        ))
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

        if vm_package == AH_TEST_GUEST_PACKAGE {
            format!(
                r#"
set -uo pipefail
cd {guest_workspace}
mkdir -p {junit_parent}
export NEXTEST_EXPERIMENTAL_LIBTEST_JSON=1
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
        fn workspace_copy_script_uses_git_tracked_archive_with_submodules() {
            let target = SshTarget {
                port: 4022,
                username: "agent".to_string(),
                key_path: PathBuf::from("/tmp/key with spaces"),
            };
            let script = workspace_copy_script(
                &target,
                Path::new("/tmp/agent harbor"),
                Path::new("/home/agent/agent-harbor"),
            );

            assert!(
                script.contains(
                    "git -C '/tmp/agent harbor' ls-files -z --cached --recurse-submodules"
                ),
                "copy script must source files from Git, including submodules: {script}"
            );
            assert!(
                script.contains("--null")
                    && script.contains("--verbatim-files-from")
                    && script.contains("--no-recursion")
                    && script.contains("--files-from -")
                    && script.contains("while IFS= read -r -d '' tracked_path")
                    && script.contains("printf '%s\\0' \"$tracked_path\"")
                    && !script.contains("--ignore-failed-read"),
                "copy script must discard deleted entries before feeding Git's NUL-delimited tracked file list into portable tar: {script}"
            );
            assert!(
                !script.contains("-cf - .") && !script.contains("--exclude=./target"),
                "copy script must not tar the whole host workspace with ad-hoc excludes: {script}"
            );
            assert!(
                script.contains("--no-same-owner --no-overwrite-dir -xf -"),
                "guest extraction must not restore host ownership or replace its fresh destination directory: {script}"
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
                    .output()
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
                    .output()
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

            let archive_command = git_tracked_archive_command(ws.path());
            let archive_path = ws.path().join("workspace.tar");
            let archive_output = std::process::Command::new("bash")
                .arg("-lc")
                .arg(format!(
                    "{archive_command} > {}",
                    shell_escape(&archive_path.display().to_string()),
                ))
                .output()
                .expect("create tracked archive");
            let extracted = ws.path().join("extracted");
            std::fs::create_dir(&extracted).expect("extraction root");
            let extract_output = std::process::Command::new("tar")
                .arg("-C")
                .arg(&extracted)
                .args(["--no-same-owner", "--no-overwrite-dir", "-xf"])
                .arg(&archive_path)
                .output()
                .expect("extract tracked archive");
            let listing_output = std::process::Command::new("tar")
                .arg("-tf")
                .arg(&archive_path)
                .output()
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
            let log_path = root.path().join("tracked-submodule-regression.log");
            std::fs::create_dir(&workspace).expect("workspace directory");
            std::fs::create_dir(&platform_origin).expect("platform origin directory");
            std::fs::create_dir(&extracted).expect("extraction directory");

            let mut command_log = String::new();
            let mut run = |label: &str, command: &mut std::process::Command| {
                let output = command.output().unwrap_or_else(|error| {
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
            let archive_command = git_tracked_archive_command(&workspace);
            run(
                "tracked archive",
                std::process::Command::new("bash").arg("-lc").arg(format!(
                    "{archive_command} > {}",
                    shell_escape(&archive_path.display().to_string())
                )),
            );
            run(
                "archive extraction",
                std::process::Command::new("tar")
                    .arg("-C")
                    .arg(&extracted)
                    .args(["--no-same-owner", "--no-overwrite-dir", "-xf"])
                    .arg(&archive_path),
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
                .output()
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
        fn generic_ubuntu_toolchain_probe_runs_nix_as_guest_root() {
            let (_ws, plan) = test_plan_for_guest_scripts();
            let script = toolchain_wait_script(GENERIC_NIX_UBUNTU_PACKAGE, &plan, 90);

            assert!(
                script.contains("sudo -n true"),
                "generic Ubuntu path must fail fast without passwordless sudo: {script}"
            );
            assert!(
                script.contains("sudo -n env HOME=/root USER=root LOGNAME=root bash -lc"),
                "generic Ubuntu path must enter a root shell for Nix: {script}"
            );
            assert!(
                script.contains(
                    "command -v nix >/dev/null 2>&1 && test -f /etc/ah-nix-cache-configured"
                ),
                "generic Ubuntu path must probe Nix from the same root context: {script}"
            );
            assert!(
                script.contains("cd '\\''/home/agent/agent-harbor'\\''"),
                "root-context Nix probe must preserve the guest workspace: {script}"
            );
            assert!(
                script.contains(
                    "nix --extra-experimental-features '\\''nix-command flakes'\\'' develop '\\''path:/home/agent/agent-harbor#ci'\\''"
                ),
                "root-context toolchain probe must use the project CI devshell: {script}"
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
                    "nix --extra-experimental-features '\\''nix-command flakes'\\'' develop '\\''path:/home/agent/agent-harbor#ci'\\''"
                ),
                "primed Ubuntu path must still verify the full CI devshell: {script}"
            );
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
        let config = TestIsolationConfig::new(ws.path()).with_crate("agentfs");
        let cmd = config.guest_test_command();
        assert_eq!(
            cmd.first().map(String::as_str),
            Some("scripts/run-test-suite.sh")
        );
        assert!(cmd.windows(2).any(|w| w == ["-p", "agentfs"]));
        assert!(!cmd.iter().any(|s| s == "--workspace"));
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

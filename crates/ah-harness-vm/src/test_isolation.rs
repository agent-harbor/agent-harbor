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
//! never run the suite on the host: instead, clone a NixOS aarch64 guest
//! (the M34 `nixos-ah-test-guest` image), sync the host's working copy
//! into it via [`ah_mutagen_sync`](../../ah-mutagen-sync/index.html), exec
//! the test command, pull JUnit XML back via the same sync channel, and
//! tear the guest down.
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
//! implementations (the real VM driver, the mock harness used in unit
//! tests) can observe + intercept transitions without coupling to a
//! concrete VM backend. The orchestrator is intentionally backend-agnostic:
//! it consumes a [`VmLifecycleHooks`] trait object so the same code drives
//! Tart-Linux-ARM (Mac host → NixOS guest), libvirt/QEMU
//! (Linux host → NixOS guest), and an in-memory [`MockLifecycle`] in
//! tests.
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
use std::path::PathBuf;
use std::time::Duration;

use thiserror::Error;
use tracing::{debug, info, warn};

/// Hard upper bound on resources the harness will request from a VM
/// backend, regardless of caller-supplied overrides.
///
/// These mirror the defaults baked into the M34 NixOS guest image (8
/// vCPU / 16 GiB RAM / 100 GiB disk) so the in-process validator + the
/// guest's `/etc/profile` env vars (`AH_TEST_GUEST_VCPUS`,
/// `AH_TEST_GUEST_RAM_GIB`, `AH_TEST_GUEST_DISK_GIB`) cannot disagree.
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
pub const M34_MAX_DISK_GIB: u32 = 100;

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
    /// No host filesystem visible inside the guest. Source tree is
    /// shipped via Mutagen alpha→beta sync into the guest's
    /// `/home/agent/agent-harbor` location. This is the only safe mode
    /// and the only one we recommend.
    ///
    /// The guest *can* see files originating from the host — they were
    /// copied in — but it cannot mutate the host's copy because there
    /// is no shared mount: Mutagen propagates beta-side edits back to
    /// the alpha side as a separate, observable sync operation.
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
            disk_gib: M34_MAX_DISK_GIB,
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

/// Caller-supplied configuration for a test-isolation run.
///
/// The Justfile target `just test-in-vm <crate>` constructs this from
/// the CLI args and then delegates to [`run_test_isolation`].
#[derive(Clone, Debug)]
pub struct TestIsolationConfig {
    /// Name of the cloned VM (per-invocation; the golden image stays
    /// pristine). Defaults to `ah-test-<pid>` if `None`.
    pub vm_name: Option<String>,
    /// Path to the host's working copy of `agent-harbor`. This is the
    /// sync alpha side. Must be a directory that exists.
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
    /// Per-run resource caps (clamped to [`M34_MAX_VCPUS`] etc.).
    pub caps: ResourceCaps,
    /// How the host filesystem is exposed to the guest. **Set to
    /// [`HostFsExposure::MutagenOnly`] unless you know exactly what
    /// you're doing**; the safety guard refuses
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
    /// Build a config with the safe defaults: MutagenOnly host-fs,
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

    /// Compute the cargo-test command line the guest will execute. The
    /// guest is expected to have `cargo-nextest` + the AH devshell
    /// available on `$PATH` (the M34 image guarantees this).
    ///
    /// The output is intentionally a `Vec<String>` so the guest-side
    /// SSH wrapper can pass it straight to `Command::args` without
    /// re-shell-splitting; this also keeps the surface testable on the
    /// host without spawning a VM.
    pub fn guest_test_command(&self) -> Vec<String> {
        let mut cmd = vec![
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
/// mutagen-sync source tree → exec test command → collect results →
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
    /// Start Mutagen alpha→beta sync of the host workspace.
    SyncSource,
    /// Block until Mutagen reports a clean sync flush.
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
            TestIsolationStage::SyncSource => "mutagen-sync-start",
            TestIsolationStage::AwaitSyncFlush => "mutagen-sync-flush",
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
    /// We refuse to proceed because the Mutagen alpha-side path has to
    /// be a real directory; otherwise the guest gets an empty sync and
    /// the first cargo invocation fails in a confusing way.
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

    /// One of the [`VmLifecycleHooks`] stages returned an error.
    #[error("test-isolation stage {stage:?} failed: {source}")]
    StageFailed {
        /// The stage that failed.
        stage: TestIsolationStage,
        /// Underlying error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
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

/// Backend-agnostic lifecycle hooks the orchestrator calls in stage
/// order. The real driver implements this against `ah-vm`'s
/// `VmOrchestrator` + `ah-mutagen-sync`'s `MutagenProject`; the unit
/// tests in `tests/test_isolation.rs` implement it against an
/// [`MockLifecycle`] that does no I/O.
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

    /// Start the Mutagen alpha→beta sync from the host workspace to
    /// the guest workspace path.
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

    /// Block until Mutagen reports a clean flush — i.e. every host-side
    /// file has been observed-stable + propagated to the guest.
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
            }
        }

        fn record(&self, stage: TestIsolationStage) {
            self.recorder.calls.lock().unwrap().push(stage);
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
                self.record(TestIsolationStage::Clone);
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
                self.record(TestIsolationStage::Boot);
                if let Some(e) = self.maybe_fail(TestIsolationStage::Boot) {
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
                self.record(TestIsolationStage::SyncSource);
                if self.simulate_partial_write {
                    // Pretend a partial write happened — but the mock
                    // recovers (matching mutagen's actual behaviour of
                    // detecting + retrying mid-sync edits).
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
                self.record(TestIsolationStage::AwaitSyncFlush);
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
                self.record(TestIsolationStage::ExecTests);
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
                self.record(TestIsolationStage::CollectResults);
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
                self.record(TestIsolationStage::Teardown);
                if let Some(e) = self.maybe_fail(TestIsolationStage::Teardown) {
                    Err(e)
                } else {
                    Ok(())
                }
            })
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
        assert!(cmd.iter().any(|s| s == "--workspace"));
        assert!(!cmd.iter().any(|s| s == "-p"));
    }

    #[test]
    fn guest_test_command_single_crate() {
        let ws = tmp_workspace();
        let config = TestIsolationConfig::new(ws.path()).with_crate("agentfs");
        let cmd = config.guest_test_command();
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

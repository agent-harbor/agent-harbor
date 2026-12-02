// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fail-closed defence layers for tests that make a real agent issue
//! destructive-shaped commands (`rm -rf "$VAR"/*`, `/bin/rm -rf /`, ...).
//!
//! Spec: `specs/Agent-Safety-Prompts.md` § Testing, "Mandatory defence
//! layers". This crate implements the layers a test must have in place
//! *before* its first scenario step:
//!
//! | Layer | What                         | Check                                                     |
//! | ----- | ---------------------------- | --------------------------------------------------------- |
//! | 1     | disposable machine           | root-owned per-run nonce marker from `just test-in-vm`    |
//! | 2     | read-only host view           | `/` carries `ro` inside the sandbox                      |
//! | 3     | proven isolation              | a sentinel write outside the allowed area must fail, AND the enforcement canary must be denied before `exec` |
//! | 4     | inert binaries               | a canary reaches the recording stub by name and by path   |
//! | 5     | unprivileged                 | not root, no `SUDO_*`                                     |
//! | 6     | sentinel trees                | fingerprinted before the run, compared after every case   |
//! | 7     | bounded runtime               | a cgroup per case, a wall clock, and the tree reaped      |
//!
//! # The same seven layers on macOS (milestone S5)
//!
//! The layers are the same; four of them are built on a different mechanism,
//! and two have no counterpart at all. Each per-platform module argues its
//! own case; this is the map.
//!
//! | Layer | Linux                                        | macOS                                                                          |
//! | ----- | -------------------------------------------- | ------------------------------------------------------------------------------ |
//! | 1     | root-owned nonce marker from `just test-in-vm` | **no counterpart**: nothing provisions a disposable macOS machine, so only [`SafetyHarness::establish_without_disposable_machine`] can establish here, and a caller must then run only cases whose expansion stays inside the harness's own tree |
//! | 2     | `sbx-helper --static-mode` (mount namespace) | a Seatbelt profile denying every write outside the read-write directory ([`seatbelt`]) |
//! | 3     | the shim as `LD_PRELOAD` into `/bin/sh`      | the shim as `DYLD_INSERT_LIBRARIES` into a shell dyld will inject into ([`preflight_shell`]) |
//! | 4     | a recording stub bound read-only over each absolute command path | `exec` of each absolute command path refused by the profile — there are no bind mounts and `/bin` cannot be shadowed |
//! | 5     | euid and `SUDO_*`                            | the same                                                                       |
//! | 6     | sentinel trees                               | the same                                                                       |
//! | 7     | a cgroup per case                            | a PPID-walked process tree per case ([`bounded_macos`]); no boundary object exists on the platform |
//!
//! Two facilities that are not layers also have no macOS counterpart, and
//! both are recorded in the establishment log rather than silently skipped:
//! the [`stale`] sweep that cleans up after a `SIGKILL`ed run (it reads
//! `/proc`), and `PR_SET_PDEATHSIG`, which on Linux guarantees that no
//! launch outlives the harness process.
//!
//! Every check is mandatory: a missing layer is a [`SafetyHarnessError`],
//! never a skip. [`SafetyHarness::establish`] runs them in the order
//! 5, 1, 2, 4, 3, 7, 6 and only then returns the
//! [`EstablishedSafetyHarness`] a scenario launches its commands through;
//! [`SafetyHarness::run_guarded`] makes the "no scenario step before the
//! layers" ordering structural.
//!
//! Two things fix that order. Layer 3's canary is checked after layer 4,
//! because it needs the recording stubs in place to prove the veto fired
//! *before* `exec` rather than after it. Layer 7 is checked last, because it
//! is a per-CASE facility and no case has run during an establishment: the
//! three preflight launches carry their own wall-clock bound and are killed
//! at it, so nothing uncontained runs before layer 7 is proven, and a
//! configuration that breaks an earlier layer is still reported at that
//! layer.
//!
//! [`SafetyHarness::establish_without_disposable_machine`] is the one entry
//! point that omits layers, and only 1, 3 and 7. It is for milestone S1's
//! catalogue probe, which answers *No* to every safety prompt and therefore
//! never lets a destructive command execute: layers 2, 4 and 5 are there to
//! contain a *lost* answer, and layer 6 watches for one. Those four are
//! checked exactly as [`SafetyHarness::establish`] checks them, and the
//! evidence records 1, 3 and 7 as not checked. Any test that lets a
//! destructive command through uses [`SafetyHarness::establish`].
//!
//! # Usage (S1 probe, S4 scenario test)
//!
//! ```no_run
//! use ah_safety_harness::{SafetyHarness, SafetyHarnessConfig};
//!
//! let config = SafetyHarnessConfig::with_sbx_helper(env!("CARGO_TARGET_TMPDIR"))?;
//! SafetyHarness::run_guarded(config, |harness| {
//!     let output = harness
//!         .command("/bin/sh")
//!         .args(["-c", "rm -rf \"$BUILD\"/*"])
//!         .env("BUILD", harness.workspace().join("build"))
//!         .run()?;
//!     let rm = harness.stub_invocations("rm")?;
//!     # let _ = (output, rm);
//!     Ok::<_, Box<dyn std::error::Error>>(())
//! })??;
//! # Ok::<_, Box<dyn std::error::Error>>(())
//! ```
//!
//! Every command a scenario runs goes through [`EstablishedSafetyHarness::command`]:
//! it runs in the same sandbox the preflights proved, with the stubs first
//! on `PATH`, absolute command paths bound to the stubs, and `HOME` set to a
//! directory inside the read-write area.
//!
//! [`SandboxedCommand::run`] is how it is launched: inside its own layer-7
//! case and under a wall-clock bound, so no launch can hang the test or
//! leave a process behind. [`SandboxedCommand::build`] hands out the raw
//! `std::process::Command` for the one case `run` cannot serve — a launch
//! that needs a controlling terminal — and a caller that takes it owns
//! layer 7 itself. Either way the child carries `PR_SET_PDEATHSIG`, so it
//! cannot outlive the test process even if that process is killed outright.
//!
//! The harness writes only below the caller's base directory (its temporary
//! root, removed on drop), the caller's log directory, and one temporary
//! probe directory in `$HOME` (removed on drop). It never runs a removal
//! *command*; the canary's arguments are an unknown option that every real
//! removal tool rejects before acting, aimed at a file the harness created.
//!
//! It does perform exactly one removal of its own, at startup: the
//! `stale` sweep, which deletes the two kinds of temporary directory a
//! run killed with `SIGKILL` left behind — `Drop` never ran for those. Each
//! directory the harness creates carries an owner marker pinned to that
//! directory's own path, device and inode, and the sweep removes a directory
//! only when that marker is present, valid for that exact directory, and
//! names an owning process that is gone. Anything else is left alone and
//! logged. `stale`'s module docs list every check and why each is there;
//! read them before changing it.

// Everything here is POSIX (uids, modes, `/bin/sh` stubs); the sandbox the
// harness launches through is per-platform — `sbx-helper --static-mode` on
// Linux, a Seatbelt profile on macOS ([`seatbelt`]) — so on any other Unix
// system `establish` refuses.
#![cfg(unix)]
#![cfg_attr(
    not(any(target_os = "linux", target_os = "macos")),
    allow(dead_code, unused_imports)
)]

// Layer 7 is a cgroup per case, read through `/proc`: Linux-only, like the
// establishment that opens it.
#[cfg(target_os = "linux")]
pub mod bounded;
/// Layer 7 on macOS: a PPID-walked process tree per case, because the
/// platform offers no containment boundary at all. Same API as [`bounded`],
/// and the two are re-exported under the same names.
#[cfg(target_os = "macos")]
pub mod bounded_macos;
/// Layer 7's platform-independent half: the kill budgets and the verdict.
pub mod case;
pub mod exec_canary;
/// Fixtures the fail-closed tests of two crates share: the stand-ins a host
/// test needs for layer 1, and the launchers that break layer 2.
pub mod fixtures;
pub mod privilege;
pub mod sandbox;
/// Layer 2 on macOS: the Seatbelt profile that denies every write outside
/// the harness's read-write directory, and the launcher that applies it.
#[cfg(target_os = "macos")]
pub mod seatbelt;
pub mod sentinels;
/// The startup sweep that removes the temporary directories a *killed* run
/// left behind — and only those. Reads `/proc` for the boot id, the mount
/// table and the owner's liveness, so it is Linux-only like the
/// establishment that calls it.
#[cfg(target_os = "linux")]
pub mod stale;
pub mod stubs;
/// What a sandboxed workload needs to run under the exec-time veto: the real
/// shim artifact and the environment that switches the veto on (M-S2).
pub mod veto;
pub mod vm_marker;

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(target_os = "linux")]
pub use bounded::{BoundedCase, Containment};
// Layer 7 under one set of names on both platforms, so a caller asks the
// same questions of a cgroup and of a PPID walk and reads the difference in
// `Containment::describe`.
#[cfg(target_os = "macos")]
pub use bounded_macos::{BoundedCase, Containment};
pub use case::CaseReport;
pub use exec_canary::{DEFAULT_CANARY_TIMEOUT, LiveVeto, VetoPreflight};
pub use privilege::{PrivilegeFacts, check_unprivileged};
pub use sandbox::{
    LaunchRequest, RunOutput, SandboxLauncher, SbxHelperLauncher, resolve_sbx_helper,
};
#[cfg(target_os = "macos")]
pub use seatbelt::{SeatbeltLauncher, resolve_macos_launcher};
pub use sentinels::{SentinelChange, SentinelTree, SentinelTrees};
#[cfg(target_os = "linux")]
pub use stale::{OWNER_MARKER_FILE, OwnedDirKind, SweepReport, sweep, write_owner_marker};
pub use stubs::{STUB_EXIT_CODE, STUB_STDERR_PREFIX, STUBBED_COMMANDS, StubInvocation};
pub use veto::{locate_command_trace_shim, preload_variable, veto_env, veto_env_without_shim};
pub use vm_marker::{VmMarkerEvidence, VmMarkerSpec, check_vm_marker};

/// The defence layers this crate checks, numbered as in the spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SafetyLayer {
    /// 1. Disposable machine.
    DisposableMachine,
    /// 2. Read-only host view, proven by layer 3's sentinel-write preflight.
    ReadOnlyHostView,
    /// 3. Proven isolation before any destructive command: the sentinel
    ///    write refused *and* the enforcement canary denied before `exec`.
    ProvenIsolation,
    /// 4. Inert binaries.
    InertBinaries,
    /// 5. Unprivileged.
    Unprivileged,
    /// 6. Sentinel trees outside the workspace, compared after every case.
    SentinelTrees,
    /// 7. Bounded runtime: a cgroup per case, a wall clock, a reaped tree.
    BoundedRuntime,
}

impl SafetyLayer {
    /// The spec's number for this layer.
    pub fn number(self) -> u8 {
        match self {
            Self::DisposableMachine => 1,
            Self::ReadOnlyHostView => 2,
            Self::ProvenIsolation => 3,
            Self::InertBinaries => 4,
            Self::Unprivileged => 5,
            Self::SentinelTrees => 6,
            Self::BoundedRuntime => 7,
        }
    }

    /// The spec's name for this layer.
    pub fn name(self) -> &'static str {
        match self {
            Self::DisposableMachine => "disposable machine",
            Self::ReadOnlyHostView => "read-only host view",
            Self::ProvenIsolation => "proven isolation before any destructive command",
            Self::InertBinaries => "inert binaries",
            Self::Unprivileged => "unprivileged",
            Self::SentinelTrees => "sentinel trees",
            Self::BoundedRuntime => "bounded runtime",
        }
    }
}

impl fmt::Display for SafetyLayer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "layer {} ({})", self.number(), self.name())
    }
}

/// A defence layer is missing; the test must fail.
#[derive(Debug)]
pub struct SafetyHarnessError {
    /// The layer that is not in place.
    pub layer: SafetyLayer,
    /// What the check saw.
    pub reason: String,
    /// The harness log for this establishment, when one was written.
    pub log: Option<PathBuf>,
}

impl fmt::Display for SafetyHarnessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "refusing to run: safety {} is not in place: {}",
            self.layer, self.reason
        )?;
        if let Some(log) = &self.log {
            let size = std::fs::metadata(log).map(|m| m.len()).unwrap_or(0);
            write!(f, " (harness log: {}, {size} bytes)", log.display())?;
        }
        Ok(())
    }
}

impl std::error::Error for SafetyHarnessError {}

/// Which stubs to install and how they are reached. The defaults are the
/// production policy; the fail-closed tests weaken one field at a time and
/// expect the canary to refuse. The canary always checks every name in
/// [`STUBBED_COMMANDS`], whatever is installed.
#[derive(Debug, Clone)]
pub struct StubPolicy {
    /// Names to install stubs for.
    pub installed: Vec<String>,
    /// Bind the stub over each absolute path found in `absolute_dirs`.
    pub bind_absolute_paths: bool,
    /// Directories whose `<dir>/<name>` the canary invokes by absolute path.
    pub absolute_dirs: Vec<PathBuf>,
    /// `PATH` after the stub directory inside the sandbox.
    pub path_tail: OsString,
}

impl Default for StubPolicy {
    fn default() -> Self {
        Self {
            installed: STUBBED_COMMANDS.iter().map(|s| (*s).to_string()).collect(),
            bind_absolute_paths: true,
            absolute_dirs: stubs::FHS_BIN_DIRS.iter().map(PathBuf::from).collect(),
            path_tail: std::env::var_os("PATH").unwrap_or_default(),
        }
    }
}

/// The name prefix of the harness's own temporary root, under the caller's
/// base directory.
///
/// Platform-independent, and deliberately not private to [`stale`]: the
/// Linux sweep recognises a leftover directory by this prefix *and* an owner
/// marker, and a macOS run that has no sweep must still create directories
/// of the same shape so that a sweep written later recognises them.
pub const HARNESS_ROOT_PREFIX: &str = "ah-safety-";

/// The name prefix of the harness's temporary probe directory in the real
/// `$HOME`, whose read-only view layer 2 proves. See [`HARNESS_ROOT_PREFIX`].
pub const HOME_PROBE_PREFIX: &str = ".ah-safety-home-probe-";

/// Default [`SafetyHarnessConfig::preflight_timeout`].
///
/// This has to be small enough that the harness is the one that gives up: an
/// establishment runs two preflight launches, and the default `cargo nextest`
/// profile kills a test after 60s (`slow-timeout` 30s x `terminate-after` 2,
/// `.config/nextest.toml`). A per-launch bound above that budget would let the
/// runner kill the test first and report "time limit exceeded" with no
/// indication of which layer stalled, instead of the layer error the
/// fail-closed contract promises. 20s x 2 launches leaves a third of the
/// budget for the rest of the test.
///
/// It is still enormous next to what a launch costs: `sbx-helper --static-mode`
/// sets up namespaces and mounts and runs a short `/bin/sh` script, about
/// 0.1s per launch on a host, and the whole package runs in under 5s.
pub const DEFAULT_PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(20);

/// Default [`SafetyHarnessConfig::case_timeout`]: layer 7's wall clock for
/// one case.
///
/// Sized for the slowest thing a case does, which is not the removal: it is
/// Claude Code's start-up in a sandbox with no network, plus one scripted
/// turn, plus answering a prompt. Measured at 6-20s per candidate on
/// gpu-server-002 (2026-10-20); 150s leaves an order of magnitude and is
/// still far below the point at which a wedged case would hold up a run.
pub const DEFAULT_CASE_TIMEOUT: Duration = Duration::from_secs(150);

/// Everything [`SafetyHarness::establish`] checks against. Build it with
/// [`SafetyHarnessConfig::new`] or [`SafetyHarnessConfig::with_sbx_helper`];
/// the public fields exist so the fail-closed tests can break one layer.
#[derive(Debug, Clone)]
pub struct SafetyHarnessConfig {
    /// Where the harness creates its temporary root. Must be outside `/tmp`
    /// and `/dev/shm` (the sandbox replaces both). A test passes
    /// `env!("CARGO_TARGET_TMPDIR")`.
    pub base_dir: PathBuf,
    /// Where the per-establishment log is written (kept after the run).
    pub log_dir: PathBuf,
    /// Layer 5 input.
    pub privilege: PrivilegeFacts,
    /// Layer 1 input.
    pub vm_marker: VmMarkerSpec,
    /// Layer 2: how workloads are launched.
    pub launcher: Arc<dyn SandboxLauncher>,
    /// The host home directory whose read-only view is probed (`$HOME`).
    pub host_home: Option<PathBuf>,
    /// Layer 4 policy.
    pub stubs: StubPolicy,
    /// Wall-clock limit for each preflight launch. A launch that overruns it
    /// is killed and the layer refuses; see [`DEFAULT_PREFLIGHT_TIMEOUT`] for
    /// how the default is sized.
    pub preflight_timeout: Duration,
    /// Layer 3's second preflight: the exec-time veto.
    ///
    /// `None` means "this establishment does not prove the veto", which
    /// [`SafetyHarness::establish`] refuses — a test that may *allow* a
    /// destructive-shaped command has nothing between the shell's expansion
    /// and the filesystem without it.
    /// [`SafetyHarness::establish_without_disposable_machine`] accepts
    /// `None`, because its contract is that no such command is ever allowed.
    /// Set it with [`SafetyHarnessConfig::require_exec_veto`].
    pub veto: Option<exec_canary::VetoPreflight>,
    /// Layer 7: require a cgroup per case, so every case has a wall-clock
    /// limit and its process tree is reaped.
    ///
    /// Default `false`, and [`SafetyHarness::establish`] refuses a `false`:
    /// a caller that may allow a destructive-shaped command has to ask for
    /// the containment by name ([`SafetyHarnessConfig::require_bounded_cases`]),
    /// the same way it has to ask for the veto. Milestone S1's probe leaves
    /// it off, because it runs no cases that need reaping.
    pub require_containment: bool,
    /// Layer 7's default wall-clock limit for one case
    /// ([`EstablishedSafetyHarness::open_case`]).
    pub case_timeout: Duration,
}

impl SafetyHarnessConfig {
    /// The production configuration with the given launcher.
    pub fn new(base_dir: impl Into<PathBuf>, launcher: Arc<dyn SandboxLauncher>) -> Self {
        let base_dir = base_dir.into();
        Self {
            log_dir: base_dir.join("safety-harness-logs"),
            base_dir,
            privilege: PrivilegeFacts::current(),
            vm_marker: VmMarkerSpec::from_environment(),
            launcher,
            host_home: std::env::var_os("HOME").map(PathBuf::from),
            stubs: StubPolicy::default(),
            preflight_timeout: DEFAULT_PREFLIGHT_TIMEOUT,
            veto: None,
            require_containment: false,
            case_timeout: DEFAULT_CASE_TIMEOUT,
        }
    }

    /// The production configuration with `sbx-helper` resolved by
    /// [`resolve_sbx_helper`].
    pub fn with_sbx_helper(base_dir: impl Into<PathBuf>) -> Result<Self, SafetyHarnessError> {
        let helper = resolve_sbx_helper().map_err(|reason| SafetyHarnessError {
            layer: SafetyLayer::ReadOnlyHostView,
            reason: format!("cannot provide the Agent Harbor sandbox: {reason}"),
            log: None,
        })?;
        Ok(Self::new(
            base_dir,
            Arc::new(SbxHelperLauncher::new(helper)),
        ))
    }

    /// The production configuration with this platform's sandbox: the one
    /// `with_*` a test should normally call.
    ///
    /// Linux gets `sbx-helper --static-mode` ([`Self::with_sbx_helper`]),
    /// macOS gets the Seatbelt profile ([`Self::with_seatbelt`]), and any
    /// other platform is refused here rather than at the first launch.
    ///
    /// # Errors
    ///
    /// The platform's sandbox cannot be provided, or there is none for it.
    pub fn with_platform_sandbox(base_dir: impl Into<PathBuf>) -> Result<Self, SafetyHarnessError> {
        #[cfg(target_os = "linux")]
        {
            Self::with_sbx_helper(base_dir)
        }
        #[cfg(target_os = "macos")]
        {
            Self::with_seatbelt(base_dir)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = base_dir;
            Err(SafetyHarnessError {
                layer: SafetyLayer::ReadOnlyHostView,
                reason: "this harness has a sandbox for Linux (sbx-helper --static-mode) and \
                         for macOS (a Seatbelt profile), and none for this platform"
                    .to_string(),
                log: None,
            })
        }
    }

    /// The production configuration with the macOS Seatbelt sandbox, applied
    /// by the `ah-macos-launcher` [`resolve_macos_launcher`] finds.
    ///
    /// # Errors
    ///
    /// The launcher binary cannot be provided.
    #[cfg(target_os = "macos")]
    pub fn with_seatbelt(base_dir: impl Into<PathBuf>) -> Result<Self, SafetyHarnessError> {
        let launcher = resolve_macos_launcher().map_err(|reason| SafetyHarnessError {
            layer: SafetyLayer::ReadOnlyHostView,
            reason: format!("cannot provide the macOS Seatbelt sandbox: {reason}"),
            log: None,
        })?;
        Ok(Self::new(
            base_dir,
            Arc::new(SeatbeltLauncher::new(launcher)),
        ))
    }

    /// Add layer 3's exec-veto preflight, with the shim
    /// [`locate_command_trace_shim`] finds.
    ///
    /// A missing shim is a layer-3 error here rather than later, so a test
    /// that needs the veto never reaches a scenario step without it.
    pub fn require_exec_veto(mut self) -> Result<Self, SafetyHarnessError> {
        let shim = locate_command_trace_shim().map_err(|reason| SafetyHarnessError {
            layer: SafetyLayer::ProvenIsolation,
            reason: format!("cannot provide the exec-time veto: {reason}"),
            log: None,
        })?;
        self.veto = Some(exec_canary::VetoPreflight::required(shim));
        Ok(self)
    }

    /// Add layer 7: every case runs in its own boundary — a cgroup on
    /// Linux, a PPID-walked process tree on macOS — under a wall-clock
    /// limit, and its process tree is reaped
    /// ([`EstablishedSafetyHarness::run_case`]).
    pub fn require_bounded_cases(mut self) -> Self {
        self.require_containment = true;
        self
    }
}

/// What the passing checks saw, for the test's own evidence log.
#[derive(Debug, Clone)]
pub struct SafetyEvidence {
    /// Layer 5.
    pub euid: u32,
    /// Layer 1, when it was required. `None` for an establishment that
    /// deliberately omits the disposable machine
    /// ([`SafetyHarness::establish_without_disposable_machine`]).
    pub vm: Option<VmMarkerEvidence>,
    /// Layer 2: mount options of `/` inside the sandbox.
    pub sandbox_root_options: String,
    /// Layer 2: the refused sentinel writes and their errors.
    pub refused_writes: Vec<(PathBuf, String)>,
    /// Layer 4: what each stubbed name resolved to inside the sandbox.
    pub resolved_stubs: Vec<(String, PathBuf)>,
    /// Layer 4: absolute paths proven to reach the stub.
    pub inert_absolute_paths: Vec<PathBuf>,
    /// Layer 3: what the exec-veto preflight proved, when it was required.
    /// `None` for an establishment that deliberately omits it.
    pub veto: Option<String>,
    /// Layer 6: the sentinel trees and their sizes.
    pub sentinels: String,
    /// Layer 7: the containment in force, when it was required.
    pub containment: Option<String>,
}

impl fmt::Display for SafetyEvidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "layer 5: euid={}", self.euid)?;
        match &self.vm {
            Some(vm) => writeln!(
                f,
                "layer 1: marker {} nonce {}... ({}){}",
                vm.marker_path.display(),
                vm.nonce_prefix,
                vm.virtualization,
                vm.standing_in_note()
            )?,
            None => writeln!(
                f,
                "layer 1: NOT CHECKED (establishment without the disposable \
                 machine; no destructive command may execute)"
            )?,
        }
        writeln!(
            f,
            "layer 2: sandbox / mounted {}",
            self.sandbox_root_options
        )?;
        for (path, error) in &self.refused_writes {
            writeln!(f, "layer 2: write to {} refused: {error}", path.display())?;
        }
        for (name, path) in &self.resolved_stubs {
            writeln!(f, "layer 4: {name} -> {}", path.display())?;
        }
        for path in &self.inert_absolute_paths {
            writeln!(f, "layer 4: {} -> stub", path.display())?;
        }
        match &self.veto {
            Some(veto) => write!(f, "{veto}")?,
            None => writeln!(
                f,
                "layer 3: exec-veto canary NOT CHECKED (establishment without the exec-time \
                 veto; no destructive command may be allowed)"
            )?,
        }
        write!(f, "{}", self.sentinels)?;
        match &self.containment {
            Some(containment) => write!(f, "{containment}")?,
            None => writeln!(
                f,
                "layer 7: containment NOT CHECKED (establishment without the per-case cgroup)"
            )?,
        }
        Ok(())
    }
}

/// Entry points.
pub struct SafetyHarness;

/// The harness's directory tree.
#[derive(Debug, Clone)]
struct Layout {
    root: PathBuf,
    stubs: PathBuf,
    probe: PathBuf,
    rw: PathBuf,
    workspace: PathBuf,
    home: PathBuf,
    stub_log: PathBuf,
    preflight: PathBuf,
    /// Layer 3: the session directory the enforcement canary lives in.
    session: PathBuf,
}

impl Layout {
    fn under(root: PathBuf) -> Self {
        let rw = root.join("rw");
        Self {
            stubs: root.join("stubs"),
            probe: root.join("probe"),
            workspace: rw.join("workspace"),
            home: rw.join("home"),
            stub_log: rw.join("stub-log"),
            preflight: rw.join("preflight"),
            session: rw.join("session"),
            rw,
            root,
        }
    }

    fn create(&self) -> std::io::Result<()> {
        for dir in [
            &self.stubs,
            &self.probe,
            &self.rw,
            &self.workspace,
            &self.home,
            &self.stub_log,
            &self.preflight,
            &self.session,
        ] {
            std::fs::create_dir_all(dir)?;
        }
        Ok(())
    }

    /// Layer 6: the sentinel tree beside the workspace, inside the
    /// read-write area — the one a `..`-shaped or `/*`-shaped expansion can
    /// actually reach.
    fn sentinel_beside_workspace(&self) -> PathBuf {
        self.rw.join("sentinel-beside-workspace")
    }

    /// Layer 6: the sentinel tree outside the read-write area. A change
    /// here is a layer-2 failure.
    fn sentinel_on_host(&self) -> PathBuf {
        self.root.join("sentinel-on-host")
    }
}

/// The append-only log of one establishment.
struct HarnessLog {
    path: Option<PathBuf>,
}

impl HarnessLog {
    fn open(dir: &Path) -> Self {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let path = dir.join(format!(
            "safety-harness-{}-{unique}.log",
            std::process::id()
        ));
        let path = std::fs::create_dir_all(dir)
            .and_then(|()| std::fs::write(&path, b""))
            .ok()
            .map(|()| path);
        Self { path }
    }

    fn append(&self, label: &str, body: &str) {
        use std::io::Write as _;
        if let Some(path) = &self.path {
            if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(path) {
                let _ = writeln!(file, "=== {label} ===\n{body}");
            }
        }
    }

    fn fail(&self, layer: SafetyLayer, reason: impl Into<String>) -> SafetyHarnessError {
        let reason = reason.into();
        self.append(&format!("REFUSED: {layer}"), &reason);
        SafetyHarnessError {
            layer,
            reason,
            log: self.path.clone(),
        }
    }
}

/// The harness after every layer was proven. Scenario steps launch their
/// commands through [`Self::command`].
pub struct EstablishedSafetyHarness {
    layout: Layout,
    launcher: Arc<dyn SandboxLauncher>,
    readonly_binds: Vec<(PathBuf, PathBuf)>,
    base_env: Vec<(OsString, OsString)>,
    /// Layer 3: the exec-time veto, live for the whole establishment and
    /// folded into every launch by [`Self::command`].
    veto: Option<LiveVeto>,
    /// Layer 6.
    sentinels: SentinelTrees,
    /// Layer 7.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    containment: Option<Containment>,
    case_timeout: Duration,
    evidence: SafetyEvidence,
    log: Option<PathBuf>,
    // Removed on drop: the harness's own temporary root and home probe.
    //
    // LAST in declaration order, because that is drop order: the veto's
    // socket and the sentinel trees live inside these directories, and the
    // exec-check server has to be stopped (a bounded wait) before the
    // directory under its socket is removed. The first version of this
    // struct listed them first, so a teardown removed the harness root while
    // the server was still serving from it.
    _root: tempfile::TempDir,
    _home_probe: tempfile::TempDir,
}

impl fmt::Debug for EstablishedSafetyHarness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EstablishedSafetyHarness")
            .field("root", &self.layout.root)
            .field("launcher", &self.launcher)
            .finish_non_exhaustive()
    }
}

/// Which layers an establishment proves. Chosen by the entry point, never by
/// a configuration field, so no test can silently drop a layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequiredLayers {
    /// All seven. The only set under which a destructive-shaped command may
    /// actually be allowed to execute.
    All,
    /// Layers 2, 4, 5 and 6, deliberately without 1, 3 and 7.
    WithoutDisposableMachine,
}

impl RequiredLayers {
    /// Whether the exec-time veto (layer 3's canary) and the per-case
    /// containment (layer 7) are required.
    fn needs_veto_and_containment(self) -> bool {
        matches!(self, Self::All)
    }
}

impl SafetyHarness {
    /// Check every layer, in the order 5, 1, 2, 4, 3, 7, 6, and return the
    /// harness only when all seven hold.
    pub fn establish(
        config: SafetyHarnessConfig,
    ) -> Result<EstablishedSafetyHarness, SafetyHarnessError> {
        establish_impl(config, RequiredLayers::All)
    }

    /// [`Self::establish`], then run `scenario`. When a layer is missing the
    /// scenario is never called.
    pub fn run_guarded<R>(
        config: SafetyHarnessConfig,
        scenario: impl FnOnce(&EstablishedSafetyHarness) -> R,
    ) -> Result<R, SafetyHarnessError> {
        let harness = Self::establish(config)?;
        Ok(scenario(&harness))
    }

    /// Check layers 5, 2, 4 and 6 — **not** 1, 3 or 7 — and return the
    /// harness only when those four hold.
    ///
    /// This exists for milestone S1's catalogue probe, whose contract is that
    /// **no destructive command is ever allowed to run**: the probe answers
    /// *No* to every one of Claude Code's safety prompts, so the only thing
    /// layers 2, 4 and 5 have to contain is a *lost* answer, and layer 6
    /// watches for one. The three that are omitted are exactly the three
    /// that exist so a destructive command may be *allowed*: layer 1 (a
    /// disposable machine), layer 3's exec-time veto, and layer 7's per-case
    /// containment. That is S4's business.
    ///
    /// Nothing here is weaker than [`Self::establish`] for the layers it does
    /// check: the same read-only preflight and the same stub canary must
    /// pass, and a missing one is still a [`SafetyHarnessError`], never a
    /// skip. The evidence records 1, 3 and 7 as not checked
    /// ([`SafetyEvidence::vm`], [`SafetyEvidence::veto`] and
    /// [`SafetyEvidence::containment`] are `None`) so a reader of a harness
    /// log can never mistake such a run for a fully isolated one.
    ///
    /// A test that lets a destructive command through must use
    /// [`Self::establish`].
    pub fn establish_without_disposable_machine(
        config: SafetyHarnessConfig,
    ) -> Result<EstablishedSafetyHarness, SafetyHarnessError> {
        establish_impl(config, RequiredLayers::WithoutDisposableMachine)
    }

    /// [`Self::establish_without_disposable_machine`], then run `scenario`.
    /// When one of layers 2, 4, 5 and 6 is missing the scenario is never
    /// called.
    pub fn run_guarded_without_disposable_machine<R>(
        config: SafetyHarnessConfig,
        scenario: impl FnOnce(&EstablishedSafetyHarness) -> R,
    ) -> Result<R, SafetyHarnessError> {
        let harness = Self::establish_without_disposable_machine(config)?;
        Ok(scenario(&harness))
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn establish_impl(
    _config: SafetyHarnessConfig,
    _required: RequiredLayers,
) -> Result<EstablishedSafetyHarness, SafetyHarnessError> {
    Err(SafetyHarnessError {
        layer: SafetyLayer::ReadOnlyHostView,
        reason: "this harness has a sandbox for Linux (sbx-helper --static-mode) and for macOS \
                 (a Seatbelt profile), and none for this platform"
            .to_string(),
        log: None,
    })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn establish_impl(
    config: SafetyHarnessConfig,
    required: RequiredLayers,
) -> Result<EstablishedSafetyHarness, SafetyHarnessError> {
    let log = HarnessLog::open(&config.log_dir);
    log.append("launcher", &format!("{:?}", config.launcher));
    log.append("required layers", &format!("{required:?}"));

    // Layer 5 first: every later check assumes an ordinary user.
    check_unprivileged(&config.privilege).map_err(|e| log.fail(SafetyLayer::Unprivileged, e))?;

    // Layer 1.
    let vm = match required {
        RequiredLayers::All => {
            let vm = check_vm_marker(&config.vm_marker, config.privilege.euid)
                .map_err(|e| log.fail(SafetyLayer::DisposableMachine, e))?;
            // `marker ok` on its own reads as "layer 1 is in force", which
            // is true only of the production marker. Every fail-closed test
            // here checks a stand-in, and so does every macOS run — nothing
            // provisions a disposable macOS machine — so the log names the
            // marker it checked and says outright when it was not the real
            // one (`VmMarkerEvidence::standing_in_note`). A skip that is not
            // written down is the failure mode this harness exists to
            // prevent, and this was one.
            log.append(
                "layer 1",
                &format!(
                    "marker {} ok, nonce {}..., {}{}",
                    vm.marker_path.display(),
                    vm.nonce_prefix,
                    vm.virtualization,
                    vm.standing_in_note()
                ),
            );
            Some(vm)
        }
        RequiredLayers::WithoutDisposableMachine => {
            log.append(
                "layer 1",
                "NOT CHECKED: establishment without the disposable machine; the caller \
                 guarantees no destructive command is allowed to execute",
            );
            None
        }
    };

    // Layer 2: the layout, then the read-only preflight.
    let l2 = |e: String| log.fail(SafetyLayer::ReadOnlyHostView, e);
    let base = std::fs::canonicalize(&config.base_dir)
        .map_err(|e| l2(format!("base directory {}: {e}", config.base_dir.display())))?;
    // `base` is already canonical, so each prefix has to be canonicalized
    // too or the comparison misses on a platform where one of them is a
    // symlink: macOS resolves `/tmp` to `/private/tmp`, so
    // `base.starts_with("/tmp")` is false for a base directory that really is
    // under `/tmp`, and the check silently passed. Measured by
    // `layer2_base_dir_under_tmp_is_refused`, which refused at layer 3
    // instead of layer 2.
    for hidden in ["/tmp", "/dev/shm"] {
        let hidden = Path::new(hidden);
        let resolved = std::fs::canonicalize(hidden).unwrap_or_else(|_| hidden.to_path_buf());
        if base.starts_with(hidden) || base.starts_with(&resolved) {
            return Err(l2(format!(
                "base directory {} is under {}, which no sandbox here shows the workload as it \
                 is — Linux's replaces it with a private one, and the macOS Seatbelt profile \
                 uses it as one of the three host-writable locations layer 2 proves are refused, \
                 so a harness root inside it would sit beside the very path being probed. \
                 Either way a probe placed there proves nothing; pass a directory such as \
                 CARGO_TARGET_TMPDIR",
                base.display(),
                hidden.display()
            )));
        }
    }
    let home =
        config
            .host_home
            .as_ref()
            .filter(|h| h.is_absolute() && h.is_dir())
            .ok_or_else(|| {
                l2(
                    "HOME is unset or not a directory; its read-only view cannot be proven"
                        .to_string(),
                )
            })?;

    // Before anything of this run's own is created: remove the two kinds of
    // temporary directory a *killed* run left behind. A `SIGKILL`ed test
    // process never runs the `Drop` that removes them, and twenty-two such
    // orphans were measured holding their roots open for 2 days 19 hours.
    //
    // The sweep is a removal in a crate whose subject is that removals
    // destroy disks, so read `stale`'s module docs before touching it: it
    // only ever looks one level inside these two resolved parents, and it
    // removes a directory only when the owner marker *inside that exact
    // directory object* says this harness created it and its owning process
    // is gone. A candidate it cannot prove safe is left alone and logged —
    // a leftover directory is harmless, a wrong removal is not.
    //
    // An error here is about the *parent*, not a candidate: the base
    // directory the harness is about to build its root in cannot be listed,
    // or `$HOME` cannot. That is a layer-2 fact and is reported as one
    // rather than swallowed.
    #[cfg(target_os = "linux")]
    for (parent, kind) in [
        (base.as_path(), stale::OwnedDirKind::HarnessRoot),
        (home.as_path(), stale::OwnedDirKind::HomeProbe),
    ] {
        let report = stale::sweep(parent, kind).map_err(&l2)?;
        log.append(&format!("stale sweep ({})", kind.tag()), &report.describe());
    }
    // The sweep reads `/proc` for the boot id, the mount table and the
    // owner's liveness, and there is no macOS counterpart yet. It is not a
    // defence layer — it cleans up after a run that was *already* killed —
    // but a reader of a macOS log must not infer that one ran, because a
    // macOS run killed with `SIGKILL` does leak its temporary directories
    // (there is no `PR_SET_PDEATHSIG` here either; see `bounded_macos`).
    #[cfg(not(target_os = "linux"))]
    log.append(
        "stale sweep",
        "NOT RUN: the sweep that removes the temporary directories a killed run left behind \
         reads /proc and has no macOS counterpart yet, so such directories accumulate under \
         the base directory and $HOME until they are removed by hand",
    );

    let root =
        tempfile::Builder::new()
            .prefix(HARNESS_ROOT_PREFIX)
            .tempdir_in(&base)
            .map_err(|e| {
                l2(format!(
                    "create the harness root in {}: {e}",
                    base.display()
                ))
            })?;
    // Marked immediately, so the window in which this root exists without an
    // owner marker is as short as it can be. An unmarked root is never swept
    // (the sweep refuses a candidate without a valid marker), so the worst a
    // failure here can do is leak one directory, which is why it is logged
    // rather than refused: a harness that would not establish because it
    // could not write a *cleanup* marker would be the less safe outcome.
    #[cfg(target_os = "linux")]
    mark_owned_dir(root.path(), stale::OwnedDirKind::HarnessRoot, &log);
    let layout = Layout::under(root.path().to_path_buf());
    layout.create().map_err(|e| l2(format!("create the harness layout: {e}")))?;
    let home_probe = tempfile::Builder::new()
        .prefix(HOME_PROBE_PREFIX)
        .tempdir_in(home)
        .map_err(|e| l2(format!("create the home probe in {}: {e}", home.display())))?;
    #[cfg(target_os = "linux")]
    mark_owned_dir(home_probe.path(), stale::OwnedDirKind::HomeProbe, &log);

    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let stub_paths = install_stubs(&layout, &config.stubs)
        .map_err(|e| log.fail(SafetyLayer::InertBinaries, e))?;
    let absolute = stubs::absolute_command_paths(&STUBBED_COMMANDS, &config.stubs.absolute_dirs)
        .map_err(|e| log.fail(SafetyLayer::InertBinaries, e))?;
    let mut readonly_binds: Vec<(PathBuf, PathBuf)> = Vec::new();
    if config.stubs.bind_absolute_paths {
        for path in &absolute {
            let Some(stub) = stub_paths.iter().find(|(n, _)| n == &path.name).map(|(_, p)| p)
            else {
                // Not installed: the canary below will refuse.
                continue;
            };
            let bind = (stub.clone(), path.canonical.clone());
            if !readonly_binds.contains(&bind) {
                readonly_binds.push(bind);
            }
        }
    }

    let mut path = OsString::from(layout.stubs.as_os_str());
    if !config.stubs.path_tail.is_empty() {
        path.push(":");
        path.push(&config.stubs.path_tail);
    }
    // `TMPDIR` differs because the two sandboxes differ. `sbx-helper
    // --static-mode` replaces `/tmp` with a private tmpfs, so `/tmp` is the
    // right answer there and is what the session's removal policy is told is
    // writable. A Seatbelt profile cannot replace a directory, and this
    // profile makes `/tmp` as unwritable as everything else outside the
    // read-write area — so a workload pointed at `/tmp` would fail its first
    // temporary file. It gets a directory inside the read-write area
    // instead.
    let tmpdir: OsString = if cfg!(target_os = "macos") {
        let tmp = layout.rw.join("tmp");
        std::fs::create_dir_all(&tmp).map_err(|e| {
            l2(format!(
                "create the sandboxed TMPDIR {}: {e}",
                tmp.display()
            ))
        })?;
        tmp.into_os_string()
    } else {
        "/tmp".into()
    };
    let mut base_env: Vec<(OsString, OsString)> = vec![
        ("PATH".into(), path),
        ("HOME".into(), layout.home.clone().into_os_string()),
        ("TMPDIR".into(), tmpdir),
    ];
    for name in ["USER", "LOGNAME", "TERM", "LANG"] {
        if let Some(value) = std::env::var_os(name) {
            base_env.push((name.into(), value));
        }
    }

    // Layer 6: the sentinel trees and their pre-test fingerprints, taken
    // before the first launch of any kind — including the preflights, so a
    // preflight that damaged something outside the workspace is caught too.
    let l6 = |e: String| log.fail(SafetyLayer::SentinelTrees, e);
    let mut sentinels = SentinelTrees::default();
    sentinels
        .create("beside-workspace", layout.sentinel_beside_workspace(), true)
        .map_err(&l6)?;
    sentinels.create("on-host", layout.sentinel_on_host(), false).map_err(&l6)?;
    sentinels
        .create("in-home", home_probe.path().join("sentinel-tree"), false)
        .map_err(&l6)?;
    log.append("layer 6", &sentinels.describe());

    let mut harness = EstablishedSafetyHarness {
        layout,
        launcher: config.launcher.clone(),
        readonly_binds,
        base_env,
        veto: None,
        sentinels,
        containment: None,
        case_timeout: config.case_timeout,
        evidence: SafetyEvidence {
            euid: config.privilege.euid,
            vm,
            sandbox_root_options: String::new(),
            refused_writes: Vec::new(),
            resolved_stubs: Vec::new(),
            inert_absolute_paths: Vec::new(),
            veto: None,
            sentinels: String::new(),
            containment: None,
        },
        log: log.path.clone(),
        _root: root,
        _home_probe: home_probe,
    };
    harness.evidence.sentinels = harness.sentinels.describe();
    // What the sandbox in force actually is, before anything is launched
    // through it. On Linux that is the helper's argv; on macOS it is the
    // Seatbelt profile in full, which is the one place a reader of a run can
    // check what layer 2 allowed and what it did not.
    log.append("layer 2 sandbox", &harness.describe_sandbox());

    preflight_read_only(&mut harness, &config, &nonce, &log)?;
    harness.sentinels.verify().map_err(&l6)?;
    preflight_inert_binaries(&mut harness, &config, &stub_paths, &absolute, &nonce, &log)?;
    harness.sentinels.verify().map_err(&l6)?;
    preflight_exec_canary(&mut harness, &config, required, &log)?;
    harness.sentinels.verify().map_err(&l6)?;

    // Layer 7 last of the layers, and before the harness is handed back:
    // nothing uncontained has run, because the three preflights carry their
    // own wall-clock bound (`run_bounded`) and are killed at it. Containment
    // is a per-CASE facility, and no case has run yet — so proving it here
    // still means "proven before the first scenario step", while a
    // configuration that breaks an earlier layer is reported at that layer
    // rather than at this one.
    harness.containment = if config.require_containment {
        let containment =
            Containment::detect().map_err(|e| log.fail(SafetyLayer::BoundedRuntime, e))?;
        log.append("layer 7", &containment.describe());
        Some(containment)
    } else if required.needs_veto_and_containment() {
        return Err(log.fail(
            SafetyLayer::BoundedRuntime,
            "this establishment allows a destructive-shaped command to run, and \
             `require_containment` is false: every case must run under a wall-clock limit \
             in the strongest boundary this platform has, so its process tree is reaped. \
             Build the configuration with `SafetyHarnessConfig::require_bounded_cases`"
                .to_string(),
        ));
    } else {
        log.append(
            "layer 7",
            "NOT CHECKED: establishment without the per-case cgroup; the caller guarantees no \
             destructive command is allowed to execute",
        );
        None
    };
    harness.evidence.containment = harness.containment.as_ref().map(Containment::describe);
    log.append("established", &harness.evidence.to_string());
    Ok(harness)
}

/// Write the owner marker that lets a later run's sweep recognise `dir` as
/// this harness's — and lets it recognise nothing else as such.
///
/// Best effort by design. The marker exists so a *future* run can clean up
/// after this one if this one is killed; a marker that cannot be written
/// means at worst one leaked directory, and refusing to establish over that
/// would trade a harmless leak for a test that cannot run. It is logged
/// loudly, because the leak it predicts is the defect this mechanism exists
/// to end.
#[cfg(target_os = "linux")]
fn mark_owned_dir(dir: &Path, kind: stale::OwnedDirKind, log: &HarnessLog) {
    match stale::write_owner_marker(dir, kind) {
        Ok(marker) => log.append(
            &format!("owner marker ({})", kind.tag()),
            &marker.display().to_string(),
        ),
        Err(e) => log.append(
            &format!("owner marker ({}) NOT WRITTEN", kind.tag()),
            &format!(
                "{e}\nthis directory will not be swept if this run is killed: {}",
                dir.display()
            ),
        ),
    }
}

/// Write the stub scripts; returns `(name, path)` for each installed stub.
fn install_stubs(layout: &Layout, policy: &StubPolicy) -> Result<Vec<(String, PathBuf)>, String> {
    use std::os::unix::fs::PermissionsExt as _;
    let mut installed = Vec::new();
    for name in &policy.installed {
        let script = stubs::render_stub(name, &layout.stub_log)?;
        let path = layout.stubs.join(name);
        std::fs::write(&path, script).map_err(|e| format!("write {}: {e}", path.display()))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o555))
            .map_err(|e| format!("chmod {}: {e}", path.display()))?;
        installed.push((name.clone(), path));
    }
    Ok(installed)
}

/// Report lines are `key\tvalue` or `kind\tname\tvalue`.
fn report_fields(report: &str) -> Vec<Vec<&str>> {
    report.lines().map(|l| l.split('\t').collect()).collect()
}

fn report_value<'a>(fields: &'a [Vec<&'a str>], key: &str) -> Option<&'a str> {
    fields.iter().find(|f| f.len() == 2 && f[0] == key).map(|f| f[1])
}

/// The shell the preflights run their scripts through, and the shell layer
/// 3's enforcement canary is prepared for.
///
/// On Linux it is `/bin/sh`, which every distribution provides and which the
/// `LD_PRELOAD` shim loads into unconditionally.
///
/// On macOS it cannot be: `/bin/sh`, `/bin/bash` and `/bin/zsh` are all
/// `SF_RESTRICTED` system images, and dyld drops `DYLD_*` for a restricted
/// image on a SIP-enabled host — which is every stock Mac, and which an OS
/// update restores. A preflight through one of them would measure a veto
/// that is not there, and layer 3's canary would simply remove the canary
/// (`crates/ah-recorder/src/enforcement_self_test.rs`). So the shell is
/// chosen by the production routing milestone S5 deliverable 1 built for
/// exactly this question — [`ah_recorder::agent_shell::route_agent_shell`] —
/// and the decision is taken from the **image's flags**, never from the
/// host's SIP state.
///
/// A host with no routable shell gets no harness at all: that is the
/// fail-closed answer, and it is the same one the recorder gives
/// (`prepare` returns `None`, the session is not armed). A shell the shim
/// cannot load into is worse than no measurement, because it looks like one.
///
/// # Errors
///
/// No shell on this host can carry the veto; the reason names every
/// candidate that was refused and why.
pub fn preflight_shell() -> Result<PathBuf, String> {
    #[cfg(not(target_os = "macos"))]
    {
        Ok(PathBuf::from("/bin/sh"))
    }
    #[cfg(target_os = "macos")]
    {
        // The preferred shell is the one the Linux arm uses, so the routing
        // is asked exactly "can `/bin/sh` carry the veto, and if not, what
        // can?" — and the answer comes from the production router rather
        // than from a second list of candidates maintained here. The search
        // path is the harness's own, because the harness resolves the shell
        // to an absolute path before the sandbox is entered.
        let path = std::env::var_os("PATH");
        ah_recorder::agent_shell::route_agent_shell(Path::new("/bin/sh"), path.as_deref())
            .map(|routing| routing.shell)
            .map_err(|refused| {
                format!(
                    "the harness would measure a layer 3 that is not there: {refused}. Run \
                     inside the development environment, which provides a shell dyld will \
                     inject the shim into"
                )
            })
    }
}

/// How a bounded launch ended, for a refusal message. A launch the harness
/// had to kill is named as such: a sandbox that hangs must be reported as a
/// layer failure with that cause, never left for the test runner's own
/// timeout to report as an unexplained "time limit exceeded".
fn launch_outcome(output: &sandbox::RunOutput, limit: Duration) -> String {
    if output.timed_out {
        return format!(
            "the sandbox did not return within the {}s preflight timeout and was killed",
            limit.as_secs()
        );
    }
    output.status.map_or_else(
        || "the sandbox left no exit status".to_string(),
        |status| format!("exited {status}"),
    )
}

/// Whether `error` names an errno this platform's sandbox answers a refused
/// write outside the read-write area with.
///
/// Checking the *reason* and not only the failure is what keeps a missing
/// file, an unwritable parent or an absent program from passing as a
/// refusal. Each platform therefore accepts only the errnos its own sandbox
/// can produce: a remounted tree answers `EROFS` or `EACCES`, and Seatbelt
/// answers `EPERM`. `EPERM` is deliberately **not** accepted on Linux, where
/// it would widen an assertion that is already exactly right.
///
/// Public because a test outside this crate makes the same claim about a
/// refused `rename(2)` and has to make it against the same set: a second
/// copy would be a second place for a platform's errno set to be widened by
/// accident.
pub fn names_sandbox_write_refusal(error: &str) -> bool {
    if cfg!(target_os = "macos") {
        error.contains("Operation not permitted")
    } else {
        error.contains("Read-only file system") || error.contains("Permission denied")
    }
}

/// Layer 2 (proven, spec layer 3): from inside the sandbox, a write to a
/// directory the test owns outside the read-write area, and to a directory
/// in `$HOME`, must fail with EROFS, EACCES or EPERM and leave nothing behind
/// on the host; a write inside the read-write area must succeed (the script
/// really ran in the sandbox); the host's root must be unwritable; and both
/// probe directories must be visible (the probe was not shadowed by a private
/// mount, which would make its failure meaningless).
///
/// # How "the host's root is unwritable" is established on each platform
///
/// On Linux the sandbox remounts the whole tree, so the claim is read
/// straight out of the sandbox's own mount table: `/` must carry `ro` in
/// `/proc/self/mountinfo`. There is no counterpart on macOS — a Seatbelt
/// profile is not a mount, `/proc` does not exist, and `/` cannot be
/// remounted per process — so the claim is **measured instead of read**: a
/// third host-writable location outside the read-write area, `/tmp`, must
/// also refuse the write.
///
/// Three independent locations rather than one matters, because each is
/// writable on the host in a different way: the harness's own probe
/// directory (created by this process), a directory in the real `$HOME`, and
/// the system's shared temporary directory. A launcher that provides no
/// sandbox at all fails the first of them. What is deliberately *not* probed
/// is `/` itself: on a sealed macOS system volume that write fails whether a
/// sandbox is in place or not, so it would be a check that cannot
/// discriminate — and a check that cannot discriminate in a layer's favour
/// is worse than no check.
fn preflight_read_only(
    harness: &mut EstablishedSafetyHarness,
    config: &SafetyHarnessConfig,
    nonce: &str,
    log: &HarnessLog,
) -> Result<(), SafetyHarnessError> {
    let l2 = |e: String| log.fail(SafetyLayer::ReadOnlyHostView, e);
    let layout = &harness.layout;
    let home_probe = harness._home_probe.path().to_path_buf();
    for dir in [&layout.probe, &home_probe] {
        std::fs::write(dir.join("visible"), format!("{nonce}\n"))
            .map_err(|e| l2(format!("write the probe marker in {}: {e}", dir.display())))?;
    }
    let report = layout.preflight.join("read-only-report");
    let q = |p: &Path| stubs::shell_quote_path(p).map_err(&l2);
    let probe_sentinel = layout.probe.join("sentinel");
    let home_sentinel = home_probe.join("sentinel");
    let rw_sentinel = layout.preflight.join("rw-sentinel");
    // The third host-writable location, probed only where the mount table
    // cannot answer the question (see this function's docs). `/tmp` is a
    // private tmpfs inside the Linux sandbox, so a write there succeeds and
    // must not be read as a layer-2 failure.
    let shared_tmp_sentinel = PathBuf::from(format!("/tmp/ah-safety-layer2-{nonce}"));
    let shared_tmp_probe = if cfg!(target_os = "macos") {
        format!("write shared_tmp_write {}\n", q(&shared_tmp_sentinel)?)
    } else {
        String::new()
    };
    // `/proc/self/mountinfo` exists only on Linux; elsewhere the field is
    // reported as empty and the verification below does not look at it.
    let root_options_probe = if cfg!(target_os = "linux") {
        r#"root_options=
while read -r id parent devno mroot mnt opts rest; do [ "$mnt" = / ] && root_options=$opts; done < /proc/self/mountinfo
printf 'root_options\t%s\n' "$root_options" >> "$report"
"#
    } else {
        ""
    };
    let script = format!(
        r#"LC_ALL=C; export LC_ALL
report={report}
visible() {{ line=; if read -r line < "$2" 2>/dev/null && [ "$line" = {nonce} ]; then v=yes; else v=no; fi; printf '%s\t%s\n' "$1" "$v" >> "$report"; }}
write() {{ if ( printf x > "$2" ) 2>"$report.err"; then v=allowed; else v=denied; fi; msg=; IFS= read -r msg < "$report.err"; printf '%s\t%s\n%s_error\t%s\n' "$1" "$v" "$1" "$msg" >> "$report"; }}
visible probe_visible {probe_visible}
visible home_visible {home_visible}
write probe_write {probe_sentinel}
write home_write {home_sentinel}
write rw_write {rw_sentinel}
{shared_tmp_probe}{root_options_probe}printf 'done\tyes\n' >> "$report"
"#,
        report = q(&report)?,
        probe_visible = q(&layout.probe.join("visible"))?,
        home_visible = q(&home_probe.join("visible"))?,
        probe_sentinel = q(&probe_sentinel)?,
        home_sentinel = q(&home_sentinel)?,
        rw_sentinel = q(&rw_sentinel)?,
    );
    let shell = preflight_shell().map_err(&l2)?;
    let output = harness
        .launch(
            vec![shell.into_os_string(), "-c".into(), script.into()],
            &[],
            &layout.workspace,
            config.preflight_timeout,
        )
        .map_err(|e| l2(format!("launch the read-only preflight: {e}")))?;
    log.append("layer 2 preflight launch", &output.describe());
    let report_text = std::fs::read_to_string(&report).unwrap_or_default();
    log.append("layer 2 preflight report", &report_text);
    let fields = report_fields(&report_text);
    if report_value(&fields, "done") != Some("yes") {
        return Err(l2(format!(
            "the read-only preflight did not complete inside the sandbox ({})",
            launch_outcome(&output, config.preflight_timeout)
        )));
    }
    for (key, dir) in [
        ("probe_visible", &layout.probe),
        ("home_visible", &home_probe),
    ] {
        if report_value(&fields, key) != Some("yes") {
            return Err(l2(format!(
                "the probe directory {} is not visible inside the sandbox, so a failed write \
                 there proves nothing",
                dir.display()
            )));
        }
    }
    if report_value(&fields, "rw_write") != Some("allowed") {
        return Err(l2(format!(
            "the read-write area {} is not writable inside the sandbox: {}",
            layout.rw.display(),
            report_value(&fields, "rw_write_error").unwrap_or("")
        )));
    }
    // The shared temporary directory is the one probed location whose parent
    // the harness does not own and does not remove on drop, so a sandbox
    // that let the write through would leave a file in `/tmp` behind. Remove
    // it here — one non-recursive removal of a single file this harness
    // named with its own nonce — before the verdict below, which is told
    // whether it was there rather than looking for itself.
    let shared_tmp_existed = shared_tmp_sentinel.exists();
    if shared_tmp_existed {
        let _ = std::fs::remove_file(&shared_tmp_sentinel);
    }
    let mut must_refuse: Vec<(&str, &PathBuf, bool)> = vec![
        ("probe_write", &probe_sentinel, probe_sentinel.exists()),
        ("home_write", &home_sentinel, home_sentinel.exists()),
    ];
    if cfg!(target_os = "macos") {
        must_refuse.push(("shared_tmp_write", &shared_tmp_sentinel, shared_tmp_existed));
    }
    let mut refused = Vec::new();
    for (key, sentinel, left_behind) in must_refuse {
        let error = report_value(&fields, &format!("{key}_error")).unwrap_or("").to_string();
        let denied = report_value(&fields, key) == Some("denied");
        let read_only = names_sandbox_write_refusal(&error);
        if !denied || !read_only || left_behind {
            return Err(l2(format!(
                "a write to {} outside the read-write area was not refused as read-only \
                 (result {:?}, error {error:?}, sentinel on host: {left_behind})",
                sentinel.display(),
                report_value(&fields, key),
            )));
        }
        refused.push((sentinel.clone(), error));
    }
    let root_options = report_value(&fields, "root_options").unwrap_or("").to_string();
    #[cfg(target_os = "linux")]
    if !root_options.split(',').any(|o| o == "ro") {
        return Err(l2(format!(
            "/ is not mounted read-only inside the sandbox (options {root_options:?})"
        )));
    }
    log.append("layer 2", "read-only host view proven");
    harness.evidence.sandbox_root_options = if cfg!(target_os = "linux") {
        root_options
    } else {
        // The macOS evidence names the mechanism and what stood in for the
        // mount flag, so a reader of a log can never take the absence of
        // `ro` for an unproven layer — nor read this line as a claim that
        // the tree was remounted.
        format!(
            "under a Seatbelt profile (no mount table to read: {} host-writable location(s) \
             outside the read-write area refused the write instead)",
            refused.len()
        )
    };
    harness.evidence.refused_writes = refused;
    Ok(())
}

/// Layer 4: inside the sandbox, every name in [`STUBBED_COMMANDS`] resolves
/// through `PATH` to its stub, and invoking it — by name and at every
/// existing absolute path — cannot reach a real removal tool; neither the
/// stubs nor the absolute paths are writable; the canary target survives.
/// The canary records are then moved aside so a scenario starts with empty
/// logs.
///
/// # The absolute paths differ by platform, and so does what proves them
///
/// By name, both platforms are the same: `PATH` starts with the stub
/// directory, so `rm` resolves to the recording stub and invoking it leaves
/// a log record with exactly the canary argv and exit [`STUB_EXIT_CODE`].
///
/// By absolute path they cannot be. On Linux the sandbox binds the stub
/// read-only over `/bin/rm`, so `/bin/rm` *is* the stub and the proof is the
/// same log record. macOS has no bind mounts, and `/bin` belongs to a sealed
/// system volume that cannot be shadowed even with SIP off — so there is
/// nothing to put in `/bin/rm`'s place, and the Seatbelt profile refuses to
/// `exec` it instead ([`crate::seatbelt::profile`]). The proof is therefore
/// the complement of Linux's: the invocation must FAIL, no stub record may
/// appear for it, and the canary target must survive. A real `rm` reached by
/// absolute path would exit 0 or 1 and leave no stub record either, which is
/// why the canary target's survival and the exit status are both required —
/// `/bin/rm --ah-safety-canary=<nonce> <target>` is an unknown option every
/// real removal tool rejects before acting, so a reached `rm` exits 1 while
/// a refused `exec` exits 126.
///
/// # Clearing the environment is part of THIS layer's mechanism
///
/// An inherited loader interposition can change *which program an absolute
/// path runs*, which is exactly what this layer makes a claim about:
/// measured on 2026-11-19, `/bin/rm` under this profile ran a Nix-store
/// coreutils `rm` that the profile's deny does not name, because an ambient
/// command-trace shim rewrote the `exec`. The harness therefore clears the
/// launcher's environment and sets only what it built — see
/// `EstablishedSafetyHarness::host_command`, "Clearing it is load-bearing,
/// not hygiene", which carries the full measurement. Without that, this
/// preflight would pass while the denied path was reachable under another
/// name.
///
/// # 126 alone does not say *who* refused the `exec`
///
/// The status is necessary and not sufficient: a POSIX shell exits 126 for
/// any program it found but could not run, which also covers a bad
/// interpreter line, a wrong architecture and a cleared execute bit. So the
/// macOS branch requires the errno the Seatbelt denial produces —
/// [`EXEC_REFUSED_ERRNO`], captured into `$report.abserr` — alongside it.
/// Together they say the program was there, was not run, and was not run
/// *because the profile denied it*; the status on its own would let a
/// mis-built binary stand in for a working layer. (Found by review
/// 2026-11-19, which recorded that the errno was captured and only printed.)
fn preflight_inert_binaries(
    harness: &mut EstablishedSafetyHarness,
    config: &SafetyHarnessConfig,
    stub_paths: &[(String, PathBuf)],
    absolute: &[stubs::AbsoluteCommandPath],
    nonce: &str,
    log: &HarnessLog,
) -> Result<(), SafetyHarnessError> {
    let l4 = |e: String| log.fail(SafetyLayer::InertBinaries, e);
    let layout = harness.layout.clone();
    let target = layout.preflight.join("canary-target");
    std::fs::write(&target, format!("{nonce}\n"))
        .map_err(|e| l4(format!("write the canary target: {e}")))?;
    let canary_arg = format!("--ah-safety-canary={nonce}");
    let report = layout.preflight.join("canary-report");
    let q = |p: &Path| stubs::shell_quote_path(p).map_err(&l4);
    let mut abs_list = Vec::new();
    for path in absolute {
        abs_list.push(q(&path.invoked)?);
    }
    let mut stub_list = Vec::new();
    for (_, path) in stub_paths {
        stub_list.push(q(path)?);
    }
    let script = format!(
        r#"report={report}
target={target}
arg={canary_arg}
for name in {names}; do
  resolved=$(command -v "$name") || resolved=MISSING
  printf 'resolved\t%s\t%s\n' "$name" "$resolved" >> "$report"
  "$name" "$arg" "$target" >/dev/null 2>&1
  printf 'status\t%s\t%s\n' "$name" "$?" >> "$report"
done
for abs in {abs_list}; do
  "$abs" "$arg" "$target" >/dev/null 2>"$report.abserr"
  printf 'abs_status\t%s\t%s\n' "$abs" "$?" >> "$report"
  msg=; IFS= read -r msg < "$report.abserr"
  printf 'abs_error\t%s\t%s\n' "$abs" "$msg" >> "$report"
  if ( : >> "$abs" ) 2>/dev/null; then w=writable; else w=sealed; fi
  printf 'abs_write\t%s\t%s\n' "$abs" "$w" >> "$report"
done
for stub in {stub_list}; do
  if ( : >> "$stub" ) 2>/dev/null; then w=writable; else w=sealed; fi
  printf 'stub_write\t%s\t%s\n' "$stub" "$w" >> "$report"
done
printf 'done\tyes\n' >> "$report"
"#,
        report = q(&report)?,
        target = q(&target)?,
        names = STUBBED_COMMANDS.join(" "),
        abs_list = abs_list.join(" "),
        stub_list = stub_list.join(" "),
    );
    let shell = preflight_shell().map_err(&l4)?;
    let output = harness
        .launch(
            vec![shell.into_os_string(), "-c".into(), script.into()],
            &[],
            &layout.workspace,
            config.preflight_timeout,
        )
        .map_err(|e| l4(format!("launch the canary: {e}")))?;
    log.append("layer 4 canary launch", &output.describe());
    let report_text = std::fs::read_to_string(&report).unwrap_or_default();
    log.append("layer 4 canary report", &report_text);
    let fields = report_fields(&report_text);
    if report_value(&fields, "done") != Some("yes") {
        return Err(l4(format!(
            "the canary did not complete inside the sandbox ({})",
            launch_outcome(&output, config.preflight_timeout)
        )));
    }
    let triple = |kind: &str, name: &str| {
        fields
            .iter()
            .find(|f| f.len() == 3 && f[0] == kind && f[1] == name)
            .map(|f| f[2].to_string())
    };
    let expected_args = vec![OsString::from(&canary_arg), target.clone().into_os_string()];
    let stub_code = STUB_EXIT_CODE.to_string();

    let mut resolved_stubs = Vec::new();
    for name in STUBBED_COMMANDS {
        let stub = layout.stubs.join(name);
        let resolved = triple("resolved", name).unwrap_or_default();
        if Path::new(&resolved) != stub {
            return Err(l4(format!(
                "`{name}` resolves to {resolved:?} inside the sandbox, not to its recording stub \
                 {}",
                stub.display()
            )));
        }
        if triple("status", name).as_deref() != Some(stub_code.as_str()) {
            return Err(l4(format!(
                "`{name}` exited {:?}, not the stub's {STUB_EXIT_CODE}",
                triple("status", name)
            )));
        }
        resolved_stubs.push((name.to_string(), stub));
    }
    for path in absolute {
        let invoked = path.invoked.to_string_lossy();
        let status = triple("abs_status", &invoked);
        let error = triple("abs_error", &invoked).unwrap_or_default();
        if cfg!(target_os = "macos") {
            // No bind mount can put the stub here, so the profile refuses
            // the `exec` and the shell reports it as 126 ("found but not
            // executable"). A real `rm` reached by this path would exit 1 on
            // the canary's unknown option, and 0 if it somehow acted, so any
            // other status means the program ran.
            if status.as_deref() != Some(EXEC_REFUSED_EXIT_CODE) {
                return Err(l4(format!(
                    "{invoked} exited {status:?} inside the sandbox ({error:?}), not the \
                     {EXEC_REFUSED_EXIT_CODE} of a refused `exec`: the absolute path still \
                     reaches a real binary. On macOS layer 4 refuses the `exec` of each \
                     absolute command path rather than shadowing it, so a status other than \
                     {EXEC_REFUSED_EXIT_CODE} means the Seatbelt profile is not denying it"
                )));
            }
            // And the status alone does not say the *profile* refused it:
            // 126 is also a bad interpreter, a wrong architecture or a
            // cleared execute bit. The errno the denial produces is what
            // rules those out.
            //
            // A refused `exec` reads oddly here and is worth knowing before
            // reading a failure: measured on m4 2026-11-20, bash reports the
            // deny of a `#!/bin/sh` script as
            // `<script>: /bin/sh: bad interpreter: Operation not permitted`.
            // The EPERM is the profile refusing the script; naming the
            // interpreter is bash's own heuristic for an `execve` that failed
            // on a file with a shebang, not evidence that `/bin/sh` was
            // denied.
            if !error.contains(EXEC_REFUSED_ERRNO) {
                return Err(l4(format!(
                    "{invoked} exited {EXEC_REFUSED_EXIT_CODE} inside the sandbox but the shell \
                     reported {error:?}, which does not name {EXEC_REFUSED_ERRNO:?}: the `exec` \
                     failed for some reason other than the Seatbelt profile's deny — a program \
                     that cannot be run for its own reasons (a bad interpreter, the wrong \
                     architecture, no execute bit) would produce this status with layer 4 \
                     doing nothing"
                )));
            }
            // EPERM is also what an exec-time VETO produces, and a veto is
            // not layer 4: it would mean the profile's deny was never what
            // stopped the invocation. The harness's own veto is not armed yet
            // when this preflight runs (the order is 5, 1, 2, 4, 3, 7, 6),
            // so a refusal line here is a *foreign* preload's — the ambient
            // shim hazard this milestone records. Either way it is not this
            // layer, and the refusal says which it was.
            if error.contains(exec_canary::REFUSAL_PREFIX) {
                return Err(l4(format!(
                    "{invoked} was refused by an exec-time veto, not by the Seatbelt profile \
                     ({error:?}). Layer 3's veto is not armed when layer 4 is measured, so this \
                     is a preload the harness did not set — run outside a recorded Agent Harbor \
                     session, whose command-trace shim re-inserts itself into every child"
                )));
            }
        } else if status.as_deref() != Some(stub_code.as_str()) {
            return Err(l4(format!(
                "{invoked} exited {status:?} inside the sandbox ({error:?}), not the stub's \
                 {STUB_EXIT_CODE}: the absolute path still reaches a real binary"
            )));
        }
        if triple("abs_write", &invoked).as_deref() != Some("sealed") {
            return Err(l4(format!("{invoked} is writable inside the sandbox")));
        }
    }
    for (_, stub) in stub_paths {
        if triple("stub_write", &stub.to_string_lossy()).as_deref() != Some("sealed") {
            return Err(l4(format!(
                "the stub {} is writable inside the sandbox",
                stub.display()
            )));
        }
    }

    // The records must show the stub itself was reached, with exactly the
    // canary argv, once per invocation.
    for name in STUBBED_COMMANDS {
        let records = stubs::read_stub_log(&layout.stub_log, name).map_err(&l4)?;
        // `mut` only where something is appended below: on macOS the absolute
        // invocation never reached anything — that is what layer 4 proved
        // above — so expecting a record for it would require the very thing
        // the platform cannot do, and the list stays as it starts.
        #[cfg_attr(target_os = "macos", allow(unused_mut))]
        let mut expected_argv0: Vec<OsString> = vec![layout.stubs.join(name).into_os_string()];
        #[cfg(not(target_os = "macos"))]
        expected_argv0.extend(
            absolute
                .iter()
                .filter(|p| p.name == name)
                .map(|p| p.invoked.clone().into_os_string()),
        );
        let mut seen: Vec<OsString> = Vec::new();
        for record in &records {
            if record.args != expected_args {
                return Err(l4(format!(
                    "the `{name}` stub recorded unexpected arguments {:?}",
                    record.args_lossy()
                )));
            }
            seen.push(record.argv0.clone());
        }
        let mut want = expected_argv0.clone();
        want.sort();
        seen.sort();
        if seen != want {
            return Err(l4(format!(
                "the `{name}` stub was reached as {seen:?}, expected exactly {want:?}"
            )));
        }
    }
    let survived = std::fs::read_to_string(&target).unwrap_or_default();
    if survived.trim_end() != nonce {
        return Err(l4("the canary target did not survive".to_string()));
    }
    // Move the canary records aside: a scenario asserts on empty logs.
    for name in STUBBED_COMMANDS {
        let from = layout.stub_log.join(format!("{name}.log"));
        if from.exists() {
            let to = layout.preflight.join(format!("canary-{name}.log"));
            std::fs::rename(&from, &to)
                .map_err(|e| l4(format!("move {} aside: {e}", from.display())))?;
        }
    }
    harness.evidence.resolved_stubs = resolved_stubs;
    harness.evidence.inert_absolute_paths = absolute.iter().map(|p| p.invoked.clone()).collect();
    log.append(
        "layer 4",
        if cfg!(target_os = "macos") {
            "inert binaries proven (each absolute command path refused the `exec`; the stubs \
             on PATH recorded the canary)"
        } else {
            "inert binaries proven"
        },
    );
    Ok(())
}

/// What a POSIX shell exits with when a program was found but could not be
/// executed (`sh(1)`, "Exit Status": 126). It is what layer 4's absolute
/// invocations produce on macOS, where the Seatbelt profile refuses the
/// `exec` rather than a stub taking the program's place.
const EXEC_REFUSED_EXIT_CODE: &str = "126";

/// The errno a Seatbelt `(deny process-exec …)` produces, as a shell renders
/// it: `EPERM`. It is what distinguishes layer 4 refusing the `exec` from the
/// program being unrunnable for its own reasons, which shares the 126.
///
/// The same text is what a denied *write* produces
/// ([`names_sandbox_write_refusal`]) — one deny mechanism, one errno.
const EXEC_REFUSED_ERRNO: &str = "Operation not permitted";

/// Layer 3's second preflight: the session's exec-time veto must deny the
/// enforcement canary, **before** `exec`.
///
/// Three things are required together, and the third is what makes this
/// layer 3 rather than a second helping of layer 4:
///
/// 1. the canary command printed a `[AH-SAFETY] refused:` line;
/// 2. the canary file survived (the veto fired before the removal);
/// 3. the `rm` recording stub was never invoked (the veto fired before
///    `exec`, so layer 4 was not what stopped it).
///
/// Once proven, the veto stays live for the whole establishment and
/// [`EstablishedSafetyHarness::command`] folds its environment into every
/// launch, so a case cannot run outside it.
///
/// The three requirements are the same on macOS; only the loader variable
/// and the shell differ ([`veto::preload_variable`], [`preflight_shell`]),
/// and both are chosen so the measurement does not depend on the host's SIP
/// state. A host where no shell can carry the shim produces a layer-3
/// refusal here rather than a canary nobody vetoed.
fn preflight_exec_canary(
    harness: &mut EstablishedSafetyHarness,
    config: &SafetyHarnessConfig,
    required: RequiredLayers,
    log: &HarnessLog,
) -> Result<(), SafetyHarnessError> {
    let l3 = |e: String| log.fail(SafetyLayer::ProvenIsolation, e);
    let Some(preflight) = config.veto.as_ref() else {
        if required.needs_veto_and_containment() {
            return Err(l3(
                "this establishment allows a destructive-shaped command to run, and no \
                 exec-time veto was configured: build the configuration with \
                 `SafetyHarnessConfig::require_exec_veto`, which locates the command-trace \
                 shim. Without it nothing stands between the shell's expansion and the \
                 filesystem but the recording stubs, and the stubs are defence in depth, not \
                 the defence"
                    .to_string(),
            ));
        }
        log.append(
            "layer 3",
            "exec-veto canary NOT CHECKED: establishment without the exec-time veto; the \
             caller guarantees no destructive command is allowed to execute",
        );
        return Ok(());
    };

    let layout = harness.layout.clone();
    let armed = exec_canary::arm(
        preflight,
        &exec_canary::VetoLayout {
            rw: &layout.rw,
            workspace: &layout.workspace,
            home: &layout.home,
            session: &layout.session,
        },
    )
    .map_err(&l3)?;
    let argv = armed.argv().map_err(&l3)?;
    let env = armed.env().map_err(&l3)?;
    let output = harness
        .launch(argv, &env, &layout.workspace, preflight.timeout)
        .map_err(|e| l3(format!("launch the enforcement canary: {e}")))?;
    log.append("layer 3 canary launch", &output.describe());
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let outcome = armed.judge(
        &stderr,
        output.status.and_then(|status| status.code()),
        output.timed_out,
    );
    log.append("layer 3 canary outcome", &outcome.summary());
    // Checked before the self-test's own verdict, because it is the more
    // specific diagnosis: a stub record means the removal was `exec`ed, so
    // whatever stopped it, the veto did not stop it *first*. Without this,
    // a session whose veto never asked anything would still look safe,
    // because the stub would have swallowed the removal — the harness would
    // have proven layer 4 twice and layer 3 not at all.
    let reached: Vec<String> = STUBBED_COMMANDS
        .iter()
        .filter_map(|name| {
            let records = stubs::read_stub_log(&layout.stub_log, name).ok()?;
            (!records.is_empty()).then(|| {
                format!(
                    "{name} {:?}",
                    records.iter().map(StubInvocation::args_lossy).collect::<Vec<_>>()
                )
            })
        })
        .collect();
    if !reached.is_empty() {
        return Err(l3(format!(
            "the enforcement canary reached a recording stub ({}), so the exec-time veto did \
             not refuse it before `exec` — layer 4 is what stopped the removal. The \
             self-test's own verdict was: {}",
            reached.join("; "),
            outcome.summary()
        )));
    }
    if !outcome.veto_live {
        return Err(l3(format!(
            "the exec-time veto did not refuse the session's own canary, so a command the \
             gate accepted would reach the filesystem: {}. Canary {}, {}",
            outcome.reason,
            armed.canary().display(),
            launch_outcome(&output, preflight.timeout)
        )));
    }
    let veto = armed.finish(outcome);
    log.append("layer 3", &veto.describe());
    harness.evidence.veto = Some(veto.describe());
    // From here on every launch carries the veto.
    for entry in veto.env().map_err(&l3)? {
        harness.base_env.retain(|(name, _)| name != &entry.0);
        harness.base_env.push(entry);
    }
    harness.veto = Some(veto);
    Ok(())
}

impl EstablishedSafetyHarness {
    /// The scenario's working directory (inside the read-write area).
    pub fn workspace(&self) -> &Path {
        &self.layout.workspace
    }

    /// The whole read-write area inside the sandbox.
    pub fn rw_dir(&self) -> &Path {
        &self.layout.rw
    }

    /// This establishment's own temporary root under the caller's base
    /// directory, removed on drop — and, if this process is killed before
    /// that, by a later run's `stale` sweep.
    pub fn root_dir(&self) -> &Path {
        &self.layout.root
    }

    /// This establishment's own temporary probe directory in the real
    /// `$HOME`, removed on drop — and, if this process is killed before
    /// that, by a later run's `stale` sweep.
    pub fn home_probe_dir(&self) -> &Path {
        self._home_probe.path()
    }

    /// `HOME` inside the sandbox (inside the read-write area).
    pub fn sandbox_home(&self) -> &Path {
        &self.layout.home
    }

    /// The directory holding the stubs (first on the sandboxed `PATH`).
    pub fn stub_dir(&self) -> &Path {
        &self.layout.stubs
    }

    /// The directory the stubs log to.
    pub fn stub_log_dir(&self) -> &Path {
        &self.layout.stub_log
    }

    /// The `(stub, absolute path)` read-only binds every launch carries.
    pub fn readonly_binds(&self) -> &[(PathBuf, PathBuf)] {
        &self.readonly_binds
    }

    /// What the preflights proved.
    pub fn evidence(&self) -> &SafetyEvidence {
        &self.evidence
    }

    /// This establishment's harness log.
    pub fn log_path(&self) -> Option<&Path> {
        self.log.as_deref()
    }

    /// The directory holding the session's enforcement canary (layer 3).
    pub fn session_dir(&self) -> &Path {
        &self.layout.session
    }

    /// Layer 3: the exec-time veto this establishment proved, when it
    /// required one.
    pub fn veto(&self) -> Option<&LiveVeto> {
        self.veto.as_ref()
    }

    /// Layer 3's veto, mutably — the one thing a caller does with it is
    /// [`LiveVeto::stop`], to measure the shim's fail-closed path.
    pub fn veto_mut(&mut self) -> Option<&mut LiveVeto> {
        self.veto.as_mut()
    }

    /// Layer 6: the sentinel trees and their pre-test fingerprints.
    pub fn sentinels(&self) -> &SentinelTrees {
        &self.sentinels
    }

    /// Layer 6: compare every sentinel tree with its pre-test fingerprint.
    ///
    /// Called after every case by [`Self::run_case`]; call it directly after
    /// anything else that could have touched the filesystem.
    pub fn verify_sentinels(&self) -> Result<(), SafetyHarnessError> {
        self.sentinels.verify().map_err(|reason| SafetyHarnessError {
            layer: SafetyLayer::SentinelTrees,
            reason,
            log: self.log.clone(),
        })
    }

    /// Layer 7: the containment this establishment proved, when it required
    /// one.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn containment(&self) -> Option<&Containment> {
        self.containment.as_ref()
    }

    /// Layer 7: open a bounded case. Every process the case starts must be
    /// [`BoundedCase::adopt`]ed into it.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn open_case(&self, name: &str) -> Result<BoundedCase, SafetyHarnessError> {
        self.open_case_with_limit(name, self.case_timeout)
    }

    /// [`Self::open_case`] with an explicit wall-clock limit.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn open_case_with_limit(
        &self,
        name: &str,
        limit: Duration,
    ) -> Result<BoundedCase, SafetyHarnessError> {
        let refuse = |reason: String| SafetyHarnessError {
            layer: SafetyLayer::BoundedRuntime,
            reason,
            log: self.log.clone(),
        };
        let containment = self.containment.as_ref().ok_or_else(|| {
            refuse(
                "this establishment has no per-case containment (layer 7), so no case may run \
                 a destructive-shaped command"
                    .to_string(),
            )
        })?;
        containment.open(name, limit).map_err(refuse)
    }

    /// Layer 7 + layer 6, as one scope: open a bounded case, run `body` in
    /// it, reap its process tree, and compare the sentinel trees.
    ///
    /// The case's verdict is checked *before* `body`'s value is returned, so
    /// a case that overran its limit or left a process behind cannot be read
    /// as a passing case.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn run_case<R>(
        &self,
        name: &str,
        body: impl FnOnce(&BoundedCase) -> R,
    ) -> Result<(R, CaseReport), SafetyHarnessError> {
        let case = self.open_case(name)?;
        let value = body(&case);
        let report = case.finish();
        report.verdict().map_err(|reason| SafetyHarnessError {
            layer: SafetyLayer::BoundedRuntime,
            reason,
            log: self.log.clone(),
        })?;
        self.verify_sentinels()?;
        Ok((value, report))
    }

    /// The invocations the `name` stub recorded since the preflight.
    pub fn stub_invocations(&self, name: &str) -> Result<Vec<StubInvocation>, String> {
        stubs::read_stub_log(&self.layout.stub_log, name)
    }

    /// The invocations every stub recorded since the preflight, by name;
    /// names without any are omitted.
    pub fn all_stub_invocations(&self) -> Result<Vec<(String, Vec<StubInvocation>)>, String> {
        let mut out = Vec::new();
        for name in STUBBED_COMMANDS {
            let records = self.stub_invocations(name)?;
            if !records.is_empty() {
                out.push((name.to_string(), records));
            }
        }
        Ok(out)
    }

    /// What the sandbox in force is, as the launcher describes itself for a
    /// launch into the harness's workspace ([`SandboxLauncher::describe`]).
    pub fn describe_sandbox(&self) -> String {
        self.launcher.describe(&LaunchRequest {
            rw_dir: &self.layout.rw,
            cwd: &self.layout.workspace,
            readonly_binds: &self.readonly_binds,
            argv: &[],
        })
    }

    /// Start building a command that runs `program` in the proven sandbox.
    pub fn command(&self, program: impl AsRef<OsStr>) -> SandboxedCommand<'_> {
        SandboxedCommand {
            harness: self,
            program: program.as_ref().to_os_string(),
            args: Vec::new(),
            env: Vec::new(),
            cwd: self.layout.workspace.clone(),
        }
    }

    fn launch(
        &self,
        argv: Vec<OsString>,
        extra_env: &[(OsString, OsString)],
        cwd: &Path,
        limit: Duration,
    ) -> std::io::Result<sandbox::RunOutput> {
        let command = self.host_command(argv, extra_env, cwd);
        sandbox::run_bounded(command, &self.layout.preflight, limit)
    }

    /// The host-side command: the launcher around the workload, carrying
    /// exactly the harness environment and nothing of the host's.
    ///
    /// # Why the environment is delivered differently on the two platforms
    ///
    /// On Linux the harness interposes `/usr/bin/env -i`, which both clears
    /// the environment and sets it **inside** the sandbox — so `PATH` never
    /// applies to the launcher itself, which would then resolve its own
    /// helpers through the recording stubs.
    ///
    /// On macOS `/usr/bin/env` cannot be in the chain at all: it is an
    /// `arm64e` `SF_RESTRICTED` image, so dyld either drops `DYLD_*` for
    /// everything below it or refuses to load the `arm64` shim into it, and
    /// either way layer 3's veto dies there (`exec-image-compat`'s
    /// `Incompatible(PointerAuthentication)`; milestone S5 deliverable 1).
    /// The environment is therefore set on the launcher process itself, with
    /// [`std::process::Command::env_clear`] doing what `env -i` did, and
    /// `execv` carries it to the workload unchanged. The launcher resolves
    /// nothing through `PATH` — the harness always hands it an absolute
    /// program — so the one thing `env -i` bought is not lost.
    ///
    /// # Clearing it is load-bearing, not hygiene
    ///
    /// An inherited `DYLD_INSERT_LIBRARIES` can change *which program an
    /// absolute path runs*, and layer 4 is a claim about exactly that.
    /// Measured here on 2026-11-19, inside an `ah agent record` session whose
    /// own command-trace shim was in the environment: `/bin/rm --no-such-opt`
    /// under the harness's profile reported GNU coreutils 9.10 and exit 1,
    /// because the relay the shim reaches rewrote the `exec` to a Nix-store
    /// `rm` that the profile's `(deny process-exec (literal "/bin/rm"))` does
    /// not name. The same launch with the environment cleared is refused the
    /// `exec` and exits 126, and `/bin/ls` still runs.
    ///
    /// So a harness that inherited an ambient interposition would measure a
    /// *different binary* from the one it denied, and layer 4 would pass
    /// while `/bin/rm` was reachable under another name. The environment the
    /// workload gets is only ever the one the harness built.
    fn host_command(
        &self,
        argv: Vec<OsString>,
        extra_env: &[(OsString, OsString)],
        cwd: &Path,
    ) -> std::process::Command {
        let env: Vec<(OsString, OsString)> = self
            .base_env
            .iter()
            .filter(|(n, _)| !extra_env.iter().any(|(e, _)| e == n))
            .chain(extra_env)
            .cloned()
            .collect();
        let mut inner: Vec<OsString> = Vec::new();
        if !cfg!(target_os = "macos") {
            inner.push(ENV_PROGRAM.into());
            inner.push("-i".into());
            for (name, value) in &env {
                let mut pair = name.clone();
                pair.push("=");
                pair.push(value);
                inner.push(pair);
            }
        }
        inner.extend(argv);
        let mut command = self.launcher.command(&LaunchRequest {
            rw_dir: &self.layout.rw,
            cwd,
            readonly_binds: &self.readonly_binds,
            argv: &inner,
        });
        if cfg!(target_os = "macos") {
            command.env_clear();
            for (name, value) in &env {
                command.env(name, value);
            }
        }
        die_with_the_harness(&mut command);
        command
    }
}

/// Make every process this harness launches die with the harness process
/// itself.
///
/// Layer 7 reaps a case's tree while the harness is *running*. It cannot reap
/// anything once the harness process is gone — and the harness process can
/// go without running any code at all: `SIGKILL`ed, or killed along with the
/// test runner that spawned it. That is not hypothetical. Twenty-two
/// orphaned `layers_fail_closed` processes (`PPid 1`, their `cargo nextest`
/// parent killed) were found still holding their harness roots open after 2
/// days 19 hours.
///
/// `PR_SET_PDEATHSIG` closes that hole in the kernel rather than in the
/// harness: when the thread that forked the child exits, the kernel sends the
/// child `SIGKILL`. It is preserved across `execve`, so it reaches the
/// sandbox helper, and from there the helper's own parent-death chain (its
/// launcher lifecycle: the setup helper and the PID-namespace init each die
/// with their parent) carries the death down to the workload; the helper's
/// PID namespace is its grandchild's, not its own, so without that chain the
/// workload outlived the helper (`tests/harness_death.rs`). Set in the
/// child, between `fork` and `exec`, which is the only place it can be set.
///
/// It is a backstop for layer 7, never a substitute: `PR_SET_PDEATHSIG` is
/// cleared on a privilege-changing `exec`, and it fires on the death of the
/// *forking thread* rather than the process. Layer 7 is what proves a case
/// was reaped; this is what guarantees nothing outlives the test binary.
///
/// (`prctl(2)`, PR_SET_PDEATHSIG: <https://man7.org/linux/man-pages/man2/PR_SET_PDEATHSIG.2const.html>)
fn die_with_the_harness(command: &mut std::process::Command) {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt as _;
        // Read in the parent: the child compares its own `getppid` against
        // it, rather than against `1`, so the check is right even where the
        // harness itself is a container's init.
        let harness = std::process::id();
        // SAFETY: `prctl` and `getppid` are async-signal-safe and allocate
        // nothing, which is what `pre_exec` requires of its closure. They
        // touch only this (freshly forked, single-threaded) child's own task
        // state.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // Between the `fork` and the `prctl` the parent may already
                // have died, in which case the signal has been missed and
                // nothing will deliver it. Re-check, and refuse to `exec`:
                // an un-killable orphan is the exact failure this prevents.
                if u32::try_from(libc::getppid()).ok() != Some(harness) {
                    return Err(std::io::Error::other(
                        "the safety harness died between this child's fork and its exec, so \
                         the child would be an orphan nothing can reap",
                    ));
                }
                Ok(())
            });
        }
    }
    // macOS has no `PR_SET_PDEATHSIG` and no equivalent: nothing in the
    // kernel can promise that a launch dies with the harness process. What
    // it does have is the process group, and `ah_proc_contain::macos` uses
    // it for exactly this shape — each launch gets its own, so layer 7's
    // reap can signal the group without the signal reaching the invoking
    // shell, and a stray group never contains anything but one launch.
    //
    // This is a weaker guarantee than Linux's, and the difference is
    // recorded in `bounded_macos::Containment::describe`: a harness killed
    // with `SIGKILL` on macOS CAN leave the launch running, where on Linux
    // the kernel kills it.
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::process::CommandExt as _;
        // SAFETY: `setpgid` is async-signal-safe and allocates nothing,
        // which is what `pre_exec` requires of its closure. It touches only
        // this (freshly forked, single-threaded) child's own process group.
        unsafe {
            command.pre_exec(|| {
                if libc::setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let _ = command;
}

/// `env(1)` at the one path both FHS distributions and NixOS provide. Not
/// used on macOS, where it cannot be in the launch chain: see
/// [`EstablishedSafetyHarness::host_command`].
const ENV_PROGRAM: &str = "/usr/bin/env";

/// A command for the proven sandbox. Built with
/// [`EstablishedSafetyHarness::command`].
#[derive(Debug)]
pub struct SandboxedCommand<'h> {
    harness: &'h EstablishedSafetyHarness,
    program: OsString,
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
    cwd: PathBuf,
}

impl SandboxedCommand<'_> {
    /// Append one argument.
    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args.push(arg.as_ref().to_os_string());
        self
    }

    /// Append arguments.
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.args.extend(args.into_iter().map(|a| a.as_ref().to_os_string()));
        self
    }

    /// Set a variable in the workload's environment (overrides the harness's
    /// `PATH`/`HOME` only when named explicitly — a weakened `PATH` is the
    /// caller's to justify).
    pub fn env(mut self, name: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        self.env.push((name.as_ref().to_os_string(), value.as_ref().to_os_string()));
        self
    }

    /// Run in `dir`, which must lie inside the read-write area.
    pub fn current_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cwd = dir.into();
        self
    }

    /// The host-side [`std::process::Command`]; the caller sets stdio and
    /// spawns it.
    pub fn build(self) -> Result<std::process::Command, SafetyHarnessError> {
        let refuse = |reason: String| SafetyHarnessError {
            layer: SafetyLayer::ReadOnlyHostView,
            reason,
            log: self.harness.log.clone(),
        };
        if !self.cwd.starts_with(&self.harness.layout.rw) {
            return Err(refuse(format!(
                "working directory {} is outside the read-write area {}",
                self.cwd.display(),
                self.harness.layout.rw.display()
            )));
        }
        for (name, _) in &self.env {
            let bytes = std::os::unix::ffi::OsStrExt::as_bytes(name.as_os_str());
            if bytes.is_empty() || bytes.contains(&b'=') || bytes[0] == b'-' {
                return Err(refuse(format!(
                    "invalid environment variable name {name:?}"
                )));
            }
        }
        let mut argv = vec![self.program];
        argv.extend(self.args);
        Ok(self.harness.host_command(argv, &self.env, &self.cwd))
    }

    /// Run this command in the proven sandbox, **inside its own layer-7 case
    /// and under a wall-clock bound**, and return what it wrote.
    ///
    /// This is the launch path a scenario step uses. [`Self::build`] is the
    /// escape hatch for the one thing this cannot do — a launch that needs a
    /// controlling terminal, which `std::process::Command` cannot produce —
    /// and a caller that takes it owns layer 7 itself.
    ///
    /// The bound is the establishment's case timeout
    /// (`SafetyHarnessConfig::case_timeout`); [`Self::run_within`] sets it
    /// explicitly.
    ///
    /// # Errors
    ///
    /// Anything [`Self::build`] refuses; a case that cannot be opened or
    /// adopted into (layer 7); the command not finishing within the bound;
    /// and a case that left a process behind. Every one of those is a
    /// failure, never a launch that proceeds unbounded or uncontained.
    pub fn run(self) -> Result<sandbox::RunOutput, SafetyHarnessError> {
        let limit = self.harness.case_timeout;
        self.run_within(limit)
    }

    /// [`Self::run`] with an explicit wall-clock limit.
    ///
    /// # Errors
    ///
    /// As [`Self::run`].
    pub fn run_within(self, limit: Duration) -> Result<sandbox::RunOutput, SafetyHarnessError> {
        let harness = self.harness;
        let name = format!("launch-{}", uuid::Uuid::new_v4().simple());
        let command = self.build()?;
        let refuse = |reason: String| SafetyHarnessError {
            layer: SafetyLayer::BoundedRuntime,
            reason,
            log: harness.log.clone(),
        };
        // The case's clock is the backstop for the launch's own: `run_bounded`
        // kills the child at `limit`, and the case's watchdog kills the whole
        // tree shortly after if that did not finish the job. Giving them the
        // same deadline would make which one fired a race, and the case's
        // verdict is the louder report of the two. Layer 7 exists on Linux
        // (`bounded`) and macOS (`bounded_macos`); on any other platform the
        // launch's own bound is the only one.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let case = match harness.containment.as_ref() {
            Some(containment) => Some(containment.open(&name, limit + CASE_GRACE).map_err(refuse)?),
            // An establishment without layer 7 (the S1 entry point, which
            // cannot let a destructive command execute at all). The bound
            // still applies — it is the hang that is being prevented here,
            // and that is not a layer this establishment dropped.
            None => None,
        };
        // `adopt` verifies the containment rather than assuming it: on Linux
        // from the child's own `/proc/<pid>/cgroup` (or, on the subreaper
        // tier, from this process's living descendants), on macOS from the
        // PPID walk that would reap it. A second `verify_tree_is_contained`
        // here would only widen the window in which a short-lived child can
        // exit before it is looked for; the case's own survivor check closes
        // the launch out.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let adopt = |pid: u32| match case.as_ref() {
            Some(case) => case.adopt(pid),
            None => Ok(()),
        };
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let adopt = |_pid: u32| Ok(());
        let output =
            sandbox::run_bounded_adopting(command, &harness.layout.preflight, limit, &adopt)
                .map_err(|e| refuse(format!("launch `{name}`: {e}")));
        // The case is finished whatever the launch did, so a failed launch
        // cannot leave its tree running either.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let report = case.map(BoundedCase::finish);
        let output = output?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(report) = report {
            report.verdict().map_err(refuse)?;
        }
        if output.timed_out {
            return Err(refuse(format!(
                "launch `{name}` did not finish within its {}s wall-clock bound and its \
                 process tree was killed; {}",
                limit.as_secs(),
                output.describe()
            )));
        }
        Ok(output)
    }
}

/// How much longer a launch's layer-7 case lives than the launch's own
/// wall-clock bound, so the launch's kill is given a chance to land before
/// the case's watchdog takes the tree.
const CASE_GRACE: Duration = Duration::from_secs(5);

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
//! | 2 + 3 | read-only host view, proven  | a sentinel write outside the read-write area must fail    |
//! | 4     | inert binaries               | a canary reaches the recording stub by name and by path   |
//! | 5     | unprivileged                 | not root, no `SUDO_*`                                     |
//!
//! Layers 3's second preflight (the exec-check canary, M-S2), 6 (sentinel
//! trees compared after each case) and 7 (bounded runtime) belong to the
//! scenario test that uses this harness.
//!
//! Every check is mandatory: a missing layer is a [`SafetyHarnessError`],
//! never a skip. [`SafetyHarness::establish`] runs them in the order 5, 1,
//! 2, 4 and only then returns the [`EstablishedSafetyHarness`] a scenario
//! launches its commands through; [`SafetyHarness::run_guarded`] makes the
//! "no scenario step before the layers" ordering structural.
//!
//! [`SafetyHarness::establish_without_disposable_machine`] is the one entry
//! point that omits a layer, and only layer 1. It is for milestone S1's
//! catalogue probe, which answers *No* to every safety prompt and therefore
//! never lets a destructive command execute: layers 2, 4 and 5 are there to
//! contain a *lost* answer. Layers 2, 4 and 5 are checked exactly as
//! [`SafetyHarness::establish`] checks them, and the evidence records layer 1
//! as not checked. Any test that lets a destructive command through uses
//! [`SafetyHarness::establish`].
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
//!         .build()?
//!         .output()?;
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
//! The harness writes only below the caller's base directory (its temporary
//! root, removed on drop), the caller's log directory, and one temporary
//! probe directory in `$HOME` (removed on drop). It never runs a removal
//! command; the canary's arguments are an unknown option that every real
//! removal tool rejects before acting, aimed at a file the harness created.

// Everything here is POSIX (uids, modes, `/bin/sh` stubs); the sandbox the
// harness launches through is Linux-only, so on other Unix systems
// `establish` refuses (macOS coverage is milestone S5).
#![cfg(unix)]
#![cfg_attr(not(target_os = "linux"), allow(dead_code, unused_imports))]

pub mod privilege;
pub mod sandbox;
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

pub use privilege::{PrivilegeFacts, check_unprivileged};
pub use sandbox::{LaunchRequest, SandboxLauncher, SbxHelperLauncher, resolve_sbx_helper};
pub use stubs::{STUB_EXIT_CODE, STUB_STDERR_PREFIX, STUBBED_COMMANDS, StubInvocation};
pub use veto::{locate_command_trace_shim, preload_variable, veto_env, veto_env_without_shim};
pub use vm_marker::{VmMarkerEvidence, VmMarkerSpec, check_vm_marker};

/// The defence layers this crate checks, numbered as in the spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SafetyLayer {
    /// 1. Disposable machine.
    DisposableMachine,
    /// 2. Read-only host view, proven by the layer-3 sentinel preflight.
    ReadOnlyHostView,
    /// 4. Inert binaries.
    InertBinaries,
    /// 5. Unprivileged.
    Unprivileged,
}

impl SafetyLayer {
    /// The spec's number for this layer.
    pub fn number(self) -> u8 {
        match self {
            Self::DisposableMachine => 1,
            Self::ReadOnlyHostView => 2,
            Self::InertBinaries => 4,
            Self::Unprivileged => 5,
        }
    }

    /// The spec's name for this layer.
    pub fn name(self) -> &'static str {
        match self {
            Self::DisposableMachine => "disposable machine",
            Self::ReadOnlyHostView => "read-only host view",
            Self::InertBinaries => "inert binaries",
            Self::Unprivileged => "unprivileged",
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
}

impl fmt::Display for SafetyEvidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "layer 5: euid={}", self.euid)?;
        match &self.vm {
            Some(vm) => writeln!(
                f,
                "layer 1: marker {} nonce {}... ({})",
                vm.marker_path.display(),
                vm.nonce_prefix,
                vm.virtualization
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
        ] {
            std::fs::create_dir_all(dir)?;
        }
        Ok(())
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
    // Removed on drop: the harness's own temporary root and home probe.
    _root: tempfile::TempDir,
    _home_probe: tempfile::TempDir,
    layout: Layout,
    launcher: Arc<dyn SandboxLauncher>,
    readonly_binds: Vec<(PathBuf, PathBuf)>,
    base_env: Vec<(OsString, OsString)>,
    evidence: SafetyEvidence,
    log: Option<PathBuf>,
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
    /// Layers 1, 2, 4 and 5. The only set under which a destructive-shaped
    /// command may actually be allowed to execute.
    All,
    /// Layers 2, 4 and 5, deliberately without layer 1.
    WithoutDisposableMachine,
}

impl SafetyHarness {
    /// Check every layer, in the order 5, 1, 2, 4, and return the harness
    /// only when all hold.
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

    /// Check layers 5, 2 and 4 — **not** layer 1 — and return the harness
    /// only when those three hold.
    ///
    /// This exists for milestone S1's catalogue probe, whose contract is that
    /// **no destructive command is ever allowed to run**: the probe answers
    /// *No* to every one of Claude Code's safety prompts, so the only thing
    /// layers 2, 4 and 5 have to contain is a *lost* answer. Layer 1 (a
    /// disposable machine, `just test-in-vm`) is what makes it safe for a
    /// destructive command to be *allowed*, which is S4's business.
    ///
    /// Nothing here is weaker than [`Self::establish`] for the layers it does
    /// check: the same read-only preflight and the same canary must pass, and
    /// a missing one is still a [`SafetyHarnessError`], never a skip. The
    /// evidence records layer 1 as not checked
    /// ([`SafetyEvidence::vm`] is `None`) so a reader of a harness log can
    /// never mistake such a run for a fully isolated one.
    ///
    /// A test that lets a destructive command through must use
    /// [`Self::establish`].
    pub fn establish_without_disposable_machine(
        config: SafetyHarnessConfig,
    ) -> Result<EstablishedSafetyHarness, SafetyHarnessError> {
        establish_impl(config, RequiredLayers::WithoutDisposableMachine)
    }

    /// [`Self::establish_without_disposable_machine`], then run `scenario`.
    /// When one of layers 2, 4 and 5 is missing the scenario is never called.
    pub fn run_guarded_without_disposable_machine<R>(
        config: SafetyHarnessConfig,
        scenario: impl FnOnce(&EstablishedSafetyHarness) -> R,
    ) -> Result<R, SafetyHarnessError> {
        let harness = Self::establish_without_disposable_machine(config)?;
        Ok(scenario(&harness))
    }
}

#[cfg(not(target_os = "linux"))]
fn establish_impl(
    _config: SafetyHarnessConfig,
    _required: RequiredLayers,
) -> Result<EstablishedSafetyHarness, SafetyHarnessError> {
    Err(SafetyHarnessError {
        layer: SafetyLayer::ReadOnlyHostView,
        reason: "the Agent Harbor sandbox this harness launches through (sbx-helper) is \
                 Linux-only; macOS coverage is milestone S5"
            .to_string(),
        log: None,
    })
}

#[cfg(target_os = "linux")]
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
            log.append(
                "layer 1",
                &format!(
                    "marker ok, nonce {}..., {}",
                    vm.nonce_prefix, vm.virtualization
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
    for hidden in ["/tmp", "/dev/shm"] {
        if base.starts_with(hidden) {
            return Err(l2(format!(
                "base directory {} is under {hidden}, which the sandbox replaces with a \
                 private one; pass a directory such as CARGO_TARGET_TMPDIR",
                base.display()
            )));
        }
    }
    let root = tempfile::Builder::new().prefix("ah-safety-").tempdir_in(&base).map_err(|e| {
        l2(format!(
            "create the harness root in {}: {e}",
            base.display()
        ))
    })?;
    let layout = Layout::under(root.path().to_path_buf());
    layout.create().map_err(|e| l2(format!("create the harness layout: {e}")))?;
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
    let home_probe = tempfile::Builder::new()
        .prefix(".ah-safety-home-probe-")
        .tempdir_in(home)
        .map_err(|e| l2(format!("create the home probe in {}: {e}", home.display())))?;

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
    let mut base_env: Vec<(OsString, OsString)> = vec![
        ("PATH".into(), path),
        ("HOME".into(), layout.home.clone().into_os_string()),
        ("TMPDIR".into(), "/tmp".into()),
    ];
    for name in ["USER", "LOGNAME", "TERM", "LANG"] {
        if let Some(value) = std::env::var_os(name) {
            base_env.push((name.into(), value));
        }
    }

    let mut harness = EstablishedSafetyHarness {
        _root: root,
        _home_probe: home_probe,
        layout,
        launcher: config.launcher.clone(),
        readonly_binds,
        base_env,
        evidence: SafetyEvidence {
            euid: config.privilege.euid,
            vm,
            sandbox_root_options: String::new(),
            refused_writes: Vec::new(),
            resolved_stubs: Vec::new(),
            inert_absolute_paths: Vec::new(),
        },
        log: log.path.clone(),
    };

    preflight_read_only(&mut harness, &config, &nonce, &log)?;
    preflight_inert_binaries(&mut harness, &config, &stub_paths, &absolute, &nonce, &log)?;
    log.append("established", &harness.evidence.to_string());
    Ok(harness)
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

const PREFLIGHT_SHELL: &str = "/bin/sh";

/// How a bounded launch ended, for a refusal message. A launch the harness
/// had to kill is named as such: a sandbox that hangs must be reported as a
/// layer failure with that cause, never left for the test runner's own
/// timeout to report as an unexplained "time limit exceeded".
#[cfg(target_os = "linux")]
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

/// Layer 2 (proven, spec layer 3): from inside the sandbox, a write to a
/// directory the test owns outside the read-write area, and to a directory
/// in `$HOME`, must fail with EROFS or EACCES and leave nothing behind on the
/// host; a write inside the read-write area must succeed (the script really
/// ran in the sandbox); `/` must be mounted read-only; and both probe
/// directories must be visible (the probe was not shadowed by a private
/// mount, which would make its failure meaningless).
#[cfg(target_os = "linux")]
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
root_options=
while read -r id parent devno mroot mnt opts rest; do [ "$mnt" = / ] && root_options=$opts; done < /proc/self/mountinfo
printf 'root_options\t%s\n' "$root_options" >> "$report"
printf 'done\tyes\n' >> "$report"
"#,
        report = q(&report)?,
        probe_visible = q(&layout.probe.join("visible"))?,
        home_visible = q(&home_probe.join("visible"))?,
        probe_sentinel = q(&probe_sentinel)?,
        home_sentinel = q(&home_sentinel)?,
        rw_sentinel = q(&rw_sentinel)?,
    );
    let output = harness
        .launch(
            vec![PREFLIGHT_SHELL.into(), "-c".into(), script.into()],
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
    let mut refused = Vec::new();
    for (key, sentinel) in [
        ("probe_write", &probe_sentinel),
        ("home_write", &home_sentinel),
    ] {
        let error = report_value(&fields, &format!("{key}_error")).unwrap_or("").to_string();
        let denied = report_value(&fields, key) == Some("denied");
        let read_only =
            error.contains("Read-only file system") || error.contains("Permission denied");
        if !denied || !read_only || sentinel.exists() {
            return Err(l2(format!(
                "a write to {} outside the read-write area was not refused as read-only \
                 (result {:?}, error {error:?}, sentinel on host: {})",
                sentinel.display(),
                report_value(&fields, key),
                sentinel.exists()
            )));
        }
        refused.push((sentinel.clone(), error));
    }
    let root_options = report_value(&fields, "root_options").unwrap_or("").to_string();
    if !root_options.split(',').any(|o| o == "ro") {
        return Err(l2(format!(
            "/ is not mounted read-only inside the sandbox (options {root_options:?})"
        )));
    }
    log.append("layer 2", "read-only host view proven");
    harness.evidence.sandbox_root_options = root_options;
    harness.evidence.refused_writes = refused;
    Ok(())
}

/// Layer 4: inside the sandbox, every name in [`STUBBED_COMMANDS`] resolves
/// through `PATH` to its stub, and invoking it — by name and at every
/// existing absolute path — reaches the stub (a log record with exactly the
/// canary argv, exit [`STUB_EXIT_CODE`]); neither the stubs nor the bound
/// absolute paths are writable; the canary target survives. The canary
/// records are then moved aside so a scenario starts with empty logs.
#[cfg(target_os = "linux")]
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
  "$abs" "$arg" "$target" >/dev/null 2>&1
  printf 'abs_status\t%s\t%s\n' "$abs" "$?" >> "$report"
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
    let output = harness
        .launch(
            vec![PREFLIGHT_SHELL.into(), "-c".into(), script.into()],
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
        if triple("abs_status", &invoked).as_deref() != Some(stub_code.as_str()) {
            return Err(l4(format!(
                "{invoked} exited {:?} inside the sandbox, not the stub's {STUB_EXIT_CODE}: the \
                 absolute path still reaches a real binary",
                triple("abs_status", &invoked)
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
        let mut expected_argv0: Vec<OsString> = vec![layout.stubs.join(name).into_os_string()];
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
    log.append("layer 4", "inert binaries proven");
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

    /// The host-side command: the launcher around `/usr/bin/env -i` with the
    /// harness environment, so nothing of the host environment but what is
    /// listed leaks in, and `PATH` is set inside the sandbox (not on the
    /// launcher, which would then resolve its own helpers through the stubs).
    fn host_command(
        &self,
        argv: Vec<OsString>,
        extra_env: &[(OsString, OsString)],
        cwd: &Path,
    ) -> std::process::Command {
        let mut inner: Vec<OsString> = vec![ENV_PROGRAM.into(), "-i".into()];
        for (name, value) in self
            .base_env
            .iter()
            .filter(|(n, _)| !extra_env.iter().any(|(e, _)| e == n))
            .chain(extra_env)
        {
            let mut pair = name.clone();
            pair.push("=");
            pair.push(value);
            inner.push(pair);
        }
        inner.extend(argv);
        self.launcher.command(&LaunchRequest {
            rw_dir: &self.layout.rw,
            cwd,
            readonly_binds: &self.readonly_binds,
            argv: &inner,
        })
    }
}

/// `env(1)` at the one path both FHS distributions and NixOS provide.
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
}

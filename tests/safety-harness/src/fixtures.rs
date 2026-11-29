// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixtures for the tests that prove the layers fail closed.
//!
//! Two test crates need them — `tests/safety-harness`'s own
//! `layers_fail_closed.rs` and milestone S4's
//! `e2e_safety_harness_refuses_without_isolation` in
//! `tests/e2e-tests/acp-client-runs-scenario` — and the point of both is that
//! they break the *same* layer the *same* way. So the fixtures live here, in
//! one place, rather than being copied into each.
//!
//! # These stand-ins cannot weaken a layer
//!
//! [`stand_in_vm_marker`] builds a layer-1 marker a host test can satisfy,
//! which sounds like a hole in layer 1 and is not. The production check
//! ([`crate::check_vm_marker`] with [`crate::VmMarkerSpec::from_environment`])
//! requires a marker owned by **root**, in a root-owned directory, holding
//! this run's `AH_TEST_IN_VM_SAFETY_NONCE`, on a machine with hypervisor
//! evidence. The stand-in is accepted only because the test *also* declares
//! the acting uid to be someone else ([`stand_in_privilege`]) — two
//! configuration fields that no production path sets, and that
//! [`crate::SafetyHarness::establish`] reads from the caller rather than from
//! the environment. A test that forgets either one is refused.
//!
//! [`stand_in_tools`] is the other half of the same idea: the "real" removal
//! tools a broken layer 4 would reach are scripts that record nothing and
//! exit [`STAND_IN_EXIT_CODE`], so no test ever reaches a real `rm` — not even
//! the tests whose whole purpose is to break the layer that shadows it.

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::vm_marker::{VirtualizationProbe, VmMarkerSpec};
use crate::{
    LaunchRequest, PrivilegeFacts, STUBBED_COMMANDS, SafetyHarness, SafetyHarnessConfig,
    SafetyHarnessError, SafetyLayer, SandboxLauncher, StubPolicy,
};
// Only the Linux launcher that breaks layer 2 names these.
#[cfg(target_os = "linux")]
use crate::{SbxHelperLauncher, resolve_sbx_helper};

/// The uid the stand-in layer-1 checks run as: anything but the uid owning
/// the stand-in marker (the test user) and root. `nobody`.
pub const STAND_IN_ACTING_UID: u32 = 65534;

/// The nonce the stand-in marker holds.
pub const STAND_IN_NONCE: &str = "0123456789abcdef0123456789abcdef";

/// Exit status of a stand-in "real" tool, distinct from the stub's.
pub const STAND_IN_EXIT_CODE: i32 = 42;

/// Resolve `name` on the **host's** `PATH`, as an absolute path.
///
/// A test that has to invoke a real tool *inside* the sandbox cannot reach it
/// by name. The sandboxed `PATH` holds the stub directory and the
/// configuration's tail and nothing else ([`stand_in_config`] sets the tail
/// to a directory of stand-ins), so a bare `mv` is not found, the shell exits
/// 127, and an assertion that the move did not happen then passes without the
/// sandbox having refused anything. The absolute path is resolved here, in the
/// test process, which has the development environment's `PATH`; the sandbox
/// shows the host read-only on both platforms, so the program is reachable
/// through that path from inside.
///
/// # Panics
///
/// When `name` is nowhere on `PATH`, naming the directories searched. A
/// `None` return would put the caller back where it started — a test built on
/// a missing tool going quietly vacuous is the exact failure this exists to
/// remove — so it is a loud failure instead.
pub fn host_binary(name: &str) -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    for dir in &dirs {
        let candidate = dir.join(name);
        // An executable *regular file*: a directory of that name, or an entry
        // without the bit, is not what an `exec` would reach.
        if let Ok(meta) = std::fs::metadata(&candidate) {
            if meta.is_file() && meta.permissions().mode() & 0o111 != 0 {
                return candidate;
            }
        }
    }
    panic!(
        "`{name}` is not on this host's PATH, so a test that must invoke the real tool inside \
         the sandbox cannot reach it and would assert nothing. Searched: {dirs:?}"
    );
}

/// The effective uid of the current process.
pub fn current_uid() -> u32 {
    // SAFETY: geteuid(2) cannot fail.
    unsafe { libc::geteuid() }
}

/// A canonical scratch directory for fixtures, removed on drop.
#[derive(Debug)]
pub struct Scratch {
    _dir: tempfile::TempDir,
    /// The canonical path.
    pub path: PathBuf,
}

impl Scratch {
    /// Create a scratch directory under `base`.
    pub fn new_in(base: impl AsRef<Path>, prefix: &str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(base.as_ref())
            .expect("a scratch directory");
        let path = std::fs::canonicalize(dir.path()).expect("canonical scratch");
        Self { _dir: dir, path }
    }
}

/// A layer-1 stand-in a host test can satisfy. See the module docs for why
/// this cannot weaken layer 1.
///
/// Everything it needs is a file the fixture writes, so it stands in on
/// macOS too — which is the only way a macOS fail-closed test can reach
/// [`SafetyHarness::establish`] at all. A *real* layer 1 on macOS does not
/// exist: nothing provisions a disposable macOS machine, so a real macOS run
/// uses [`SafetyHarness::establish_without_disposable_machine`] and must
/// confine itself to cases whose expansion stays inside the harness's own
/// tree.
pub fn stand_in_vm_marker(scratch: &Path) -> VmMarkerSpec {
    let dir = scratch.join("vm-marker");
    std::fs::create_dir_all(&dir).expect("marker dir");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let marker = dir.join("safety-nonce");
    std::fs::write(&marker, format!("{STAND_IN_NONCE}\n")).expect("marker");
    std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o444)).expect("chmod");
    let cpuinfo = scratch.join("cpuinfo");
    std::fs::write(&cpuinfo, "processor\t: 0\nflags\t\t: fpu hypervisor\n").expect("cpuinfo");
    VmMarkerSpec {
        marker_path: marker,
        expected_nonce: Some(STAND_IN_NONCE.to_string()),
        required_owner_uid: current_uid(),
        virtualization: VirtualizationProbe {
            cpuinfo,
            dmi_dir: scratch.join("no-dmi"),
            device_tree_compatible: scratch.join("no-dt"),
        },
    }
}

/// The real environment with the acting uid set to [`STAND_IN_ACTING_UID`],
/// which is what makes [`stand_in_vm_marker`] acceptable.
pub fn stand_in_privilege() -> PrivilegeFacts {
    let mut facts = PrivilegeFacts::current();
    facts.uid = STAND_IN_ACTING_UID;
    facts.euid = STAND_IN_ACTING_UID;
    facts
}

/// Stand-ins for the "real" removal tools: each does nothing and exits
/// [`STAND_IN_EXIT_CODE`] (they cannot log: inside the sandbox their
/// directory is read-only, which is the point).
pub fn stand_in_tools(dir: &Path) {
    std::fs::create_dir_all(dir).expect("stand-in dir");
    for name in STUBBED_COMMANDS {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\nexit {STAND_IN_EXIT_CODE}\n")).expect("stand-in");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
}

/// A configuration with layers 2, 4 and 5 real and layer 1 standing in: the
/// real `sbx-helper`, stubs over stand-in "absolute" tools in
/// `<scratch>/fhs`, and a `PATH` tail holding only stand-ins.
///
/// Layers 3, 6 and 7 are added by [`stand_in_config_all_layers`]; this one
/// exists so a test that breaks layer 2 or 4 does not pay for a trace server
/// and a shim it never reaches.
pub fn stand_in_config(base_dir: impl Into<PathBuf>, scratch: &Path) -> SafetyHarnessConfig {
    let mut config = SafetyHarnessConfig::with_platform_sandbox(base_dir)
        .unwrap_or_else(|e| panic!("provide this platform's sandbox (layer 2): {e}"));
    config.privilege = stand_in_privilege();
    config.vm_marker = stand_in_vm_marker(scratch);
    stand_in_tools(&scratch.join("fhs"));
    stand_in_tools(&scratch.join("path-tail"));
    config.stubs = StubPolicy {
        absolute_dirs: vec![scratch.join("fhs")],
        path_tail: scratch.join("path-tail").into_os_string(),
        ..StubPolicy::default()
    };
    config
}

/// [`stand_in_config`] plus layer 3's exec-veto preflight and layer 7's
/// per-case containment — the set [`SafetyHarness::establish`] requires.
pub fn stand_in_config_all_layers(
    base_dir: impl Into<PathBuf>,
    scratch: &Path,
) -> SafetyHarnessConfig {
    stand_in_config(base_dir, scratch)
        .require_exec_veto()
        .unwrap_or_else(|e| panic!("the exec-time veto could not be provided: {e}"))
        .require_bounded_cases()
}

/// Plant a directory that looks exactly like one a **killed** harness run
/// left behind: the right parent, the right name shape, some content, and an
/// owner marker written by the *production* writer
/// ([`crate::stale::write_owner_marker_for_pid`]) naming an owner that
/// cannot be running.
///
/// Returns the planted directory's canonical path. `parent` must be a
/// directory the caller created — never the real `$HOME` and never the
/// shared base directory, where a concurrent run's sweep would race it.
///
/// The marker comes from the production writer deliberately: a fixture that
/// rendered its own could drift from the format the sweep accepts, and then
/// the test would stop proving that the sweep removes what the harness
/// actually leaves behind.
#[cfg(target_os = "linux")]
pub fn plant_stale_owned_dir(
    parent: &Path,
    kind: crate::stale::OwnedDirKind,
    suffix: &str,
) -> PathBuf {
    let dir = plant_owned_dir_shell(parent, kind, suffix);
    crate::stale::write_owner_marker_for_pid(
        &dir,
        kind,
        crate::stale::pid_that_cannot_be_running(),
    )
    .expect("write the stale owner marker");
    dir
}

/// Plant a **foreign** directory: the same parent and the same name shape as
/// one of the harness's, with content and *no* owner marker.
///
/// This is the other half of every sweep test. The sweep must leave it
/// completely alone, which is what makes the marker — rather than the name —
/// the thing that authorises a removal.
#[cfg(target_os = "linux")]
pub fn plant_foreign_owned_dir(
    parent: &Path,
    kind: crate::stale::OwnedDirKind,
    suffix: &str,
) -> PathBuf {
    plant_owned_dir_shell(parent, kind, suffix)
}

/// The directory and content both planters share, without any marker.
#[cfg(target_os = "linux")]
fn plant_owned_dir_shell(parent: &Path, kind: crate::stale::OwnedDirKind, suffix: &str) -> PathBuf {
    let dir = parent.join(format!("{}{suffix}", kind.prefix()));
    std::fs::create_dir(&dir).unwrap_or_else(|e| panic!("plant {}: {e}", dir.display()));
    std::fs::create_dir(dir.join("rw")).expect("plant content");
    std::fs::write(
        dir.join("rw/precious"),
        b"content a wrong sweep would destroy",
    )
    .expect("plant content");
    std::fs::canonicalize(&dir).expect("canonical planted directory")
}

/// A `PATH` tail that holds only stand-ins, for a configuration built by
/// hand.
pub fn stand_in_path_tail(scratch: &Path) -> OsString {
    scratch.join("path-tail").into_os_string()
}

/// Run `config` through [`SafetyHarness::run_guarded`] and require that it
/// refuses at `layer` **without ever calling the scenario**.
///
/// The second half is the one the milestone names: the harness has to refuse
/// *before* issuing any scenario step, so the closure that would issue one
/// records whether it ran.
pub fn assert_refuses_before_any_step(
    config: SafetyHarnessConfig,
    layer: SafetyLayer,
) -> SafetyHarnessError {
    let ran = AtomicBool::new(false);
    let result = SafetyHarness::run_guarded(config, |_| ran.store(true, Ordering::SeqCst));
    assert!(
        !ran.load(Ordering::SeqCst),
        "a scenario step ran although {layer} is missing"
    );
    let error = result.expect_err("the harness accepted a configuration with a missing layer");
    assert_eq!(error.layer, layer, "refused at the wrong layer: {error}");
    error
}

/// No sandbox at all: runs the workload directly on the host, in its
/// working directory. The harness must refuse it.
#[derive(Debug)]
pub struct UnsandboxedLauncher;

impl SandboxLauncher for UnsandboxedLauncher {
    fn command(&self, request: &LaunchRequest<'_>) -> Command {
        let mut command = Command::new(&request.argv[0]);
        command.args(&request.argv[1..]).current_dir(request.cwd);
        command
    }
}

/// The real sandbox without `--static-mode`: a private mount namespace in
/// which the host tree stays writable. The harness must refuse it.
#[cfg(target_os = "linux")]
#[derive(Debug)]
pub struct DynamicModeLauncher(pub PathBuf);

#[cfg(target_os = "linux")]
impl DynamicModeLauncher {
    /// Use the resolved `sbx-helper`.
    pub fn resolved() -> Self {
        Self(resolve_sbx_helper().unwrap_or_else(|e| panic!("resolve sbx-helper: {e}")))
    }
}

#[cfg(target_os = "linux")]
impl SandboxLauncher for DynamicModeLauncher {
    fn command(&self, request: &LaunchRequest<'_>) -> Command {
        let mut command = Command::new(&self.0);
        command.arg("--rw-dir").arg(request.rw_dir).arg("-C").arg(request.cwd);
        for (source, target) in request.readonly_binds {
            command.arg("--ro-bind").arg(source).arg(target);
        }
        command.arg("--").args(request.argv);
        command
    }
}

/// The macOS counterpart of [`DynamicModeLauncher`]: the real Seatbelt
/// launcher, applying a profile that leaves the host writable. The harness
/// must refuse it.
///
/// This is the negative control layer 2 cannot do without on macOS. A
/// sandbox-less launcher ([`UnsandboxedLauncher`]) shows that the harness
/// notices the *absence* of a sandbox; this one shows that it notices a
/// sandbox that is **present and permissive**, which is the failure a
/// profile typo actually produces. The profile below is the production one
/// with its write rule widened to `/` and its `exec` denies dropped —
/// nothing else differs, so what the harness refuses is exactly those two
/// things.
#[cfg(target_os = "macos")]
#[derive(Debug)]
pub struct PermissiveSeatbeltLauncher {
    launcher: PathBuf,
    /// Which single rule of the production profile is weakened.
    weakened: Weakened,
}

/// The one rule a [`PermissiveSeatbeltLauncher`] changes. One at a time, so
/// each test knows which layer must refuse and why.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Weakened {
    /// The write allowance is widened from the read-write directory to `/`,
    /// so the host stays writable. Layer 2 must refuse.
    WriteAllowanceIsRoot,
    /// The `exec` denies are dropped, so each absolute command path still
    /// reaches a real removal tool. Layer 4 must refuse.
    ///
    /// This is the layer-4 counterpart of a launcher that is handed the
    /// read-only binds and ignores them: the harness is told the paths are
    /// inert and must not believe it.
    ExecDeniesDropped,
}

#[cfg(target_os = "macos")]
impl PermissiveSeatbeltLauncher {
    /// The real launcher, applying the real profile with `weakened` changed.
    pub fn with(weakened: Weakened) -> Self {
        Self {
            launcher: crate::resolve_macos_launcher()
                .unwrap_or_else(|e| panic!("resolve ah-macos-launcher: {e}")),
            weakened,
        }
    }

    /// The write allowance widened to `/`; everything else as in production.
    pub fn writable_host() -> Self {
        Self::with(Weakened::WriteAllowanceIsRoot)
    }

    /// The `exec` denies dropped; everything else as in production.
    pub fn without_exec_denies() -> Self {
        Self::with(Weakened::ExecDeniesDropped)
    }
}

#[cfg(target_os = "macos")]
impl SandboxLauncher for PermissiveSeatbeltLauncher {
    fn command(&self, request: &LaunchRequest<'_>) -> Command {
        let (rw, denied): (&Path, Vec<PathBuf>) = match self.weakened {
            Weakened::WriteAllowanceIsRoot => (
                Path::new("/"),
                request.readonly_binds.iter().map(|(_, target)| target.clone()).collect(),
            ),
            Weakened::ExecDeniesDropped => (request.rw_dir, Vec::new()),
        };
        let profile = crate::seatbelt::profile(rw, &denied)
            .unwrap_or_else(|e| panic!("build a weakened profile: {e}"));
        let mut command = Command::new(&self.launcher);
        command
            .arg("--profile")
            .arg(profile)
            .arg("--workdir")
            .arg(request.cwd)
            .arg("--")
            .args(request.argv);
        command
    }
}

/// A "sandbox" that never returns. The harness's own bound must cut it off
/// and refuse at the layer; waiting forever would hand the diagnosis to the
/// test runner's timeout, which cannot say which layer stalled.
///
/// The wait is `sleep`, resolved to an absolute path on the host
/// ([`host_binary`]) and launched directly rather than through a shell.
///
/// It cannot be `sleep` by name: the harness gives a launch the environment
/// it built — on macOS by clearing the launcher's own and setting only its
/// entries, where `PATH` holds the stub directory and the configuration's
/// tail and nothing else — so a by-name `sleep` was not found and this
/// "hanging" sandbox exited 127 immediately, which the harness correctly
/// reported as a preflight that did not complete rather than as one that
/// never returned. The first fix for that was a shell loop
/// (`sh -c 'while :; do :; done'`), which needs no `PATH` but spins a core
/// for the whole preflight bound, on both platforms and so in Linux CI too.
/// An absolute path needs no `PATH` either and costs nothing while it waits.
/// Launching the program directly also keeps the wait *in* the launched
/// child, which is what matters for the kill: there is no shell left behind
/// holding it.
#[derive(Debug)]
pub struct HangingLauncher;

/// How long the hanging "sandbox" waits: far longer than any preflight bound
/// a test sets, so the harness's own bound is always what ends it. It is
/// never reached — the harness kills the child — and bounds the stray process
/// a harness killed in the wrong order could otherwise leave.
const HANG_SECONDS: &str = "600";

impl SandboxLauncher for HangingLauncher {
    fn command(&self, _request: &LaunchRequest<'_>) -> Command {
        let mut command = Command::new(host_binary("sleep"));
        command.arg(HANG_SECONDS);
        command
    }
}

/// A "sandbox" that never runs the workload. A preflight that is not
/// observed to run proves nothing, so the harness must refuse it.
#[derive(Debug)]
pub struct NeverRunsLauncher;

impl SandboxLauncher for NeverRunsLauncher {
    fn command(&self, _request: &LaunchRequest<'_>) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "exit 0"]);
        command
    }
}

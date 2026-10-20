// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared fixtures for the safety-harness tests. Everything they create is
//! inside a temporary directory under `CARGO_TARGET_TMPDIR`.

#![allow(dead_code)] // Each test binary uses a different subset.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ah_safety_harness::vm_marker::{VirtualizationProbe, VmMarkerSpec};
use ah_safety_harness::{
    LaunchRequest, PrivilegeFacts, STUBBED_COMMANDS, SafetyHarness, SafetyHarnessConfig,
    SafetyHarnessError, SafetyLayer, SandboxLauncher, SbxHelperLauncher, StubPolicy,
};

/// Base directory for harness roots: outside `/tmp`, as the harness requires.
pub fn base_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
}

/// A canonical scratch directory for fixtures.
pub struct Scratch {
    _dir: tempfile::TempDir,
    pub path: PathBuf,
}

impl Scratch {
    pub fn new(prefix: &str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(base_dir())
            .expect("scratch dir");
        let path = std::fs::canonicalize(dir.path()).expect("canonical scratch");
        Self { _dir: dir, path }
    }
}

pub fn sbx_helper() -> PathBuf {
    ah_safety_harness::resolve_sbx_helper().expect("resolve sbx-helper")
}

/// The uid the stand-in layer-1 checks run as: anything but the uid owning
/// the stand-in marker (the test user) and root. `nobody`.
pub const STAND_IN_ACTING_UID: u32 = 65534;

pub const STAND_IN_NONCE: &str = "0123456789abcdef0123456789abcdef";

/// A layer-1 stand-in a host test can satisfy: a marker owned by the test
/// user, read-only, in a directory that is not group/other writable, on a
/// "machine" whose cpuinfo reports a hypervisor. It is accepted only because
/// the test also declares the acting uid to be [`STAND_IN_ACTING_UID`]
/// (see [`stand_in_privilege`]); the production check requires root.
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

pub fn current_uid() -> u32 {
    // SAFETY: geteuid(2) cannot fail.
    unsafe { libc::geteuid() }
}

/// The real environment with the acting uid set to [`STAND_IN_ACTING_UID`].
pub fn stand_in_privilege() -> PrivilegeFacts {
    let mut facts = PrivilegeFacts::current();
    facts.uid = STAND_IN_ACTING_UID;
    facts.euid = STAND_IN_ACTING_UID;
    facts
}

/// Exit status of a stand-in "real" tool, distinct from the stub's.
pub const STAND_IN_EXIT_CODE: i32 = 42;

/// Stand-ins for the "real" removal tools: each does nothing and exits
/// [`STAND_IN_EXIT_CODE`] (they cannot log: inside the sandbox their
/// directory is read-only, which is the point). Tests point `PATH` and the
/// absolute-path directories at them, so no test ever reaches a real removal
/// binary even when the layer under test is broken.
pub fn stand_in_tools(dir: &Path) {
    std::fs::create_dir_all(dir).expect("stand-in dir");
    for name in STUBBED_COMMANDS {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\nexit {STAND_IN_EXIT_CODE}\n")).expect("stand-in");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
}

/// A configuration with every layer in place on a host: the stand-in
/// layer 1, the real `sbx-helper`, stubs over stand-in "absolute" tools in
/// `<scratch>/fhs`, and a `PATH` tail holding only stand-ins.
pub fn host_config(scratch: &Path) -> SafetyHarnessConfig {
    let mut config =
        SafetyHarnessConfig::new(base_dir(), Arc::new(SbxHelperLauncher::new(sbx_helper())));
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

/// Run `config` through [`SafetyHarness::run_guarded`] and require that it
/// refuses at `layer` without ever calling the scenario.
pub fn assert_refused(config: SafetyHarnessConfig, layer: SafetyLayer) -> SafetyHarnessError {
    let ran = AtomicBool::new(false);
    let result = SafetyHarness::run_guarded(config, |_| ran.store(true, Ordering::SeqCst));
    assert!(
        !ran.load(Ordering::SeqCst),
        "a scenario step ran although a layer is missing"
    );
    let err = result.expect_err("the harness accepted a configuration with a missing layer");
    assert_eq!(err.layer, layer, "refused at the wrong layer: {err}");
    err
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
#[derive(Debug)]
pub struct DynamicModeLauncher(pub PathBuf);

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

/// A "sandbox" that never returns. The harness's own bound must cut it off
/// and refuse at the layer; waiting forever would hand the diagnosis to the
/// test runner's timeout, which cannot say which layer stalled.
///
/// `exec` so the sleeping process *is* the launched child: killing the child
/// then leaves nothing behind.
#[derive(Debug)]
pub struct HangingLauncher;

impl SandboxLauncher for HangingLauncher {
    fn command(&self, _request: &LaunchRequest<'_>) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "exec sleep 600"]);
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

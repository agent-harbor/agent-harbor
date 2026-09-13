// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression tests for the **per-process device map's object lifetime**.
//!
//! The Windows sandbox's drive-shaped branch layout
//! (`specs/Public/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`
//! § "Drive-Shaped Branch Layout") depends on a private NT object
//! directory holding one drive-letter symbolic link per redirected
//! drive, installed on the child via
//! `NtSetInformationProcess(ProcessDeviceMap)`.
//!
//! Both objects are **temporary** NT objects: the object manager
//! unlinks a temporary object's *name* from its parent directory as
//! soon as the last handle to it is closed.  (This module's own
//! deletion primitive is exactly `NtMakeTemporaryObject` + `CloseHandle`
//! — see `device_map_per_process::native::remove_symlink_if_present`.)
//!
//! Before the fix these tests pin, `apply_launch_device_map` closed the
//! symbolic-link handle immediately and dropped the directory handle on
//! return, so the private directory was **empty** by the time the child
//! resumed.  Every drive-letter lookup then fell through the shadow
//! directory (`\??\`) to the *global* DOS device map — i.e. straight to
//! the real host volume.  The sandbox reported a device map it did not
//! actually have.
//!
//! These tests are hermetic: they need no WinFsp mount, no AgentHarborFS
//! daemon and no interpose shim.  They redirect an unused drive letter
//! to a plain temp directory and check that a real child process sees
//! it.

#![cfg(windows)]

use std::io::Write as _;

use ah_sandbox_windows::device_map_per_process::{
    self, DeviceMapLaunchPlan, read_drive_symlink_target, sandbox_device_map_directory,
};

/// A drive letter that is not currently mapped in this session.
fn find_unused_drive_letter() -> Option<char> {
    // Walk backwards from Y: — high letters are least likely to be
    // taken by real volumes or by a concurrent sandbox.
    for letter in "YXWVUTSRQPON".chars() {
        let root = format!("{letter}:\\");
        if std::fs::metadata(&root).is_err() {
            return Some(letter);
        }
    }
    None
}

fn unique_session_id(tag: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("devmaptest-{tag}-{}-{nanos}", std::process::id())
}

/// Spawn a child that stays alive long enough to be a valid target for
/// `NtSetInformationProcess(ProcessDeviceMap)`.
fn spawn_idle_child() -> std::process::Child {
    std::process::Command::new("ping")
        .args(["-n", "30", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn idle child")
}

/// **The core regression.**
///
/// After `apply_launch_device_map` returns, the drive-letter symbolic
/// link must still be *named* inside the private device-map directory —
/// otherwise the map redirects nothing.
///
/// Pre-fix behavior: `read_drive_symlink_target` fails with
/// `STATUS_OBJECT_NAME_NOT_FOUND` (0xC0000034) because
/// `replace_drive_symlink` closed the only handle to the link, and the
/// directory itself was unlinked when `apply_launch_device_map`'s
/// `Handle` was dropped on return.
#[test]
fn device_map_symlink_is_still_named_after_apply_returns() {
    let Some(letter) = find_unused_drive_letter() else {
        // `writeln!` to stdout rather than `eprintln!`: clippy.toml disallows
        // `std::io::_eprint` repo-wide (see specs/Public/Logging-Guidelines.md);
        // this mirrors the `[skip]` convention in
        // crates/agentharborfs-daemon/tests/windows_fd_open.rs.
        let _ = writeln!(
            std::io::stdout(),
            "[skip] no unused drive letter available on this host"
        );
        return;
    };
    let drive = format!("{letter}:");
    let directory =
        sandbox_device_map_directory(&unique_session_id("named")).expect("device map directory");
    let target = r"\Device\AgentHarborFsDeviceMapLifetimeProbe";

    let mut child = spawn_idle_child();
    let plan = DeviceMapLaunchPlan {
        editor_pid: child.id(),
        directory: directory.clone(),
        drive: drive.clone(),
        target: target.to_string(),
    };

    let (report, guard) =
        device_map_per_process::apply_launch_device_map(&plan).expect("apply device map");
    assert!(report.retargeted, "apply reported no retarget: {report:?}");

    let observed = read_drive_symlink_target(&directory, &drive).unwrap_or_else(|err| {
        let _ = child.kill();
        panic!(
            "INERT DEVICE MAP: `{drive}` is not present in the private device-map \
             directory `{directory}` after `apply_launch_device_map` returned: {err}.\n\
             NT named objects created without OBJ_PERMANENT are temporary — the object \
             manager unlinks their name as soon as the last handle closes.  The launcher \
             must keep the returned `DeviceMapHandles` alive for the child's lifetime; \
             a child whose device map is empty resolves every drive letter through the \
             shadow directory to the REAL host volume, which silently disables the \
             sandbox's drive-shaped branch layout (see \
             specs/Public/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md \
             § \"Drive-Shaped Branch Layout\")."
        )
    });
    assert_eq!(
        observed, target,
        "device-map symlink {drive} points at the wrong NT target"
    );

    // Second half: the guard is the *only* anchor, so dropping it must
    // reclaim the objects.  This is what makes handle-ownership safe to
    // use instead of OBJ_PERMANENT: nothing is left behind after the
    // child exits, not even if the launcher crashes.
    drop(guard);
    let after = read_drive_symlink_target(&directory, &drive);
    assert!(
        after.is_err(),
        "device-map objects LEAKED: `{drive}` in `{directory}` still resolves to {after:?} \
         after the guard was dropped"
    );

    let _ = child.kill();
    let _ = child.wait();
}

/// Two concurrent sandboxes must get two independent device maps.
///
/// Each sandbox names its private directory from its own session id, so
/// the drive symlinks never collide and dropping one sandbox's guard
/// leaves the other's map intact.
#[test]
fn concurrent_sandboxes_get_independent_device_maps() {
    let Some(letter) = find_unused_drive_letter() else {
        // `writeln!` to stdout rather than `eprintln!`: clippy.toml disallows
        // `std::io::_eprint` repo-wide (see specs/Public/Logging-Guidelines.md);
        // this mirrors the `[skip]` convention in
        // crates/agentharborfs-daemon/tests/windows_fd_open.rs.
        let _ = writeln!(
            std::io::stdout(),
            "[skip] no unused drive letter available on this host"
        );
        return;
    };
    let drive = format!("{letter}:");

    let dir_a = sandbox_device_map_directory(&unique_session_id("a")).expect("dir a");
    let dir_b = sandbox_device_map_directory(&unique_session_id("b")).expect("dir b");
    assert_ne!(dir_a, dir_b);

    let mut child_a = spawn_idle_child();
    let mut child_b = spawn_idle_child();

    let (_ra, guard_a) = device_map_per_process::apply_launch_device_map(&DeviceMapLaunchPlan {
        editor_pid: child_a.id(),
        directory: dir_a.clone(),
        drive: drive.clone(),
        target: r"\Device\AgentHarborFsProbeA".to_string(),
    })
    .expect("apply a");
    let (_rb, guard_b) = device_map_per_process::apply_launch_device_map(&DeviceMapLaunchPlan {
        editor_pid: child_b.id(),
        directory: dir_b.clone(),
        drive: drive.clone(),
        target: r"\Device\AgentHarborFsProbeB".to_string(),
    })
    .expect("apply b");

    assert_eq!(
        read_drive_symlink_target(&dir_a, &drive).expect("read a"),
        r"\Device\AgentHarborFsProbeA"
    );
    assert_eq!(
        read_drive_symlink_target(&dir_b, &drive).expect("read b"),
        r"\Device\AgentHarborFsProbeB"
    );

    // Tearing down sandbox A must not disturb sandbox B.
    drop(guard_a);
    assert!(read_drive_symlink_target(&dir_a, &drive).is_err());
    assert_eq!(
        read_drive_symlink_target(&dir_b, &drive).expect("read b after a torn down"),
        r"\Device\AgentHarborFsProbeB"
    );

    drop(guard_b);
    assert!(read_drive_symlink_target(&dir_b, &drive).is_err());

    let _ = child_a.kill();
    let _ = child_a.wait();
    let _ = child_b.kill();
    let _ = child_b.wait();
}

/// End-to-end: a process launched through the sandbox runner must
/// actually SEE the redirected drive.
///
/// This is the behavioral form of the regression above and needs no
/// AgentHarborFS plumbing: `Q:` is redirected to a plain temp directory that
/// contains `sentinel.txt`, and the child is asked to read it through
/// the redirected letter.  With an inert device map `Q:` does not exist
/// in the child at all and `cmd /c type` exits non-zero.
#[test]
fn launched_child_sees_the_redirected_drive() {
    let Some(letter) = find_unused_drive_letter() else {
        // `writeln!` to stdout rather than `eprintln!`: clippy.toml disallows
        // `std::io::_eprint` repo-wide (see specs/Public/Logging-Guidelines.md);
        // this mirrors the `[skip]` convention in
        // crates/agentharborfs-daemon/tests/windows_fd_open.rs.
        let _ = writeln!(
            std::io::stdout(),
            "[skip] no unused drive letter available on this host"
        );
        return;
    };
    let drive = format!("{letter}:");

    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(tmp.path().join("sentinel.txt"), b"DEVICE_MAP_LIVE\n").expect("write sentinel");

    let target = ah_sandbox_windows::nt_device_target_for_win32_path(tmp.path());
    assert!(
        target.starts_with(r"\Device\"),
        "expected a device-absolute NT target, got {target:?}"
    );

    let session_id = unique_session_id("e2e");
    let overlay = ah_sandbox_windows::WinFspOverlayDeviceMap {
        drives: vec![ah_sandbox_windows::WinFspOverlayDriveRedirect {
            drive: drive.clone(),
            overlay_target: target.clone(),
        }],
        session_id: session_id.clone(),
    };

    let comspec =
        std::env::var("COMSPEC").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".into());
    let command = vec![
        comspec,
        "/c".to_string(),
        "type".to_string(),
        format!("{drive}\\sentinel.txt"),
    ];
    let env: Vec<(String, String)> = std::env::vars().collect();

    let rc = ah_sandbox_windows::run_in_job_object_with_dlls_and_winfsp_overlay(
        &command,
        tmp.path(),
        &env,
        &[],
        Some(&overlay),
    )
    .expect("sandbox runner");

    assert_eq!(
        rc, 0,
        "the sandboxed child could not read `{drive}\\sentinel.txt`, so the per-process \
         device map was NOT in effect inside the child (redirect target was {target}).\n\
         An inert device map means the child resolves every drive letter through the \
         GLOBAL DOS namespace — i.e. it sees, and can write, the real host filesystem."
    );

    // The private directory must not survive the run.
    let dir = sandbox_device_map_directory(&session_id).expect("device map directory");
    assert!(
        read_drive_symlink_target(&dir, &drive).is_err(),
        "device-map objects LEAKED after the sandboxed child exited"
    );
}

/// `\??\` is resolved against the *calling* process's device map, so it
/// must not be used as the redirect target: inside the child it means
/// "our own private directory".  The launcher therefore pins targets to
/// the device-absolute form.
#[test]
fn device_targets_do_not_reenter_the_process_device_map() {
    let system_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
    let probe = std::path::PathBuf::from(format!("{system_drive}\\Windows"));
    let target = ah_sandbox_windows::nt_device_target_for_win32_path(&probe);
    assert!(
        target.starts_with(r"\Device\"),
        "expected `{}` to resolve to a \\Device\\… NT path, got {target:?}",
        probe.display()
    );
    assert!(
        !target.starts_with(r"\??\"),
        "device-map targets must not start with \\??\\ — that prefix re-enters the \
         child's own private device map and self-references when the workspace drive \
         and the mount drive are the same letter; got {target:?}"
    );
    assert!(
        target.to_ascii_lowercase().ends_with("\\windows"),
        "the drive-relative tail must be preserved verbatim; got {target:?}"
    );
}

// ───────────────────────────────────────────────────────────────────────
// Whole-process-tree coverage
// ───────────────────────────────────────────────────────────────────────
//
// The tests above prove the device map exists and that the process the
// launcher starts can see it. That is NOT the property a sandbox needs: a
// sandboxed workload is a process *tree* — a shell that runs compilers,
// linkers and git — and `NtSetInformationProcess(ProcessDeviceMap)` covers
// exactly one process.
//
//   "This is only used when the lookup is occurring within the same
//    process, no other process on the system see the new DosDevices map."
//     — James Forshaw, Google Project Zero, "Windows Drivers are Truely
//       Tricky", https://projectzero.google/2015/10/windows-drivers-are-truely-tricky.html
//
// So the redirection used to stop at the top-level child, and everything it
// ran resolved the workspace drive letter straight to the host volume. In
// WinFsp mode, where the device map IS the isolation mechanism
// (`specs/Public/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`
// §"Drive-Shaped Branch Layout"), that is a total isolation failure for the
// part of the tree that does the work.
//
// The fix has two halves, and these tests pin both:
//   1. the launcher publishes the private directory's NT path to the
//      sandbox via `ENV_DEVICE_MAP_DIRECTORY`;
//   2. every process in the sandbox binds that directory to ITSELF, which
//      the interpose shim does from its DLL entry point — before any of the
//      new process's own code runs, so it is race-free in a way that
//      re-binding from outside can never be.
//
// `ah-device-map-probe` performs step 2 with exactly the two calls the
// shim's ctor makes, and recurses to a requested process depth.

/// Probe exit code: this level could not read through the redirected drive.
const PROBE_EXIT_THIS_LEVEL_BLIND: i32 = 10;
/// Probe exit code: a level *below* this one could not.
const PROBE_EXIT_DESCENDANT_BLIND: i32 = 11;

/// How many process levels the coverage tests exercise. Three is the
/// smallest depth that distinguishes "the launcher's child" (level 0) from
/// "something the child ran" (level 1) from "something *that* ran"
/// (level 2) — i.e. it catches both a missing rebind and a rebind that only
/// works one level deep.
const PROBE_LEVELS: u32 = 3;

struct CoverageRun {
    exit_code: i32,
    log_path: std::path::PathBuf,
    log: String,
    drive: String,
}

/// Drive a `PROBE_LEVELS`-deep probe tree through the real sandbox runner
/// with a per-process device map installed, and return what each level saw.
///
/// `rebind` models the presence (`true`) or absence (`false`) of the
/// interpose shim's device-map bind in each descendant.
fn run_coverage_probe(tag: &str, rebind: bool) -> Option<CoverageRun> {
    let Some(letter) = find_unused_drive_letter() else {
        // `writeln!` to stdout rather than `eprintln!`: clippy.toml disallows
        // `std::io::_eprint` repo-wide (see specs/Public/Logging-Guidelines.md).
        let _ = writeln!(
            std::io::stdout(),
            "[skip] no unused drive letter available on this host"
        );
        return None;
    };
    let drive = format!("{letter}:");

    // The redirect target holds the sentinel. It is a plain temp directory,
    // so this test needs no WinFsp mount, no daemon and no shim.
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        tmp.path().join("sentinel.txt"),
        b"DEVICE_MAP_TREE_COVERAGE\n",
    )
    .expect("write sentinel");
    let target = ah_sandbox_windows::nt_device_target_for_win32_path(tmp.path());

    let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/ah-sandbox-windows");
    std::fs::create_dir_all(&log_dir).expect("create test log dir");
    let log_path = log_dir.join(format!(
        "device-map-tree-coverage-{tag}-{}-{}.log",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));

    let session_id = unique_session_id(tag);
    let overlay = ah_sandbox_windows::WinFspOverlayDeviceMap {
        drives: vec![ah_sandbox_windows::WinFspOverlayDriveRedirect {
            drive: drive.clone(),
            overlay_target: target.clone(),
        }],
        session_id,
    };

    let probe = std::path::PathBuf::from(env!("CARGO_BIN_EXE_ah-device-map-probe"));
    let mut command = vec![
        probe.display().to_string(),
        "--levels".to_string(),
        PROBE_LEVELS.to_string(),
        "--read".to_string(),
        format!("{drive}\\sentinel.txt"),
        "--log".to_string(),
        log_path.display().to_string(),
    ];
    if rebind {
        command.push("--rebind".to_string());
    }

    // The runner builds the child environment from `env_vars` alone — it
    // does NOT inherit — and a completely empty block makes `CreateProcessW`
    // fail with ERROR_INVALID_PARAMETER on some Windows versions. Keep the
    // set minimal so no unrelated host env leaks into the probe, and in
    // particular so `ENV_DEVICE_MAP_DIRECTORY` can only come from the
    // launcher.
    let env: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| {
            k.eq_ignore_ascii_case("PATH")
                || k.eq_ignore_ascii_case("SYSTEMROOT")
                || k.eq_ignore_ascii_case("SYSTEMDRIVE")
                || k.eq_ignore_ascii_case("ComSpec")
        })
        .collect();
    assert!(
        !env.iter().any(|(k, _)| k.eq_ignore_ascii_case(
            ah_sandbox_windows::device_map_per_process::ENV_DEVICE_MAP_DIRECTORY
        )),
        "the test harness environment must not carry {}, or the probe could \
         bind without the launcher having published anything",
        ah_sandbox_windows::device_map_per_process::ENV_DEVICE_MAP_DIRECTORY
    );

    let exit_code = ah_sandbox_windows::run_in_job_object_with_dlls_and_winfsp_overlay(
        &command,
        tmp.path(),
        &env,
        &[],
        Some(&overlay),
    )
    .unwrap_or_else(|err| {
        panic!(
            "sandbox runner failed to launch the device-map probe: {err}\n\
             (drive={drive}, target={target})"
        )
    });

    let log = std::fs::read_to_string(&log_path).unwrap_or_default();
    Some(CoverageRun {
        exit_code,
        log_path,
        log,
        drive,
    })
}

fn probe_level_visible(log: &str, level: u32) -> Option<bool> {
    log.lines()
        .find(|line| line.starts_with(&format!("level={level} ")))
        .map(|line| line.contains("visible=true"))
}

/// **Pins the OS premise the fix is built on.**
///
/// Without a per-process rebind, only the process the launcher bound sees
/// the redirected drive; every descendant resolves the letter through the
/// object manager's global-DOS fallback to the real host volume.
///
/// This asserts a Windows behaviour rather than our own code, deliberately:
/// the whole design of the shim-side rebind rests on it. If a future Windows
/// ever starts inheriting `ProcessDeviceMap`, this test goes red and tells
/// us the rebind can be simplified away — which is exactly the signal we
/// would want, rather than carrying the machinery forever on faith.
#[test]
fn per_process_device_map_does_not_reach_descendants_without_a_rebind() {
    let Some(run) = run_coverage_probe("norebind", false) else {
        return;
    };

    assert_eq!(
        probe_level_visible(&run.log, 0),
        Some(true),
        "the process the launcher bound must see {drive}\\sentinel.txt; if it \
         does not, the device map itself is broken and every other \
         conclusion from this log is void.\nlog={log} ({size} bytes)\n{body}",
        drive = run.drive,
        log = run.log_path.display(),
        size = run.log.len(),
        body = run.log
    );
    assert_eq!(
        probe_level_visible(&run.log, 1),
        Some(false),
        "a child of the bound process unexpectedly saw {drive}\\sentinel.txt. \
         That would mean ProcessDeviceMap is now inherited on this host, \
         contradicting the documented behaviour this design is built on. If \
         that is genuinely the case, the shim-side rebind in \
         `agentharborfs-interpose-shim::windows::bind_private_device_map` can \
         be removed — but confirm it before doing so.\nlog={log} ({size} bytes)\n{body}",
        drive = run.drive,
        log = run.log_path.display(),
        size = run.log.len(),
        body = run.log
    );
    assert_eq!(
        run.exit_code,
        PROBE_EXIT_DESCENDANT_BLIND,
        "expected the probe tree to report a blind DESCENDANT \
         ({PROBE_EXIT_DESCENDANT_BLIND}), not {actual}; \
         {PROBE_EXIT_THIS_LEVEL_BLIND} would mean even the bound process was \
         blind.\nlog={log} ({size} bytes)\n{body}",
        actual = run.exit_code,
        log = run.log_path.display(),
        size = run.log.len(),
        body = run.log
    );
}

/// **The regression test for the descendant-coverage fix.**
///
/// With each process binding the published device-map directory to itself —
/// the two calls the interpose shim's DLL entry point makes — every level of
/// the tree resolves the redirected drive.
///
/// Fails if EITHER half of the fix is removed:
/// * drop the launcher's `ENV_DEVICE_MAP_DIRECTORY` publication and the
///   probe logs `bind=no-AGENTHARBORFS_DEVICE_MAP_DIRECTORY`, so levels 1
///   and 2 are blind;
/// * drop the bind itself and levels 1 and 2 are blind for the reason the
///   preceding test pins.
#[test]
fn descendants_see_the_redirected_drive_after_rebinding() {
    let Some(run) = run_coverage_probe("rebind", true) else {
        return;
    };

    for level in 0..PROBE_LEVELS {
        assert_eq!(
            probe_level_visible(&run.log, level),
            Some(true),
            "process level {level} of {PROBE_LEVELS} could not read \
             {drive}\\sentinel.txt through the per-process device map. A \
             sandboxed workload is a process TREE; coverage that stops at the \
             top-level child leaves the compilers, linkers and git \
             invocations resolving the workspace drive to the HOST \
             volume.\nlog={log} ({size} bytes)\n{body}",
            drive = run.drive,
            log = run.log_path.display(),
            size = run.log.len(),
            body = run.log
        );
    }
    // EVERY level must have bound successfully, not merely "some level".
    //
    // A weaker "log contains bind=bound(" assertion passed while the
    // launcher published the `\??\…` form of the directory name, which the
    // top-level child — already bound by the launcher — could not resolve:
    // it reported `bind-failed(… 0xC0000034)` and only its descendants bound.
    // Coverage was still complete (that process was already bound), but the
    // shim logs an isolation-failure warning on a failed bind, so every
    // sandbox launch would have emitted a spurious one. Requiring all levels
    // to bind is what catches a name that does not mean the same thing in
    // every process.
    let bound_levels = run.log.lines().filter(|line| line.contains("bind=bound(")).count();
    assert_eq!(
        bound_levels,
        PROBE_LEVELS as usize,
        "only {bound_levels} of {PROBE_LEVELS} process levels bound the device \
         map. The published {var} must resolve identically in every process, \
         bound or not — i.e. it must be an absolute object-namespace path, \
         not a `\\??\\…` name, because the object manager rewrites `\\??` \
         against the READER's device map.\nlog={log} ({size} bytes)\n{body}",
        var = ah_sandbox_windows::device_map_per_process::ENV_DEVICE_MAP_DIRECTORY,
        log = run.log_path.display(),
        size = run.log.len(),
        body = run.log
    );
    assert_eq!(
        run.exit_code,
        0,
        "the probe tree reported incomplete device-map coverage (exit \
         {actual}).\nlog={log} ({size} bytes)\n{body}",
        actual = run.exit_code,
        log = run.log_path.display(),
        size = run.log.len(),
        body = run.log
    );
}

/// Lint-style meta-test, in the shape of
/// `e2e_cli_level_coverage_exists_for_each_inject_helper_test` in
/// `crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`.
///
/// `descendants_see_the_redirected_drive_after_rebinding` proves the
/// *mechanism* — that a process which binds the published directory to
/// itself gains coverage — using the probe binary. The remaining link in the
/// chain is that the thing which is actually injected into every sandboxed
/// process, the interpose shim, performs that bind, and performs it from the
/// DLL entry point rather than later (binding after the process has started
/// resolving paths would leave a window in which it reads the host volume).
///
/// That link cannot be exercised from a test process — the shim is a cdylib
/// that only ever runs under Detours injection — so it is checked at the
/// source level. Deleting the call from `init()` fails this test.
#[test]
fn interpose_shim_binds_the_device_map_in_its_dll_entry_point() {
    let shim = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../agentharborfs-interpose-shim/src/windows/mod.rs");
    let source = std::fs::read_to_string(&shim).unwrap_or_else(|err| {
        panic!(
            "cannot read the interpose shim at {}: {err}. This test pins the \
             shim device-map bind; if the file moved, update the path here \
             rather than dropping the check.",
            shim.display()
        )
    });

    // `init()` is the `#[ctor::ctor]` DllMain phase. Take everything from its
    // signature to the next top-level item so the call is proven to be inside
    // it, not merely somewhere in the file.
    let init_start = source
        .find("\npub fn init() {")
        .expect("the shim must expose a `pub fn init()` DllMain phase");
    let init_body = &source[init_start + 1..];
    let init_end = init_body.find("\n}\n").expect("unterminated `init()`");
    let init_body = &init_body[..init_end];

    assert!(
        init_body.contains("bind_private_device_map()"),
        "`agentharborfs-interpose-shim`'s `init()` (the DllMain phase) no \
         longer calls `bind_private_device_map()`.\n\n\
         Without it, `NtSetInformationProcess(ProcessDeviceMap)` covers only \
         the one process the launcher bound — the OS does not inherit it to \
         children (pinned by \
         `per_process_device_map_does_not_reach_descendants_without_a_rebind`). \
         Every process the sandboxed shell starts would resolve the workspace \
         drive letter to the HOST volume. In WinFsp mode the device map is \
         the isolation mechanism, so that is an isolation failure, not a \
         degradation.\n\n\
         It must stay in `init()` specifically: a DLL entry point runs before \
         the new process own code, which is what makes the bind race-free."
    );

    assert!(
        source.contains("ah_win_device_map::bind_current_process_to_device_map"),
        "the shim must bind via `ah_win_device_map`, the single shared \
         definition of the NT contract, so it cannot drift from the launcher \
         in `ah-sandbox-windows::device_map_per_process`"
    );
}

/// The launcher and the shim must agree on the environment-variable name;
/// they agree by both using one definition. Pin the cross-platform mirror to
/// the Windows one so the `cfg(not(windows))` copy cannot drift.
#[test]
fn env_device_map_directory_name_matches_the_shared_definition() {
    assert_eq!(
        ah_sandbox_windows::device_map_per_process::ENV_DEVICE_MAP_DIRECTORY,
        ah_win_device_map::ENV_DEVICE_MAP_DIRECTORY
    );
    assert_eq!(
        ah_win_device_map::ENV_DEVICE_MAP_DIRECTORY,
        "AGENTHARBORFS_DEVICE_MAP_DIRECTORY"
    );
}

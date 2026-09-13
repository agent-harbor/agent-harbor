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

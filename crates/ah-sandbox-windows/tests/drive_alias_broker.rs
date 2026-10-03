// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session's drive-alias broker (`ah_sandbox_windows::drive_alias_broker`,
//! `Local-Sandboxing-on-Windows.md` § 1.2 / § 5.8, Windows-Sandbox-Transparency
//! M5) against real NT objects: it owns each alias in the private directory
//! until the alias is removed or the broker is dropped, stacks definitions the
//! way `QueryDosDevice` reports them, refuses the launcher's own letters, and
//! serves only processes in the session's job.
//!
//! Hermetic: a private object directory of this test's own (never bound as
//! anyone's device map), free drive letters, no sandbox.

#![cfg(windows)]

use ah_sandbox_windows::device_map_per_process::{
    read_drive_symlink_target, read_drive_symlink_targets,
};
use ah_sandbox_windows::drive_alias_broker::DriveAliasBroker;
use ah_win_device_map::alias::{AliasRequest, DDD_RAW_TARGET_PATH, DDD_REMOVE_DEFINITION};
use std::io::{Read, Write};

fn unique_directory(tag: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        r"\??\ah-sandbox-aliastest-{tag}-{}-{nanos}",
        std::process::id()
    )
}

/// A plain job object (no kill-on-close, no limits) and its raw handle; it
/// is deliberately never closed, so assigning this test process to it can
/// never terminate the test.
fn plain_job() -> windows_sys::Win32::Foundation::HANDLE {
    // SAFETY: an anonymous job with default security.
    let job = unsafe {
        windows_sys::Win32::System::JobObjects::CreateJobObjectW(std::ptr::null(), std::ptr::null())
    };
    assert!(
        !job.is_null(),
        "CreateJobObjectW: {}",
        std::io::Error::last_os_error()
    );
    job
}

/// Start a broker on `directory` serving `job`.
fn start(
    directory: &str,
    reserved: &[&str],
    job: windows_sys::Win32::Foundation::HANDLE,
) -> DriveAliasBroker {
    // SAFETY: `job` comes from `plain_job`, which never closes it.
    unsafe { DriveAliasBroker::start(directory, reserved, job) }.expect("start broker")
}

fn define(letter: char, target: &str) -> AliasRequest {
    AliasRequest {
        flags: 0,
        letter,
        target: Some(target.to_string()),
        exclusive: false,
    }
}

fn remove(letter: char) -> AliasRequest {
    AliasRequest {
        flags: DDD_REMOVE_DEFINITION,
        letter,
        target: None,
        exclusive: false,
    }
}

#[test]
fn the_broker_owns_each_alias_until_it_is_removed_or_the_session_ends() {
    let directory = unique_directory("own");
    let broker = start(&directory, &["D:"], plain_job());

    // Defined: the letter names the NT form of its target, as
    // `DefineDosDevice` stores it.
    assert_eq!(broker.handle(&define('Q', r"C:\work\a")), 0);
    assert_eq!(
        read_drive_symlink_target(&directory, "Q:").expect("Q: defined"),
        r"\??\C:\work\a"
    );

    // Stacked: the newest is active, and the link lists every definition,
    // newest first — what `QueryDosDevice` reports for a stacked letter.
    assert_eq!(broker.handle(&define('Q', r"C:\work\b")), 0);
    assert_eq!(
        read_drive_symlink_target(&directory, "Q:").expect("Q: stacked"),
        r"\??\C:\work\b"
    );
    assert_eq!(
        read_drive_symlink_targets(&directory, "Q:").expect("Q: targets"),
        vec![r"\??\C:\work\b".to_string(), r"\??\C:\work\a".to_string()]
    );

    // Removing the newest reveals the older one; removing that removes the
    // name.
    assert_eq!(broker.handle(&remove('Q')), 0);
    assert_eq!(
        read_drive_symlink_target(&directory, "Q:").expect("Q: popped"),
        r"\??\C:\work\a"
    );
    assert_eq!(broker.handle(&remove('Q')), 0);
    assert!(
        read_drive_symlink_target(&directory, "Q:").is_err(),
        "Q: removed"
    );
    assert_eq!(broker.handle(&remove('Q')), 2, "nothing left to remove");

    // The launcher's own letter is never touched.
    assert_eq!(broker.handle(&define('D', r"C:\elsewhere")), 5);
    assert_eq!(broker.handle(&remove('D')), 5);

    // A raw target that cannot be expressed through the session's map.
    let raw = AliasRequest {
        flags: DDD_RAW_TARGET_PATH,
        letter: 'R',
        target: Some(r"\Device\HarddiskVolumeShadowCopy999\x".to_string()),
        exclusive: false,
    };
    assert_eq!(broker.handle(&raw), 5);
    assert!(read_drive_symlink_target(&directory, "R:").is_err());

    // Teardown removes what is left.
    assert_eq!(broker.handle(&define('P', r"C:\work\c")), 0);
    assert_eq!(broker.defined_letters(), vec!['P']);
    drop(broker);
    assert!(
        read_drive_symlink_target(&directory, "P:").is_err(),
        "an alias outlived its session"
    );
}

#[test]
fn an_exclusive_definition_fails_on_a_defined_letter() {
    let directory = unique_directory("excl");
    let broker = start(&directory, &[], plain_job());
    let exclusive = AliasRequest {
        flags: DDD_RAW_TARGET_PATH,
        letter: 'O',
        target: Some(r"\??\C:\work".to_string()),
        exclusive: true,
    };
    assert_eq!(broker.handle(&exclusive), 0);
    assert_eq!(broker.handle(&exclusive), 183, "ERROR_ALREADY_EXISTS");
    assert_eq!(
        read_drive_symlink_targets(&directory, "O:").expect("O: defined"),
        vec![r"\??\C:\work".to_string()]
    );
}

/// Send `request` over the broker's pipe, as the shim does; the reply code.
fn over_pipe(pipe: &str, request: &AliasRequest) -> u32 {
    let mut stream = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(pipe)
        .expect("connect to the broker pipe");
    stream.write_all(&request.encode()).expect("send");
    let mut reply = [0u8; 4];
    stream.read_exact(&mut reply).expect("reply");
    u32::from_le_bytes(reply)
}

#[test]
fn the_pipe_serves_only_processes_in_the_sessions_job() {
    let directory = unique_directory("pipe");
    let job = plain_job();
    let broker = start(&directory, &[], job);
    let request = define('N', r"C:\work");

    // This process is not in the session's job: refused, nothing defined.
    assert_eq!(over_pipe(broker.pipe_name(), &request), 5);
    assert!(read_drive_symlink_target(&directory, "N:").is_err());

    // Once it is, the same request is served.
    // SAFETY: assigns this process to a plain job that is never closed.
    let assigned = unsafe {
        windows_sys::Win32::System::JobObjects::AssignProcessToJobObject(
            job,
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
        )
    };
    assert_ne!(
        assigned,
        0,
        "AssignProcessToJobObject: {}",
        std::io::Error::last_os_error()
    );
    assert_eq!(over_pipe(broker.pipe_name(), &request), 0);
    assert_eq!(
        read_drive_symlink_target(&directory, "N:").expect("N: defined"),
        r"\??\C:\work"
    );
    // A malformed frame is answered, not fatal.
    let mut stream = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(broker.pipe_name())
        .expect("connect");
    stream.write_all(&[3, 0, 0, 0, b'x', b'y', b'z']).expect("send garbage");
    let mut reply = [0u8; 4];
    stream.read_exact(&mut reply).expect("reply");
    assert_eq!(u32::from_le_bytes(reply), 87, "ERROR_INVALID_PARAMETER");
    drop(stream);

    // Dropping the broker stops the server and removes the alias.
    let pipe = broker.pipe_name().to_string();
    drop(broker);
    assert!(read_drive_symlink_target(&directory, "N:").is_err());
    assert!(std::fs::OpenOptions::new().read(true).write(true).open(&pipe).is_err());
}

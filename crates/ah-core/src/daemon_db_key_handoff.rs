// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Handing the daemon's `daemon.sqlite` key to a child the daemon starts
//! (SDS3 decision 3c: only the daemon loads the key; a child it starts is
//! passed it). The key travels on a pipe whose read end only that child
//! inherits, under `ah_local_db::daemon_db_key::DAEMON_DB_KEY_FD_ENV`, never in
//! argv or the environment. The payload is `ah-local-db`'s
//! ([`ah_local_db::daemon_db_key::daemon_database_key_handoff_payload`]); the
//! descriptor plumbing lives here because it needs `libc`, which the
//! `ah-local-db` crate, also resolved by the platform workspace, does not take.

#[cfg(unix)]
use std::path::Path;

/// Hand this process's key for `database` to a child about to be spawned by
/// `command`: a pipe holding the key and the path, whose read end the child
/// inherits. Does nothing when this process holds no key for `database`.
///
/// The returned guard owns the parent's copy of the read end; drop it after
/// the spawn so the parent keeps no descriptor.
///
/// # Errors
///
/// The pipe cannot be created or written. The child must then not be
/// started: it would meet an encrypted file without a key.
#[cfg(unix)]
pub fn hand_daemon_database_key_to_child(
    command: &mut std::process::Command,
    database: &Path,
) -> std::io::Result<Option<ChildKeyHandoff>> {
    use std::io::Write as _;
    use std::os::fd::AsRawFd as _;

    let Some(payload) = ah_local_db::daemon_db_key::daemon_database_key_handoff_payload(database)
    else {
        return Ok(None);
    };
    let (reader, mut writer) = std::io::pipe()?;
    // The payload fits in the pipe buffer (32 bytes and a path), so the write
    // completes before the child exists.
    writer.write_all(&payload)?;
    drop(writer);
    // `std::io::pipe` opens both ends close-on-exec. The flag is cleared in
    // the child only, between fork and exec, so no other child the daemon
    // starts meanwhile inherits the descriptor. The parent closes its copy
    // when the guard drops.
    let fd = reader.as_raw_fd();
    // SAFETY: the closure runs in the forked child before exec and calls only
    // `fcntl`, which is async-signal-safe.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(command, move || {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.env(
        ah_local_db::daemon_db_key::DAEMON_DB_KEY_FD_ENV,
        fd.to_string(),
    );
    Ok(Some(ChildKeyHandoff { _reader: reader }))
}

/// The parent's copy of a handoff pipe's read end
/// ([`hand_daemon_database_key_to_child`]); drop it after the spawn.
#[cfg(unix)]
#[derive(Debug)]
pub struct ChildKeyHandoff {
    _reader: std::io::PipeReader,
}

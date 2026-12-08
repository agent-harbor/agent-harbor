// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What `ah server key-custody` needs to run the broker
//! (`specs/Interactive-Login-Requests.md` APR-AREQ14, APR-AREQ15): the start
//! time polkit identifies a process by, a read key kept across restarts in the
//! broker's state directory, and the served user's uid.

use std::io;
use std::path::Path;

use crate::key::{READ_KEY_LEN, ReadKey};

/// The start time of `/proc/<pid>/stat`'s line: field 22, counted after the
/// command name, which is parenthesized and may hold spaces and parentheses
/// of its own ([proc_pid_stat(5)](https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html)).
pub fn parse_start_time(stat: &str) -> Option<u64> {
    let after_comm = &stat[stat.rfind(')')? + 1..];
    // Fields 3, 4, … follow the command name; the start time is field 22.
    after_comm.split_whitespace().nth(22 - 3)?.parse().ok()
}

/// Process `pid`'s start time, as polkit identifies a `unix-process`.
pub fn process_start_time(pid: i32) -> io::Result<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
    parse_start_time(&stat).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("/proc/{pid}/stat is malformed"),
        )
    })
}

/// The broker's read key at `path`: read when it exists, otherwise generated
/// and written `0600`. A file of the wrong length is an error rather than a
/// reason to make a new key.
pub fn load_or_create_read_key(path: &Path) -> io::Result<ReadKey> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    match std::fs::read(path) {
        Ok(bytes) => {
            let bytes = zeroize::Zeroizing::new(bytes);
            let key: [u8; READ_KEY_LEN] = bytes.as_slice().try_into().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{} is not a {READ_KEY_LEN}-byte read key", path.display()),
                )
            })?;
            Ok(ReadKey::from_bytes(key))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let key = ReadKey::generate().map_err(|error| io::Error::other(error.to_string()))?;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)?;
            file.write_all(key.expose_for_storage())?;
            file.sync_all()?;
            Ok(key)
        }
        Err(error) => Err(error),
    }
}

/// The uid of user `name`.
pub fn uid_of(name: &str) -> io::Result<u32> {
    let c_name = std::ffi::CString::new(name)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a user name has no NUL"))?;
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: every pointer is valid for the call, and `buffer` outlives it.
    let code = unsafe {
        libc::getpwnam_r(
            c_name.as_ptr(),
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut found,
        )
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code));
    }
    if found.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("no user named {name}"),
        ));
    }
    Ok(entry.pw_uid)
}

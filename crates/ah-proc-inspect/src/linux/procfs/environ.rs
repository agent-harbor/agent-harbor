// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A process's initial environment: `/proc/<pid>/environ`.
//!
//! The file holds the NUL-separated strings `execve` gave the process, which
//! is the Linux half of the OS-level process association the crash-recovery
//! sweep uses (`specs/Agent-Anti-Halting.md` § "Cleanup Safety Guarantees"
//! item 3; the macOS half is `KERN_PROCARGS2`). A variable the process later
//! set with `setenv` is not here and one it unset still is — exactly the
//! property the sweep needs, because `AH_SESSION_ID` is inherited at `execve`
//! and a process cannot shed the tag by editing its own copy.
//!
//! Only the named variable's value is ever returned, and nothing here logs
//! any of the block: a process's environment routinely carries credentials.
//! The kernel serves `environ` only to a reader that may `ptrace` the
//! process, so another user's is a permission error rather than data.

use crate::error::InspectError;

/// The most bytes of `environ` that are read. The kernel caps the block at
/// `MAX_ARG_STRLEN * MAX_ARG_STRINGS` and the file is read with ordinary
/// reads, so a bound keeps one unreadable process from costing the sweep
/// unbounded memory.
const MAX_ENVIRON_BYTES: u64 = 4 * 1024 * 1024;

/// The value `pid`'s initial environment gives `key`, or `None` when it
/// carries no such variable.
///
/// # Errors
///
/// [`InspectError::ProcessNotFound`] when the process is gone,
/// [`InspectError::PermissionDenied`] when the kernel will not show this
/// reader its environment.
pub fn process_env_var(pid: u32, key: &str) -> Result<Option<String>, InspectError> {
    super::validate_pid(pid)?;
    let path = super::proc_path(pid, "environ");
    let path = std::path::Path::new(&path);
    let bytes = read_bounded(path).map_err(|error| super::map_io_error(pid, path, error))?;
    Ok(find_env_var(&bytes, key))
}

/// Read at most [`MAX_ENVIRON_BYTES`] of `path`. `/proc` files report size 0,
/// so the bound is applied to the read itself rather than to a stat.
fn read_bounded(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;

    let mut file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.by_ref().take(MAX_ENVIRON_BYTES).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The first `key=…` entry of a NUL-separated environment block.
///
/// The first match wins, which is what `getenv` in the process itself would
/// see. A trailing entry the read was cut off inside is ignored rather than
/// reported as a truncated value: a sweep that acted on half a session id
/// could signal the wrong session's processes.
fn find_env_var(block: &[u8], key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    let mut rest = block;
    while let Some(end) = rest.iter().position(|&byte| byte == 0) {
        let (entry, after) = rest.split_at(end);
        rest = after.get(1..).unwrap_or(&[]);
        if let Some(value) = String::from_utf8_lossy(entry).strip_prefix(&prefix) {
            return Some(value.to_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_named_variable_is_read_and_nothing_else_is() {
        let block = b"PATH=/usr/bin\0AH_SESSION_ID=ses_x\0SECRET=shh\0";
        assert_eq!(
            find_env_var(block, "AH_SESSION_ID"),
            Some("ses_x".to_string())
        );
        assert_eq!(find_env_var(block, "AH_PROCESS_COOKIE"), None);
        // A value may contain `=`; only the first one separates.
        assert_eq!(
            find_env_var(b"AH_SESSION_ID=a=b\0", "AH_SESSION_ID"),
            Some("a=b".to_string())
        );
    }

    /// An entry the read was cut off inside is not a value: it has no
    /// terminator, so the walk stops without reporting it.
    #[test]
    fn a_truncated_trailing_entry_is_not_reported() {
        assert_eq!(
            find_env_var(b"PATH=/usr/bin\0AH_SESSION_ID=ses_tru", "AH_SESSION_ID"),
            None
        );
    }

    /// The real process: a child's own variable, read back through `/proc`.
    #[test]
    fn a_live_process_s_own_variable_is_read_from_proc() {
        let key = "AH_ENVIRON_PROBE";
        let value = format!("probe-{}", std::process::id());
        let Ok(mut child) =
            std::process::Command::new("/bin/sleep").arg("30").env(key, &value).spawn()
        else {
            return;
        };
        let pid = child.id();
        let read = process_env_var(pid, key);
        let absent = process_env_var(pid, "AH_ENVIRON_ABSENT");
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(read.expect("read the child's environment"), Some(value));
        assert_eq!(absent.expect("read the child's environment"), None);
    }
}

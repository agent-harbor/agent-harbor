// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A process's argument vector: `sysctl(CTL_KERN, KERN_PROCARGS2, pid)`.
//!
//! The kernel returns the top of the target's initial stack:
//!
//! ```text
//! int argc | exec_path \0 | \0 padding | argv[0] \0 ... argv[argc-1] \0 | envp...
//! ```
//!
//! Only `argv` is decoded. The environment that follows is deliberately
//! never parsed: it routinely carries credentials, and nothing in the
//! anti-halting diagnosis needs it.
//!
//! Where `argv` starts is computed, not searched for. XNU stores the
//! executable path as `executable_path=<path>\0` and pads that string to an
//! 8-byte boundary before `argv[0]`; `KERN_PROCARGS2` hands back the path
//! without the 16-byte prefix, so `argv[0]` starts at the path's start plus
//! its length with the NUL, rounded up to a multiple of 8 (`exec_add_user_string`
//! / `exec_copyout_strings` in XNU's `bsd/kern/kern_exec.c`). Skipping NUL
//! bytes instead — the common shortcut — also swallows empty leading
//! arguments (`argv[0] == ""` is legal), and every argument swallowed shifts
//! the read one string into the **environment**. A padding gap that is not
//! all NUL means the layout is not the one described here, and the buffer is
//! refused rather than guessed at.
//!
//! The buffer must be `KERN_ARGMAX` bytes: given less, XNU copies the
//! *last* bytes of the argument area rather than failing, which silently
//! drops `argc` and the executable path.
//!
//! Reference: `sysctl_procargsx` in XNU
//! <https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/kern_sysctl.c>.

use std::sync::OnceLock;

use super::{c_pid, errno, map_errno};
use crate::error::InspectError;

/// `KERN_ARGMAX`, read once (1 MiB on current macOS).
fn arg_max() -> usize {
    static ARG_MAX: OnceLock<usize> = OnceLock::new();
    *ARG_MAX.get_or_init(|| {
        let mut value: libc::c_int = 0;
        let mut size = std::mem::size_of::<libc::c_int>();
        let mut name = [libc::CTL_KERN, libc::KERN_ARGMAX];
        // SAFETY: `name` holds 2 integers; `value` is valid for `size` bytes.
        let rc = unsafe {
            libc::sysctl(
                name.as_mut_ptr(),
                2,
                (&mut value as *mut libc::c_int).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        match usize::try_from(value) {
            Ok(max) if rc == 0 && max > 0 => max,
            _ => 1 << 20,
        }
    })
}

/// The boundary XNU pads the executable path to before `argv[0]`.
const ARGV_ALIGNMENT: usize = 8;

/// Decode the `argv` part of a `KERN_PROCARGS2` buffer.
pub(crate) fn parse_procargs2(buffer: &[u8]) -> Result<Vec<String>, InspectError> {
    let argc_bytes: [u8; 4] = buffer
        .get(..4)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| InspectError::parse("KERN_PROCARGS2 buffer shorter than argc"))?;
    let argc = usize::try_from(i32::from_ne_bytes(argc_bytes))
        .map_err(|_| InspectError::parse("KERN_PROCARGS2 argc is negative"))?;
    let rest = &buffer[4..];
    // Skip the executable path and the padding that aligns argv (see the
    // module documentation): never by skipping NULs, which would also skip
    // empty arguments and read the environment in their place.
    let Some(path_end) = rest.iter().position(|&b| b == 0) else {
        // The path itself was cut off: there is no argv to read.
        return Ok(Vec::new());
    };
    let Some(argv_start) = (path_end + 1).checked_next_multiple_of(ARGV_ALIGNMENT) else {
        return Err(InspectError::parse(
            "KERN_PROCARGS2 executable path too long",
        ));
    };
    let Some(padding) = rest.get(path_end..argv_start) else {
        // Truncated inside the padding: no argument was returned.
        return Ok(Vec::new());
    };
    if padding.iter().any(|&b| b != 0) {
        return Err(InspectError::parse(
            "KERN_PROCARGS2 padding after the executable path is not NUL; refusing to guess \
             where argv starts",
        ));
    }
    let mut cursor = argv_start;
    let mut args = Vec::with_capacity(argc.min(1024));
    for _ in 0..argc {
        if cursor >= rest.len() {
            break;
        }
        let end = rest[cursor..]
            .iter()
            .position(|&b| b == 0)
            .map_or(rest.len(), |offset| cursor + offset);
        args.push(String::from_utf8_lossy(&rest[cursor..end]).into_owned());
        cursor = end + 1;
    }
    Ok(args)
}

/// The argument vector `pid` was started with.
///
/// # Errors
///
/// [`InspectError::PermissionDenied`] for another user's process (XNU only
/// serves `KERN_PROCARGS2` to the same uid or root),
/// [`InspectError::ProcessNotFound`] when it is gone.
pub fn process_args(pid: u32) -> Result<Vec<String>, InspectError> {
    let cpid = c_pid(pid)?;
    let mut buffer = vec![0u8; arg_max()];
    let mut size = buffer.len();
    let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, cpid];
    // SAFETY: `name` holds 3 integers; the buffer is valid for `size` bytes,
    // which the kernel updates to what it wrote.
    let rc = unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            3,
            buffer.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        // XNU answers EINVAL for a process it will not describe to this
        // caller (another user's, or a zombie whose arguments are gone).
        let code = errno();
        return Err(match code {
            libc::EINVAL if super::process_exists(pid) => InspectError::PermissionDenied(format!(
                "KERN_PROCARGS2 for pid {pid}: arguments are only readable for the caller's uid"
            )),
            libc::EINVAL => InspectError::ProcessNotFound(pid),
            other => map_errno(pid, other, "KERN_PROCARGS2"),
        });
    }
    buffer.truncate(size);
    parse_procargs2(&buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A buffer laid out as XNU lays it out: the path padded with NULs to the
    /// next 8-byte boundary after its terminator.
    fn buffer(argc: i32, exec: &str, args: &[&str], env: &[&str]) -> Vec<u8> {
        let mut out = argc.to_ne_bytes().to_vec();
        out.extend_from_slice(exec.as_bytes());
        let padded = (exec.len() + 1).next_multiple_of(ARGV_ALIGNMENT);
        out.resize(4 + padded, 0);
        for arg in args.iter().chain(env) {
            out.extend_from_slice(arg.as_bytes());
            out.push(0);
        }
        out
    }

    #[test]
    fn argv_is_decoded_and_the_environment_is_left_alone() {
        let raw = buffer(
            2,
            "/bin/sleep",
            &["sleep", "30"],
            &["GITHUB_TOKEN=ghp_secret"],
        );
        let args = parse_procargs2(&raw).expect("parse");
        assert_eq!(args, vec!["sleep".to_string(), "30".to_string()]);
    }

    /// Empty arguments are arguments: an empty `argv[0]` (legal, and what a
    /// process can choose to show) must neither be skipped nor let the
    /// environment be read in its place. The bytes are the ones XNU returned
    /// for `/bin/sleep` started with argv `["", "30"]`.
    #[test]
    fn empty_arguments_do_not_shift_the_read_into_the_environment() {
        let mut raw = 2i32.to_ne_bytes().to_vec();
        raw.extend_from_slice(b"/bin/sleep\0\0\0\0\0\0\0");
        raw.extend_from_slice(b"30\0AH_SECRET=ghp_leak_me\0OTHER=x\0\0\0\0");
        assert_eq!(
            parse_procargs2(&raw).expect("parse"),
            vec![String::new(), "30".to_string()]
        );

        for exec in [
            "/b",
            "/bin/sleep",
            "/a/path/of/exactly/31/bytes/xyz",
            "/usr/bin/x",
        ] {
            let raw = buffer(3, exec, &["", "", "arg"], &["TOKEN=ghp_secret"]);
            let args = parse_procargs2(&raw).expect("parse");
            assert_eq!(
                args,
                vec![String::new(), String::new(), "arg".to_string()],
                "{exec}"
            );
        }
    }

    /// Bytes where the padding should be mean an unknown layout: refused,
    /// never guessed at.
    #[test]
    fn a_layout_without_padding_is_refused() {
        let mut raw = 1i32.to_ne_bytes().to_vec();
        raw.extend_from_slice(b"/bin/sleep\0sleep\0SECRET=x\0");
        assert!(matches!(
            parse_procargs2(&raw),
            Err(InspectError::ParseError(_))
        ));
    }

    #[test]
    fn a_short_buffer_is_a_parse_error() {
        assert!(matches!(
            parse_procargs2(&[1, 0]),
            Err(InspectError::ParseError(_))
        ));
    }

    #[test]
    fn a_truncated_argv_returns_what_is_there() {
        let mut raw = 3i32.to_ne_bytes().to_vec();
        raw.extend_from_slice(b"/bin/x\0\0a\0b");
        assert_eq!(
            parse_procargs2(&raw).expect("parse"),
            vec!["a".to_string(), "b".to_string()]
        );
    }
}

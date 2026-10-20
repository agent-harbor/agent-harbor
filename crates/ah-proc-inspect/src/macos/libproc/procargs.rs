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
//! `argv` is decoded by [`parse_procargs2`]. The environment that follows it
//! is read only by [`process_env_var`], and only one named variable's value
//! is ever returned: a process's environment routinely carries credentials,
//! so nothing here hands a caller the whole block, and nothing here logs any
//! of it. The one caller is the crash-recovery sweep, which asks whether a
//! reparented process carries `AH_SESSION_ID=<the crashed session>`
//! (`specs/Agent-Anti-Halting.md` § "Cleanup Safety Guarantees" item 3).
//!
//! Finding the environment needs the **same** arithmetic as finding `argv`,
//! and then some: the environment strings begin after exactly `argc`
//! NUL-terminated strings from `argv[0]`. Counting NUL bytes instead of
//! strings is the defect this module already documents for `argv` — an empty
//! argument is an argument — and there it shifted the read one string *into*
//! the environment. Here the same slip would shift the read one string *out*
//! of it and read the last argument as a variable, so the string walk is
//! shared ([`walk_strings`]) rather than written twice.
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

/// Where `argv[0]` starts inside a `KERN_PROCARGS2` buffer, and how many
/// arguments follow: everything both readers need before they diverge.
///
/// `Ok(None)` means the buffer was cut off before `argv` began (the kernel
/// returned the path alone), which is not an error — there is simply nothing
/// to read. The returned offset is relative to the start of `buffer`.
fn argv_region(buffer: &[u8]) -> Result<Option<(usize, usize)>, InspectError> {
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
        return Ok(None);
    };
    let Some(argv_start) = (path_end + 1).checked_next_multiple_of(ARGV_ALIGNMENT) else {
        return Err(InspectError::parse(
            "KERN_PROCARGS2 executable path too long",
        ));
    };
    let Some(padding) = rest.get(path_end..argv_start) else {
        // Truncated inside the padding: no argument was returned.
        return Ok(None);
    };
    if padding.iter().any(|&b| b != 0) {
        return Err(InspectError::parse(
            "KERN_PROCARGS2 padding after the executable path is not NUL; refusing to guess \
             where argv starts",
        ));
    }
    Ok(Some((4 + argv_start, argc)))
}

/// Walk `count` NUL-terminated strings from `from`, handing each to `visit`,
/// and return where the walk stopped. A string the buffer cuts off ends the
/// walk (it is handed over as far as it goes, then the walk stops), so the
/// caller can tell "all `count` were there" from "the buffer ran out" by
/// comparing the returned offset with the buffer's length.
fn walk_strings(buffer: &[u8], from: usize, count: usize, mut visit: impl FnMut(&[u8])) -> usize {
    let mut cursor = from;
    for _ in 0..count {
        if cursor >= buffer.len() {
            break;
        }
        let end = buffer[cursor..]
            .iter()
            .position(|&b| b == 0)
            .map_or(buffer.len(), |offset| cursor + offset);
        visit(&buffer[cursor..end]);
        cursor = end + 1;
    }
    cursor
}

/// Decode the `argv` part of a `KERN_PROCARGS2` buffer.
pub(crate) fn parse_procargs2(buffer: &[u8]) -> Result<Vec<String>, InspectError> {
    let Some((argv_start, argc)) = argv_region(buffer)? else {
        return Ok(Vec::new());
    };
    let mut args = Vec::with_capacity(argc.min(1024));
    walk_strings(buffer, argv_start, argc, |arg| {
        args.push(String::from_utf8_lossy(arg).into_owned());
    });
    Ok(args)
}

/// The value of the environment variable `key` in a `KERN_PROCARGS2` buffer,
/// or `None` when the process does not carry it (or the kernel truncated the
/// buffer before it).
///
/// Only `key`'s value is returned, and the first match wins — which is what
/// `getenv` in the process itself would see.
///
/// Note that this is the process's **initial** environment, the one `execve`
/// gave it: a variable the process later set with `setenv` is not here, and
/// one it unset still is. That is exactly the property the crash-recovery
/// sweep needs, because `AH_SESSION_ID` is inherited at `execve` and a
/// process cannot shed the tag by editing its own copy of it.
pub(crate) fn parse_procargs2_env(
    buffer: &[u8],
    key: &str,
) -> Result<Option<String>, InspectError> {
    let Some((argv_start, argc)) = argv_region(buffer)? else {
        return Ok(None);
    };
    // The environment begins where the argument vector ends — after exactly
    // `argc` strings, counted, never after a run of NUL bytes.
    let env_start = walk_strings(buffer, argv_start, argc, |_| {});
    if env_start >= buffer.len() {
        return Ok(None);
    }
    let prefix = format!("{key}=");
    let mut found = None;
    // Past the environment XNU appends the "apple" strings (`executable_path=`,
    // `ptr_munge=`, …). They are only reached if `key` matched nothing before
    // them, and none of them can collide with a caller's variable name that is
    // not one of theirs; the first match still wins, as `getenv` would.
    walk_strings(buffer, env_start, usize::MAX, |entry| {
        if found.is_some() {
            return;
        }
        let text = String::from_utf8_lossy(entry);
        if let Some(value) = text.strip_prefix(&prefix) {
            found = Some(value.to_owned());
        }
    });
    Ok(found)
}

/// Read `pid`'s `KERN_PROCARGS2` block.
///
/// # Errors
///
/// [`InspectError::PermissionDenied`] for another user's process (XNU only
/// serves `KERN_PROCARGS2` to the same uid or root),
/// [`InspectError::ProcessNotFound`] when it is gone.
fn procargs2(pid: u32) -> Result<Vec<u8>, InspectError> {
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
    Ok(buffer)
}

/// The argument vector `pid` was started with.
///
/// # Errors
///
/// See [`procargs2`].
pub fn process_args(pid: u32) -> Result<Vec<String>, InspectError> {
    parse_procargs2(&procargs2(pid)?)
}

/// The value `pid`'s **initial** environment gives `key`, or `None` when it
/// carries no such variable.
///
/// Nothing but `key`'s value is returned, and nothing is logged: see the
/// module documentation.
///
/// # On macOS this answers only for the calling process
///
/// `Ok(None)` here does **not** mean "that process has no such variable"
/// unless `pid` is this process. macOS serves another process's `argv` to any
/// same-uid reader but withholds its environment from every reader but the
/// process itself, and it does so by serving a buffer with no environment in
/// it rather than by refusing: measured on Darwin 25.5.0, a spawned
/// `/bin/sleep` answers `Ok(None)` for `PATH`, which it certainly inherited.
///
/// So a caller that asks this about another process cannot distinguish "not
/// tagged" from "cannot be read", and on macOS it always gets the former. The
/// module's named caller -- the crash-recovery sweep that asks whether a
/// reparented process carries `AH_SESSION_ID` -- therefore matches nothing at
/// all on macOS. That consequence is recorded, with both affected call sites
/// in `ah-background-proc`, in
/// issues/2026-10-20-macos-withholds-another-process-environment.org; it is a
/// policy question for that crate, not something this function can fix.
///
/// # Errors
///
/// See [`procargs2`].
pub fn process_env_var(pid: u32, key: &str) -> Result<Option<String>, InspectError> {
    parse_procargs2_env(&procargs2(pid)?, key)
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

    /// The environment begins after exactly `argc` strings — not after a run
    /// of NUL bytes. Both slips are checked: an empty trailing argument must
    /// not make the last argument read as a variable, and an empty leading
    /// one must not make a variable read as an argument.
    #[test]
    fn the_environment_begins_after_exactly_argc_strings() {
        let raw = buffer(
            2,
            "/bin/sleep",
            &["sleep", "30"],
            &["AH_SESSION_ID=ses_x", "GITHUB_TOKEN=ghp_secret"],
        );
        assert_eq!(
            parse_procargs2_env(&raw, "AH_SESSION_ID").expect("parse"),
            Some("ses_x".to_string())
        );
        assert_eq!(
            parse_procargs2_env(&raw, "AH_PROCESS_COOKIE").expect("parse"),
            None
        );

        // An empty trailing argument: counting NULs would stop one string
        // early and read "" as the first environment entry, missing the tag.
        let raw = buffer(2, "/bin/sleep", &["sleep", ""], &["AH_SESSION_ID=ses_y"]);
        assert_eq!(
            parse_procargs2_env(&raw, "AH_SESSION_ID").expect("parse"),
            Some("ses_y".to_string())
        );

        // An empty leading argument: the argv walk must consume it, or the
        // environment read starts one string early, inside argv.
        let raw = buffer(
            2,
            "/bin/sleep",
            &["", "AH_SESSION_ID=not-an-environment-entry"],
            &["AH_SESSION_ID=ses_z"],
        );
        assert_eq!(
            parse_procargs2_env(&raw, "AH_SESSION_ID").expect("parse"),
            Some("ses_z".to_string()),
            "an argument that looks like the variable is not the variable"
        );
    }

    /// A variable the buffer was truncated before is simply absent, and a
    /// value containing `=` keeps every byte after the first one.
    #[test]
    fn a_truncated_or_unusual_environment_is_read_without_guessing() {
        let mut raw = 1i32.to_ne_bytes().to_vec();
        raw.extend_from_slice(b"/bin/x\0\0arg\0AH_SESSION");
        assert_eq!(
            parse_procargs2_env(&raw, "AH_SESSION_ID").expect("parse"),
            None
        );

        let raw = buffer(1, "/bin/x", &["x"], &["AH_SESSION_ID=a=b=c"]);
        assert_eq!(
            parse_procargs2_env(&raw, "AH_SESSION_ID").expect("parse"),
            Some("a=b=c".to_string())
        );
    }

    /// The real process: this test binary's own environment, read back
    /// through the kernel rather than from a hand-built buffer, so the
    /// `KERN_PROCARGS2` layout assumptions are checked against XNU itself.
    ///
    /// It has to be THIS process, and that is a platform fact rather than a
    /// convenience. macOS serves another process's `argv` to any same-uid
    /// reader but withholds its ENVIRONMENT from every reader but the process
    /// itself: measured on Darwin 25.5.0, a spawned `/bin/sleep` answers
    /// `Ok(None)` for its own marker variable *and* for `PATH`, which it
    /// certainly inherited -- a successful read of a buffer that carries no
    /// environment at all, not an error. The earlier form of this test
    /// spawned such a child and asserted its marker came back, so it could
    /// never pass on any macOS; a ten-second poll does not change the answer.
    /// See issues/2026-10-20-macos-withholds-another-process-environment.org.
    #[test]
    fn a_live_process_s_own_variable_is_read_from_the_kernel() {
        // The kernel's copy is the environment this process was EXEC'd with,
        // so compare it against a variable nothing here has rewritten rather
        // than against one this test sets.
        let expected = std::env::var("PATH").expect("the test runner exports PATH");
        assert_eq!(
            process_env_var(std::process::id(), "PATH")
                .expect("read this process's own environment"),
            Some(expected),
            "the kernel's copy of PATH must agree with this process's own view of it"
        );
        assert_eq!(
            process_env_var(std::process::id(), "AH_PROCARGS2_ENV_ABSENT")
                .expect("read this process's own environment"),
            None,
            "a variable that is not in the environment reads as absent, not as an error"
        );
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

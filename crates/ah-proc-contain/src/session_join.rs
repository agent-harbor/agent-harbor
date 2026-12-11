// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The private re-exec mode through which a session's root joins its session
//! cgroup before it executes anything (Agent Session Supervision §4 step 6,
//! §5; milestone M4).
//!
//! The runner starts its agent through a PTY layer (portable-pty) that forks
//! and executes the child itself and takes no `pre_exec` hook, so the child
//! cannot be moved into the session cgroup between `fork` and `exec` the way
//! [`crate::linux::SessionContainer::spawn_owned`] moves its own children.
//! Instead the PTY child is this executable in this mode:
//!
//! ```text
//! <this executable> __ah-join-session-cgroup <session cgroup>/cgroup.procs <program> <args...>
//! ```
//!
//! It writes `0` to the session cgroup's `cgroup.procs`, which moves the
//! writing process (cgroup v2,
//! <https://docs.kernel.org/admin-guide/cgroup-v2.html#core-interface-files>),
//! and then `execvp`s the program in place: the PID and the start time stay
//! those of the PTY child, so the root the runner adopts
//! ([`crate::linux::SessionContainer::adopt_spawned_root`]) is the agent's
//! process, and everything it forks is born in the session cgroup.
//!
//! **It fails closed.** When the write fails, the program is never executed:
//! the mode names the cgroup on the terminal and exits with
//! [`JOIN_FAILED_EXIT`]. A session that claims a session cgroup never runs
//! outside it.
//!
//! The mode is handled at the very start of `main`, before any runtime thread
//! exists ([`run_if_requested`]), as [`crate::command_supervisor`]'s is.

use std::ffi::OsString;
use std::io::{self, Write as _};
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::Command;

/// The private re-exec argument.
pub const ARGUMENT: &str = "__ah-join-session-cgroup";

/// The exit status when the session cgroup cannot be joined (POSIX's "found
/// but cannot be executed", which is what the session's command then is).
pub const JOIN_FAILED_EXIT: i32 = 126;

/// The command line that starts `program` with `args` in the session cgroup
/// whose `cgroup.procs` is `procs`: this executable in [`ARGUMENT`] mode.
///
/// # Errors
///
/// This executable or `procs` cannot be named as UTF-8 (the PTY layer takes
/// strings).
pub fn wrap(program: &str, args: &[String], procs: &Path) -> io::Result<(String, Vec<String>)> {
    let executable = crate::command_supervisor::executable()?
        .into_os_string()
        .into_string()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "executable path is not UTF-8"))?;
    let procs = procs.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the session cgroup path is not UTF-8",
        )
    })?;
    let mut wrapped = Vec::with_capacity(args.len() + 3);
    wrapped.push(ARGUMENT.to_owned());
    wrapped.push(procs.to_owned());
    wrapped.push(program.to_owned());
    wrapped.extend(args.iter().cloned());
    Ok((executable, wrapped))
}

/// When this process was started in [`ARGUMENT`] mode, join the session
/// cgroup and execute the command; return only on failure, with the exit
/// status the caller must exit with. `None` when the mode was not requested.
///
/// Call it first thing in `main`, before any thread is started.
#[must_use]
pub fn run_if_requested() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new(ARGUMENT)) {
        return None;
    }
    let rest: Vec<OsString> = args.collect();
    Some(join_and_exec(&rest))
}

/// Join `rest[0]` (a `cgroup.procs`), then execute `rest[1..]`; the exit
/// status on failure.
fn join_and_exec(rest: &[OsString]) -> i32 {
    let (Some(procs), Some(program)) = (rest.first(), rest.get(1)) else {
        report(format_args!(
            "ah: {ARGUMENT} needs a cgroup.procs path and a command"
        ));
        return JOIN_FAILED_EXIT;
    };
    joined_then(Path::new(procs), || {
        let error = Command::new(program).args(&rest[2..]).exec();
        report(format_args!(
            "ah: cannot run {}: {error}",
            program.to_string_lossy()
        ));
        if error.kind() == io::ErrorKind::NotFound {
            127
        } else {
            126
        }
    })
}

/// Join the cgroup of `procs`, then run `start` (which executes the command
/// and returns only on failure); [`JOIN_FAILED_EXIT`] without running it when
/// the join fails.
fn joined_then(procs: &Path, start: impl FnOnce() -> i32) -> i32 {
    if let Err(error) = join(procs) {
        report(format_args!(
            "ah: cannot join the session cgroup {}: {error}; the command was not started",
            procs.display()
        ));
        return JOIN_FAILED_EXIT;
    }
    start()
}

/// Move this process into the cgroup whose `cgroup.procs` is `procs`.
fn join(procs: &Path) -> io::Result<()> {
    let mut file = std::fs::OpenOptions::new().write(true).open(procs)?;
    file.write_all(b"0")
}

/// One line on stderr, which is the session's terminal: this mode has no
/// logger.
fn report(message: std::fmt::Arguments<'_>) {
    let _ = writeln!(io::stderr().lock(), "{message}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wrapped_command_names_the_cgroup_then_the_command() {
        let (executable, args) = wrap(
            "claude",
            &["--x".to_owned(), "y z".to_owned()],
            Path::new("/sys/fs/cgroup/a/agent/cgroup.procs"),
        )
        .expect("wrap");
        assert!(!executable.is_empty());
        assert_eq!(
            args,
            [
                ARGUMENT,
                "/sys/fs/cgroup/a/agent/cgroup.procs",
                "claude",
                "--x",
                "y z"
            ]
        );
    }

    /// The mode never starts the command when the join fails. The start is
    /// a closure here (not a mock of anything): the real one replaces the
    /// process image, which a test cannot survive to observe.
    #[test]
    fn a_failed_join_starts_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("no-such-cgroup").join("cgroup.procs");
        let mut started = false;
        let status = joined_then(&missing, || {
            started = true;
            0
        });
        assert_eq!(status, JOIN_FAILED_EXIT);
        assert!(!started, "the command was started although the join failed");
    }

    /// Without its argument the mode is not entered: this test binary was
    /// not started in it.
    #[test]
    fn without_its_argument_the_mode_is_not_entered() {
        assert_eq!(run_if_requested(), None);
    }

    /// A request that names no cgroup, or no command, or a cgroup that cannot
    /// be joined, fails closed with [`JOIN_FAILED_EXIT`] and runs nothing.
    /// The command named is a program that does not exist, so that a join
    /// wrongly taken for done shows as its own status (127) instead of
    /// replacing this test process.
    #[test]
    fn an_incomplete_or_unjoinable_request_fails_closed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("no-such-cgroup").join("cgroup.procs");
        let program = dir.path().join("no-such-program");
        let requests = [
            vec![],
            vec![missing.clone().into_os_string()],
            vec![missing.into_os_string(), program.into_os_string()],
        ];
        for rest in requests {
            assert_eq!(join_and_exec(&rest), JOIN_FAILED_EXIT, "{rest:?}");
        }
    }
}

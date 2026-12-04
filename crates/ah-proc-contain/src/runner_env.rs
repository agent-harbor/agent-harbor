// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How a runner started as a transient systemd user service gets its
//! environment (`specs/Live-Upgrades.md` § Who starts the runner, rule 2).
//!
//! A unit's environment cannot be set on the `systemd-run` command line
//! (`--setenv`, the `Environment=` property): a unit's properties are readable
//! by every process of the user through `systemctl --user show`, and the
//! launch environment holds tokens. So the launcher writes the environment to
//! a file in the session's run directory, created `0600` and exclusively
//! (`O_EXCL`), as NUL-separated `NAME=value` entries (the format of
//! `/proc/<pid>/environ`, so any value fits, a line break included), and the
//! unit's program is this executable in a private re-exec mode:
//!
//! ```text
//! <ah> __ah-runner-environment <file> <program> <args...>
//! ```
//!
//! The mode reads the file, deletes it, and executes the program in place with
//! exactly that environment plus the variables the service manager set for the
//! unit (`INVOCATION_ID`, `JOURNAL_STREAM`, …). The PID stays the unit's main
//! process, so the runner the manager reports is the process that runs the
//! agent. It is handled at the very start of `main`, before any thread exists
//! ([`run_if_requested`]), as [`crate::session_join`]'s mode is.
//!
//! **It fails closed.** A file that cannot be read, or that is not a regular
//! file of this user readable only by it, starts nothing: the runner would
//! otherwise run with the service manager's environment instead of the
//! launch's.

use std::ffi::{OsStr, OsString};
use std::io::{self, Read as _, Write as _};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::Command;

/// The private re-exec argument.
pub const ARGUMENT: &str = "__ah-runner-environment";

/// The exit status when the environment file cannot be taken (POSIX's "found
/// but cannot be executed", which is what the runner then is).
pub const ENVIRONMENT_FAILED_EXIT: i32 = 126;

/// The largest environment file the mode reads. An environment the kernel
/// accepts for `execve` is far smaller (`ARG_MAX`, shared with the arguments).
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// The variables the service manager sets for each unit it starts
/// (<https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html#Environment%20Variables%20Set%20or%20Propagated%20by%20the%20Service%20Manager>).
///
/// A process hosted in a unit holds its own unit's. A launcher hosted in a
/// unit leaves its own out of what it hands a new unit, and the new unit's
/// program keeps the ones the manager set for it: otherwise they would name
/// the launcher's invocation, journal stream and notification socket.
pub const SERVICE_MANAGER_UNIT_VARIABLES: &[&str] = &[
    "INVOCATION_ID",
    "JOURNAL_STREAM",
    "SYSTEMD_EXEC_PID",
    "MANAGERPID",
    "NOTIFY_SOCKET",
    "WATCHDOG_PID",
    "WATCHDOG_USEC",
    "LISTEN_PID",
    "LISTEN_FDS",
    "LISTEN_FDNAMES",
    "MEMORY_PRESSURE_WATCH",
    "MEMORY_PRESSURE_WRITE",
];

/// Whether `name` is one of [`SERVICE_MANAGER_UNIT_VARIABLES`].
#[must_use]
pub fn is_service_manager_unit_variable(name: &OsStr) -> bool {
    SERVICE_MANAGER_UNIT_VARIABLES
        .iter()
        .any(|variable| name == OsStr::new(variable))
}

/// Whether `name` can be the name of an environment variable: not empty, and
/// holding neither `=` (which ends a name in an `environ` entry) nor NUL.
#[must_use]
pub fn is_environment_name(name: &OsStr) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty() && !bytes.contains(&b'=') && !bytes.contains(&0)
}

/// Write `env` to `path` as NUL-separated `NAME=value` entries, creating the
/// file exclusively (`O_EXCL`) with mode `0600`.
///
/// An entry whose name cannot be an environment variable name
/// ([`is_environment_name`]), or whose value holds a NUL (which no environment
/// can carry), is left out; the names left out are returned, so the caller
/// logs them by name, never with their values.
///
/// # Errors
///
/// The file exists already, cannot be created, or cannot be written; a file
/// written only in part is removed, since it still holds secrets.
pub fn write_file(path: &Path, env: &[(OsString, OsString)]) -> io::Result<Vec<OsString>> {
    let mut body = Vec::new();
    let mut left_out = Vec::new();
    for (name, value) in env {
        if !is_environment_name(name) || value.as_bytes().contains(&0) {
            left_out.push(name.clone());
            continue;
        }
        body.extend_from_slice(name.as_bytes());
        body.push(b'=');
        body.extend_from_slice(value.as_bytes());
        body.push(0);
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    if let Err(error) = file.write_all(&body).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(error);
    }
    Ok(left_out)
}

/// The entries of an environment file: each `NAME=value`, split at the first
/// `=`. An entry with no `=` or an empty name is skipped and its text up to
/// the first `=` (none: the whole entry) is returned among the skipped names.
fn parse(body: &[u8]) -> (Vec<(OsString, OsString)>, Vec<OsString>) {
    let mut entries = Vec::new();
    let mut skipped = Vec::new();
    for entry in body.split(|byte| *byte == 0).filter(|entry| !entry.is_empty()) {
        match entry.iter().position(|byte| *byte == b'=') {
            Some(at) if at > 0 => entries.push((
                OsString::from_vec(entry[..at].to_vec()),
                OsString::from_vec(entry[at + 1..].to_vec()),
            )),
            _ => skipped.push(OsString::from_vec(entry.to_vec())),
        }
    }
    (entries, skipped)
}

/// The arguments that start `program` with `args` under the environment in
/// `file`: `[ARGUMENT, file, program, args...]`, to follow the path of an
/// executable that handles [`ARGUMENT`] (an `ah` of this build) in `main`.
#[must_use]
pub fn wrap(file: &Path, program: &OsStr, args: &[OsString]) -> Vec<OsString> {
    let mut wrapped = Vec::with_capacity(args.len() + 3);
    wrapped.push(OsString::from(ARGUMENT));
    wrapped.push(file.as_os_str().to_os_string());
    wrapped.push(program.to_os_string());
    wrapped.extend(args.iter().cloned());
    wrapped
}

/// `argument` as the service manager must be given it to run it unchanged:
/// it expands `$NAME` and `${NAME}` in a unit's command line from the unit's
/// environment, and `$$` is its escape for one `$`
/// (<https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html#Command%20lines>).
/// Unescaped, an argument such as a prompt naming `$HOME` reached the program
/// expanded, and a shell's `$$` reached it as `$` (systemd 260, 2026-11-25).
/// `systemd-run` sets the command over D-Bus, so `%` specifiers are not
/// expanded and need no escape.
#[must_use]
pub fn escape_unit_argument(argument: &OsStr) -> OsString {
    let bytes = argument.as_bytes();
    if !bytes.contains(&b'$') {
        return argument.to_os_string();
    }
    let mut escaped = Vec::with_capacity(bytes.len() + 4);
    for &byte in bytes {
        if byte == b'$' {
            escaped.push(b'$');
        }
        escaped.push(byte);
    }
    OsString::from_vec(escaped)
}

/// Whether a systemd user manager answers for this user, so a transient
/// service can be started through it (`systemctl --user show-environment`
/// succeeds). Always false off Linux.
#[must_use]
pub fn user_manager_reachable() -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    Command::new("systemctl")
        .args(["--user", "show-environment"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// When this process was started in [`ARGUMENT`] mode, take the environment
/// file and execute the command under it; return only on failure, with the
/// exit status the caller must exit with. `None` when the mode was not
/// requested.
///
/// Call it first thing in `main`, before any thread is started.
#[must_use]
pub fn run_if_requested() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(OsStr::new(ARGUMENT)) {
        return None;
    }
    let rest: Vec<OsString> = args.collect();
    Some(take_and_exec(&rest))
}

/// Take the environment in `rest[0]`, then execute `rest[1..]`; the exit
/// status on failure.
fn take_and_exec(rest: &[OsString]) -> i32 {
    let (Some(file), Some(program)) = (rest.first(), rest.get(1)) else {
        report(format_args!(
            "ah: {ARGUMENT} needs an environment file and a command"
        ));
        return ENVIRONMENT_FAILED_EXIT;
    };
    let environment = match take(Path::new(file)) {
        Ok(environment) => environment,
        Err(error) => {
            report(format_args!(
                "ah: cannot take the runner's environment from {}: {error}; the runner was not \
                 started",
                Path::new(file).display()
            ));
            return ENVIRONMENT_FAILED_EXIT;
        }
    };
    let error = Command::new(program).args(&rest[2..]).env_clear().envs(environment).exec();
    report(format_args!(
        "ah: cannot run {}: {error}",
        program.to_string_lossy()
    ));
    if error.kind() == io::ErrorKind::NotFound {
        127
    } else {
        ENVIRONMENT_FAILED_EXIT
    }
}

/// Read and delete the environment file at `path`, and return the environment
/// the runner starts with: the service manager's variables for this unit,
/// then the file's entries. Each entry the file holds that cannot be an
/// environment variable is reported by name.
fn take(path: &Path) -> io::Result<Vec<(OsString, OsString)>> {
    let body = read_private(path)?;
    // Deleted before anything starts, whatever its content: it holds secrets.
    std::fs::remove_file(path)?;
    let (entries, skipped) = parse(&body);
    for name in skipped {
        let name = String::from_utf8_lossy(name.as_bytes());
        let name = name.split('=').next().unwrap_or_default();
        report(format_args!(
            "ah: the runner's environment file holds an entry that is not NAME=value \
             (`{name}`); it is left out"
        ));
    }
    let mut environment: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(name, _)| is_service_manager_unit_variable(name))
        .collect();
    environment
        .extend(entries.into_iter().filter(|(name, _)| !is_service_manager_unit_variable(name)));
    Ok(environment)
}

/// The content of `path`, which must be a regular file (not a link) owned by
/// this user and readable by nobody else.
fn read_private(path: &Path) -> io::Result<Vec<u8>> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    // SAFETY: `geteuid` has no preconditions.
    let uid = unsafe { libc::geteuid() };
    if meta.uid() != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the file is not this user's",
        ));
    }
    if meta.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the file is readable by other users",
        ));
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the file is larger than any environment",
        ));
    }
    // Bounded by the descriptor too, not only by the size `fstat` saw: the
    // file may still be growing.
    let mut body = Vec::new();
    io::Read::by_ref(&mut file).take(MAX_FILE_BYTES + 1).read_to_end(&mut body)?;
    if body.len() as u64 > MAX_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the file is larger than any environment",
        ));
    }
    Ok(body)
}

/// One line on stderr, which is the unit's log: this mode has no logger.
fn report(message: std::fmt::Arguments<'_>) {
    let _ = writeln!(io::stderr().lock(), "{message}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn os(text: &str) -> OsString {
        OsString::from(text)
    }

    /// Any value travels unchanged, a line break and non-UTF-8 bytes
    /// included; a name that cannot be a variable's, and a value with a NUL,
    /// are left out and named.
    #[test]
    fn the_file_carries_any_value_and_names_what_it_leaves_out() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("runner.env");
        let binary = OsString::from_vec(vec![0xff, b'x', 0xfe]);
        let env = vec![
            (os("PLAIN"), os("value")),
            (os("MULTI"), os("line one\nline two\r\n")),
            (os("EQUALS"), os("a=b=c")),
            (os("BINARY"), binary.clone()),
            (os("EMPTY"), os("")),
            (os("BAD=NAME"), os("secret-1")),
            (os(""), os("secret-2")),
            (os("NUL"), OsString::from_vec(b"a\0b".to_vec())),
        ];
        let left_out = write_file(&path, &env).expect("write");
        assert_eq!(left_out, [os("BAD=NAME"), os(""), os("NUL")]);
        let meta = std::fs::metadata(&path).expect("metadata");
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let body = std::fs::read(&path).expect("read");
        assert!(!body.windows(8).any(|window| window == b"secret-1"));
        let (entries, skipped) = parse(&body);
        assert!(skipped.is_empty());
        assert_eq!(
            entries,
            [
                (os("PLAIN"), os("value")),
                (os("MULTI"), os("line one\nline two\r\n")),
                (os("EQUALS"), os("a=b=c")),
                (os("BINARY"), binary),
                (os("EMPTY"), os("")),
            ]
        );
    }

    /// The file is created exclusively: one that exists already (another
    /// launch's, or one planted) is neither reused nor overwritten.
    #[test]
    fn an_existing_file_is_never_reused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("runner.env");
        std::fs::write(&path, b"PLANTED=1\0").expect("plant");
        let error = write_file(&path, &[(os("A"), os("1"))]).expect_err("exclusive");
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).expect("read"), b"PLANTED=1\0");
    }

    /// Taking the file deletes it and yields its entries; a file others may
    /// read, or a link, is refused unread and left for the launcher to remove.
    #[test]
    fn taking_the_file_deletes_it_and_refuses_one_others_may_read() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("runner.env");
        write_file(&path, &[(os("TAKEN"), os("yes\nreally"))]).expect("write");
        let environment = take(&path).expect("take");
        assert!(!path.exists(), "the file is deleted once read");
        assert!(environment.contains(&(os("TAKEN"), os("yes\nreally"))));

        std::fs::write(&path, b"OPEN=1\0").expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        let error = take(&path).expect_err("refused");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(path.exists(), "a refused file is not deleted by the runner");

        let link = dir.path().join("link.env");
        std::os::unix::fs::symlink(&path, &link).expect("symlink");
        assert!(take(&link).is_err(), "a link is not followed");
    }

    /// The service manager's own variables are never taken from the file:
    /// the file comes from a launcher hosted in another unit.
    #[test]
    fn the_unit_variables_come_from_the_manager_not_the_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("runner.env");
        write_file(
            &path,
            &[
                (os("INVOCATION_ID"), os("the-launchers")),
                (os("KEPT"), os("1")),
            ],
        )
        .expect("write");
        let environment = take(&path).expect("take");
        assert!(!environment.contains(&(os("INVOCATION_ID"), os("the-launchers"))));
        assert!(environment.contains(&(os("KEPT"), os("1"))));
    }

    #[test]
    fn the_wrapped_command_names_the_file_then_the_command() {
        let wrapped = wrap(
            Path::new("/run/user/1/ah/runners/ah-runner-s-1.env"),
            OsStr::new("/bin/ah"),
            &[os("agent"), os("record")],
        );
        assert_eq!(
            wrapped,
            [
                os(ARGUMENT),
                os("/run/user/1/ah/runners/ah-runner-s-1.env"),
                os("/bin/ah"),
                os("agent"),
                os("record"),
            ]
        );
    }

    #[test]
    fn a_dollar_is_escaped_for_the_service_manager() {
        assert_eq!(escape_unit_argument(OsStr::new("plain")), os("plain"));
        assert_eq!(
            escape_unit_argument(OsStr::new("$HOME $$")),
            os("$$HOME $$$$")
        );
    }
}

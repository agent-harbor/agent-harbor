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

/// How long the probe of [`user_manager_sees`] may take as a whole. A user
/// manager that does not answer within it is treated as one that does not
/// see the caller's files: the caller then keeps the runner as its child.
pub const USER_MANAGER_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

/// Whether a transient service the user manager starts finds `dir` and
/// `program` at the paths this process knows them by. `Err` says why not.
///
/// The user manager starts a unit in its own mount namespace, not in its
/// caller's. A caller hosted in a sandboxed system service (`PrivateTmp=`,
/// `ProtectHome=tmpfs`, a CI runner's service, …) sees a different
/// filesystem: a runner started as a unit of its own then fails before it
/// runs, because the run directory its output goes to, or the `ah` it
/// executes, is not there (`status=209/STDOUT`, `200/CHDIR`, `203/EXEC`;
/// <https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html#Process%20Exit%20Codes>).
/// The mount namespaces cannot be compared directly: the user manager's
/// `/proc/<pid>/ns/mnt` is not readable by its user. So this asks the
/// manager itself: it starts a probe service whose working directory is
/// `dir` and which tests that `program` exists, and waits for it. The manager
/// fails the probe at `chdir` when `dir` is not in its view, and `test`
/// fails when `program` is not.
///
/// The probe is bounded twice ([`USER_MANAGER_PROBE_TIMEOUT`]): the unit
/// carries `RuntimeMaxSec=`, so the manager ends it by itself, and this
/// process waits for `systemd-run` no longer than the bound. When the bound
/// passes, it kills `systemd-run`, stops the probe unit by name and returns
/// `Err`, so a caller that falls back on `Err` never waits on a manager that
/// does not answer.
///
/// Linux only; `Err` elsewhere.
pub fn user_manager_sees(dir: &Path, program: &Path) -> Result<(), String> {
    if !cfg!(target_os = "linux") {
        return Err("a systemd user manager exists only on Linux".to_string());
    }
    probe_with(
        OsStr::new("systemd-run"),
        OsStr::new("systemctl"),
        dir,
        program,
        USER_MANAGER_PROBE_TIMEOUT,
    )
}

/// [`user_manager_sees`] with the two programs it runs and its bound given,
/// so a test can stand in for the user manager.
fn probe_with(
    systemd_run: &OsStr,
    systemctl: &OsStr,
    dir: &Path,
    program: &Path,
    timeout: std::time::Duration,
) -> Result<(), String> {
    use std::process::Stdio;
    use std::time::Instant;
    // `%` starts a unit specifier in WorkingDirectory=
    // (<https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html#Specifiers>).
    let mut working_directory = b"--property=WorkingDirectory=".to_vec();
    for &byte in dir.as_os_str().as_bytes() {
        if byte == b'%' {
            working_directory.push(b'%');
        }
        working_directory.push(byte);
    }
    let working_directory = OsString::from_vec(working_directory);
    // A name of its own, so that a probe this process gave up on can be
    // stopped by name.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.subsec_nanos());
    let unit = format!("ah-runner-probe-{}-{nanos}", std::process::id());
    // Whole seconds, at least one: the unit's own bound.
    let runtime_max = format!("--property=RuntimeMaxSec={}", timeout.as_secs().max(1));
    let mut child = Command::new(systemd_run)
        .args(["--user", "--wait", "--quiet", "--collect"])
        .arg(format!("--unit={unit}"))
        .arg("--property=Type=exec")
        .arg(runtime_max)
        .arg(working_directory)
        .args(["--", "test", "-e"])
        .arg(escape_unit_argument(program.as_os_str()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("`systemd-run --user` cannot be run: {error}"))?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            outcome => {
                // Out of time, or the wait itself failed: kill the client,
                // stop the probe unit, and refuse.
                let _ = child.kill();
                let _ = child.wait();
                let _ = Command::new(systemctl)
                    .args(["--user", "stop", "--no-block"])
                    .arg(format!("{unit}.service"))
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                return Err(match outcome {
                    Err(error) => {
                        format!("the probe service {unit} could not be waited for: {error}")
                    }
                    _ => format!(
                        "the probe service {unit} did not finish within {} s; it was stopped",
                        timeout.as_secs_f64()
                    ),
                });
            }
        }
    };
    if status.success() {
        return Ok(());
    }
    // The client has exited, so its stderr is complete and reading it cannot
    // block.
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = pipe.read_to_string(&mut stderr);
    }
    let stderr = stderr.trim();
    Err(format!(
        "a probe service of the user manager did not find {} and {} ({}{}{})",
        dir.display(),
        program.display(),
        status,
        if stderr.is_empty() { "" } else { ": " },
        stderr
    ))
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

    /// The size bound on the file is above any environment `execve` accepts,
    /// so an environment a runner could be started with is never refused for
    /// its size. Linux takes at most 3/4 of `_STK_LIM` (6 MiB) of argument
    /// and environment strings, each at most `MAX_ARG_STRLEN` (128 KiB) with
    /// its NUL
    /// (<https://github.com/torvalds/linux/blob/master/fs/exec.c>,
    /// `bprm_stack_limits`; `include/uapi/linux/binfmts.h`): so 48 such
    /// entries.
    #[test]
    fn an_environment_as_large_as_exec_accepts_is_taken() {
        const LARGEST_STRING: usize = 128 * 1024;
        const ENTRIES: usize = 48;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("runner.env");
        // `Vnn=` and the NUL take five bytes of each entry.
        let value = "v".repeat(LARGEST_STRING - 5);
        let env: Vec<(OsString, OsString)> =
            (0..ENTRIES).map(|n| (os(&format!("V{n:02}")), os(&value))).collect();
        write_file(&path, &env).expect("write");
        assert_eq!(
            std::fs::metadata(&path).expect("metadata").len(),
            (6 * 1024 * 1024) as u64,
            "the file holds the largest environment execve takes"
        );
        let environment = take(&path).expect("an environment execve accepts is taken");
        for (name, value) in &env {
            assert!(
                environment.iter().any(|(n, v)| n == name && v == value),
                "{name:?} was not taken"
            );
        }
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

    /// A stand-in `systemd-run` (and `systemctl`, which records what it was
    /// asked) in a directory of its own. `body` is the stand-in's shell body.
    fn stand_in(dir: &Path, body: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let run = dir.join("systemd-run");
        let ctl = dir.join("systemctl");
        let calls = dir.join("systemctl.calls");
        std::fs::write(&run, format!("#!/bin/sh\n{body}\n")).expect("stand-in systemd-run");
        std::fs::write(
            &ctl,
            format!("#!/bin/sh\necho \"$*\" >>'{}'\n", calls.display()),
        )
        .expect("stand-in systemctl");
        for file in [&run, &ctl] {
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755))
                .expect("executable");
        }
        (run, ctl)
    }

    /// What the probe asks the manager for: a named unit, bounded by
    /// `RuntimeMaxSec=`, in the directory, testing the program. A manager
    /// that answers success is a manager that sees both.
    #[test]
    fn the_probe_asks_for_a_bounded_unit_and_accepts_its_success() {
        let dir = tempfile::tempdir().expect("tempdir");
        let args = dir.path().join("args");
        let (run, ctl) = stand_in(
            dir.path(),
            &format!("printf '%s\\n' \"$@\" >'{}'", args.display()),
        );
        let program = dir.path().join("ah%x");
        probe_with(
            run.as_os_str(),
            ctl.as_os_str(),
            dir.path(),
            &program,
            std::time::Duration::from_secs(5),
        )
        .expect("a probe that succeeds");
        let args = std::fs::read_to_string(&args).expect("args");
        let args: Vec<&str> = args.lines().collect();
        assert!(
            args.contains(&"--wait") && args.contains(&"--user"),
            "{args:?}"
        );
        assert!(
            args.iter().any(|a| a.starts_with("--unit=ah-runner-probe-")),
            "{args:?}"
        );
        assert!(args.contains(&"--property=RuntimeMaxSec=5"), "{args:?}");
        let working = format!("--property=WorkingDirectory={}", dir.path().display());
        assert!(args.contains(&working.as_str()), "{args:?}");
        assert_eq!(
            args[args.len() - 3..],
            ["test", "-e", program.to_str().unwrap()]
        );
    }

    /// A manager that cannot start the probe in the directory (what a daemon's
    /// private /tmp is to it: `200/CHDIR`) is a refusal, with its message.
    #[test]
    fn a_failed_probe_is_a_refusal() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (run, ctl) = stand_in(dir.path(), "echo 'Job failed: CHDIR' >&2; exit 1");
        let refused = probe_with(
            run.as_os_str(),
            ctl.as_os_str(),
            dir.path(),
            &dir.path().join("ah"),
            std::time::Duration::from_secs(5),
        )
        .expect_err("a probe that fails");
        assert!(
            refused.contains("did not find") && refused.contains("CHDIR"),
            "{refused}"
        );
    }

    /// A manager that does not answer is a refusal within the bound, and the
    /// probe unit is stopped by the name it was started under.
    #[test]
    fn a_probe_that_does_not_answer_is_refused_in_time_and_its_unit_stopped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (run, ctl) = stand_in(dir.path(), "exec sleep 30");
        let started = std::time::Instant::now();
        let refused = probe_with(
            run.as_os_str(),
            ctl.as_os_str(),
            dir.path(),
            &dir.path().join("ah"),
            std::time::Duration::from_millis(300),
        )
        .expect_err("a probe that hangs");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        assert!(refused.contains("did not finish"), "{refused}");
        let calls = std::fs::read_to_string(dir.path().join("systemctl.calls")).expect("calls");
        assert!(
            calls.starts_with("--user stop --no-block ah-runner-probe-")
                && calls.trim_end().ends_with(".service"),
            "{calls}"
        );
    }

    /// No `systemd-run` at all is a refusal, not a panic.
    #[test]
    fn a_missing_systemd_run_is_a_refusal() {
        let dir = tempfile::tempdir().expect("tempdir");
        let refused = probe_with(
            dir.path().join("absent").as_os_str(),
            OsStr::new("true"),
            dir.path(),
            &dir.path().join("ah"),
            std::time::Duration::from_secs(1),
        )
        .expect_err("no systemd-run");
        assert!(refused.contains("cannot be run"), "{refused}");
    }

    /// The mode runs only when this process was started with [`ARGUMENT`]
    /// first; a test binary never is.
    #[test]
    fn without_its_argument_the_mode_is_not_entered() {
        assert_eq!(run_if_requested(), None);
    }

    /// The mode fails closed with [`ENVIRONMENT_FAILED_EXIT`] when it is not
    /// given a file and a command, or when the file cannot be taken: it then
    /// starts nothing. (The command named here does not exist, so not even a
    /// mode that wrongly took the file could replace this test process.)
    #[test]
    fn a_runner_whose_environment_cannot_be_taken_is_not_started() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("missing-environment");
        let program = dir.path().join("no-such-program");
        assert_eq!(take_and_exec(&[]), ENVIRONMENT_FAILED_EXIT);
        assert_eq!(
            take_and_exec(&[missing.clone().into_os_string()]),
            ENVIRONMENT_FAILED_EXIT,
            "a file but no command"
        );
        assert_eq!(
            take_and_exec(&[missing.into_os_string(), program.into_os_string()]),
            ENVIRONMENT_FAILED_EXIT,
            "a file that does not exist"
        );
    }

    /// Runs only as the child of the test below. It writes the stand-in
    /// `systemctl` it is given — here, where no other test forks while the
    /// script is open for writing, which would make it busy to `execve`
    /// (`ETXTBSY`) — and prints what [`user_manager_reachable`] answers with
    /// the `PATH` this process was started with.
    #[cfg(target_os = "linux")]
    #[test]
    fn user_manager_reachable_helper() {
        let Some(stand_in) = std::env::var_os("AH_USER_MANAGER_STAND_IN") else {
            return;
        };
        let exit = std::env::var("AH_USER_MANAGER_EXIT").expect("the stand-in's exit code");
        let stand_in = std::path::PathBuf::from(stand_in);
        std::fs::write(
            &stand_in,
            format!("#!/bin/sh\n[ \"$*\" = '--user show-environment' ] || exit 9\nexit {exit}\n"),
        )
        .expect("stand-in systemctl");
        std::fs::set_permissions(&stand_in, std::fs::Permissions::from_mode(0o755))
            .expect("executable");
        let answer = format!("reachable={}\n", user_manager_reachable());
        io::Write::write_all(&mut io::stdout(), answer.as_bytes()).expect("print");
    }

    /// A user manager is reachable exactly when `systemctl --user
    /// show-environment` succeeds: a stand-in `systemctl` first on `PATH`
    /// succeeds, then fails. `PATH` is changed only for a child test process,
    /// since every test thread here shares this process's.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(process_state)]
    fn the_user_manager_is_reachable_exactly_when_systemctl_answers() {
        use ah_process_output::ReliableOutput as _;
        for (exit, expected) in [(0, "reachable=true"), (1, "reachable=false")] {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = std::env::join_paths(std::iter::once(dir.path().to_path_buf()).chain(
                std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
            ))
            .expect("PATH");
            let output = Command::new(std::env::current_exe().expect("this test binary"))
                .args([
                    "--exact",
                    "runner_env::tests::user_manager_reachable_helper",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env("AH_USER_MANAGER_STAND_IN", dir.path().join("systemctl"))
                .env("AH_USER_MANAGER_EXIT", exit.to_string())
                .env("PATH", path)
                .stdin(std::process::Stdio::null())
                .reliable_output()
                .expect("run the helper");
            let seen = String::from_utf8_lossy(&output.stdout);
            assert!(seen.contains(expected), "{expected}: {seen}");
        }
    }
}

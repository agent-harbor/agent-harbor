// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The descriptors a child of the recorder receives, and the macOS spawn that
//! hands it exactly those and nothing else (#666).
//!
//! # Why an allowlist
//!
//! The recorder is multi-threaded. While one thread spawns the recorded
//! agent, others accept relay connections on the session socket and the gate
//! link, receive descriptors over `SCM_RIGHTS`, and open sockets. On Linux
//! each of those is created close-on-exec atomically (`SOCK_CLOEXEC`,
//! `accept4`, `O_CLOEXEC`), and the PTY child is additionally stripped of
//! every descriptor above stderr before it execs (portable-pty's
//! `close_random_fds`). macOS has no `accept4`, no `SOCK_CLOEXEC` and no
//! `MSG_CMSG_CLOEXEC`: the flag is set by a second call, and a received
//! descriptor is not marked at all until someone marks it. A child that
//! another thread execs in between inherits the descriptor — a relay
//! connection that can steer or read the session, or a descriptor handed to
//! the recorder for someone else.
//!
//! So on macOS the recorder does not depend on every descriptor having been
//! marked in time. It execs each child with `posix_spawn` and Apple's
//! `POSIX_SPAWN_CLOEXEC_DEFAULT`, under which the new image keeps only the
//! descriptors the spawn's file actions name, whatever their flags, and the
//! file actions name exactly an allowlist: [`ChildFdAllowlist`]. The XNU side
//! is `exec_handle_file_actions` (it marks each named descriptor `UF_INHERIT`)
//! and `fdt_exec` (it closes every descriptor not so marked) in
//! <https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/kern_exec.c>
//! and `bsd/kern/kern_descrip.c`; the flag is documented in Apple's
//! `posix_spawnattr_setflags(3)`.
//!
//! # Which descriptors
//!
//! The PTY child gets the slave as its standard input, output and error, and
//! nothing else ([`ChildFdAllowlist::pty`]). That is the contract the PTY
//! child has always had (portable-pty closes everything above stderr, but
//! from a `pre_exec` hook that skips the sweep when it cannot list
//! `/dev/fd`), and what the recorder documents: anything else a child needs
//! reaches it through a one-shot socket named in its environment — the
//! launch's secrets (`ah_proc_contain::launch_secrets`) and the gate link
//! ([`crate::gate_link`]). Every other child of the recorder — the
//! enforcement and propagation self-tests, the sandbox probe and `plutil` —
//! gets its standard streams as `std` set them up, and nothing else
//! ([`ChildFdAllowlist::standard`], through [`only_standard_streams`]).
//!
//! The decision ([`ChildFdAllowlist`]) and its translation into file actions
//! ([`ChildFdAllowlist::file_actions`]) are portable, so they are unit-tested
//! on every platform; only the `posix_spawn` call itself is macOS-only.
//!
//! # The macOS spawn
//!
//! A PTY child must also lead a new session with the PTY as its controlling
//! terminal, or it gets no `SIGWINCH` on a resize and no job control. A plain
//! `posix_spawn` cannot do that: `POSIX_SPAWN_SETSID` is applied after the
//! file actions (so opening the slave there cannot make it the controlling
//! terminal), and there is no file action for `TIOCSCTTY`. The spawn is
//! therefore two steps. Rust's `Command` forks (and keeps its error pipe, its
//! `Child`, the working directory and, for the other children, the streams
//! and everything else it sets up); a `pre_exec` hook, in the forked child,
//! calls `setsid` and `TIOCSCTTY` (for a PTY child) and then replaces the
//! image with `posix_spawn(POSIX_SPAWN_SETEXEC | POSIX_SPAWN_CLOEXEC_DEFAULT)`
//! of the program, arguments and environment `std` would have exec'd
//! ([`PtyLaunch`], [`CommandLaunch`]). Every
//! descriptor the fork copied — including one another thread had not yet
//! marked close-on-exec — is closed by that exec unless the allowlist names
//! it. Everything the hook uses is prepared before the fork, and the hook makes
//! only async-signal-safe calls (`setsid`, `ioctl` and the `posix_spawn`
//! system-call wrapper).

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::fd::RawFd;

/// One descriptor a child receives: descriptor `target` in the child is the
/// open file that descriptor `source` names in the parent at the spawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ChildFd {
    /// The descriptor number in the child.
    pub target: RawFd,
    /// The parent's descriptor the child's `target` refers to.
    pub source: RawFd,
}

/// Exactly the descriptors a child receives (#666): every other descriptor of
/// the spawning process is closed in the child.
///
/// Built by [`ChildFdAllowlist::new`], which refuses a target named twice and
/// negative descriptors; kept in target order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildFdAllowlist {
    fds: Vec<ChildFd>,
}

/// One file action of a spawn, in the order [`ChildFdAllowlist::file_actions`]
/// lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FdAction {
    /// `posix_spawn_file_actions_adddup2(from, to)`: `to` becomes a copy of
    /// `from`, not close-on-exec. Never emitted with `from == to`: `dup2` of a
    /// descriptor onto itself leaves its close-on-exec flag as it was.
    Dup2 {
        /// The descriptor copied.
        from: RawFd,
        /// The descriptor it is copied to.
        to: RawFd,
    },
    /// `posix_spawn_file_actions_addinherit_np(fd)`: keep `fd` where it is,
    /// clearing its close-on-exec flag (Apple's `<spawn.h>`).
    Inherit(RawFd),
    /// `posix_spawn_file_actions_addclose(fd)`: close a scratch copy.
    Close(RawFd),
}

impl ChildFdAllowlist {
    /// The allowlist `fds`, in target order.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::InvalidInput`] when a descriptor is negative or a
    /// target is named twice.
    pub fn new(fds: impl IntoIterator<Item = ChildFd>) -> io::Result<Self> {
        let mut by_target = BTreeMap::new();
        for fd in fds {
            if fd.target < 0 || fd.source < 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("a child descriptor cannot be negative: {fd:?}"),
                ));
            }
            if let Some(previous) = by_target.insert(fd.target, fd) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "child descriptor {} is named twice: {previous:?} and {fd:?}",
                        fd.target
                    ),
                ));
            }
        }
        Ok(Self {
            fds: by_target.into_values().collect(),
        })
    }

    /// What the recorder's PTY child receives: the PTY slave `slave` as its
    /// standard input, output and error, and nothing else.
    ///
    /// # Errors
    ///
    /// As [`ChildFdAllowlist::new`], for a negative `slave`.
    pub fn pty(slave: RawFd) -> io::Result<Self> {
        Self::new(
            [libc::STDIN_FILENO, libc::STDOUT_FILENO, libc::STDERR_FILENO].map(|target| ChildFd {
                target,
                source: slave,
            }),
        )
    }

    /// What a child given only its standard streams receives: descriptors 0,
    /// 1 and 2 as they are in the spawning process at the exec — in a
    /// `pre_exec` hook, after `std` has set up the command's streams — and
    /// nothing else.
    pub fn standard() -> Self {
        Self {
            fds: [libc::STDIN_FILENO, libc::STDOUT_FILENO, libc::STDERR_FILENO]
                .map(|fd| ChildFd {
                    target: fd,
                    source: fd,
                })
                .to_vec(),
        }
    }

    /// The descriptors, in target order.
    pub fn fds(&self) -> &[ChildFd] {
        &self.fds
    }

    /// The descriptor numbers the child has: the targets, in order.
    pub fn targets(&self) -> Vec<RawFd> {
        self.fds.iter().map(|fd| fd.target).collect()
    }

    /// The file actions that give a child exactly this allowlist, when
    /// spawned with `POSIX_SPAWN_CLOEXEC_DEFAULT`.
    ///
    /// The actions run in order in the child, so a `dup2` onto a descriptor
    /// that is still to be read as another target's source would destroy that
    /// source (stdout and stderr swapped, or a slave that is itself fd 1).
    /// Such a source is first copied to a scratch descriptor above every
    /// descriptor named here, read from there, and the scratch copy closed at
    /// the end — under `POSIX_SPAWN_CLOEXEC_DEFAULT` it would otherwise be
    /// inherited, because XNU marks every `dup2` target for inheritance. A
    /// target that is already its own source is kept with
    /// [`FdAction::Inherit`], not `dup2`, which would leave a close-on-exec
    /// flag in place and the descriptor closed. The same scheme as libuv's
    /// `uv__spawn_set_posix_spawn_file_actions`
    /// (<https://github.com/libuv/libuv/blob/v1.x/src/unix/process.c>).
    pub fn file_actions(&self) -> Vec<FdAction> {
        let owner_of: BTreeMap<RawFd, RawFd> =
            self.fds.iter().map(|fd| (fd.target, fd.source)).collect();
        let mut named: BTreeSet<RawFd> =
            self.fds.iter().flat_map(|fd| [fd.target, fd.source]).collect();
        let mut scratch_of: BTreeMap<RawFd, RawFd> = BTreeMap::new();
        let mut next_scratch = named.last().map_or(0, |highest| highest + 1);
        let mut actions = Vec::new();

        // A source that another target's `dup2` would overwrite before it is
        // read moves to a scratch descriptor first.
        for fd in &self.fds {
            let overwritten = fd.source != fd.target
                && owner_of.get(&fd.source).is_some_and(|owner| *owner != fd.source);
            if overwritten && !scratch_of.contains_key(&fd.source) {
                while named.contains(&next_scratch) {
                    next_scratch += 1;
                }
                actions.push(FdAction::Dup2 {
                    from: fd.source,
                    to: next_scratch,
                });
                named.insert(next_scratch);
                scratch_of.insert(fd.source, next_scratch);
            }
        }
        for fd in &self.fds {
            let from = scratch_of.get(&fd.source).copied().unwrap_or(fd.source);
            actions.push(if from == fd.target {
                FdAction::Inherit(fd.target)
            } else {
                FdAction::Dup2 {
                    from,
                    to: fd.target,
                }
            });
        }
        actions.extend(scratch_of.into_values().map(FdAction::Close));
        actions
    }
}

/// What portable-pty would exec for a [`portable_pty::CommandBuilder`] on
/// Unix: the program it resolves, the argument vector, the environment and the
/// working directory.
///
/// portable-pty 0.8.1 computes these in its private `CommandBuilder::as_command`
/// (`src/cmdbuilder.rs`); the macOS spawn, which cannot go through
/// portable-pty, repeats it here exactly, so a recorded command runs the same
/// on every platform: the working directory falls back to the home directory
/// when the one asked for is not a directory, a relative program is looked up
/// in that directory and then in the builder's `PATH`, `argv[0]` is the name
/// the caller gave, and the environment is the builder's with `SHELL` set when
/// the builder has none.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PtyLaunch {
    /// The resolved program the child execs.
    pub(crate) program: std::ffi::OsString,
    /// The argument vector, `argv[0]` first.
    pub(crate) argv: Vec<std::ffi::OsString>,
    /// The child's whole environment.
    pub(crate) env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    /// The child's working directory.
    pub(crate) cwd: std::ffi::OsString,
}

#[cfg(any(target_os = "macos", test))]
impl PtyLaunch {
    /// The launch `builder` describes.
    ///
    /// # Errors
    ///
    /// As portable-pty's: the program does not exist or is not executable, or
    /// the home directory cannot be named.
    pub(crate) fn from_builder(builder: &portable_pty::CommandBuilder) -> anyhow::Result<Self> {
        use std::ffi::OsString;
        use std::path::Path;

        let home = builder_home_dir(builder)?;
        let cwd: OsString = builder
            .get_cwd()
            .filter(|dir| Path::new(dir).is_dir())
            .cloned()
            .unwrap_or_else(|| home.into());
        let shell = builder.get_shell();
        let (program, argv) = if builder.is_default_prog() {
            // A login shell: `argv[0]` is the shell's basename after a `-`.
            let basename = shell.rsplit('/').next().unwrap_or(&shell);
            (
                OsString::from(&shell),
                vec![OsString::from(format!("-{basename}"))],
            )
        } else {
            let argv = builder.get_argv().clone();
            (builder_search_path(builder, &argv[0], &cwd)?, argv)
        };
        Ok(Self {
            program,
            argv,
            env: builder_env(builder, &shell),
            cwd,
        })
    }
}

/// portable-pty's `get_home_dir`: the builder's `HOME` when it is UTF-8, else
/// the user's home directory from the password database, else `/`.
#[cfg(any(target_os = "macos", test))]
fn builder_home_dir(builder: &portable_pty::CommandBuilder) -> anyhow::Result<String> {
    use anyhow::Context as _;
    if let Some(home) = builder.get_env("HOME").and_then(std::ffi::OsStr::to_str) {
        return Ok(home.to_owned());
    }
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    // SAFETY: every pointer refers to a live, writable buffer of the size
    // given; `getpwuid_r` (the reentrant form of portable-pty's `getpwuid`)
    // writes only into them.
    let answer = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut result,
        )
    };
    if answer != 0 || result.is_null() || entry.pw_dir.is_null() {
        return Ok("/".to_owned());
    }
    // SAFETY: `pw_dir` points into `buffer`, NUL-terminated by getpwuid_r.
    let home = unsafe { std::ffi::CStr::from_ptr(entry.pw_dir) };
    home.to_str().map(str::to_owned).context("failed to resolve home dir")
}

/// portable-pty's `search_path`: a relative program is looked up in `cwd`,
/// then in each directory of the builder's `PATH` that holds an executable of
/// that name; an absolute one must be executable.
#[cfg(any(target_os = "macos", test))]
fn builder_search_path(
    builder: &portable_pty::CommandBuilder,
    exe: &std::ffi::OsStr,
    cwd: &std::ffi::OsStr,
) -> anyhow::Result<std::ffi::OsString> {
    use std::path::Path;
    let executable = |path: &Path| -> io::Result<()> {
        use std::os::unix::ffi::OsStrExt as _;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        // SAFETY: a NUL-terminated path.
        if unsafe { libc::access(path.as_ptr(), libc::X_OK) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    };
    let exe_path = Path::new(exe);
    if exe_path.is_relative() {
        let abs_path = Path::new(cwd).join(exe_path);
        if abs_path.exists() {
            return Ok(abs_path.into_os_string());
        }
        if let Some(path) = builder.get_env("PATH") {
            for directory in std::env::split_paths(path) {
                let candidate = directory.join(exe);
                if executable(&candidate).is_ok() {
                    return Ok(candidate.into_os_string());
                }
            }
        }
        anyhow::bail!(
            "Unable to spawn {} because it doesn't exist on the filesystem and was not found in PATH",
            exe_path.display()
        );
    }
    if let Err(error) = executable(exe_path) {
        anyhow::bail!(
            "Unable to spawn {} because it doesn't exist on the filesystem or is not executable ({error:#})",
            exe_path.display()
        );
    }
    Ok(exe.to_owned())
}

/// The builder's whole environment, with `SHELL` set to `shell` when the
/// builder has none (portable-pty sets `SHELL` first and then applies the
/// builder's entries over it).
///
/// `CommandBuilder` names its entries only through `iter_full_env_as_str`,
/// which skips a name or value that is not UTF-8; such an entry is still found
/// by name — every name this process's environment holds, and `PWD` and
/// `SHELL`, the two the recorder sets from paths — and read with `get_env`.
#[cfg(any(target_os = "macos", test))]
fn builder_env(
    builder: &portable_pty::CommandBuilder,
    shell: &str,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    use std::ffi::OsString;
    let mut names: BTreeSet<OsString> = std::env::vars_os().map(|(name, _)| name).collect();
    names.extend(builder.iter_full_env_as_str().map(|(name, _)| OsString::from(name)));
    names.insert(OsString::from("PWD"));
    names.insert(OsString::from("SHELL"));
    let mut env: Vec<(OsString, OsString)> = names
        .into_iter()
        .filter_map(|name| {
            let value = builder.get_env(&name)?.to_owned();
            Some((name, value))
        })
        .collect();
    if builder.get_env("SHELL").is_none() {
        env.push((OsString::from("SHELL"), OsString::from(shell)));
    }
    env
}

/// Make the next spawn of `command` hand the child exactly its standard
/// input, output and error, and no other descriptor of the recorder (#666).
///
/// For the recorder's children that are not PTY children: the enforcement
/// and propagation self-tests, the sandbox probe and `plutil`. On macOS the
/// command gets a `pre_exec` hook that replaces the forked child's image with
/// `posix_spawn(POSIX_SPAWN_SETEXEC | POSIX_SPAWN_CLOEXEC_DEFAULT)` and file
/// actions keeping descriptors 0, 1 and 2 ([`ChildFdAllowlist::standard`]).
/// The hook runs after `std` has connected the command's streams, changed
/// into its working directory and reset `SIGPIPE`, and the exec keeps those.
/// Without the hook, `std` on macOS spawns with a plain `posix_spawn` (or
/// `fork` and `execvp`), and the child inherits every descriptor that is not
/// yet close-on-exec at that instant. Elsewhere the command is left as it is:
/// there the recorder creates its descriptors close-on-exec atomically.
///
/// The hook execs the command's program, arguments and environment as they
/// are at this call ([`CommandLaunch`]), so call it last, right before
/// spawning.
///
/// # Errors
///
/// macOS only: the program is not found the way `execvp` looks for it
/// ([`io::ErrorKind::NotFound`], as the spawn itself would fail); the command
/// sets `CommandExt::arg0`, or an argument or variable holds a NUL
/// ([`io::ErrorKind::InvalidInput`]); or its debug form is not one this
/// module reads ([`io::ErrorKind::Unsupported`]).
pub fn only_standard_streams(
    command: &mut std::process::Command,
) -> io::Result<&mut std::process::Command> {
    #[cfg(target_os = "macos")]
    macos::exec_with_only_standard_streams(command)?;
    Ok(command)
}

/// What `std` execs for a [`std::process::Command`] on Unix: the program
/// `execvp` finds, the argument vector and the whole environment.
///
/// The macOS hook of [`only_standard_streams`] execs before `std` would, so it
/// repeats `std`'s choices exactly. `std` keeps two of them private: whether
/// the environment starts empty (`env_clear`) and `argv[0]` (`arg0`). Both are
/// read from the command's debug form ([`read_command_form`]); the rest comes
/// from `Command`'s getters.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CommandLaunch {
    /// The program the child execs, as [`search_execvp_path`] finds it.
    pub(crate) program: std::ffi::OsString,
    /// The argument vector, `argv[0]` (the program as the caller named it)
    /// first.
    pub(crate) argv: Vec<std::ffi::OsString>,
    /// The child's whole environment, in `std`'s (name) order.
    pub(crate) env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
}

#[cfg(any(target_os = "macos", test))]
impl CommandLaunch {
    /// The launch `command` describes now. The environment is `std`'s
    /// `capture_env`: this process's (none after `env_clear`), with the
    /// command's own changes applied in order.
    ///
    /// # Errors
    ///
    /// As [`only_standard_streams`], except for a NUL, which only the exec's
    /// C strings refuse.
    pub(crate) fn from_command(command: &std::process::Command) -> io::Result<Self> {
        use std::ffi::{OsStr, OsString};

        let env_cleared = read_command_form(command)?;
        let mut env: BTreeMap<OsString, OsString> = if env_cleared {
            BTreeMap::new()
        } else {
            std::env::vars_os().collect()
        };
        for (name, value) in command.get_envs() {
            match value {
                Some(value) => {
                    env.insert(name.to_owned(), value.to_owned());
                }
                None => {
                    env.remove(name);
                }
            }
        }
        let argv = std::iter::once(command.get_program())
            .chain(command.get_args())
            .map(OsStr::to_owned)
            .collect();
        let program = search_execvp_path(
            command.get_program(),
            env.get(OsStr::new("PATH")).map(OsString::as_os_str),
            command.get_current_dir(),
        )?;
        Ok(Self {
            program,
            argv,
            env: env.into_iter().collect(),
        })
    }
}

/// Whether `command`'s environment starts empty (`env_clear`), read from its
/// alternate debug form (`{:#?}`), the only place `std` shows it on stable
/// (`Command::get_env_clear` is unstable); `ah-process-output` reads the
/// same form for the streams.
///
/// The form (`impl Debug for Command` in `std`'s
/// `library/std/src/sys/process/unix/common.rs`) puts each field on a line of
/// its own, indented by four spaces: `program` first, then `args`, whose first
/// element (eight spaces) is `argv[0]`, and, when the environment was changed,
/// `env: CommandEnv {` followed by `clear: true` or `clear: false`. A string
/// in it — the program, an argument, a variable — is printed escaped, so it
/// can never start such a line. A form that does not match is refused, not
/// guessed at (`the_command_form_is_the_one_std_prints` fails on a toolchain
/// that changes it).
///
/// `argv[0]` must be the program: a command that sets `arg0` is refused,
/// because the form prints it escaped and the exec could not repeat it.
#[cfg(any(target_os = "macos", test))]
fn read_command_form(command: &std::process::Command) -> io::Result<bool> {
    let form = format!("{command:#?}");
    let lines: Vec<&str> = form.lines().collect();
    let unreadable = || {
        io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "the debug form of {:?} is not one the recorder reads, so it cannot spawn it with only its standard streams",
                command.get_program()
            ),
        )
    };
    let field = |at: usize, indent: &str| {
        lines
            .get(at)
            .and_then(|line| line.strip_prefix(indent))
            .and_then(|line| line.strip_suffix(','))
    };
    if lines.first() != Some(&"Command {") || lines.get(2) != Some(&"    args: [") {
        return Err(unreadable());
    }
    let program = field(1, "    program: ").ok_or_else(unreadable)?;
    let arg0 = field(3, "        ").ok_or_else(unreadable)?;
    if arg0 != program {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{:?} sets argv[0] to {arg0}, which a spawn with only its standard streams cannot repeat",
                command.get_program()
            ),
        ));
    }
    match lines.iter().position(|line| *line == "    env: CommandEnv {") {
        None => Ok(false),
        Some(at) => match lines.get(at + 1).copied() {
            Some("        clear: true,") => Ok(true),
            Some("        clear: false,") => Ok(false),
            _ => Err(unreadable()),
        },
    }
}

/// macOS's `_PATH_DEFPATH` (`<paths.h>`): what `execvp` searches when the
/// child's environment has no `PATH`.
#[cfg(any(target_os = "macos", test))]
const DEFAULT_EXEC_PATH: &str = "/usr/bin:/bin";

/// The file `execvp(program)` runs (Apple's `execvP` in Libc's
/// `gen/FreeBSD/exec.c`): `program` itself when it holds a `/`, else the first
/// executable regular file named `program` in a directory of `path`
/// ([`DEFAULT_EXEC_PATH`] when the child has no `PATH`; an empty entry is the
/// working directory). A relative candidate is checked against `cwd`, the
/// directory the child changes into before the exec, and returned unchanged,
/// so the exec resolves it the same way.
///
/// # Errors
///
/// [`io::ErrorKind::NotFound`] when `program` is empty or no directory holds
/// it.
#[cfg(any(target_os = "macos", test))]
fn search_execvp_path(
    program: &std::ffi::OsStr,
    path: Option<&std::ffi::OsStr>,
    cwd: Option<&std::path::Path>,
) -> io::Result<std::ffi::OsString> {
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::PathBuf;

    if program.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "the program name is empty",
        ));
    }
    if program.as_bytes().contains(&b'/') {
        return Ok(program.to_owned());
    }
    let path = path.unwrap_or_else(|| std::ffi::OsStr::new(DEFAULT_EXEC_PATH));
    for directory in std::env::split_paths(path) {
        let directory = if directory.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            directory
        };
        let candidate = directory.join(program);
        let checked = cwd.map_or_else(|| candidate.clone(), |cwd| cwd.join(&candidate));
        let executable = std::fs::metadata(&checked)
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0);
        if executable {
            return Ok(candidate.into_os_string());
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("{} was not found in PATH", program.to_string_lossy()),
    ))
}

/// The macOS spawns: the PTY child's, and that of a child given only its
/// standard streams (see the module documentation).
#[cfg(target_os = "macos")]
pub(crate) mod macos {
    use super::{ChildFdAllowlist, CommandLaunch, FdAction, PtyLaunch};
    use anyhow::Context as _;
    use std::ffi::{CString, OsStr, OsString};
    use std::io;
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::process::CommandExt as _;

    // In libSystem since macOS 10.7 and declared in Apple's `<spawn.h>`, but
    // not (yet) in the `libc` crate's Apple bindings.
    unsafe extern "C" {
        fn posix_spawn_file_actions_addinherit_np(
            actions: *mut libc::posix_spawn_file_actions_t,
            fd: libc::c_int,
        ) -> libc::c_int;
    }

    /// Every spawn's flags. `POSIX_SPAWN_SETEXEC` makes the call replace the
    /// forked child's image instead of creating a process;
    /// `POSIX_SPAWN_CLOEXEC_DEFAULT` closes every descriptor the file actions
    /// do not name (#666). A child given only its standard streams is spawned
    /// with these alone, so it keeps the signal mask and dispositions `std`
    /// leaves it, as `std`'s own exec would.
    pub(crate) const CLOSE_UNNAMED_FLAGS: libc::c_int =
        libc::POSIX_SPAWN_SETEXEC | libc::POSIX_SPAWN_CLOEXEC_DEFAULT;

    /// The PTY child's flags: [`CLOSE_UNNAMED_FLAGS`], and the signal flags
    /// that start it with [`DEFAULT_SIGNALS`] at their default disposition and
    /// nothing blocked.
    pub(crate) const PTY_SPAWN_FLAGS: libc::c_int =
        CLOSE_UNNAMED_FLAGS | libc::POSIX_SPAWN_SETSIGDEF | libc::POSIX_SPAWN_SETSIGMASK;

    /// The signals the child starts with at their default disposition: the
    /// six portable-pty resets before it execs a PTY child, and `SIGPIPE`,
    /// which a Rust program ignores and `std` resets for its children.
    const DEFAULT_SIGNALS: [libc::c_int; 7] = [
        libc::SIGCHLD,
        libc::SIGHUP,
        libc::SIGINT,
        libc::SIGQUIT,
        libc::SIGTERM,
        libc::SIGALRM,
        libc::SIGPIPE,
    ];

    fn check(call: &str, answer: libc::c_int) -> io::Result<()> {
        if answer == 0 {
            Ok(())
        } else {
            let error = io::Error::from_raw_os_error(answer);
            Err(io::Error::new(error.kind(), format!("{call}: {error}")))
        }
    }

    /// `posix_spawn_file_actions_t`, destroyed on drop.
    struct FileActions(libc::posix_spawn_file_actions_t);

    impl FileActions {
        fn new(actions: &[FdAction]) -> io::Result<Self> {
            let mut raw: libc::posix_spawn_file_actions_t = std::ptr::null_mut();
            // SAFETY: initialises the object `raw` names.
            check("posix_spawn_file_actions_init", unsafe {
                libc::posix_spawn_file_actions_init(&mut raw)
            })?;
            let mut file_actions = Self(raw);
            for action in actions {
                // SAFETY: an initialised file-actions object; descriptors only.
                let (call, answer) = unsafe {
                    match *action {
                        FdAction::Dup2 { from, to } => (
                            "posix_spawn_file_actions_adddup2",
                            libc::posix_spawn_file_actions_adddup2(&mut file_actions.0, from, to),
                        ),
                        FdAction::Inherit(fd) => (
                            "posix_spawn_file_actions_addinherit_np",
                            posix_spawn_file_actions_addinherit_np(&mut file_actions.0, fd),
                        ),
                        FdAction::Close(fd) => (
                            "posix_spawn_file_actions_addclose",
                            libc::posix_spawn_file_actions_addclose(&mut file_actions.0, fd),
                        ),
                    }
                };
                check(call, answer)?;
            }
            Ok(file_actions)
        }
    }

    impl Drop for FileActions {
        fn drop(&mut self) {
            // SAFETY: initialised in `new` and destroyed once.
            unsafe { libc::posix_spawn_file_actions_destroy(&mut self.0) };
        }
    }

    /// `posix_spawnattr_t` with `flags`, destroyed on drop.
    struct Attributes(libc::posix_spawnattr_t);

    impl Attributes {
        fn new(flags: libc::c_int) -> io::Result<Self> {
            let mut raw: libc::posix_spawnattr_t = std::ptr::null_mut();
            // SAFETY: initialises the object `raw` names.
            check("posix_spawnattr_init", unsafe {
                libc::posix_spawnattr_init(&mut raw)
            })?;
            let mut attributes = Self(raw);
            // SAFETY: plain value types and an initialised attribute object.
            unsafe {
                let mut defaults: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut defaults);
                for signal in DEFAULT_SIGNALS {
                    libc::sigaddset(&mut defaults, signal);
                }
                check(
                    "posix_spawnattr_setsigdefault",
                    libc::posix_spawnattr_setsigdefault(&mut attributes.0, &defaults),
                )?;
                let mut mask: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut mask);
                check(
                    "posix_spawnattr_setsigmask",
                    libc::posix_spawnattr_setsigmask(&mut attributes.0, &mask),
                )?;
                let flags = libc::c_short::try_from(flags)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
                check(
                    "posix_spawnattr_setflags",
                    libc::posix_spawnattr_setflags(&mut attributes.0, flags),
                )?;
            }
            Ok(attributes)
        }
    }

    impl Drop for Attributes {
        fn drop(&mut self) {
            // SAFETY: initialised in `new` and destroyed once.
            unsafe { libc::posix_spawnattr_destroy(&mut self.0) };
        }
    }

    fn c_string(value: &OsStr) -> io::Result<CString> {
        CString::new(value.as_bytes())
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
    }

    /// Everything the forked child needs, prepared before the fork so the
    /// child only reads it.
    struct Exec {
        program: CString,
        // The pointer vectors point into these, which they outlive only
        // inside this struct.
        _argv: Vec<CString>,
        argv_pointers: Vec<*mut libc::c_char>,
        _envp: Vec<CString>,
        envp_pointers: Vec<*mut libc::c_char>,
        file_actions: FileActions,
        attributes: Attributes,
        /// The PTY child's slave, and whether the child takes it as its
        /// controlling terminal; `None` for a child given only its standard
        /// streams.
        terminal: Option<(OwnedFd, bool)>,
    }

    // SAFETY: the raw pointers point into heap data the struct owns and never
    // changes; the spawn objects are only read. The struct is moved into the
    // `pre_exec` hook, which runs in the forked (single-threaded) child.
    unsafe impl Send for Exec {}
    // SAFETY: as for `Send`: nothing is mutated through a shared reference.
    unsafe impl Sync for Exec {}

    impl Exec {
        fn new(
            program: &OsStr,
            argv: &[OsString],
            env: &[(OsString, OsString)],
            allowlist: &ChildFdAllowlist,
            flags: libc::c_int,
            terminal: Option<(OwnedFd, bool)>,
        ) -> io::Result<Self> {
            let argv = argv.iter().map(|arg| c_string(arg)).collect::<io::Result<Vec<_>>>()?;
            let envp = env
                .iter()
                .map(|(name, value)| {
                    let mut entry = name.clone();
                    entry.push("=");
                    entry.push(value);
                    c_string(&entry)
                })
                .collect::<io::Result<Vec<_>>>()?;
            let pointers = |strings: &[CString]| {
                strings
                    .iter()
                    .map(|string| string.as_ptr().cast_mut())
                    .chain(std::iter::once(std::ptr::null_mut()))
                    .collect::<Vec<_>>()
            };
            Ok(Self {
                program: c_string(program)?,
                argv_pointers: pointers(&argv),
                _argv: argv,
                envp_pointers: pointers(&envp),
                _envp: envp,
                file_actions: FileActions::new(&allowlist.file_actions())?,
                attributes: Attributes::new(flags)?,
                terminal,
            })
        }

        /// In the forked child: for a PTY child, lead a new session and take
        /// the PTY as its controlling terminal; then exec. Returns only on
        /// failure.
        ///
        /// # Safety
        ///
        /// Only in the child of a fork, before it execs; makes only
        /// async-signal-safe calls and allocates nothing.
        unsafe fn exec(&self) -> io::Error {
            // SAFETY: the caller's contract; plain system calls on
            // descriptors and on data prepared before the fork.
            unsafe {
                match &self.terminal {
                    Some((slave, controlling_tty)) => {
                        if libc::setsid() == -1 {
                            return io::Error::last_os_error();
                        }
                        if *controlling_tty
                            && libc::ioctl(slave.as_raw_fd(), libc::TIOCSCTTY as _, 0) == -1
                        {
                            return io::Error::last_os_error();
                        }
                    }
                    None => {
                        // Inheriting a closed descriptor fails the spawn
                        // (EBADF), so a standard stream the recorder itself has
                        // closed and the command left inherited is opened on
                        // `/dev/null`, as `std`'s runtime does for a program
                        // started without one. In order, so `open` returns
                        // the lowest free descriptor: the one missing.
                        for fd in [libc::STDIN_FILENO, libc::STDOUT_FILENO, libc::STDERR_FILENO] {
                            if libc::fcntl(fd, libc::F_GETFD) == -1 {
                                let opened = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR);
                                if opened == -1 {
                                    return io::Error::last_os_error();
                                }
                                if opened != fd {
                                    return io::Error::from_raw_os_error(libc::EBADF);
                                }
                            }
                        }
                    }
                }
                let mut pid: libc::pid_t = 0;
                let answer = libc::posix_spawn(
                    &mut pid,
                    self.program.as_ptr(),
                    &self.file_actions.0,
                    &self.attributes.0,
                    self.argv_pointers.as_ptr(),
                    self.envp_pointers.as_ptr(),
                );
                io::Error::from_raw_os_error(if answer == 0 { libc::EINVAL } else { answer })
            }
        }
    }

    /// A new descriptor, close-on-exec, for the slave of the PTY whose master
    /// is `master`, never one of 0, 1 or 2 (which a parent that closed its own
    /// standard streams could otherwise hand out, and the file actions would
    /// then have to move out of the way).
    fn open_slave(master: RawFd) -> io::Result<OwnedFd> {
        // `TIOCPTYGNAME` writes the slave's path into a 128-byte buffer
        // (`<sys/ttycom.h>`); unlike `ptsname` it shares no static buffer.
        let mut name = [0 as libc::c_char; 128];
        // SAFETY: a buffer of the size the request writes.
        if unsafe { libc::ioctl(master, libc::TIOCPTYGNAME as _, name.as_mut_ptr()) } == -1 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: NUL-terminated by the kernel; O_CLOEXEC sets the flag
        // atomically with the open, and O_NOCTTY keeps the recorder from
        // taking the terminal.
        let raw = unsafe {
            libc::open(
                name.as_ptr(),
                libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
            )
        };
        if raw == -1 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: just opened, owned once.
        let slave = unsafe { OwnedFd::from_raw_fd(raw) };
        if raw > libc::STDERR_FILENO {
            return Ok(slave);
        }
        // SAFETY: `slave` is open; F_DUPFD_CLOEXEC returns a new descriptor
        // of at least 3, owned once below.
        let moved = unsafe { libc::fcntl(raw, libc::F_DUPFD_CLOEXEC, libc::STDERR_FILENO + 1) };
        if moved == -1 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: just returned by fcntl, owned once.
        Ok(unsafe { OwnedFd::from_raw_fd(moved) })
    }

    /// Spawn the PTY child `builder` describes on the PTY whose master is
    /// `master`, with exactly [`ChildFdAllowlist::pty`] as its descriptors.
    ///
    /// The `Child` is the `std::process::Child` portable-pty's own spawn
    /// returns, so waiting and killing behave as they did.
    ///
    /// # Errors
    ///
    /// The master has no descriptor or its slave cannot be opened, the launch
    /// cannot be resolved (as portable-pty's), or the spawn fails.
    pub(crate) fn spawn_pty_child(
        master: &dyn portable_pty::MasterPty,
        builder: &portable_pty::CommandBuilder,
    ) -> anyhow::Result<Box<dyn portable_pty::Child + Send + Sync>> {
        let master = master.as_raw_fd().context("the PTY master has no descriptor")?;
        let slave = open_slave(master).context("cannot open the PTY slave")?;
        let launch = PtyLaunch::from_builder(builder)?;
        let allowlist = ChildFdAllowlist::pty(slave.as_raw_fd())?;
        let exec = Exec::new(
            &launch.program,
            &launch.argv,
            &launch.env,
            &allowlist,
            PTY_SPAWN_FLAGS,
            Some((slave, builder.get_controlling_tty())),
        )
        .context("cannot prepare the PTY child's spawn")?;
        // The command only forks: the hook replaces the image before `std`
        // would exec `launch.program` itself. It also changes into the working
        // directory before the hook runs.
        let mut command = std::process::Command::new(&launch.program);
        command.current_dir(&launch.cwd);
        // SAFETY: `Exec::exec` is async-signal-safe and allocates nothing.
        unsafe { command.pre_exec(move || Err(exec.exec())) };
        let child = command.spawn().with_context(|| {
            format!(
                "cannot spawn {} in the PTY",
                launch.program.to_string_lossy()
            )
        })?;
        Ok(Box::new(child))
    }

    /// Install the `pre_exec` hook [`super::only_standard_streams`]
    /// describes on `command`.
    ///
    /// # Errors
    ///
    /// As [`super::only_standard_streams`].
    pub(crate) fn exec_with_only_standard_streams(
        command: &mut std::process::Command,
    ) -> io::Result<()> {
        let launch = CommandLaunch::from_command(command)?;
        let exec = Exec::new(
            &launch.program,
            &launch.argv,
            &launch.env,
            &ChildFdAllowlist::standard(),
            CLOSE_UNNAMED_FLAGS,
            None,
        )?;
        // SAFETY: `Exec::exec` is async-signal-safe and allocates nothing.
        unsafe { command.pre_exec(move || Err(exec.exec())) };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// One open descriptor of the simulated process: the open file it refers
    /// to, and its close-on-exec flag.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Open {
        file: u32,
        cloexec: bool,
    }

    /// The descriptors a child of a process with `table` keeps after a spawn
    /// with `actions`, as XNU does it: the actions run in order (`dup2`
    /// clears the target's close-on-exec flag, `dup2` onto itself changes
    /// nothing, inherit clears the flag, close closes), and the exec then
    /// keeps a descriptor only when it is not close-on-exec and — under
    /// `POSIX_SPAWN_CLOEXEC_DEFAULT` — a dup2 or inherit action named it
    /// (`exec_handle_file_actions` and `fdt_exec`).
    fn spawn_model(
        table: &BTreeMap<RawFd, Open>,
        actions: &[FdAction],
        cloexec_default: bool,
    ) -> Result<BTreeMap<RawFd, u32>, String> {
        let mut table = table.clone();
        let mut named = BTreeSet::new();
        for action in actions {
            match *action {
                FdAction::Dup2 { from, to } => {
                    let open = *table.get(&from).ok_or(format!("dup2 of closed {from}"))?;
                    if from != to {
                        table.insert(
                            to,
                            Open {
                                cloexec: false,
                                ..open
                            },
                        );
                    }
                    named.insert(to);
                }
                FdAction::Inherit(fd) => {
                    table.get_mut(&fd).ok_or(format!("inherit of closed {fd}"))?.cloexec = false;
                    named.insert(fd);
                }
                FdAction::Close(fd) => {
                    table.remove(&fd).ok_or(format!("close of closed {fd}"))?;
                }
            }
        }
        Ok(table
            .into_iter()
            .filter(|(fd, open)| !open.cloexec && (!cloexec_default || named.contains(fd)))
            .map(|(fd, open)| (fd, open.file))
            .collect())
    }

    /// A process whose descriptors `fds` are open, each its own file (named by
    /// the descriptor), close-on-exec unless listed in `inheritable`.
    fn process(fds: &[RawFd], inheritable: &[RawFd]) -> BTreeMap<RawFd, Open> {
        fds.iter()
            .map(|fd| {
                (
                    *fd,
                    Open {
                        file: u32::try_from(*fd).expect("non-negative") + 1000,
                        cloexec: !inheritable.contains(fd),
                    },
                )
            })
            .collect()
    }

    /// What the child must hold: each target the file of its source.
    fn expected(
        allowlist: &ChildFdAllowlist,
        table: &BTreeMap<RawFd, Open>,
    ) -> BTreeMap<RawFd, u32> {
        allowlist.fds().iter().map(|fd| (fd.target, table[&fd.source].file)).collect()
    }

    fn assert_spawn_gives_exactly(allowlist: &ChildFdAllowlist, table: &BTreeMap<RawFd, Open>) {
        let actions = allowlist.file_actions();
        let child = spawn_model(table, &actions, true)
            .unwrap_or_else(|error| panic!("{error}: {allowlist:?} -> {actions:?}"));
        assert_eq!(
            child,
            expected(allowlist, table),
            "{allowlist:?} -> {actions:?}"
        );
    }

    /// The PTY child gets the slave three times and nothing else: no relay
    /// connection, no received descriptor, nothing another thread was still
    /// marking close-on-exec.
    #[test]
    fn a_pty_child_receives_the_slave_as_its_standard_streams_and_nothing_else() {
        let allowlist = ChildFdAllowlist::pty(7).expect("allowlist");
        assert_eq!(allowlist.targets(), vec![0, 1, 2]);
        assert_eq!(
            allowlist.file_actions(),
            vec![
                FdAction::Dup2 { from: 7, to: 0 },
                FdAction::Dup2 { from: 7, to: 1 },
                FdAction::Dup2 { from: 7, to: 2 },
            ]
        );
        // 7 is the slave (close-on-exec, as the spawn opens it); 9, 11 and 12
        // are a listener, an accepted relay connection and a received
        // descriptor that are not close-on-exec at the moment of the spawn.
        let table = process(&[0, 1, 2, 7, 9, 11, 12], &[0, 1, 2, 9, 11, 12]);
        let child = spawn_model(&table, &allowlist.file_actions(), true).expect("spawn");
        assert_eq!(child, BTreeMap::from([(0, 1007), (1, 1007), (2, 1007)]));
    }

    /// Without `POSIX_SPAWN_CLOEXEC_DEFAULT` the same spawn passes on every
    /// descriptor that is not yet close-on-exec: the #666 leak the flag
    /// closes.
    #[test]
    fn without_cloexec_default_an_unmarked_descriptor_reaches_the_child() {
        let allowlist = ChildFdAllowlist::pty(7).expect("allowlist");
        let table = process(&[0, 1, 2, 7, 9, 11, 12], &[0, 1, 2, 9, 11, 12]);
        let child = spawn_model(&table, &allowlist.file_actions(), false).expect("spawn");
        assert_eq!(
            child.keys().copied().collect::<Vec<_>>(),
            vec![0, 1, 2, 9, 11, 12]
        );
    }

    /// A slave that is one of the standard descriptors (a parent with its own
    /// standard streams closed) is kept where it is and copied to the other
    /// two, never lost to its own `dup2`.
    #[test]
    fn a_slave_that_is_a_standard_descriptor_is_kept_and_copied() {
        for slave in 0..=2 {
            let allowlist = ChildFdAllowlist::pty(slave).expect("allowlist");
            let actions = allowlist.file_actions();
            assert!(actions.contains(&FdAction::Inherit(slave)), "{actions:?}");
            assert!(
                !actions.contains(&FdAction::Dup2 {
                    from: slave,
                    to: slave
                }),
                "{actions:?}"
            );
            // The slave is close-on-exec, as every descriptor the recorder
            // opens; the other standard descriptors are absent.
            let table = process(&[slave, 5], &[]);
            assert_spawn_gives_exactly(&allowlist, &table);
        }
    }

    /// Standard output and error swapped, and a rotation of all three: each
    /// source is moved out of the way before a `dup2` overwrites it, and the
    /// scratch copies are closed so the child holds only the allowlist.
    #[test]
    fn crossed_sources_are_moved_aside_and_their_scratch_copies_closed() {
        let swapped = ChildFdAllowlist::new([
            ChildFd {
                target: 0,
                source: 0,
            },
            ChildFd {
                target: 1,
                source: 2,
            },
            ChildFd {
                target: 2,
                source: 1,
            },
        ])
        .expect("allowlist");
        let table = process(&[0, 1, 2, 3, 4], &[0, 1, 2, 3, 4]);
        assert_spawn_gives_exactly(&swapped, &table);
        assert!(swapped.file_actions().iter().any(|action| matches!(action, FdAction::Close(_))));

        let rotated = ChildFdAllowlist::new([
            ChildFd {
                target: 0,
                source: 1,
            },
            ChildFd {
                target: 1,
                source: 2,
            },
            ChildFd {
                target: 2,
                source: 0,
            },
        ])
        .expect("allowlist");
        assert_spawn_gives_exactly(&rotated, &table);
    }

    /// Every allowlist of three standard targets over sources 0 to 6, from a
    /// parent where every descriptor is open, some close-on-exec and some not:
    /// the child holds exactly its allowlist each time.
    #[test]
    fn every_small_allowlist_gives_the_child_exactly_itself() {
        let fds: Vec<RawFd> = (0..=6).collect();
        for inheritable in [&[][..], &[0, 1, 2][..], &fds[..]] {
            let table = process(&fds, inheritable);
            for a in 0..=6 {
                for b in 0..=6 {
                    for c in 0..=6 {
                        let allowlist = ChildFdAllowlist::new([
                            ChildFd {
                                target: 0,
                                source: a,
                            },
                            ChildFd {
                                target: 1,
                                source: b,
                            },
                            ChildFd {
                                target: 2,
                                source: c,
                            },
                        ])
                        .expect("allowlist");
                        assert_spawn_gives_exactly(&allowlist, &table);
                    }
                }
            }
        }
    }

    /// A documented extra descriptor above stderr is passed at its own number,
    /// and one passed at another number does not keep its source.
    #[test]
    fn a_documented_extra_descriptor_is_passed_and_nothing_beside_it() {
        let allowlist = ChildFdAllowlist::new([
            ChildFd {
                target: 0,
                source: 8,
            },
            ChildFd {
                target: 1,
                source: 8,
            },
            ChildFd {
                target: 2,
                source: 8,
            },
            ChildFd {
                target: 3,
                source: 3,
            },
            ChildFd {
                target: 4,
                source: 9,
            },
        ])
        .expect("allowlist");
        let table = process(&[3, 8, 9, 10], &[10]);
        assert_spawn_gives_exactly(&allowlist, &table);
        assert_eq!(allowlist.targets(), vec![0, 1, 2, 3, 4]);
    }

    /// A target named twice, or a negative descriptor, is refused rather than
    /// resolved one way or the other.
    #[test]
    fn an_ambiguous_or_negative_allowlist_is_refused() {
        let twice = ChildFdAllowlist::new([
            ChildFd {
                target: 1,
                source: 5,
            },
            ChildFd {
                target: 1,
                source: 6,
            },
        ]);
        assert_eq!(
            twice.expect_err("twice").kind(),
            io::ErrorKind::InvalidInput
        );
        let negative = ChildFdAllowlist::new([ChildFd {
            target: 0,
            source: -1,
        }]);
        assert_eq!(
            negative.expect_err("negative").kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            ChildFdAllowlist::pty(-1).expect_err("slave").kind(),
            io::ErrorKind::InvalidInput
        );
    }

    /// A child given only its standard streams keeps descriptors 0, 1 and 2
    /// where `std` put them, inherited in place (a `dup2` onto itself would
    /// leave a close-on-exec stream closed), and nothing else.
    #[test]
    fn a_child_given_its_standard_streams_keeps_them_and_nothing_else() {
        let allowlist = ChildFdAllowlist::standard();
        assert_eq!(
            allowlist.file_actions(),
            vec![
                FdAction::Inherit(0),
                FdAction::Inherit(1),
                FdAction::Inherit(2)
            ]
        );
        // Two streams `std` set up (not close-on-exec), one still marked, a
        // descriptor received from another process and not yet marked, and
        // a marked socket.
        let table = process(&[0, 1, 2, 5, 9], &[0, 1, 5]);
        assert_spawn_gives_exactly(&allowlist, &table);
        assert_eq!(allowlist.targets(), vec![0, 1, 2]);
    }

    /// The debug form `read_command_form` reads is the one this toolchain's
    /// `std` prints: a toolchain that changes it fails here, not by
    /// spawning with an environment it guessed.
    #[test]
    fn the_command_form_is_the_one_std_prints() {
        use std::os::unix::process::CommandExt as _;
        use std::process::Command;

        let mut plain = Command::new("sh");
        plain.args(["-c", "true"]);
        assert!(!read_command_form(&plain).expect("plain"));

        let mut changed = Command::new("sh");
        changed.env("ADDED", "1").env_remove("HOME").current_dir("/");
        assert!(!read_command_form(&changed).expect("changed environment"));

        let mut cleared = Command::new("sh");
        cleared.env_clear().env("ONLY", "1");
        assert!(read_command_form(&cleared).expect("cleared environment"));

        let mut same_arg0 = Command::new("sh");
        same_arg0.arg0("sh");
        assert!(!read_command_form(&same_arg0).expect("argv[0] is the program"));

        let mut other_arg0 = Command::new("sh");
        other_arg0.arg0("-sh");
        assert_eq!(
            read_command_form(&other_arg0).expect_err("arg0").kind(),
            io::ErrorKind::InvalidInput
        );
    }

    /// An argument, a variable or a program that looks like the form's own
    /// lines cannot pose as them: every string is printed escaped.
    #[test]
    fn a_string_cannot_pose_as_the_command_form() {
        use std::process::Command;

        let forged = "x\n    env: CommandEnv {\n        clear: true,";
        let mut command = Command::new(forged);
        command.arg(forged).env("FORGED", forged);
        assert!(!read_command_form(&command).expect("forged"));
    }

    /// `execvp`'s search, as the macOS hook repeats it before the fork.
    #[test]
    fn a_program_is_searched_for_as_execvp_does() {
        let root = tempfile::tempdir().expect("tempdir");
        let (first, second) = (root.path().join("first"), root.path().join("second"));
        std::fs::create_dir_all(first.join("tool")).expect("a directory named tool");
        std::fs::create_dir_all(&second).expect("second");
        write_program(&first.join("probe"), 0o644);
        write_program(&second.join("probe"), 0o755);
        write_program(&second.join("tool"), 0o755);
        let path = std::env::join_paths([&first, &second]).expect("PATH");
        let search =
            |program: &str, path: Option<&std::ffi::OsStr>, cwd: Option<&std::path::Path>| {
                search_execvp_path(std::ffi::OsStr::new(program), path, cwd)
            };

        // The first executable regular file wins; a file without execute
        // permission and a directory of that name are passed over.
        assert_eq!(
            search("probe", Some(&path), None).expect("probe"),
            second.join("probe")
        );
        assert_eq!(
            search("tool", Some(&path), None).expect("tool"),
            second.join("tool")
        );
        // A name holding a `/` is not searched.
        assert_eq!(
            search("./probe", Some(&path), None).expect("path"),
            "./probe"
        );
        // An empty entry, or a relative one, is the directory the child
        // changes into, and the candidate stays relative.
        let relative = std::ffi::OsString::from(":second");
        assert_eq!(
            search("tool", Some(&relative), Some(root.path())).expect("relative"),
            "second/tool"
        );
        assert_eq!(
            search("probe", Some(std::ffi::OsStr::new("")), Some(&second)).expect("empty entry"),
            "./probe"
        );
        // Without a PATH, `_PATH_DEFPATH`.
        let shell = search("sh", None, None).expect("sh in /usr/bin:/bin");
        assert!(shell == "/usr/bin/sh" || shell == "/bin/sh", "{shell:?}");
        for missing in ["missing", ""] {
            assert_eq!(
                search(missing, Some(&path), None).expect_err(missing).kind(),
                io::ErrorKind::NotFound
            );
        }
    }

    /// The launch the macOS hook computes for a `Command` is what `std`
    /// itself execs for it: the same program, `argv` and environment, after
    /// variables are added, removed or cleared.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_command_launch_is_what_std_execs() {
        use ah_process_output::ReliableOutput as _;
        use std::os::unix::ffi::OsStrExt as _;
        use std::process::Command;

        let null_separated = |bytes: &[u8]| -> Vec<std::ffi::OsString> {
            bytes
                .split(|byte| *byte == 0)
                .filter(|entry| !entry.is_empty())
                .map(|entry| std::ffi::OsStr::from_bytes(entry).to_owned())
                .collect()
        };
        let output = |command: &mut Command| {
            let output = command.reliable_output().expect("run the command through std");
            assert!(output.status.success(), "{output:?}");
            output.stdout
        };
        let name_of = |entry: &std::ffi::OsString| -> std::ffi::OsString {
            let bytes = entry.as_bytes();
            let at = bytes.iter().position(|byte| *byte == b'=').unwrap_or(bytes.len());
            std::ffi::OsStr::from_bytes(&bytes[..at]).to_owned()
        };

        let removed = std::env::vars_os().next().map(|(name, _)| name).expect("a variable");
        let mut changed = Command::new("env");
        changed.arg("-0").env("AH_CHILD_FDS_ADDED", "a\nb").env_remove(&removed);
        let mut cleared = Command::new("/usr/bin/env");
        cleared.arg("-0").env_clear().env("AH_CHILD_FDS_ONLY", "1");
        for mut command in [changed, cleared] {
            let launch = CommandLaunch::from_command(&command).expect("launch");
            let execed: BTreeSet<_> = null_separated(&output(&mut command)).into_iter().collect();
            let computed: BTreeSet<_> = launch
                .env
                .iter()
                .map(|(name, value)| {
                    let mut entry = name.clone();
                    entry.push("=");
                    entry.push(value);
                    entry
                })
                .collect();
            assert_eq!(computed, execed, "{command:?}");
            assert!(
                !execed.iter().any(|entry| name_of(entry) == removed),
                "{command:?}"
            );
        }

        // The program `std` execs (the kernel's `/proc/self/exe`) and the
        // arguments it passes.
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "readlink /proc/$$/exe; printf '%s\\0' \"$0\" \"$@\"",
            "zero",
            "one two",
        ]);
        let launch = CommandLaunch::from_command(&command).expect("launch");
        let printed = output(&mut command);
        let newline = printed.iter().position(|byte| *byte == b'\n').expect("a line");
        let execed = std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&printed[..newline]));
        assert_eq!(
            std::fs::canonicalize(&launch.program).expect("the launch's program"),
            execed,
            "{launch:?}"
        );
        assert_eq!(
            launch.argv[..2],
            [std::ffi::OsString::from("sh"), "-c".into()]
        );
        assert_eq!(
            null_separated(&printed[newline + 1..]),
            ["zero", "one two"].map(std::ffi::OsString::from),
            "$0 and $@ are argv[3..], as std passed them"
        );
        assert_eq!(
            launch.argv[3..],
            ["zero", "one two"].map(std::ffi::OsString::from)
        );
    }

    /// A builder whose environment is exactly `vars`.
    fn builder(program: &str, vars: &[(&str, &std::ffi::OsStr)]) -> portable_pty::CommandBuilder {
        let mut builder = portable_pty::CommandBuilder::new(program);
        builder.env_clear();
        for (name, value) in vars {
            builder.env(name, value);
        }
        builder
    }

    fn write_program(path: &std::path::Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::write(path, "#!/bin/sh\nexit 0\n").expect("write program");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    }

    /// A relative program is found in the working directory first (where
    /// portable-pty asks only that it exists), then in the builder's `PATH`;
    /// an absolute one must be executable; `argv[0]` stays as given.
    #[test]
    fn a_launch_resolves_its_program_as_portable_pty_does() {
        let bin = tempfile::tempdir().expect("bin dir");
        let work = tempfile::tempdir().expect("work dir");
        let on_path = bin.path().join("agent-under-test");
        write_program(&on_path, 0o755);
        let in_cwd = work.path().join("local-tool");
        write_program(&in_cwd, 0o644);
        let vars = [
            ("PATH", bin.path().as_os_str()),
            ("HOME", work.path().as_os_str()),
        ];

        let mut by_path = builder("agent-under-test", &vars);
        by_path.cwd(work.path());
        let launch = PtyLaunch::from_builder(&by_path).expect("found in PATH");
        assert_eq!(launch.program, on_path.as_os_str());
        assert_eq!(
            launch.argv,
            vec![std::ffi::OsString::from("agent-under-test")]
        );
        assert_eq!(launch.cwd, work.path().as_os_str());

        let mut by_cwd = builder("local-tool", &vars);
        by_cwd.cwd(work.path());
        assert_eq!(
            PtyLaunch::from_builder(&by_cwd).expect("in cwd").program,
            in_cwd.as_os_str()
        );

        let missing = PtyLaunch::from_builder(&builder("no-such-program-anywhere", &vars))
            .expect_err("missing program");
        assert!(
            missing.to_string().contains("was not found in PATH"),
            "{missing:#}"
        );

        let absolute = in_cwd.to_str().expect("utf-8 path");
        let not_executable =
            PtyLaunch::from_builder(&builder(absolute, &vars)).expect_err("not executable");
        assert!(
            not_executable.to_string().contains("is not executable"),
            "{not_executable:#}"
        );

        let absolute = on_path.to_str().expect("utf-8 path");
        assert_eq!(
            PtyLaunch::from_builder(&builder(absolute, &vars)).expect("absolute").program,
            on_path.as_os_str()
        );
    }

    /// A working directory that is not a directory falls back to `HOME`; the
    /// environment is the builder's, with `SHELL` added only when it has
    /// none; the default program is a login shell.
    #[test]
    fn a_launch_falls_back_to_home_and_sets_shell_as_portable_pty_does() {
        let home = tempfile::tempdir().expect("home");
        let mut launch_builder = builder(
            "/bin/sh",
            &[
                ("HOME", home.path().as_os_str()),
                ("KEEP", std::ffi::OsStr::new("kept")),
            ],
        );
        launch_builder.cwd("/definitely/not/a/directory");
        let launch = PtyLaunch::from_builder(&launch_builder).expect("launch");
        assert_eq!(launch.cwd, home.path().as_os_str());
        assert_eq!(launch.program, "/bin/sh");
        let named = |env: &[(std::ffi::OsString, std::ffi::OsString)], name: &str| {
            env.iter()
                .find(|(entry, _)| entry == name)
                .map(|(_, value)| value.clone())
                .unwrap_or_else(|| panic!("{name} missing from {env:?}"))
        };
        assert_eq!(launch.env.len(), 3, "{:?}", launch.env);
        assert_eq!(named(&launch.env, "KEEP"), "kept");
        assert_eq!(named(&launch.env, "HOME"), home.path().as_os_str());
        assert_eq!(
            named(&launch.env, "SHELL"),
            launch_builder.get_shell().as_str()
        );

        launch_builder.env("SHELL", "/the/builders/own/shell");
        let env = PtyLaunch::from_builder(&launch_builder).expect("launch").env;
        assert_eq!(named(&env, "SHELL"), "/the/builders/own/shell");

        let mut login = portable_pty::CommandBuilder::new_default_prog();
        login.env_clear();
        login.env("SHELL", "/bin/sh");
        login.env("HOME", home.path());
        let launch = PtyLaunch::from_builder(&login).expect("login shell");
        assert_eq!(launch.program, "/bin/sh");
        assert_eq!(launch.argv, vec![std::ffi::OsString::from("-sh")]);
    }

    /// Run `builder` in a PTY through portable-pty's own spawn and return
    /// what it printed.
    #[cfg(target_os = "linux")]
    fn run_through_portable_pty(builder: portable_pty::CommandBuilder) -> Vec<u8> {
        use std::io::Read as _;
        let pair = portable_pty::native_pty_system()
            .openpty(portable_pty::PtySize::default())
            .expect("open a PTY");
        let mut child = pair.slave.spawn_command(builder).expect("portable-pty spawn");
        drop(pair.slave);
        let mut output = Vec::new();
        pair.master
            .try_clone_reader()
            .expect("PTY reader")
            .read_to_end(&mut output)
            .expect("read the child's output");
        child.wait().expect("reap the child");
        output
    }

    /// The launch the macOS spawn computes is what portable-pty execs for the
    /// recorder's own command builder: the same program, the same
    /// environment (every entry that a terminal passes through unchanged)
    /// and the same working directory.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_launch_is_what_portable_pty_execs_for_the_recorders_command() {
        let work = tempfile::tempdir().expect("work dir");
        let work_dir = work.path().canonicalize().expect("canonical work dir");
        let config = crate::pty::PtyRecorderConfig {
            cwd: Some(work_dir.clone()),
            env_vars: vec![("AH_CHILD_FDS_PROBE".to_string(), "launch".to_string())],
            ..Default::default()
        };
        let build = |program: &str, args: &[&str]| {
            let args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
            crate::pty::PtyRecorder::build_pty_command(program, &args, &config)
        };

        let env_builder = build("env", &["-0"]);
        let launch = PtyLaunch::from_builder(&env_builder).expect("launch");
        assert_eq!(
            launch.argv,
            vec![std::ffi::OsString::from("env"), "-0".into()]
        );
        assert_eq!(launch.cwd, work_dir.as_os_str());
        // A value holding a line break comes back with the terminal's `\r`
        // added; only those are left out of the comparison.
        let plain = |entry: &[u8]| !entry.contains(&b'\n') && !entry.contains(&b'\r');
        let printed: BTreeSet<Vec<u8>> = run_through_portable_pty(env_builder)
            .split(|byte| *byte == 0)
            .filter(|entry| !entry.is_empty() && plain(entry))
            .map(<[u8]>::to_vec)
            .collect();
        let computed: BTreeSet<Vec<u8>> = launch
            .env
            .iter()
            .map(|(name, value)| {
                use std::os::unix::ffi::OsStrExt as _;
                [name.as_bytes(), b"=", value.as_bytes()].concat()
            })
            .filter(|entry| plain(entry))
            .collect();
        assert!(computed.contains(&b"AH_CHILD_FDS_PROBE=launch"[..].to_vec()));
        assert_eq!(printed, computed);

        let printed_dir = run_through_portable_pty(build("pwd", &["-P"]));
        assert_eq!(
            String::from_utf8_lossy(&printed_dir).trim_end(),
            work_dir.to_string_lossy()
        );

        let exe_builder = build("readlink", &["/proc/self/exe"]);
        let program = PtyLaunch::from_builder(&exe_builder).expect("launch").program;
        let printed_exe = run_through_portable_pty(exe_builder);
        assert_eq!(
            std::path::Path::new(String::from_utf8_lossy(&printed_exe).trim_end())
                .canonicalize()
                .expect("canonical printed exe"),
            std::path::Path::new(&program).canonicalize().expect("canonical program"),
        );
    }
}

/// The macOS spawn, end to end: the concurrent-spawn proof of #666 and the
/// controlling terminal the two-step spawn must still give the child. They
/// run in the macOS leg of CI (`.github/workflows/ci.yml`, job `test`,
/// `Rust tests | aarch64-darwin`).
#[cfg(all(test, target_os = "macos"))]
mod macos_tests {
    use crate::pty::{PtyEvent, PtyRecorder, PtyRecorderConfig};
    use std::os::fd::{AsRawFd as _, OwnedFd};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    /// How many children each test spawns while descriptors arrive.
    const ROUNDS: usize = 40;

    /// The descriptors process `pid` has open, in order (`proc_pidinfo`,
    /// `PROC_PIDLISTFDS`, `<sys/proc_info.h>`).
    fn open_descriptors(pid: u32) -> Vec<i32> {
        let mut entries = vec![
            libc::proc_fdinfo {
                proc_fd: 0,
                proc_fdtype: 0,
            };
            4096
        ];
        let entry_size = std::mem::size_of::<libc::proc_fdinfo>();
        let capacity = libc::c_int::try_from(entries.len() * entry_size).expect("buffer size");
        let pid = libc::c_int::try_from(pid).expect("pid");
        // SAFETY: a writable buffer of `capacity` bytes.
        let written = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDLISTFDS,
                0,
                entries.as_mut_ptr().cast(),
                capacity,
            )
        };
        assert!(
            written > 0,
            "proc_pidinfo({pid}): {}",
            std::io::Error::last_os_error()
        );
        entries.truncate(usize::try_from(written).expect("size") / entry_size);
        let mut fds: Vec<i32> = entries.iter().map(|entry| entry.proc_fd).collect();
        fds.sort_unstable();
        fds
    }

    /// A descriptor received over `SCM_RIGHTS`, which macOS cannot mark
    /// close-on-exec as it arrives (no `MSG_CMSG_CLOEXEC`).
    fn received_descriptor() -> OwnedFd {
        let (sender, receiver) = UnixStream::pair().expect("socket pair");
        let file = std::fs::File::open("/dev/null").expect("open /dev/null");
        crate::pty_utils::send_fds(&sender, &[file.as_raw_fd()], b"x").expect("send");
        let mut payload = [0u8; 1];
        let (mut received, _) =
            crate::pty_utils::recv_fds(&receiver, 1, &mut payload).expect("receive");
        received.pop().expect("one descriptor")
    }

    fn write_test_log(test_name: &str, contents: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "ah-recorder-child-fds-{test_name}-{}.log",
            std::process::id()
        ));
        std::fs::write(&path, contents).expect("write test log");
        path
    }

    /// #666: spawns a child with `spawn` [`ROUNDS`] times while another
    /// thread accepts relay connections and receives descriptors — each of
    /// which macOS creates inheritable and marks only afterwards, if at all —
    /// and fails unless every child holds exactly descriptors 0, 1 and 2. A
    /// received descriptor that is still inheritable at every spawn is held
    /// throughout, so a spawn without `POSIX_SPAWN_CLOEXEC_DEFAULT` fails
    /// here deterministically, not only when the race is lost. `spawn`
    /// returns the child's pid and ends the child when the closure it returns
    /// is called.
    fn assert_children_hold_only_descriptors_0_1_2(
        test_name: &str,
        mut spawn: impl FnMut() -> (u32, Box<dyn FnOnce()>),
    ) {
        let inheritable = received_descriptor();
        // SAFETY: an open descriptor.
        let flags = unsafe { libc::fcntl(inheritable.as_raw_fd(), libc::F_GETFD) };
        assert_eq!(
            flags & libc::FD_CLOEXEC,
            0,
            "the received descriptor must start inheritable"
        );

        let directory = tempfile::Builder::new()
            .prefix("ahfd")
            .tempdir_in("/tmp")
            .expect("socket directory");
        let address = directory.path().join("relay");
        let listener = UnixListener::bind(&address).expect("bind the relay listener");
        let stop = Arc::new(AtomicBool::new(false));
        let churned = Arc::new(AtomicUsize::new(0));
        let churn = {
            let (stop, churned) = (Arc::clone(&stop), Arc::clone(&churned));
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let Ok(client) = UnixStream::connect(&address) else {
                        continue;
                    };
                    let Ok((accepted, _)) = listener.accept() else {
                        continue;
                    };
                    let file = std::fs::File::open("/dev/null").expect("open /dev/null");
                    if crate::pty_utils::send_fds(&client, &[file.as_raw_fd()], b"y").is_ok() {
                        let mut payload = [0u8; 1];
                        let _held = crate::pty_utils::recv_fds(&accepted, 1, &mut payload);
                    }
                    churned.fetch_add(1, Ordering::Relaxed);
                }
            })
        };

        let mut log = format!("received descriptor {}\n", inheritable.as_raw_fd());
        let mut leaked = None;
        for round in 0..ROUNDS {
            let (pid, end) = spawn();
            let fds = open_descriptors(pid);
            end();
            log.push_str(&format!("round={round} pid={pid} fds={fds:?}\n"));
            if fds != [0, 1, 2] && leaked.is_none() {
                leaked = Some((round, fds));
            }
        }
        stop.store(true, Ordering::Relaxed);
        // Unblock a pending accept so the thread sees the flag.
        let _ = UnixStream::connect(directory.path().join("relay"));
        churn.join().expect("the churn thread must not panic");
        log.push_str(&format!("churned={}\n", churned.load(Ordering::Relaxed)));
        let log_path = write_test_log(test_name, &log);
        if let Some((round, fds)) = leaked {
            panic!(
                "round {round}: the child held {fds:?}, not exactly [0, 1, 2]; log={} ({} bytes)",
                log_path.display(),
                std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or_default()
            );
        }
        drop(inheritable);
    }

    /// Every PTY child holds exactly its allowlist — the slave as 0, 1 and
    /// 2 — while descriptors arrive on another thread.
    #[test]
    fn a_pty_child_holds_only_its_allowlist_while_descriptors_arrive_on_another_thread() {
        assert_children_hold_only_descriptors_0_1_2("pty-allowlist-under-concurrency", || {
            let (recorder, _events) = PtyRecorder::spawn(
                "/bin/sleep",
                &["30".to_string()],
                PtyRecorderConfig::default(),
            )
            .expect("spawn a PTY child");
            let pid = recorder.child_pid().expect("the child's pid");
            let end = move || {
                let (capture, mut killer, _controller) = recorder.start_capture_and_get_killer();
                let _ = killer.kill();
                let _ = capture.join();
            };
            (pid, Box::new(end) as Box<dyn FnOnce()>)
        });
    }

    /// Every child spawned through [`super::only_standard_streams`] — the
    /// recorder's self-tests, sandbox probe and `plutil` — holds exactly its
    /// standard streams while descriptors arrive on another thread. `std`
    /// alone hands such a child the received descriptor. The program is a
    /// bare name, so it is found through `PATH` as `std` would find it.
    #[test]
    fn a_command_child_holds_only_its_standard_streams_while_descriptors_arrive_on_another_thread()
    {
        assert_children_hold_only_descriptors_0_1_2("standard-streams-under-concurrency", || {
            let mut command = std::process::Command::new("sleep");
            command
                .arg("30")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let mut child = super::only_standard_streams(&mut command)
                .expect("prepare the spawn")
                .spawn()
                .expect("spawn the child");
            let pid = child.id();
            let end = move || {
                let _ = child.kill();
                let _ = child.wait();
            };
            (pid, Box::new(end) as Box<dyn FnOnce()>)
        });
    }

    /// A child given only its standard streams still gets the command's
    /// working directory, environment changes and arguments: the hook execs
    /// what `std` would have.
    #[test]
    fn a_command_child_runs_as_std_would_have_run_it() {
        use ah_process_output::ReliableOutput as _;
        let directory = tempfile::tempdir().expect("working directory");
        let mut command = std::process::Command::new("sh");
        command
            .args([
                "-c",
                "pwd -P; printf '%s|%s|%s\\n' \"$AH_CHILD_FDS_ADDED\" \"${HOME-unset}\" \"$0\"",
                "zero",
            ])
            .env("AH_CHILD_FDS_ADDED", "added")
            .env_remove("HOME")
            .current_dir(directory.path())
            .stdin(std::process::Stdio::null());
        let output = super::only_standard_streams(&mut command)
            .expect("prepare the spawn")
            .reliable_output()
            .expect("run the child");
        let printed = String::from_utf8_lossy(&output.stdout).into_owned();
        let expected = format!(
            "{}\nadded|unset|zero\n",
            std::fs::canonicalize(directory.path()).expect("canonical").display()
        );
        let log_path = write_test_log("runs-as-std-would", &format!("{output:?}\n{printed}"));
        assert!(
            output.status.success() && printed == expected,
            "expected {expected:?}; log={} ({} bytes)",
            log_path.display(),
            std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or_default()
        );
    }

    /// The two-step spawn still makes the child a session leader with the
    /// PTY as its controlling terminal: `/dev/tty` opens only then.
    #[test]
    fn a_pty_child_has_the_pty_as_its_controlling_terminal() {
        let (recorder, mut events) = PtyRecorder::spawn(
            "/bin/sh",
            &[
                "-c".to_string(),
                "exec 3</dev/tty && printf ctty-ok".to_string(),
            ],
            PtyRecorderConfig::default(),
        )
        .expect("spawn a PTY child");
        let (capture, _killer, _controller) = recorder.start_capture_and_get_killer();
        let mut output = Vec::new();
        let mut exit = None;
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            match events.blocking_recv() {
                Some(PtyEvent::Data(data)) => output.extend_from_slice(&data),
                Some(PtyEvent::Exit { code, .. }) => {
                    exit = Some(code);
                    break;
                }
                Some(_) => {}
                None => break,
            }
        }
        let _ = capture.join();
        let output = String::from_utf8_lossy(&output).into_owned();
        let log_path = write_test_log("controlling-terminal", &format!("exit={exit:?}\n{output}"));
        assert!(
            exit == Some(Some(0)) && output.contains("ctty-ok"),
            "the PTY child has no controlling terminal; log={} ({} bytes)",
            log_path.display(),
            std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or_default()
        );
    }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A dedicated supervisor for a command whose stdio is inherited (including a
//! controlling PTY). Unlike a process group, Linux subreaper adoption retains
//! double-forked descendants after `setsid()`. This process owns only this
//! command: never turn a multi-session daemon into its subreaper.
//!
//! macOS uses the same identity-validated descendant walker, remembering
//! members before signalling their parents. It has no subreaper: a process
//! that double-forks between observations can escape discovery. This is the
//! documented snapshot-containment limitation, not evidence of full isolation.
//!
//! ## Stop requests
//!
//! The supervisor shares the command's process group, so a tool's `kill 0`
//! (or `trap 'kill 0' EXIT`) reaches it as well as the tree. Such a signal
//! must not retire the tree: only the supervisor's parent (the recorder)
//! decides that, or the terminal's hangup. Two ways tell them apart:
//!
//! - **The stop channel** ([`StopChannel`]): the parent makes a private FIFO,
//!   names it to the supervisor in [`STOP_CHANNEL_ENV`], and writes each
//!   request (the signal number, one byte) to it before it sends the signal.
//!   The supervisor acts on what the channel says; a `SIGTERM`, `SIGHUP` or
//!   `SIGUSR1` only wakes it to read the channel, whoever sent it. The
//!   variable is removed from the command's environment and the descriptor
//!   is close-on-exec, so nothing in the tree is handed the channel; once
//!   open, the supervisor removes the FIFO and its directory, so a parent
//!   that dies leaves nothing in the temporary directory. This is what the
//!   recorder does.
//! - **The sender** (`si_pid`), without a channel: a `kill(2)` from the
//!   parent is a request. Linux reports each pending signal's own sender,
//!   but drops a second copy of a signal already pending, sender and all.
//!   Darwin reports the sender only of a signal delivered at once: one that
//!   was pending — the supervisor's signals are blocked between its waits —
//!   reads `si_pid` 0, or the pid of a child whose exit, stop or continue
//!   was posted meanwhile, so a parent's stop that waited is dropped
//!   ([`DeferredSignals::wait_from`]).
//!
//! Either way a terminal hangup retires the tree. Linux reads it from the
//! signal (`SIGHUP` with `si_code` `SI_KERNEL`). Darwin's signal cannot tell
//! it — a hangup names the process that closed the terminal, and a stray
//! `kill -HUP 0` that was pending reads 0 — so on macOS any `SIGHUP` only
//! makes the supervisor ask its controlling terminal (the standard stream that
//! is it), and the tree is retired once that reports `POLLHUP`, which no
//! signal can fake (`Hangup`). A supervisor with no such stream retires on
//! no hangup there.
//!
//! The supervisor's own stops of the tree are marked as tree-wide, so a
//! forwarding launcher in the tree (`ah agent start` waiting for its agent)
//! does not pass on a stop its command was sent too: on Linux with
//! [`crate::walk::TREE_SIGNAL`]; on macOS, which has no queued signals, by
//! writing each one down before sending it in a private record named to the
//! command in [`crate::tree_stops::TREE_STOP_RECORD_ENV`]
//! ([`crate::tree_stops`]).

use crate::deferral::DeferredSignals;
use crate::retirement::{Retirement, RetirementState, Subreaper};
use crate::walk::{Guard, Walker, start_time};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::{
    ffi::OsString,
    io,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

/// Private re-exec mode, handled before the application's runtime starts.
pub const ARGUMENT: &str = "__ah-supervise-command-tree";

/// How long the members of a retired tree get to act on the graceful signal
/// before `SIGKILL` (`specs/CLI/server.md` § "Signals and exit status").
///
/// It must cover what a tree is specified to do after a stop: the agent's own
/// clean-up, then the forwarding launch's settlement of its session row,
/// which records the session's Git end (several `git` processes) before the
/// row is written, and its exit with the agent's status. With 2 s, a
/// recorder-wrapped `ah agent start` on a loaded macOS host (load 50 on 16
/// cores) was still running those `git` processes when the `SIGKILL` came:
/// the Git end was lost and the recorder reported 137 instead of the agent's
/// own code. A tree that ends sooner is not held back by it.
pub const GRACE: Duration = Duration::from_secs(5);
/// How long the kernel then gets to finish the members after `SIGKILL`.
const KILL_BUDGET: Duration = Duration::from_secs(2);

/// The environment variable through which a parent names its
/// [`StopChannel`] to the supervisor it starts (a FIFO's path). The
/// supervisor removes it from the command's environment.
pub const STOP_CHANNEL_ENV: &str = "AH_COMMAND_SUPERVISOR_STOP_CHANNEL";

/// The requests a [`StopChannel`] carries, as the signals that would ask for
/// them: `SIGTERM` and `SIGHUP` retire the tree with that signal, `SIGUSR1`
/// cuts the retirement's grace short.
const REQUESTS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGHUP, libc::SIGUSR1];

/// The prefix of a [`StopChannel`]'s private directory, and the FIFO's name
/// in it: the supervisor removes only a directory so named.
const CHANNEL_DIRECTORY_PREFIX: &str = "ah-supervisor-stop-";
const CHANNEL_FIFO_NAME: &str = "stop";

/// The parent's end of the channel through which it asks the command
/// supervisor it starts to stop (see the [module](self) documentation): a
/// FIFO in a private (0700) temporary directory. The supervisor removes the
/// directory as soon as it has opened its end (the open descriptors keep the
/// FIFO working), so a parent that dies without dropping this leaves nothing
/// behind once its supervisor has started; dropping this removes it
/// otherwise.
///
/// Hand [`Self::env`] to the supervisor, then for each request call
/// [`Self::request`] and send the supervisor the same signal: on Linux the
/// signal is what wakes it, on Darwin the channel does too.
///
/// The channel tells the parent's requests from stray signals, not from a
/// hostile process: a process of the same user that finds the path (it is
/// in the supervisor's environment) could write a request, which grants it
/// nothing it lacks — it could signal the tree's processes directly.
#[derive(Debug)]
pub struct StopChannel {
    /// Owns the directory; removing it removes the FIFO (unless the
    /// supervisor already has).
    _directory: tempfile::TempDir,
    path: PathBuf,
    /// Opened for reading and writing, so a request written before the
    /// supervisor opens its end waits in the FIFO instead of failing.
    fd: OwnedFd,
}

impl StopChannel {
    /// Make the FIFO and open the parent's end (non-blocking, close-on-exec).
    pub fn new() -> io::Result<Self> {
        // 0700 whatever the umask: `tempfile` applies a mode only when given
        // one, and leaves the directory to the umask otherwise (0755 under
        // the usual 022), which would let another user list the channel.
        let directory = tempfile::Builder::new()
            .prefix(CHANNEL_DIRECTORY_PREFIX)
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir()?;
        let path = directory.path().join(CHANNEL_FIFO_NAME);
        let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in temp path"))?;
        // SAFETY: a valid NUL-terminated path.
        if unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = open_fifo(&path)?;
        Ok(Self {
            _directory: directory,
            path,
            fd,
        })
    }

    /// The variable and value that name this channel to the supervisor.
    pub fn env(&self) -> (&'static str, &Path) {
        (STOP_CHANNEL_ENV, &self.path)
    }

    /// Ask for `signal`'s stop (`SIGTERM`, `SIGHUP` or `SIGUSR1`). Then send
    /// the supervisor the signal itself.
    pub fn request(&self, signal: libc::c_int) -> io::Result<()> {
        let byte =
            u8::try_from(signal)
                .ok()
                .filter(|_| REQUESTS.contains(&signal))
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("signal {signal} is not a supervisor stop request"),
                    )
                })?;
        loop {
            // SAFETY: a one-byte write from a valid buffer to our descriptor.
            let written = unsafe { libc::write(self.fd.as_raw_fd(), [byte].as_ptr().cast(), 1) };
            if written == 1 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EINTR) {
                return Err(error);
            }
        }
    }
}

/// Open the FIFO at `path` for reading and writing, non-blocking and
/// close-on-exec, and check that it is one. Read-write keeps a writer on it
/// for as long as it is open, so neither end blocks or sees end-of-file
/// (`open(2)` of a FIFO with `O_RDWR` is supported by Linux and Darwin,
/// though POSIX leaves it unspecified).
fn open_fifo(path: &Path) -> io::Result<OwnedFd> {
    let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in FIFO path"))?;
    // SAFETY: a valid NUL-terminated path; the descriptor is owned below.
    let raw = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if raw == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `open` returned a new descriptor that nothing else owns.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let stat = fstat(fd.as_raw_fd())?;
    if stat.st_mode & libc::S_IFMT != libc::S_IFIFO {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "supervisor stop channel is not a FIFO",
        ));
    }
    Ok(fd)
}

/// `fstat(2)` of `fd`.
fn fstat(fd: libc::c_int) -> io::Result<libc::stat> {
    // SAFETY: plain data, filled by fstat.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: a descriptor the caller owns and a valid output buffer.
    if unsafe { libc::fstat(fd, &mut stat) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stat)
}

/// `lstat(2)` of `path`.
fn lstat(path: &Path) -> io::Result<libc::stat> {
    let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))?;
    // SAFETY: plain data, filled by lstat.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: a valid NUL-terminated path and output buffer.
    if unsafe { libc::lstat(c_path.as_ptr(), &mut stat) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stat)
}

/// The supervisor's end of a [`StopChannel`].
#[derive(Debug)]
struct StopRequests(OwnedFd);

impl StopRequests {
    /// Open the channel [`STOP_CHANNEL_ENV`] names, if any. A channel that
    /// cannot be opened is not used: the supervisor then falls back to
    /// reading the sender of each signal, which still accepts its parent's
    /// signals in all but the case the channel exists for. It has no logger
    /// to report the failure to (its stderr is the agent's terminal).
    fn from_env() -> Option<Self> {
        let path = std::env::var_os(STOP_CHANNEL_ENV)?;
        Self::open(Path::new(&path)).ok()
    }

    /// Open the channel at `path`, then remove it from the filesystem: the
    /// parent's descriptor and ours keep the FIFO working, and nothing is
    /// left in the temporary directory if the parent dies without cleaning
    /// up. Only the FIFO just opened (the same inode) and an empty directory
    /// named as [`StopChannel::new`] names it are removed; a failure to
    /// remove them only leaves them to the parent.
    fn open(path: &Path) -> io::Result<Self> {
        let fd = open_fifo(path)?;
        let opened = fstat(fd.as_raw_fd())?;
        let named_as_ours = path.file_name().is_some_and(|name| name == CHANNEL_FIFO_NAME)
            && path
                .parent()
                .and_then(Path::file_name)
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(CHANNEL_DIRECTORY_PREFIX));
        if named_as_ours {
            // Still the FIFO we opened, not something put in its place.
            let same = lstat(path)
                .is_ok_and(|named| (named.st_dev, named.st_ino) == (opened.st_dev, opened.st_ino));
            if same && std::fs::remove_file(path).is_ok() {
                if let Some(directory) = path.parent() {
                    let _ = std::fs::remove_dir(directory);
                }
            }
        }
        Ok(Self(fd))
    }

    /// Read every request waiting, and return the one to act on: `SIGUSR1`
    /// over the others, else the first; `0` for none.
    fn take(&self) -> io::Result<libc::c_int> {
        let mut requested = 0;
        let mut buffer = [0u8; 64];
        loop {
            // SAFETY: reads into a valid buffer from our descriptor.
            let read =
                unsafe { libc::read(self.0.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
            if read > 0 {
                for &byte in &buffer[..read as usize] {
                    requested = strongest(requested, libc::c_int::from(byte));
                }
                continue;
            }
            if read == 0 {
                // No writer is left: impossible while we hold one.
                return Ok(requested);
            }
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::EAGAIN) => return Ok(requested),
                _ => return Err(error),
            }
        }
    }
}

/// Of a request already chosen and a new one, the one to act on: `SIGUSR1`
/// (hurry) over the others, else the first. Anything that is not a request is
/// ignored.
fn strongest(chosen: libc::c_int, next: libc::c_int) -> libc::c_int {
    if !REQUESTS.contains(&next) || chosen == libc::SIGUSR1 {
        chosen
    } else if next == libc::SIGUSR1 || chosen == 0 {
        next
    } else {
        chosen
    }
}

/// How the supervisor tells its terminal's hangup (see the [module](self)
/// documentation). Linux reads it from the signal (`SI_KERNEL`, in
/// [`DeferredSignals::wait_from`]); this holds nothing there.
///
/// Darwin's `siginfo_t` cannot tell it: a hangup reports the pid of the
/// process that closed the terminal, and any signal that was pending reports
/// `si_pid` 0. So on Darwin a delivered `SIGHUP` only rings
/// ([`DeferredSignals::take_hangup_doorbell`]), and the supervisor asks its
/// controlling terminal: once the terminal has hung up, `poll(2)` on it
/// reports `POLLHUP` (measured on Darwin 25.5 for a PTY whose master was
/// closed; a descriptor of `/dev/tty` itself cannot be polled there, so the
/// standard stream that is the controlling terminal is used). From the first
/// ring on, every wake asks again, so a hangup whose `SIGHUP` came before the
/// terminal's state is still caught. A supervisor none of whose standard
/// streams is its controlling terminal cannot confirm a hangup, and retires
/// on none: a stray `SIGHUP` is then all it could be told.
#[derive(Debug, Default)]
struct Hangup {
    /// The controlling terminal (a close-on-exec duplicate of the standard
    /// stream that is it).
    #[cfg(target_os = "macos")]
    terminal: Option<OwnedFd>,
    /// A `SIGHUP` was delivered and the terminal has not confirmed it yet.
    #[cfg(target_os = "macos")]
    rung: bool,
}

impl Hangup {
    /// Find the controlling terminal among the standard streams.
    fn watch() -> Self {
        #[cfg(target_os = "macos")]
        {
            // SAFETY: plain syscalls on the standard descriptors; the
            // duplicate is owned below.
            let terminal = (0..=2).find_map(|fd| unsafe {
                if libc::isatty(fd) != 1 || libc::tcgetsid(fd) != libc::getsid(0) {
                    return None;
                }
                let copy = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3);
                (copy >= 0).then(|| OwnedFd::from_raw_fd(copy))
            });
            Self {
                terminal,
                rung: false,
            }
        }
        #[cfg(not(target_os = "macos"))]
        Self::default()
    }

    /// After a wait: `SIGHUP` once the terminal confirms a hangup that a
    /// `SIGHUP` rang for; otherwise `0`.
    fn confirmed(&mut self, signals: &DeferredSignals) -> libc::c_int {
        #[cfg(target_os = "macos")]
        {
            if signals.take_hangup_doorbell() {
                self.rung = true;
            }
            let Some(terminal) = self.terminal.as_ref().filter(|_| self.rung) else {
                return 0;
            };
            let mut poll = libc::pollfd {
                fd: terminal.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd; a zero timeout only reads the state
            // (it consumes no input).
            let ready = unsafe { libc::poll(&mut poll, 1, 0) };
            if ready > 0 && poll.revents & libc::POLLHUP != 0 {
                self.rung = false;
                return libc::SIGHUP;
            }
            0
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = signals;
            0
        }
    }
}

/// Wait up to `timeout` for the next stop request (see the [module](self)
/// documentation): from `requests` when the parent handed one over, otherwise
/// a signal `parent` sent. A terminal hangup counts either way (`hangup`
/// confirms it on Darwin). `0` when the wait ended without a request.
fn next_request(
    signals: &DeferredSignals,
    timeout: Duration,
    parent: libc::pid_t,
    requests: Option<&StopRequests>,
    hangup: &mut Hangup,
) -> io::Result<libc::c_int> {
    let Some(requests) = requests else {
        let request = signals.wait_from(timeout, Some(parent), None)?;
        return Ok(strongest(request, hangup.confirmed(signals)));
    };
    // Every deferred signal is a doorbell here: it ends the wait, and the
    // channel says whether it was a request.
    let request = signals.wait_from(timeout, None, Some(requests.0.as_fd()))?;
    let request = strongest(request, hangup.confirmed(signals));
    Ok(strongest(request, requests.take()?))
}

/// The dispositions the supervisor changes for itself — `SIGINT` and
/// `SIGQUIT` ignored, `SIGCHLD` not ignored — as it inherited them, to give
/// the command back exactly what it would have inherited: a background job's
/// ignored `SIGINT` stays ignored in it.
struct Inherited([(libc::c_int, libc::sigaction); 3]);

impl Inherited {
    fn save() -> io::Result<Self> {
        let mut saved = [(libc::SIGINT, unsafe {
            std::mem::zeroed::<libc::sigaction>()
        }); 3];
        for ((signal, action), wanted) in
            saved.iter_mut().zip([libc::SIGINT, libc::SIGQUIT, libc::SIGCHLD])
        {
            *signal = wanted;
            // SAFETY: a null new action only queries.
            if unsafe { libc::sigaction(wanted, std::ptr::null(), action) } == -1 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(Self(saved))
    }

    fn ignored(&self, wanted: libc::c_int) -> bool {
        self.0
            .iter()
            .any(|(signal, action)| *signal == wanted && action.sa_sigaction == libc::SIG_IGN)
    }

    /// An async-signal-safe hook for `CommandExt::pre_exec`.
    fn child_restore_hook(&self) -> impl FnMut() -> io::Result<()> + Send + Sync + 'static + use<> {
        let saved = self.0;
        move || {
            for (signal, action) in &saved {
                // SAFETY: restoring what sigaction returned; async-signal-safe.
                if unsafe { libc::sigaction(*signal, action, std::ptr::null_mut()) } == -1 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        }
    }
}

/// How a supervised command ended.
#[derive(Debug, PartialEq, Eq)]
pub struct Exit {
    /// Process exit code for the supervisor. A signal-killed command reports
    /// `128 + signal` (TERM = 143, KILL = 137); normal exits retain their code.
    /// This deliberately replaces portable-pty's generic signal exit code of 1.
    /// A root that never exited within the retirement budget reports 1; a
    /// command that could not be started reports 127 (not found) or 126.
    pub code: i32,
    /// [`RetirementState::TimedOut`] lists remembered descendants not proven
    /// exited when the post-KILL budget expired. It is never [`RetirementState::Pending`].
    pub retirement: RetirementState,
}

/// Run before starting runtime threads. The supervisor has no logger and its
/// stderr is the agent's terminal: the caller reports [`Exit::retirement`]
/// (lifecycle signals stay blocked, so it may start logging threads) and exits
/// with [`Exit::code`].
pub fn run_if_requested() -> io::Result<Option<Exit>> {
    run_if_requested_observed(|_| {})
}

/// Trusted lifecycle observations, delivered before descendant retirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandEvent {
    /// The command successfully crossed exec (Command::spawn's error pipe).
    Started,
    /// The command exited; remaining descendants have not been signalled yet.
    BeforeTeardown,
    /// The command could not be executed.
    NotStarted,
}

/// As [`run_if_requested`], with an observer in the owning supervisor. The
/// observer must finish promptly and must not spawn runtime threads.
pub fn run_if_requested_observed(observer: impl FnMut(CommandEvent)) -> io::Result<Option<Exit>> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new(ARGUMENT)) {
        return Ok(None);
    }
    let args: Vec<_> = args.collect();
    let (program, arguments) = args
        .split_first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing supervised command"))?;
    let mut command = Command::new(program);
    command.args(arguments);
    supervise_command(command, observer).map(Some)
}

/// Executable for private re-exec. Linux's magic link keeps naming this image
/// even after a package upgrade unlinks it (current_exe then ends in deleted).
pub fn executable() -> io::Result<std::path::PathBuf> {
    #[cfg(target_os = "linux")]
    {
        Ok("/proc/self/exe".into())
    }
    #[cfg(not(target_os = "linux"))]
    {
        std::env::current_exe()
    }
}

fn exit_code(status: i32) -> i32 {
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else {
        128 + libc::WTERMSIG(status)
    }
}

/// A command that could not be started: named on the agent's terminal, with
/// a shell's status — 127 when it does not exist, 126 when it exists but
/// cannot be executed (POSIX "Command Search and Execution").
fn not_started(program: &OsString, error: &io::Error) -> Exit {
    use std::io::Write;
    let _ = writeln!(
        io::stderr(),
        "ah: cannot run {}: {error}",
        program.to_string_lossy()
    );
    Exit {
        code: if error.kind() == io::ErrorKind::NotFound {
            127
        } else {
            126
        },
        retirement: RetirementState::Complete,
    }
}

/// Run one configured command from a fresh, single-threaded supervisor.
/// Used by the sandbox setup helper too, so both teardown boundaries deliver
/// the same lifecycle observation. Never call from a multithreaded runtime.
pub fn supervise_command(
    mut command: Command,
    mut observer: impl FnMut(CommandEvent),
) -> io::Result<Exit> {
    let program = command.get_program().to_os_string();
    let parent = unsafe { libc::getppid() };
    // The channel is this supervisor's alone: a supervisor the command
    // starts in turn must not read (and so take) its requests.
    let requests = StopRequests::from_env();
    command.env_remove(STOP_CHANNEL_ENV);
    // A recorded launch fed from a pipe hands that pipe to its command: the
    // supervisor keeps the terminal as its own fd 0 (its controlling terminal
    // and its hangup watch), and the command reads the caller's stream
    // (`crate::stdin_handoff`).
    crate::stdin_handoff::give_to(&mut command)?;
    let mut hangup = Hangup::watch();
    let inherited = Inherited::save()?;
    // An inherited SIG_IGN would auto-reap the root and lose its status; it
    // is reset before deferral, so SIGCHLD is deferred (and so wakes us).
    if inherited.ignored(libc::SIGCHLD)
        && unsafe { libc::signal(libc::SIGCHLD, libc::SIG_DFL) } == libc::SIG_ERR
    {
        return Err(io::Error::last_os_error());
    }
    // This is a private process which exits immediately after returning. Keep
    // signals blocked through return so late requests cannot replace its code.
    // A signal the supervisor inherited ignored (`nohup`: SIGHUP) stays
    // ignored, and so never requests a retirement.
    let signals = std::mem::ManuallyDrop::new(DeferredSignals::new()?);
    let _adoption = Subreaper::acquire()?;
    let pid = unsafe { libc::getpid() };
    let started = start_time(pid).ok_or_else(|| io::Error::other("cannot identify supervisor"))?;
    let mut guard = Guard::unarmed();
    if !guard.arm(pid, started) {
        return Err(io::Error::other("cannot validate supervisor containment"));
    }
    let mut walker = Walker::with_capacity(64);
    // The agent keeps the original foreground group and terminal job
    // control. Ctrl-C/QUIT go to it, never authorize tree teardown here.
    for signal in [libc::SIGINT, libc::SIGQUIT] {
        if unsafe { libc::signal(signal, libc::SIG_IGN) } == libc::SIG_ERR {
            return Err(io::Error::last_os_error());
        }
    }
    // Darwin has no queued signals, so the retirement's signals cannot be
    // marked tree-wide (`walk::TREE_SIGNAL`), and a signal's sender is not
    // reported once it was pending: write each one down before it is sent
    // (`crate::tree_stops`), and name the record to the command, so a
    // forwarding launcher in the tree (`ah agent start` waiting for its
    // agent) does not pass on a stop its child was sent too. A record the
    // supervisor cannot make is not named (a record inherited from an outer
    // supervisor is not this one's): a launcher then passes every stop on.
    // The record lives until this function returns, after the last signal.
    #[cfg(target_os = "macos")]
    let tree_stops = crate::tree_stops::TreeStopRecord::new().ok();
    #[cfg(target_os = "macos")]
    match &tree_stops {
        Some(record) => {
            let (key, path) = record.env();
            command.env(key, path);
            guard.record_tree_stops_in(record);
        }
        None => {
            command.env_remove(crate::tree_stops::TREE_STOP_RECORD_ENV);
        }
    }
    unsafe {
        let mut restore_dispositions = inherited.child_restore_hook();
        let mut restore_mask = signals.child_restore_hook();
        command.pre_exec(move || {
            restore_dispositions()?;
            restore_mask()
        });
    }
    let root = match command.spawn() {
        Ok(child) => child.id() as libc::pid_t,
        Err(error) => {
            observer(CommandEvent::NotStarted);
            return Ok(not_started(&program, &error));
        }
    };
    observer(CommandEvent::Started);
    let mut root_status = None;
    let mut retirement: Option<Retirement> = None;
    let mut signal = 0;
    loop {
        let empty = loop {
            let mut status = 0;
            let reaped = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
            if reaped > 0 {
                if reaped == root {
                    root_status = Some(status);
                    // The recorder sees our exit only after retirement. Preserve
                    // the evidence here, while adopted jobs are still alive.
                    observer(CommandEvent::BeforeTeardown);
                }
                continue;
            }
            let error = io::Error::last_os_error();
            if reaped == -1 && error.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            if reaped == -1 && error.raw_os_error() != Some(libc::ECHILD) {
                return Err(error);
            }
            break reaped == -1;
        };
        // Linux: a subreaper with no child left has no descendant left.
        #[cfg(target_os = "linux")]
        let retired = empty;
        #[cfg(not(target_os = "linux"))]
        let retired = empty && walker.verify_dead(&guard);
        if retired {
            return root_status
                .map(|status| Exit {
                    code: exit_code(status),
                    retirement: RetirementState::Complete,
                })
                .ok_or_else(|| io::Error::other("lost command exit status"));
        }
        if retirement.is_none() && (signal != 0 || root_status.is_some()) {
            let graceful = if signal == libc::SIGHUP {
                libc::SIGHUP
            } else {
                libc::SIGTERM
            };
            retirement = Some(Retirement::new(GRACE, KILL_BUDGET, true).with_signal(graceful));
        }
        if let Some(retirement) = &mut retirement {
            if signal == libc::SIGUSR1 {
                retirement.hurry();
            }
            if let RetirementState::TimedOut(survivors) =
                retirement.step(&mut walker, &mut guard, |_| true)
            {
                // A stuck root has no status to propagate. Report failure
                // without claiming that termination completed.
                return Ok(Exit {
                    code: root_status.map(exit_code).unwrap_or(1),
                    retirement: RetirementState::TimedOut(survivors),
                });
            }
            // Children /proc does not show (hidepid) are still ours to kill.
            #[cfg(target_os = "linux")]
            if retirement.forcing() {
                walker.kill_children(&guard, libc::SIGKILL);
            }
        }
        let mut timeout = if cfg!(target_os = "macos") {
            Duration::from_millis(250)
        } else {
            Duration::from_secs(86400)
        };
        if let Some(retirement) = &retirement {
            timeout = timeout.min(
                retirement.next_deadline().saturating_duration_since(std::time::Instant::now()),
            );
        }
        signal = next_request(&signals, timeout, parent, requests.as_ref(), &mut hangup)?;
        // Darwin has no subreaper: remember members while they are still
        // below us, before their parents exit and orphan them to launchd.
        // By descending the tree, not by listing the host's process table:
        // a table walk on a loaded host took seconds (13.6 s measured), and
        // a stop request waits unread until it ends.
        #[cfg(target_os = "macos")]
        if retirement.is_none() && walker.remember_tree(&mut guard).is_none() {
            walker.remember(&mut guard);
        }
    }
}

#[cfg(test)]
mod tests;

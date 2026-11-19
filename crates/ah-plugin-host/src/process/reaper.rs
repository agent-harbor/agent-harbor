// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-generation reaper (unix; see the [process module](super) docs):
//! the owner's handle on it, and the protocol between them. The reaper
//! process itself is [`serve`].
//!
//! For every child generation the owner starts one *reaper*. It is:
//!
//! * **a separate program.** The owner starts it with `posix_spawn` — no Rust
//!   code runs between the fork and the `exec` — from an executable that calls
//!   [`crate::reaper::main_if_requested`] first thing in `main` (by default
//!   the owner's own executable; see [`crate::reaper`]). It never shares the
//!   owner's memory: a fork that never executes would keep a copy-on-write
//!   image of the owner and end up holding a private copy of every page the
//!   owner writes later;
//! * **the plugin root's parent.** It forks the root, which executes the
//!   verified executable; the root's PID (and so its process group) stays
//!   reserved until the reaper reaps it, which it does only after the tree is
//!   dead. On Linux the root is started with `PR_SET_PDEATHSIG(SIGKILL)`, so
//!   the kernel kills it if the reaper dies;
//! * **a child subreaper (Linux).** With `PR_SET_CHILD_SUBREAPER` every
//!   descendant that loses its parent — a double fork, a `setsid()` escapee, a
//!   root that exited first — is reparented to the reaper instead of `init`,
//!   so it stays a descendant and stays killable
//!   (<https://man7.org/linux/man-pages/man2/PR_SET_CHILD_SUBREAPER.2const.html>,
//!   unprivileged since Linux 3.4). macOS has no such mechanism;
//! * **the only process that signals the tree.** Every signal goes through a
//!   [`Guard`](super::walk::Guard) anchored at the reaper itself: it can
//!   reach the reaper's descendants and nothing else — never the owner, its
//!   ancestors or `init`;
//! * **the owner-death watchdog.** It holds one end of a socket whose other
//!   end only the owner holds. End-of-file on it — the owner retiring the
//!   generation, or the owner dying, even by `SIGKILL` — makes the reaper kill
//!   the tree, reap every child, remove the cgroup, report and exit.
//!
//! The reaper inherits a fixed descriptor layout (`FD_*` below). It first
//! writes a *hello* (protocol version and magic) on its event pipe; the owner
//! then sends the launch plan over the control socket (see [`wire`]); the
//! reaper reports how starting the root went. An executable that does not
//! answer with the hello is not a reaper (no hook, or another protocol
//! version): the owner kills and reaps it — its own unreaped child, whose PID
//! cannot have been recycled — and fails the launch.
//!
//! The owner then talks to it over the socket (`G`: remember the current
//! descendants before a graceful shutdown request; `K`: kill the tree now,
//! answered `k` once the tree is proven dead — the root, every process the walk
//! signalled and every remembered member exited, a complete walk finds no live
//! descendant and a cgroup, if any, is empty — or `u` if that could not be
//! proven within the reaper's bound, [`serve::SETTLE`]) and hears from it over
//! the pipe (the root's exit status, retirement; end-of-file means the reaper
//! is gone). The reaper is never in the data path: the plugin's stdio pipes
//! connect it to the owner directly.
//! It does hold the owner's ends of those pipes, so the child cannot notice
//! the owner's death (stdin EOF, `EPIPE`) and exit — orphaning descendants —
//! before the reaper has acted.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::{ContainmentError, ReaperExecutable};
use crate::health::ExitStatusInfo;

#[cfg(target_os = "linux")]
use super::cgroup::CgroupDir;

mod serve;
mod wire;

pub(super) use serve::serve_as_reaper;

/// Owner → reaper: prove and remember the current descendants.
const REMEMBER: u8 = b'G';
/// Reaper → owner: remembered.
const REMEMBERED: u8 = b'g';
/// Owner → reaper: kill the tree now.
const KILL: u8 = b'K';
/// Reaper → owner: killed, and the tree is proven dead.
const KILLED: u8 = b'k';
/// Reaper → owner: killed, but the tree could not be proven dead within the
/// reaper's bound (something survived, or could not be seen).
const KILL_UNCONFIRMED: u8 = b'u';

/// Event: the reaper is up (`a` = [`PROTOCOL`], `b` = [`MAGIC`]).
const HELLO: u8 = b'H';
/// Event: the root is running (`a` = root PID, `b` = 1 when the reaper is a
/// child subreaper).
const STARTED: u8 = b'S';
/// Event: the root could not be started (`a` = stage, `b` = errno).
const FAILED: u8 = b'F';
/// Event: the root exited (`a` = `si_code`, `b` = `si_status`).
const EXITED: u8 = b'X';
/// Event: the reaper retired (`a` = 1 when every child was reaped and the
/// cgroup, if any, removed; `b` = how many children it reaped while
/// retiring).
const RETIRED: u8 = b'R';
/// Bytes per event (below `PIPE_BUF`, so every write is atomic).
const EVENT_LEN: usize = 12;

/// The owner/reaper protocol version, carried by the hello.
const PROTOCOL: i32 = 1;
/// Identifies a hello as coming from this crate's reaper ("ahrp").
const MAGIC: i32 = 0x6168_7270;

/// Root start-up stages, reported with a failure.
const STAGE_SETUP: i32 = 1;
const STAGE_JOIN: i32 = 2;
const STAGE_CHANGED: i32 = 3;
const STAGE_EXEC: i32 = 4;
/// The plan was malformed.
const STAGE_PLAN: i32 = 5;
/// `/proc` belongs to another PID namespace (Linux).
const STAGE_PROC: i32 = 6;
/// `/proc/self/status` could not be read (Linux; `b` = errno): undecided.
const STAGE_PROC_UNREADABLE: i32 = 7;

/// The reaper's inherited descriptors.
const FD_CONTROL: RawFd = 3;
const FD_EVENTS: RawFd = 4;
/// The verified executable, open read-only.
const FD_IMAGE: RawFd = 5;
/// The child's ends: stdin's read end, stdout's and stderr's write ends.
const FD_CHILD_STDIO: [RawFd; 3] = [6, 7, 8];
/// The owner's ends, which the reaper also holds.
const FD_OWNER_STDIO: [RawFd; 3] = [9, 10, 11];
/// `cgroup.procs` of the generation's cgroup (Linux, when there is one).
const FD_JOIN: RawFd = 12;
/// The owner parks every descriptor it hands over at or above this number
/// before the spawn, so no `dup2` onto the layout can clobber a source.
const FD_PARK: libc::c_int = 64;

/// How long the owner waits for an acknowledgement.
///
/// It has to stay above [`serve::SETTLE`], because a kill the reaper cannot
/// prove costs the whole settle bound before it is answered at all: with
/// SETTLE at 10 s, five seconds here would time the *answer* out and turn a
/// slow proof into no answer, which fails the tree over instead.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the owner waits for the reaper's hello (an executable started
/// under heavy load) and for it to take the plan.
const HELLO_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the owner waits for the reaper to start the root.
const START_TIMEOUT: Duration = Duration::from_secs(120);

/// What identifies a file's content well enough to notice a change: device,
/// inode, size and modification / status-change times. The status-change
/// time cannot be set by an unprivileged process, so any write, truncation or
/// metadata change moves it (within the file system's timestamp granularity).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FileIdentity {
    dev: u64,
    ino: u64,
    size: i64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

impl FileIdentity {
    // The `stat` field types differ between Linux and macOS (`st_dev` is
    // `u64` on Linux, `i32` on macOS), so a cast that is a no-op on one is
    // needed on the other.
    #[allow(clippy::unnecessary_cast)]
    fn from_stat(stat: &libc::stat) -> Self {
        Self {
            dev: stat.st_dev as u64,
            ino: stat.st_ino as u64,
            size: stat.st_size as i64,
            mtime: (stat.st_mtime as i64, stat.st_mtime_nsec as i64),
            ctime: (stat.st_ctime as i64, stat.st_ctime_nsec as i64),
        }
    }

    /// `fstat`. Async-signal-safe.
    pub(super) fn of_fd(fd: RawFd) -> Option<Self> {
        // SAFETY: plain data, filled by the kernel.
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: valid pointer.
        (unsafe { libc::fstat(fd, &mut stat) } == 0).then(|| Self::from_stat(&stat))
    }

    /// `stat` (following symbolic links). Async-signal-safe.
    fn of_path(path: &CString) -> Option<Self> {
        // SAFETY: plain data, filled by the kernel.
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: NUL-terminated path, valid pointer.
        (unsafe { libc::stat(path.as_ptr(), &mut stat) } == 0).then(|| Self::from_stat(&stat))
    }
}

/// What the root executes, prepared before the spawn: the verified image's
/// descriptor (owned by the caller) and the plan the reaper receives.
pub(super) struct Exec {
    image: RawFd,
    launch: wire::Launch,
}

impl Exec {
    /// `argv[0]` is the executable's real path; the environment is exactly
    /// `env`; the working directory is `cwd`. `data_limit` (Linux) becomes
    /// `RLIMIT_DATA`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        image: RawFd,
        identity: FileIdentity,
        script: bool,
        path: &Path,
        args: &[String],
        env: &BTreeMap<String, String>,
        cwd: &Path,
        data_limit: Option<u64>,
    ) -> io::Result<Self> {
        let checked = |bytes: Vec<u8>| {
            if bytes.contains(&0) {
                Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "NUL byte in a launch input",
                ))
            } else {
                Ok(bytes)
            }
        };
        let path = checked(path.as_os_str().as_bytes().to_vec())?;
        let mut argv = vec![path.clone()];
        for arg in args {
            argv.push(checked(arg.as_bytes().to_vec())?);
        }
        let mut envp = Vec::with_capacity(env.len());
        for (key, value) in env {
            envp.push(checked(format!("{key}={value}").into_bytes())?);
        }
        Ok(Self {
            image,
            launch: wire::Launch {
                identity,
                script,
                path,
                argv,
                envp,
                cwd: checked(cwd.as_os_str().as_bytes().to_vec())?,
                data_limit,
                cgroup: None,
            },
        })
    }
}

/// The resolved program that serves as a reaper.
#[derive(Debug)]
pub(super) struct ReaperProgram {
    /// What is executed.
    path: CString,
    /// `argv[0]`.
    name: CString,
    /// The file `path` named when this owner started, when `path` is the
    /// owner's own executable named by path (macOS): an upgrade that replaces
    /// or removes it is then recognised (see [`ReaperProgram::replaced`]).
    expected: Option<FileIdentity>,
}

/// This process's executable path and the identity of the file it named when
/// [`crate::reaper::main_if_requested`] ran (macOS executes its reapers by
/// path, which an upgrade can replace under a long-running owner).
static OWNER_IMAGE: std::sync::OnceLock<Option<(CString, FileIdentity)>> =
    std::sync::OnceLock::new();

/// Record this process's executable path and file identity (once, first
/// thing in `main`, from the reaper hook).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn record_owner_image() {
    OWNER_IMAGE.get_or_init(|| {
        let path = CString::new(std::env::current_exe().ok()?.into_os_string().into_vec()).ok()?;
        let identity = FileIdentity::of_path(&path)?;
        Some((path, identity))
    });
}

impl ReaperProgram {
    /// Resolve the owner's choice. [`ReaperExecutable::CurrentExe`] requires
    /// the hook in this process.
    pub(super) fn resolve(executable: &ReaperExecutable) -> Result<Self, ContainmentError> {
        let invalid = |what: &str| ContainmentError::ReaperUnavailable(format!("{what}: NUL byte"));
        match executable {
            ReaperExecutable::CurrentExe => {
                if !crate::reaper::hook_installed() {
                    return Err(ContainmentError::ReaperHookMissing);
                }
                let current = std::env::current_exe().map_err(|error| {
                    ContainmentError::ReaperUnavailable(format!("current executable: {error}"))
                });
                // Linux executes the very image this process runs (even if
                // its file was replaced or deleted since); macOS has no such
                // name and executes the path, which it checks against the
                // file the owner started from.
                #[cfg(target_os = "linux")]
                let (path, name, expected) = {
                    let _ = invalid;
                    let name = current
                        .ok()
                        .and_then(|path| CString::new(path.into_os_string().into_vec()).ok())
                        .unwrap_or_else(|| c"ah-plugin-host-reaper".to_owned());
                    (c"/proc/self/exe".to_owned(), name, None)
                };
                #[cfg(not(target_os = "linux"))]
                let (path, name, expected) = match OWNER_IMAGE.get().cloned().flatten() {
                    // The path the owner started from, and its file then.
                    Some((path, identity)) => (path.clone(), path, Some(identity)),
                    None => {
                        let path = CString::new(current?.into_os_string().into_vec())
                            .map_err(|_| invalid("current executable"))?;
                        (path.clone(), path, None)
                    }
                };
                Ok(Self {
                    path,
                    name,
                    expected,
                })
            }
            ReaperExecutable::Path(path) => {
                let path = CString::new(path.as_os_str().as_bytes().to_vec())
                    .map_err(|_| invalid("reaper executable"))?;
                Ok(Self {
                    name: path.clone(),
                    path,
                    expected: None,
                })
            }
        }
    }

    /// `path` as the owner's own executable that named the file `expected`
    /// when it started (tests: what macOS resolves `CurrentExe` to).
    #[cfg(test)]
    pub(super) fn expecting(path: &Path, expected: FileIdentity) -> Self {
        let path = CString::new(path.as_os_str().as_bytes().to_vec()).unwrap_or_default();
        Self {
            name: path.clone(),
            path,
            expected: Some(expected),
        }
    }

    /// If this is the owner's own executable named by path and the path no
    /// longer names the file the owner started from — an upgrade replaced
    /// or removed it — what happened, for a diagnostic. `None` otherwise.
    pub(super) fn replaced(&self) -> Option<String> {
        let expected = self.expected?;
        let path = self.path.to_string_lossy();
        match FileIdentity::of_path(&self.path) {
            Some(now) if now == expected => None,
            Some(_) => Some(format!(
                "this owner's executable {path} was replaced after the owner started"
            )),
            None => Some(format!(
                "this owner's executable {path} was removed after the owner started"
            )),
        }
    }
}

/// One launch: the program, the stdio pipe ends and the reaper to use.
pub(super) struct Spawn<'a> {
    pub(super) exec: &'a Exec,
    /// The child's ends: stdin's read end, stdout's and stderr's write ends.
    pub(super) child_stdio: [RawFd; 3],
    /// The owner's ends, which the reaper also holds.
    pub(super) owner_stdio: [RawFd; 3],
    /// The generation's cgroup, which the root joins before it executes,
    /// and its `cgroup.procs`, open for writing.
    #[cfg(target_os = "linux")]
    pub(super) cgroup: Option<(&'a CgroupDir, RawFd)>,
    pub(super) program: &'a ReaperProgram,
}

/// Why the reaper program could not be started at all.
#[derive(Debug)]
pub(super) enum SpawnFailure {
    /// Preparing its descriptors failed (the control socket, the event pipe,
    /// moving descriptors into place): a passing condition of this owner,
    /// such as running out of descriptors.
    Setup(io::Error),
    /// `posix_spawn` of the program failed (see
    /// [`exec_failure_is_persistent`]).
    Exec(io::Error),
}

/// How the reaper's start of the root ended.
#[derive(Debug)]
pub(super) enum Started {
    /// The root executed the verified image.
    Running {
        root: libc::pid_t,
        /// The reaper is a child subreaper (Linux).
        subreaper: bool,
    },
    /// Joining the cgroup failed with this errno (Linux).
    JoinRefused(i32),
    /// The executable was no longer the verified file.
    Changed,
    /// `/proc` belongs to another PID namespace (Linux): nothing was started.
    ForeignProc,
    /// The reaper could not read `/proc/self/status` (this errno): nothing
    /// was decided or started; a later attempt may succeed.
    ProcUnreadable(i32),
    /// The reaper program is not a reaper (no hook, another protocol
    /// version); it was killed and reaped.
    NotAReaper(String),
    /// Anything else (the error of the failing step).
    Failed(io::Error),
}

/// The reaper's answer to a kill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KillAck {
    /// Killed, and the tree is proven dead (see [`serve::SETTLE`]).
    Confirmed,
    /// Killed, but the tree could not be proven dead within the reaper's
    /// bound: something survived (an unkillable or slowly exiting process),
    /// or the walk could not see everything. The reaper lives on and keeps
    /// trying when the generation is retired.
    Unconfirmed,
    /// No answer within the command timeout: the reaper is gone or stuck.
    NoAnswer,
}

/// Something the reaper reported after the start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Event {
    /// The root exited.
    RootExited(ExitStatusInfo),
    /// The reaper retired the tree (`true`: every child reaped, the cgroup
    /// removed; then how many children it reaped while retiring) and is
    /// exiting.
    Retired(bool, i32),
    /// The reaper is gone (its event pipe closed).
    Closed,
}

/// The owner's handle on one generation's reaper.
pub(super) struct Reaper {
    pid: libc::pid_t,
    /// Closing it (dropping the socket) retires the generation.
    control: Mutex<Option<OwnedFd>>,
    events: Mutex<EventReader>,
}

struct EventReader {
    fd: OwnedFd,
    buffer: [u8; EVENT_LEN],
    filled: usize,
    closed: bool,
}

/// Whether a failure to execute the reaper program is a property of the
/// program or of how this owner runs it (missing, not executable, not an
/// image, an argument list it can never fit), so that retrying cannot help.
/// Everything else — `EMFILE`, `ENFILE`, `ENOMEM`, `EAGAIN`, `EINTR`,
/// `ETXTBSY` (being written) and any errno not listed — is a passing
/// condition: the launch is retried with backoff.
pub(super) fn exec_failure_is_persistent(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(
            libc::ENOENT
                | libc::ENOTDIR
                | libc::EACCES
                | libc::EPERM
                | libc::ENOEXEC
                | libc::ELOOP
                | libc::ENAMETOOLONG
                | libc::EISDIR
                | libc::E2BIG
        )
    )
}

impl Reaper {
    /// Start the reaper, hand it the plan and wait until it reports how
    /// starting the root went. An `Err` means the reaper program could not
    /// be started at all (see [`SpawnFailure`]).
    pub(super) fn spawn(spawn: &Spawn<'_>) -> Result<(Self, Started), SpawnFailure> {
        let (owner_control, reaper_control) = socket_pair().map_err(SpawnFailure::Setup)?;
        let (events_read, events_write) = pipe().map_err(SpawnFailure::Setup)?;
        #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
        let mut launch = spawn.exec.launch.clone();
        let mut layout = vec![
            (reaper_control.as_raw_fd(), FD_CONTROL),
            (events_write.as_raw_fd(), FD_EVENTS),
            (spawn.exec.image, FD_IMAGE),
        ];
        layout.extend(spawn.child_stdio.into_iter().zip(FD_CHILD_STDIO));
        layout.extend(spawn.owner_stdio.into_iter().zip(FD_OWNER_STDIO));
        #[cfg(target_os = "linux")]
        if let Some((cgroup, join)) = spawn.cgroup {
            layout.push((join, FD_JOIN));
            launch.cgroup = Some(cgroup.path().as_os_str().as_bytes().to_vec());
        }
        let plan = launch.encode();
        let pid = spawn_program(spawn.program, &layout)?;
        drop((reaper_control, events_write));
        let reaper = Self {
            pid,
            control: Mutex::new(Some(owner_control)),
            events: Mutex::new(EventReader {
                fd: events_read,
                buffer: [0; EVENT_LEN],
                filled: 0,
                closed: false,
            }),
        };
        if let Err(error) = set_nonblocking(reaper.events_fd()) {
            reaper.discard();
            return Ok((reaper, Started::Failed(error)));
        }
        let started = match reaper.handshake_until(&plan, Instant::now() + HELLO_TIMEOUT) {
            Ok(()) => reaper.wait_started(),
            Err(started) => {
                reaper.discard();
                started
            }
        };
        Ok((reaper, started))
    }

    /// The reaper's PID (the root's parent).
    #[cfg(test)]
    pub(super) fn pid(&self) -> libc::pid_t {
        self.pid
    }

    fn events_fd(&self) -> RawFd {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .fd
            .as_raw_fd()
    }

    /// Wait for the hello, then send the plan, both by `deadline`.
    fn handshake_until(&self, plan: &[u8], deadline: Instant) -> Result<(), Started> {
        loop {
            match self.read_record() {
                Ok(Some([HELLO, _, _, _, a0, a1, a2, a3, b0, b1, b2, b3])) => {
                    let protocol = i32::from_ne_bytes([a0, a1, a2, a3]);
                    let magic = i32::from_ne_bytes([b0, b1, b2, b3]);
                    if magic != MAGIC || protocol != PROTOCOL {
                        return Err(Started::NotAReaper(format!(
                            "it speaks reaper protocol {protocol} (magic {magic:#x}), this \
                             owner {PROTOCOL}"
                        )));
                    }
                    break;
                }
                Ok(Some([tag, ..])) => {
                    return Err(Started::NotAReaper(format!(
                        "its first record was {tag:#04x}, not a hello"
                    )));
                }
                Ok(None) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(Started::Failed(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "the reaper did not answer its handshake in time",
                        )));
                    }
                    wait_for(self.events_fd(), libc::POLLIN, remaining);
                }
                Err(()) => return Err(self.ended_before_hello()),
            }
        }
        let length = u32::try_from(plan.len())
            .map_err(|_| Started::Failed(io::Error::other("launch plan too large")))?;
        let mut message = length.to_le_bytes().to_vec();
        message.extend_from_slice(plan);
        self.send_all(&message, deadline).map_err(Started::Failed)
    }

    /// The program's event pipe closed before its hello: how the program
    /// ended decides what that means. Killed by a signal (the out-of-memory
    /// killer, an administrator) is a passing failure. So is exit status 127,
    /// the dynamic loader's status when it cannot load a program: that is a
    /// passing shortage (memory ran out while mapping it) as often as a
    /// persistent fault (a shared library missing or broken), and the status
    /// cannot tell them apart (the loader's message goes to the reaper's
    /// stderr, `/dev/null`). It is retried with backoff, so a persistent
    /// loader fault ends in the restart budget's halt, not at once. Any other
    /// exit — or a program that closed the pipe and runs on — means it is no
    /// reaper (no hook, or another protocol version).
    fn ended_before_hello(&self) -> Started {
        match self.wait_exit(Duration::from_secs(2)) {
            Some(status) if libc::WIFSIGNALED(status) => {
                Started::Failed(io::Error::other(format!(
                    "the reaper program was killed by signal {} before it answered",
                    libc::WTERMSIG(status)
                )))
            }
            Some(status) if libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 127 => {
                Started::Failed(io::Error::other(
                    "the reaper program exited with status 127 before it answered (the \
                     dynamic loader could not load it: out of memory, or a missing shared \
                     library)",
                ))
            }
            _ => Started::NotAReaper(
                "it exited without answering the reaper handshake (does its main call \
                 ah_plugin_host::reaper::main_if_requested() first?)"
                    .to_owned(),
            ),
        }
    }

    /// Wait (bounded) for this reaper process to exit and reap it: its wait
    /// status, or `None` if it still runs (or is not this process's child).
    fn wait_exit(&self, within: Duration) -> Option<libc::c_int> {
        if self.pid <= 1 {
            // Not a process of ours (a test double).
            return None;
        }
        let deadline = Instant::now() + within;
        loop {
            let mut status = 0;
            // SAFETY: plain syscall on this process's own child.
            let reaped = unsafe { libc::waitpid(self.pid, &mut status, libc::WNOHANG) };
            if reaped == self.pid {
                return Some(status);
            }
            if (reaped < 0 && errno() != libc::EINTR) || Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Send `bytes` over the control socket, waiting (until `deadline`) while
    /// the reaper reads.
    fn send_all(&self, bytes: &[u8], deadline: Instant) -> io::Result<()> {
        let control = self.control.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(socket) = control.as_ref() else {
            return Err(io::Error::other("the reaper's control socket is closed"));
        };
        let fd = socket.as_raw_fd();
        let mut sent = 0usize;
        while let Some(rest) = bytes.get(sent..).filter(|rest| !rest.is_empty()) {
            // SAFETY: valid buffer; owned socket.
            let written = unsafe {
                libc::send(
                    fd,
                    rest.as_ptr().cast(),
                    rest.len(),
                    SEND_FLAGS | libc::MSG_DONTWAIT,
                )
            };
            if written > 0 {
                sent = sent.saturating_add(usize::try_from(written).unwrap_or(0));
                continue;
            }
            let error = io::Error::last_os_error();
            if !matches!(
                error.kind(),
                io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
            ) {
                return Err(error);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the reaper did not take its launch plan in time",
                ));
            }
            wait_for(fd, libc::POLLOUT, remaining);
        }
        Ok(())
    }

    fn wait_started(&self) -> Started {
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            let record = self.read_record();
            match record {
                Ok(Some([STARTED, _, _, _, a0, a1, a2, a3, b0, b1, b2, b3])) => {
                    return Started::Running {
                        root: i32::from_ne_bytes([a0, a1, a2, a3]),
                        subreaper: i32::from_ne_bytes([b0, b1, b2, b3]) == 1,
                    };
                }
                Ok(Some([FAILED, _, _, _, a0, a1, a2, a3, b0, b1, b2, b3])) => {
                    let errno = i32::from_ne_bytes([b0, b1, b2, b3]);
                    return match i32::from_ne_bytes([a0, a1, a2, a3]) {
                        STAGE_JOIN => Started::JoinRefused(errno),
                        STAGE_CHANGED => Started::Changed,
                        STAGE_PROC => Started::ForeignProc,
                        STAGE_PROC_UNREADABLE => Started::ProcUnreadable(errno),
                        _ => Started::Failed(io::Error::from_raw_os_error(errno)),
                    };
                }
                Ok(Some(_)) => {}
                Ok(None) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Started::Failed(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "the reaper did not report the child's start",
                        ));
                    }
                    wait_for(self.events_fd(), libc::POLLIN, remaining);
                }
                Err(()) => {
                    return Started::Failed(io::Error::other(
                        "the reaper exited before starting the child",
                    ));
                }
            }
        }
    }

    /// One complete record, `Ok(None)` if none is available yet, `Err` once
    /// the pipe is closed.
    fn read_record(&self) -> Result<Option<[u8; EVENT_LEN]>, ()> {
        let mut reader = self.events.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if reader.closed {
                return Err(());
            }
            let filled = reader.filled;
            let fd = reader.fd.as_raw_fd();
            let Some(rest) = reader.buffer.get_mut(filled..) else {
                return Err(());
            };
            // SAFETY: the buffer slice is valid for its length.
            let read = unsafe { libc::read(fd, rest.as_mut_ptr().cast(), rest.len()) };
            if read == 0 {
                reader.closed = true;
                return Err(());
            }
            if read < 0 {
                let error = io::Error::last_os_error();
                return match error.kind() {
                    io::ErrorKind::Interrupted => continue,
                    io::ErrorKind::WouldBlock => Ok(None),
                    _ => {
                        reader.closed = true;
                        Err(())
                    }
                };
            }
            reader.filled = filled.saturating_add(usize::try_from(read).unwrap_or(0));
            if reader.filled >= EVENT_LEN {
                reader.filled = 0;
                return Ok(Some(reader.buffer));
            }
        }
    }

    /// The next event, if one is available (non-blocking).
    pub(super) fn next_event(&self) -> Option<Event> {
        loop {
            match self.read_record() {
                Ok(Some([EXITED, _, _, _, a0, a1, a2, a3, b0, b1, b2, b3])) => {
                    let code = i32::from_ne_bytes([a0, a1, a2, a3]);
                    let status = i32::from_ne_bytes([b0, b1, b2, b3]);
                    return Some(Event::RootExited(if code == libc::CLD_EXITED {
                        ExitStatusInfo {
                            code: Some(i64::from(status)),
                            signal: None,
                        }
                    } else {
                        ExitStatusInfo {
                            code: None,
                            signal: Some(status),
                        }
                    }));
                }
                Ok(Some([RETIRED, _, _, _, a0, a1, a2, a3, b0, b1, b2, b3])) => {
                    return Some(Event::Retired(
                        i32::from_ne_bytes([a0, a1, a2, a3]) == 1,
                        i32::from_ne_bytes([b0, b1, b2, b3]),
                    ));
                }
                Ok(Some(_)) => {}
                Ok(None) => return None,
                Err(()) => return Some(Event::Closed),
            }
        }
    }

    /// Ask the reaper to act and wait (bounded) for one of `replies`: the
    /// reply, or `None` if none came (timeout, reaper gone, retired handle).
    fn exchange(&self, command: u8, replies: &[u8]) -> Option<u8> {
        let control = self.control.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let socket = control.as_ref()?;
        let fd = socket.as_raw_fd();
        let mut byte = 0u8;
        // Discard a reply that arrived after an earlier exchange timed out.
        // SAFETY: one-byte buffer; owned socket.
        while unsafe { libc::recv(fd, (&mut byte as *mut u8).cast(), 1, libc::MSG_DONTWAIT) } == 1 {
        }
        let deadline = Instant::now() + COMMAND_TIMEOUT;
        // The owner's end is non-blocking outside Linux (see `socket_pair`),
        // so even one byte is refused while the reaper is not reading. Bound
        // it by the same timeout as the reply rather than blocking.
        loop {
            // SAFETY: one byte from a local; owned socket.
            let written = unsafe { libc::send(fd, (&command as *const u8).cast(), 1, SEND_FLAGS) };
            if written == 1 {
                break;
            }
            let refused = io::Error::last_os_error();
            if written >= 0
                || !matches!(
                    refused.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                )
            {
                return None;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || !wait_for(fd, libc::POLLOUT, remaining) {
                return None;
            }
        }
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || !wait_for(fd, libc::POLLIN, remaining) {
                return None;
            }
            // SAFETY: one-byte buffer; owned socket.
            let read =
                unsafe { libc::recv(fd, (&mut byte as *mut u8).cast(), 1, libc::MSG_DONTWAIT) };
            if read == 1 && replies.contains(&byte) {
                return Some(byte);
            }
            if read == 0 {
                return None;
            }
            if read < 0
                && !matches!(
                    io::Error::last_os_error().kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                )
            {
                return None;
            }
        }
    }

    /// Prove and remember the current descendants (before the root is asked
    /// to exit). Returns whether the reaper acknowledged it.
    pub(super) fn remember(&self) -> bool {
        self.exchange(REMEMBER, &[REMEMBERED]).is_some()
    }

    /// Kill the tree now, and hear whether the reaper proved it dead.
    pub(super) fn kill(&self) -> KillAck {
        match self.exchange(KILL, &[KILLED, KILL_UNCONFIRMED]) {
            Some(KILLED) => KillAck::Confirmed,
            Some(_) => KillAck::Unconfirmed,
            None => KillAck::NoAnswer,
        }
    }

    /// Retire the generation: closing the control socket makes the reaper
    /// kill the tree, reap it, remove the cgroup, report [`Event::Retired`]
    /// and exit. Idempotent.
    pub(super) fn retire(&self) {
        self.control.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    }

    /// Reap the reaper process if it has exited. Returns `true` once it is
    /// reaped (or is not this process's child any more).
    pub(super) fn try_reap(&self) -> bool {
        if self.pid <= 1 {
            // Not a process of ours (a test double): never `waitpid(0, …)`,
            // which would reap any child of this process group.
            return true;
        }
        let mut status = 0;
        // SAFETY: plain syscall on this process's own child.
        let reaped = unsafe { libc::waitpid(self.pid, &mut status, libc::WNOHANG) };
        reaped == self.pid
            || (reaped < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD))
    }

    /// After a failed start: retire and reap the reaper, which exits by
    /// itself after reporting the failure. Bounded: a reaper that has not
    /// exited within the command timeout (stuck, or slow to retire under
    /// load) is handed to [`Reaper::reap_in_background`], so it never stays a
    /// zombie for the owner's lifetime.
    pub(super) fn abandon(self) {
        self.abandon_within(COMMAND_TIMEOUT);
    }

    /// [`Reaper::abandon`] with the bounded wait `within` (tests shorten it).
    pub(super) fn abandon_within(self, within: Duration) {
        self.retire();
        let deadline = Instant::now() + within;
        loop {
            if self.try_reap() {
                return;
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.reap_in_background();
    }

    /// Reap this reaper process whenever it exits, on a thread of its own
    /// that blocks in `waitpid` for it. For a handle whose bounded reaping
    /// gave up: the caller must never wait for this process again (its PID
    /// may name another child of this process once the thread reaped it).
    /// A thread that cannot be started leaves the zombie, as before.
    pub(super) fn reap_in_background(&self) {
        let pid = self.pid;
        if pid <= 1 {
            // Not a process of ours (a test double): never `waitpid(0, …)`.
            return;
        }
        let _ = std::thread::Builder::new()
            .name("ah-plugin-host-reap".to_owned())
            .spawn(move || reap_blocking(pid));
    }

    /// A process that failed the handshake (it is no reaper, or never
    /// answered): kill it and reap it. It is this process's own unreaped
    /// child — never reaped, so its PID cannot have been recycled — and it
    /// never forked a root (a reaper forks the root only after receiving the
    /// plan, which a process that failed the handshake never got).
    fn discard(&self) {
        self.retire();
        if self.pid > 1 && !self.try_reap() {
            // SAFETY: plain syscall on this process's own unreaped child (a
            // PID above 1: never `kill(0, …)` or `kill(-1, …)`).
            unsafe { libc::kill(self.pid, libc::SIGKILL) };
        }
        let deadline = Instant::now() + COMMAND_TIMEOUT;
        while !self.try_reap() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Wait for this process's child `pid` to exit and reap it (blocking).
/// Returns once it is reaped, or at once if `pid` is not (or no longer) this
/// process's child (`ECHILD`) or `waitpid` fails otherwise; retries only on
/// `EINTR`. The body of [`Reaper::reap_in_background`]'s thread.
fn reap_blocking(pid: libc::pid_t) {
    loop {
        let mut status = 0;
        // SAFETY: plain syscall on this process's own child, which nothing
        // else waits for any more (see `Reaper::reap_in_background`).
        let reaped = unsafe { libc::waitpid(pid, &mut status, 0) };
        if reaped == pid || (reaped < 0 && errno() != libc::EINTR) {
            return;
        }
    }
}

#[cfg(target_os = "linux")]
const SEND_FLAGS: libc::c_int = libc::MSG_NOSIGNAL;
// macOS: `SO_NOSIGPIPE` is set on the owner's socket instead.
#[cfg(not(target_os = "linux"))]
const SEND_FLAGS: libc::c_int = 0;

/// Execute `program` as a reaper with `layout` (`(source, target)`
/// descriptor pairs) through `posix_spawn`: the C library forks (with
/// `vfork` semantics on glibc and macOS) and executes without running any of
/// this process's code in the child. The child starts with every signal
/// blocked, `SIGCHLD` and `SIGPIPE` at their defaults, `/dev/null` as its
/// standard streams and the layout's descriptors (every other descriptor of
/// this crate is close-on-exec; the reaper closes any stray one first thing).
/// Only `posix_spawn` itself fails as [`SpawnFailure::Exec`] (that includes
/// the file actions the C library performs in the child, such as opening
/// `/dev/null`).
fn spawn_program(
    program: &ReaperProgram,
    layout: &[(RawFd, RawFd)],
) -> Result<libc::pid_t, SpawnFailure> {
    let parked = layout
        .iter()
        .map(|(source, _)| {
            // SAFETY: plain syscall; the duplicate is owned below.
            let moved = unsafe { libc::fcntl(*source, libc::F_DUPFD_CLOEXEC, FD_PARK) };
            if moved < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: just created and owned here.
            Ok(unsafe { OwnedFd::from_raw_fd(moved) })
        })
        .collect::<io::Result<Vec<_>>>()
        .map_err(SpawnFailure::Setup)?;
    let environment: Vec<CString> = std::env::vars_os()
        .filter_map(|(key, value)| {
            let mut entry = key.into_vec();
            entry.push(b'=');
            entry.extend(value.into_vec());
            CString::new(entry).ok()
        })
        .collect();
    let envp: Vec<*mut libc::c_char> = environment
        .iter()
        .map(|entry| entry.as_ptr().cast_mut())
        .chain(std::iter::once(std::ptr::null_mut()))
        .collect();
    let argument = CString::new(crate::reaper::REAPER_ARGUMENT)
        .map_err(|error| SpawnFailure::Setup(io::Error::other(error)))?;
    let argv = [
        program.name.as_ptr().cast_mut(),
        argument.as_ptr().cast_mut(),
        std::ptr::null_mut(),
    ];
    let check = |code: libc::c_int| {
        if code == 0 {
            Ok(())
        } else {
            Err(SpawnFailure::Setup(io::Error::from_raw_os_error(code)))
        }
    };
    // SAFETY: the file actions and attributes are initialised before use and
    // destroyed by their guards; every pointer handed to `posix_spawn` refers
    // to data that outlives the call.
    unsafe {
        let mut actions = FileActions(std::mem::zeroed(), false);
        check(libc::posix_spawn_file_actions_init(&mut actions.0))?;
        actions.1 = true;
        let mut attributes = Attributes(std::mem::zeroed(), false);
        check(libc::posix_spawnattr_init(&mut attributes.0))?;
        attributes.1 = true;
        for (parked, (_, target)) in parked.iter().zip(layout) {
            check(libc::posix_spawn_file_actions_adddup2(
                &mut actions.0,
                parked.as_raw_fd(),
                *target,
            ))?;
        }
        for target in 0..3 {
            check(libc::posix_spawn_file_actions_addopen(
                &mut actions.0,
                target,
                c"/dev/null".as_ptr(),
                libc::O_RDWR,
                0,
            ))?;
        }
        let mut all: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&mut all);
        check(libc::posix_spawnattr_setsigmask(&mut attributes.0, &all))?;
        let mut defaults: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut defaults);
        libc::sigaddset(&mut defaults, libc::SIGCHLD);
        libc::sigaddset(&mut defaults, libc::SIGPIPE);
        check(libc::posix_spawnattr_setsigdefault(
            &mut attributes.0,
            &defaults,
        ))?;
        check(libc::posix_spawnattr_setflags(
            &mut attributes.0,
            (libc::POSIX_SPAWN_SETSIGMASK | libc::POSIX_SPAWN_SETSIGDEF) as libc::c_short,
        ))?;
        let mut pid: libc::pid_t = 0;
        let spawned = libc::posix_spawn(
            &mut pid,
            program.path.as_ptr(),
            &actions.0,
            &attributes.0,
            argv.as_ptr(),
            envp.as_ptr(),
        );
        if spawned != 0 {
            return Err(SpawnFailure::Exec(io::Error::from_raw_os_error(spawned)));
        }
        Ok(pid)
    }
}

/// `posix_spawn` file actions, destroyed once initialised (`.1`).
struct FileActions(libc::posix_spawn_file_actions_t, bool);

impl Drop for FileActions {
    fn drop(&mut self) {
        if self.1 {
            // SAFETY: initialised by `posix_spawn_file_actions_init`.
            unsafe { libc::posix_spawn_file_actions_destroy(&mut self.0) };
        }
    }
}

/// `posix_spawn` attributes, destroyed once initialised (`.1`).
struct Attributes(libc::posix_spawnattr_t, bool);

impl Drop for Attributes {
    fn drop(&mut self) {
        if self.1 {
            // SAFETY: initialised by `posix_spawnattr_init`.
            unsafe { libc::posix_spawnattr_destroy(&mut self.0) };
        }
    }
}

/// Wait until `fd` is ready for `events` (or hung up) within `timeout`.
fn wait_for(fd: RawFd, events: libc::c_short, timeout: Duration) -> bool {
    let millis = libc::c_int::try_from(timeout.as_millis().max(1)).unwrap_or(libc::c_int::MAX);
    let mut poll = libc::pollfd {
        fd,
        events,
        revents: 0,
    };
    loop {
        // SAFETY: one valid pollfd.
        let ready = unsafe { libc::poll(&mut poll, 1, millis) };
        if ready >= 0 {
            return ready > 0;
        }
        if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return false;
        }
    }
}

/// `fd`, moved to a descriptor above the standard streams if it is one of
/// them (an owner whose own stdio was closed gets low numbers back).
pub(super) fn above_stdio(fd: OwnedFd) -> io::Result<OwnedFd> {
    if fd.as_raw_fd() > 2 {
        return Ok(fd);
    }
    // SAFETY: plain syscall on an owned fd; the duplicate is owned below.
    let moved = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3) };
    if moved < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: just created and owned here.
    Ok(unsafe { OwnedFd::from_raw_fd(moved) })
}

#[cfg(not(target_os = "linux"))]
fn set_cloexec(fd: RawFd) -> io::Result<()> {
    // SAFETY: plain syscall.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: plain syscalls.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// A close-on-exec pipe, both ends above the standard streams. Linux sets the
/// flag atomically (`pipe2`), so a concurrent `fork` in another thread cannot
/// capture the pipe; macOS has no `pipe2` and sets it right after.
pub(super) fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: valid two-element array.
    #[cfg(target_os = "linux")]
    let created = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
    // SAFETY: valid two-element array.
    #[cfg(not(target_os = "linux"))]
    let created = unsafe { libc::pipe(fds.as_mut_ptr()) };
    if created != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both fds were just created and are owned here.
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    #[cfg(not(target_os = "linux"))]
    for fd in [&read, &write] {
        set_cloexec(fd.as_raw_fd())?;
    }
    Ok((above_stdio(read)?, above_stdio(write)?))
}

/// The owner/reaper control socket pair (close-on-exec, above the standard
/// streams). A write to a closed peer never raises `SIGPIPE` in the owner.
fn socket_pair() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as libc::c_int; 2];
    #[cfg(target_os = "linux")]
    let kind = libc::SOCK_STREAM | libc::SOCK_CLOEXEC;
    #[cfg(not(target_os = "linux"))]
    let kind = libc::SOCK_STREAM;
    // SAFETY: valid two-element array.
    if unsafe { libc::socketpair(libc::AF_UNIX, kind, 0, fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both fds were just created and are owned here.
    let (owner, reaper) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    #[cfg(not(target_os = "linux"))]
    {
        for fd in [&owner, &reaper] {
            set_cloexec(fd.as_raw_fd())?;
        }
        let on: libc::c_int = 1;
        // SAFETY: valid option value for SO_NOSIGPIPE.
        let set = unsafe {
            libc::setsockopt(
                owner.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_NOSIGPIPE,
                (&on as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if set != 0 {
            return Err(io::Error::last_os_error());
        }
        // Darwin's `send` IGNORES `MSG_DONTWAIT` on an `AF_UNIX` socket: it
        // blocks until the whole buffer is queued, however the call asked.
        // Measured on macOS 25 with a `socketpair`, 1 MiB at a time and no
        // reader: with `MSG_DONTWAIT` the first `send` never returns, while
        // `O_NONBLOCK` refuses with `EAGAIN` after 8192 bytes. So the flag
        // has to live on the descriptor, or `Reaper::send_all` cannot honour
        // its deadline and a launch plan sent to a reaper that stopped
        // reading hangs the owner instead of timing out.
        // SAFETY: plain syscalls on an owned fd.
        let flags = unsafe { libc::fcntl(owner.as_raw_fd(), libc::F_GETFL) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: as above.
        if unsafe { libc::fcntl(owner.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok((above_stdio(owner)?, above_stdio(reaper)?))
}

fn errno() -> libc::c_int {
    io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Write one event (best effort: a gone owner is fine).
///
/// # Safety
///
/// Async-signal-safe.
unsafe fn report(events: RawFd, tag: u8, a: i32, b: i32) {
    let mut record = [0u8; EVENT_LEN];
    record[0] = tag;
    record[4..8].copy_from_slice(&a.to_ne_bytes());
    record[8..12].copy_from_slice(&b.to_ne_bytes());
    // SAFETY: valid buffer; one atomic pipe write.
    unsafe { libc::write(events, record.as_ptr().cast(), EVENT_LEN) };
}

#[cfg(test)]
mod tests;

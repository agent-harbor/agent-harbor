// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sandbox setup in a freshly executed, single-threaded helper process.
//!
//! # The hazard this module exists for
//!
//! [`ProcessManager::launch`] forks from its caller, which in production is
//! a multithreaded process: the delegated-agent session manager behind the
//! REST server, `ah` (a Tokio runtime), `sbx-helper`. POSIX allows only
//! async-signal-safe functions between `fork` and `exec` in a child of a
//! multithreaded process
//! (<https://pubs.opengroup.org/onlinepubs/9799919799/functions/fork.html>):
//! the child has a single thread, but a copy of every lock in the state the
//! other threads left it at the instant of the fork. A lock another thread
//! held then (a `tracing` subscriber's writer, std's `Stderr` or environment
//! lock, the arena of an allocator without fork handlers, such as a
//! `#[global_allocator]` a library consumer installs) stays locked in the
//! child forever, and the child's first attempt to take it hangs the launch.
//!
//! The sandbox setup (mount tree, namespaces, identity, network, seccomp,
//! working directory) is a long stretch of ordinary Rust that allocates,
//! formats, logs through `tracing`, spawns `ip`/`nft` with
//! `std::process::Command` and forks again. Making all of that
//! async-signal-safe is not realistic, and it would stay one careless
//! `debug!` away from the next deadlock. `bwrap` never had the problem
//! because it is a freshly executed, single-threaded process.
//!
//! # The fix: do what bwrap did
//!
//! The parent prepares everything before forking: the serialized
//! [`SetupPayload`] in a memfd, and the `argv`/`envp` pointer arrays for
//! `execve`. The forked child then runs only [`SetupExec::exec_in_child`],
//! which redirects the standard streams (`dup2`), keeps the handful of
//! descriptors the setup needs across `exec` (`fcntl`), and executes the
//! running program again (`execve("/proc/self/exe")`): every one of those is
//! async-signal-safe, and nothing allocates, formats or logs. The new image
//! is a fresh single-threaded process with no inherited locks, and its
//! [`setup_helper_entry`] constructor (an `.init_array` entry, so it works
//! in any program that links sandbox-core, test binaries included, with no
//! cooperation from its `main`) recognises the setup request, reads the
//! payload and runs the unchanged setup code ([`ProcessManager::run_sandbox_setup`]),
//! which ends by executing the workload. Re-executing the running binary
//! means parent and helper are always the same build, so the payload needs
//! no compatibility story, and no helper binary has to be packaged or found.
//!
//! The process keeps its PID across `exec`, so the parent's protocol with
//! the first child is unchanged: it still writes the child's
//! `uid_map`/`gid_map`, waits on the same synchronisation pipes, reaps the
//! same PID and kills the same process group.
//!
//! The helper's `tracing` events reach the supervisor's subscriber through a
//! per-launch log pipe (see [`super::setup_log`]); a setup failure is also
//! reported on the sandbox's stderr by `abort_sandbox_setup`.
//!
//! # Who may start the helper
//!
//! The constructor runs in every process image of every program linking
//! sandbox-core, so anyone who can set an environment variable for such a
//! program can ask it to run a sandbox setup from a payload of their
//! choosing. That grants nothing an unprivileged process could not do on its
//! own (the setup only uses unprivileged user namespaces, and the caller
//! could run the same code with its own payload), with one exception: a
//! program executed with more privileges than its caller (set-user-ID,
//! set-group-ID, file capabilities). The kernel marks such an image
//! `AT_SECURE`, and the helper refuses to run in one: a payload is never
//! acted on with privileges its author did not have. The helper further
//! requires the payload to be a sealed memfd and its parent to be the
//! supervisor named in it, which a stray or stale
//! [`SETUP_FD_ENV`] cannot satisfy by accident. Those two checks are
//! consistency checks, not authentication: whoever writes the payload
//! controls both, which is acceptable for the reason above.
//! See <https://man7.org/linux/man-pages/man3/getauxval.3.html> (`AT_SECURE`)
//! and <https://man7.org/linux/man-pages/man2/memfd_create.2.html> (seals).

use std::ffi::{CStr, CString};
use std::io::{Read as _, Seek as _, Write as _};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
use std::path::PathBuf;

use nix::libc;
use nix::sys::wait;
use nix::unistd::{Pid, close};
use serde::{Deserialize, Serialize};
use tracing::{debug, error, info, warn};

use super::{
    ChildEnv, ChildStdio, HostIdentity, KeptFromWorkload, MountNamespaceScope, PreparedLaunch,
    ProcessEnvironmentPolicy, ProcessManager, SetupFailureLine, abort_sandbox_setup,
    apply_child_stdio, arm_parent_death_signal, exec_with_env, exit_code_for_exec_failure,
    install_syscall_filter, is_directory, mark_inherited_fds_cloexec,
    sync_pwd_with_working_directory,
};
use crate::Result;
use crate::error::Error;

/// The environment variable that turns a process into the setup helper. Its
/// value is the number of the descriptor holding the [`SetupPayload`]. The
/// helper removes it from its environment before anything else runs, so
/// neither the setup's own helpers (`ip`, `nft`) nor the workload see it.
const SETUP_FD_ENV: &CStr = c"AH_SANDBOX_CORE_SETUP_FD";

/// First field of every payload, checked by the helper, so a stray
/// [`SETUP_FD_ENV`] naming some unrelated descriptor fails loudly instead of
/// being misread.
const PAYLOAD_MAGIC: &str = "agent-harbor-sandbox-setup/1";

/// `argv[0]` of the helper, as `ps` shows it until the workload is executed.
const HELPER_ARGV0: &CStr = c"agent-harbor-sandbox-setup";

/// The running program. Executing it by this magic link works even when the
/// file was replaced or deleted since the supervisor started (an upgrade in
/// place), because the link names the inode that is running, not a path.
/// See <https://man7.org/linux/man-pages/man5/proc_pid_exe.5.html>.
const SELF_EXE: &CStr = c"/proc/self/exe";

/// The seals the launcher puts on the payload memfd and the helper insists
/// on: no write, no resize, no further change of the seals.
const REQUIRED_SEALS: libc::c_int =
    libc::F_SEAL_SEAL | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE;

/// Everything the setup helper needs, computed by the parent before
/// forking. The helper is the same build as the parent, so the encoding
/// (JSON) only has to round-trip within one binary.
#[derive(Serialize, Deserialize)]
pub(super) struct SetupPayload {
    magic: String,
    pub(super) manager: ProcessManager,
    pub(super) prepared: PreparedLaunch,
    pub(super) host: HostIdentity,
    /// The supervisor's PID, for the parent-death race check.
    pub(super) supervisor_pid: i32,
    /// The supervisor's working directory as raw bytes (it need not be
    /// UTF-8), for a launch without a working directory.
    pub(super) supervisor_cwd: Option<Vec<u8>>,
    /// The child's ends of the namespace synchronisation pipes.
    pub(super) child_to_parent_write: RawFd,
    pub(super) parent_to_child_read: RawFd,
    /// The write end of the launch's setup log pipe (see
    /// [`super::setup_log`]).
    pub(super) log_fd: RawFd,
    /// The most verbose level the supervisor's subscribers want, as
    /// `LevelFilter`'s `Display` form (`"off"`, `"warn"`, ...), so the helper
    /// does not encode events nobody will record.
    pub(super) log_max_level: String,
    /// The caller's `LD_PRELOAD` as raw bytes, when the helper was started
    /// without the AgentHarborFS interpose shim it named
    /// ([`withhold_interpose_shim`]): the workload starts with it again.
    pub(super) workload_ld_preload: Option<Vec<u8>>,
}

/// The dynamic loader's preload variable.
const LD_PRELOAD: &str = "LD_PRELOAD";

/// The file-name stem of the AgentHarborFS interpose shim
/// (`libagentharborfs_interpose_shim.so`).
const INTERPOSE_SHIM_STEM: &str = "agentharborfs_interpose_shim";

/// Remove the AgentHarborFS interpose shim from `env`'s `LD_PRELOAD`, for the
/// setup helper's own environment, and return the caller's full
/// `LD_PRELOAD` (raw bytes) for the workload. `None`, leaving `env` as it
/// was, when no preloaded library is the shim.
///
/// A caller bound to an interpose branch (`specs/CLI/snapshot.md` § `ah
/// branch exec`, "Branches isolated by process interposition": "A nested
/// `ah sandbox` ... stays in the branch and binds every process it starts")
/// carries the shim, the daemon endpoint and the branch id. The shim
/// mediates every path operation of the process it is loaded into, so the
/// helper's construction of the mount namespace would be served by the
/// branch, not the kernel
/// (`issues/2026-11-26-a-nested-ah-sandbox-inside-an-interpose-branch-cannot-build-its-mount-tree.org`).
/// The helper is this build's own code and never touches the workspace's
/// content; the workload, and everything it starts, is bound again.
/// Other preloaded libraries stay in both.
pub(super) fn withhold_interpose_shim(env: &mut ChildEnv) -> Option<Vec<u8>> {
    use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
    let original = env.get(LD_PRELOAD)?.to_os_string();
    // ld.so(8): the list is separated by colons or spaces.
    let entries: Vec<&[u8]> = original
        .as_bytes()
        .split(|byte| *byte == b':' || *byte == b' ')
        .filter(|entry| !entry.is_empty())
        .collect();
    let is_shim = |entry: &&[u8]| {
        std::path::Path::new(std::ffi::OsStr::from_bytes(entry))
            .file_name()
            .is_some_and(|name| {
                name.as_bytes()
                    .windows(INTERPOSE_SHIM_STEM.len())
                    .any(|window| window == INTERPOSE_SHIM_STEM.as_bytes())
            })
    };
    if !entries.iter().any(is_shim) {
        return None;
    }
    let kept: Vec<&[u8]> = entries.into_iter().filter(|entry| !is_shim(entry)).collect();
    if kept.is_empty() {
        env.remove(LD_PRELOAD);
    } else {
        env.set(LD_PRELOAD, std::ffi::OsString::from_vec(kept.join(&b':')));
    }
    Some(original.into_vec())
}

/// The descriptors the setup helper inherits besides its payload, as the
/// supervisor numbered them.
pub(super) struct SetupFds {
    pub(super) child_to_parent_write: RawFd,
    pub(super) parent_to_child_read: RawFd,
    pub(super) log: RawFd,
}

impl SetupPayload {
    pub(super) fn new(
        manager: &ProcessManager,
        prepared: PreparedLaunch,
        host: HostIdentity,
        supervisor_pid: Pid,
        supervisor_cwd: Option<PathBuf>,
        fds: &SetupFds,
        workload_ld_preload: Option<Vec<u8>>,
    ) -> Self {
        use std::os::unix::ffi::OsStringExt as _;
        Self {
            workload_ld_preload,
            magic: PAYLOAD_MAGIC.to_string(),
            manager: manager.clone(),
            prepared,
            host,
            supervisor_pid: supervisor_pid.as_raw(),
            supervisor_cwd: supervisor_cwd.map(|dir| dir.into_os_string().into_vec()),
            child_to_parent_write: fds.child_to_parent_write,
            parent_to_child_read: fds.parent_to_child_read,
            log_fd: fds.log,
            log_max_level: tracing::level_filters::LevelFilter::current().to_string(),
        }
    }

    /// Every descriptor the helper receives besides the payload itself. Each
    /// crossed the helper's `execve` only because the forked child cleared
    /// its close-on-exec flag; the helper sets it again before anything else,
    /// so that none of them can reach the workload (the resolver control
    /// channel in particular is a capability the guest must never hold; see
    /// `ProcessConfig::resolver_control_fd`). The pinned writable
    /// directories are moreover closed outright once the mount tree is
    /// final (see `super::pinned`).
    fn inherited_fds(&self) -> impl Iterator<Item = RawFd> + '_ {
        [
            self.child_to_parent_write,
            self.parent_to_child_read,
            self.log_fd,
        ]
        .into_iter()
        .chain(self.manager.config.resolver_control_fd)
        .chain(self.manager.launch_options.pinned_binds.iter().map(|bind| bind.fd))
    }
}

/// An `execve` of the setup helper, fully prepared before `fork` so the
/// child only has to issue system calls.
///
/// Holds the payload memfd and the `argv`/`envp` strings; the pointer arrays
/// point into the strings' heap buffers, which do not move when the vectors
/// holding the `CString`s do.
pub(super) struct SetupExec {
    /// The payload memfd, open until this is dropped after the fork; the
    /// child passes it to the helper by number (see `keep_across_exec`).
    _payload: OwnedFd,
    _argv: Vec<CString>,
    argv_ptrs: Vec<*const libc::c_char>,
    _envp: Vec<CString>,
    envp_ptrs: Vec<*const libc::c_char>,
    /// Descriptors the helper needs that were opened `O_CLOEXEC` (so that
    /// sibling launches never inherit them): their flag is cleared in the
    /// child, right before `execve`.
    keep_across_exec: Vec<RawFd>,
    /// Execute the helper with the `execve` system call itself rather than
    /// libc's wrapper: set when the helper's environment withholds a preloaded
    /// AgentHarborFS interpose shim ([`withhold_interpose_shim`]), whose
    /// `execve` hook, still loaded in this forked copy of the caller, would put
    /// it back.
    raw_execve: bool,
}

impl SetupExec {
    /// Serialize `payload` into a memfd and prepare the helper's `execve`.
    /// The helper's environment is `env` (the supervisor's, captured before
    /// forking, which the setup and its `ip`/`nft` helpers run with, as a
    /// forked child used to) plus [`SETUP_FD_ENV`]. `keep_fds` are the
    /// other descriptors the helper uses (synchronisation pipes, the resolver
    /// control channel).
    pub(super) fn prepare(
        payload: &SetupPayload,
        env: &ChildEnv,
        keep_fds: &[RawFd],
        raw_execve: bool,
    ) -> Result<Self> {
        let encoded = serde_json::to_vec(payload).map_err(|e| {
            Error::Execution(format!("failed to encode the sandbox setup request: {e}"))
        })?;
        // SAFETY: memfd_create with a NUL-terminated name; the returned
        // descriptor is checked and then owned.
        let raw = unsafe {
            libc::memfd_create(
                c"agent-harbor-sandbox-setup".as_ptr(),
                libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
            )
        };
        if raw < 0 {
            return Err(Error::Execution(format!(
                "failed to create the sandbox setup request memfd: {}",
                std::io::Error::last_os_error()
            )));
        }
        // SAFETY: `raw` is a fresh descriptor nothing else owns.
        let payload_fd = unsafe { OwnedFd::from_raw_fd(raw) };
        std::fs::File::from(payload_fd.try_clone()?).write_all(&encoded).map_err(|e| {
            Error::Execution(format!("failed to write the sandbox setup request: {e}"))
        })?;
        // Freeze the payload: a forked sibling holding a copy of the
        // descriptor (between its fork and exec) cannot alter it, and the
        // helper refuses a payload that is not sealed (see the module
        // documentation).
        // SAFETY: fcntl(F_ADD_SEALS) on a descriptor we own.
        if unsafe { libc::fcntl(payload_fd.as_raw_fd(), libc::F_ADD_SEALS, REQUIRED_SEALS) } == -1 {
            return Err(Error::Execution(format!(
                "failed to seal the sandbox setup request: {}",
                std::io::Error::last_os_error()
            )));
        }

        let marker = SETUP_FD_ENV.to_bytes();
        let mut envp: Vec<CString> = env
            .to_envp()
            .into_iter()
            .filter(|entry| {
                let bytes = entry.as_bytes();
                !(bytes.starts_with(marker) && bytes.get(marker.len()) == Some(&b'='))
            })
            .collect();
        let mut fd_entry = marker.to_vec();
        fd_entry.push(b'=');
        fd_entry.extend_from_slice(payload_fd.as_raw_fd().to_string().as_bytes());
        envp.push(CString::new(fd_entry).expect("an integer and an ASCII name hold no NUL"));
        let argv = vec![HELPER_ARGV0.to_owned()];

        let null_terminated = |strings: &[CString]| {
            strings.iter().map(|s| s.as_ptr()).chain([std::ptr::null()]).collect::<Vec<_>>()
        };
        let mut keep_across_exec = vec![payload_fd.as_raw_fd()];
        keep_across_exec.extend_from_slice(keep_fds);
        Ok(Self {
            argv_ptrs: null_terminated(&argv),
            envp_ptrs: null_terminated(&envp),
            _payload: payload_fd,
            _argv: argv,
            _envp: envp,
            keep_across_exec,
            raw_execve,
        })
    }

    /// Become the setup helper. Runs in the forked child and never returns.
    ///
    /// Only async-signal-safe system calls on values prepared before the
    /// fork: no allocation, no formatting beyond a fixed stack buffer, no
    /// `tracing`, no std lock. On failure it reports one
    /// `agent-harbor sandbox: ...` line on stderr and `_exit`s with 1 (not
    /// `exit`, which would run the supervisor's `atexit` handlers and flush
    /// its stdio buffers in this copy of it).
    pub(super) fn exec_in_child(&self, stdio: &ChildStdio) -> ! {
        // First, so that a failure below is reported to the caller's capture.
        if let Err(e) = apply_child_stdio(stdio) {
            fail_before_exec(format_args!(
                "Failed to redirect the sandbox's standard streams: {e}"
            ));
        }
        for &fd in &self.keep_across_exec {
            // SAFETY: fcntl(F_SETFD) only changes this process's fd flags.
            if unsafe { libc::fcntl(fd, libc::F_SETFD, 0) } == -1 {
                fail_before_exec(format_args!(
                    "Failed to pass descriptor {fd} to the sandbox setup: {}",
                    nix::errno::Errno::last()
                ));
            }
        }
        // SAFETY: both arrays are NULL-terminated and point at live,
        // NUL-terminated strings owned by `self`. The raw system call is
        // async-signal-safe like the wrapper (execve(2)).
        unsafe {
            if self.raw_execve {
                libc::syscall(
                    libc::SYS_execve,
                    SELF_EXE.as_ptr(),
                    self.argv_ptrs.as_ptr(),
                    self.envp_ptrs.as_ptr(),
                );
            } else {
                libc::execve(
                    SELF_EXE.as_ptr(),
                    self.argv_ptrs.as_ptr(),
                    self.envp_ptrs.as_ptr(),
                );
            }
        }
        fail_before_exec(format_args!(
            "Failed to execute the sandbox setup helper ({}): {}",
            "/proc/self/exe",
            nix::errno::Errno::last()
        ))
    }
}

/// Report a failure of the forked child before it executed the helper, and
/// leave with `_exit(1)`. Async-signal-safe (see [`SetupFailureLine`]).
fn fail_before_exec(message: std::fmt::Arguments<'_>) -> ! {
    let mut line = SetupFailureLine::new();
    // `SetupFailureLine` never fails a write (it truncates instead).
    let _ = std::fmt::Write::write_fmt(&mut line, message);
    line.write_to_stderr();
    // SAFETY: _exit is async-signal-safe and ends the process.
    unsafe { libc::_exit(1) }
}

/// The `.init_array` entry that turns a process started by
/// [`SetupExec::exec_in_child`] into the setup helper.
///
/// A constructor rather than a call in `main`, so every program linking
/// sandbox-core (the CLI, the servers, `sbx-helper`, every test binary)
/// works as its own helper without cooperation. The dynamic loader (or, in
/// a static binary, libc's start-up code) calls it before `main`, with the
/// environment set up and one thread; both glibc and musl call
/// `.init_array` entries, musl without arguments, which is why this takes
/// none. [`ensure_setup_helper_linked`] keeps the linker from dropping it.
/// See <https://refspecs.linuxfoundation.org/LSB_5.0.0/LSB-Core-generic/LSB-Core-generic/specialsections.html>.
#[used]
#[link_section = ".init_array"]
static SETUP_HELPER_ENTRY: extern "C" fn() = setup_helper_entry;

/// Make sure [`SETUP_HELPER_ENTRY`] is linked into any program that can
/// launch a sandbox. Rust links a library's object files only when a symbol
/// in them is used, and nothing calls the entry by name; taking its address
/// on the launch path is that use.
pub(super) fn ensure_setup_helper_linked() {
    std::hint::black_box(&SETUP_HELPER_ENTRY);
}

extern "C" fn setup_helper_entry() {
    // SAFETY: getenv/unsetenv with a NUL-terminated name, before `main`, in
    // a process that has one thread, so nothing reads the environment
    // concurrently.
    let value = unsafe { libc::getenv(SETUP_FD_ENV.as_ptr()) };
    if value.is_null() {
        // An ordinary start of the program.
        return;
    }
    // SAFETY: getenv returned a NUL-terminated string, copied before
    // unsetenv may free it.
    let fd = parse_fd(unsafe { CStr::from_ptr(value) }.to_bytes());
    unsafe {
        libc::unsetenv(SETUP_FD_ENV.as_ptr());
    }
    let error = match std::panic::catch_unwind(|| run_setup_helper(fd)) {
        Ok(error) => error,
        Err(_) => "the sandbox setup panicked".to_string(),
    };
    abort_sandbox_setup(format_args!("{error}"))
}

/// A decimal descriptor number, as [`SetupExec::prepare`] writes it.
fn parse_fd(value: &[u8]) -> Option<RawFd> {
    std::str::from_utf8(value).ok()?.parse::<RawFd>().ok().filter(|fd| *fd >= 0)
}

/// Whether the kernel started this image in secure-execution mode
/// (`AT_SECURE`): set-user-ID, set-group-ID or file capabilities granted it
/// more privileges than its executor had.
fn running_with_elevated_privileges() -> bool {
    // SAFETY: getauxval only reads the auxiliary vector.
    unsafe { libc::getauxval(libc::AT_SECURE) != 0 }
}

/// Read and check the setup request from `fd` (which this takes ownership
/// of and closes). Returns the reason it is not acceptable.
fn read_payload(fd: Option<RawFd>) -> std::result::Result<SetupPayload, String> {
    let Some(fd) = fd else {
        return Err(format!(
            "{} does not name a descriptor; refusing to run",
            SETUP_FD_ENV.to_string_lossy()
        ));
    };
    // SAFETY: fcntl(F_GET_SEALS) on a descriptor number; a stray value only
    // makes it fail (EBADF, or EINVAL for anything but a memfd).
    let seals = unsafe { libc::fcntl(fd, libc::F_GET_SEALS) };
    if seals == -1 || seals & REQUIRED_SEALS != REQUIRED_SEALS {
        return Err(format!(
            "{} does not name a sealed sandbox setup request; refusing to run",
            SETUP_FD_ENV.to_string_lossy()
        ));
    }
    // SAFETY: a sealed memfd that the launcher passed for this process to
    // own; nothing else in this fresh image refers to it.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    let mut encoded = Vec::new();
    if let Err(e) = file
        .seek(std::io::SeekFrom::Start(0))
        .and_then(|_| file.read_to_end(&mut encoded))
    {
        return Err(format!("Failed to read the sandbox setup request: {e}"));
    }
    drop(file);
    let payload: SetupPayload = serde_json::from_slice(&encoded)
        .map_err(|e| format!("Failed to decode the sandbox setup request: {e}"))?;
    if payload.magic != PAYLOAD_MAGIC {
        return Err("the sandbox setup request has an unknown format; refusing to run".to_string());
    }
    Ok(payload)
}

/// Read the payload from `fd` and run the setup, which ends in the
/// workload's `execve` or the process's exit. Returns only the reason the
/// setup could not start.
fn run_setup_helper(fd: Option<RawFd>) -> String {
    // First, before the payload is even read: see the module documentation.
    if running_with_elevated_privileges() {
        return format!(
            "{} is set for a program running with elevated privileges \
             (set-user-ID, set-group-ID or file capabilities); refusing to run",
            SETUP_FD_ENV.to_string_lossy()
        );
    }
    let payload = match read_payload(fd) {
        Ok(payload) => payload,
        Err(reason) => return reason,
    };
    // Before anything can execute something: see `inherited_fds`.
    for inherited in payload.inherited_fds() {
        if let Err(e) = super::setup_log::set_cloexec(inherited) {
            return format!(
                "Failed to keep descriptor {inherited} of the sandbox setup from the \
                 workload: {e}"
            );
        }
    }
    if nix::unistd::getppid().as_raw() != payload.supervisor_pid {
        return format!(
            "the sandbox setup request names supervisor {}, which is not this \
             process's parent (it exited, or the request is stale); refusing to run",
            payload.supervisor_pid
        );
    }
    // From here on, the supervisor's logs see what the setup reports.
    super::setup_log::install_in_helper(
        payload.log_fd,
        payload
            .log_max_level
            .parse()
            .unwrap_or(tracing::level_filters::LevelFilter::OFF),
    );
    let SetupPayload {
        manager,
        prepared,
        host,
        supervisor_pid,
        supervisor_cwd,
        child_to_parent_write,
        parent_to_child_read,
        workload_ld_preload,
        ..
    } = payload;
    let supervisor_cwd = supervisor_cwd.map(|bytes| {
        use std::os::unix::ffi::OsStringExt as _;
        PathBuf::from(std::ffi::OsString::from_vec(bytes))
    });
    manager.run_sandbox_setup(SetupContext {
        prepared,
        host,
        supervisor_pid: Pid::from_raw(supervisor_pid),
        supervisor_cwd,
        child_to_parent_write,
        parent_to_child_read,
        workload_ld_preload: workload_ld_preload.map(|bytes| {
            use std::os::unix::ffi::OsStringExt as _;
            std::ffi::OsString::from_vec(bytes)
        }),
    })
}

/// What [`ProcessManager::run_sandbox_setup`] needs besides the manager.
pub(super) struct SetupContext {
    prepared: PreparedLaunch,
    host: HostIdentity,
    supervisor_pid: Pid,
    supervisor_cwd: Option<PathBuf>,
    child_to_parent_write: RawFd,
    parent_to_child_read: RawFd,
    /// The caller's `LD_PRELOAD` the helper was started without; see
    /// [`SetupPayload::workload_ld_preload`].
    workload_ld_preload: Option<std::ffi::OsString>,
}

impl ProcessManager {
    /// Set the sandbox up and execute the workload in it. Runs in the setup
    /// helper (a fresh, single-threaded process; see the module
    /// documentation), as the sandbox's first child, and never returns:
    /// it ends in the workload's `execve`, in waiting for the PID-namespace
    /// init, or in `abort_sandbox_setup`.
    fn run_sandbox_setup(&self, context: SetupContext) -> ! {
        let SetupContext {
            prepared,
            host,
            supervisor_pid,
            supervisor_cwd,
            child_to_parent_write,
            parent_to_child_read,
            workload_ld_preload,
        } = context;
        // A sandbox with a home layer dies with its launcher, at both
        // levels: its layer is removed when the launcher reaps this helper,
        // or swept once the launcher is gone (§5.4.3).
        let dies_with_parent = self.launch_options.die_with_parent || prepared.home_layer.is_some();
        // Validated by the parent before it forked.
        let args: Vec<CString> = match self
            .config
            .command
            .iter()
            .map(|s| CString::new(s.as_str()))
            .collect::<std::result::Result<Vec<CString>, _>>()
        {
            Ok(args) if !args.is_empty() => args,
            _ => abort_sandbox_setup(format_args!("the sandbox command is invalid")),
        };
        let program = &self.config.command[0];

        // The workload's environment, built up locally and handed to
        // execve. This process's own environment is the supervisor's,
        // captured before the fork (see [`SetupExec::prepare`]).
        let mut child_env = ChildEnv::inherited();
        // The workload is bound again: see `withhold_interpose_shim`.
        if let Some(preload) = &workload_ld_preload {
            child_env.set(LD_PRELOAD, preload);
        }

        // A session of our own: no controlling terminal (so the
        // workload cannot inject input into the caller's terminal
        // with TIOCSTI), and a process group whose id is this PID,
        // which the supervisor signals to tear the sandbox down.
        if self.launch_options.new_session {
            if let Err(e) = nix::unistd::setsid() {
                abort_sandbox_setup(format_args!(
                    "Failed to start a new session for the sandbox: {}",
                    e
                ));
            }
        }

        // Check if we need to set up namespaces
        let has_pid_ns = self.namespace_config.as_ref().map(|c| c.pid_ns).unwrap_or(false);
        let has_mount_ns = self.namespace_config.as_ref().map(|c| c.mount_ns).unwrap_or(false);

        // A sandbox that allows nesting: enter the delegated `job/` cgroup
        // first, so the cgroup namespace unshared below is rooted there
        // (`nested_cgroup`, §31.2).
        if let Some(placement) = &self.launch_options.nested_cgroup {
            if let Err(e) = super::nested_cgroup::enter_job_cgroup(placement) {
                abort_sandbox_setup(format_args!("{}", e));
            }
        }

        // Create namespaces in this child process
        // Returns true if 2 UIDs are mapped (privilege dropping to UID 1 is possible)
        let can_drop_to_uid_1 = if let Some(ref ns_config) = self.namespace_config {
            match self.setup_namespaces_in_child_with_sync(
                ns_config,
                child_to_parent_write,
                parent_to_child_read,
            ) {
                Ok(can_drop) => can_drop,
                Err(e) => {
                    abort_sandbox_setup(format_args!(
                        "Failed to set up namespaces in child: {}",
                        e
                    ));
                }
            }
        } else {
            false
        };

        // Close sync pipes (no longer needed)
        let _ = close(child_to_parent_write);
        let _ = close(parent_to_child_read);

        // ... and leave `job/` for `job/workload/` before anything else is
        // forked, so `job/` holds no process and a nested launcher can
        // distribute controllers from it.
        if let Some(placement) = &self.launch_options.nested_cgroup {
            if let Err(e) = super::nested_cgroup::enter_workload_cgroup(placement) {
                abort_sandbox_setup(format_args!("{}", e));
            }
        }

        // Die with the supervisor. Armed only now because the
        // credential change made while anchoring the inside-ns
        // identity above clears the parent-death signal. If the
        // supervisor already died meanwhile, we were reparented and
        // the signal will never come: leave on our own.
        if dies_with_parent {
            if let Err(e) = arm_parent_death_signal() {
                abort_sandbox_setup(format_args!(
                    "Failed to arm the sandbox's parent-death signal: {}",
                    e
                ));
            }
            if nix::unistd::getppid() != supervisor_pid {
                abort_sandbox_setup(format_args!(
                    "The sandbox supervisor exited during setup; aborting"
                ));
            }
        }

        // If PID namespace is enabled, we need a second fork.
        // After unshare(CLONE_NEWPID), THIS process is still in the parent PID namespace.
        // Only children forked AFTER unshare will be in the new PID namespace.
        if has_pid_ns {
            debug!("Second fork to enter PID namespace as PID 1");
            match unsafe { nix::unistd::fork() } {
                Ok(nix::unistd::ForkResult::Parent { child: grandchild }) => {
                    // First child: wait for grandchild and propagate exit status
                    debug!(
                        "First child waiting for grandchild PID {} (will be PID 1 in new namespace)",
                        grandchild
                    );
                    // Nothing left to report from here, and holding the
                    // log pipe for the sandbox's lifetime would keep the
                    // supervisor's forwarder waiting just as long.
                    super::setup_log::detach_in_helper();
                    // Only the sandbox init uses the pinned directories.
                    self.release_pinned_binds();
                    match wait::waitpid(grandchild, None) {
                        Ok(wait::WaitStatus::Exited(_, code)) => {
                            debug!("Grandchild exited with code {}", code);
                            std::process::exit(code);
                        }
                        Ok(wait::WaitStatus::Signaled(_, signal, _)) => {
                            debug!("Grandchild terminated by signal {:?}", signal);
                            // Convert signal to exit code (128 + signal number)
                            std::process::exit(128 + signal as i32);
                        }
                        Ok(other) => {
                            // On stderr: this process no longer logs (see
                            // `detach_in_helper` above).
                            abort_sandbox_setup(format_args!(
                                "Unexpected status of the sandbox init: {:?}",
                                other
                            ));
                        }
                        Err(e) => {
                            abort_sandbox_setup(format_args!(
                                "Failed to wait for grandchild: {}",
                                e
                            ));
                        }
                    }
                }
                Ok(nix::unistd::ForkResult::Child) => {
                    // Grandchild: now PID 1 in the new PID namespace!
                    info!("Grandchild is now PID 1 in new PID namespace");

                    // Die with the first child: when the supervisor
                    // kills it, this init (and with it the whole PID
                    // namespace) must not survive, reparented. As the
                    // namespace init, getppid() is 0 here, so there is
                    // no reparenting check; the supervisor's
                    // process-group kill covers the fork-to-prctl gap.
                    if dies_with_parent {
                        if let Err(e) = arm_parent_death_signal() {
                            abort_sandbox_setup(format_args!(
                                "Failed to arm the sandbox init's parent-death signal: {}",
                                e
                            ));
                        }
                    }

                    // The programs and processes this init starts for the
                    // setup get no directory the caller left open. Marked
                    // again right before the workload's exec, for what the
                    // setup itself opens. A branch view hides nothing.
                    if self.mount_namespace_scope == MountNamespaceScope::Sandbox {
                        if let Err(e) = mark_inherited_fds_cloexec(KeptFromWorkload::Directories) {
                            abort_sandbox_setup(format_args!(
                                "Failed to keep inherited directories out of the sandbox's \
                                 setup: {}",
                                e
                            ));
                        }
                    }

                    // Mount /proc for the new PID namespace
                    // This will now work because we're actually IN the new PID namespace
                    // NOTE: mount_proc() now handles bind mount setup internally, BEFORE
                    // mounting tmpfs on /tmp, to prevent shadowing of mounts under /tmp
                    if let Err(e) = self.mount_proc(&host, &prepared, &mut child_env) {
                        abort_sandbox_setup(format_args!(
                            "Failed to establish the sandbox's private mount tree: {}",
                            e
                        ));
                    }

                    // DNS helpers inherit the setup pipe too. Protect it before
                    // any such fork, so a workload cannot forge lifecycle frames
                    // by opening a helper's /proc/<pid>/fd entry.
                    if self.launch_options.observation_marker.is_some()
                        && unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } != 0
                    {
                        abort_sandbox_setup(format_args!(
                            "cannot protect workload observation pipe"
                        ));
                    }

                    // Set up network isolation if network namespace is enabled
                    // We're now inside the new network namespace, so bring up loopback
                    let has_net_ns =
                        self.namespace_config.as_ref().map(|c| c.net_ns).unwrap_or(false);
                    if has_net_ns {
                        if let Err(e) = self.setup_network_isolation() {
                            // FAIL CLOSED (agent-harbor#647): a sandbox
                            // whose network namespace is not set up
                            // must not run the command.
                            abort_sandbox_setup(format_args!(
                                "sandbox network setup failed: {}; refusing to run the command",
                                e
                            ));
                        }

                        // EX8 / EX8b: install the per-host egress
                        // allowlist firewall inside this netns when
                        // internet is enabled and an allowlist was
                        // requested. This is deny-by-default and MUST
                        // fail closed: if the ruleset (or, for EX8b, the
                        // filtering resolver) cannot be installed we
                        // abort the session rather than expose
                        // unrestricted network to a third-party Extra.
                        //
                        // EX8b (DNS-informed dynamic allowlist) is
                        // preferred whenever a HOST allowlist is present;
                        // the EX8 static-IP path remains as the fallback
                        // for a launch that passed only pre-resolved IPs.
                        if self.config.allow_internet {
                            // EG1: an armed egress broker wires a resolver
                            // control channel (`resolver_control_fd`). Its
                            // presence forces the deny-by-default dynamic
                            // path — even with an initially-empty host
                            // allowlist — so the in-netns filtering
                            // resolver runs and an approved `AddHost` grant
                            // can widen it live.
                            let dynamic = !self.config.egress_allowlist_hosts.is_empty()
                                || self.config.resolver_control_fd.is_some();
                            let static_ip = !dynamic && self.has_static_egress_allowlist();
                            let outcome = if dynamic {
                                self.setup_dynamic_egress_firewall()
                            } else if static_ip {
                                self.setup_egress_firewall()
                            } else {
                                Ok(())
                            };
                            if let Err(e) = outcome {
                                abort_sandbox_setup(format_args!(
                                    "Failed to install per-host egress allowlist \
                                     firewall: {} — aborting session rather than \
                                     running with unrestricted network",
                                    e
                                ));
                            }
                            // slirp4netns kept the host loopback only for
                            // these ports; narrow it to them (fail closed).
                            if let Err(e) = self.setup_host_loopback_firewall() {
                                abort_sandbox_setup(format_args!(
                                    "Failed to narrow the host loopback to its allowed \
                                     ports: {} — aborting session rather than exposing \
                                     every local service of the host",
                                    e
                                ));
                            }
                            // An address admitted for one service is
                            // narrowed to its ports (fail closed).
                            if let Err(e) = self.setup_egress_port_restriction_firewall() {
                                abort_sandbox_setup(format_args!(
                                    "Failed to narrow admitted egress addresses to their \
                                     allowed ports: {} — aborting session rather than \
                                     exposing every service of those hosts",
                                    e
                                ));
                            }
                        }
                    }

                    // Continue to exec below
                }
                Err(e) => {
                    abort_sandbox_setup(format_args!("Second fork failed: {}", e));
                }
            }
        } else {
            // A requested mount namespace carries the same fail-closed
            // contract even when PID isolation is disabled. Without a
            // mount namespace there is nothing private to initialize.
            if has_mount_ns {
                if let Err(e) = self.mount_proc(&host, &prepared, &mut child_env) {
                    abort_sandbox_setup(format_args!(
                        "Failed to establish the sandbox's private mount tree: {}",
                        e
                    ));
                }
            }
        }

        // Enter the working directory through the sandbox's own view
        // (every mount is in place by now).
        match self.enter_working_directory(has_mount_ns, supervisor_cwd.as_deref()) {
            Ok(Some(dir)) => sync_pwd_with_working_directory(&mut child_env, &dir),
            Ok(None) => {}
            Err(e) => {
                abort_sandbox_setup(format_args!("{}", e));
            }
        }

        // The mount tree and the working directory are final: every pinned
        // path must still reach the directory validated before the launch
        // (a swap anywhere during the setup fails closed here), and the
        // pinned descriptors are closed, never reaching the workload.
        if let Err(e) = self.verify_and_release_pinned_binds() {
            abort_sandbox_setup(format_args!("{}", e));
        }

        // Set environment variables that help tools understand we're in a sandbox.
        // The "container" variable is a common convention used by systemd, podman,
        // and other container runtimes to signal a containerized environment.
        // A path-preserving view is NOT a container — the command runs with the
        // caller's own filesystem, devices and network — so claiming otherwise
        // would make tools take container code paths they should not.
        if self.mount_namespace_scope == MountNamespaceScope::Sandbox {
            child_env.set("container", "agent-harbor-sandbox");
        }

        // Set standard user identity environment variables.
        // With devcontainer-like UID mapping, the process will run as the real UID
        // after privilege dropping, so these should match the real user identity.
        // `host` was captured by the parent before forking.
        if let Some(host_user) = &host.user {
            // USER and LOGNAME should be set to the real username
            child_env.set("USER", host_user);
            child_env.set("LOGNAME", host_user);
        }
        // HOME is typically inherited from the parent, but ensure it's set
        // (it should already be set from the host environment)

        // Set user-provided environment variables
        for (key, value) in &self.config.env {
            child_env.set(key, value);
        }
        // The agent-sandbox marker (SDS3, `specs/Encrypted-Chat-History-Database.md`
        // § "Who loads the daemon key"): a process in the sandbox never tries
        // to load the daemon key. Set after the caller's environment, so an
        // inherited or caller-supplied value cannot unset it. Not for a
        // path-preserving view, which is the caller's own environment.
        if self.mount_namespace_scope == MountNamespaceScope::Sandbox {
            child_env.set(
                ah_domain_types::agent_harbor_state::AGENT_SANDBOX_ENV,
                ah_domain_types::agent_harbor_state::AGENT_SANDBOX_ENV_VALUE,
            );
        }

        // === Capability hardening and privilege drop ===
        //
        // Every step below is part of the security boundary, so a failure
        // that leaves the workload with more privilege than intended aborts
        // the launch instead of being logged and ignored. The only failures
        // tolerated are those that cannot leave any privilege behind; each
        // is explained where it is tolerated, and reported (the helper's
        // events reach the supervisor's logs, see `setup_log`).
        self.harden_capabilities();
        if can_drop_to_uid_1 && self.namespace_config.as_ref().is_some_and(|c| c.user_ns) {
            drop_to_real_identity(host.uid, host.gid);
        } else if self.namespace_config.as_ref().is_some_and(|c| c.user_ns) {
            debug!(
                "Skipping privilege drop: only single UID is mapped in namespace. \
                 Process keeps the inside-ns UID set by setup_user_mappings \
                 (the caller's real UID for identity mappings, UID 0 for \
                 devcontainer-style 0-to-real_uid mappings)."
            );
        }

        // Set NO_NEW_PRIVS to prevent setuid/setgid binaries (e.g., sudo) from
        // gaining elevated privileges inside the user namespace. Without this flag,
        // a setuid binary could regain UID 0 within the namespace and re-mount
        // over the protective tmpfs overlays that hide sensitive paths like ~/.ssh.
        // It also makes the kernel ignore file capabilities on execve, which is
        // what makes a bounding set this process could not reduce harmless
        // (see `harden_capabilities`). Applied after the privilege drop, before
        // the exec, so the executed program and all its descendants inherit it.
        // See: https://www.kernel.org/doc/html/latest/userspace-api/no_new_privs.html
        // SAFETY: plain prctl on the calling process with constant arguments.
        if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
            abort_sandbox_setup(format_args!(
                "Failed to set NO_NEW_PRIVS: {}; refusing to run the command",
                std::io::Error::last_os_error()
            ));
        }
        debug!("NO_NEW_PRIVS set successfully — setuid escalation blocked");

        // The namespace setup needs a few host values while constructing
        // UID/GID maps, so defer environment clearing until immediately
        // before exec. At this point the caller-provided environment is
        // the complete contract for the untrusted process.
        if self.environment_policy == ProcessEnvironmentPolicy::Clear {
            child_env.clear();
            for (key, value) in &self.config.env {
                child_env.set(key, value);
            }
            child_env.set("container", "agent-harbor-sandbox");
            child_env.set(
                ah_domain_types::agent_harbor_state::AGENT_SANDBOX_ENV,
                ah_domain_types::agent_harbor_state::AGENT_SANDBOX_ENV_VALUE,
            );
        }

        // The environment is final: nothing below adds to it. A caller's
        // `TMPDIR` that the sandbox made read-only is replaced here, not
        // where the mounts are made, because `config.env` carries it again.
        if has_mount_ns && self.mount_namespace_scope == MountNamespaceScope::Sandbox {
            Self::keep_temp_dir_writable(&mut child_env);
        }

        // Re-arm the parent-death signal: the privilege drop above
        // (a credential change) clears it. It survives the execve
        // below because NO_NEW_PRIVS rules out setuid transitions.
        if dies_with_parent {
            if let Err(e) = arm_parent_death_signal() {
                abort_sandbox_setup(format_args!(
                    "Failed to re-arm the sandbox's parent-death signal: {}",
                    e
                ));
            }
        }

        // Nothing but the standard streams may cross into a supervised
        // workload. Any other keeps what the caller left inheritable,
        // except that no descriptor of a directory crosses into a sandbox:
        // it would lead below what the sandbox hides. A branch view hides
        // nothing. Done before the filter is installed, so what the filter
        // denies cannot interfere.
        let in_sandbox = self.mount_namespace_scope == MountNamespaceScope::Sandbox;
        let kept = if self.launch_options.close_inherited_fds {
            Some(KeptFromWorkload::All)
        } else {
            in_sandbox.then_some(KeptFromWorkload::Directories)
        };
        if let Some(kept) = kept {
            if let Err(e) = mark_inherited_fds_cloexec(kept) {
                abort_sandbox_setup(format_args!(
                    "Failed to keep inherited descriptors out of the sandbox: {}; \
                     refusing to run the command",
                    e
                ));
            }
        }
        if in_sandbox {
            for fd in [libc::STDIN_FILENO, libc::STDOUT_FILENO, libc::STDERR_FILENO] {
                // A closed stream (`EBADF`) leads nowhere.
                if !matches!(is_directory(fd), Ok(false) | Err(nix::errno::Errno::EBADF)) {
                    abort_sandbox_setup(format_args!(
                        "Standard stream {fd} is a directory or cannot be examined; refusing \
                         to run the command"
                    ));
                }
            }
        }

        // The syscall filter goes in last: it denies the mount and
        // namespace APIs every step above needed. NO_NEW_PRIVS (set
        // above) is what lets an unprivileged process install it.
        // Fail closed: never exec the workload unfiltered. Every launch
        // prepares a filter (`ProcessManager::syscall_filter`), so a
        // launch without one is refused too.
        let Some(filter) = &prepared.syscall_filter else {
            abort_sandbox_setup(format_args!(
                "No seccomp filter was prepared for the sandbox; refusing to run the \
                 command unfiltered"
            ));
        };
        if let Err(e) = install_syscall_filter(filter) {
            abort_sandbox_setup(format_args!(
                "Failed to install the sandbox's seccomp filter: {}; \
                 refusing to run the command unfiltered",
                e
            ));
        }

        // Execute the command
        // In the PID namespace case, this is the grandchild (PID 1)
        // Without PID namespace, this is the first child
        // Note: this only returns on error (exec replaces the process on success)
        if self.launch_options.observation_marker.is_some()
            && self.namespace_config.as_ref().is_some_and(|config| config.pid_ns)
        {
            self.supervise_workload(&args, &child_env);
        }
        let e = exec_with_env(&args, &child_env);
        error!("Failed to exec {}: {}", program, e);
        // POSIX shell convention, so a caller propagating this
        // status distinguishes "no such command" from "found but
        // could not be executed" — the same two codes `sh` uses.
        std::process::exit(exit_code_for_exec_failure(e));
    }

    /// Clear the ambient capabilities, empty the bounding set and lock the
    /// securebits, so the workload can never hold or regain a capability.
    /// Runs while this process is still the root of the sandbox's user
    /// namespace (the bounding set and securebits need `CAP_SETPCAP`, which
    /// the privilege drop that follows gives up). Aborts the launch on any
    /// failure that could leave a capability within the workload's reach.
    ///
    /// See <https://man7.org/linux/man-pages/man7/capabilities.7.html>.
    fn harden_capabilities(&self) {
        // Whether this process may change its bounding set and securebits.
        // It does as the root of the sandbox's own user namespace (every
        // production launch); an unprivileged launch without a user
        // namespace does not, and cannot change either at all.
        let holds_setpcap = match holds_effective_capability(CAP_SETPCAP) {
            Ok(holds) => holds,
            Err(e) => abort_sandbox_setup(format_args!(
                "Failed to read the sandbox's capabilities: {e}; refusing to run the command"
            )),
        };

        // Ambient capabilities are added to the permitted and effective sets
        // on execve(), so they must not survive into the workload. Clearing
        // needs no privilege; EINVAL means a kernel before 4.3, which has no
        // ambient capabilities to clear.
        // SAFETY: plain prctl on the calling process with constant arguments.
        let cleared = unsafe {
            libc::prctl(
                libc::PR_CAP_AMBIENT,
                libc::PR_CAP_AMBIENT_CLEAR_ALL,
                0,
                0,
                0,
            )
        };
        if cleared != 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EINVAL) {
                abort_sandbox_setup(format_args!(
                    "Failed to clear the ambient capabilities: {e}; refusing to run the command"
                ));
            }
            warn!("the kernel has no ambient capabilities (PR_CAP_AMBIENT: {e}); nothing to clear");
        }

        // Drop every capability from the bounding set, which limits what the
        // process and its descendants can ever acquire (from a file with
        // capabilities, or by raising an ambient capability). The kernel's
        // own last capability ends the walk: PR_CAPBSET_READ fails with
        // EINVAL past it.
        let mut kept = Vec::new();
        for cap in 0..64 {
            // SAFETY: plain prctl reads and writes of this process's set.
            let present = unsafe { libc::prctl(libc::PR_CAPBSET_READ, cap, 0, 0, 0) };
            if present < 0 {
                break;
            }
            if present == 1 && unsafe { libc::prctl(libc::PR_CAPBSET_DROP, cap, 0, 0, 0) } != 0 {
                kept.push((cap, std::io::Error::last_os_error()));
            }
        }
        if !kept.is_empty() {
            if holds_setpcap {
                abort_sandbox_setup(format_args!(
                    "Failed to drop capabilities {kept:?} from the bounding set; \
                     refusing to run the command"
                ));
            }
            // Without CAP_SETPCAP this process holds no capability that the
            // drop could have taken away, and NO_NEW_PRIVS (set before the
            // exec, fatally) stops execve from granting file capabilities,
            // so the bounding set confers nothing on the workload.
            warn!(
                kept = kept.len(),
                "bounding set left as is: an unprivileged launch without a user namespace \
                 cannot change it (NO_NEW_PRIVS keeps the workload from gaining capabilities)"
            );
        } else {
            debug!("bounding set emptied");
        }

        // Lock the securebits so the kernel never grants capabilities on a
        // UID transition or for being root:
        // - SECBIT_NOROOT: UID 0 does not get every capability on execve()
        //   (without it, namespace-root regains them by exec'ing anything).
        // - SECBIT_NO_SETUID_FIXUP: no capability adjustment when switching
        //   between UID 0 and non-zero UIDs.
        // - SECBIT_KEEP_CAPS_LOCKED: SECBIT_KEEP_CAPS (keeping capabilities
        //   across a setuid transition) stays off; SECBIT_KEEP_CAPS itself is
        //   intentionally not set.
        // - SECBIT_NO_CAP_AMBIENT_RAISE: no ambient capability can be raised.
        // Each *_LOCKED bit, one above its flag, makes the flag permanent.
        // Values from <linux/securebits.h>: issecure_mask(X) = 1 << X.
        // See https://man7.org/linux/man-pages/man7/capabilities.7.html#Securebits
        // and https://github.com/torvalds/linux/blob/master/include/uapi/linux/securebits.h
        const SECBIT_NOROOT: libc::c_ulong = 1 << 0;
        const SECBIT_NOROOT_LOCKED: libc::c_ulong = 1 << 1;
        const SECBIT_NO_SETUID_FIXUP: libc::c_ulong = 1 << 2;
        const SECBIT_NO_SETUID_FIXUP_LOCKED: libc::c_ulong = 1 << 3;
        const SECBIT_KEEP_CAPS_LOCKED: libc::c_ulong = 1 << 5;
        const SECBIT_NO_CAP_AMBIENT_RAISE: libc::c_ulong = 1 << 6;
        const SECBIT_NO_CAP_AMBIENT_RAISE_LOCKED: libc::c_ulong = 1 << 7;
        let securebits = SECBIT_NOROOT
            | SECBIT_NOROOT_LOCKED
            | SECBIT_NO_SETUID_FIXUP
            | SECBIT_NO_SETUID_FIXUP_LOCKED
            | SECBIT_KEEP_CAPS_LOCKED
            | SECBIT_NO_CAP_AMBIENT_RAISE
            | SECBIT_NO_CAP_AMBIENT_RAISE_LOCKED;
        // SAFETY: plain prctl on the calling process with constant arguments.
        if unsafe { libc::prctl(libc::PR_SET_SECUREBITS, securebits, 0, 0, 0) } != 0 {
            let e = std::io::Error::last_os_error();
            if holds_setpcap {
                abort_sandbox_setup(format_args!(
                    "Failed to lock the securebits (0x{securebits:x}): {e}; \
                     refusing to run the command"
                ));
            }
            // Same reasoning as for the bounding set: nothing to lock away
            // from a process without capabilities, under NO_NEW_PRIVS.
            warn!(
                error = %e,
                "securebits left as is: an unprivileged launch without a user namespace \
                 cannot set them (NO_NEW_PRIVS keeps the workload from gaining capabilities)"
            );
        } else {
            debug!("securebits locked (0x{securebits:x})");
        }
    }
}

/// `CAP_SETPCAP` from `<linux/capability.h>`.
const CAP_SETPCAP: u32 = 8;

/// Whether the calling thread has `cap` in its effective set (`capget(2)`,
/// version 3). See <https://man7.org/linux/man-pages/man2/capget.2.html>.
fn holds_effective_capability(cap: u32) -> std::io::Result<bool> {
    let (_, data) = super::capget_self()?;
    let word = data
        .get((cap / 32) as usize)
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    Ok(word.effective & (1 << (cap % 32)) != 0)
}

/// Drop from the root of the sandbox's user namespace to the caller's real
/// UID and GID (mapped inside it), so the workload sees its usual identity,
/// not root. Runs after every step that needs namespace root (mounts,
/// [`ProcessManager::harden_capabilities`]) and only when the parent mapped
/// both IDs. Aborts the launch if the workload would keep running as root.
///
/// Order matters: supplementary groups, then the GID, then the UID, which
/// gives up `CAP_SETGID` with everything else.
/// See <https://man7.org/linux/man-pages/man2/setresuid.2.html>.
fn drop_to_real_identity(real_uid: u32, real_gid: u32) {
    use nix::unistd::{Gid, Uid, setgroups, setresgid, setresuid};

    debug!(
        "Dropping privileges from UID 0 to real UID {}, GID {} inside namespace",
        real_uid, real_gid
    );
    let gid = Gid::from_raw(real_gid);
    if let Err(first) = setgroups(&[gid]) {
        if let Err(e) = setgroups(&[]) {
            // A parent that wrote its maps directly had to deny setgroups
            // for this namespace (`/proc/<pid>/setgroups`, Linux 3.19+), and
            // then nobody in it can change the supplementary groups: they
            // stay the caller's own, which grants nothing it lacked. Any
            // other failure is unexpected.
            // See https://man7.org/linux/man-pages/man7/user_namespaces.7.html
            let denied = std::fs::read_to_string("/proc/self/setgroups")
                .is_ok_and(|state| state.trim() == "deny");
            if !denied {
                abort_sandbox_setup(format_args!(
                    "Failed to drop the supplementary groups ({first}, then {e}); \
                     refusing to run the command"
                ));
            }
            debug!("setgroups is denied in this namespace; supplementary groups unchanged");
        }
    }
    if let Err(e) = setresgid(gid, gid, gid) {
        abort_sandbox_setup(format_args!(
            "Failed to set the sandbox's GID to {real_gid}: {e}; refusing to run the \
             command as GID 0"
        ));
    }
    let uid = Uid::from_raw(real_uid);
    if let Err(e) = setresuid(uid, uid, uid) {
        abort_sandbox_setup(format_args!(
            "Failed to set the sandbox's UID to {real_uid}: {e}; refusing to run the \
             command as UID 0"
        ));
    }
    debug!(
        "Successfully dropped to UID {}, GID {} in namespace",
        real_uid, real_gid
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The payload survives the JSON round trip the helper depends on,
    /// including the parts with no natural JSON form: the compiled seccomp
    /// program and a working directory that is not UTF-8 (a `PathBuf` would
    /// refuse to serialize it and fail every launch from such a directory).
    #[test]
    fn payload_round_trips_a_filter_and_a_non_utf8_working_directory() {
        use std::os::unix::ffi::OsStrExt as _;

        let manager = ProcessManager::with_config(super::super::ProcessConfig {
            command: vec!["sh".into(), "-c".into(), "true".into()],
            ..Default::default()
        })
        .with_hosts_only_resolution(vec!["example.org".into()]);
        let program = vec![
            libc::sock_filter {
                code: 0x20,
                jt: 0,
                jf: 0,
                k: 4,
            },
            libc::sock_filter {
                code: 0x06,
                jt: 1,
                jf: 2,
                k: 0x7fff_0000,
            },
        ];
        let protected_config = ah_domain_types::agent_harbor_state::AgentHarborProtectedConfig {
            config_dirs: vec![PathBuf::from("/home/u/.config/agent-harbor")],
            config_files: vec![PathBuf::from("/ah/config.toml")],
            daemon_step_up_factors: Some(PathBuf::from(
                "/home/u/.local/share/agent-harbor/step-up-factors.json",
            )),
        };
        let prepared = PreparedLaunch {
            hosts_file: Some("127.0.0.1 example.org\n".into()),
            syscall_filter: Some(program.clone()),
            protected_config: protected_config.clone(),
            state_roots: vec![
                PathBuf::from("/home/u/.local/state/agent-harbor"),
                PathBuf::from("/ah"),
            ],
            copy_root_covers: vec![PathBuf::from("/tmp/ah-zfs-clones")],
            ..PreparedLaunch::default()
        };
        let cwd = PathBuf::from(std::ffi::OsStr::from_bytes(b"/tmp/not-utf8-\xff"));
        let payload = SetupPayload::new(
            &manager,
            prepared,
            HostIdentity {
                uid: 1000,
                gid: 100,
                user: Some("alice".into()),
            },
            Pid::from_raw(4242),
            Some(cwd.clone()),
            &SetupFds {
                child_to_parent_write: 7,
                parent_to_child_read: 9,
                log: 11,
            },
            Some(b"/lib/libagentharborfs_interpose_shim.so".to_vec()),
        );

        let encoded = serde_json::to_vec(&payload).expect("encode");
        let decoded: SetupPayload = serde_json::from_slice(&encoded).expect("decode");

        assert_eq!(decoded.magic, PAYLOAD_MAGIC);
        assert_eq!(decoded.manager.config.command, ["sh", "-c", "true"]);
        assert_eq!(
            decoded.manager.launch_options.hosts_only_resolution,
            Some(vec!["example.org".to_string()])
        );
        assert_eq!(
            decoded.prepared.hosts_file.as_deref(),
            Some("127.0.0.1 example.org\n")
        );
        assert_eq!(decoded.prepared.protected_config, protected_config);
        assert_eq!(
            decoded.prepared.state_roots,
            [
                PathBuf::from("/home/u/.local/state/agent-harbor"),
                PathBuf::from("/ah")
            ]
        );
        assert_eq!(
            decoded.prepared.copy_root_covers,
            [PathBuf::from("/tmp/ah-zfs-clones")],
            "the places to cover must reach the setup helper"
        );
        let decoded_program = decoded.prepared.syscall_filter.expect("filter");
        let fields = |p: &[libc::sock_filter]| {
            p.iter().map(|i| (i.code, i.jt, i.jf, i.k)).collect::<Vec<_>>()
        };
        assert_eq!(fields(&decoded_program), fields(&program));
        assert_eq!(
            (
                decoded.host.uid,
                decoded.host.gid,
                decoded.host.user.as_deref()
            ),
            (1000, 100, Some("alice"))
        );
        assert_eq!(decoded.supervisor_pid, 4242);
        assert_eq!(
            decoded.workload_ld_preload.as_deref(),
            Some(&b"/lib/libagentharborfs_interpose_shim.so"[..])
        );
        assert_eq!(
            decoded.supervisor_cwd.as_deref(),
            Some(cwd.as_os_str().as_bytes())
        );
        assert_eq!(
            (
                decoded.child_to_parent_write,
                decoded.parent_to_child_read,
                decoded.log_fd
            ),
            (7, 9, 11)
        );
        assert!(
            decoded.log_max_level.parse::<tracing::level_filters::LevelFilter>().is_ok(),
            "{:?}",
            decoded.log_max_level
        );
    }

    fn minimal_payload() -> SetupPayload {
        SetupPayload::new(
            &ProcessManager::with_config(super::super::ProcessConfig {
                command: vec!["true".into()],
                ..Default::default()
            }),
            PreparedLaunch::default(),
            HostIdentity {
                uid: 1,
                gid: 1,
                user: None,
            },
            Pid::from_raw(1),
            None,
            &SetupFds {
                child_to_parent_write: -1,
                parent_to_child_read: -1,
                log: -1,
            },
            None,
        )
    }

    /// WA3b F1: the setup helper of a launch bound to an AgentHarborFS
    /// interpose branch starts without the interpose shim and keeps every
    /// other preloaded library; the caller's whole `LD_PRELOAD` is returned
    /// for the workload. A launch that preloads no shim is left alone.
    #[test]
    fn the_setup_helper_starts_without_the_interpose_shim() {
        let shim = "/nix/store/x-ah/lib/libagentharborfs_interpose_shim.so";
        let mut env = ChildEnv::default();
        env.set(
            "LD_PRELOAD",
            format!("/opt/libtrace.so:{shim} /opt/libother.so"),
        );
        env.set("AGENTHARBORFS_BRANCH_ID", "00000000000000a1");
        let withheld = withhold_interpose_shim(&mut env).expect("the shim is withheld");
        assert_eq!(
            withheld,
            format!("/opt/libtrace.so:{shim} /opt/libother.so").into_bytes()
        );
        assert_eq!(
            env.get("LD_PRELOAD").and_then(std::ffi::OsStr::to_str),
            Some("/opt/libtrace.so:/opt/libother.so")
        );

        let mut only_shim = ChildEnv::default();
        only_shim.set("LD_PRELOAD", shim);
        assert!(withhold_interpose_shim(&mut only_shim).is_some());
        assert_eq!(
            only_shim.get("LD_PRELOAD"),
            None,
            "an emptied list is removed"
        );

        let mut unbound = ChildEnv::default();
        unbound.set("LD_PRELOAD", "/opt/libtrace.so");
        assert_eq!(withhold_interpose_shim(&mut unbound), None);
        assert_eq!(
            unbound.get("LD_PRELOAD").and_then(std::ffi::OsStr::to_str),
            Some("/opt/libtrace.so")
        );
        assert_eq!(withhold_interpose_shim(&mut ChildEnv::default()), None);
    }

    /// A memfd holding `bytes`, sealed with `seals`.
    fn memfd_with(bytes: &[u8], seals: libc::c_int) -> RawFd {
        // SAFETY: memfd_create with a NUL-terminated name.
        let fd = unsafe { libc::memfd_create(c"test".as_ptr(), libc::MFD_ALLOW_SEALING) };
        assert!(fd >= 0, "memfd_create: {}", std::io::Error::last_os_error());
        // SAFETY: a fresh descriptor, kept open (not dropped) for the caller.
        let mut file = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(fd) });
        file.write_all(bytes).expect("write payload");
        // SAFETY: fcntl on our own descriptor.
        assert_eq!(unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, seals) }, 0);
        fd
    }

    /// The payload the launcher writes (sealed, with the magic) is read
    /// back whole, and its descriptor is closed afterwards.
    #[test]
    fn a_sealed_payload_is_accepted_and_its_descriptor_closed() {
        let encoded = serde_json::to_vec(&minimal_payload()).expect("encode");
        let fd = memfd_with(&encoded, REQUIRED_SEALS);
        let payload = read_payload(Some(fd)).expect("a launcher payload is accepted");
        assert_eq!(payload.manager.config.command, ["true"]);
        // SAFETY: fcntl(F_GETFD) only queries.
        assert_eq!(
            unsafe { libc::fcntl(fd, libc::F_GETFD) },
            -1,
            "fd {fd} still open"
        );
    }

    /// Anything but a sealed memfd with a well-formed payload is refused
    /// with a reason, never acted on: an unsealed memfd (whose content a
    /// holder of the descriptor could still change), a descriptor that is
    /// not a memfd, a closed one, garbage, and a payload without the magic.
    #[test]
    fn anything_but_a_sealed_well_formed_payload_is_refused() {
        let encoded = serde_json::to_vec(&minimal_payload()).expect("encode");
        let unsealed = memfd_with(&encoded, 0);
        let refusal = read_payload(Some(unsealed)).err().expect("unsealed memfd refused");
        assert!(refusal.contains("sealed"), "{refusal}");
        // SAFETY: closing the test's own descriptor.
        unsafe { libc::close(unsealed) };

        let file = tempfile::tempfile().expect("a regular file");
        let refusal = read_payload(Some(file.as_raw_fd())).err().expect("regular file refused");
        assert!(refusal.contains("sealed"), "{refusal}");
        drop(file);

        let refusal = read_payload(Some(i32::MAX)).err().expect("closed descriptor refused");
        assert!(refusal.contains("sealed"), "{refusal}");
        let refusal = read_payload(None).err().expect("no descriptor refused");
        assert!(refusal.contains("does not name a descriptor"), "{refusal}");

        let garbage = memfd_with(b"not json", REQUIRED_SEALS);
        let refusal = read_payload(Some(garbage)).err().expect("garbage refused");
        assert!(refusal.contains("decode"), "{refusal}");

        let mut foreign = serde_json::to_value(minimal_payload()).expect("to value");
        foreign["magic"] = serde_json::Value::from("something-else/1");
        let foreign = memfd_with(
            &serde_json::to_vec(&foreign).expect("encode"),
            REQUIRED_SEALS,
        );
        let refusal = read_payload(Some(foreign)).err().expect("unknown format refused");
        assert!(refusal.contains("unknown format"), "{refusal}");
    }

    /// The descriptors the helper re-marks close-on-exec include the
    /// resolver control channel, the capability the guest must never hold.
    #[test]
    fn the_resolver_control_channel_is_among_the_inherited_descriptors() {
        let mut payload = minimal_payload();
        payload.manager.config.resolver_control_fd = Some(42);
        assert!(payload.inherited_fds().any(|fd| fd == 42));
    }

    /// Only a plain, non-negative decimal names a descriptor.
    #[test]
    fn parse_fd_accepts_only_descriptor_numbers() {
        assert_eq!(parse_fd(b"3"), Some(3));
        assert_eq!(parse_fd(b"0"), Some(0));
        for bad in [&b""[..], b"-1", b"3 ", b"x", b"\xff", b"99999999999"] {
            assert_eq!(parse_fd(bad), None, "{bad:?}");
        }
    }
}

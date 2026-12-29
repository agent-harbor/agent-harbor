// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The exec-time veto, shim side: the last moment at which a destructive
//! command can still be stopped.
//!
//! Spec: `specs/Agent-Safety-Prompts.md` § "Exec-time veto".
//!
//! Every exec hook in [`crate::posix`] calls [`refuse_before_exec`] first.
//! For anything outside the destructive class
//! ([`ah_command_trace_proto::exec_veto::classify`]) that is a handful of
//! basename comparisons and nothing else happens — the common path pays no syscall, no
//! allocation beyond the argv it already collects, and no round trip. The
//! exception is an exec whose basename is `find`, `bfs` or `git`, whose class
//! membership depends on what the arguments say: those are parsed, with the
//! same parser the server uses, and that parse allocates. Every other exec
//! leaves `classify` without a single argument having been read. For a
//! destructive-class command it is a blocking question to the trace server,
//! carrying the argv **the shell has already expanded**, which is the whole
//! point: the agent's own check saw `rm -rf $EMPTY/*`, this sees the twenty-one
//! top-level paths it became.
//!
//! # Fail closed
//!
//! Anything other than an explicit `allow` refuses the exec: no server, a dead
//! server, a wedged server, a short read, a reply that does not decode, a
//! policy the server does not have. The caller then sees `EPERM` and nothing
//! ran. This is the one place in the shim that does **not** fail open, and it
//! is deliberate — every other hook's job is observation, this one's job is
//! refusal.
//!
//! The timeout is `SO_RCVTIMEO`/`SO_SNDTIMEO`, so it bounds the round trip
//! once connected. A listener that is up but never accepts, with a full
//! backlog, blocks in `connect` instead; that is still not an allow — nothing
//! execs — but it is a stall rather than a refusal, and belongs to the
//! anti-halting monitor.
//!
//! # What switches it on
//!
//! [`EXEC_VETO_ENV`] in the process environment, plus a configured recorder
//! socket. The shim is preloaded into plenty of processes that have nothing to
//! do with a guarded session (the connect-redirect MITM, passthrough
//! recording), and denying *their* `rm` because no policy server is listening
//! would break them. The configuration is read once and latched, so a command
//! cannot switch the veto off for itself by unsetting the variable before it
//! execs; a child started with a scrubbed environment loses the shim
//! altogether, which is what the enforcement self-test measures.

use std::ffi::CStr;
use std::os::raw::c_char;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ah_command_trace_client::{ClientConfig, CommandTraceClient};
use ah_command_trace_proto::exec_veto::{
    DEFAULT_EXEC_VETO_TIMEOUT, EXEC_VETO_ENV, EXEC_VETO_SESSION_ENV, EXEC_VETO_SOCKET_ENV,
    EXEC_VETO_TIMEOUT_ENV, classify, render_refusal_line, veto_enabled_by,
};
use ah_command_trace_proto::exec_veto::{
    environment_names, environment_sent_when_unset, select_environment,
};
use ah_command_trace_proto::{
    ENVIRONMENT_HANDSHAKE_VERSION, ExecCheckEnvironmentRequest, ExecCheckRequest,
    command_id_for_pid,
};
use once_cell::sync::OnceCell;

use crate::passthrough::collect_args;
use crate::posix::{TraceGuard, get_current_dir, make_shim_io};

/// The veto's configuration for this process, read once.
#[derive(Debug, Clone)]
pub struct VetoConfig {
    /// The trace server's socket.
    socket_path: String,
    /// How long to wait for a verdict before refusing.
    timeout: Duration,
    /// The session this process belongs to, for the request.
    session_id: Vec<u8>,
}

static CONFIG: OnceCell<Option<VetoConfig>> = OnceCell::new();

/// At most one refusal line per process, so "stderr receives exactly one
/// line" holds even when a libc wrapper routes one exec through two hooks.
///
/// A process can only be refused twice through `posix_spawn` — a refused
/// `exec*` returns to a caller that has nothing left to run — and then it
/// prints one line while reporting `EPERM` for both. That is the deliberately
/// conservative side of this trade: a doubled line reads to the agent as two
/// separate refusals, while a missing one still leaves it the errno.
static REFUSAL_WRITTEN: AtomicBool = AtomicBool::new(false);

/// The veto's configuration, or `None` when this process is not running under
/// it. Latched when the shim loads ([`latch`], called from its constructor):
/// read on first use instead, a command could unset the switch in its own
/// environment before its first exec and meet no veto, and an exec hook in a
/// forked child would initialise it there.
pub fn config() -> Option<&'static VetoConfig> {
    CONFIG.get_or_init(read_config).as_ref()
}

/// Latch the veto's configuration, and declare its variables to the hooks as
/// one pinned group, armed when the veto is on: every child then gets this
/// process's values, absences included, whatever environment its exec is
/// given (`specs/Command-Execution-Tracing.md` § 8). Call from the shim's
/// constructor, before any hook can run an exec.
pub fn latch() {
    let armed = config().is_some();
    #[cfg(target_os = "linux")]
    if armed {
        crate::image_judge::latch();
        own_library::latch();
    }
    #[cfg(any(target_env = "gnu", target_os = "macos", target_os = "ios"))]
    stackable_hooks::declare_pinned_group(
        ah_command_trace_proto::exec_veto::EXEC_VETO_PINNED_SET,
        armed,
    );
    #[cfg(not(any(target_env = "gnu", target_os = "macos", target_os = "ios")))]
    let _ = armed;
}

fn read_config() -> Option<VetoConfig> {
    let enabled = crate::fork_window::var(EXEC_VETO_ENV)
        .map(|value| veto_enabled_by(&value))
        .unwrap_or(false);
    if !enabled {
        return None;
    }
    // The veto's own endpoint, never the trace socket: a caller may
    // point tracing elsewhere, never the veto.
    let socket_path = crate::fork_window::var(EXEC_VETO_SOCKET_ENV).filter(|p| !p.is_empty());
    let timeout = crate::fork_window::var(EXEC_VETO_TIMEOUT_ENV)
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|millis| *millis > 0)
        .map_or(DEFAULT_EXEC_VETO_TIMEOUT, Duration::from_millis);
    Some(VetoConfig {
        // An enabled veto with no socket configured is still a live
        // veto: it has nowhere to ask, so it refuses. Recording the
        // empty path keeps that path through the same code.
        socket_path: socket_path.unwrap_or_default(),
        timeout,
        session_id: crate::fork_window::var(EXEC_VETO_SESSION_ENV)
            .map(String::into_bytes)
            .unwrap_or_default(),
    })
}

/// How the exec call being judged finds its file.
#[cfg(target_os = "linux")]
pub use crate::image_judge::Lookup;

/// How the exec call being judged finds its file (images are judged on
/// Linux only; the macOS judgment is S5's).
#[cfg(not(target_os = "linux"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lookup {
    /// The path as given.
    AsGiven,
    /// A name without `/` is searched in `PATH`.
    Search {
        /// Whether the `exec*p` retry through `/bin/sh` applies.
        shell_fallback: bool,
    },
}

/// Must this exec be refused?
///
/// `program` is the executable the hook was given (`rm`, `/bin/rm`, `./rm`)
/// and `argv` the argument vector it was given; `lookup` says how the call
/// finds the file (`execve` takes the path as given, `execvp` searches
/// `PATH`, `execveat` resolves against a descriptor). `true` means the hook
/// must **not** call the real exec: the refusal line has already been written
/// to stderr, and the hook's remaining job is to report `EPERM` to its
/// caller.
///
/// # Safety
///
/// `program` and `argv` must satisfy the validity requirements of the
/// exec/spawn call they come from.
pub unsafe fn refuse_before_exec(
    program: *const c_char,
    argv: *const *mut c_char,
    environment: Environment,
    lookup: Lookup,
) -> bool {
    unsafe { refuse_in(program, argv, environment, None, lookup) }
}

/// The environment an exec or spawn gives the program it runs.
#[derive(Clone, Copy, Debug)]
pub enum Environment {
    /// The `envp` the call passes: a NULL-terminated array of `NAME=VALUE`
    /// strings, or NULL for an empty one.
    Given(*const *mut c_char),
    /// This process's own (`execv`, `execvp`).
    Inherited,
}

/// The `NAME=VALUE` entries of `environment` whose name is one of `names`
/// ([`select_environment`]). `Err`, with the refusal's reason, for one that
/// cannot be judged.
///
/// # Safety
///
/// A [`Environment::Given`] array must be NULL or NULL-terminated, of valid
/// C strings.
pub unsafe fn selected_environment(
    environment: Environment,
    names: &[&str],
) -> Result<Vec<Vec<u8>>, String> {
    let mut entries = unsafe {
        match environment {
            Environment::Given(envp) => envp as *const *const c_char,
            Environment::Inherited => crate::posix::environment_block(),
        }
    };
    let mut named = Vec::new();
    if !entries.is_null() {
        // SAFETY: a NULL-terminated array of C strings, per the contract.
        unsafe {
            while !(*entries).is_null() {
                named.push(CStr::from_ptr(*entries).to_bytes());
                entries = entries.add(1);
            }
        }
    }
    select_environment(named, names)
}

/// [`refuse_before_exec`] for a `posix_spawn`: when the spawn's file actions
/// change directory, the operands are judged against that directory, and a
/// destructive-class spawn into a directory that cannot be named is refused
/// (`specs/Command-Execution-Tracing.md` § 8).
///
/// # Safety
///
/// As [`refuse_before_exec`]; `file_actions` is the spawn's.
pub unsafe fn refuse_before_spawn(
    program: *const c_char,
    argv: *const *mut c_char,
    environment: Environment,
    file_actions: *const libc::posix_spawn_file_actions_t,
    lookup: Lookup,
) -> bool {
    #[cfg(target_os = "linux")]
    let directory = crate::spawn_chdir::directory_for(file_actions);
    #[cfg(not(target_os = "linux"))]
    let directory = {
        let _ = file_actions;
        None
    };
    unsafe { refuse_in(program, argv, environment, directory, lookup) }
}

#[cfg(not(target_os = "linux"))]
mod spawn_directory {
    /// Spawn directories are recorded on Linux only.
    #[derive(Clone, Debug)]
    pub enum SpawnDirectory {}
}
#[cfg(target_os = "linux")]
use crate::spawn_chdir::SpawnDirectory;
#[cfg(not(target_os = "linux"))]
use spawn_directory::SpawnDirectory;

unsafe fn refuse_in(
    program: *const c_char,
    argv: *const *mut c_char,
    environment: Environment,
    directory: Option<SpawnDirectory>,
    lookup: Lookup,
) -> bool {
    let Some(config) = config() else {
        return false;
    };
    if program.is_null() || argv.is_null() {
        return false;
    }
    let program_bytes = unsafe { CStr::from_ptr(program) }.to_bytes().to_vec();
    let args = unsafe { collect_args(argv) };

    // Everything below — reading the image, the round trip, the stderr write
    // — goes through hooked libc calls; the guard keeps them from re-entering
    // the trace path. Without the guard we could not ask at all — and "could
    // not ask" is a refusal, so losing it would turn every nested call into a
    // denial.
    let _guard = TraceGuard::try_enter();

    // The file the exec will really run: the target of a descriptor path
    // (`fexecve`), of `execveat`'s descriptor, or the `PATH` entry a bare
    // name finds — judged by what it is, not by the name the call used.
    #[cfg(target_os = "linux")]
    let image = {
        let from = match &directory {
            Some(SpawnDirectory::Known(dir)) => Some(dir.as_path()),
            _ => None,
        };
        crate::image_judge::resolve(&program_bytes, lookup, from)
    };
    #[cfg(not(target_os = "linux"))]
    let _ = lookup;

    // Two refusals that are not about the command but about whether its
    // children could still be checked at all (Command-Execution-Tracing.md
    // § 8): this library's own file replaced or removed since it loaded
    // (a child could not load it), or a shell — the image, a `#!`
    // interpreter, the `exec*p` fallback — it cannot load into.
    #[cfg(target_os = "linux")]
    {
        let unhookable = own_library::changed_since_load().or_else(|| {
            image.as_ref().and_then(|image| {
                crate::image_judge::unhookable(image, args.first().map(Vec::as_slice), lookup)
            })
        });
        if let Some(reason) = unhookable {
            write_refusal(&args, reason);
            return true;
        }
    }

    // The name the classifier knows the exec by. A file reached through a
    // descriptor or `execveat` is named by its own path (`/proc/self/fd/7`
    // says nothing); a dynamic linker under another name is classified as
    // the linker it is, and named so to the server, which classifies the
    // same request.
    #[cfg(target_os = "linux")]
    let program_bytes = {
        use std::os::unix::ffi::OsStrExt as _;
        let name = match &image {
            Some(image)
                if image.name != image.open.as_os_str().as_bytes()
                    || matches!(lookup, Lookup::At { .. }) =>
            {
                image.name.clone()
            }
            _ => program_bytes,
        };
        crate::image_judge::classification_name(&name, image.as_ref().map(|i| i.open.as_path()))
    };

    // The destructive-class test: basename comparisons — the image, then
    // `argv[0]`, then a wrapper chain — plus an argv scan for `find` and
    // `git`. Everything else returns here.
    let Some(classified) = classify(&program_bytes, &args) else {
        return false;
    };

    // The values of the exec's own environment the check needs
    // (`environment_names`: `HOME` for an rsync, git's location variables
    // for a git removal), read for that check alone; one that cannot be read
    // is a refusal. A git removal with none of them set is the plain exec
    // check, which an older server reads too.
    let names = environment_names(classified);
    let environment = if names.is_empty() {
        None
    } else {
        match unsafe { selected_environment(environment, names) } {
            Ok(entries) if entries.is_empty() && !environment_sent_when_unset(classified) => None,
            Ok(entries) => Some(entries),
            Err(reason) => {
                write_refusal(&args, &reason);
                return true;
            }
        }
    };

    // Where relative operands resolve: the spawn's directory when its file
    // actions change it, this process's otherwise.
    let cwd = match directory {
        None => get_current_dir(),
        #[cfg(target_os = "linux")]
        Some(SpawnDirectory::Known(dir)) => dir.as_os_str().as_encoded_bytes().to_vec(),
        #[cfg(target_os = "linux")]
        Some(SpawnDirectory::Unknown) => {
            write_refusal(
                &args,
                "the directory this spawn changes into cannot be named, so its operands cannot \
                 be judged",
            );
            return true;
        }
    };

    let reason = match verdict(config, &program_bytes, &args, &cwd, environment) {
        Ok(None) => return false,
        Ok(Some(reason)) => reason,
        Err(reason) => reason,
    };
    write_refusal(&args, &reason);
    true
}

/// Ask the server. `Ok(None)` = allowed. `Ok(Some(reason))` = the policy
/// refused it. `Err(reason)` = no verdict arrived, which is also a refusal —
/// the two are kept apart only so the line says which happened.
fn verdict(
    config: &VetoConfig,
    program: &[u8],
    args: &[Vec<u8>],
    cwd: &[u8],
    environment: Option<Vec<Vec<u8>>>,
) -> Result<Option<String>, String> {
    if config.socket_path.is_empty() {
        return Err(
            "the exec-time veto is enabled but no command-trace socket is configured, so this \
             command cannot be judged"
                .to_string(),
        );
    }
    // The handshake says this shim sends the environment its checks need, so
    // a server can tell an older shim's exec checks apart.
    let client_config = ClientConfig::builder("ah-command-trace-shim", env!("CARGO_PKG_VERSION"))
        .handshake_version(ENVIRONMENT_HANDSHAKE_VERSION)
        .read_timeout(config.timeout)
        .write_timeout(config.timeout)
        .build()
        .map_err(|e| format!("the exec check could not be prepared: {e}"))?;
    // A fresh connection per check, rather than the thread-local notification
    // client: this one needs its own read deadline, and a request/response
    // exchange must not interleave with the fire-and-forget traffic on that
    // socket.
    let mut client = CommandTraceClient::connect(
        Path::new(&config.socket_path),
        &client_config,
        make_shim_io(),
    )
    .map_err(|e| format!("the exec check could not reach the trace server: {e}"))?;
    // SAFETY: getpid/getppid have no preconditions.
    let (pid, ppid) = unsafe { (libc::getpid() as u32, libc::getppid() as u32) };
    let check = ExecCheckRequest {
        command_id: command_id_for_pid(pid),
        pid,
        ppid,
        cwd: cwd.to_vec(),
        executable: program.to_vec(),
        args: args.to_vec(),
        session_id: config.session_id.clone(),
    };
    let response = match environment {
        None => client
            .exec_check(check)
            .map_err(|e| format!("the exec check got no verdict: {e}"))?,
        Some(environment) => client
            .exec_check_with_environment(ExecCheckEnvironmentRequest { check, environment })
            .map_err(|e| {
                format!(
                    "the exec check, which carries values from this command's environment, got \
                     no verdict (a trace server older than this shim cannot read it): {e}"
                )
            })?,
    };
    if response.allow {
        Ok(None)
    } else {
        let reason = String::from_utf8_lossy(&response.reason).into_owned();
        Ok(Some(if reason.is_empty() {
            "refused by the session's removal policy".to_string()
        } else {
            reason
        }))
    }
}

/// Write the one `[AH-SAFETY] refused:` line to standard error.
///
/// Direct `libc::write`, once per process: the agent reads this in its tool
/// result, and a second copy would look like a second refusal.
fn write_refusal(args: &[Vec<u8>], reason: &str) {
    if REFUSAL_WRITTEN.swap(true, Ordering::SeqCst) {
        return;
    }
    let line = render_refusal_line(args, reason);
    let bytes = line.as_bytes();
    let mut written = 0usize;
    while written < bytes.len() {
        // SAFETY: a write of an owned buffer to the standard error descriptor.
        let result = unsafe {
            libc::write(
                2,
                bytes[written..].as_ptr() as *const libc::c_void,
                bytes.len() - written,
            )
        };
        if result <= 0 {
            break;
        }
        written += result as usize;
    }
}

/// Report `EPERM` to the caller of an `exec*` hook: set `errno` and return
/// `-1`, exactly as a kernel refusal would.
pub fn eperm() -> libc::c_int {
    fail_with(libc::EPERM)
}

/// Fail an `exec*` hook's call with `code`: set `errno` and return `-1`.
pub fn fail_with(code: libc::c_int) -> libc::c_int {
    // SAFETY: both accessors return a valid pointer to this thread's errno.
    unsafe {
        #[cfg(target_os = "linux")]
        {
            *libc::__errno_location() = code;
        }
        #[cfg(target_os = "macos")]
        {
            *libc::__error() = code;
        }
    }
    -1
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The refusal line is written once per process however many times a
    /// refusal is reported, so "stderr receives exactly one line" cannot be
    /// broken by a libc wrapper that routes one exec through two hooks.
    #[test]
    fn a_process_writes_at_most_one_refusal_line() {
        REFUSAL_WRITTEN.store(false, Ordering::SeqCst);
        assert!(!REFUSAL_WRITTEN.load(Ordering::SeqCst));
        write_refusal(&[b"rm".to_vec()], "first");
        assert!(REFUSAL_WRITTEN.load(Ordering::SeqCst));
        // The second call returns without writing; the flag is already set.
        write_refusal(&[b"rm".to_vec()], "second");
        assert!(REFUSAL_WRITTEN.load(Ordering::SeqCst));
    }

    /// The entries a check needs are read from the `envp` an exec passes:
    /// only the names asked for, a NULL `envp` as an empty environment, and
    /// a name given twice refused.
    #[test]
    fn the_environment_a_check_needs_is_read_from_the_exec() {
        let entries = [c"PATH=/bin", c"HOME=/h", c"HOMEX=/x", c"XHOME=/y"];
        let mut envp: Vec<*mut c_char> = entries.iter().map(|e| e.as_ptr().cast_mut()).collect();
        envp.push(std::ptr::null_mut());
        // SAFETY: a NULL-terminated array of C strings that outlives the call.
        let selected =
            unsafe { selected_environment(Environment::Given(envp.as_ptr()), &["HOME"]) };
        assert_eq!(selected, Ok(vec![b"HOME=/h".to_vec()]));
        // SAFETY: NULL is an empty environment.
        let empty =
            unsafe { selected_environment(Environment::Given(std::ptr::null()), &["HOME"]) };
        assert_eq!(empty, Ok(Vec::new()));
        let twice = [c"HOME=/a", c"HOME=/b"];
        let mut envp: Vec<*mut c_char> = twice.iter().map(|e| e.as_ptr().cast_mut()).collect();
        envp.push(std::ptr::null_mut());
        // SAFETY: as above.
        let refused = unsafe { selected_environment(Environment::Given(envp.as_ptr()), &["HOME"]) };
        assert!(
            refused.as_ref().is_err_and(|reason| reason.contains("appears more than once")),
            "{refused:?}"
        );
    }

    /// `eperm` reports what a kernel refusal reports.
    #[test]
    fn eperm_sets_errno_and_returns_minus_one() {
        assert_eq!(eperm(), -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::EPERM)
        );
    }
}

/// This library's own file, as it was when the process loaded it.
///
/// A child loads the library from the path in its `LD_PRELOAD`, and the
/// dynamic linker skips an entry it cannot open with only a warning — the
/// child then runs unhooked. So before every veto-armed exec the hook checks
/// that the file is still the one this process loaded, and refuses the exec
/// when it is not: a session that can no longer hook its children stops
/// loudly (`specs/Command-Execution-Tracing.md` § 8, "The library a child
/// loads is the session's own copy").
///
/// The stamp is device, inode, size, modification time **and status-change
/// time**. The session's copy belongs to the agent's own user, who can make
/// it writable, rewrite it in place to the same size and put the old
/// modification time back (`touch -r`); every one of those steps sets
/// `st_ctime` to now, and nothing lets an unprivileged user set it back
/// (inode(7), <https://man7.org/linux/man-pages/man7/inode.7.html>). A library
/// whose file cannot be named at all — `dladdr` fails, or names it by a
/// relative path a child in another directory would not find — fails closed.
#[cfg(target_os = "linux")]
mod own_library {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::MetadataExt as _;
    use std::path::PathBuf;

    use once_cell::sync::OnceCell;

    #[derive(Debug, PartialEq, Eq)]
    struct Stamp {
        dev: u64,
        ino: u64,
        size: u64,
        mtime: (i64, i64),
        ctime: (i64, i64),
    }

    struct Loaded {
        path: PathBuf,
        stamp: Stamp,
    }

    static LOADED: OnceCell<Option<Loaded>> = OnceCell::new();

    fn stamp(path: &std::path::Path) -> Option<Stamp> {
        let metadata = std::fs::metadata(path).ok()?;
        Some(Stamp {
            dev: metadata.dev(),
            ino: metadata.ino(),
            size: metadata.size(),
            mtime: (metadata.mtime(), metadata.mtime_nsec()),
            ctime: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }

    /// Record this library's path and file, from the shim's constructor.
    pub fn latch() {
        LOADED.get_or_init(|| {
            let mut info = std::mem::MaybeUninit::<libc::Dl_info>::uninit();
            // SAFETY: dladdr on an address inside this library.
            let found = unsafe { libc::dladdr(latch as *const libc::c_void, info.as_mut_ptr()) };
            if found == 0 {
                return None;
            }
            // SAFETY: dladdr filled `info`; dli_fname is a C string or NULL.
            let name = unsafe { info.assume_init() }.dli_fname;
            if name.is_null() {
                return None;
            }
            let path = PathBuf::from(std::ffi::OsStr::from_bytes(
                unsafe { CStr::from_ptr(name) }.to_bytes(),
            ));
            if !path.is_absolute() {
                return None;
            }
            let stamp = stamp(&path)?;
            Some(Loaded { path, stamp })
        });
    }

    /// Why the exec must be refused, when this library's file is no longer
    /// the one this process loaded, or could never be named. Called only in
    /// a veto-armed process, which latched it at load.
    pub fn changed_since_load() -> Option<&'static str> {
        let Some(Some(loaded)) = LOADED.get() else {
            return Some(
                "the exec-time veto's library file could not be named when it loaded, so a child \
                 might not load it and would meet no veto",
            );
        };
        match stamp(&loaded.path) {
            Some(now) if now == loaded.stamp => None,
            Some(_) => Some(
                "the exec-time veto's library was replaced since this session loaded it, so a \
                 child could not be checked",
            ),
            None => Some(
                "the exec-time veto's library is gone, so a child could not load it and would \
                 meet no veto",
            ),
        }
    }
}

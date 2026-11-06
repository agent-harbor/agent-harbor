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
    DEFAULT_EXEC_VETO_TIMEOUT, EXEC_VETO_ENV, EXEC_VETO_TIMEOUT_ENV, classify, render_refusal_line,
    veto_enabled_by,
};
use ah_command_trace_proto::{ExecCheckRequest, command_id_for_pid};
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
/// it. Read from the environment on first use and latched for the lifetime of
/// the process. The shim's constructor makes that first use, so an exec hook
/// in a forked child finds it latched instead of initialising it there.
pub fn config() -> Option<&'static VetoConfig> {
    CONFIG
        .get_or_init(|| {
            let enabled = crate::fork_window::var(EXEC_VETO_ENV)
                .map(|value| veto_enabled_by(&value))
                .unwrap_or(false);
            if !enabled {
                return None;
            }
            let socket_path =
                crate::fork_window::var(crate::core::ENV_SOCKET).filter(|p| !p.is_empty());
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
                session_id: crate::fork_window::var("AH_SESSION_ID")
                    .map(String::into_bytes)
                    .unwrap_or_default(),
            })
        })
        .as_ref()
}

/// Must this exec be refused?
///
/// `program` is the executable the hook was given (`rm`, `/bin/rm`, `./rm`)
/// and `argv` the argument vector it was given. `true` means the hook must
/// **not** call the real exec: the refusal line has already been written to
/// stderr, and the hook's remaining job is to report `EPERM` to its caller.
///
/// # Safety
///
/// `program` and `argv` must satisfy the validity requirements of the
/// exec/spawn call they come from.
pub unsafe fn refuse_before_exec(program: *const c_char, argv: *const *mut c_char) -> bool {
    let Some(config) = config() else {
        return false;
    };
    if program.is_null() || argv.is_null() {
        return false;
    }
    let program_bytes = unsafe { CStr::from_ptr(program) }.to_bytes().to_vec();
    let args = unsafe { collect_args(argv) };
    // The destructive-class test: basename comparisons — the image, then
    // `argv[0]`, then a wrapper chain — plus an argv scan for `find` and
    // `git`. Everything else returns here.
    if classify(&program_bytes, &args).is_none() {
        return false;
    }

    // The round trip and the stderr write both go through hooked libc calls;
    // the guard keeps them from re-entering the trace path. Without the guard
    // we could not ask at all — and "could not ask" is a refusal, so losing
    // it would turn every nested call into a denial.
    let _guard = TraceGuard::try_enter();

    let reason = match verdict(config, &program_bytes, &args) {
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
) -> Result<Option<String>, String> {
    if config.socket_path.is_empty() {
        return Err(
            "the exec-time veto is enabled but no command-trace socket is configured, so this \
             command cannot be judged"
                .to_string(),
        );
    }
    let client_config = ClientConfig::builder("ah-command-trace-shim", env!("CARGO_PKG_VERSION"))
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
    let response = client
        .exec_check(ExecCheckRequest {
            command_id: command_id_for_pid(pid),
            pid,
            ppid,
            cwd: get_current_dir(),
            executable: program.to_vec(),
            args: args.to_vec(),
            session_id: config.session_id.clone(),
        })
        .map_err(|e| format!("the exec check got no verdict: {e}"))?;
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
    // SAFETY: both accessors return a valid pointer to this thread's errno.
    unsafe {
        #[cfg(target_os = "linux")]
        {
            *libc::__errno_location() = libc::EPERM;
        }
        #[cfg(target_os = "macos")]
        {
            *libc::__error() = libc::EPERM;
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

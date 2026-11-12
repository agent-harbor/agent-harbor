// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Arming: validate the session credential (`sudo -v`), keep it warm
//! (`sudo -n -v` every `keepalive_secs`), and drop it on disarm (`sudo -k`).
//!
//! The approved command runs via `sudo -n <argv>`, reusing the session
//! timestamp so no password prompt is shown per command. The "real sudo"
//! program is injectable via `AH_SUDO_REAL_SUDO` (see [`real_sudo`]) so the
//! whole round-trip can be exercised in CI without privileges by pointing it at
//! a fake `sudo` script.

use ah_process_output::ReliableOutput;
use std::io::Write;
use std::os::unix::io::RawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use crate::RunAsIdentity;
use crate::shim::REAL_SUDO_ENV;

/// Default keepalive interval, matching the spec's `keepalive-secs = 60`.
pub const DEFAULT_KEEPALIVE_SECS: u64 = 60;

/// Resolve the real `sudo` binary. Honors `AH_SUDO_REAL_SUDO` first (test seam
/// + nonstandard installs), then the usual NixOS/FHS locations, then `$PATH`.
pub fn real_sudo() -> std::io::Result<PathBuf> {
    if let Some(p) = std::env::var_os(REAL_SUDO_ENV) {
        if !p.is_empty() {
            return Ok(PathBuf::from(p));
        }
    }
    for cand in ["/run/wrappers/bin/sudo", "/usr/bin/sudo"] {
        let p = PathBuf::from(cand);
        if p.exists() {
            return Ok(p);
        }
    }
    which::which("sudo").map_err(|_| std::io::Error::other("real sudo not found"))
}

/// Validate (and cache) the session sudo timestamp via `sudo -v`. With a fake
/// sudo (tests) this is a no-op exec that succeeds.
pub fn validate_sudo() -> std::io::Result<()> {
    let sudo = real_sudo()?;
    let status = Command::new(&sudo).arg("-v").status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "`sudo -v` failed with status {status}"
        )))
    }
}

/// Refresh the timestamp non-interactively (`sudo -n -v`). Returns Ok(()) on
/// success, Err with stderr text on failure (expired credential).
pub fn refresh_sudo() -> std::io::Result<()> {
    let sudo = real_sudo()?;
    let out = Command::new(&sudo)
        .args(["-n", "-v"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .reliable_output()?;
    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(std::io::Error::other(if stderr.is_empty() {
            "sudo credential refresh failed".to_string()
        } else {
            stderr
        }))
    }
}

/// Drop the cached timestamp (`sudo -k`). Best-effort; errors are ignored.
pub fn invalidate_sudo() {
    if let Ok(sudo) = real_sudo() {
        let _ = Command::new(&sudo)
            .arg("-k")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Build the `sudo -n -u <user> -- <program> <args...>` command line for an
/// approved, policy-validated invocation. `program` is the canonicalized target
/// program; `target_argv` is the target argv (argv[0] is the program name as
/// invoked). The `--` guards against a target argv[0] that begins with `-`.
///
/// We exec the program under the name the requester actually invoked
/// (`target_argv[0]`), not the symlink-resolved canonical path, and let `sudo`
/// perform its own `PATH` resolution — the same behavior as a native
/// `sudo echo hello`. This is required for multi-call binaries: on systems
/// where `echo` is a symlink to a busybox/coreutils multiplexer, exec'ing the
/// fully-resolved `.../bin/coreutils` would lose the `echo` argv[0] the
/// multiplexer dispatches on and run the wrong (or no) applet. The canonical
/// path is still what the policy engine matched against; it is only the run
/// identity that must keep the invoked name. Falls back to the canonical
/// program when the argv is somehow empty.
fn sudo_command_args(
    program: &Path,
    target_argv: &[String],
    run_as: &RunAsIdentity,
) -> Vec<String> {
    let mut out: Vec<String> = vec!["-n".to_string()];
    if let RunAsIdentity::User(u) = run_as {
        out.push("-u".to_string());
        out.push(u.clone());
    }
    out.push("--".to_string());
    if target_argv.is_empty() {
        out.push(program.to_string_lossy().into_owned());
    } else {
        out.extend(target_argv.iter().cloned());
    }
    out
}

/// Run an approved invocation under `sudo -n`, wiring the child's stdio to the
/// passed FDs and its cwd to `cwd`. Returns the child's exit status code
/// (128 + signal when killed by a signal).
pub fn run_approved(
    program: &Path,
    target_argv: &[String],
    run_as: &RunAsIdentity,
    cwd: Option<&str>,
    stdio_fds: &[RawFd],
) -> std::io::Result<i32> {
    use std::os::unix::io::FromRawFd;
    use std::os::unix::process::ExitStatusExt;

    let sudo = real_sudo()?;
    let args = sudo_command_args(program, target_argv, run_as);

    let mut cmd = Command::new(&sudo);
    cmd.args(&args);
    if let Some(dir) = cwd {
        if !dir.is_empty() {
            cmd.current_dir(dir);
        }
    }

    // Wire stdin/stdout/stderr to the FDs the shim passed. We dup each FD so the
    // Stdio owns an independent descriptor and the caller still owns the
    // originals (which it closes after the run).
    if stdio_fds.len() >= 3 {
        let dup = |fd: RawFd| -> std::io::Result<Stdio> {
            // SAFETY: `fd` is a valid open descriptor received via SCM_RIGHTS.
            // `dup` returns a fresh owned descriptor; `Stdio::from_raw_fd` takes
            // ownership of that dup. The original `fd` is untouched.
            #[allow(unsafe_code)]
            let newfd = unsafe { libc::dup(fd) };
            if newfd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            #[allow(unsafe_code)]
            let stdio = unsafe { Stdio::from_raw_fd(newfd) };
            Ok(stdio)
        };
        cmd.stdin(dup(stdio_fds[0])?);
        cmd.stdout(dup(stdio_fds[1])?);
        cmd.stderr(dup(stdio_fds[2])?);
    }

    let status = cmd.status()?;
    if let Some(code) = status.code() {
        Ok(code)
    } else if let Some(sig) = status.signal() {
        Ok(128 + sig)
    } else {
        Ok(1)
    }
}

/// A handle to the running keepalive task. Dropping it (or calling
/// [`Keepalive::stop`]) signals the task to exit; [`Keepalive::refreshes`]
/// reports how many successful refreshes have occurred (used by tests).
pub struct Keepalive {
    stop: Arc<AtomicBool>,
    refreshes: Arc<AtomicU64>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Keepalive {
    /// Spawn a keepalive thread that calls `refresh` every `interval`. On a
    /// failed refresh it sets `expired` so the broker can shut down. The thread
    /// wakes frequently to observe the stop flag promptly (so tests using a
    /// short interval don't block on a long sleep).
    pub fn spawn<F>(interval: Duration, expired: Arc<AtomicBool>, mut refresh: F) -> Self
    where
        F: FnMut() -> std::io::Result<()> + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let refreshes = Arc::new(AtomicU64::new(0));
        let stop_t = Arc::clone(&stop);
        let refreshes_t = Arc::clone(&refreshes);

        let handle = std::thread::spawn(move || {
            // Poll granularity: small enough to stop promptly, but bounded by
            // the requested interval.
            let tick = interval.min(Duration::from_millis(20)).max(Duration::from_millis(1));
            let mut elapsed = Duration::ZERO;
            while !stop_t.load(Ordering::Relaxed) {
                std::thread::sleep(tick);
                elapsed += tick;
                if elapsed < interval {
                    continue;
                }
                elapsed = Duration::ZERO;
                if stop_t.load(Ordering::Relaxed) {
                    break;
                }
                match refresh() {
                    Ok(()) => {
                        refreshes_t.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(e) => {
                        let _ =
                            writeln!(std::io::stderr(), "ah: sudo broker credential expired: {e}");
                        expired.store(true, Ordering::Relaxed);
                        break;
                    }
                }
            }
        });

        Self {
            stop,
            refreshes,
            handle: Some(handle),
        }
    }

    /// Number of successful refreshes so far.
    pub fn refresh_count(&self) -> u64 {
        self.refreshes.load(Ordering::Relaxed)
    }

    /// Signal the keepalive thread to stop and join it.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for Keepalive {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sudo_command_strips_frontend_and_forces_noninteractive() {
        let argv = vec!["apt-get".to_string(), "update".to_string()];
        let args = sudo_command_args(Path::new("/usr/bin/apt-get"), &argv, &RunAsIdentity::Root);
        // The command is exec'd under the invoked name (`apt-get`), letting
        // `sudo` resolve it — not the symlink-resolved canonical path. This
        // keeps argv[0] intact for multi-call binaries (busybox/coreutils).
        assert_eq!(args, vec!["-n", "--", "apt-get", "update"]);
    }

    #[test]
    fn sudo_command_preserves_invoked_name_for_multicall_binary() {
        // Simulate a NixOS-style symlink: `echo` canonicalizes to a coreutils
        // multiplexer, but we must still exec it as `echo` so the multiplexer
        // dispatches to the echo applet.
        let argv = vec!["echo".to_string(), "hello".to_string()];
        let args = sudo_command_args(
            Path::new("/nix/store/abc/bin/coreutils"),
            &argv,
            &RunAsIdentity::Root,
        );
        assert_eq!(args, vec!["-n", "--", "echo", "hello"]);
    }

    #[test]
    fn sudo_command_includes_run_as_user() {
        let argv = vec!["psql".to_string()];
        let args = sudo_command_args(
            Path::new("/usr/bin/psql"),
            &argv,
            &RunAsIdentity::User("pg".into()),
        );
        assert_eq!(args, vec!["-n", "-u", "pg", "--", "psql"]);
    }

    #[test]
    fn keepalive_invokes_refresh_on_schedule() {
        // Short interval; assert the refresh closure actually runs repeatedly.
        let counter = Arc::new(AtomicU64::new(0));
        let counter_c = Arc::clone(&counter);
        let expired = Arc::new(AtomicBool::new(false));
        let ka = Keepalive::spawn(Duration::from_millis(5), Arc::clone(&expired), move || {
            counter_c.fetch_add(1, Ordering::Relaxed);
            Ok(())
        });
        // Wait until at least 3 refreshes occurred or a generous deadline.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while ka.refresh_count() < 3 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let count = ka.refresh_count();
        ka.stop();
        assert!(
            count >= 3,
            "keepalive should have refreshed >=3 times, got {count}"
        );
        assert!(!expired.load(Ordering::Relaxed));
    }
}

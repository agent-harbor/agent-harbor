// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A test harness that spawns a fixture in a controlled environment and
//! hands it back only once it has reached its stuck state.
//!
//! [`spawn_fixture`](crate::spawn_fixture) gives every fixture piped stdio,
//! which is enough to prove a fixture runs but not to reproduce the state it
//! is named after: `hang_stdin_block` is an *interactive* hang only when its
//! stdin is a terminal. [`FixtureCommand`] chooses the stdin
//! ([`FixtureStdin::Pty`] gives the fixture a pseudo-terminal as its
//! controlling terminal, in a session of its own, the way a shell in an
//! agent's terminal runs a command), adds arguments and environment (to seed
//! secret-shaped strings a redaction test must not find again), and waits for
//! the `READY_FILE` signal rather than reading stdout, so stdout can be
//! `/dev/null` and nothing has to drain it.
//!
//! The returned [`FixtureProcess`] kills and reaps the fixture when dropped,
//! so a failing assertion cannot leak a spinning `hang_busyloop_cpu`.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::fd::{FromRawFd, OwnedFd};

use crate::error::FixtureError;
use crate::ready::READY_FILE_ENV;

/// What the fixture's stdin is connected to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixtureStdin {
    /// `/dev/null`: a read returns end-of-file at once.
    Null,
    /// A pipe whose write end the harness holds open and never writes.
    Pipe,
    /// The slave side of a fresh pseudo-terminal, made the fixture's
    /// controlling terminal in a new session; the harness holds the master
    /// open and never writes.
    Pty,
}

/// A fixture to spawn. See the module documentation.
#[derive(Debug, Clone)]
pub struct FixtureCommand {
    name: String,
    args: Vec<String>,
    envs: Vec<(String, String)>,
    stdin: FixtureStdin,
}

impl FixtureCommand {
    /// The fixture binary `name` (one of [`crate::FIXTURE_NAMES`]), with
    /// `/dev/null` as stdin.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            args: Vec::new(),
            envs: Vec::new(),
            stdin: FixtureStdin::Null,
        }
    }

    /// Append an argument (fixtures ignore their arguments, so this only
    /// shapes what a process listing shows).
    #[must_use]
    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Set an environment variable.
    #[must_use]
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.envs.push((key.into(), value.into()));
        self
    }

    /// Choose the stdin.
    #[must_use]
    pub fn stdin(mut self, stdin: FixtureStdin) -> Self {
        self.stdin = stdin;
        self
    }

    /// Spawn the fixture and wait (at most `timeout`) until it signals that
    /// it reached its stuck state.
    ///
    /// # Errors
    ///
    /// [`FixtureError::BinaryNotFound`] when the fixture is not built —
    /// callers must treat that as a failure, not a skip;
    /// [`FixtureError::ReadyTimeout`] / [`FixtureError::UnexpectedExit`]
    /// when it never becomes ready.
    pub fn spawn_ready(self, timeout: Duration) -> Result<FixtureProcess, FixtureError> {
        let path =
            crate::fixture_binary_path(&self.name).ok_or_else(|| FixtureError::BinaryNotFound {
                name: self.name.clone(),
                path: format!(
                    "$CARGO_TARGET_DIR/debug/{0} or target/debug/{0} (run `just \
                     build-rust-test-binaries`)",
                    self.name
                ),
            })?;
        let ready_file = unique_ready_file(&self.name);
        let _ = std::fs::remove_file(&ready_file);

        let mut command = Command::new(&path);
        command
            .args(&self.args)
            .envs(self.envs.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .env(READY_FILE_ENV, &ready_file)
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        // Keep whatever holds the other end of stdin alive for the fixture's
        // lifetime: closing it would turn the blocking read into EOF.
        let mut keep_alive: Vec<StdinKeepAlive> = Vec::new();
        match self.stdin {
            FixtureStdin::Null => {
                command.stdin(Stdio::null());
            }
            FixtureStdin::Pipe => {
                command.stdin(Stdio::piped());
            }
            FixtureStdin::Pty => {
                #[cfg(unix)]
                {
                    let (master, slave) = open_pty()?;
                    command.stdin(Stdio::from(slave));
                    // SAFETY: only async-signal-safe calls (`setsid`,
                    // `ioctl`) run between fork and exec.
                    unsafe {
                        use std::os::unix::process::CommandExt;
                        command.pre_exec(|| {
                            if libc::setsid() < 0 {
                                return Err(std::io::Error::last_os_error());
                            }
                            // fd 0 is the pty slave: make it the controlling
                            // terminal of the new session.
                            #[allow(clippy::useless_conversion)]
                            if libc::ioctl(0, libc::TIOCSCTTY.into(), 0) < 0 {
                                return Err(std::io::Error::last_os_error());
                            }
                            Ok(())
                        });
                    }
                    keep_alive.push(StdinKeepAlive::PtyMaster(master));
                }
                #[cfg(not(unix))]
                {
                    return Err(FixtureError::Io(std::io::Error::new(
                        std::io::ErrorKind::Unsupported,
                        "pseudo-terminals are only available on Unix",
                    )));
                }
            }
        }

        let mut child = command.spawn()?;
        if let Some(stdin) = child.stdin.take() {
            keep_alive.push(StdinKeepAlive::PipeWriter(stdin));
        }
        let mut process = FixtureProcess {
            name: self.name,
            child,
            ready_file,
            _keep_alive: keep_alive,
        };
        process.wait_ready(timeout)?;
        Ok(process)
    }
}

/// The other end of a fixture's stdin, held open by the harness. Never read:
/// owning it is the point — dropping it would close the fixture's stdin.
#[derive(Debug)]
#[allow(dead_code)]
enum StdinKeepAlive {
    PipeWriter(std::process::ChildStdin),
    #[cfg(unix)]
    PtyMaster(OwnedFd),
}

/// A spawned fixture in its stuck state. Killed and reaped on drop.
#[derive(Debug)]
pub struct FixtureProcess {
    name: String,
    child: Child,
    ready_file: PathBuf,
    _keep_alive: Vec<StdinKeepAlive>,
}

impl FixtureProcess {
    /// The fixture's pid.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// The fixture's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether the fixture is still running.
    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Wait until the fixture exits (at most `timeout`), returning whether it
    /// did.
    pub fn wait_exit(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) | Err(_) => return true,
                Ok(None) if Instant::now() >= deadline => return false,
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    }

    fn wait_ready(&mut self, timeout: Duration) -> Result<(), FixtureError> {
        let deadline = Instant::now() + timeout;
        loop {
            if std::fs::read_to_string(&self.ready_file)
                .map(|contents| contents.trim() == "READY")
                .unwrap_or(false)
            {
                return Ok(());
            }
            if let Some(status) = self.child.try_wait()? {
                let stderr = self.child.stderr.take().and_then(|mut pipe| {
                    let mut text = String::new();
                    std::io::Read::read_to_string(&mut pipe, &mut text).ok()?;
                    (!text.is_empty()).then_some(text)
                });
                return Err(FixtureError::UnexpectedExit {
                    name: self.name.clone(),
                    exit_code: status.code(),
                    stderr,
                });
            }
            if Instant::now() >= deadline {
                return Err(FixtureError::ReadyTimeout {
                    name: self.name.clone(),
                    timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                });
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for FixtureProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.ready_file);
    }
}

fn unique_ready_file(name: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "ah-hang-diag-fixture-{name}-{}-{}-{nanos}.ready",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Open a pseudo-terminal pair: `(master, slave)`.
#[cfg(unix)]
fn open_pty() -> Result<(OwnedFd, OwnedFd), FixtureError> {
    let mut master: libc::c_int = -1;
    let mut slave: libc::c_int = -1;
    // SAFETY: valid out-pointers; NULL name, termios and winsize are allowed.
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if rc != 0 {
        return Err(FixtureError::Io(std::io::Error::last_os_error()));
    }
    // SAFETY: `openpty` returned two fresh descriptors this function owns.
    let pair = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    // Neither descriptor may leak into a child as itself: without
    // close-on-exec every process spawned meanwhile would inherit the master,
    // and the fixture would hold a second copy of the slave next to its
    // stdin (`Command` dups the slave onto fd 0, which clears the flag there).
    for fd in [master, slave] {
        // SAFETY: `fd` is a valid descriptor owned by `pair`.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(FixtureError::Io(std::io::Error::last_os_error()));
        }
    }
    Ok(pair)
}

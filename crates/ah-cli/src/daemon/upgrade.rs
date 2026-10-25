// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hot-upgrade rendezvous helpers shared by `daemon::activate` (which
//! spawns the successor as part of `activate-installed-version`) and
//! `daemon::serve` (which handles the predecessor-drain side when
//! invoked with `--upgrade-from`).
//!
//! The protocol is documented in `Auto-Daemonization.md`; in short, the
//! successor inherits the advertised socket paths from the predecessor
//! PID file, waits for the predecessor to drain via SIGTERM, then
//! rebinds the sockets and republishes the PID file with its own pid.

use std::path::Path;
use std::process::{Command as StdCommand, Stdio};
use std::time::{Duration, Instant};

use ah_ipc::{ReadinessChannel, ReadinessWaiter, ReadyProbe};
use anyhow::{Context, Result, bail};
use tracing::{info, warn};

use super::{DaemonPidFile, is_pid_alive, read_pid_file_opt};

/// Budget for the hot-upgrade successor daemon to become ready. This is a full
/// daemon cold start (migrations + socket bind), which under heavy load takes
/// tens of seconds while still making progress, so it must be generous — a
/// tight budget aborts an upgrade that would otherwise succeed. Same class as
/// the client discovery budget.
pub(crate) const ACTIVATION_SUCCESSOR_READY_TIMEOUT: Duration =
    ah_server::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT;

pub(crate) struct ActivationSuccessor<'a> {
    pub runtime_root: &'a Path,
    pub daemon_bin: &'a Path,
    pub activation_store: &'a Path,
    pub runtime_channel: &'a str,
    pub runtime_gc_root: Option<&'a Path>,
    pub pid_file_path: &'a Path,
    pub existing: &'a DaemonPidFile,
    pub control_sock_override: Option<&'a Path>,
}

pub(crate) fn spawn_activation_successor(
    successor: ActivationSuccessor<'_>,
) -> Result<DaemonPidFile> {
    let control_sock = successor
        .control_sock_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| successor.existing.control_sock.clone());
    let mut cmd = StdCommand::new(successor.daemon_bin);
    cmd.arg("server")
        .arg("start")
        .arg("--no-access-point-loop")
        .arg("--daemon-child")
        .arg("--upgrade-from")
        .arg(successor.pid_file_path)
        .arg("--pid-file")
        .arg(successor.pid_file_path)
        .arg("--control-sock")
        .arg(control_sock)
        .env("AH_ACTIVATION_STORE", successor.activation_store)
        .env("AH_RUNTIME_ROOT", successor.runtime_root)
        .env("AH_RUNTIME_ROOT_CHANNEL", successor.runtime_channel)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(runtime_gc_root) = successor.runtime_gc_root {
        cmd.env("AH_RUNTIME_GC_ROOT", runtime_gc_root);
    }
    if let Some(store_name) = successor.runtime_root.file_name().and_then(|name| name.to_str()) {
        cmd.env("AH_RUNTIME_VERSION", store_name)
            .env("AH_DAEMON_PAYLOAD_VERSION", store_name)
            .env("AH_RUNNER_VERSION", store_name);
    }

    if let Some(task_manager_sock) = successor.existing.task_manager_sock.as_ref() {
        cmd.arg("--task-manager-sock").arg(task_manager_sock);
    } else {
        cmd.arg("--no-recording");
    }
    if let Some(acp_sock) = successor.existing.acp_sock.as_ref() {
        cmd.arg("--acp-uds").arg(acp_sock);
    } else {
        cmd.arg("--no-acp");
    }
    if let Some(rest) = successor.existing.rest.as_ref() {
        cmd.arg("--rest-port").arg(rest.port.to_string());
    } else {
        cmd.arg("--no-rest");
    }

    // Establish an event-driven readiness channel so we wake the instant the
    // successor has drained the predecessor, rebound the sockets, and written its
    // PID file — rather than only discovering takeover on the next poll tick.
    // Best-effort: if the channel can't be created (or the successor is an older
    // build that predates readiness signalling), we fall back to PID-file
    // takeover polling, so a downgrade/rollback successor is never penalised.
    let readiness = match ReadinessChannel::new() {
        Ok(ch) => {
            cmd.env(ah_server::client::READY_TOKEN_ENV, ch.token());
            Some(ch)
        }
        Err(err) => {
            warn!(
                ?err,
                "could not create successor readiness channel; using PID-file polling"
            );
            None
        }
    };

    let mut child = cmd.spawn().with_context(|| {
        format!(
            "spawning successor daemon from {} for old pid {}",
            successor.daemon_bin.display(),
            successor.existing.pid
        )
    })?;
    let new_pid = child.id();
    info!(
        old_pid = successor.existing.pid,
        new_pid,
        runtime_root = %successor.runtime_root.display(),
        "spawned successor daemon"
    );
    // The child inherited the (Unix) write FD at fork; drop our writer copy so the
    // read end can observe EOF if the successor dies without signalling.
    let waiter = readiness.map(|ch| ch.into_waiter());
    wait_for_activation_successor_ready(
        &mut child,
        waiter,
        successor.pid_file_path,
        successor.existing.pid,
        ACTIVATION_SUCCESSOR_READY_TIMEOUT,
    )
}

pub(crate) fn wait_for_activation_successor_ready(
    child: &mut std::process::Child,
    mut readiness: Option<ReadinessWaiter>,
    pid_file_path: &Path,
    old_pid: u32,
    timeout: Duration,
) -> Result<DaemonPidFile> {
    const POLL_INTERVAL: Duration = Duration::from_millis(50);
    let successor_pid = child.id();
    let deadline = Instant::now() + timeout;
    loop {
        // (1) Crash detection. Authoritative for every successor on every OS,
        //     including a successor too old to signal readiness and the Windows
        //     case where the Event cannot observe death. This is also why a
        //     readiness `Died` probe below is treated as advisory: the daemon
        //     closes the channel right after signalling, so post-ready EOF is
        //     normal — only `try_wait` decides that the process actually exited.
        if let Some(status) = child.try_wait().with_context(|| {
            format!("waiting for successor daemon pid {successor_pid} to take over")
        })? {
            bail!(
                "successor daemon pid {successor_pid} exited with status {status} before taking over {}",
                pid_file_path.display()
            );
        }

        // (2) Takeover detection via the PID file. Covers an older successor that
        //     predates readiness signalling (it never sends the byte, but it does
        //     write the PID file), so a downgrade/rollback hand-off still works.
        if let Some(current) = read_pid_file_opt(pid_file_path)
            .with_context(|| format!("reading daemon PID file {}", pid_file_path.display()))?
        {
            if current.pid == successor_pid {
                if is_pid_alive(current.pid) {
                    return Ok(current);
                }
                bail!(
                    "successor daemon pid {successor_pid} wrote {} but is no longer alive",
                    pid_file_path.display()
                );
            }
            if current.pid != old_pid && is_pid_alive(current.pid) {
                bail!(
                    "daemon PID file {} was taken over by unexpected pid {}; expected successor pid {successor_pid}",
                    pid_file_path.display(),
                    current.pid
                );
            }
        }

        if Instant::now() >= deadline {
            let _ = child.kill();
            bail!(
                "successor daemon pid {successor_pid} did not take over {} within {:?}",
                pid_file_path.display(),
                timeout
            );
        }

        // (3) Pace the loop on the readiness channel when we have one, so a new
        //     successor wakes us the instant it signals instead of sleeping the
        //     whole interval. All probe outcomes just loop back to the
        //     authoritative checks above; only a channel I/O fault disables the
        //     channel and reverts to a plain sleep.
        match readiness.as_ref() {
            Some(w) => match w.probe(POLL_INTERVAL) {
                ReadyProbe::Ready | ReadyProbe::Died | ReadyProbe::Pending => {}
                ReadyProbe::Io(err) => {
                    warn!(%err, "successor readiness probe failed; reverting to PID-file polling");
                    readiness = None;
                    std::thread::sleep(POLL_INTERVAL);
                }
            },
            None => std::thread::sleep(POLL_INTERVAL),
        }
    }
}

/// Signal event-driven readiness to whoever spawned us, if they asked for it by
/// setting [`ah_server::client::READY_TOKEN_ENV`]. This is the daemon-side half
/// of the [`ah_ipc::readiness`] handshake and is used identically by a cold-start
/// launcher and by the upgrade hand-off coordinator: the successor daemon signals
/// the moment it has drained the predecessor, rebound the sockets, and written
/// its PID file, so the coordinator can proceed to publish without polling.
///
/// Best-effort by design: any failure is logged and swallowed. A daemon that
/// cannot signal readiness must still serve, and an older launcher that never set
/// the token must still be able to discover us via the PID file.
pub(crate) fn signal_readiness_if_requested() {
    let Some(token) = std::env::var_os(ah_server::client::READY_TOKEN_ENV) else {
        return;
    };
    let token = token.to_string_lossy();
    match ah_ipc::ReadinessNotifier::from_token(&token).and_then(|n| n.notify_ready()) {
        Ok(()) => info!("signalled readiness to launcher/upgrade coordinator"),
        Err(err) => {
            warn!(%err, "failed to signal readiness; launcher will fall back to PID-file polling")
        }
    }
}

pub(crate) async fn request_upgrade_drain(
    pid: u32,
    pid_file: &Path,
    timeout: Duration,
) -> Result<()> {
    info!(
        old_pid = pid,
        pid_file = %pid_file.display(),
        "requesting daemon hot-upgrade drain"
    );

    #[cfg(unix)]
    {
        let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if is_pid_alive(pid) {
                return Err(err).with_context(|| format!("signalling old daemon pid {pid}"));
            }
        }
    }

    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};
        let success = unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid) };
        if success == 0 {
            let err = std::io::Error::last_os_error();
            if is_pid_alive(pid) {
                warn!(
                    old_pid = pid,
                    %err,
                    "GenerateConsoleCtrlEvent failed; waiting for old process to drain or exit"
                );
            }
        }
    }

    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let live = is_pid_alive(pid);
        let pid_file_still_refs_old = read_pid_file_opt(pid_file)
            .ok()
            .flatten()
            .is_some_and(|current| current.pid == pid);
        if !live || !pid_file_still_refs_old {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "old daemon pid {} did not drain within {:?} for hot upgrade",
                pid,
                timeout
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

pub(crate) fn should_fail_upgrade_before_drain() -> bool {
    matches!(
        std::env::var("AH_DAEMON_UPGRADE_FAULT").ok().as_deref(),
        Some("before-drain")
    )
}

pub(crate) fn validate_upgrade_before_drain() -> Result<()> {
    let store_path = std::env::var_os("AH_ACTIVATION_STORE").map(std::path::PathBuf::from);
    let Some(store_path) = store_path else {
        if matches!(
            std::env::var("AH_DAEMON_UPGRADE_FAULT").ok().as_deref(),
            Some("before-adoption") | Some("before-commit")
        ) {
            bail!(
                "daemon hot-upgrade adoption validation fault requested without AH_ACTIVATION_STORE"
            );
        }
        return Ok(());
    };

    let store = ah_activation_store::ActivationStore::open(&store_path)
        .with_context(|| format!("opening activation store {}", store_path.display()))?;
    let mut live_runner_count = 0usize;

    for reference in store
        .live_references()
        .with_context(|| format!("reading live references from {}", store_path.display()))?
    {
        if !matches!(
            &reference.kind,
            ah_activation_store::LiveReferenceKind::Runner
        ) {
            continue;
        }
        live_runner_count += 1;

        if let Some(pid) = reference.pid {
            if !is_pid_alive(pid) {
                bail!(
                    "live runner reference {} points at dead pid {}",
                    reference.reference_id,
                    pid
                );
            }
        }

        let runner_protocol_version = reference
            .metadata
            .get("runner_protocol_version")
            .map(|raw| {
                raw.parse::<u16>().with_context(|| {
                    format!(
                        "parsing runner_protocol_version for live reference {}",
                        reference.reference_id
                    )
                })
            })
            .transpose()?
            .unwrap_or(ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_MIN_SUPPORTED);
        if !ah_core::task_manager_wire::runner_protocol_version_supported(runner_protocol_version) {
            bail!(
                "live runner reference {} declares unsupported protocol version {}; supported range is {}..={}",
                reference.reference_id,
                runner_protocol_version,
                ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_MIN_SUPPORTED,
                ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT
            );
        }
    }

    if matches!(
        std::env::var("AH_DAEMON_UPGRADE_FAULT").ok().as_deref(),
        Some("before-adoption") | Some("before-commit")
    ) {
        if live_runner_count == 0 {
            bail!(
                "daemon hot-upgrade adoption validation fault requested but no live runner references were present in {}",
                store_path.display()
            );
        }
        bail!(
            "daemon hot-upgrade fault injection: failing during pre-drain runner adoption validation after validating {live_runner_count} live runner(s)"
        );
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::ffi::OsString;
    use std::fs;
    use std::io::{self, Write};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::{SystemTime, UNIX_EPOCH};
    use tracing_subscriber::fmt::MakeWriter;

    #[derive(Clone)]
    struct SharedTraceBuffer(Arc<Mutex<Vec<u8>>>);

    struct SharedTraceWriter(Arc<Mutex<Vec<u8>>>);

    impl SharedTraceBuffer {
        fn new() -> Self {
            Self(Arc::new(Mutex::new(Vec::new())))
        }

        fn contents(&self) -> String {
            let bytes = self.0.lock().expect("trace buffer lock").clone();
            String::from_utf8(bytes).expect("trace output must be utf-8")
        }
    }

    impl<'a> MakeWriter<'a> for SharedTraceBuffer {
        type Writer = SharedTraceWriter;

        fn make_writer(&'a self) -> Self::Writer {
            SharedTraceWriter(self.0.clone())
        }
    }

    impl Write for SharedTraceWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().expect("trace buffer lock").extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct EnvGuard {
        key: &'static str,
        old: Option<OsString>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &str) -> Self {
            let old = env::var_os(key);
            env::set_var(key, value);
            Self { key, old }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            if let Some(old) = self.old.as_ref() {
                env::set_var(self.key, old);
            } else {
                env::remove_var(self.key);
            }
        }
    }

    fn write_test_log(test_name: &str, contents: &str) -> PathBuf {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/daemon-upgrade-readiness");
        fs::create_dir_all(&dir).expect("create test log dir");
        let path = dir.join(format!("{test_name}-{now}.log"));
        fs::write(&path, contents).expect("write test log");
        path
    }

    #[test]
    #[serial_test::serial(env)]
    fn readiness_signal_failure_log_does_not_expose_ready_token() {
        let _env = crate::test_env::EnvSnapshot::take();
        let sentinel = "AH_READY_SENTINEL_TOKEN_NEVER_LOGGED_8e7e9efb";
        let _env = EnvGuard::set(ah_server::client::READY_TOKEN_ENV, sentinel);
        let traces = SharedTraceBuffer::new();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_max_level(tracing::Level::WARN)
            .with_writer(traces.clone())
            .finish();

        tracing::subscriber::with_default(subscriber, signal_readiness_if_requested);

        let output = traces.contents();
        let log_path = write_test_log(
            "readiness_signal_failure_log_does_not_expose_ready_token",
            &output,
        );
        let log_size = fs::metadata(&log_path).expect("test log metadata").len();

        assert!(
            output.contains("failed to signal readiness"),
            "expected readiness warning to be logged; log={} size={}",
            log_path.display(),
            log_size
        );
        assert!(
            !output.contains(sentinel),
            "readiness warning leaked the raw token; log={} size={}",
            log_path.display(),
            log_size
        );
        assert!(
            !output.contains("token="),
            "readiness warning should not include a token field; log={} size={}",
            log_path.display(),
            log_size
        );
    }
}

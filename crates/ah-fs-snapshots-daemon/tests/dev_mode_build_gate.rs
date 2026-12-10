// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's build gate on its default-open switches, at the process
//! level. Only a build with the `dev-test-daemon` cargo feature (the
//! checkout's test daemon, `scripts/start-ah-fs-snapshots-daemon.sh`) has
//! `--unrestricted` and the `AH_DEV_MODE` default-open
//! (`server::DaemonBuild`). A production build, the default one every package
//! ships, refuses to start with `--unrestricted` and reads `AH_DEV_MODE` as
//! unset.
//!
//! Each case runs this build's real daemon binary as the test's own user
//! (root in a container, the developer elsewhere: the decision does not read
//! the euid), on a socket in a temporary directory, which the dev-mode rule
//! treats as a per-user socket, with no allowlist. The validators are probed
//! with `ValidateZfsDataset`, which applies the daemon's dataset policy and
//! never runs `zfs`, so no dataset is touched in either build. Built with
//! `--features dev-test-daemon`, the same cases are the control: the dev
//! behaviour is unchanged. A third case checks that the daemon says once, at
//! startup, which build it is, and a fourth builds the daemon's state through
//! the public library API, as an embedder would, with the same result as the
//! binary.
//!
//! The file uses only what the daemon offered before the gate, so it also
//! compiles against the ungated daemon (the regression run on unfixed code),
//! where both cases fail.

#![cfg(unix)]

use ah_fs_snapshots_daemon::client::DaemonClient;
use ah_fs_snapshots_daemon::server::{ActiveSessions, DaemonState};
use ah_fs_snapshots_daemon::types::{Request, Response};
use std::fs::File;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

type TestResult<T = ()> = Result<T, String>;

/// Whether this test binary, and the daemon binary beside it, were built
/// with the `dev-test-daemon` feature.
const DEV_TEST_BUILD: bool = cfg!(feature = "dev-test-daemon");

/// The build the daemon names in its startup line (`server::DaemonBuild::as_str`,
/// spelled out here so this file compiles against the ungated daemon too).
const EXPECTED_BUILD: &str = if DEV_TEST_BUILD {
    "dev-test"
} else {
    "production"
};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(25);
/// A dataset of the ZFS test pool, so even a client under the test harness
/// may name it; `ValidateZfsDataset` only checks it against the policy.
const PROBE_DATASET: &str = "AH_test_zfs/dev-mode-build-gate-probe";

/// A daemon this test started in a process group of its own, killed with
/// that group when the case ends.
struct Daemon {
    _temp: tempfile::TempDir,
    socket: PathBuf,
    /// The daemon's stdout and stderr: the case's unique test log.
    output: PathBuf,
    /// The daemon's own (JSON) log, beside the test log.
    daemon_log: PathBuf,
    child: Option<Child>,
}

impl Daemon {
    /// Start the daemon with `extra` arguments, in dev mode or not.
    fn start(test: &str, extra: &[&str], dev_mode: bool) -> TestResult<Self> {
        let temp = tempfile::Builder::new()
            .prefix("ah-fsd-build-gate-")
            .tempdir()
            .map_err(|e| format!("tempdir: {e}"))?;
        let socket = temp.path().join("ah-fs-snapshots-daemon.sock");
        let (output, daemon_log) = test_log_paths(test)?;
        let out = File::create(&output).map_err(|e| format!("create {}: {e}", output.display()))?;
        let err = out.try_clone().map_err(|e| format!("dup test log: {e}"))?;

        let mut command = Command::new(env!("CARGO_BIN_EXE_ah-fs-snapshots-daemon"));
        command
            .arg("--socket-path")
            .arg(&socket)
            .arg("--log-level")
            .arg("info")
            .arg("--log-file")
            .arg(&daemon_log)
            .args(extra)
            // The dev shell exports RUST_LOG=error, which would hide the
            // startup lines a failure report wants.
            .env("RUST_LOG", "info")
            .env(
                "AGENTHARBORFS_FUSE_RUNTIME_DIR",
                temp.path().join("fuse-runtime"),
            )
            .env_remove("AH_FS_SNAPSHOTS_DAEMON_SOCKET")
            .env_remove("LISTEN_FDS")
            .env_remove("LISTEN_PID")
            .env_remove("LISTEN_FDNAMES")
            .stdin(Stdio::null())
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(err))
            .process_group(0);
        if dev_mode {
            command.env("AH_DEV_MODE", "1");
        } else {
            command.env_remove("AH_DEV_MODE");
        }
        let child = command.spawn().map_err(|e| format!("spawn daemon: {e}"))?;
        Ok(Self {
            _temp: temp,
            socket,
            output,
            daemon_log,
            child: Some(child),
        })
    }

    fn client(&self) -> DaemonClient {
        DaemonClient::with_socket_path(&self.socket).with_io_timeout(Duration::from_secs(5))
    }

    /// Wait until the daemon exits or answers ping, whichever comes first.
    fn exit_or_serve(&mut self) -> TestResult<Outcome> {
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        loop {
            let child = self.child.as_mut().ok_or("daemon already reaped")?;
            if let Some(status) = child.try_wait().map_err(|e| format!("wait daemon: {e}"))? {
                self.child = None;
                return Ok(Outcome::Exited(status));
            }
            if self.client().ping().is_ok() {
                return Ok(Outcome::Serving);
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "the daemon neither exited nor answered ping within {STARTUP_TIMEOUT:?}{}",
                    self.logs()
                ));
            }
            thread::sleep(POLL);
        }
    }

    /// Where to read what the daemon said, and which build it said it is,
    /// for a failure message. Cargo shares the daemon binary between builds,
    /// so one rebuilt with other features after this test was built shows up
    /// here as a build other than the expected one.
    fn logs(&self) -> String {
        format!(
            "; expected build {EXPECTED_BUILD:?}, the daemon logged {:?}; test log: {} ({} \
             bytes); daemon log: {} ({} bytes)",
            self.logged_builds(),
            self.output.display(),
            file_size(&self.output),
            self.daemon_log.display(),
            file_size(&self.daemon_log)
        )
    }

    /// The builds the daemon named in its startup line (operation
    /// `daemon_build` in its JSON log), in order. Empty when it logged none:
    /// the ungated daemon has no such line.
    fn logged_builds(&self) -> Vec<String> {
        std::fs::read_to_string(&self.daemon_log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|entry| entry["fields"]["operation"] == "daemon_build")
            .filter_map(|entry| entry["fields"]["build"].as_str().map(str::to_owned))
            .collect()
    }

    fn output_text(&self) -> String {
        std::fs::read_to_string(&self.output).unwrap_or_default()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // SAFETY: the daemon leads a process group this case created; the
            // negative PID targets only that group.
            unsafe {
                libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
            }
            let _ = child.wait();
        }
    }
}

enum Outcome {
    Exited(ExitStatus),
    Serving,
}

/// A unique test log for the daemon's output, and its own log beside it.
fn test_log_paths(test: &str) -> TestResult<(PathBuf, PathBuf)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/ah-fs-snapshots-daemon");
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| format!("system time: {e}"))?
        .as_nanos();
    let stem = format!("{test}-{}-{nanos}", std::process::id());
    Ok((
        dir.join(format!("{stem}.log")),
        dir.join(format!("{stem}.daemon.log")),
    ))
}

fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

fn run(case: impl FnOnce() -> TestResult) {
    if let Err(error) = case() {
        panic!("{error}");
    }
}

/// `--unrestricted` starts only a dev-test build. A production build exits
/// non-zero before it serves anything, saying why; the control (a dev-test
/// build) starts and its validators are default-open.
#[test]
fn dev_mode_unrestricted_starts_only_a_dev_test_build() {
    run(|| {
        let mut daemon = Daemon::start(
            "dev_mode_unrestricted_starts_only_a_dev_test_build",
            &["--unrestricted"],
            false,
        )?;
        match (DEV_TEST_BUILD, daemon.exit_or_serve()?) {
            (false, Outcome::Exited(status)) => {
                if status.success() {
                    return Err(format!(
                        "a production build given --unrestricted exited successfully ({status}); \
                         it must refuse with a non-zero status{}",
                        daemon.logs()
                    ));
                }
                let output = daemon.output_text();
                if !output.contains("--unrestricted is refused") {
                    return Err(format!(
                        "a production build exited ({status}) without saying that \
                         --unrestricted is refused{}",
                        daemon.logs()
                    ));
                }
                if daemon.socket.exists() {
                    return Err(format!(
                        "a production build refused --unrestricted after it created its socket \
                         {}{}",
                        daemon.socket.display(),
                        daemon.logs()
                    ));
                }
                Ok(())
            }
            (false, Outcome::Serving) => Err(format!(
                "a production build started and served with --unrestricted{}",
                daemon.logs()
            )),
            (true, Outcome::Serving) => {
                daemon.client().validate_zfs_dataset(PROBE_DATASET).map_err(|error| {
                    format!(
                        "a dev-test build with --unrestricted did not open its validators: \
                         {error}{}",
                        daemon.logs()
                    )
                })
            }
            (true, Outcome::Exited(status)) => Err(format!(
                "a dev-test build exited ({status}) with --unrestricted{}",
                daemon.logs()
            )),
        }
    });
}

/// `AH_DEV_MODE=1` on a per-user socket opens the validators only of a
/// dev-test build. A production build serves, and its validators fail closed
/// with no allowlist; the control (a dev-test build) is default-open.
#[test]
fn dev_mode_opens_the_validators_only_of_a_dev_test_build() {
    run(|| {
        let mut daemon = Daemon::start(
            "dev_mode_opens_the_validators_only_of_a_dev_test_build",
            &[],
            true,
        )?;
        if let Outcome::Exited(status) = daemon.exit_or_serve()? {
            return Err(format!(
                "the daemon exited ({status}) in dev mode{}",
                daemon.logs()
            ));
        }
        match (
            DEV_TEST_BUILD,
            daemon.client().validate_zfs_dataset(PROBE_DATASET),
        ) {
            (false, Err(error)) if error.to_string().contains("no allowlist is configured") => {
                Ok(())
            }
            (false, Err(error)) => Err(format!(
                "a production build in dev mode refused {PROBE_DATASET} for another reason \
                 than its empty allowlist: {error}{}",
                daemon.logs()
            )),
            (false, Ok(())) => Err(format!(
                "AH_DEV_MODE=1 opened the validators of a production build: it allowed \
                 {PROBE_DATASET} with no allowlist{}",
                daemon.logs()
            )),
            (true, Ok(())) => Ok(()),
            (true, Err(error)) => Err(format!(
                "AH_DEV_MODE=1 did not open the validators of a dev-test build on a per-user \
                 socket: {error}{}",
                daemon.logs()
            )),
        }
    });
}

/// The daemon says once, at startup, which build it is: `production` for the
/// default build every package ships, `dev-test` for the control.
#[test]
fn dev_mode_startup_logs_its_build_once() {
    run(|| {
        let mut daemon = Daemon::start("dev_mode_startup_logs_its_build_once", &[], false)?;
        if let Outcome::Exited(status) = daemon.exit_or_serve()? {
            return Err(format!(
                "the daemon exited ({status}) with no switch{}",
                daemon.logs()
            ));
        }
        // A background thread writes the JSON log: wait for the line.
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        let mut builds = daemon.logged_builds();
        while builds.is_empty() && Instant::now() < deadline {
            thread::sleep(POLL);
            builds = daemon.logged_builds();
        }
        if builds != [EXPECTED_BUILD] {
            return Err(format!(
                "the daemon must log its build once at startup, as {EXPECTED_BUILD:?}; it logged \
                 {builds:?}{}",
                daemon.logs()
            ));
        }
        Ok(())
    });
}

/// A library embedder gets the gate too: `DaemonState::new_with_options` with
/// `unrestricted` builds a default-open state only in a dev-test build. In a
/// production build the state's validators fail closed, as the binary's do.
#[test]
fn dev_mode_library_state_is_default_open_only_in_a_dev_test_build() {
    run(|| {
        let (log, _) =
            test_log_paths("dev_mode_library_state_is_default_open_only_in_a_dev_test_build")?;
        let temp = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
        let state = DaemonState::new_with_options(
            "info".to_string(),
            false,
            temp.path().to_path_buf(),
            Vec::new(),
            Vec::new(),
            true,
        );
        let response = tokio_test::block_on(state.process_request(
            Request::validate_zfs_dataset(PROBE_DATASET.to_string()),
            "dev-mode-build-gate".to_string(),
            Vec::new(),
            ActiveSessions::new(),
            None,
        ));
        let outcome = match &response {
            Response::Error(message) => format!("refused: {}", String::from_utf8_lossy(message)),
            other => format!("{other:?}"),
        };
        std::fs::write(
            &log,
            format!("expected build {EXPECTED_BUILD:?}; {PROBE_DATASET}: {outcome}\n"),
        )
        .map_err(|e| format!("write {}: {e}", log.display()))?;
        let passed = match &response {
            Response::Error(message) => {
                !DEV_TEST_BUILD
                    && String::from_utf8_lossy(message).contains("no allowlist is configured")
            }
            Response::Success(_) => DEV_TEST_BUILD,
            _ => false,
        };
        if passed {
            return Ok(());
        }
        Err(format!(
            "new_with_options(unrestricted) in a {EXPECTED_BUILD} build answered {outcome} for \
             {PROBE_DATASET} with no allowlist; it must fail closed in a production build and \
             allow it in a dev-test build; test log: {} ({} bytes)",
            log.display(),
            file_size(&log)
        ))
    });
}

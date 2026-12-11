// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared fixtures for the SDS13 Linux tests: the probe at a pinned store
//! path and at a user-writable path, a broker on a temporary socket, an
//! isolated Secret Service, and a per-test log file.
//!
//! Nothing here is a mock. The broker is the production [`Broker`], the
//! clients are real processes, the store path is a real `/nix/store` path
//! added with `nix-store --add`, and the Secret Service is a real
//! `gnome-keyring-daemon` on a private `dbus-daemon` with a fixture `HOME`.
//! That isolation is what keeps the tests away from the user's real keyring
//! and session bus.

#![allow(dead_code)]

use ah_process_output::{ReliableOutput, ReliableWaitWithOutput};
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ah_key_custody::linux::{Broker, Outcome, PeerPolicy, PinnedExecutables};
use ah_key_custody::{BudgetLimits, ContentStore, CustodyService, ReadBudget, ReadKey};

/// The probe as Cargo built it, at a user-writable path in the target dir.
pub fn built_probe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah-key-custody-probe"))
}

/// A log file for one test, in Cargo's per-crate temporary directory.
pub struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    pub fn new(test: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("ah-key-custody-logs");
        std::fs::create_dir_all(&dir).expect("create the log directory");
        let path = dir.join(format!("{test}.log"));
        let file = std::fs::File::create(&path).expect("create the log file");
        Self { path, file }
    }

    pub fn record(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", line.as_ref());
    }

    /// Where the log is, for assertion messages.
    pub fn context(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
        format!("(log: {}, {size} bytes)", self.path.display())
    }
}

/// The probe added to the Nix store, once per test process: the same bytes as
/// [`built_probe`], now a root-owned read-only store file.
pub fn pinned_probe() -> PathBuf {
    static PINNED: OnceLock<PathBuf> = OnceLock::new();
    PINNED
        .get_or_init(|| {
            let staging = tempfile::tempdir().expect("staging directory");
            // The directory name becomes the store path's name.
            let package = staging.path().join("ah-key-custody-probe");
            let bin = package.join("bin");
            std::fs::create_dir_all(&bin).expect("create bin/");
            let target = bin.join("ah-key-custody-probe");
            std::fs::copy(built_probe(), &target).expect("copy the probe");
            let output = Command::new(find_tool("nix-store", None))
                .arg("--add")
                .arg(&package)
                .reliable_output()
                .expect("run nix-store --add");
            assert!(
                output.status.success(),
                "nix-store --add failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let store_path = String::from_utf8(output.stdout).expect("UTF-8 store path");
            let pinned = PathBuf::from(store_path.trim()).join("bin/ah-key-custody-probe");
            assert!(
                pinned.starts_with("/nix/store/"),
                "nix-store --add returned {}",
                pinned.display()
            );
            pinned
        })
        .clone()
}

/// A copy of the probe at a user-writable path inside `dir`.
pub fn user_writable_copy(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let copy = dir.join("ah-key-custody-probe");
    std::fs::copy(built_probe(), &copy).expect("copy the probe");
    std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    copy
}

/// A directory under `/tmp`: Unix socket paths are limited to 108 bytes, and
/// Cargo's and the scratch directories are deeper than that.
pub fn short_tempdir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("ah-kc.")
        .tempdir_in("/tmp")
        .expect("tempdir under /tmp")
}

/// `name` from the environment variable `variable` (when given and set), else
/// from `PATH`. A missing tool fails the test: these tests have no skip path.
pub fn find_tool(name: &str, variable: Option<&str>) -> PathBuf {
    if let Some(path) = variable.and_then(std::env::var_os) {
        return PathBuf::from(path);
    }
    std::env::var_os("PATH")
        .and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join(name))
                .find(|candidate| candidate.is_file())
        })
        .unwrap_or_else(|| panic!("{name} is required on PATH (the Linux dev shell provides it)"))
}

/// A broker serving this test process's uid on a temporary socket, in a
/// background thread, for `connections` connections.
pub struct TestBroker {
    pub socket: PathBuf,
    /// A copy of the broker's key, so the test can compute the MAC a served
    /// request must return.
    pub expected_key: ReadKey,
    thread: Option<JoinHandle<Vec<Outcome>>>,
    _dir: tempfile::TempDir,
}

impl TestBroker {
    pub fn start(pinned: &[PathBuf], connections: usize) -> Self {
        let dir = short_tempdir();
        let socket = dir.path().join("custody.sock");
        let key = ReadKey::generate().expect("random key");
        let expected_key = ReadKey::from_bytes(*key.expose_for_storage());
        let policy = PeerPolicy {
            // SAFETY: geteuid cannot fail.
            served_uid: unsafe { libc::geteuid() },
            pinned: PinnedExecutables::new(pinned, 0).expect("pin the store probe"),
            trusted_owner_uid: 0,
            min_ptrace_scope: 1,
        };
        let broker = Broker::bind(&socket, 0o600, policy, key).expect("bind the broker");
        let thread = std::thread::spawn(move || broker.serve(Some(connections)).expect("serve"));
        Self {
            socket,
            expected_key,
            thread: Some(thread),
            _dir: dir,
        }
    }

    /// A broker serving the full SDS21 custody service: the same peer policy
    /// as [`TestBroker::start`], but behind a [`CustodyService`] holding
    /// `content` and a budget with `limits`, so verified peers can drive
    /// budgeted, masked `FETCH` queries as well as the `MAC` served-proof.
    pub fn start_service(
        pinned: &[PathBuf],
        connections: usize,
        content: ContentStore,
        limits: BudgetLimits,
    ) -> Self {
        let dir = short_tempdir();
        let socket = dir.path().join("custody.sock");
        let key = ReadKey::generate().expect("random key");
        let expected_key = ReadKey::from_bytes(*key.expose_for_storage());
        let policy = PeerPolicy {
            // SAFETY: geteuid cannot fail.
            served_uid: unsafe { libc::geteuid() },
            pinned: PinnedExecutables::new(pinned, 0).expect("pin the store probe"),
            trusted_owner_uid: 0,
            min_ptrace_scope: 1,
        };
        let service = CustodyService::new(key, content, ReadBudget::new(limits));
        let broker =
            Broker::bind_service(&socket, 0o600, policy, service).expect("bind the broker");
        let thread = std::thread::spawn(move || broker.serve(Some(connections)).expect("serve"));
        Self {
            socket,
            expected_key,
            thread: Some(thread),
            _dir: dir,
        }
    }

    /// A MAC-only broker that also holds decision keys in `decisions`
    /// (APR-AREQ14), with the same peer policy as [`TestBroker::start`].
    pub fn start_decisions(
        pinned: &[PathBuf],
        connections: usize,
        decisions: ah_key_custody::decision::DecisionService,
    ) -> Self {
        let dir = short_tempdir();
        let socket = dir.path().join("custody.sock");
        let key = ReadKey::generate().expect("random key");
        let expected_key = ReadKey::from_bytes(*key.expose_for_storage());
        let policy = PeerPolicy {
            // SAFETY: geteuid cannot fail.
            served_uid: unsafe { libc::geteuid() },
            pinned: PinnedExecutables::new(pinned, 0).expect("pin the store probe"),
            trusted_owner_uid: 0,
            min_ptrace_scope: 1,
        };
        let broker = Broker::bind(&socket, 0o600, policy, key)
            .expect("bind the broker")
            .with_decisions(decisions);
        let thread = std::thread::spawn(move || broker.serve(Some(connections)).expect("serve"));
        Self {
            socket,
            expected_key,
            thread: Some(thread),
            _dir: dir,
        }
    }

    /// Wait for the broker to finish its connections and return what it
    /// decided.
    pub fn finish(mut self) -> Vec<Outcome> {
        self.thread.take().expect("not finished yet").join().expect("broker thread")
    }
}

/// Run the probe at `exe` with `args` and a cleared environment plus `env`,
/// and return its single stdout line. Panics, with the log path, when it
/// fails.
pub fn run_probe(
    log: &mut TestLog,
    exe: &Path,
    args: &[&str],
    env: &[(&str, &Path)],
    stdin: &[u8],
) -> Result<String, String> {
    let mut command = Command::new(exe);
    command
        .args(args)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command.spawn().map_err(|error| format!("spawn {}: {error}", exe.display()))?;
    {
        let mut input = child.stdin.take().expect("stdin");
        input.write_all(stdin).map_err(|error| error.to_string())?;
    }
    let output = child.reliable_wait_with_output().map_err(|error| error.to_string())?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    log.record(format!(
        "{} {args:?} -> {} stdout={stdout:?} stderr={stderr:?}",
        exe.display(),
        output.status
    ));
    if output.status.success() {
        Ok(stdout)
    } else {
        Err(stderr)
    }
}

/// An isolated Secret Service: a private `dbus-daemon` that can activate
/// nothing, and a `gnome-keyring-daemon` on it whose `HOME`, data and runtime
/// directories are a fixture, unlocked with an invented password. Dropping it
/// stops both.
pub struct SecretServiceFixture {
    pub bus_address: PathBuf,
    pub home: PathBuf,
    pub runtime_dir: PathBuf,
    bus: Child,
    keyring: Child,
    dir: tempfile::TempDir,
}

impl SecretServiceFixture {
    pub fn start(log: &mut TestLog) -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = short_tempdir();
        let home = dir.path().join("home");
        let runtime_dir = dir.path().join("run");
        std::fs::create_dir_all(&home).expect("fixture HOME");
        std::fs::create_dir_all(&runtime_dir).expect("fixture XDG_RUNTIME_DIR");
        std::fs::set_permissions(&runtime_dir, std::fs::Permissions::from_mode(0o700))
            .expect("chmod XDG_RUNTIME_DIR");
        let socket = dir.path().join("bus");
        let config = dir.path().join("bus.conf");
        // No <servicedir>: nothing can be activated on this bus, so the host's
        // own keyring daemon or prompter never starts on it.
        std::fs::write(
            &config,
            format!(
                r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:path={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
                socket.display()
            ),
        )
        .expect("write the bus config");
        let mut bus = Command::new(find_tool("dbus-daemon", None))
            .arg(format!("--config-file={}", config.display()))
            .args(["--nofork", "--nopidfile", "--print-address=1"])
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn the private dbus-daemon");
        let mut address = String::new();
        BufReader::new(bus.stdout.take().expect("dbus-daemon stdout"))
            .read_line(&mut address)
            .expect("read the bus address");
        let address = address.trim().to_string();
        assert!(
            address.starts_with("unix:path=/tmp/"),
            "bus address {address:?}"
        );
        log.record(format!("private bus {address}"));

        let keyring_daemon =
            find_tool("gnome-keyring-daemon", Some("AH_TEST_GNOME_KEYRING_DAEMON"));
        log.record(format!("gnome-keyring-daemon {}", keyring_daemon.display()));
        let mut keyring = Command::new(keyring_daemon)
            .args(["--foreground", "--components=secrets", "--unlock"])
            .env_clear()
            .env("HOME", &home)
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_RUNTIME_DIR", &runtime_dir)
            .env("DBUS_SESSION_BUS_ADDRESS", &address)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn gnome-keyring-daemon");
        {
            // `--unlock` reads the login keyring's password from stdin until
            // EOF and creates the keyring with it when there is none.
            let mut input = keyring.stdin.take().expect("keyring stdin");
            input
                .write_all(b"invented-fixture-password")
                .expect("write the fixture password");
        }
        Self {
            bus_address: PathBuf::from(address),
            home,
            runtime_dir,
            bus,
            keyring,
            dir,
        }
    }

    /// The environment a probe needs to reach this Secret Service, and only
    /// it.
    pub fn env(&self) -> Vec<(&'static str, &Path)> {
        vec![
            ("DBUS_SESSION_BUS_ADDRESS", self.bus_address.as_path()),
            ("HOME", self.home.as_path()),
            ("XDG_RUNTIME_DIR", self.runtime_dir.as_path()),
        ]
    }

    /// Retry `attempt` until it succeeds or `deadline` passes: the keyring
    /// daemon claims its bus name a moment after it starts.
    pub fn retry<T>(
        &self,
        deadline: Duration,
        mut attempt: impl FnMut() -> Result<T, String>,
    ) -> Result<T, String> {
        let start = Instant::now();
        loop {
            match attempt() {
                Ok(value) => return Ok(value),
                Err(error) if start.elapsed() >= deadline => return Err(error),
                Err(_) => std::thread::sleep(Duration::from_millis(200)),
            }
        }
    }

    pub fn root(&self) -> &Path {
        self.dir.path()
    }
}

impl Drop for SecretServiceFixture {
    fn drop(&mut self) {
        for child in [&mut self.keyring, &mut self.bus] {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A real self-hosted OSS hub and real daemon-enrolled executors, for the
//! Self-Hosted-Fleet suites (`oss_hub_durable_identity_m3.rs`,
//! `single_user_executor_placement_m4.rs`, `workstation_daemon_fleet_m13.rs`,
//! `fleet_launch_m14.rs`).
//!
//! Nothing is faked. The hub is a real single-user `ah server start`
//! **process**: REST and fleet QUIC over one SVID CA, `AH_API_KEY`
//! authenticated, file-backed SQLite, BYO executors enabled. Each executor
//! is a real `ah server enrollment-agent` **process** enrolled through the
//! real `ah login --bootstrap-token-file` with a token minted by the
//! operator route (`POST /api/v1/executors/bootstrap-token`), exactly the
//! headless path of Self-Hosted-Fleet.md §3.2.
//!
//! "Connected" is read from the hub's own database: the `executor_gateways`
//! lease is written only after the access point verified the QUIC peer's SVID
//! and claimed ownership of the connection.
//!
//! Every suite writes one log per test under
//! `target/test-logs/ah-cli/<suite>/`, with one sibling log per process, and
//! failure messages name the log and its size instead of inlining it.

#![allow(dead_code)]

use ah_process_output::ReliableOutput;
use std::ffi::OsString;
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_cli::daemon::DaemonPidFile;
use anyhow::{Context, Result, bail, ensure};

/// First start opens SQLite and runs every migration; the host may be loaded.
pub const READY_TIMEOUT: Duration = Duration::from_secs(240);

/// Redemption + the QUIC handshake, including the daemon's reconnect backoff
/// after a hub restart.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(240);

pub fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

pub fn reserve_udp_port() -> Result<u16> {
    let socket = UdpSocket::bind("127.0.0.1:0").context("reserve a UDP port")?;
    Ok(socket.local_addr()?.port())
}

pub fn reserve_tcp_port() -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0").context("reserve a TCP port")?;
    Ok(listener.local_addr()?.port())
}

/// The per-test log every process of the test writes into (or beside).
pub struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    /// Create `target/test-logs/ah-cli/<suite>/<test_name>-<uuid>.log`.
    pub fn create(suite: &str, test_name: &str) -> Result<Self> {
        let dir = std::env::current_dir()
            .context("current dir")?
            .join("target")
            .join("test-logs")
            .join("ah-cli")
            .join(suite);
        std::fs::create_dir_all(&dir).context("create test log directory")?;
        let path = dir.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("create test log {}", path.display()))?;
        Ok(Self { path, file })
    }

    pub fn record(&mut self, line: impl AsRef<str>) {
        use std::io::Write as _;
        let _ = writeln!(self.file, "{}", line.as_ref());
    }

    /// The log's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The log's path and size, for a failure message.
    pub fn context(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", self.path.display())
    }

    /// A sibling log file for one process (`AH_LOG_FILE`), recorded in the
    /// test log so a failure points at it.
    pub fn process_log(&mut self, label: &str) -> PathBuf {
        let stem = self
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let path = self.path.with_file_name(format!("{stem}-{label}.log"));
        self.record(format!("process log {label}: {}", path.display()));
        path
    }

    pub fn stdio(&self) -> Result<Stdio> {
        Ok(Stdio::from(
            self.file.try_clone().context("clone test log")?,
        ))
    }
}

/// Kill-on-drop guard for the processes a test starts (and only those).
pub struct ChildGuard(pub Option<std::process::Child>);

impl ChildGuard {
    pub fn stop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Stop the process the way a service manager does: SIGTERM, then wait up
    /// to `grace` for it to exit on its own. Fails (after SIGKILLing it) if it
    /// does not, or if it exits unsuccessfully.
    pub fn terminate(&mut self, grace: Duration, log: &TestLog) -> Result<()> {
        let Some(child) = self.0.as_mut() else {
            return Ok(());
        };
        let pid = libc::pid_t::try_from(child.id()).context("pid fits pid_t")?;
        // SAFETY: `kill` takes no pointers; `pid` is our own live child.
        ensure!(
            unsafe { libc::kill(pid, libc::SIGTERM) } == 0,
            "SIGTERM failed: {}",
            std::io::Error::last_os_error()
        );
        let deadline = Instant::now() + grace;
        loop {
            if let Some(status) = child.try_wait().context("wait for child")? {
                self.0 = None;
                ensure!(
                    status.success(),
                    "process exited with {status} after SIGTERM; {}",
                    log.context()
                );
                return Ok(());
            }
            if Instant::now() >= deadline {
                self.stop();
                bail!("process ignored SIGTERM for {grace:?}; {}", log.context());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn is_running(&mut self) -> bool {
        self.0.as_mut().is_some_and(|child| child.try_wait().ok().flatten().is_none())
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Everything one hub start needs; identical across restarts except the
/// identity flags.
pub struct Hub {
    pub ah_home: PathBuf,
    pub db_path: PathBuf,
    pub rest_port: u16,
    pub fleet_port: u16,
    pub api_key: String,
    /// Whether the hub is started with `AH_API_KEY`. `false` after
    /// [`Self::without_api_key`]: a hub with no REST API-key authentication.
    pub api_key_auth: bool,
}

impl Hub {
    /// A hub rooted at `ah_home` on freshly reserved loopback ports, with a
    /// random API key (never printed).
    pub fn new(ah_home: PathBuf, key_label: &str) -> Result<Self> {
        std::fs::create_dir_all(ah_home.join("sockets"))?;
        Ok(Self {
            db_path: ah_home.join("daemon.sqlite"),
            ah_home,
            rest_port: reserve_tcp_port()?,
            fleet_port: reserve_udp_port()?,
            api_key: format!("sk-{key_label}-{}", uuid::Uuid::new_v4().simple()),
            api_key_auth: true,
        })
    }

    /// Start the hub without `AH_API_KEY`, so it has no API-key authentication.
    pub fn without_api_key(mut self) -> Self {
        self.api_key_auth = false;
        self
    }

    pub fn rest_base(&self) -> String {
        format!("http://127.0.0.1:{}", self.rest_port)
    }

    pub fn fleet_url(&self) -> String {
        format!("https://127.0.0.1:{}", self.fleet_port)
    }

    /// Start `ah server start` and wait until it publishes both listeners and
    /// answers its health check.
    pub async fn start(
        &self,
        identity_args: &[String],
        log: &mut TestLog,
        phase: &str,
    ) -> Result<ChildGuard> {
        self.start_with_global_args(&[], identity_args, log, phase).await
    }

    /// [`Self::start`] with `ah` global options (`--repo`, `--config`) before
    /// `server start`.
    pub async fn start_with_global_args(
        &self,
        global_args: &[String],
        identity_args: &[String],
        log: &mut TestLog,
        phase: &str,
    ) -> Result<ChildGuard> {
        self.start_with_env(global_args, identity_args, &[], log, phase).await
    }

    /// [`Self::start_with_global_args`] with `extra_env` applied last, so a
    /// test can steer what the hub's own sessions run (`PATH`) or where it
    /// keeps their scratch workspaces (`AH_SCRATCH_WORKSPACES_DIR`).
    pub async fn start_with_env(
        &self,
        global_args: &[String],
        identity_args: &[String],
        extra_env: &[(&str, OsString)],
        log: &mut TestLog,
        phase: &str,
    ) -> Result<ChildGuard> {
        let pid_file = self.ah_home.join("daemon.pid");
        let _ = std::fs::remove_file(&pid_file);
        log.record(format!(
            "=== {phase}: ah {global_args:?} server start {identity_args:?}"
        ));
        let mut command = Command::new(ah_bin());
        command
            .env(
                "AH_LOG_FILE",
                log.process_log(&format!(
                    "server-{}",
                    phase.split_whitespace().take(2).collect::<Vec<_>>().join("-")
                )),
            )
            .env("RUST_LOG", "info")
            // `AH_REST_PORT` outranks `--rest-port`, and the test runner
            // exports it as 0; the hub must listen on the port reserved here.
            .env_remove("AH_REST_PORT")
            .args(global_args)
            .args(["server", "start", "--rest-port"])
            .arg(self.rest_port.to_string())
            .arg("--fleet-listen")
            .arg(format!("127.0.0.1:{}", self.fleet_port))
            .arg("--db-path")
            .arg(&self.db_path)
            .args([
                "--acp-standard-agents=false",
                "--acp-agent-cmd",
                "/bin/echo",
                "--acp-uds",
            ])
            .arg(self.ah_home.join("acp.sock"))
            .args(identity_args)
            .env("AH_HOME", &self.ah_home)
            .env("HOME", &self.ah_home)
            .env("AH_DAEMON_PID_FILE", &pid_file)
            .env("AH_DAEMON_CONTROL_SOCK", self.ah_home.join("daemon.sock"))
            .env("AH_DAEMON_DB_PATH", &self.db_path)
            .env("AH_SOCKET_DIR", self.ah_home.join("sockets"))
            .env("AH_BYO_EXECUTOR_ENABLED", "1")
            .env("AH_EXECUTOR_GATEWAY_URL", self.fleet_url())
            .env("AH_PREWARM_ENABLED", "false")
            .env_remove("AH_JWT_SECRET")
            .env_remove("AH_API_KEY_FILE")
            .env_remove("AH_API_KEYS_DIR")
            .env_remove("AH_PLATFORM_BOT_TOKEN")
            .env_remove("AH_PLATFORM_BOT_TOKEN_FILE")
            // No managed layer from the host (`/etc/agent-harbor/users/…`),
            // whose servers this hub would otherwise enroll in: a file that
            // does not exist (`ah_test_private_daemon::no_managed_config`).
            .env(
                ah_test_private_daemon::MANAGED_CONFIG_ENV,
                ah_test_private_daemon::absent_managed_config(&self.ah_home),
            )
            .stdin(Stdio::null())
            .stdout(log.stdio()?)
            .stderr(log.stdio()?);
        if self.api_key_auth {
            command.env("AH_API_KEY", &self.api_key);
        } else {
            command.env_remove("AH_API_KEY");
        }
        for (key, value) in extra_env {
            command.env(key, value);
        }
        let mut guard =
            ChildGuard(Some(command.spawn().with_context(|| {
                format!("spawn ah server start; {}", log.context())
            })?));

        let deadline = Instant::now() + READY_TIMEOUT;
        loop {
            ensure!(
                guard.is_running(),
                "{phase}: ah server start exited early; {}",
                log.context()
            );
            let ready = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|raw| serde_json::from_str::<DaemonPidFile>(&raw).ok())
                .is_some_and(|pid| pid.rest.is_some() && pid.fleet.is_some());
            if ready
                && reqwest::get(format!("{}/api/v1/healthz", self.rest_base()))
                    .await
                    .is_ok_and(|r| r.status().is_success())
            {
                return Ok(guard);
            }
            ensure!(
                Instant::now() < deadline,
                "{phase}: hub never became ready; {}",
                log.context()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Mint an operator bootstrap token; returns `(token, executor_id)`.
    pub async fn mint_token(&self, executor_display_id: &str) -> Result<(String, String)> {
        let response = reqwest::Client::new()
            .post(format!("{}/api/v1/executors/bootstrap-token", self.rest_base()))
            .header(reqwest::header::AUTHORIZATION, format!("ApiKey {}", self.api_key))
            .json(&serde_json::json!({ "executor_id": executor_display_id, "expires_in_seconds": 900 }))
            .send()
            .await
            .context("POST bootstrap-token")?;
        ensure!(
            response.status().is_success(),
            "mint failed: {}",
            response.status()
        );
        let body: serde_json::Value = response.json().await.context("decode mint")?;
        let token = body["bootstrap_token"].as_str().context("bootstrap_token")?.to_string();
        let executor_id = body["executor_id"].as_str().context("executor_id")?.to_string();
        Ok((token, executor_id))
    }

    /// `GET` an authenticated REST path and decode its JSON body.
    pub async fn get_json(&self, path: &str) -> Result<serde_json::Value> {
        let response = reqwest::Client::new()
            .get(format!("{}{path}", self.rest_base()))
            .header(
                reqwest::header::AUTHORIZATION,
                format!("ApiKey {}", self.api_key),
            )
            .send()
            .await
            .with_context(|| format!("GET {path}"))?;
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        ensure!(status.is_success(), "GET {path} answered {status}: {body}");
        serde_json::from_str(&body).with_context(|| format!("decode GET {path}"))
    }
}

/// Write a self-signed operator fleet CA (certificate and key, both `0600`)
/// to `cert_path` and `key_path`, as an operator provisions one for the
/// `--server-identity files` setup (generated here, never printed). A hub
/// started with it keeps its executors' SVIDs valid across restarts.
pub fn provision_operator_ca(cert_path: &Path, key_path: &Path) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new())?;
    params.distinguished_name = rcgen::DistinguishedName::new();
    params.distinguished_name.push(rcgen::DnType::CommonName, "Operator Fleet CA");
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params.key_usages = vec![
        rcgen::KeyUsagePurpose::KeyCertSign,
        rcgen::KeyUsagePurpose::CrlSign,
        rcgen::KeyUsagePurpose::DigitalSignature,
    ];
    let key = rcgen::KeyPair::generate()?;
    let cert = params.self_signed(&key)?;
    for (path, contents) in [(key_path, key.serialize_pem()), (cert_path, cert.pem())] {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(contents.as_bytes())?;
    }
    Ok(())
}

/// A read-only view of the hub's SQLite database.
pub async fn server_db(db_path: &Path) -> Result<sqlx::AnyPool> {
    sqlx::any::install_default_drivers();
    sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect(&format!("sqlite:{}?mode=ro", db_path.display()))
        .await
        .with_context(|| format!("open server database {}", db_path.display()))
}

/// Wait until the executor holds a gateway lease with `epoch > after_epoch`
/// on the given SVID serial (any serial when `serial` is `None`); returns
/// `(serial, epoch)`.
pub async fn wait_for_connection(
    db_path: &Path,
    executor_id: &str,
    serial: Option<&str>,
    after_epoch: i64,
    log: &mut TestLog,
) -> Result<(String, i64)> {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let mut last = None;
    while Instant::now() < deadline {
        if let Ok(pool) = server_db(db_path).await {
            let row: Option<(Option<String>, Option<String>, i64)> = sqlx::query_as(
                "SELECT owner_node, svid_serial, epoch FROM executor_gateways WHERE executor_id = ?",
            )
            .bind(executor_id)
            .fetch_optional(&pool)
            .await
            .ok()
            .flatten();
            pool.close().await;
            if let Some((Some(_owner), Some(row_serial), epoch)) = &row {
                if *epoch > after_epoch && serial.is_none_or(|expected| expected == row_serial) {
                    log.record(format!(
                        "connected {executor_id}: serial={row_serial} epoch={epoch}"
                    ));
                    return Ok((row_serial.clone(), *epoch));
                }
            }
            last = row;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    bail!(
        "executor {executor_id} never (re)connected past epoch {after_epoch}; last row {last:?}; {}",
        log.context()
    )
}

/// One machine running the enrollment daemon: its `AH_HOME`, enrollment
/// state, control socket and PID file.
pub struct ExecutorHost {
    pub home: PathBuf,
    pub state_dir: PathBuf,
    pub control_sock: PathBuf,
    pub pid_file: PathBuf,
}

impl ExecutorHost {
    /// A host whose files all live under `root/<label>`.
    pub fn under(root: &Path, label: &str) -> Result<Self> {
        let base = root.join(label);
        let host = Self {
            home: base.join("home"),
            state_dir: base.join("enrollment-daemon"),
            control_sock: base.join("enroll.sock"),
            pid_file: base.join("enroll.pid"),
        };
        std::fs::create_dir_all(&host.home)?;
        std::fs::create_dir_all(&host.state_dir)?;
        Ok(host)
    }

    /// Run `ah login --bootstrap-token-file` against `hub` from a token file (the
    /// declarative, headless path; `--unless-enrolled` makes it idempotent).
    pub fn enroll_install(&self, hub: &Hub, token_file: &Path, log: &TestLog) -> Result<String> {
        let output = Command::new(ah_bin())
            .arg("login")
            .arg("--state-dir")
            .arg(&self.state_dir)
            .arg("--control-socket")
            .arg(&self.control_sock)
            .arg("--server")
            .arg(hub.rest_base())
            .arg("--fleet-url")
            .arg(hub.fleet_url())
            .args([
                "--enrollment",
                "hub",
                "--identity-provider",
                "spiffe",
                "--default",
                "--unless-enrolled",
            ])
            .arg("--bootstrap-token-file")
            .arg(token_file)
            .env("AH_HOME", &self.home)
            .env("HOME", &self.home)
            // The host's managed file could name a server to enroll in.
            .env(
                ah_test_private_daemon::MANAGED_CONFIG_ENV,
                ah_test_private_daemon::absent_managed_config(&self.home),
            )
            .env_remove("AH_EXECUTOR_BOOTSTRAP_TOKEN")
            .stdin(Stdio::null())
            .reliable_output()
            .context("run ah login --bootstrap-token-file")?;
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        ensure!(
            output.status.success(),
            "ah login --bootstrap-token-file failed: {}; {}",
            String::from_utf8_lossy(&output.stderr),
            log.context()
        );
        Ok(stdout)
    }

    /// Start `ah server enrollment-agent` for this host. `extra_env` is
    /// applied last, so a test can steer what the executor advertises
    /// (`AH_EXECUTOR_FEATURES_MANIFEST`) or which agent binary it finds
    /// (`PATH`).
    pub fn spawn_daemon(
        &self,
        log: &mut TestLog,
        label: &str,
        extra_env: &[(&str, OsString)],
    ) -> Result<ChildGuard> {
        let mut command = Command::new(ah_bin());
        command
            .args(["server", "enrollment-agent", "--state-dir"])
            .arg(&self.state_dir)
            .arg("--control-socket")
            .arg(&self.control_sock)
            .args([
                "--dev-mode-allow-missing-groups",
                "--idle-shutdown",
                "never",
                "--pid-file",
            ])
            .arg(&self.pid_file)
            .env("AH_HOME", &self.home)
            // Hermetic: an executor writes per-user agent state (prompt files,
            // agent configuration) under HOME, which must never be the real
            // home directory of whoever runs the tests.
            .env("HOME", &self.home)
            // Its enrollment is the one this host's `ah login` made, never a
            // server the host's managed file declares.
            .env(
                ah_test_private_daemon::MANAGED_CONFIG_ENV,
                ah_test_private_daemon::absent_managed_config(&self.home),
            )
            .env("AH_LOG_FILE", log.process_log(label))
            .env("RUST_LOG", "info")
            // Hermetic: an executor gets only the credentials its enrollment
            // gives it, never a REST token that happens to be in the test
            // runner's environment (the recording uploader reads these).
            .env_remove("AH_REST_TOKEN")
            .env_remove("AH_REST_BEARER")
            .stdin(Stdio::null())
            .stdout(log.stdio()?)
            .stderr(log.stdio()?);
        for (key, value) in extra_env {
            command.env(key, value);
        }
        Ok(ChildGuard(Some(command.spawn().with_context(|| {
            format!("spawn ah server enrollment-agent; {}", log.context())
        })?)))
    }
}

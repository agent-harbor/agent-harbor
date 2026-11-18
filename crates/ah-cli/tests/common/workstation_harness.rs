// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A workstation: a real `ah daemon serve` in this process, federated with a
//! hub through a `[servers.hub]` catalog entry whose API key is in an
//! `api_key_file` (Self-Hosted-Fleet M13, M14, M15). Used by
//! `workstation_daemon_fleet_m13.rs`, `fleet_launch_m14.rs` and
//! `fleet_webui_m15.rs`, which include
//! it by path beside `oss_hub_harness.rs` (whose [`TestLog`] it writes to).
//!
//! The daemon reads its locations from this process's environment, exactly
//! as `ah daemon serve` does, so the suites using it are serial.

#![allow(dead_code)]

use std::ffi::OsString;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use ah_cli::daemon::{DaemonPidFile, ServeArgs};
use ah_server::server_pool::ConnectionState;
use ah_server::session_index::RemoteSessionEntry;
use ah_server::upstream::RemoteSessionsSnapshot;
use anyhow::{Context, Result, ensure};

use crate::oss_hub_harness::{TestLog, ah_bin};

/// The catalog name the workstation knows the hub by.
pub const SERVER_NAME: &str = "hub";

/// Cold daemon start runs the database migrations; see `daemon_metrics.rs`.
pub const DAEMON_READY_TIMEOUT: Duration = Duration::from_secs(180);

/// Sets an environment variable of this process for the guard's lifetime.
///
/// The daemon runs in this process and reads its locations from the
/// environment, exactly as `ah daemon serve` does; the tests are serial.
pub struct EnvVarGuard {
    key: &'static str,
    previous: Option<OsString>,
}

impl EnvVarGuard {
    pub fn set(key: &'static str, value: &Path) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        match self.previous.as_ref() {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

/// A workstation prepared but not started: its environment, and its catalog
/// naming the hub (through `proxy_url`) with the key in an `api_key_file`.
pub struct PreparedWorkstation {
    pub root: PathBuf,
    /// The daemon's credentials directory (its `ah login` session store).
    pub credentials_dir: PathBuf,
    env: Vec<EnvVarGuard>,
}

impl PreparedWorkstation {
    pub fn new(root: &Path, proxy_url: &str, api_key: &str, log: &mut TestLog) -> Result<Self> {
        let root = root.join("workstation");
        let ah_home = root.join("ah-home");
        std::fs::create_dir_all(&ah_home)?;
        // The key lives in a file the catalog names; it is read into the
        // daemon's resolver and never appears on a command line or in a log.
        let key_file = root.join("hub.apikey");
        std::fs::write(&key_file, format!("{api_key}\n")).context("write the API key file")?;
        let catalog = root.join("servers.toml");
        std::fs::write(
            &catalog,
            format!(
                "[servers.{SERVER_NAME}]\nurl = \"{proxy_url}\"\nauth_mode = \"api_key\"\n\
                 api_key_file = \"{}\"\nenabled = true\n",
                key_file.display()
            ),
        )?;
        log.record(format!(
            "workstation catalog: {SERVER_NAME} -> {proxy_url} (api_key_file)"
        ));
        std::fs::create_dir_all(root.join("runtime"))?;
        std::fs::create_dir_all(root.join("xdg-config"))?;
        let env = vec![
            EnvVarGuard::set("AH_HOME", &ah_home),
            EnvVarGuard::set("AH_SERVERS_CONFIG", &catalog),
            EnvVarGuard::set("AH_DAEMON_DB_PATH", &root.join("daemon.db")),
            EnvVarGuard::set("XDG_RUNTIME_DIR", &root.join("runtime")),
            // Hermetic: the daemon's user configuration and credentials
            // (its `ah login` session store) live under the test's root.
            EnvVarGuard::set("XDG_CONFIG_HOME", &root.join("xdg-config")),
            // Nor may the host's managed file (`/etc/agent-harbor/users/…`)
            // reach it: a file that does not exist
            // (`ah_test_private_daemon::no_managed_config` says why).
            EnvVarGuard::set(
                ah_test_private_daemon::MANAGED_CONFIG_ENV,
                &ah_test_private_daemon::absent_managed_config(&ah_home),
            ),
        ];
        let credentials_dir = ah_cli::server_access::ServerAccessContext::discover()
            .credentials_dir
            .context("the daemon's credentials directory")?;
        ensure!(
            credentials_dir.starts_with(&root),
            "the daemon's credentials stay under the test root: {}",
            credentials_dir.display()
        );
        Ok(Self {
            root,
            credentials_dir,
            env,
        })
    }

    /// Start the daemon and wait until it follows the hub.
    pub async fn start(self, log: &mut TestLog) -> Result<Workstation> {
        let root = self.root;
        let pid_file = root.join("daemon.pid");
        let control_sock = root.join("daemon.sock");
        let args = ServeArgs {
            idle_timeout: Some(600),
            daemon_child: false,
            pid_file: Some(pid_file.clone()),
            control_sock: Some(control_sock.clone()),
            rest_host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            rest_port: Some(0),
            no_rest: false,
            webui_pid_file: None,
            acp_sock: None,
            no_acp: true,
            task_manager_sock: Some(root.join("tm.sock")),
            no_recording: false,
            recordings_dir: Some(root.join("recordings")),
            remote_server: None,
            target_tokens_per_sec: None,
            upgrade_from: None,
        };
        let daemon = tokio::spawn(args.run());
        let workstation = Workstation {
            root,
            pid_file,
            control_sock,
            daemon,
            _env: self.env,
        };
        workstation.wait_ready(log).await?;
        Ok(workstation)
    }
}

/// The workstation's resident daemon (see [`PreparedWorkstation`]).
pub struct Workstation {
    pub root: PathBuf,
    pub pid_file: PathBuf,
    pub control_sock: PathBuf,
    daemon: tokio::task::JoinHandle<anyhow::Result<()>>,
    _env: Vec<EnvVarGuard>,
}

impl Workstation {
    pub async fn start(
        root: &Path,
        proxy_url: &str,
        api_key: &str,
        log: &mut TestLog,
    ) -> Result<Self> {
        PreparedWorkstation::new(root, proxy_url, api_key, log)?.start(log).await
    }

    /// Wait for the PID file, then for the hub to be online with its
    /// lifecycle feed open.
    pub async fn wait_ready(&self, log: &mut TestLog) -> Result<()> {
        let deadline = Instant::now() + DAEMON_READY_TIMEOUT;
        loop {
            let published = std::fs::read_to_string(&self.pid_file)
                .ok()
                .and_then(|raw| serde_json::from_str::<DaemonPidFile>(&raw).ok())
                .is_some_and(|pid| pid.rest.is_some());
            if published && self.hub_state().await == Some(ConnectionState::Online) {
                if let Some(snapshot) = self.remote_sessions().await {
                    if snapshot.servers.iter().any(|s| s.server == SERVER_NAME && s.live) {
                        log.record(format!("workstation ready: {:?}", snapshot.servers));
                        return Ok(());
                    }
                }
            }
            ensure!(
                !self.daemon.is_finished(),
                "the workstation daemon exited early; {}",
                log.context()
            );
            ensure!(
                Instant::now() < deadline,
                "the workstation daemon never followed the hub's lifecycle feed; {}",
                log.context()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    pub async fn control_stream(&self) -> Option<ah_ipc::BoxedIpcStream> {
        let stream = ah_ipc::connect(&self.control_sock).await.ok()?;
        Some(Box::new(stream))
    }

    pub async fn remote_sessions(&self) -> Option<RemoteSessionsSnapshot> {
        let mut stream = self.control_stream().await?;
        ah_server::rpc::client::remote_sessions_on_stream(&mut stream).await.ok()
    }

    pub async fn hub_state(&self) -> Option<ConnectionState> {
        let mut stream = self.control_stream().await?;
        let rows = ah_server::rpc::client::server_connections_on_stream(&mut stream).await.ok()?;
        rows.into_iter().find(|row| row.name == SERVER_NAME).map(|row| row.state)
    }

    /// The index entry for `session_id`, if listed.
    pub async fn entry(&self, session_id: &str) -> Option<RemoteSessionEntry> {
        self.remote_sessions()
            .await?
            .sessions
            .into_iter()
            .find(|entry| entry.session_id == session_id)
    }

    /// The real `ah` against this daemon, in a HOME of its own with no
    /// catalog, no configured server and no credential: the CLI is never
    /// told where the hub is.
    pub fn ah(&self, log: &mut TestLog, label: &str) -> Command {
        let home = self.root.join("cli-home");
        let _ = std::fs::create_dir_all(home.join(".config"));
        let mut command = Command::new(ah_bin());
        command
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_RUNTIME_DIR", self.root.join("runtime"))
            .env("AH_HOME", self.root.join("ah-home"))
            .env("AH_DAEMON_PID_FILE", &self.pid_file)
            .env("AH_LOG_FILE", log.process_log(label))
            .env("RUST_LOG", "info")
            .env_remove("AH_SERVERS_CONFIG")
            .env_remove("AH_DAEMON_CONTROL_SOCK")
            .env_remove("AH_API_KEY")
            .env_remove("AH_API_KEY_FILE")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .env_remove("AH_API_BASE_URL");
        // No managed layer from the host either.
        ah_test_private_daemon::apply_env(
            &mut command,
            &[ah_test_private_daemon::no_managed_config(&home)],
        );
        command
    }

    /// The daemon's REST base URL (what its local WebUI and REST clients
    /// use), from its PID file.
    pub fn rest_url(&self) -> Result<String> {
        let raw = std::fs::read_to_string(&self.pid_file).context("read the daemon PID file")?;
        let pid: DaemonPidFile = serde_json::from_str(&raw).context("decode the PID file")?;
        let rest = pid.rest.context("the daemon publishes no REST endpoint")?;
        Ok(format!("http://{}:{}", rest.host, rest.port))
    }

    pub async fn stop(self) {
        self.daemon.abort();
        let _ = self.daemon.await;
    }
}

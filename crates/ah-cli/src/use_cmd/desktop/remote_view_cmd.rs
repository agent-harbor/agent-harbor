// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop {remote-view-start,remote-view-stop,remote-view-status}` —
//! CLI surface for remote-view session management using the provider-neutral
//! contract from `ah_domain_types::remote_view`.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout/stderr

use ah_domain_types::remote_view::*;
use anyhow::Result;
use clap::Args;
use tempfile::NamedTempFile;

use super::rustdesk_provider::RustdeskProvider;
use super::wayvnc_provider::WayvncProvider;

/// Remote-view provider selection for the CLI.
#[derive(clap::ValueEnum, Clone, Debug, Default, PartialEq, Eq)]
pub enum ProviderArg {
    /// Upstream RustDesk — primary cross-platform remote-intervention path.
    #[default]
    Rustdesk,
    /// wayvnc + noVNC — Linux VNC diagnostic fallback.
    Wayvnc,
}

impl ProviderArg {
    fn make(&self) -> Box<dyn RemoteViewOperations> {
        match self {
            ProviderArg::Rustdesk => Box::new(RustdeskProvider::new()),
            ProviderArg::Wayvnc => Box::new(WayvncProvider::new()),
        }
    }
}

/// Terminate the persisted remote-view host PIDs (SIGTERM then SIGKILL).
/// Sentinel/placeholder PIDs (`<= 1`) are skipped to avoid signalling the
/// whole process group or init.
#[cfg(unix)]
fn kill_pids(pids: &[u32]) {
    for &pid in pids.iter().filter(|&&p| p > 1) {
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
    }
    // Brief grace period, then force-kill any survivors.
    std::thread::sleep(std::time::Duration::from_millis(300));
    for &pid in pids.iter().filter(|&&p| p > 1) {
        unsafe {
            if libc::kill(pid as libc::pid_t, 0) == 0 {
                libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
        }
    }
}

#[cfg(not(unix))]
fn kill_pids(_pids: &[u32]) {}

/// Whether any of the persisted host PIDs is still alive.
#[cfg(unix)]
fn any_pid_alive(pids: &[u32]) -> bool {
    pids.iter()
        .filter(|&&p| p > 1)
        .any(|&pid| unsafe { libc::kill(pid as libc::pid_t, 0) == 0 })
}

#[cfg(not(unix))]
fn any_pid_alive(_pids: &[u32]) -> bool {
    true
}

// ---------------------------------------------------------------------------
// CLI args
// ---------------------------------------------------------------------------

/// Start a remote-view session (RustDesk host).
#[derive(Args, Clone, Debug)]
pub struct RemoteViewStartArgs {
    /// Remote-view provider to use.
    #[arg(long, value_enum, default_value_t = ProviderArg::Rustdesk)]
    pub provider: ProviderArg,

    /// Endpoint to bind/connect. For RustDesk this is the relay/signaling
    /// server (`host:21116`); for wayvnc it is the VNC bind address
    /// (`host:port`, default `0.0.0.0:5900`).
    #[arg(long)]
    pub server: Option<String>,

    /// Host ID to register with the relay server.
    #[arg(long, default_value_t = default_host_id())]
    pub host_id: String,

    /// Access token / password for viewer connections.
    #[arg(long)]
    pub access_token: Option<String>,

    /// Web client URL for browser-based access.
    #[arg(long)]
    pub web_client_url: Option<String>,

    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,
}

/// Stop a running remote-view session.
#[derive(Args, Clone, Debug)]
pub struct RemoteViewStopArgs {
    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,
}

/// Query the status of the remote-view session.
#[derive(Args, Clone, Debug)]
pub struct RemoteViewStatusArgs {
    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn default_host_id() -> String {
    gethostname::gethostname().to_string_lossy().into_owned()
}

/// Path to a JSON file that persists the provider state between CLI
/// invocations.  This is intentionally simple: one global session at a time.
///
/// Honour `AH_REMOTE_VIEW_STATE_PATH` so concurrent test processes (nextest
/// runs each test in its own process, so `serial_test::serial` cannot
/// coordinate across them) can each redirect to a unique file.
pub(crate) fn state_path() -> std::path::PathBuf {
    if let Some(path) = std::env::var_os("AH_REMOTE_VIEW_STATE_PATH") {
        return std::path::PathBuf::from(path);
    }
    std::env::temp_dir().join("ah-remote-view-state.json")
}

/// Serialize the provider state to disk so `stop` and `status` (separate CLI
/// processes) can find and terminate a detached remote-view host. `pids` are
/// the detached host process IDs to signal on stop.
pub(crate) fn save_state(
    status: &RemoteViewStatus,
    config: &RemoteViewConfig,
    pids: &[u32],
) -> Result<()> {
    let combined = serde_json::json!({
        "status": status,
        "config": config,
        "pids": pids,
    });
    write_state_file(&state_path(), &serde_json::to_string_pretty(&combined)?)?;
    Ok(())
}

/// Load persisted state.  Returns `None` if no session has been started.
pub(crate) fn load_state() -> Option<(RemoteViewStatus, RemoteViewConfig, Vec<u32>)> {
    let data = read_state_file(&state_path()).ok()?;
    let val: serde_json::Value = serde_json::from_str(&data).ok()?;
    let status: RemoteViewStatus = serde_json::from_value(val["status"].clone()).ok()?;
    let config: RemoteViewConfig = serde_json::from_value(val["config"].clone()).ok()?;
    let pids: Vec<u32> = serde_json::from_value(val["pids"].clone()).unwrap_or_default();
    Some((status, config, pids))
}

pub(crate) fn clear_state() {
    let _ = std::fs::remove_file(state_path());
}

fn read_state_file(path: &std::path::Path) -> std::io::Result<String> {
    if let Ok(metadata) = std::fs::symlink_metadata(path) {
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "remote-view state path must be a regular file",
            ));
        }
    }
    std::fs::read_to_string(path)
}

fn write_state_file(path: &std::path::Path, contents: &str) -> std::io::Result<()> {
    if let Ok(metadata) = std::fs::symlink_metadata(path) {
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "remote-view state path must be a regular file",
            ));
        }
    }

    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "remote-view state path must have a parent directory",
        )
    })?;
    let parent_metadata = std::fs::symlink_metadata(parent)?;
    if parent_metadata.file_type().is_symlink() || !parent_metadata.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "remote-view state parent must be a real directory",
        ));
    }

    let mut temp = NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        temp.as_file().set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    use std::io::Write;
    temp.write_all(contents.as_bytes())?;
    temp.flush()?;

    match temp.persist(path) {
        Ok(_) => Ok(()),
        Err(error) => Err(error.error),
    }
}

// ---------------------------------------------------------------------------
// Entry points
// ---------------------------------------------------------------------------

impl RemoteViewStartArgs {
    pub async fn run(self) -> Result<()> {
        let domain_provider = match self.provider {
            ProviderArg::Rustdesk => RemoteViewProvider::Rustdesk,
            ProviderArg::Wayvnc => RemoteViewProvider::Wayvnc,
        };
        let server_endpoint = self.server.clone().unwrap_or_else(|| match self.provider {
            ProviderArg::Rustdesk => "localhost:21116".to_string(),
            ProviderArg::Wayvnc => "0.0.0.0:5900".to_string(),
        });
        // For wayvnc, serve a browser client (noVNC) by default so the session
        // is reachable "through the web interface" without a native VNC client.
        let web_client_url = self.web_client_url.clone().or_else(|| {
            if self.provider == ProviderArg::Wayvnc {
                Some("0.0.0.0:6080".to_string())
            } else {
                None
            }
        });

        let config = RemoteViewConfig {
            provider: domain_provider,
            server_endpoint,
            host_id: self.host_id.clone(),
            access_token: self.access_token.clone(),
            web_client_url,
        };

        // Reject double-start only if a previously persisted session is still
        // actually alive; otherwise clear the stale state file.
        if let Some((prev_status, _cfg, prev_pids)) = load_state() {
            if prev_status.state == RemoteViewConnectionState::Connected
                && any_pid_alive(&prev_pids)
            {
                if self.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "error": "remote-view session already running",
                            "existing_status": prev_status,
                        }))?
                    );
                    return Ok(());
                } else {
                    anyhow::bail!("A remote-view session is already running. Stop it first.");
                }
            }
            clear_state();
        }

        let mut provider = self.provider.make();
        match provider.start(&config) {
            Ok(status) => {
                let pids = provider.pids();
                save_state(&status, &config, &pids)?;
                if self.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "status": status,
                            "config": config,
                            "pids": pids,
                        }))?
                    );
                } else {
                    println!("Remote-view session started.");
                    println!("Provider:  {:?}", status.provider);
                    println!("State:     {:?}", status.state);
                    println!("Bind:      {}", config.server_endpoint);
                    if let Some(web) = &config.web_client_url {
                        if self.provider == ProviderArg::Wayvnc {
                            println!("Browser:   http://{web}/vnc.html  (noVNC)");
                        } else {
                            println!("Web client: {web}");
                        }
                    }
                    if let Some(pid) = status.host_pid {
                        println!("Host PID:  {pid}");
                    }
                }
                Ok(())
            }
            Err(e) => {
                if self.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "error": e,
                        }))?
                    );
                    Ok(())
                } else {
                    anyhow::bail!("Failed to start remote-view: {e}");
                }
            }
        }
    }
}

impl RemoteViewStopArgs {
    pub async fn run(self) -> Result<()> {
        let state = load_state();
        if state.is_none() {
            if self.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "error": "no remote-view session is running",
                    }))?
                );
                return Ok(());
            } else {
                anyhow::bail!("No remote-view session is running.");
            }
        }

        let (_prev_status, _config, pids) = state.unwrap();
        // Terminate the detached host process(es) by PID — the start invocation
        // that spawned them has already exited, so we cannot rely on in-memory
        // Child handles.
        kill_pids(&pids);
        clear_state();
        if self.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({ "status": "stopped" }))?
            );
        } else {
            println!("Remote-view session stopped.");
        }
        Ok(())
    }
}

impl RemoteViewStatusArgs {
    pub async fn run(self) -> Result<()> {
        match load_state() {
            Some((mut status, config, pids)) => {
                // Reflect real process liveness, not just the persisted state.
                if !any_pid_alive(&pids) {
                    status.state = RemoteViewConnectionState::Disconnected;
                }
                if self.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "status": status,
                            "config": config,
                            "pids": pids,
                        }))?
                    );
                } else {
                    println!("Remote-view session status");
                    println!("Provider:     {:?}", status.provider);
                    println!("State:        {:?}", status.state);
                    println!("Viewer count: {}", status.viewer_count);
                    println!("Bind:         {}", config.server_endpoint);
                    if let Some(web) = &config.web_client_url {
                        println!("Web client:   {web}");
                    }
                    if let Some(pid) = status.host_pid {
                        println!("Host PID:     {pid}");
                    }
                }
                Ok(())
            }
            None => {
                if self.json {
                    let status = RemoteViewStatus {
                        provider: RemoteViewProvider::Rustdesk,
                        state: RemoteViewConnectionState::Disconnected,
                        viewer_count: 0,
                        host_pid: None,
                    };
                    println!("{}", serde_json::to_string_pretty(&status)?);
                } else {
                    println!("No remote-view session is running.");
                }
                Ok(())
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_host_id_non_empty() {
        let id = default_host_id();
        assert!(!id.is_empty());
    }

    #[test]
    fn test_state_serialization_roundtrip() {
        // Test the serialization logic without relying on the shared
        // global state file (which would race with parallel tests).
        let config = RemoteViewConfig {
            provider: RemoteViewProvider::Rustdesk,
            server_endpoint: "relay.test:21116".into(),
            host_id: "host-test".into(),
            access_token: Some("tok-123".into()),
            web_client_url: None,
        };
        let status = RemoteViewStatus {
            provider: RemoteViewProvider::Rustdesk,
            state: RemoteViewConnectionState::Connected,
            viewer_count: 1,
            host_pid: Some(42),
        };

        let combined = serde_json::json!({
            "status": status,
            "config": config,
        });
        let json = serde_json::to_string_pretty(&combined).unwrap();
        let val: serde_json::Value = serde_json::from_str(&json).unwrap();
        let loaded_status: RemoteViewStatus =
            serde_json::from_value(val["status"].clone()).unwrap();
        let loaded_config: RemoteViewConfig =
            serde_json::from_value(val["config"].clone()).unwrap();
        assert_eq!(loaded_status, status);
        assert_eq!(loaded_config, config);
    }

    /// Drop guard that points `AH_REMOTE_VIEW_STATE_PATH` at a per-test temp
    /// file. Without this each parallel test process would share
    /// `/tmp/ah-remote-view-state.json` and race on save/load/clear.
    struct StatePathGuard {
        _temp_dir: tempfile::TempDir,
        previous: Option<std::ffi::OsString>,
    }

    impl StatePathGuard {
        fn new() -> Self {
            let temp_dir = tempfile::tempdir().expect("create remote-view test temp dir");
            let previous = std::env::var_os("AH_REMOTE_VIEW_STATE_PATH");
            unsafe {
                std::env::set_var(
                    "AH_REMOTE_VIEW_STATE_PATH",
                    temp_dir.path().join("ah-remote-view-state.json"),
                );
            }
            Self {
                _temp_dir: temp_dir,
                previous,
            }
        }
    }

    impl Drop for StatePathGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.previous {
                    Some(value) => std::env::set_var("AH_REMOTE_VIEW_STATE_PATH", value),
                    None => std::env::remove_var("AH_REMOTE_VIEW_STATE_PATH"),
                }
            }
        }
    }

    #[test]
    #[serial_test::serial(remote_view_state)]
    fn test_load_state_returns_none_when_missing() {
        let _guard = StatePathGuard::new();
        // Ensure the file doesn't exist.
        let _ = std::fs::remove_file(state_path());
        assert!(load_state().is_none());
    }

    #[test]
    #[serial_test::serial(remote_view_state)]
    fn test_remote_view_start_stop_preserves_session_identity() {
        let _guard = StatePathGuard::new();
        // Simulate the start -> status -> stop lifecycle.
        let config = RemoteViewConfig {
            provider: RemoteViewProvider::Rustdesk,
            server_endpoint: "relay.test:21116".into(),
            host_id: "session-identity-test".into(),
            access_token: None,
            web_client_url: None,
        };

        let mut provider = RustdeskProvider::new();

        // Start
        let start_status = provider.start(&config).unwrap();
        assert_eq!(start_status.state, RemoteViewConnectionState::Connected);
        save_state(&start_status, &config, &provider.pids()).unwrap();

        // Status — host_id is preserved
        let (status, loaded_config, _pids) = load_state().unwrap();
        assert_eq!(loaded_config.host_id, "session-identity-test");
        assert_eq!(status.state, RemoteViewConnectionState::Connected);
        assert_eq!(status.provider, RemoteViewProvider::Rustdesk);

        // Stop
        provider.stop().unwrap();
        let final_status = provider.status();
        assert_eq!(final_status.state, RemoteViewConnectionState::Disconnected);

        // Clean up
        clear_state();
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(remote_view_state)]
    fn test_save_state_rejects_symlink_targets() {
        let _guard = StatePathGuard::new();
        let state_file = state_path();
        let outside_path = state_file.parent().expect("state path parent").join("outside.json");
        std::fs::write(&outside_path, "sentinel").expect("write outside target");
        std::fs::remove_file(&state_file).ok();
        std::os::unix::fs::symlink(&outside_path, &state_file).expect("create symlink");

        let config = RemoteViewConfig {
            provider: RemoteViewProvider::Wayvnc,
            server_endpoint: "127.0.0.1:5900".into(),
            host_id: "symlink-test".into(),
            access_token: None,
            web_client_url: Some("127.0.0.1:6080".into()),
        };
        let status = RemoteViewStatus {
            provider: RemoteViewProvider::Wayvnc,
            state: RemoteViewConnectionState::Connected,
            viewer_count: 0,
            host_pid: Some(1234),
        };

        let error = save_state(&status, &config, &[1234]).expect_err("must reject symlink path");
        assert!(
            error.to_string().contains("regular file"),
            "unexpected error: {error}"
        );
        assert_eq!(
            std::fs::read_to_string(&outside_path).expect("outside target preserved"),
            "sentinel"
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(remote_view_state)]
    fn test_load_state_ignores_symlink_targets() {
        let _guard = StatePathGuard::new();
        let state_file = state_path();
        let outside_path = state_file.parent().expect("state path parent").join("outside.json");
        std::fs::write(&outside_path, r#"{"status":{},"config":{},"pids":[]}"#)
            .expect("write outside target");
        std::fs::remove_file(&state_file).ok();
        std::os::unix::fs::symlink(&outside_path, &state_file).expect("create symlink");

        assert!(
            load_state().is_none(),
            "symlinked state file must be ignored"
        );
    }
}

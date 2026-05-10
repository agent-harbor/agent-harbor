// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop {remote-view-start,remote-view-stop,remote-view-status}` —
//! CLI surface for remote-view session management using the provider-neutral
//! contract from `ah_domain_types::remote_view`.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout/stderr

use ah_domain_types::remote_view::*;
use anyhow::Result;
use clap::Args;

use super::rustdesk_provider::RustdeskProvider;

// ---------------------------------------------------------------------------
// CLI args
// ---------------------------------------------------------------------------

/// Start a remote-view session (RustDesk host).
#[derive(Args, Clone, Debug)]
pub struct RemoteViewStartArgs {
    /// Relay/signaling server endpoint.
    #[arg(long, default_value = "localhost:21116")]
    pub server: String,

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
fn state_path() -> std::path::PathBuf {
    if let Some(path) = std::env::var_os("AH_REMOTE_VIEW_STATE_PATH") {
        return std::path::PathBuf::from(path);
    }
    std::env::temp_dir().join("ah-remote-view-state.json")
}

/// Serialize the provider state to disk so `stop` and `status` can find it.
fn save_state(status: &RemoteViewStatus, config: &RemoteViewConfig) -> Result<()> {
    let combined = serde_json::json!({
        "status": status,
        "config": config,
    });
    std::fs::write(state_path(), serde_json::to_string_pretty(&combined)?)?;
    Ok(())
}

/// Load persisted state.  Returns `None` if no session has been started.
fn load_state() -> Option<(RemoteViewStatus, RemoteViewConfig)> {
    let data = std::fs::read_to_string(state_path()).ok()?;
    let val: serde_json::Value = serde_json::from_str(&data).ok()?;
    let status: RemoteViewStatus = serde_json::from_value(val["status"].clone()).ok()?;
    let config: RemoteViewConfig = serde_json::from_value(val["config"].clone()).ok()?;
    Some((status, config))
}

fn clear_state() {
    let _ = std::fs::remove_file(state_path());
}

// ---------------------------------------------------------------------------
// Entry points
// ---------------------------------------------------------------------------

impl RemoteViewStartArgs {
    pub async fn run(self) -> Result<()> {
        let config = RemoteViewConfig {
            provider: RemoteViewProvider::Rustdesk,
            server_endpoint: self.server.clone(),
            host_id: self.host_id.clone(),
            access_token: self.access_token.clone(),
            web_client_url: self.web_client_url.clone(),
        };

        let mut provider = RustdeskProvider::new();

        // If there's already a running session, restore it so we can detect
        // double-start.
        if let Some((prev_status, _prev_config)) = load_state() {
            if prev_status.state == RemoteViewConnectionState::Connected {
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
        }

        match provider.start(&config) {
            Ok(status) => {
                save_state(&status, &config)?;
                if self.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "status": status,
                            "config": config,
                        }))?
                    );
                } else {
                    println!("Remote-view session started.");
                    println!("Provider:  {:?}", status.provider);
                    println!("State:     {:?}", status.state);
                    println!("Server:    {}", config.server_endpoint);
                    println!("Host ID:   {}", config.host_id);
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

        let (_prev_status, config) = state.unwrap();
        let mut provider = RustdeskProvider::new();
        // Re-start internally so stop() has a valid state to transition from.
        let _ = provider.start(&config);

        match provider.stop() {
            Ok(()) => {
                clear_state();
                if self.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "status": "stopped",
                        }))?
                    );
                } else {
                    println!("Remote-view session stopped.");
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
                    anyhow::bail!("Failed to stop remote-view: {e}");
                }
            }
        }
    }
}

impl RemoteViewStatusArgs {
    pub async fn run(self) -> Result<()> {
        match load_state() {
            Some((status, config)) => {
                if self.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "status": status,
                            "config": config,
                        }))?
                    );
                } else {
                    println!("Remote-view session status");
                    println!("Provider:     {:?}", status.provider);
                    println!("State:        {:?}", status.state);
                    println!("Viewer count: {}", status.viewer_count);
                    println!("Server:       {}", config.server_endpoint);
                    println!("Host ID:      {}", config.host_id);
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
        save_state(&start_status, &config).unwrap();

        // Status — host_id is preserved
        let (status, loaded_config) = load_state().unwrap();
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
}

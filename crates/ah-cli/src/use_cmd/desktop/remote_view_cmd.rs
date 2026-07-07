// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop {remote-view-start,remote-view-stop,remote-view-status}` —
//! CLI surface for remote-view session management using the provider-neutral
//! contract from `ah_domain_types::remote_view`.
//!
//! Every remote-view session is **request-scoped** (Interactive-Login-Requests
//! M6): it is owned by a `LoginRequest` id and persisted in the request-id-keyed
//! [`LoginSurfaceRegistry`]. The former global `ah-remote-view-state.json`
//! single-session state file — which made one session globally reachable — has
//! been removed entirely; concurrent sessions each own an isolated registry entry
//! keyed by their `--request-id`.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout/stderr

use ah_domain_types::login_surface::{LoginSurfaceKind, LoginSurfaceRecord, LoginSurfaceRegistry};
use ah_domain_types::remote_view::*;
use anyhow::{Context, Result};
use clap::Args;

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

    fn as_str(&self) -> &'static str {
        match self {
            ProviderArg::Rustdesk => "rustdesk",
            ProviderArg::Wayvnc => "wayvnc",
        }
    }
}

/// Terminate the persisted remote-view host PIDs (SIGTERM then SIGKILL).
/// Sentinel/placeholder PIDs (`<= 1`) are skipped to avoid signalling the
/// whole process group or init.
#[cfg(unix)]
pub(crate) fn kill_pids(pids: &[u32]) {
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
pub(crate) fn kill_pids(_pids: &[u32]) {}

/// Whether any of the persisted host PIDs is still alive.
#[cfg(unix)]
pub(crate) fn any_pid_alive(pids: &[u32]) -> bool {
    pids.iter()
        .filter(|&&p| p > 1)
        .any(|&pid| unsafe { libc::kill(pid as libc::pid_t, 0) == 0 })
}

#[cfg(not(unix))]
pub(crate) fn any_pid_alive(_pids: &[u32]) -> bool {
    true
}

// ---------------------------------------------------------------------------
// CLI args
// ---------------------------------------------------------------------------

/// Start a remote-view session (RustDesk host).
#[derive(Args, Clone, Debug)]
pub struct RemoteViewStartArgs {
    /// The owning `LoginRequest` id. The surface is registered in the
    /// request-scoped registry keyed by this id, so it is reachable only through
    /// that request — there is no globally reachable session.
    #[arg(long)]
    pub request_id: String,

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
    /// The owning `LoginRequest` id of the session to stop.
    #[arg(long)]
    pub request_id: String,

    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,
}

/// Query the status of the remote-view session.
#[derive(Args, Clone, Debug)]
pub struct RemoteViewStatusArgs {
    /// The owning `LoginRequest` id of the session to query.
    #[arg(long)]
    pub request_id: String,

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

/// Persist the request-scoped surface for a started session.
pub(crate) fn register_surface(
    request_id: &str,
    provider: &str,
    status: &RemoteViewStatus,
    config: &RemoteViewConfig,
    pids: &[u32],
) -> Result<()> {
    let mut record = LoginSurfaceRecord::new(request_id, provider, LoginSurfaceKind::RemoteView);
    record.status = Some(status.clone());
    record.config = Some(config.clone());
    record.pids = pids.to_vec();
    LoginSurfaceRegistry::new()
        .register(&record)
        .context("failed to register request-scoped remote-view surface")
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

        let registry = LoginSurfaceRegistry::new();

        // Reject double-start only if this request already owns a session whose
        // host is still alive; otherwise clear the stale registry entry.
        if let Some(existing) = registry.get(&self.request_id) {
            if any_pid_alive(&existing.pids) {
                if self.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "error": "remote-view session already running for this request",
                            "request_id": self.request_id,
                            "existing_status": existing.status,
                        }))?
                    );
                    return Ok(());
                } else {
                    anyhow::bail!(
                        "A remote-view session is already running for request {}. Stop it first.",
                        self.request_id
                    );
                }
            }
            let _ = registry.remove(&self.request_id);
        }

        let mut provider = self.provider.make();
        match provider.start(&config) {
            Ok(status) => {
                let pids = provider.pids();
                register_surface(
                    &self.request_id,
                    self.provider.as_str(),
                    &status,
                    &config,
                    &pids,
                )?;
                if self.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "request_id": self.request_id,
                            "status": status,
                            "config": config,
                            "pids": pids,
                        }))?
                    );
                } else {
                    println!("Remote-view session started.");
                    println!("Request:   {}", self.request_id);
                    println!("Provider:  {:?}", status.provider);
                    println!("State:     {:?}", status.state);
                    println!("Bind:      {}", config.server_endpoint);
                    match self.provider {
                        ProviderArg::Wayvnc => {
                            println!(
                                "Browser:   /novnc/{}/vnc.html  (request-scoped noVNC via the WebUI proxy)",
                                self.request_id
                            );
                        }
                        ProviderArg::Rustdesk => {
                            if let Some(web) = &config.web_client_url {
                                println!("Web client: {web}");
                            }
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
        let registry = LoginSurfaceRegistry::new();
        let record = registry.get(&self.request_id);
        if record.is_none() {
            if self.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "error": "no remote-view session is running for this request",
                        "request_id": self.request_id,
                    }))?
                );
                return Ok(());
            } else {
                anyhow::bail!(
                    "No remote-view session is running for request {}.",
                    self.request_id
                );
            }
        }

        let record = record.unwrap();
        // Terminate the detached host process(es) by PID — the start invocation
        // that spawned them has already exited, so we cannot rely on in-memory
        // Child handles.
        kill_pids(&record.pids);
        let _ = registry.remove(&self.request_id);
        if self.json {
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &serde_json::json!({ "status": "stopped", "request_id": self.request_id })
                )?
            );
        } else {
            println!("Remote-view session stopped.");
        }
        Ok(())
    }
}

impl RemoteViewStatusArgs {
    pub async fn run(self) -> Result<()> {
        let registry = LoginSurfaceRegistry::new();
        match registry.get(&self.request_id) {
            Some(record) => {
                let mut status = record.status.clone().unwrap_or(RemoteViewStatus {
                    provider: RemoteViewProvider::Rustdesk,
                    state: RemoteViewConnectionState::Disconnected,
                    viewer_count: 0,
                    host_pid: None,
                });
                // Reflect real process liveness, not just the persisted state.
                if !any_pid_alive(&record.pids) {
                    status.state = RemoteViewConnectionState::Disconnected;
                }
                if self.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "request_id": self.request_id,
                            "status": status,
                            "config": record.config,
                            "pids": record.pids,
                        }))?
                    );
                } else {
                    println!("Remote-view session status");
                    println!("Request:      {}", self.request_id);
                    println!("Provider:     {:?}", status.provider);
                    println!("State:        {:?}", status.state);
                    println!("Viewer count: {}", status.viewer_count);
                    if let Some(config) = &record.config {
                        println!("Bind:         {}", config.server_endpoint);
                        if let Some(web) = &config.web_client_url {
                            println!("Web client:   {web}");
                        }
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
                    println!("No remote-view session is running for this request.");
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

    /// Drop guard that points `AH_LOGIN_SURFACE_REGISTRY_DIR` at a per-test temp
    /// directory so the request-scoped registry is isolated per test.
    struct RegistryDirGuard {
        _temp_dir: tempfile::TempDir,
        previous: Option<std::ffi::OsString>,
    }

    impl RegistryDirGuard {
        fn new() -> Self {
            let temp_dir = tempfile::tempdir().expect("create registry test temp dir");
            let previous = std::env::var_os("AH_LOGIN_SURFACE_REGISTRY_DIR");
            unsafe {
                std::env::set_var("AH_LOGIN_SURFACE_REGISTRY_DIR", temp_dir.path());
            }
            Self {
                _temp_dir: temp_dir,
                previous,
            }
        }
    }

    impl Drop for RegistryDirGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.previous {
                    Some(value) => std::env::set_var("AH_LOGIN_SURFACE_REGISTRY_DIR", value),
                    None => std::env::remove_var("AH_LOGIN_SURFACE_REGISTRY_DIR"),
                }
            }
        }
    }

    #[test]
    fn test_default_host_id_non_empty() {
        let id = default_host_id();
        assert!(!id.is_empty());
    }

    #[test]
    fn test_state_serialization_roundtrip() {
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

    #[test]
    #[serial_test::serial(login_surface_registry)]
    fn test_status_returns_none_when_request_unknown() {
        let _guard = RegistryDirGuard::new();
        assert!(LoginSurfaceRegistry::new().get("req-missing").is_none());
    }

    #[test]
    #[serial_test::serial(login_surface_registry)]
    fn test_remote_view_start_stop_preserves_session_identity_in_registry() {
        let _guard = RegistryDirGuard::new();
        let request_id = "req-identity";
        let config = RemoteViewConfig {
            provider: RemoteViewProvider::Rustdesk,
            server_endpoint: "relay.test:21116".into(),
            host_id: "session-identity-test".into(),
            access_token: None,
            web_client_url: None,
        };

        let mut provider = RustdeskProvider::new();

        // Start — register the request-scoped surface.
        let start_status = provider.start(&config).unwrap();
        assert_eq!(start_status.state, RemoteViewConnectionState::Connected);
        register_surface(
            request_id,
            "rustdesk",
            &start_status,
            &config,
            &provider.pids(),
        )
        .unwrap();

        // Status — the request-scoped record preserves host identity.
        let registry = LoginSurfaceRegistry::new();
        let record = registry.get(request_id).expect("surface present");
        assert_eq!(
            record.config.as_ref().unwrap().host_id,
            "session-identity-test"
        );
        assert_eq!(
            record.status.as_ref().unwrap().state,
            RemoteViewConnectionState::Connected
        );
        assert_eq!(record.provider, "rustdesk");

        // Stop — provider stops and the registry entry is torn down.
        provider.stop().unwrap();
        let final_status = provider.status();
        assert_eq!(final_status.state, RemoteViewConnectionState::Disconnected);
        registry.remove(request_id).unwrap();
        assert!(registry.get(request_id).is_none());
    }
}

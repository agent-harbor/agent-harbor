// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Baseline RustDesk remote-view provider.
//!
//! Manages the RustDesk host process for a single desktop session.
//! Uses self-hosted server components (hbbs + hbbr).
//!
//! This is currently a state-tracking stub; actual process management
//! will be added once the RustDesk infrastructure is deployed.

use ah_domain_types::remote_view::*;

/// Baseline RustDesk remote-view provider.
///
/// Manages the RustDesk host process for a single desktop session.
/// Uses self-hosted server components (hbbs + hbbr).
pub struct RustdeskProvider {
    config: Option<RemoteViewConfig>,
    state: RemoteViewConnectionState,
    host_pid: Option<u32>,
    viewer_count: u32,
}

impl RustdeskProvider {
    pub fn new() -> Self {
        Self {
            config: None,
            state: RemoteViewConnectionState::Disconnected,
            host_pid: None,
            viewer_count: 0,
        }
    }
}

impl Default for RustdeskProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl RemoteViewOperations for RustdeskProvider {
    fn start(&mut self, config: &RemoteViewConfig) -> Result<RemoteViewStatus, String> {
        if self.state == RemoteViewConnectionState::Connected {
            return Err("provider is already started".to_string());
        }

        self.config = Some(config.clone());
        // In a real implementation this would launch the RustDesk host
        // process and connect to the self-hosted hbbs/hbbr relay.
        // For now we transition directly to Connected.
        self.state = RemoteViewConnectionState::Connected;
        // Placeholder PID — a real implementation would capture the
        // child process PID here.
        self.host_pid = Some(0);
        self.viewer_count = 0;

        Ok(self.status())
    }

    fn stop(&mut self) -> Result<(), String> {
        if self.state == RemoteViewConnectionState::Disconnected {
            return Err("provider is not running".to_string());
        }

        self.state = RemoteViewConnectionState::Disconnected;
        self.host_pid = None;
        self.viewer_count = 0;

        Ok(())
    }

    fn status(&self) -> RemoteViewStatus {
        RemoteViewStatus {
            provider: RemoteViewProvider::Rustdesk,
            state: self.state.clone(),
            viewer_count: self.viewer_count,
            host_pid: self.host_pid,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_new_provider_is_disconnected() {
        let provider = RustdeskProvider::new();
        let status = provider.status();
        assert_eq!(status.state, RemoteViewConnectionState::Disconnected);
        assert_eq!(status.viewer_count, 0);
        assert_eq!(status.host_pid, None);
        assert_eq!(status.provider, RemoteViewProvider::Rustdesk);
    }

    #[test]
    fn test_start_transitions_to_connected() {
        let mut provider = RustdeskProvider::new();
        let config = RemoteViewConfig {
            provider: RemoteViewProvider::Rustdesk,
            server_endpoint: "relay.example.com:21116".to_string(),
            host_id: "host-1".to_string(),
            access_token: Some("tok".to_string()),
            web_client_url: None,
        };

        let status = provider.start(&config).unwrap();
        assert_eq!(status.state, RemoteViewConnectionState::Connected);
        assert!(status.host_pid.is_some());
    }

    #[test]
    fn test_stop_transitions_to_disconnected() {
        let mut provider = RustdeskProvider::new();
        let config = RemoteViewConfig {
            provider: RemoteViewProvider::Rustdesk,
            server_endpoint: "relay.example.com:21116".to_string(),
            host_id: "host-1".to_string(),
            access_token: None,
            web_client_url: None,
        };

        provider.start(&config).unwrap();
        provider.stop().unwrap();

        let status = provider.status();
        assert_eq!(status.state, RemoteViewConnectionState::Disconnected);
        assert_eq!(status.host_pid, None);
        assert_eq!(status.viewer_count, 0);
    }

    #[test]
    fn test_double_start_returns_error() {
        let mut provider = RustdeskProvider::new();
        let config = RemoteViewConfig {
            provider: RemoteViewProvider::Rustdesk,
            server_endpoint: "relay.example.com:21116".to_string(),
            host_id: "host-1".to_string(),
            access_token: None,
            web_client_url: None,
        };

        provider.start(&config).unwrap();
        let result = provider.start(&config);
        assert!(result.is_err());
    }

    #[test]
    fn test_stop_when_not_running_returns_error() {
        let mut provider = RustdeskProvider::new();
        let result = provider.stop();
        assert!(result.is_err());
    }

    #[test]
    fn test_start_stop_start_cycle() {
        let mut provider = RustdeskProvider::new();
        let config = RemoteViewConfig {
            provider: RemoteViewProvider::Rustdesk,
            server_endpoint: "relay.example.com:21116".to_string(),
            host_id: "host-1".to_string(),
            access_token: None,
            web_client_url: None,
        };

        provider.start(&config).unwrap();
        provider.stop().unwrap();

        // Should be able to start again
        let status = provider.start(&config).unwrap();
        assert_eq!(status.state, RemoteViewConnectionState::Connected);
    }

    #[test]
    fn test_status_returns_correct_provider() {
        let provider = RustdeskProvider::new();
        assert_eq!(provider.status().provider, RemoteViewProvider::Rustdesk);
    }
}

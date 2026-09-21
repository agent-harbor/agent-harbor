// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Provider-neutral remote-view contract.
//!
//! This module defines the operational interface that any remote-view
//! provider must implement. It is distinct from `desktop_session::RemoteView`
//! which tracks session-level lifecycle state (stopped/starting/running).
//!
//! The types here describe the provider's own configuration, connection
//! state, and status reporting, plus the `RemoteViewOperations` trait
//! that concrete providers (e.g. RustDesk) implement.

use serde::{Deserialize, Serialize};

/// Provider-neutral remote-view connection state.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RemoteViewConnectionState {
    Disconnected,
    Connecting,
    Connected,
}

/// Provider identity for remote-view implementations.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RemoteViewProvider {
    /// Upstream RustDesk — the primary cross-platform remote-intervention path.
    Rustdesk,
    /// wayvnc — Linux-only VNC diagnostic fallback that attaches to the
    /// agent's wlroots (sway) compositor, optionally surfaced in a browser via
    /// noVNC. See Computer-Use spec §"Diagnostic Fallback: VNC + noVNC".
    Wayvnc,
}

impl RemoteViewProvider {
    /// The provider's wire/CLI spelling — the same token
    /// `ah desktop session remote-view start --provider` accepts and the same
    /// one this enum serializes to, so the two cannot drift.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Rustdesk => "rustdesk",
            Self::Wayvnc => "wayvnc",
        }
    }
}

/// Configuration for a remote-view provider instance.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteViewConfig {
    pub provider: RemoteViewProvider,
    /// Server endpoint for the relay/signaling server.
    pub server_endpoint: String,
    /// Host ID assigned to this session's remote desktop.
    pub host_id: String,
    /// Password or access token for the session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_token: Option<String>,
    /// Web client URL for browser-based access.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_client_url: Option<String>,
}

/// Status report for a remote-view session.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteViewStatus {
    pub provider: RemoteViewProvider,
    pub state: RemoteViewConnectionState,
    /// Number of active viewer connections.
    pub viewer_count: u32,
    /// Host process PID (if running).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_pid: Option<u32>,
}

/// Provider-neutral remote-view operations contract.
///
/// This trait defines the operations that any remote-view provider
/// must implement. The baseline implementation uses upstream RustDesk.
pub trait RemoteViewOperations {
    /// Start the remote-view host for a session.
    fn start(&mut self, config: &RemoteViewConfig) -> Result<RemoteViewStatus, String>;
    /// Stop the remote-view host.
    fn stop(&mut self) -> Result<(), String>;
    /// Query current status.
    fn status(&self) -> RemoteViewStatus;

    /// PIDs of all processes this provider spawned for the current session.
    ///
    /// The CLI persists these so a later `remote-view-stop` invocation (a
    /// separate process) can terminate a detached remote-view host it did not
    /// itself spawn. The default returns the single `host_pid`; providers that
    /// manage auxiliary processes (e.g. a noVNC proxy) override this. Sentinel
    /// values (`0`/`1`) are filtered by the caller before signalling.
    fn pids(&self) -> Vec<u32> {
        self.status().host_pid.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_remote_view_config_roundtrip() {
        let config = RemoteViewConfig {
            provider: RemoteViewProvider::Rustdesk,
            server_endpoint: "relay.example.com:21116".to_string(),
            host_id: "host-42".to_string(),
            access_token: Some("tok-secret".to_string()),
            web_client_url: Some("https://web.example.com/?id=host-42".to_string()),
        };

        let json = serde_json::to_string(&config).unwrap();
        let deserialized: RemoteViewConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(config, deserialized);
    }

    #[test]
    fn test_remote_view_config_camel_case_output() {
        let config = RemoteViewConfig {
            provider: RemoteViewProvider::Rustdesk,
            server_endpoint: "relay.example.com:21116".to_string(),
            host_id: "host-1".to_string(),
            access_token: None,
            web_client_url: None,
        };

        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains("serverEndpoint"));
        assert!(json.contains("hostId"));
        // Optional None fields should be skipped
        assert!(!json.contains("accessToken"));
        assert!(!json.contains("webClientUrl"));
    }

    #[test]
    fn test_remote_view_config_optional_fields_present() {
        let json = r#"{
            "provider": "rustdesk",
            "serverEndpoint": "relay.example.com:21116",
            "hostId": "host-1",
            "accessToken": "secret",
            "webClientUrl": "https://web.example.com"
        }"#;
        let config: RemoteViewConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.access_token, Some("secret".to_string()));
        assert_eq!(
            config.web_client_url,
            Some("https://web.example.com".to_string())
        );
    }

    #[test]
    fn test_remote_view_config_optional_fields_absent() {
        let json = r#"{
            "provider": "rustdesk",
            "serverEndpoint": "relay.example.com:21116",
            "hostId": "host-1"
        }"#;
        let config: RemoteViewConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.access_token, None);
        assert_eq!(config.web_client_url, None);
    }

    #[test]
    fn test_remote_view_status_all_states() {
        for (state, expected) in [
            (RemoteViewConnectionState::Disconnected, "disconnected"),
            (RemoteViewConnectionState::Connecting, "connecting"),
            (RemoteViewConnectionState::Connected, "connected"),
        ] {
            let status = RemoteViewStatus {
                provider: RemoteViewProvider::Rustdesk,
                state: state.clone(),
                viewer_count: 0,
                host_pid: None,
            };
            let json = serde_json::to_string(&status).unwrap();
            assert!(
                json.contains(expected),
                "expected {expected} in {json} for state {state:?}"
            );
        }
    }

    #[test]
    fn test_remote_view_status_roundtrip() {
        let status = RemoteViewStatus {
            provider: RemoteViewProvider::Rustdesk,
            state: RemoteViewConnectionState::Connected,
            viewer_count: 2,
            host_pid: Some(12345),
        };

        let json = serde_json::to_string(&status).unwrap();
        let deserialized: RemoteViewStatus = serde_json::from_str(&json).unwrap();
        assert_eq!(status, deserialized);
    }

    #[test]
    fn test_remote_view_status_camel_case_output() {
        let status = RemoteViewStatus {
            provider: RemoteViewProvider::Rustdesk,
            state: RemoteViewConnectionState::Disconnected,
            viewer_count: 0,
            host_pid: Some(999),
        };

        let json = serde_json::to_string(&status).unwrap();
        assert!(json.contains("viewerCount"));
        assert!(json.contains("hostPid"));
    }

    #[test]
    fn test_remote_view_status_host_pid_skipped_when_none() {
        let status = RemoteViewStatus {
            provider: RemoteViewProvider::Rustdesk,
            state: RemoteViewConnectionState::Disconnected,
            viewer_count: 0,
            host_pid: None,
        };

        let json = serde_json::to_string(&status).unwrap();
        assert!(!json.contains("hostPid"));
    }

    /// The CLI token and the serialized token are the same string, because a
    /// `--provider` flag whose spelling differed from the wire spelling would
    /// make `DesktopRequest::RemoteViewStart`'s `cli_equivalent` print a
    /// command that does not parse.
    #[test]
    fn the_provider_cli_spelling_is_its_wire_spelling() {
        for provider in [RemoteViewProvider::Rustdesk, RemoteViewProvider::Wayvnc] {
            assert_eq!(
                serde_json::to_value(&provider).unwrap(),
                serde_json::Value::String(provider.as_str().to_string()),
                "the --provider token and the wire token must be one string"
            );
        }
    }

    #[test]
    fn test_remote_view_provider_serde() {
        let provider = RemoteViewProvider::Rustdesk;
        let json = serde_json::to_value(&provider).unwrap();
        assert_eq!(json, serde_json::json!("rustdesk"));

        let deserialized: RemoteViewProvider =
            serde_json::from_value(serde_json::json!("rustdesk")).unwrap();
        assert_eq!(deserialized, RemoteViewProvider::Rustdesk);
    }
}

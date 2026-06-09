// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Desktop session domain types for computer-use automation.
//!
//! Defines the normative `DesktopSession` contract with stable fields.
//!
//! Invariants:
//! - Remote-view attach/detach, browser login continuation, and Appium restarts
//!   MUST preserve `session_id`.
//! - Destroying and recreating the desktop session MUST create a new `session_id`.
//! - `display_handle` and `accessibility_handle` are platform-specific.

use serde::{Deserialize, Serialize};

/// Execution mode for a desktop session.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    CurrentUser,
    IsolatedExecutorSession,
}

/// State of the remote-view provider.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RemoteViewState {
    Stopped,
    Starting,
    Running,
}

/// Remote-view provider configuration.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct RemoteView {
    pub provider: String,
    pub state: RemoteViewState,
}

/// State of the desktop session lifecycle.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DesktopSessionState {
    Starting,
    Ready,
    Degraded,
    Stopped,
}

/// Identifies which third-party platform/account this desktop session
/// is dedicated to.
///
/// Mirrors the [`agent_browser_profiles::PlatformBinding`] shape on the
/// desktop side: an AMPA UI-automation adapter that drives iMessage,
/// Signal, KakaoTalk, WhatsApp Desktop, etc. needs to know which
/// platform account a given desktop session represents so it can pick
/// the right session for a per-account workflow.
///
/// Introduced by Computer-Use **M10**; see
/// `specs/Public/Computer-Use/Computer-Use.milestones.org` § M10 and
/// `specs/Public/Automation-Session-Lifecycle.md`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DesktopPlatformBinding {
    /// Platform key, e.g. `"imessage"`, `"signal"`, `"kakaotalk"`,
    /// `"whatsapp"`.
    pub platform: String,
    /// Stable account identifier within the platform (handle, phone
    /// number, DID, ...).
    pub account_identifier: String,
    /// Optional human-readable display name for inbox / UI surfaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

/// Stable identity hints persisted across desktop session re-creation.
///
/// The desktop counterpart to
/// [`agent_browser_profiles::Fingerprint`] — narrower because the
/// desktop substrate already pins user-agent / viewport / scale-factor
/// via the underlying OS account. The fields kept here are the ones
/// AMPA UI-automation adapters need to re-establish a consistent
/// per-account identity when the session is destroyed and recreated:
/// locale, IANA timezone, and an optional stable hostname suffix.
///
/// Introduced by Computer-Use **M10**.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DesktopFingerprint {
    /// Locale (BCP-47), e.g. `"en-US"`.
    pub locale: String,
    /// IANA timezone identifier, e.g. `"Europe/Berlin"`.
    pub timezone: String,
    /// Stable hostname suffix used by the desktop session — distinguishes
    /// otherwise-identical executor-owned OS accounts (`agent-harbor-3`
    /// vs `agent-harbor-4`).  Optional because not every host pins a
    /// suffix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname_suffix: Option<String>,
}

/// The normative DesktopSession contract.
///
/// Invariants:
/// - Remote-view attach/detach and Appium restarts MUST preserve `session_id`.
/// - Destroying and recreating the session MUST create a new `session_id`.
///
/// **Computer-Use M10** adds the optional `platform_account`,
/// `platform_bindings`, and `fingerprint` fields. They are backward
/// compatible: pre-M10 metadata that omits them parses cleanly and
/// the fields default to `None` / empty vec.  See
/// `specs/Public/Computer-Use/Computer-Use.milestones.org` § M10.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DesktopSession {
    pub session_id: String,
    pub host_id: String,
    pub execution_mode: ExecutionMode,
    pub owner_account: String,
    pub display_handle: String,
    pub accessibility_handle: String,
    pub appium_endpoint: String,
    pub remote_view: RemoteView,
    pub artifacts_dir: String,
    pub state: DesktopSessionState,

    // --- M10 additions (backward compatible) ---
    /// Opaque identifier of the local OS account hosting the session
    /// (e.g. `agent-harbor-3` on macOS, `AHAgent$` on Windows).
    /// Distinct from [`Self::owner_account`] (the high-level AH owner)
    /// because executors that pool OS accounts need to surface which
    /// concrete account the session is bound to without exposing the
    /// pool's internal layout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform_account: Option<String>,
    /// Third-party platform accounts this desktop session is dedicated
    /// to.  Mirrors `metadata.json` v2 `platformBindings` from the
    /// Agent Browser Profiles schema so AMPA UI-automation adapters can
    /// pick a session by (platform, account_identifier).
    ///
    /// Defaults to empty; pre-M10 sessions deserialize cleanly.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub platform_bindings: Vec<DesktopPlatformBinding>,
    /// Stable identity hints persisted across desktop session
    /// re-creation.  Optional because not every session needs to pin
    /// these (containerized sessions can rely on the OS default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<DesktopFingerprint>,
}

impl DesktopSession {
    /// Validate that required fields are non-empty.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();

        if self.session_id.is_empty() {
            errors.push("session_id must not be empty".to_string());
        }
        if self.host_id.is_empty() {
            errors.push("host_id must not be empty".to_string());
        }
        if self.owner_account.is_empty() {
            errors.push("owner_account must not be empty".to_string());
        }
        if self.display_handle.is_empty() {
            errors.push("display_handle must not be empty".to_string());
        }
        if self.accessibility_handle.is_empty() {
            errors.push("accessibility_handle must not be empty".to_string());
        }
        if self.appium_endpoint.is_empty() {
            errors.push("appium_endpoint must not be empty".to_string());
        }
        if self.remote_view.provider.is_empty() {
            errors.push("remote_view.provider must not be empty".to_string());
        }
        if self.artifacts_dir.is_empty() {
            errors.push("artifacts_dir must not be empty".to_string());
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_with_desktop_schema_validates() {
        // Test valid session
        let valid_json = r#"{
            "sessionId": "sess-001",
            "hostId": "local",
            "executionMode": "current_user",
            "ownerAccount": "agent-harbor",
            "displayHandle": "wayland-agent-1",
            "accessibilityHandle": "unix:path=/tmp/at-spi-bus",
            "appiumEndpoint": "http://127.0.0.1:4723",
            "remoteView": { "provider": "rustdesk", "state": "stopped" },
            "artifactsDir": "/tmp/ah-artifacts/sess-001",
            "state": "ready"
        }"#;
        let session: DesktopSession = serde_json::from_str(valid_json).unwrap();
        assert_eq!(session.session_id, "sess-001");
        assert_eq!(session.execution_mode, ExecutionMode::CurrentUser);
        assert_eq!(session.state, DesktopSessionState::Ready);
        assert!(session.validate().is_ok());

        // Test isolated_executor_session mode
        let isolated_json = r#"{
            "sessionId": "sess-002",
            "hostId": "executor-01",
            "executionMode": "isolated_executor_session",
            "ownerAccount": "agent-harbor",
            "displayHandle": ":1",
            "accessibilityHandle": "session-2",
            "appiumEndpoint": "http://127.0.0.1:4724",
            "remoteView": { "provider": "rustdesk", "state": "running" },
            "artifactsDir": "/tmp/ah-artifacts/sess-002",
            "state": "starting"
        }"#;
        let session: DesktopSession = serde_json::from_str(isolated_json).unwrap();
        assert_eq!(
            session.execution_mode,
            ExecutionMode::IsolatedExecutorSession
        );

        // Test invalid: missing required field
        let missing_field = r#"{
            "sessionId": "sess-003",
            "hostId": "local"
        }"#;
        assert!(serde_json::from_str::<DesktopSession>(missing_field).is_err());

        // Test invalid: bad execution mode
        let bad_mode = r#"{
            "sessionId": "sess-004",
            "hostId": "local",
            "executionMode": "invalid_mode",
            "ownerAccount": "user",
            "displayHandle": ":0",
            "accessibilityHandle": "bus",
            "appiumEndpoint": "http://127.0.0.1:4723",
            "remoteView": { "provider": "rustdesk", "state": "stopped" },
            "artifactsDir": "/tmp",
            "state": "ready"
        }"#;
        assert!(serde_json::from_str::<DesktopSession>(bad_mode).is_err());

        // Test invalid: bad state
        let bad_state = r#"{
            "sessionId": "sess-005",
            "hostId": "local",
            "executionMode": "current_user",
            "ownerAccount": "user",
            "displayHandle": ":0",
            "accessibilityHandle": "bus",
            "appiumEndpoint": "http://127.0.0.1:4723",
            "remoteView": { "provider": "rustdesk", "state": "stopped" },
            "artifactsDir": "/tmp",
            "state": "invalid"
        }"#;
        assert!(serde_json::from_str::<DesktopSession>(bad_state).is_err());

        // Test round-trip serialization preserves sessionId
        let session: DesktopSession = serde_json::from_str(valid_json).unwrap();
        let re_serialized = serde_json::to_string(&session).unwrap();
        let re_deserialized: DesktopSession = serde_json::from_str(&re_serialized).unwrap();
        assert_eq!(session.session_id, re_deserialized.session_id);
    }

    // Test that remote_view state changes preserve session_id
    #[test]
    fn test_remote_view_change_preserves_session_id() {
        let mut session = DesktopSession {
            session_id: "stable-id".to_string(),
            host_id: "local".to_string(),
            execution_mode: ExecutionMode::CurrentUser,
            owner_account: "agent-harbor".to_string(),
            display_handle: "wayland-1".to_string(),
            accessibility_handle: "bus-1".to_string(),
            appium_endpoint: "http://127.0.0.1:4723".to_string(),
            remote_view: RemoteView {
                provider: "rustdesk".to_string(),
                state: RemoteViewState::Stopped,
            },
            artifacts_dir: "/tmp/artifacts".to_string(),
            state: DesktopSessionState::Ready,
            platform_account: None,
            platform_bindings: Vec::new(),
            fingerprint: None,
        };

        let original_id = session.session_id.clone();

        // Simulate remote-view attach
        session.remote_view.state = RemoteViewState::Running;
        assert_eq!(session.session_id, original_id);

        // Simulate remote-view detach
        session.remote_view.state = RemoteViewState::Stopped;
        assert_eq!(session.session_id, original_id);
    }

    #[test]
    fn test_validate_rejects_empty_fields() {
        let session = DesktopSession {
            session_id: "".to_string(),
            host_id: "".to_string(),
            execution_mode: ExecutionMode::CurrentUser,
            owner_account: "".to_string(),
            display_handle: "".to_string(),
            accessibility_handle: "".to_string(),
            appium_endpoint: "".to_string(),
            remote_view: RemoteView {
                provider: "".to_string(),
                state: RemoteViewState::Stopped,
            },
            artifacts_dir: "".to_string(),
            state: DesktopSessionState::Ready,
            platform_account: None,
            platform_bindings: Vec::new(),
            fingerprint: None,
        };

        let errors = session.validate().unwrap_err();
        assert_eq!(errors.len(), 8);
    }

    // --- M10 tests ---

    fn sample_full_session() -> DesktopSession {
        DesktopSession {
            session_id: "sess-m10-001".to_string(),
            host_id: "executor-7".to_string(),
            execution_mode: ExecutionMode::IsolatedExecutorSession,
            owner_account: "agent-harbor".to_string(),
            display_handle: ":3".to_string(),
            accessibility_handle: "session-3".to_string(),
            appium_endpoint: "http://127.0.0.1:4730".to_string(),
            remote_view: RemoteView {
                provider: "rustdesk".to_string(),
                state: RemoteViewState::Running,
            },
            artifacts_dir: "/var/lib/ah/artifacts/sess-m10-001".to_string(),
            state: DesktopSessionState::Ready,
            platform_account: Some("agent-harbor-3".to_string()),
            platform_bindings: vec![
                DesktopPlatformBinding {
                    platform: "imessage".to_string(),
                    account_identifier: "+15551234567".to_string(),
                    display_name: Some("Sales Account".to_string()),
                },
                DesktopPlatformBinding {
                    platform: "signal".to_string(),
                    account_identifier: "+15557654321".to_string(),
                    display_name: None,
                },
            ],
            fingerprint: Some(DesktopFingerprint {
                locale: "en-US".to_string(),
                timezone: "America/Los_Angeles".to_string(),
                hostname_suffix: Some("ah-mac-3".to_string()),
            }),
        }
    }

    /// `desktop_session_metadata_serde_round_trip` (M10 verification):
    /// a fully-populated `DesktopSession` carrying all the new M10 fields
    /// JSON-round-trips with every field preserved, exercising the
    /// `#[serde(default, skip_serializing_if = ...)]` wiring on
    /// `platform_account` / `platform_bindings` / `fingerprint`.
    #[test]
    fn desktop_session_metadata_serde_round_trip() {
        let original = sample_full_session();
        let json = serde_json::to_string(&original).expect("serialize");
        let round_tripped: DesktopSession =
            serde_json::from_str(&json).expect("deserialize round-trip");
        assert_eq!(original, round_tripped);

        // Verify the wire format uses camelCase for the new fields.
        assert!(json.contains("\"platformAccount\":\"agent-harbor-3\""));
        assert!(json.contains("\"platformBindings\""));
        assert!(json.contains("\"accountIdentifier\":\"+15551234567\""));
        assert!(json.contains("\"displayName\":\"Sales Account\""));
        assert!(json.contains("\"fingerprint\""));
        assert!(json.contains("\"timezone\":\"America/Los_Angeles\""));
        assert!(json.contains("\"hostnameSuffix\":\"ah-mac-3\""));
    }

    /// `desktop_session_metadata_backward_compat` (M10 verification):
    /// pre-M10 metadata (no `platformAccount` / `platformBindings` /
    /// `fingerprint` keys) parses successfully with the new fields
    /// defaulted to `None` / empty.
    #[test]
    fn desktop_session_metadata_backward_compat() {
        let pre_m10_json = r#"{
            "sessionId": "sess-legacy-001",
            "hostId": "local",
            "executionMode": "current_user",
            "ownerAccount": "agent-harbor",
            "displayHandle": "wayland-1",
            "accessibilityHandle": "unix:path=/tmp/at-spi-bus",
            "appiumEndpoint": "http://127.0.0.1:4723",
            "remoteView": { "provider": "rustdesk", "state": "stopped" },
            "artifactsDir": "/tmp/ah-artifacts/sess-legacy-001",
            "state": "ready"
        }"#;
        let session: DesktopSession =
            serde_json::from_str(pre_m10_json).expect("pre-M10 metadata still parses");
        assert_eq!(session.session_id, "sess-legacy-001");
        // M10 fields default cleanly.
        assert_eq!(session.platform_account, None);
        assert!(session.platform_bindings.is_empty());
        assert_eq!(session.fingerprint, None);
        // Re-serialize: M10 fields are skipped when absent so the wire
        // shape stays minimal for pre-M10-style sessions.
        let json = serde_json::to_string(&session).expect("re-serialize");
        assert!(!json.contains("platformAccount"));
        assert!(!json.contains("platformBindings"));
        assert!(!json.contains("\"fingerprint\""));
    }

    /// `desktop_session_platform_binding_round_trip` (M10 verification):
    /// multiple `DesktopPlatformBinding` entries with mixed
    /// `display_name` populated/absent round-trip without losing
    /// ordering or per-entry detail.
    #[test]
    fn desktop_session_platform_binding_round_trip() {
        let bindings = vec![
            DesktopPlatformBinding {
                platform: "imessage".to_string(),
                account_identifier: "+15551234567".to_string(),
                display_name: Some("Primary".to_string()),
            },
            DesktopPlatformBinding {
                platform: "signal".to_string(),
                account_identifier: "+15557654321".to_string(),
                display_name: None,
            },
            DesktopPlatformBinding {
                platform: "kakaotalk".to_string(),
                account_identifier: "kakao-user-42".to_string(),
                display_name: Some("KakaoTalk EN".to_string()),
            },
        ];
        let json = serde_json::to_string(&bindings).expect("serialize");
        let round_tripped: Vec<DesktopPlatformBinding> =
            serde_json::from_str(&json).expect("deserialize");
        assert_eq!(bindings, round_tripped);
        assert_eq!(round_tripped.len(), 3);
        // The empty display_name on the Signal entry is skipped on
        // serialization, so it shouldn't appear in the wire format.
        // Find the Signal entry in the JSON and confirm.
        assert!(json.contains("\"platform\":\"signal\""));
        assert!(!json.contains("\"displayName\":null"));
    }
}

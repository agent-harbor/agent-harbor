// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent-owned browser profile and login-continuation domain types.
//!
//! Defines the contract for per-session or per-agent-account browser profile
//! materialization (Chromium/Electron) and the login-continuation workflow
//! where a user authenticates through RustDesk and automation resumes.
//!
//! Key design decisions:
//! - Profiles are **agent-owned**: each agent account gets its own profile
//!   directory, eliminating cross-account browser-profile sharing.
//! - Login continuation is a state machine driven by RustDesk connection events.

use serde::{Deserialize, Serialize};

/// Browser engine supported for profile materialization.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum BrowserEngine {
    Chromium,
    Electron,
}

/// Lifecycle state of an agent-owned browser profile.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProfileState {
    /// Profile directory has been allocated but not yet initialised by the browser.
    Uninitialized,
    /// Profile directory is ready for use (browser has been launched at least once).
    Ready,
    /// A browser instance is currently using this profile.
    InUse,
    /// The browser has exited; the profile directory is on disk but not locked.
    Closed,
}

/// Agent-owned browser profile configuration.
///
/// Each profile is scoped to a single desktop session and OS account.
/// The `profile_dir` points to an absolute path that the browser should
/// use as its user-data directory.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgentBrowserProfile {
    /// Profile ID (unique within the session/account).
    pub profile_id: String,
    /// Desktop session this profile belongs to.
    pub session_id: String,
    /// OS account that owns the profile data.
    pub owner_account: String,
    /// Browser engine (chromium, electron).
    pub browser: BrowserEngine,
    /// Absolute path to the profile directory.
    pub profile_dir: String,
    /// Current lifecycle state.
    pub state: ProfileState,
}

impl AgentBrowserProfile {
    /// Validate that required fields are non-empty.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();

        if self.profile_id.is_empty() {
            errors.push("profile_id must not be empty".to_string());
        }
        if self.session_id.is_empty() {
            errors.push("session_id must not be empty".to_string());
        }
        if self.owner_account.is_empty() {
            errors.push("owner_account must not be empty".to_string());
        }
        if self.profile_dir.is_empty() {
            errors.push("profile_dir must not be empty".to_string());
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

/// Login-continuation workflow state.
///
/// The state machine progresses as follows:
///
/// ```text
/// WaitingForUser → UserConnected → UserDisconnected → Authenticated
///                                                   ↘ Failed
/// ```
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LoginContinuationState {
    /// Automation paused; waiting for user to connect via RustDesk.
    WaitingForUser,
    /// User has connected to the session.
    UserConnected,
    /// User has disconnected from the session.
    UserDisconnected,
    /// Login completed successfully; automation may resume.
    Authenticated,
    /// Login attempt failed.
    Failed,
}

/// Request to start a login-continuation workflow.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LoginContinuationRequest {
    /// Desktop session to perform login in.
    pub session_id: String,
    /// Browser profile to authenticate.
    pub profile_id: String,
    /// URL to navigate to for login.
    pub target_url: String,
}

/// Response from a login-continuation workflow step.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LoginContinuationResponse {
    /// Desktop session the login is happening in.
    pub session_id: String,
    /// Browser profile being authenticated.
    pub profile_id: String,
    /// Current state of the login workflow.
    pub state: LoginContinuationState,
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_agent_owned_profile_contract_schema_validates() {
        // Valid profile round-trips through JSON
        let valid_json = r#"{
            "profileId": "prof-001",
            "sessionId": "sess-001",
            "ownerAccount": "agent-harbor",
            "browser": "chromium",
            "profileDir": "/home/agent/.local/share/agent-browser-profiles/sess-001/chromium",
            "state": "ready"
        }"#;
        let profile: AgentBrowserProfile = serde_json::from_str(valid_json).unwrap();
        assert_eq!(profile.profile_id, "prof-001");
        assert_eq!(profile.browser, BrowserEngine::Chromium);
        assert_eq!(profile.state, ProfileState::Ready);
        assert!(profile.validate().is_ok());

        // Electron engine
        let electron_json = r#"{
            "profileId": "prof-002",
            "sessionId": "sess-002",
            "ownerAccount": "agent-harbor",
            "browser": "electron",
            "profileDir": "/tmp/electron-profile",
            "state": "uninitialized"
        }"#;
        let profile: AgentBrowserProfile = serde_json::from_str(electron_json).unwrap();
        assert_eq!(profile.browser, BrowserEngine::Electron);
        assert_eq!(profile.state, ProfileState::Uninitialized);

        // All states deserialize
        for (state_str, expected) in [
            ("uninitialized", ProfileState::Uninitialized),
            ("ready", ProfileState::Ready),
            ("in_use", ProfileState::InUse),
            ("closed", ProfileState::Closed),
        ] {
            let json = format!(
                r#"{{
                    "profileId": "p", "sessionId": "s", "ownerAccount": "o",
                    "browser": "chromium", "profileDir": "/tmp", "state": "{state_str}"
                }}"#,
            );
            let p: AgentBrowserProfile = serde_json::from_str(&json).unwrap();
            assert_eq!(p.state, expected, "state '{state_str}' mismatch");
        }

        // Invalid browser engine is rejected
        let bad_browser = r#"{
            "profileId": "p", "sessionId": "s", "ownerAccount": "o",
            "browser": "safari", "profileDir": "/tmp", "state": "ready"
        }"#;
        assert!(serde_json::from_str::<AgentBrowserProfile>(bad_browser).is_err());

        // Missing required field is rejected
        let missing = r#"{ "profileId": "p" }"#;
        assert!(serde_json::from_str::<AgentBrowserProfile>(missing).is_err());

        // Round-trip serialization
        let profile: AgentBrowserProfile = serde_json::from_str(valid_json).unwrap();
        let re = serde_json::to_string(&profile).unwrap();
        let back: AgentBrowserProfile = serde_json::from_str(&re).unwrap();
        assert_eq!(profile, back);

        // Validate rejects empty fields
        let empty = AgentBrowserProfile {
            profile_id: String::new(),
            session_id: String::new(),
            owner_account: String::new(),
            browser: BrowserEngine::Chromium,
            profile_dir: String::new(),
            state: ProfileState::Uninitialized,
        };
        let errors = empty.validate().unwrap_err();
        assert_eq!(errors.len(), 4);
    }

    #[test]
    fn test_login_continuation_schema() {
        // Request round-trips
        let req_json = r#"{
            "sessionId": "sess-001",
            "profileId": "prof-001",
            "targetUrl": "https://example.com/login"
        }"#;
        let req: LoginContinuationRequest = serde_json::from_str(req_json).unwrap();
        assert_eq!(req.target_url, "https://example.com/login");

        // Response with all states
        for (state_str, expected) in [
            ("waiting_for_user", LoginContinuationState::WaitingForUser),
            ("user_connected", LoginContinuationState::UserConnected),
            (
                "user_disconnected",
                LoginContinuationState::UserDisconnected,
            ),
            ("authenticated", LoginContinuationState::Authenticated),
            ("failed", LoginContinuationState::Failed),
        ] {
            let json =
                format!(r#"{{ "sessionId": "s", "profileId": "p", "state": "{state_str}" }}"#);
            let resp: LoginContinuationResponse = serde_json::from_str(&json).unwrap();
            assert_eq!(resp.state, expected, "state '{state_str}' mismatch");
        }

        // Round-trip
        let resp = LoginContinuationResponse {
            session_id: "s1".to_string(),
            profile_id: "p1".to_string(),
            state: LoginContinuationState::Authenticated,
        };
        let json = serde_json::to_string(&resp).unwrap();
        let back: LoginContinuationResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(resp, back);
    }
}

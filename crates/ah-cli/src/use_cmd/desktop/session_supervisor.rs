// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session supervisor for desktop automation sessions.
//!
//! Manages the lifecycle of [`DesktopSession`] objects on Linux.
//! Key responsibilities:
//! - Create new sessions with stable UUIDv4 session IDs
//! - Track active sessions and their state transitions
//! - Handle Appium crash recovery without changing session identity
//! - Manage state transitions: Starting → Ready → Degraded → Stopped
//!
//! Invariants:
//! - Remote-view attach/detach and Appium restarts MUST preserve `session_id`.
//! - Destroying and recreating the session MUST create a new `session_id`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ah_domain_types::desktop_session::*;
use uuid::Uuid;

/// Parameters for creating a new desktop session.
pub struct CreateSessionParams {
    pub host_id: String,
    pub mode: ExecutionMode,
    pub owner: String,
    pub display: String,
    pub a11y: String,
    pub appium_ep: String,
    pub artifacts: String,
}

/// A managed session wrapping a [`DesktopSession`] with process tracking.
struct ManagedSession {
    session: DesktopSession,
    appium_pid: Option<u32>,
}

/// Manages the lifecycle of desktop automation sessions.
///
/// Thread-safe: all methods acquire an internal lock.
pub struct SessionSupervisor {
    sessions: Arc<Mutex<HashMap<String, ManagedSession>>>,
}

impl SessionSupervisor {
    /// Create a new, empty supervisor.
    pub fn new() -> Self {
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Create a new desktop session. Returns the stable sessionId (UUIDv4).
    ///
    /// The session starts in [`DesktopSessionState::Starting`] with
    /// remote-view stopped.
    pub fn create_session(&self, params: CreateSessionParams) -> String {
        let session_id = Uuid::new_v4().to_string();

        let session = DesktopSession {
            session_id: session_id.clone(),
            host_id: params.host_id,
            execution_mode: params.mode,
            owner_account: params.owner,
            display_handle: params.display,
            accessibility_handle: params.a11y,
            appium_endpoint: params.appium_ep,
            remote_view: RemoteView {
                provider: "rustdesk".to_string(),
                state: RemoteViewState::Stopped,
            },
            artifacts_dir: params.artifacts,
            state: DesktopSessionState::Starting,
            // M10: optional metadata, populated lazily via `ah desktop
            // session bind` / direct callers; defaults preserve
            // backward compatibility with pre-M10 supervisors.
            platform_account: None,
            platform_bindings: Vec::new(),
            fingerprint: None,
        };

        let managed = ManagedSession {
            session,
            appium_pid: None,
        };

        self.sessions
            .lock()
            .expect("session lock poisoned")
            .insert(session_id.clone(), managed);

        session_id
    }

    /// Get a snapshot of a session by ID.
    pub fn get_session(&self, session_id: &str) -> Option<DesktopSession> {
        self.sessions
            .lock()
            .expect("session lock poisoned")
            .get(session_id)
            .map(|m| m.session.clone())
    }

    /// Update the lifecycle state of a session. Returns `true` if the session
    /// exists and was updated.
    pub fn set_state(&self, session_id: &str, state: DesktopSessionState) -> bool {
        let mut guard = self.sessions.lock().expect("session lock poisoned");
        if let Some(managed) = guard.get_mut(session_id) {
            managed.session.state = state;
            true
        } else {
            false
        }
    }

    /// Update the remote-view state. The `session_id` MUST remain unchanged.
    /// Returns `true` if the session exists and was updated.
    pub fn set_remote_view_state(&self, session_id: &str, state: RemoteViewState) -> bool {
        let mut guard = self.sessions.lock().expect("session lock poisoned");
        if let Some(managed) = guard.get_mut(session_id) {
            managed.session.remote_view.state = state;
            true
        } else {
            false
        }
    }

    /// Record the Appium process ID for a session.
    /// Returns `true` if the session exists.
    pub fn set_appium_pid(&self, session_id: &str, pid: u32) -> bool {
        let mut guard = self.sessions.lock().expect("session lock poisoned");
        if let Some(managed) = guard.get_mut(session_id) {
            managed.appium_pid = Some(pid);
            true
        } else {
            false
        }
    }

    /// Handle Appium crash recovery for a session.
    ///
    /// Transitions the session through Degraded and back to Ready, updating
    /// the Appium endpoint. The `session_id` MUST remain unchanged.
    ///
    /// Returns `true` if the session exists and recovery succeeded.
    pub fn handle_appium_restart(&self, session_id: &str, new_appium_endpoint: &str) -> bool {
        let mut guard = self.sessions.lock().expect("session lock poisoned");
        if let Some(managed) = guard.get_mut(session_id) {
            // Mark degraded during restart
            managed.session.state = DesktopSessionState::Degraded;
            // Update the endpoint to the restarted Appium instance
            managed.session.appium_endpoint = new_appium_endpoint.to_string();
            // Clear old PID (the new one can be set via set_appium_pid)
            managed.appium_pid = None;
            // Recovery complete — back to ready
            managed.session.state = DesktopSessionState::Ready;
            true
        } else {
            false
        }
    }

    /// Set the optional `platform_account` (M10) on a session.
    /// Returns `true` if the session exists.
    pub fn set_platform_account(&self, session_id: &str, platform_account: Option<String>) -> bool {
        let mut guard = self.sessions.lock().expect("session lock poisoned");
        if let Some(managed) = guard.get_mut(session_id) {
            managed.session.platform_account = platform_account;
            true
        } else {
            false
        }
    }

    /// Append a [`DesktopPlatformBinding`] (M10) to the session's
    /// `platform_bindings` list. Returns `true` if the session exists.
    ///
    /// Bindings are appended (not deduplicated) so the supervisor
    /// preserves the binding-call ordering for callers that need a
    /// per-session "primary first" convention.
    pub fn add_platform_binding(&self, session_id: &str, binding: DesktopPlatformBinding) -> bool {
        let mut guard = self.sessions.lock().expect("session lock poisoned");
        if let Some(managed) = guard.get_mut(session_id) {
            managed.session.platform_bindings.push(binding);
            true
        } else {
            false
        }
    }

    /// Set the optional [`DesktopFingerprint`] (M10) on a session.
    /// Returns `true` if the session exists.
    pub fn set_fingerprint(
        &self,
        session_id: &str,
        fingerprint: Option<DesktopFingerprint>,
    ) -> bool {
        let mut guard = self.sessions.lock().expect("session lock poisoned");
        if let Some(managed) = guard.get_mut(session_id) {
            managed.session.fingerprint = fingerprint;
            true
        } else {
            false
        }
    }

    /// Stop and remove a session. Returns `true` if the session existed.
    pub fn stop_session(&self, session_id: &str) -> bool {
        let mut guard = self.sessions.lock().expect("session lock poisoned");
        if let Some(mut managed) = guard.remove(session_id) {
            managed.session.state = DesktopSessionState::Stopped;
            true
        } else {
            false
        }
    }

    /// Return the number of active sessions.
    pub fn session_count(&self) -> usize {
        self.sessions.lock().expect("session lock poisoned").len()
    }
}

impl Default for SessionSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_params() -> CreateSessionParams {
        CreateSessionParams {
            host_id: "local".to_string(),
            mode: ExecutionMode::CurrentUser,
            owner: "agent-harbor".to_string(),
            display: "wayland-agent-1".to_string(),
            a11y: "unix:path=/tmp/at-spi-bus".to_string(),
            appium_ep: "http://127.0.0.1:4723".to_string(),
            artifacts: "/tmp/ah-artifacts".to_string(),
        }
    }

    fn make_supervisor_with_session() -> (SessionSupervisor, String) {
        let sup = SessionSupervisor::new();
        let id = sup.create_session(default_params());
        (sup, id)
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_create_session_generates_uuid() {
        let (sup, id) = make_supervisor_with_session();

        // Must be a valid UUID
        assert!(
            Uuid::parse_str(&id).is_ok(),
            "session_id should be a valid UUID"
        );

        // Session should exist and be in Starting state
        let session = sup.get_session(&id).expect("session should exist");
        assert_eq!(session.session_id, id);
        assert_eq!(session.state, DesktopSessionState::Starting);
        assert_eq!(session.remote_view.state, RemoteViewState::Stopped);
        assert!(session.validate().is_ok());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_state_transitions() {
        let (sup, id) = make_supervisor_with_session();

        // Starting -> Ready
        assert!(sup.set_state(&id, DesktopSessionState::Ready));
        let s = sup.get_session(&id).unwrap();
        assert_eq!(s.state, DesktopSessionState::Ready);
        assert_eq!(s.session_id, id, "session_id must not change");

        // Ready -> Degraded
        assert!(sup.set_state(&id, DesktopSessionState::Degraded));
        let s = sup.get_session(&id).unwrap();
        assert_eq!(s.state, DesktopSessionState::Degraded);
        assert_eq!(s.session_id, id, "session_id must not change");

        // Degraded -> Ready
        assert!(sup.set_state(&id, DesktopSessionState::Ready));
        let s = sup.get_session(&id).unwrap();
        assert_eq!(s.state, DesktopSessionState::Ready);
        assert_eq!(s.session_id, id, "session_id must not change");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_set_state_on_missing_session_returns_false() {
        let sup = SessionSupervisor::new();
        assert!(!sup.set_state("nonexistent", DesktopSessionState::Ready));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_remote_view_state_preserves_session_id() {
        let (sup, id) = make_supervisor_with_session();
        let original_id = id.clone();

        // Attach remote view
        assert!(sup.set_remote_view_state(&id, RemoteViewState::Starting));
        let s = sup.get_session(&id).unwrap();
        assert_eq!(s.remote_view.state, RemoteViewState::Starting);
        assert_eq!(s.session_id, original_id);

        // Running
        assert!(sup.set_remote_view_state(&id, RemoteViewState::Running));
        let s = sup.get_session(&id).unwrap();
        assert_eq!(s.remote_view.state, RemoteViewState::Running);
        assert_eq!(s.session_id, original_id);

        // Detach
        assert!(sup.set_remote_view_state(&id, RemoteViewState::Stopped));
        let s = sup.get_session(&id).unwrap();
        assert_eq!(s.remote_view.state, RemoteViewState::Stopped);
        assert_eq!(s.session_id, original_id);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_appium_pid_tracking() {
        let (sup, id) = make_supervisor_with_session();
        assert!(sup.set_appium_pid(&id, 12345));
        assert!(!sup.set_appium_pid("nonexistent", 99));
    }

    /// Core M1.a2 test: session identity survives Appium restart.
    #[test]
    #[serial_test::parallel(env)]
    fn e2e_linux_session_identity_survives_appium_restart() {
        let sup = SessionSupervisor::new();

        // 1. Create a session and record its sessionId
        let session_id = sup.create_session(CreateSessionParams {
            artifacts: "/tmp/ah-artifacts/test".to_string(),
            ..default_params()
        });
        let original_id = session_id.clone();

        // Move to Ready (normal operation)
        sup.set_state(&session_id, DesktopSessionState::Ready);
        sup.set_appium_pid(&session_id, 42000);

        // Verify initial state
        let s = sup.get_session(&session_id).unwrap();
        assert_eq!(s.state, DesktopSessionState::Ready);
        assert_eq!(s.session_id, original_id);

        // 2. Simulate Appium crash: supervisor handles restart
        let recovered = sup.handle_appium_restart(
            &session_id,
            "http://127.0.0.1:4724", // new port after restart
        );
        assert!(recovered, "handle_appium_restart should succeed");

        // 3. Assert sessionId is unchanged
        let s = sup.get_session(&session_id).unwrap();
        assert_eq!(
            s.session_id, original_id,
            "sessionId MUST survive Appium restart"
        );

        // 4. Assert session is back to Ready with updated endpoint
        assert_eq!(s.state, DesktopSessionState::Ready);
        assert_eq!(s.appium_endpoint, "http://127.0.0.1:4724");

        // 5. Session still validates (simulates "tree query succeeds")
        assert!(
            s.validate().is_ok(),
            "session should still be valid after Appium restart"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_stop_session_removes_it() {
        let (sup, id) = make_supervisor_with_session();
        assert_eq!(sup.session_count(), 1);

        assert!(sup.stop_session(&id));
        assert_eq!(sup.session_count(), 0);

        // Session no longer accessible
        assert!(sup.get_session(&id).is_none());

        // Stopping again returns false
        assert!(!sup.stop_session(&id));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_recreated_session_gets_new_id() {
        let (sup, id1) = make_supervisor_with_session();
        sup.stop_session(&id1);

        // Create a new session — must get a different ID
        let id2 = sup.create_session(default_params());

        assert_ne!(id1, id2, "recreated session MUST have a new sessionId");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_multiple_sessions() {
        let sup = SessionSupervisor::new();

        let id1 = sup.create_session(CreateSessionParams {
            host_id: "host-1".to_string(),
            owner: "owner-1".to_string(),
            display: ":0".to_string(),
            a11y: "bus-1".to_string(),
            artifacts: "/tmp/a".to_string(),
            ..default_params()
        });
        let id2 = sup.create_session(CreateSessionParams {
            host_id: "host-2".to_string(),
            mode: ExecutionMode::IsolatedExecutorSession,
            owner: "owner-2".to_string(),
            display: ":1".to_string(),
            a11y: "bus-2".to_string(),
            appium_ep: "http://127.0.0.1:4724".to_string(),
            artifacts: "/tmp/b".to_string(),
        });

        assert_ne!(id1, id2);
        assert_eq!(sup.session_count(), 2);

        // Operations on one session don't affect the other
        sup.set_state(&id1, DesktopSessionState::Ready);
        let s2 = sup.get_session(&id2).unwrap();
        assert_eq!(s2.state, DesktopSessionState::Starting);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_handle_appium_restart_on_missing_session() {
        let sup = SessionSupervisor::new();
        assert!(
            !sup.handle_appium_restart("nonexistent", "http://127.0.0.1:4723"),
            "should return false for missing session"
        );
    }

    /// `test_desktop_session_bind_metadata` (M10 verification): the
    /// `bind` API populates `platform_bindings`; subsequent `show`
    /// returns the bound platform; pre-bind sessions (no bindings)
    /// load cleanly with an empty list — exercising the backward-
    /// compatibility default for the new field.
    #[test]
    #[serial_test::parallel(env)]
    fn test_desktop_session_bind_metadata() {
        let (sup, id) = make_supervisor_with_session();

        // Pre-bind: sessions load with an empty binding list (back-compat default).
        let s0 = sup.get_session(&id).expect("session exists");
        assert!(s0.platform_bindings.is_empty());
        assert_eq!(s0.platform_account, None);
        assert_eq!(s0.fingerprint, None);

        // Bind: platform_account + a single platform binding.
        assert!(sup.set_platform_account(&id, Some("agent-harbor-3".to_string())));
        assert!(sup.add_platform_binding(
            &id,
            DesktopPlatformBinding {
                platform: "imessage".to_string(),
                account_identifier: "+15551234567".to_string(),
                display_name: Some("Sales".to_string()),
            }
        ));

        // Show: bound metadata round-trips through `get_session`.
        let s1 = sup.get_session(&id).expect("session exists");
        assert_eq!(s1.platform_account.as_deref(), Some("agent-harbor-3"));
        assert_eq!(s1.platform_bindings.len(), 1);
        assert_eq!(s1.platform_bindings[0].platform, "imessage");
        assert_eq!(s1.platform_bindings[0].account_identifier, "+15551234567");

        // Additional bind: appends a second binding (multi-account
        // session is supported).
        assert!(sup.add_platform_binding(
            &id,
            DesktopPlatformBinding {
                platform: "signal".to_string(),
                account_identifier: "+15557654321".to_string(),
                display_name: None,
            }
        ));
        let s2 = sup.get_session(&id).expect("session exists");
        assert_eq!(s2.platform_bindings.len(), 2);
        assert_eq!(s2.platform_bindings[1].platform, "signal");

        // Fingerprint: set + read.
        assert!(sup.set_fingerprint(
            &id,
            Some(DesktopFingerprint {
                locale: "en-US".to_string(),
                timezone: "America/Los_Angeles".to_string(),
                hostname_suffix: Some("ah-mac-3".to_string()),
            })
        ));
        let s3 = sup.get_session(&id).expect("session exists");
        let fp = s3.fingerprint.expect("fingerprint set");
        assert_eq!(fp.locale, "en-US");
        assert_eq!(fp.timezone, "America/Los_Angeles");
        assert_eq!(fp.hostname_suffix.as_deref(), Some("ah-mac-3"));

        // Calls against an unknown session id return false (no panic
        // on the lock).
        assert!(!sup.set_platform_account("nonexistent", Some("x".to_string())));
        assert!(!sup.add_platform_binding(
            "nonexistent",
            DesktopPlatformBinding {
                platform: "x".to_string(),
                account_identifier: "y".to_string(),
                display_name: None,
            }
        ));
        assert!(!sup.set_fingerprint("nonexistent", None));
    }
}

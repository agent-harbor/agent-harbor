// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-session Appium process manager.
//!
//! Each [`DesktopSession`] gets its own Appium instance bound to that
//! session's display and accessibility handles. If the Appium process
//! crashes, the manager detects the failure, restarts the process, and
//! re-binds it to the same session — preserving the session identity.
//!
//! Actual process launch is deferred to M2.a1; this module provides the
//! contract, state management, and crash-recovery logic.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Configuration for a session-scoped Appium instance.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppiumConfig {
    /// Session this Appium instance is bound to.
    pub session_id: String,
    /// Port to listen on.
    pub port: u16,
    /// Platform driver to use.
    pub driver: AppiumDriver,
    /// Display/session handle to bind to.
    pub display_handle: String,
    /// Accessibility bus/handle to bind to.
    pub accessibility_handle: String,
}

/// Appium platform driver.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AppiumDriver {
    /// Linux: KDE selenium-webdriver-at-spi.
    LinuxAtSpi,
    /// macOS: Appium mac2 driver.
    MacosMac2,
    /// Windows: NovaWindows driver (default).
    WindowsNova,
    /// Windows: Legacy Appium Windows Driver (optional).
    WindowsLegacy,
}

/// State of an Appium process.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AppiumProcessState {
    Starting,
    Running,
    Crashed,
    Stopped,
}

/// Status of a session-scoped Appium instance.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppiumStatus {
    pub session_id: String,
    pub state: AppiumProcessState,
    pub endpoint: String,
    pub pid: Option<u32>,
    pub restart_count: u32,
}

/// Internal bookkeeping for a single Appium instance.
struct AppiumInstance {
    config: AppiumConfig,
    state: AppiumProcessState,
    pid: Option<u32>,
    port: u16,
    restart_count: u32,
}

impl AppiumInstance {
    fn endpoint(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn status(&self) -> AppiumStatus {
        AppiumStatus {
            session_id: self.config.session_id.clone(),
            state: self.state.clone(),
            endpoint: self.endpoint(),
            pid: self.pid,
            restart_count: self.restart_count,
        }
    }
}

/// Manages session-scoped Appium processes.
///
/// Each [`DesktopSession`] gets its own Appium instance. If Appium crashes,
/// the manager detects the failure, restarts the process, and re-binds
/// it to the same session — preserving the session identity.
pub struct AppiumManager {
    instances: HashMap<String, AppiumInstance>,
}

impl AppiumManager {
    /// Create a new, empty manager.
    pub fn new() -> Self {
        Self {
            instances: HashMap::new(),
        }
    }

    /// Register a new Appium instance for a session.
    ///
    /// The instance starts in [`AppiumProcessState::Stopped`] until
    /// [`start`](Self::start) is called.
    pub fn register(&mut self, config: AppiumConfig) -> AppiumStatus {
        let port = config.port;
        let instance = AppiumInstance {
            config: config.clone(),
            state: AppiumProcessState::Stopped,
            pid: None,
            port,
            restart_count: 0,
        };
        let status = instance.status();
        self.instances.insert(config.session_id.clone(), instance);
        status
    }

    /// Start the Appium process for a session.
    ///
    /// Stub: actual process launch is deferred to M2.a1. This transitions
    /// the state from Stopped/Starting to Running and assigns a synthetic PID.
    pub fn start(&mut self, session_id: &str) -> Result<AppiumStatus, String> {
        let instance = self
            .instances
            .get_mut(session_id)
            .ok_or_else(|| format!("no Appium instance registered for session {session_id}"))?;

        match instance.state {
            AppiumProcessState::Stopped | AppiumProcessState::Starting => {}
            AppiumProcessState::Running => {
                return Err(format!(
                    "Appium for session {session_id} is already running"
                ));
            }
            AppiumProcessState::Crashed => {
                return Err(format!(
                    "Appium for session {session_id} has crashed; call recover() instead"
                ));
            }
        }

        instance.state = AppiumProcessState::Starting;
        // Stub: in M2.a1 we will actually spawn the process here.
        // For now, assign a synthetic PID and transition to Running.
        instance.pid = Some(synthetic_pid(session_id, instance.restart_count));
        instance.state = AppiumProcessState::Running;

        Ok(instance.status())
    }

    /// Check the health of an Appium instance.
    ///
    /// Returns `None` if the session is not registered.
    pub fn check_health(&self, session_id: &str) -> Option<AppiumProcessState> {
        self.instances.get(session_id).map(|i| i.state.clone())
    }

    /// Simulate a crash (for testing). Sets state to Crashed and clears PID.
    ///
    /// Returns `true` if the session existed and was running.
    pub fn simulate_crash(&mut self, session_id: &str) -> bool {
        if let Some(instance) = self.instances.get_mut(session_id) {
            if instance.state == AppiumProcessState::Running {
                instance.state = AppiumProcessState::Crashed;
                instance.pid = None;
                return true;
            }
        }
        false
    }

    /// Recover from a crash: restart Appium, preserve session binding.
    ///
    /// The session_id and port remain the same. The restart_count is
    /// incremented and a new synthetic PID is assigned.
    pub fn recover(&mut self, session_id: &str) -> Result<AppiumStatus, String> {
        let instance = self
            .instances
            .get_mut(session_id)
            .ok_or_else(|| format!("no Appium instance registered for session {session_id}"))?;

        if instance.state != AppiumProcessState::Crashed {
            return Err(format!(
                "Appium for session {session_id} is not in Crashed state (current: {:?})",
                instance.state
            ));
        }

        instance.restart_count += 1;
        instance.state = AppiumProcessState::Starting;
        // Stub: re-launch process in M2.a1.
        instance.pid = Some(synthetic_pid(session_id, instance.restart_count));
        instance.state = AppiumProcessState::Running;

        Ok(instance.status())
    }

    /// Stop an Appium instance.
    pub fn stop(&mut self, session_id: &str) -> Result<(), String> {
        let instance = self
            .instances
            .get_mut(session_id)
            .ok_or_else(|| format!("no Appium instance registered for session {session_id}"))?;

        instance.state = AppiumProcessState::Stopped;
        instance.pid = None;
        Ok(())
    }

    /// Get the current status of an Appium instance.
    pub fn status(&self, session_id: &str) -> Option<AppiumStatus> {
        self.instances.get(session_id).map(|i| i.status())
    }

    /// Remove an instance entirely (session destroyed).
    ///
    /// Returns `true` if the instance existed.
    pub fn remove(&mut self, session_id: &str) -> bool {
        self.instances.remove(session_id).is_some()
    }
}

impl Default for AppiumManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Generate a deterministic synthetic PID for testing.
///
/// In M2.a1 this will be replaced by real process PIDs.
fn synthetic_pid(session_id: &str, restart_count: u32) -> u32 {
    // Simple hash-based synthetic PID for deterministic testing.
    let mut h: u32 = 5381;
    for b in session_id.bytes() {
        h = h.wrapping_mul(33).wrapping_add(u32::from(b));
    }
    h.wrapping_add(restart_count).max(1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config(session_id: &str) -> AppiumConfig {
        AppiumConfig {
            session_id: session_id.to_string(),
            port: 4723,
            driver: AppiumDriver::LinuxAtSpi,
            display_handle: "wayland-agent-1".to_string(),
            accessibility_handle: "unix:path=/tmp/at-spi-bus".to_string(),
        }
    }

    #[test]
    fn test_register_and_start() {
        let mut mgr = AppiumManager::new();
        let status = mgr.register(test_config("sess-1"));
        assert_eq!(status.session_id, "sess-1");
        assert_eq!(status.state, AppiumProcessState::Stopped);
        assert_eq!(status.restart_count, 0);
        assert!(status.pid.is_none());

        let status = mgr.start("sess-1").expect("start should succeed");
        assert_eq!(status.state, AppiumProcessState::Running);
        assert!(status.pid.is_some());
        assert_eq!(status.restart_count, 0);
        assert_eq!(status.endpoint, "http://127.0.0.1:4723");
    }

    #[test]
    fn test_crash_detection() {
        let mut mgr = AppiumManager::new();
        mgr.register(test_config("sess-2"));
        mgr.start("sess-2").unwrap();

        assert_eq!(
            mgr.check_health("sess-2"),
            Some(AppiumProcessState::Running)
        );

        assert!(mgr.simulate_crash("sess-2"));

        assert_eq!(
            mgr.check_health("sess-2"),
            Some(AppiumProcessState::Crashed)
        );
    }

    #[test]
    fn test_recovery_preserves_session_id_and_increments_restart_count() {
        let mut mgr = AppiumManager::new();
        mgr.register(test_config("sess-3"));
        mgr.start("sess-3").unwrap();

        mgr.simulate_crash("sess-3");
        let status = mgr.recover("sess-3").expect("recover should succeed");

        assert_eq!(status.session_id, "sess-3", "session_id must be preserved");
        assert_eq!(status.state, AppiumProcessState::Running);
        assert_eq!(status.restart_count, 1);
        assert_eq!(
            status.endpoint, "http://127.0.0.1:4723",
            "port must be re-used"
        );
    }

    #[test]
    fn test_recovery_reuses_port() {
        let mut mgr = AppiumManager::new();
        mgr.register(AppiumConfig {
            port: 9999,
            ..test_config("sess-port")
        });
        mgr.start("sess-port").unwrap();
        mgr.simulate_crash("sess-port");

        let status = mgr.recover("sess-port").unwrap();
        assert_eq!(status.endpoint, "http://127.0.0.1:9999");
    }

    #[test]
    fn test_multiple_crashes_and_recoveries() {
        let mut mgr = AppiumManager::new();
        mgr.register(test_config("sess-multi"));
        mgr.start("sess-multi").unwrap();

        for expected_count in 1..=5 {
            assert!(mgr.simulate_crash("sess-multi"));
            let status = mgr.recover("sess-multi").unwrap();
            assert_eq!(status.restart_count, expected_count);
            assert_eq!(status.session_id, "sess-multi");
            assert_eq!(status.state, AppiumProcessState::Running);
        }
    }

    #[test]
    fn test_stop_and_remove() {
        let mut mgr = AppiumManager::new();
        mgr.register(test_config("sess-stop"));
        mgr.start("sess-stop").unwrap();

        mgr.stop("sess-stop").expect("stop should succeed");
        let status = mgr.status("sess-stop").unwrap();
        assert_eq!(status.state, AppiumProcessState::Stopped);
        assert!(status.pid.is_none());

        assert!(mgr.remove("sess-stop"));
        assert!(mgr.status("sess-stop").is_none());
        assert!(
            !mgr.remove("sess-stop"),
            "double-remove should return false"
        );
    }

    #[test]
    fn test_status_on_missing_session() {
        let mgr = AppiumManager::new();
        assert!(mgr.status("nonexistent").is_none());
        assert!(mgr.check_health("nonexistent").is_none());
    }

    #[test]
    fn test_start_already_running_is_error() {
        let mut mgr = AppiumManager::new();
        mgr.register(test_config("sess-dup"));
        mgr.start("sess-dup").unwrap();
        assert!(mgr.start("sess-dup").is_err());
    }

    #[test]
    fn test_recover_when_not_crashed_is_error() {
        let mut mgr = AppiumManager::new();
        mgr.register(test_config("sess-notcrashed"));
        mgr.start("sess-notcrashed").unwrap();
        assert!(mgr.recover("sess-notcrashed").is_err());
    }

    #[test]
    fn test_simulate_crash_on_non_running_returns_false() {
        let mut mgr = AppiumManager::new();
        mgr.register(test_config("sess-notstarted"));
        assert!(
            !mgr.simulate_crash("sess-notstarted"),
            "crash on stopped instance should return false"
        );
    }

    /// Core e2e-style test: create -> start -> read OK -> crash -> recover
    /// -> read OK again -> session_id unchanged.
    #[test]
    fn e2e_linux_appium_crash_recovery_preserves_session() {
        let mut mgr = AppiumManager::new();

        // 1. Register and start an Appium instance for a session.
        let session_id = "e2e-crash-recovery-session";
        mgr.register(test_config(session_id));
        let initial_status = mgr.start(session_id).expect("initial start should succeed");

        assert_eq!(initial_status.session_id, session_id);
        assert_eq!(initial_status.state, AppiumProcessState::Running);
        let original_pid = initial_status.pid;
        let original_endpoint = initial_status.endpoint.clone();

        // 2. Simulate a successful read (health check returns Running).
        assert_eq!(
            mgr.check_health(session_id),
            Some(AppiumProcessState::Running),
            "first read should succeed: Appium is running"
        );

        // 3. Kill the Appium process (simulate crash).
        assert!(
            mgr.simulate_crash(session_id),
            "simulate_crash should succeed on running instance"
        );
        assert_eq!(
            mgr.check_health(session_id),
            Some(AppiumProcessState::Crashed),
            "health check should report crashed"
        );

        // 4. The supervisor detects the crash and recovers.
        let recovered_status = mgr.recover(session_id).expect("recovery should succeed");

        // 5. Assert session_id is unchanged.
        assert_eq!(
            recovered_status.session_id, session_id,
            "sessionId MUST survive Appium crash and recovery"
        );

        // 6. Assert Appium is running again on the same endpoint.
        assert_eq!(recovered_status.state, AppiumProcessState::Running);
        assert_eq!(
            recovered_status.endpoint, original_endpoint,
            "endpoint must be preserved (same port)"
        );
        assert_eq!(recovered_status.restart_count, 1);

        // 7. New PID differs from the old one.
        assert_ne!(
            recovered_status.pid, original_pid,
            "new PID should differ from original"
        );

        // 8. Simulate a second successful read.
        assert_eq!(
            mgr.check_health(session_id),
            Some(AppiumProcessState::Running),
            "second read should succeed after recovery"
        );
    }

    #[test]
    fn test_appium_config_serde_roundtrip() {
        let config = test_config("serde-test");
        let json = serde_json::to_string(&config).unwrap();
        let deserialized: AppiumConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(config, deserialized);
    }

    #[test]
    fn test_appium_status_serde_roundtrip() {
        let status = AppiumStatus {
            session_id: "serde-status".to_string(),
            state: AppiumProcessState::Running,
            endpoint: "http://127.0.0.1:4723".to_string(),
            pid: Some(12345),
            restart_count: 2,
        };
        let json = serde_json::to_string(&status).unwrap();
        let deserialized: AppiumStatus = serde_json::from_str(&json).unwrap();
        assert_eq!(status, deserialized);
    }
}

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
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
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

/// Repo-relative lockfile that pins the Nix-materialized Appium runtime
/// (macOS and Linux). Consumed by `nix/package-sets/computer-use.nix`.
pub const NIX_APPIUM_LOCKFILE: &str = "nix/npm/appium/package-lock.json";

/// Repo-relative lockfile that pins the Windows Appium runtime, materialized
/// by `repro run setup-appium-windows`. Windows has no Nix, so the lockfile is
/// the shared artifact and only the materializer differs; see the
/// `setup-appium-windows` block in `repro.nim` for the full argument.
pub const WINDOWS_APPIUM_LOCKFILE: &str = "scripts/appium-windows/package-lock.json";

/// `package.json` beside [`WINDOWS_APPIUM_LOCKFILE`]. Its `agentHarbor` block
/// carries the Windows driver roles and the WinAppDriver identity that the
/// optional legacy driver bridges to.
pub const WINDOWS_APPIUM_MANIFEST: &str = "scripts/appium-windows/package.json";

impl AppiumDriver {
    /// The driver Agent Harbor selects on Windows unless a caller overrides it.
    ///
    /// NovaWindows rather than the older Appium Windows Driver because the
    /// latter is only a bridge to Microsoft's WinAppDriver, whose newest
    /// release is a 2021 prerelease and whose last non-prerelease ships an
    /// x86-only MSI — so on an ARM64 Windows guest it is not merely older, it
    /// is unshipped. See `specs/Computer-Use/Computer-Use.md` and the
    /// `setup-appium-windows` block in `repro.nim`.
    pub const fn default_for_windows() -> Self {
        Self::WindowsNova
    }

    /// npm package that provides this driver, for the drivers that are npm
    /// Appium extensions.
    ///
    /// [`Self::LinuxAtSpi`] has none on purpose: KDE's
    /// `selenium-webdriver-at-spi` is not an Appium extension package, it is a
    /// separate WebDriver server built from source by
    /// `nix/package-sets/computer-use.nix`.
    pub const fn npm_package(self) -> Option<&'static str> {
        match self {
            Self::LinuxAtSpi => None,
            Self::MacosMac2 => Some("appium-mac2-driver"),
            Self::WindowsNova => Some("appium-novawindows-driver"),
            Self::WindowsLegacy => Some("appium-windows-driver"),
        }
    }

    /// Name Appium's extension manifest records this driver under — the token
    /// `appium driver list --installed` prints and `--driver` accepts.
    ///
    /// This is *not* the same string as the serde wire value of this enum
    /// (`windows_nova` vs `novawindows`): the wire value is Agent Harbor's
    /// public JSON contract, this is Appium's.
    pub const fn appium_extension_name(self) -> Option<&'static str> {
        match self {
            Self::LinuxAtSpi => None,
            Self::MacosMac2 => Some("mac2"),
            Self::WindowsNova => Some("novawindows"),
            Self::WindowsLegacy => Some("windows"),
        }
    }

    /// Repo-relative lockfile that pins [`Self::npm_package`], for the drivers
    /// that have one.
    pub const fn pinning_lockfile(self) -> Option<&'static str> {
        match self {
            Self::LinuxAtSpi => None,
            Self::MacosMac2 => Some(NIX_APPIUM_LOCKFILE),
            Self::WindowsNova | Self::WindowsLegacy => Some(WINDOWS_APPIUM_LOCKFILE),
        }
    }

    /// Every variant, so a test cannot silently miss one added later.
    pub const ALL: [Self; 4] = [
        Self::LinuxAtSpi,
        Self::MacosMac2,
        Self::WindowsNova,
        Self::WindowsLegacy,
    ];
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_status_on_missing_session() {
        let mgr = AppiumManager::new();
        assert!(mgr.status("nonexistent").is_none());
        assert!(mgr.check_health("nonexistent").is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_start_already_running_is_error() {
        let mut mgr = AppiumManager::new();
        mgr.register(test_config("sess-dup"));
        mgr.start("sess-dup").unwrap();
        assert!(mgr.start("sess-dup").is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_recover_when_not_crashed_is_error() {
        let mut mgr = AppiumManager::new();
        mgr.register(test_config("sess-notcrashed"));
        mgr.start("sess-notcrashed").unwrap();
        assert!(mgr.recover("sess-notcrashed").is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_appium_config_serde_roundtrip() {
        let config = test_config("serde-test");
        let json = serde_json::to_string(&config).unwrap();
        let deserialized: AppiumConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(config, deserialized);
    }

    #[test]
    #[serial_test::parallel(env)]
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

    // ---------------------------------------------------------------------
    // Computer-Use M4.a deliverable 1: the Appium driver pin.
    //
    // These are file assertions, deliberately. They prove that the pinned
    // driver set and this enum agree, and that the pin names exact versions
    // with integrity hashes rather than a range that resolves at install
    // time. They prove NOTHING about a driver actually loading: that needs a
    // Windows host, and lives in M4.a's three pending e2e_windows_* tests.
    // ---------------------------------------------------------------------

    use std::path::{Path, PathBuf};

    fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("crates/ah-cli has a grandparent")
            .to_path_buf()
    }

    fn read_json(rel: &str) -> serde_json::Value {
        let path = repo_root().join(rel);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("{} is not valid JSON: {e}", path.display()))
    }

    /// The version `lock` resolved for a top-level npm package, or `None` when
    /// the lockfile does not contain it at all.
    fn locked_version(lock: &serde_json::Value, package: &str) -> Option<String> {
        lock["packages"][format!("node_modules/{package}")]["version"]
            .as_str()
            .map(str::to_owned)
    }

    /// True when `spec` is a single exact version rather than something npm
    /// would re-resolve (`^1.2.3`, `~1.2`, `*`, `latest`, a range, a tag, a
    /// URL). Exact-only is the property that makes the committed lockfile
    /// reproducible from the manifest.
    fn is_exact_version(spec: &str) -> bool {
        !spec.is_empty()
            && spec
                .chars()
                .all(|c| c.is_ascii_digit() || c == '.' || c == '-' || c.is_ascii_alphabetic())
            && spec.split('.').count() == 3
            && spec
                .split('.')
                .next()
                .is_some_and(|major| major.chars().all(|c| c.is_ascii_digit()))
    }

    #[test]
    #[serial_test::parallel(env)]
    fn windows_default_driver_is_novawindows() {
        // Asserts the default *selection*, plus the two names that selection
        // has to survive as: Agent Harbor's JSON wire value and Appium's own
        // extension token. It does not assert that Appium can load it.
        assert_eq!(
            AppiumDriver::default_for_windows(),
            AppiumDriver::WindowsNova
        );
        assert_eq!(
            serde_json::to_value(AppiumDriver::default_for_windows()).unwrap(),
            serde_json::json!("windows_nova"),
        );
        assert_eq!(
            AppiumDriver::WindowsNova.appium_extension_name(),
            Some("novawindows"),
        );
        assert_eq!(
            AppiumDriver::WindowsLegacy.appium_extension_name(),
            Some("windows"),
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn every_npm_driver_variant_is_pinned_at_an_exact_version_with_an_integrity_hash() {
        // Walks AppiumDriver::ALL so a variant added later cannot skip the
        // pin. For each npm-distributed driver: the lockfile that variant
        // names must resolve it, its manifest must request one exact version
        // (not a range), and the lockfile entry must carry an sha512. It does
        // not prove the hash matches the published tarball — npm checks that
        // at `npm ci` time, which is a Windows-host step for the two Windows
        // drivers.
        let mut checked = 0;
        for driver in AppiumDriver::ALL {
            let Some(package) = driver.npm_package() else {
                assert!(
                    driver.pinning_lockfile().is_none(),
                    "{driver:?} has no npm package but names a lockfile",
                );
                continue;
            };
            let lock_rel = driver
                .pinning_lockfile()
                .unwrap_or_else(|| panic!("{driver:?} is npm-distributed but names no lockfile"));
            let lock = read_json(lock_rel);
            let entry = &lock["packages"][format!("node_modules/{package}")];
            assert!(
                !entry.is_null(),
                "{lock_rel} does not pin {package} for {driver:?}",
            );
            let integrity = entry["integrity"].as_str().unwrap_or_default();
            assert!(
                integrity.starts_with("sha512-"),
                "{lock_rel} pins {package} without an sha512 integrity hash (got {integrity:?})",
            );

            let manifest_rel = lock_rel.replace("package-lock.json", "package.json");
            let manifest = read_json(&manifest_rel);
            let spec = manifest["dependencies"][package]
                .as_str()
                .unwrap_or_else(|| panic!("{manifest_rel} does not depend on {package}"))
                .to_owned();
            assert!(
                is_exact_version(&spec),
                "{manifest_rel} requests {package} as {spec:?}, which npm re-resolves; \
                 the pin needs one exact version",
            );
            assert_eq!(
                locked_version(&lock, package).as_deref(),
                Some(spec.as_str()),
                "{lock_rel} resolved {package} to a different version than {manifest_rel} asks for",
            );
            checked += 1;
        }
        assert_eq!(
            checked, 3,
            "expected three npm-distributed drivers (mac2, novawindows, windows)",
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn windows_and_nix_lockfiles_pin_the_same_appium() {
        // The Windows drivers live in their own lockfile so that a Darwin or
        // Linux Nix build does not fetch their closure. The cost of that split
        // is that the Appium server version is written twice, so it is
        // asserted equal here instead of trusted. Proves only equality, not
        // that either version is the one the spec calls for.
        let nix = read_json(NIX_APPIUM_LOCKFILE);
        let windows = read_json(WINDOWS_APPIUM_LOCKFILE);
        let nix_appium = locked_version(&nix, "appium");
        let windows_appium = locked_version(&windows, "appium");
        assert!(
            nix_appium.is_some(),
            "{NIX_APPIUM_LOCKFILE} does not pin the appium server",
        );
        assert_eq!(
            nix_appium, windows_appium,
            "appium version drift: {NIX_APPIUM_LOCKFILE} pins {nix_appium:?} but \
             {WINDOWS_APPIUM_LOCKFILE} pins {windows_appium:?}",
        );
        // specs/Computer-Use/Computer-Use.md pins the server at Appium 3.
        assert!(
            windows_appium.as_deref().is_some_and(|v| v.starts_with("3.")),
            "the spec pins Appium 3, the lockfiles pin {windows_appium:?}",
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn windows_pin_declares_both_drivers_and_matches_the_enum() {
        // Ties scripts/appium-windows/package.json's agentHarbor block to this
        // enum in both directions: every Windows variant must appear under its
        // Appium extension name with the npm package this enum reports, and
        // the block's declared default must be the variant
        // `default_for_windows` returns. It does not prove the drivers run.
        let manifest = read_json(WINDOWS_APPIUM_MANIFEST);
        let block = &manifest["agentHarbor"];
        assert!(
            !block.is_null(),
            "{WINDOWS_APPIUM_MANIFEST} has no agentHarbor block",
        );

        let default_name = block["defaultDriver"].as_str().unwrap_or_default();
        assert_eq!(
            Some(default_name),
            AppiumDriver::default_for_windows().appium_extension_name(),
            "{WINDOWS_APPIUM_MANIFEST} declares {default_name:?} as the default driver, \
             but AppiumDriver::default_for_windows() is {:?}",
            AppiumDriver::default_for_windows(),
        );

        let drivers = block["drivers"].as_object().unwrap_or_else(|| {
            panic!("{WINDOWS_APPIUM_MANIFEST} agentHarbor.drivers is not a map")
        });
        let windows_variants = [
            (AppiumDriver::WindowsNova, "default"),
            (AppiumDriver::WindowsLegacy, "compat"),
        ];
        assert_eq!(
            drivers.len(),
            windows_variants.len(),
            "{WINDOWS_APPIUM_MANIFEST} declares {} drivers, this enum has {}",
            drivers.len(),
            windows_variants.len(),
        );
        for (variant, role) in windows_variants {
            let name = variant
                .appium_extension_name()
                .expect("Windows variants have an Appium extension name");
            let declared = &drivers[name];
            assert!(
                !declared.is_null(),
                "{WINDOWS_APPIUM_MANIFEST} does not declare the {name} driver for {variant:?}",
            );
            assert_eq!(
                declared["npmPackage"].as_str(),
                variant.npm_package(),
                "{WINDOWS_APPIUM_MANIFEST} maps {name} to a different npm package than {variant:?}",
            );
            assert_eq!(
                declared["role"].as_str(),
                Some(role),
                "{WINDOWS_APPIUM_MANIFEST} gives {name} the wrong role",
            );
            assert!(
                !manifest["dependencies"][variant.npm_package().unwrap()].is_null(),
                "{WINDOWS_APPIUM_MANIFEST} declares {name} but does not depend on its package",
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn legacy_windows_driver_pin_names_the_winappdriver_it_bridges_to() {
        // appium-windows-driver contains no automation binary: it drives
        // Microsoft's WinAppDriver, which is not an npm artifact. So whenever
        // that package is pinned, the release it bridges to must be pinned
        // too — tag plus a per-architecture URL and sha256, including arm64,
        // which is the architecture the Windows guest runs.
        //
        // This asserts the pin is COMPLETE AND SELF-CONSISTENT. It does not
        // assert the artifact is fetched or installed: `status` is
        // `pinned-not-materialized` and nothing in this repository downloads
        // it. The driver reaches it through APPIUM_WAD_PATH, which is why that
        // variable is named in the pin rather than left to a comment.
        let manifest = read_json(WINDOWS_APPIUM_MANIFEST);
        let legacy = AppiumDriver::WindowsLegacy
            .npm_package()
            .expect("the legacy Windows driver is npm-distributed");
        if manifest["dependencies"][legacy].is_null() {
            // The compat driver was dropped; the WinAppDriver pin is then moot.
            return;
        }

        let wad = &manifest["agentHarbor"]["winAppDriver"];
        assert!(
            !wad.is_null(),
            "{WINDOWS_APPIUM_MANIFEST} pins {legacy} but records no WinAppDriver release; \
             the npm package is only a bridge and cannot automate anything alone",
        );
        assert_eq!(
            wad["requiredBy"].as_str(),
            Some(legacy),
            "the WinAppDriver pin must name the driver that needs it",
        );
        assert_eq!(
            wad["consumedVia"].as_str(),
            Some("APPIUM_WAD_PATH"),
            "appium-windows-driver's getWADExecutablePath reads APPIUM_WAD_PATH first; \
             the pin must name that hand-off point",
        );
        let status = wad["status"].as_str().unwrap_or_default();
        assert!(
            matches!(status, "pinned-not-materialized" | "materialized"),
            "unknown WinAppDriver pin status {status:?}",
        );
        let tag = wad["tag"].as_str().unwrap_or_default();
        assert!(
            tag.starts_with('v') && tag.len() > 1,
            "the WinAppDriver pin needs a release tag, got {tag:?}",
        );

        let assets = wad["assets"].as_object().unwrap_or_else(|| {
            panic!("{WINDOWS_APPIUM_MANIFEST} WinAppDriver assets is not a map")
        });
        for arch in ["x86_64", "aarch64"] {
            let asset = &assets[arch];
            assert!(
                !asset.is_null(),
                "the WinAppDriver pin has no {arch} asset; arm64 in particular is the \
                 architecture the managed Windows guest runs",
            );
            let url = asset["url"].as_str().unwrap_or_default();
            assert!(
                url.starts_with("https://github.com/microsoft/WinAppDriver/releases/download/")
                    && url.contains(tag),
                "the {arch} WinAppDriver URL {url:?} is not a {tag} release asset",
            );
            let sha = asset["sha256"].as_str().unwrap_or_default();
            assert!(
                sha.len() == 64 && sha.chars().all(|c| c.is_ascii_hexdigit()),
                "the {arch} WinAppDriver asset needs a sha256, got {sha:?}",
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn windows_appium_lockfile_leaves_nothing_unhashed() {
        // The offline guarantee this pin buys: `npm ci` can verify every
        // download. An entry may legitimately carry no integrity of its own
        // when it is `inBundle` — shipped inside its parent's tarball, which
        // is itself hashed (appium-windows-driver bundles axios and four
        // others this way). Anything else unhashed would be a hole.
        //
        // Proves the lockfile is complete, not that a `npm ci` run succeeds;
        // that is a Windows-host step.
        let lock = read_json(WINDOWS_APPIUM_LOCKFILE);
        let packages = lock["packages"].as_object().expect("a lockfile has a packages map");
        let mut unhashed = Vec::new();
        let mut bundled = 0;
        for (name, entry) in packages {
            if name.is_empty() {
                continue;
            }
            if entry["inBundle"].as_bool() == Some(true) {
                bundled += 1;
                continue;
            }
            if entry["integrity"].as_str().is_none() {
                unhashed.push(name.clone());
            }
        }
        assert!(
            unhashed.is_empty(),
            "{WINDOWS_APPIUM_LOCKFILE} has entries with neither an integrity hash nor \
             an inBundle parent: {unhashed:?}",
        );
        assert!(
            bundled > 0,
            "expected appium-windows-driver's bundleDependencies to appear as inBundle \
             entries; if they are gone the exemption above is no longer needed",
        );
        assert!(
            packages.len() > 1,
            "{WINDOWS_APPIUM_LOCKFILE} resolved no packages",
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn windows_appium_pin_never_asks_npm_to_resolve_a_floating_version() {
        // Every direct dependency of the Windows pin is an exact version.
        // A `^`/`~`/`*`/`latest` here would mean the committed lockfile is not
        // reproducible from the manifest, which is the whole point of the pin.
        // Transitive ranges are fine and untouched: the lockfile freezes them.
        let manifest = read_json(WINDOWS_APPIUM_MANIFEST);
        let deps = manifest["dependencies"].as_object().expect("the Windows pin has dependencies");
        assert!(
            deps.len() >= 3,
            "expected appium plus both Windows drivers, found {:?}",
            deps.keys().collect::<Vec<_>>(),
        );
        for (package, spec) in deps {
            let spec = spec.as_str().unwrap_or_default();
            assert!(
                is_exact_version(spec),
                "{WINDOWS_APPIUM_MANIFEST} requests {package} as {spec:?}, \
                 which npm resolves at install time",
            );
        }
    }
}

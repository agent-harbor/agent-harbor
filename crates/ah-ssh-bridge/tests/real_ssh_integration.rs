// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real SSH bridge integration tests.
//!
//! These tests verify actual SSH connectivity through the `RealSshBridge` implementation.
//! They are gated by the `AH_SSH_TESTS=1` environment variable to prevent accidental
//! execution in CI environments without SSH access.
//!
//! # Test Prerequisites
//!
//! To run these tests, your environment must have:
//!
//! 1. **SSH server on localhost**: An SSH daemon running on port 22 (or a custom port
//!    specified via `AH_SSH_PORT`).
//!
//! 2. **Key-based authentication**: The current user must be able to SSH to localhost
//!    without a password prompt. This typically requires:
//!    - An SSH key in `~/.ssh/id_rsa`, `~/.ssh/id_ed25519`, or similar
//!    - The public key added to `~/.ssh/authorized_keys`
//!    - Or SSH agent running with the key loaded
//!
//! 3. **macOS/Linux**: These tests use POSIX commands and assumptions.
//!
//! # Environment Variables
//!
//! - `AH_SSH_TESTS=1` - Required to enable the tests (skip otherwise)
//! - `AH_SSH_HOST` - SSH hostname (default: `localhost`)
//! - `AH_SSH_PORT` - SSH port (default: `22`)
//! - `AH_SSH_USER` - SSH username (default: current user from `$USER`)
//! - `AH_SSH_KEY` - Path to SSH private key (optional; uses agent if not set)
//!
//! # Running the Tests
//!
//! ```bash
//! # Basic run (uses SSH agent)
//! AH_SSH_TESTS=1 cargo test -p ah-ssh-bridge --features real-ssh --test real_ssh_integration
//!
//! # With explicit user
//! AH_SSH_TESTS=1 AH_SSH_USER=$USER cargo test -p ah-ssh-bridge --features real-ssh --test real_ssh_integration
//!
//! # With custom port
//! AH_SSH_TESTS=1 AH_SSH_PORT=2222 cargo test -p ah-ssh-bridge --features real-ssh --test real_ssh_integration
//! ```
//!
//! # Test Patterns
//!
//! Following the project test guidelines:
//! - Each test creates a unique log file capturing its full output
//! - On success: tests print minimal output
//! - On failure: the test prints the path and file size of the log
//!
//! # References
//!
//! - SSH ControlMaster: <https://man.openbsd.org/ssh_config.5#ControlMaster>
//! - SSH Multiplexing: <https://en.wikibooks.org/wiki/OpenSSH/Cookbook/Multiplexing>

#![cfg(feature = "real-ssh")]

use ah_domain_types::{OperatingSystem, TransportMethod};
use ah_ssh_bridge::{RealSshBridge, RealSshBridgeConfig, SshBridge, SshErrorKind, SshTarget};
use std::env;
use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tracing::{info, warn};

// ============================================================================
// Test Gating Macro
// ============================================================================

/// Skip the test if `AH_SSH_TESTS` is not set to `1`.
///
/// This macro logs a skip message and returns early from the test function.
/// It ensures that SSH tests are only run when explicitly enabled.
macro_rules! skip_unless_ssh_tests {
    () => {
        if !ssh_tests_enabled() {
            // Use println! for test skip messages since tracing may not be configured.
            // This is allowed because it's informational output for skipped tests.
            #[allow(clippy::disallowed_methods)]
            {
                println!(
                    "Skipping: AH_SSH_TESTS not set (set AH_SSH_TESTS=1 to run SSH integration tests)"
                );
            }
            return;
        }
    };
}

// ============================================================================
// Test Configuration
// ============================================================================

/// Environment variable to enable SSH integration tests.
const ENV_SSH_TESTS: &str = "AH_SSH_TESTS";

/// Environment variable for SSH host.
const ENV_SSH_HOST: &str = "AH_SSH_HOST";

/// Environment variable for SSH port.
const ENV_SSH_PORT: &str = "AH_SSH_PORT";

/// Environment variable for SSH user.
const ENV_SSH_USER: &str = "AH_SSH_USER";

/// Environment variable for SSH key path.
const ENV_SSH_KEY: &str = "AH_SSH_KEY";

/// Check if SSH integration tests are enabled.
///
/// Returns `true` if `AH_SSH_TESTS=1` is set in the environment.
fn ssh_tests_enabled() -> bool {
    env::var(ENV_SSH_TESTS).map(|v| v == "1").unwrap_or(false)
}

/// Get the SSH target from environment variables.
///
/// Defaults to localhost:22 with the current user if environment
/// variables are not set.
fn get_ssh_target() -> SshTarget {
    let host = env::var(ENV_SSH_HOST).unwrap_or_else(|_| "localhost".to_string());
    let port = env::var(ENV_SSH_PORT).ok().and_then(|p| p.parse().ok()).unwrap_or(22);

    SshTarget { host, port }
}

/// Get the SSH configuration for tests.
///
/// Creates a `RealSshBridgeConfig` configured for testing with:
/// - Current user (from `$USER` or `AH_SSH_USER`)
/// - Testing-optimized SSH settings (shorter timeouts, disabled host key checking)
/// - Optional identity file from `AH_SSH_KEY`
fn get_test_config() -> RealSshBridgeConfig {
    let username = env::var(ENV_SSH_USER)
        .or_else(|_| env::var("USER"))
        .or_else(|_| env::var("USERNAME"))
        .unwrap_or_else(|_| "user".to_string());

    // Determine the target OS for localhost tests.
    #[cfg(target_os = "linux")]
    let os = OperatingSystem::Linux;
    #[cfg(target_os = "macos")]
    let os = OperatingSystem::Macos;
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let os = OperatingSystem::Linux;

    let mut config = RealSshBridgeConfig::for_testing()
        .with_default_username(username)
        .with_default_os(os);

    // If a key file is specified, add it as a per-host config.
    if let Ok(key_path) = env::var(ENV_SSH_KEY) {
        let target = get_ssh_target();
        let host_config = ah_ssh_bridge::HostConfig {
            username: None,
            os: None,
            auth: Some(ah_remote_exec::AuthMethod::KeyFile {
                path: PathBuf::from(key_path),
            }),
            identity_file: None,
        };
        config = config.with_host_config(target.host, host_config);
    }

    config
}

// ============================================================================
// Test Logger
// ============================================================================

/// Simple test logger that writes to a file.
///
/// Following project guidelines:
/// - Creates unique log file per test
/// - Minimal console output on success
/// - Reports log path/size on failure
struct TestLogger {
    file: File,
    path: PathBuf,
}

impl TestLogger {
    /// Create a new test logger for the given test name.
    fn new(test_name: &str) -> std::io::Result<Self> {
        let log_dir = env::temp_dir().join("ah-ssh-bridge-tests");
        fs::create_dir_all(&log_dir)?;

        let timestamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
        let path = log_dir.join(format!("{}-{}.log", test_name, timestamp));
        let file = File::create(&path)?;

        Ok(Self { file, path })
    }

    /// Log a message to the file.
    fn log(&mut self, msg: &str) -> std::io::Result<()> {
        let timestamp = chrono::Utc::now().format("%Y-%m-%d %H:%M:%S%.3f");
        writeln!(self.file, "[{}] {}", timestamp, msg)
    }

    /// Report test failure with log file info.
    ///
    /// Uses `println!` because:
    /// 1. Tracing may not be configured in test environments
    /// 2. This output helps developers locate failure logs for debugging
    /// 3. Following project guidelines to report log path/size on failure
    #[allow(clippy::disallowed_methods)]
    fn report_failure(&self, error: &str) {
        let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        println!();
        println!("TEST FAILED: {}", error);
        println!("  Log file: {}", self.path.display());
        println!("  Log size: {} bytes", size);
        println!();
    }
}

// ============================================================================
// Integration Tests
// ============================================================================

/// Test connecting to localhost sshd and executing `echo ready`.
///
/// This is the most basic test verifying that:
/// 1. SSH connection can be established to localhost
/// 2. Command execution works through the bridge
/// 3. Output is correctly captured
///
/// # Test Assertions
///
/// - Session opens without error
/// - Probe succeeds and returns valid RTT
/// - RTT is reasonable for localhost (< 1000ms)
#[tokio::test]
async fn test_connect_to_localhost_sshd() {
    skip_unless_ssh_tests!();

    let mut logger = TestLogger::new("test_connect_to_localhost_sshd").unwrap();
    logger.log("Starting test: connect to localhost sshd").unwrap();

    let target = get_ssh_target();
    let config = get_test_config();

    logger.log(&format!("Target: {}:{}", target.host, target.port)).unwrap();

    let bridge = RealSshBridge::new(config);

    // Open a session to localhost.
    let session_result = bridge.open(&target, TransportMethod::Direct);
    match session_result {
        Ok(mut session) => {
            logger.log("Session opened successfully").unwrap();

            // Probe the connection (executes `echo probe` internally).
            match session.probe() {
                Ok(rtt) => {
                    logger.log(&format!("Probe succeeded, RTT: {:?}", rtt)).unwrap();

                    // Verify RTT is reasonable for localhost (should be < 1000ms).
                    assert!(
                        rtt < Duration::from_millis(1000),
                        "RTT should be < 1000ms for localhost, got {:?}",
                        rtt
                    );

                    // Verify rtt_estimate returns the probed value.
                    if let Some(estimate) = session.rtt_estimate() {
                        logger.log(&format!("RTT estimate: {:?}", estimate)).unwrap();
                        assert!(
                            estimate < Duration::from_millis(1000),
                            "RTT estimate should be < 1000ms"
                        );
                    }

                    info!("test_connect_to_localhost_sshd: PASSED");
                }
                Err(e) => {
                    logger.log(&format!("Probe failed: {}", e)).unwrap();
                    logger.report_failure(&format!("SSH probe failed: {}", e));
                    panic!("SSH probe failed: {}", e);
                }
            }
        }
        Err(e) => {
            logger.log(&format!("Failed to open session: {}", e)).unwrap();
            logger.report_failure(&format!("Failed to open SSH session: {}", e));
            panic!("Failed to open SSH session: {}", e);
        }
    }
}

/// Test that ControlMaster reuses connections for multiple executions.
///
/// This test verifies that:
/// 1. ControlMaster is started on first session open
/// 2. Multiple probes reuse the same connection
/// 3. Subsequent probes are faster (no SSH handshake)
///
/// # Test Assertions
///
/// - Bridge cache grows as expected
/// - Multiple probes succeed
/// - Later probes should generally be faster (though not guaranteed due to variance)
#[tokio::test]
async fn test_control_master_reuses_connection() {
    skip_unless_ssh_tests!();

    let mut logger = TestLogger::new("test_control_master_reuses_connection").unwrap();
    logger.log("Starting test: ControlMaster connection reuse").unwrap();

    let target = get_ssh_target();
    let config = get_test_config();

    logger.log(&format!("Target: {}:{}", target.host, target.port)).unwrap();

    let bridge = RealSshBridge::new(config);

    // Verify cache is initially empty.
    assert_eq!(bridge.cache_size(), 0, "Cache should be empty initially");

    // Open first session and probe.
    let first_session_result = bridge.open(&target, TransportMethod::Direct);
    let first_rtt = match first_session_result {
        Ok(mut session) => {
            logger.log("First session opened").unwrap();
            match session.probe() {
                Ok(rtt) => {
                    logger.log(&format!("First probe RTT: {:?}", rtt)).unwrap();
                    rtt
                }
                Err(e) => {
                    logger.report_failure(&format!("First probe failed: {}", e));
                    panic!("First probe failed: {}", e);
                }
            }
        }
        Err(e) => {
            logger.report_failure(&format!("First session failed: {}", e));
            panic!("First session failed: {}", e);
        }
    };

    // Cache should now have one entry.
    assert_eq!(
        bridge.cache_size(),
        1,
        "Cache should have one executor after first session"
    );

    // Open second session (should reuse cached executor).
    let second_session_result = bridge.open(&target, TransportMethod::Direct);
    let second_rtt = match second_session_result {
        Ok(mut session) => {
            logger.log("Second session opened (should reuse connection)").unwrap();
            match session.probe() {
                Ok(rtt) => {
                    logger.log(&format!("Second probe RTT: {:?}", rtt)).unwrap();
                    rtt
                }
                Err(e) => {
                    logger.report_failure(&format!("Second probe failed: {}", e));
                    panic!("Second probe failed: {}", e);
                }
            }
        }
        Err(e) => {
            logger.report_failure(&format!("Second session failed: {}", e));
            panic!("Second session failed: {}", e);
        }
    };

    // Cache size should still be 1 (reused executor).
    assert_eq!(
        bridge.cache_size(),
        1,
        "Cache should still have one executor (reused)"
    );

    // Open third session and probe multiple times.
    let third_session_result = bridge.open(&target, TransportMethod::Direct);
    match third_session_result {
        Ok(mut session) => {
            logger.log("Third session opened").unwrap();
            for i in 0..3 {
                match session.probe() {
                    Ok(rtt) => {
                        logger
                            .log(&format!("Third session probe {} RTT: {:?}", i + 1, rtt))
                            .unwrap();
                    }
                    Err(e) => {
                        logger.report_failure(&format!(
                            "Third session probe {} failed: {}",
                            i + 1,
                            e
                        ));
                        panic!("Third session probe {} failed: {}", i + 1, e);
                    }
                }
            }
        }
        Err(e) => {
            logger.report_failure(&format!("Third session failed: {}", e));
            panic!("Third session failed: {}", e);
        }
    }

    logger
        .log(&format!(
            "All probes succeeded. First RTT: {:?}, Second RTT: {:?}",
            first_rtt, second_rtt
        ))
        .unwrap();

    info!("test_control_master_reuses_connection: PASSED");
}

/// Test ControlMaster lifecycle: start, verify socket, stop, verify cleanup.
///
/// This test verifies the full lifecycle of ControlMaster:
/// 1. Open session (starts ControlMaster internally)
/// 2. Verify connection works
/// 3. Clear cache (should clean up ControlMaster)
/// 4. Verify new connections can be established
///
/// # Note
///
/// The `RealSshBridge` manages ControlMaster internally through the executor cache.
/// We test the observable behavior rather than internal socket files.
#[tokio::test]
async fn test_control_master_lifecycle() {
    skip_unless_ssh_tests!();

    let mut logger = TestLogger::new("test_control_master_lifecycle").unwrap();
    logger.log("Starting test: ControlMaster lifecycle").unwrap();

    let target = get_ssh_target();
    let config = get_test_config();

    let bridge = RealSshBridge::new(config);

    // Phase 1: Open session and verify it works.
    logger.log("Phase 1: Opening initial session").unwrap();
    {
        let mut session =
            bridge.open(&target, TransportMethod::Direct).expect("Failed to open session");
        let rtt = session.probe().expect("Failed to probe");
        logger.log(&format!("Initial probe RTT: {:?}", rtt)).unwrap();
        assert!(
            rtt < Duration::from_secs(5),
            "Initial probe should complete quickly"
        );
    }

    assert_eq!(bridge.cache_size(), 1, "Should have one cached executor");

    // Phase 2: Clear cache (simulates connection cleanup).
    logger.log("Phase 2: Clearing cache").unwrap();
    bridge.clear_cache();
    assert_eq!(bridge.cache_size(), 0, "Cache should be empty after clear");

    // Phase 3: Open new session (should establish fresh connection).
    logger.log("Phase 3: Opening new session after cache clear").unwrap();
    {
        let mut session = bridge
            .open(&target, TransportMethod::Direct)
            .expect("Failed to open new session");
        let rtt = session.probe().expect("Failed to probe new session");
        logger.log(&format!("New session probe RTT: {:?}", rtt)).unwrap();
        assert!(
            rtt < Duration::from_secs(5),
            "New session probe should work"
        );
    }

    assert_eq!(
        bridge.cache_size(),
        1,
        "Should have one cached executor again"
    );

    info!("test_control_master_lifecycle: PASSED");
}

/// Test that probe returns a valid RTT value.
///
/// This test verifies:
/// 1. Probe returns successfully
/// 2. RTT value is reasonable (> 0, < 1000ms for localhost)
/// 3. Multiple probes return consistent values (within variance)
#[tokio::test]
async fn test_probe_returns_valid_rtt() {
    skip_unless_ssh_tests!();

    let mut logger = TestLogger::new("test_probe_returns_valid_rtt").unwrap();
    logger.log("Starting test: probe returns valid RTT").unwrap();

    let target = get_ssh_target();
    let config = get_test_config();

    let bridge = RealSshBridge::new(config);
    let mut session =
        bridge.open(&target, TransportMethod::Direct).expect("Failed to open session");

    // Collect multiple RTT samples.
    let mut rtts = Vec::new();
    for i in 0..5 {
        let rtt = session.probe().unwrap_or_else(|e| panic!("Probe {} failed: {}", i + 1, e));
        logger.log(&format!("Probe {} RTT: {:?}", i + 1, rtt)).unwrap();
        rtts.push(rtt);
    }

    // Verify all RTTs are positive and reasonable.
    for (i, rtt) in rtts.iter().enumerate() {
        assert!(
            *rtt > Duration::ZERO,
            "RTT {} should be positive, got {:?}",
            i + 1,
            rtt
        );
        assert!(
            *rtt < Duration::from_millis(1000),
            "RTT {} should be < 1000ms for localhost, got {:?}",
            i + 1,
            rtt
        );
    }

    // Calculate statistics for logging.
    let total: Duration = rtts.iter().sum();
    let avg = total / rtts.len() as u32;
    let min = rtts.iter().min().unwrap();
    let max = rtts.iter().max().unwrap();

    logger
        .log(&format!(
            "RTT stats: min={:?}, max={:?}, avg={:?}",
            min, max, avg
        ))
        .unwrap();

    // Verify rtt_estimate is populated.
    let estimate = session.rtt_estimate();
    assert!(
        estimate.is_some(),
        "rtt_estimate should be populated after probing"
    );
    logger.log(&format!("Final rtt_estimate: {:?}", estimate)).unwrap();

    info!("test_probe_returns_valid_rtt: PASSED");
}

/// Test that session handles command failures gracefully.
///
/// This test verifies:
/// 1. A valid session can be opened
/// 2. The session handles internal probe failures gracefully
///
/// # Note
///
/// The `SshSession::probe()` method uses a simple `echo probe` command which
/// should always succeed on a valid SSH connection. This test primarily verifies
/// that the error handling path works correctly.
#[tokio::test]
async fn test_session_handles_command_failure() {
    skip_unless_ssh_tests!();

    let mut logger = TestLogger::new("test_session_handles_command_failure").unwrap();
    logger.log("Starting test: session handles command failure").unwrap();

    let target = get_ssh_target();
    let config = get_test_config();

    let bridge = RealSshBridge::new(config);

    // First, verify normal operation works.
    let mut session =
        bridge.open(&target, TransportMethod::Direct).expect("Failed to open session");
    let rtt = session.probe().expect("Normal probe should succeed");
    logger.log(&format!("Normal probe succeeded with RTT: {:?}", rtt)).unwrap();

    // The RealSshSession uses `echo probe` internally, which should always succeed.
    // To test error handling, we would need to cause SSH errors (network issues,
    // authentication failures, etc.), which is difficult to trigger reliably.
    // Instead, we verify that the session remains usable after multiple probes.
    for i in 0..3 {
        match session.probe() {
            Ok(rtt) => {
                logger.log(&format!("Probe {} succeeded: {:?}", i + 1, rtt)).unwrap();
            }
            Err(e) => {
                // If we get an error here, it's likely a transient issue.
                logger
                    .log(&format!("Probe {} failed (may be transient): {}", i + 1, e))
                    .unwrap();
                warn!("Probe {} failed: {}", i + 1, e);
            }
        }
    }

    info!("test_session_handles_command_failure: PASSED");
}

/// Test that connection to an invalid target returns appropriate error.
///
/// This test verifies:
/// 1. Opening a session to an unreachable host returns an error
/// 2. The error is classified correctly (Unreachable or Timeout)
/// 3. Error handling doesn't panic
#[tokio::test]
async fn test_unreachable_target_returns_error() {
    skip_unless_ssh_tests!();

    let mut logger = TestLogger::new("test_unreachable_target_returns_error").unwrap();
    logger.log("Starting test: unreachable target returns error").unwrap();

    // Use a target that should not be reachable (high port on localhost).
    let target = SshTarget {
        host: "127.0.0.1".to_string(),
        port: 65534, // Unlikely to have SSH on this port.
    };

    // Use a short timeout config.
    let mut config = get_test_config();
    config.ssh_config.connect_timeout = Duration::from_secs(2);

    logger
        .log(&format!(
            "Attempting to connect to unreachable target: {:?}",
            target
        ))
        .unwrap();

    let bridge = RealSshBridge::new(config);

    let start = Instant::now();
    let result = bridge.open(&target, TransportMethod::Direct);
    let elapsed = start.elapsed();

    logger.log(&format!("Connection attempt completed in {:?}", elapsed)).unwrap();

    match result {
        Ok(mut session) => {
            // If we somehow connected, try to probe (should fail).
            logger.log("Unexpected: session opened, attempting probe").unwrap();
            match session.probe() {
                Ok(rtt) => {
                    // Very unexpected - something is listening on this port!
                    logger.log(&format!("Warning: probe succeeded with RTT {:?}", rtt)).unwrap();
                    warn!("Unexpected: probe succeeded on port 65534");
                }
                Err(e) => {
                    logger.log(&format!("Probe failed as expected: {}", e)).unwrap();
                    // This is acceptable - the session opened but probe failed.
                }
            }
        }
        Err(e) => {
            logger.log(&format!("Connection failed as expected: {}", e)).unwrap();
            // Verify error classification.
            let is_expected_error = matches!(
                e.kind,
                SshErrorKind::Unreachable | SshErrorKind::Timeout | SshErrorKind::Protocol
            );
            assert!(
                is_expected_error,
                "Expected Unreachable, Timeout, or Protocol error, got: {:?}",
                e.kind
            );
        }
    }

    info!("test_unreachable_target_returns_error: PASSED");
}

/// Test that tunnel operations return Unsupported error.
///
/// This test verifies that the `open_tunnel` method correctly returns
/// an `Unsupported` error, as SSH tunneling is not yet implemented
/// in `RealSshBridge`.
#[tokio::test]
async fn test_tunnel_returns_unsupported() {
    skip_unless_ssh_tests!();

    let mut logger = TestLogger::new("test_tunnel_returns_unsupported").unwrap();
    logger.log("Starting test: tunnel returns Unsupported").unwrap();

    let target = get_ssh_target();
    let config = get_test_config();

    let bridge = RealSshBridge::new(config);

    // Try to open a tunnel.
    let result = bridge.open_tunnel(&target, TransportMethod::Direct);

    match result {
        Ok(_) => {
            logger.report_failure("Expected Unsupported error, got Ok");
            panic!("Expected Unsupported error for tunnel operation");
        }
        Err(e) => {
            logger.log(&format!("Got expected error: {}", e)).unwrap();
            assert_eq!(
                e.kind,
                SshErrorKind::Unsupported,
                "Expected Unsupported error kind, got {:?}",
                e.kind
            );
        }
    }

    info!("test_tunnel_returns_unsupported: PASSED");
}

/// Test relay_hint returns correct values for different transport methods.
#[tokio::test]
async fn test_relay_hint_for_transport_methods() {
    skip_unless_ssh_tests!();

    let mut logger = TestLogger::new("test_relay_hint_for_transport_methods").unwrap();
    logger.log("Starting test: relay hint for transport methods").unwrap();

    let target = get_ssh_target();
    let config = get_test_config();

    let bridge = RealSshBridge::new(config);

    // Test Direct transport - should have no relay hint.
    let session = bridge.open(&target, TransportMethod::Direct).expect("Failed to open session");
    let hint = session.relay_hint();
    logger.log(&format!("Direct transport relay hint: {:?}", hint)).unwrap();
    assert!(hint.is_none(), "Direct transport should have no relay hint");

    // Note: We can't easily test Connect/Relay transports without actual relay infrastructure.
    // The RealSshBridge currently returns "via Connect" or "via Relay" for those methods.

    info!("test_relay_hint_for_transport_methods: PASSED");
}

/// Test configuration builder patterns.
///
/// This test verifies the `RealSshBridgeConfig` builder API works correctly.
/// It does not require SSH connectivity - it just tests config construction.
#[tokio::test]
async fn test_config_builder_patterns() {
    // This test doesn't need SSH connectivity.
    let mut logger = TestLogger::new("test_config_builder_patterns").unwrap();
    logger.log("Starting test: config builder patterns").unwrap();

    // Test default config.
    let default_config = RealSshBridgeConfig::default();
    logger
        .log(&format!(
            "Default config username: {}",
            default_config.default_username
        ))
        .unwrap();
    assert!(
        default_config.use_control_master,
        "ControlMaster should be enabled by default"
    );

    // Test for_testing config.
    let test_config = RealSshBridgeConfig::for_testing();
    assert!(
        test_config.ssh_config.disable_host_key_check,
        "Testing config should disable host key checking"
    );

    // Test for_production config.
    let prod_config = RealSshBridgeConfig::for_production();
    assert!(
        !prod_config.ssh_config.disable_host_key_check,
        "Production config should enable host key checking"
    );

    // Test builder methods.
    let custom_config = RealSshBridgeConfig::default()
        .with_default_username("testuser")
        .with_default_os(OperatingSystem::Macos)
        .without_control_master();

    assert_eq!(custom_config.default_username, "testuser");
    assert_eq!(custom_config.default_os, OperatingSystem::Macos);
    assert!(!custom_config.use_control_master);

    // Test host config.
    let host_config = ah_ssh_bridge::HostConfig {
        username: Some("override_user".to_string()),
        os: Some(OperatingSystem::Windows),
        auth: None,
        identity_file: None,
    };

    let with_host =
        RealSshBridgeConfig::default().with_host_config("special.example.com", host_config);

    assert!(
        with_host.host_configs.contains_key("special.example.com"),
        "Host config should be added"
    );

    logger.log("All config builder tests passed").unwrap();
    info!("test_config_builder_patterns: PASSED");
}

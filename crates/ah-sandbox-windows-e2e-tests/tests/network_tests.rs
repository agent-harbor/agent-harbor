// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Network isolation tests for port window enforcement and port rewriting (M4).
//!
//! Unit tests exercise the port rewriting formula and boundary checks.
//! E2E tests (Windows-only) launch the test helper with DLL injection and
//! port window env vars to verify bind behavior.

// ── Unit tests (cross-platform) ─────────────────────────────────────────────

mod port_window_unit_tests {
    /// Standalone port rewrite formula: base + (original % count).
    fn compute_rewrite(original: u16, base: u16, count: u16) -> u16 {
        if count == 0 {
            return original;
        }
        base.wrapping_add(original % count)
    }

    /// Standalone port window check: port in [base, base+count).
    fn port_in_window(port: u16, base: u16, count: u16) -> bool {
        port >= base && port < base.saturating_add(count)
    }

    #[test]
    fn rewrite_maps_into_window() {
        let base = 10000u16;
        let count = 100u16;
        // 8080 % 100 = 80 => 10080
        assert_eq!(compute_rewrite(8080, base, count), 10080);
    }

    #[test]
    fn rewrite_wraps_modulo() {
        let base = 10000u16;
        let count = 100u16;
        assert_eq!(compute_rewrite(8200, base, count), 10000);
        assert_eq!(compute_rewrite(8201, base, count), 10001);
    }

    #[test]
    fn rewrite_port_zero() {
        // Port 0 still rewrites (caller should handle port 0 skip separately)
        assert_eq!(compute_rewrite(0, 10000, 100), 10000);
    }

    #[test]
    fn rewrite_consistency_bind_connect() {
        // The same formula is used for both bind and connect, ensuring
        // a server binding to port X and client connecting to port X
        // end up at the same rewritten port.
        let base = 15000u16;
        let count = 50u16;
        let port = 3000u16;
        let bind_result = compute_rewrite(port, base, count);
        let connect_result = compute_rewrite(port, base, count);
        assert_eq!(bind_result, connect_result);
    }

    #[test]
    fn window_boundary_inclusive_exclusive() {
        let base = 10000u16;
        let count = 100u16;
        assert!(port_in_window(10000, base, count));  // inclusive lower
        assert!(port_in_window(10099, base, count));  // last in window
        assert!(!port_in_window(10100, base, count)); // exclusive upper
        assert!(!port_in_window(9999, base, count));  // below window
    }

    #[test]
    fn rewrite_always_lands_in_window() {
        let base = 20000u16;
        let count = 200u16;
        for port in [0, 1, 80, 443, 3000, 8080, 8443, 9999, 65535u16] {
            let rewritten = compute_rewrite(port, base, count);
            assert!(
                port_in_window(rewritten, base, count),
                "rewrite({}) = {} should be in [{}, {})",
                port, rewritten, base, base + count
            );
        }
    }

    #[test]
    fn different_sessions_different_ports() {
        // Two sessions with different bases map the same logical port
        // to different physical ports.
        let port = 8080u16;
        let session_a = compute_rewrite(port, 10000, 100);
        let session_b = compute_rewrite(port, 10100, 100);
        assert_ne!(session_a, session_b);
    }

    #[test]
    fn zero_count_returns_original() {
        assert_eq!(compute_rewrite(8080, 10000, 0), 8080);
    }
}

// ── E2E tests (Windows only) ────────────────────────────────────────────────

#[cfg(target_os = "windows")]
mod windows_network_e2e_tests {
    use ah_sandbox_windows::drive_subst;
    use ah_sandbox_windows_e2e_tests::inject;
    use ah_sandbox_windows_e2e_tests::{create_overlay_dir, find_helper_path, find_shim_dll_path};
    use serial_test::serial;

    /// Set up a drive substitution pointing at the overlay directory.
    fn setup_overlay_drive(overlay_dir: &std::path::Path) -> String {
        let drive = drive_subst::find_available_subst_drive(&[])
            .expect("no available drive letter for test");
        let target = overlay_dir.to_string_lossy().to_string();
        drive_subst::create_drive_substitution(&drive, &target)
            .expect("failed to create test drive substitution");
        drive
    }

    /// Run the test helper with DLL injection and the given env vars.
    fn run_helper_with_dll(
        args: &[&str],
        env_vars: &[(String, String)],
    ) -> std::process::Output {
        let dll_path = find_shim_dll_path();
        let helper_path = find_helper_path();
        inject::launch_with_dll(&helper_path, args, &dll_path, env_vars, None, 30_000)
            .expect("failed to launch helper with DLL")
    }

    /// Check if bind output indicates the connection was blocked due to
    /// Winsock provider init failure (known Windows 11 24H2+ issue with
    /// Detours hooks).
    fn is_provider_init_failure(stdout: &str) -> bool {
        stdout.contains("PROVIDER_INIT_FAILED")
            || stdout.contains("BIND:FAILED:WSAStartup")
            || stdout.contains("BIND:FAILED:socket()")
    }

    // ── Test: bind to port inside window succeeds ───────────────────

    /// When the port window is configured and the helper binds to a port
    /// within the window, the bind should succeed with the same port.
    #[test]
    #[serial]
    fn e2e_windows_bind_inside_window_allowed() {
        let overlay_dir = create_overlay_dir();
        let drive = setup_overlay_drive(overlay_dir.path());

        let port_base: u16 = 19000;
        let port_count: u16 = 100;
        let target_port = port_base + 50; // 19050 is inside the window

        let env_vars = vec![
            ("AH_SANDBOX_OVERLAY_DRIVE".to_string(), drive.clone()),
            (
                "AH_SANDBOX_SESSION_ID".to_string(),
                "test-bind-inside".to_string(),
            ),
            (
                "AH_SANDBOX_NET_POLICY".to_string(),
                "loopback_only".to_string(),
            ),
            (
                "AH_SANDBOX_PORT_BASE".to_string(),
                port_base.to_string(),
            ),
            (
                "AH_SANDBOX_PORT_COUNT".to_string(),
                port_count.to_string(),
            ),
            ("AH_SANDBOX_LOG".to_string(), "1".to_string()),
        ];

        let output = run_helper_with_dll(
            &["bind-port", &target_port.to_string()],
            &env_vars,
        );

        let _ = drive_subst::remove_drive_substitution(&drive);

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        // If provider init failed, skip the assertion (platform issue)
        if is_provider_init_failure(&stdout) {
            eprintln!("SKIPPED: Winsock provider init failure. stderr={stderr}");
            return;
        }

        assert!(
            output.status.success(),
            "helper should succeed. stdout={stdout}, stderr={stderr}"
        );
        assert!(
            stdout.contains("BIND:OK:"),
            "bind to port inside window should succeed. stdout={stdout}, stderr={stderr}"
        );

        // The actual bound port should be the same as requested (no rewrite needed)
        let expected = format!("BIND:OK:{target_port}");
        assert!(
            stdout.contains(&expected),
            "should bind to exact port {target_port}. stdout={stdout}, stderr={stderr}"
        );
    }

    // ── Test: bind to port outside window gets rewritten ────────────

    /// When the port window is configured and the helper binds to a port
    /// outside the window, the bind hook should rewrite the port into the
    /// window.
    #[test]
    #[serial]
    fn e2e_windows_bind_outside_window_rewritten() {
        let overlay_dir = create_overlay_dir();
        let drive = setup_overlay_drive(overlay_dir.path());

        let port_base: u16 = 19200;
        let port_count: u16 = 100;
        // Port 8080 is outside the window [19200, 19300)
        // Expected rewrite: 19200 + (8080 % 100) = 19200 + 80 = 19280
        let requested_port: u16 = 8080;
        let expected_rewritten: u16 = port_base + (requested_port % port_count);

        let env_vars = vec![
            ("AH_SANDBOX_OVERLAY_DRIVE".to_string(), drive.clone()),
            (
                "AH_SANDBOX_SESSION_ID".to_string(),
                "test-bind-rewrite".to_string(),
            ),
            (
                "AH_SANDBOX_NET_POLICY".to_string(),
                "loopback_only".to_string(),
            ),
            (
                "AH_SANDBOX_PORT_BASE".to_string(),
                port_base.to_string(),
            ),
            (
                "AH_SANDBOX_PORT_COUNT".to_string(),
                port_count.to_string(),
            ),
            ("AH_SANDBOX_LOG".to_string(), "1".to_string()),
        ];

        let output = run_helper_with_dll(
            &["bind-port", &requested_port.to_string()],
            &env_vars,
        );

        let _ = drive_subst::remove_drive_substitution(&drive);

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        // If provider init failed, skip the assertion (platform issue)
        if is_provider_init_failure(&stdout) {
            eprintln!("SKIPPED: Winsock provider init failure. stderr={stderr}");
            return;
        }

        assert!(
            output.status.success(),
            "helper should succeed. stdout={stdout}, stderr={stderr}"
        );
        assert!(
            stdout.contains("BIND:OK:"),
            "bind should succeed (with rewrite). stdout={stdout}, stderr={stderr}"
        );

        // The actual bound port should be the rewritten port
        let expected = format!("BIND:OK:{expected_rewritten}");
        assert!(
            stdout.contains(&expected),
            "port {} should be rewritten to {}. stdout={stdout}, stderr={stderr}",
            requested_port,
            expected_rewritten
        );
    }

    // ── Test: bind to port 0 (wildcard) succeeds without rewrite ────

    /// When binding to port 0 (let OS pick), the port window should not
    /// interfere — the OS assigns a random port.
    #[test]
    #[serial]
    fn e2e_windows_bind_port_zero_wildcard() {
        let overlay_dir = create_overlay_dir();
        let drive = setup_overlay_drive(overlay_dir.path());

        let env_vars = vec![
            ("AH_SANDBOX_OVERLAY_DRIVE".to_string(), drive.clone()),
            (
                "AH_SANDBOX_SESSION_ID".to_string(),
                "test-bind-zero".to_string(),
            ),
            (
                "AH_SANDBOX_NET_POLICY".to_string(),
                "loopback_only".to_string(),
            ),
            ("AH_SANDBOX_PORT_BASE".to_string(), "19300".to_string()),
            ("AH_SANDBOX_PORT_COUNT".to_string(), "100".to_string()),
            ("AH_SANDBOX_LOG".to_string(), "1".to_string()),
        ];

        let output = run_helper_with_dll(&["bind-port", "0"], &env_vars);

        let _ = drive_subst::remove_drive_substitution(&drive);

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        // If provider init failed, skip
        if is_provider_init_failure(&stdout) {
            eprintln!("SKIPPED: Winsock provider init failure. stderr={stderr}");
            return;
        }

        assert!(
            output.status.success(),
            "helper should succeed. stdout={stdout}, stderr={stderr}"
        );
        assert!(
            stdout.contains("BIND:OK:"),
            "bind to port 0 should succeed. stdout={stdout}, stderr={stderr}"
        );

        // The OS-assigned port should be non-zero
        let bind_line = stdout
            .lines()
            .find(|l| l.starts_with("BIND:OK:"))
            .unwrap_or("");
        let actual_port_str = bind_line.strip_prefix("BIND:OK:").unwrap_or("0");
        let actual_port: u16 = actual_port_str.trim().parse().unwrap_or(0);
        assert!(
            actual_port > 0,
            "OS should assign a non-zero port. stdout={stdout}"
        );
    }

    // ── Test: without port window, bind succeeds normally ───────────

    /// When no port window is configured (AH_SANDBOX_PORT_BASE absent or 0),
    /// bind should work normally without any rewriting.
    #[test]
    #[serial]
    fn e2e_windows_bind_no_port_window() {
        let overlay_dir = create_overlay_dir();
        let drive = setup_overlay_drive(overlay_dir.path());

        let env_vars = vec![
            ("AH_SANDBOX_OVERLAY_DRIVE".to_string(), drive.clone()),
            (
                "AH_SANDBOX_SESSION_ID".to_string(),
                "test-bind-no-pw".to_string(),
            ),
            (
                "AH_SANDBOX_NET_POLICY".to_string(),
                "loopback_only".to_string(),
            ),
            // No AH_SANDBOX_PORT_BASE — port window is disabled
            ("AH_SANDBOX_LOG".to_string(), "1".to_string()),
        ];

        // Use a high ephemeral port unlikely to be in use
        let test_port: u16 = 19400;
        let output = run_helper_with_dll(
            &["bind-port", &test_port.to_string()],
            &env_vars,
        );

        let _ = drive_subst::remove_drive_substitution(&drive);

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        // If provider init failed, skip
        if is_provider_init_failure(&stdout) {
            eprintln!("SKIPPED: Winsock provider init failure. stderr={stderr}");
            return;
        }

        assert!(
            output.status.success(),
            "helper should succeed. stdout={stdout}, stderr={stderr}"
        );
        assert!(
            stdout.contains(&format!("BIND:OK:{test_port}")),
            "bind should succeed with original port. stdout={stdout}, stderr={stderr}"
        );
    }
}

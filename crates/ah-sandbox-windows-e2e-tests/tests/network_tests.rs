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
        assert!(port_in_window(10000, base, count)); // inclusive lower
        assert!(port_in_window(10099, base, count)); // last in window
        assert!(!port_in_window(10100, base, count)); // exclusive upper
        assert!(!port_in_window(9999, base, count)); // below window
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
                port,
                rewritten,
                base,
                base + count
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
    fn run_helper_with_dll(args: &[&str], env_vars: &[(String, String)]) -> std::process::Output {
        let dll_path = find_shim_dll_path();
        let helper_path = find_helper_path();
        inject::launch_with_dll(&helper_path, args, &dll_path, env_vars, None, 30_000)
            .expect("failed to launch helper with DLL")
    }

    /// Assert that Winsock actually came up inside the sandboxed process.
    ///
    /// Spec: `specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md` §7 makes
    /// the sandbox responsible for network *policy* — default-deny egress,
    /// `--allow-network` for outbound (§7.1), and the localhost port-window
    /// strategies of §7.2 that the tests below exercise. Every one of those
    /// presumes a sandboxed process can still create sockets, so "the shim
    /// does not disturb Winsock's own initialisation" is part of the
    /// contract, not an environmental nicety.
    ///
    /// This used to be a bare `eprintln!("SKIPPED: …"); return`, and it fired
    /// on every run: a non-empty `AH_SANDBOX_OVERLAY_DRIVE` activates the
    /// shim's path rewriter, which redirected the NT loader's open of
    /// `%SystemRoot%\System32\mswsock.dll` — the Winsock2 service provider
    /// that `socket()` loads lazily on a process's first socket — into the
    /// session overlay, where no copy of Windows exists. `socket()` then
    /// failed with `WSAEPROVIDERFAILEDINIT` (10106) and all four port-window
    /// tests returned before asserting anything. Failing loudly here is what
    /// keeps that regression visible.
    fn assert_winsock_initialized(stdout: &str, stderr: &str) {
        assert!(
            !stdout.contains("PROVIDER_INIT_FAILED")
                && !stdout.contains("BIND:FAILED:WSAStartup")
                && !stdout.contains("BIND:FAILED:socket()"),
            "Winsock failed to initialise inside the sandbox, so no network \
             policy from Local-Sandboxing-on-Windows.md §7 can be enforced or \
             even exercised. `socket()` failing with WSAEPROVIDERFAILEDINIT \
             (10106) means the path rewriter redirected a lazily-loaded \
             system provider DLL into the overlay drive. \
             stdout={stdout}, stderr={stderr}"
        );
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
            ("AH_SANDBOX_PORT_BASE".to_string(), port_base.to_string()),
            ("AH_SANDBOX_PORT_COUNT".to_string(), port_count.to_string()),
            ("AH_SANDBOX_LOG".to_string(), "1".to_string()),
        ];

        let output = run_helper_with_dll(&["bind-port", &target_port.to_string()], &env_vars);

        let _ = drive_subst::remove_drive_substitution(&drive);

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert_winsock_initialized(&stdout, &stderr);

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
            ("AH_SANDBOX_PORT_BASE".to_string(), port_base.to_string()),
            ("AH_SANDBOX_PORT_COUNT".to_string(), port_count.to_string()),
            ("AH_SANDBOX_LOG".to_string(), "1".to_string()),
        ];

        let output = run_helper_with_dll(&["bind-port", &requested_port.to_string()], &env_vars);

        let _ = drive_subst::remove_drive_substitution(&drive);

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert_winsock_initialized(&stdout, &stderr);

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

        assert_winsock_initialized(&stdout, &stderr);

        assert!(
            output.status.success(),
            "helper should succeed. stdout={stdout}, stderr={stderr}"
        );
        assert!(
            stdout.contains("BIND:OK:"),
            "bind to port 0 should succeed. stdout={stdout}, stderr={stderr}"
        );

        // The OS-assigned port should be non-zero
        let bind_line = stdout.lines().find(|l| l.starts_with("BIND:OK:")).unwrap_or("");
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
        let output = run_helper_with_dll(&["bind-port", &test_port.to_string()], &env_vars);

        let _ = drive_subst::remove_drive_substitution(&drive);

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert_winsock_initialized(&stdout, &stderr);

        assert!(
            output.status.success(),
            "helper should succeed. stdout={stdout}, stderr={stderr}"
        );
        assert!(
            stdout.contains(&format!("BIND:OK:{test_port}")),
            "bind should succeed with original port. stdout={stdout}, stderr={stderr}"
        );
    }

    // ── Test: the overlay drive must not break lazy system-DLL loads ─

    /// Named regression coverage for the defect the four tests above used to
    /// hide behind a silent skip.
    ///
    /// An active `AH_SANDBOX_OVERLAY_DRIVE` initializes the shim's path
    /// rewriter. Before the fix, the rewriter redirected *every* drive-letter
    /// open — including the NT image loader's own — into the overlay. The
    /// Winsock2 catalog loads its service provider,
    /// `%SystemRoot%\System32\mswsock.dll`, on the first `socket()` call a
    /// process makes, long after `main()` has started; that open became
    /// `<overlay>:\C\Windows\System32\mswsock.dll`, which does not exist, and
    /// `socket()` returned `WSAEPROVIDERFAILEDINIT` (10106). Networking was
    /// therefore impossible in every overlay-drive sandbox, which no amount of
    /// network *policy* (spec §7) can be layered on top of.
    ///
    /// This test states the property directly and independently of the port
    /// window: with the overlay drive live, a sandboxed process can still
    /// create a socket and reach the policy layer. The sibling
    /// `windows_network_policy_e2e_tests` module deliberately runs with an
    /// EMPTY overlay drive, so without this test nothing exercises Winsock
    /// with the path rewriter switched on.
    ///
    /// The connection itself is expected to be refused (nothing listens on
    /// port 1); what must not appear is a provider-init failure.
    #[test]
    #[serial]
    fn e2e_windows_overlay_drive_does_not_break_winsock_provider_init() {
        let overlay_dir = create_overlay_dir();
        let drive = setup_overlay_drive(overlay_dir.path());

        let env_vars = vec![
            ("AH_SANDBOX_OVERLAY_DRIVE".to_string(), drive.clone()),
            (
                "AH_SANDBOX_SESSION_ID".to_string(),
                "test-overlay-winsock".to_string(),
            ),
            (
                "AH_SANDBOX_NET_POLICY".to_string(),
                "loopback_only".to_string(),
            ),
            ("AH_SANDBOX_LOG".to_string(), "1".to_string()),
        ];

        let output = run_helper_with_dll(&["connect", "127.0.0.1", "1"], &env_vars);

        let _ = drive_subst::remove_drive_substitution(&drive);

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert!(
            !stdout.contains("PROVIDER_INIT_FAILED"),
            "with the overlay drive active the sandboxed process could not \
             create a socket at all: the path rewriter redirected the Winsock \
             service-provider DLL into the overlay. Nothing in \
             Local-Sandboxing-on-Windows.md §7 is implementable in that state. \
             stdout={stdout}, stderr={stderr}"
        );
        assert!(
            stdout.contains("CONNECT:"),
            "the helper must have reached the connect attempt. \
             stdout={stdout}, stderr={stderr}"
        );
        assert!(
            !stdout.contains("CONNECT:BLOCKED:WSAEACCES"),
            "loopback_only must not deny loopback — the sandboxed agent reaches \
             its LLM proxy there. stdout={stdout}, stderr={stderr}"
        );
    }
}

// ── Network-policy enforcement + propagation (Windows only) ─────────────────

/// Regression coverage for the two defects that left the Windows
/// `NetworkIsolated` sandbox profile completely unenforced.
///
/// 1. **Policy plumbing.** `AH_SANDBOX_NET_POLICY` drives the Winsock hooks in
///    `ah-sandbox-interpose-shim/src/hooks_net.rs`. Nothing in `ah` used to set
///    it, and there was no spelling that meant "allow", so `--allow-network`
///    could not be honoured in either direction.
///
/// 2. **Child propagation.** The hooks live in Detours trampolines inside ONE
///    process image. Until the shim re-injected itself via its `CreateProcessW`
///    hook, a sandboxed process was blocked while anything it spawned was not,
///    so an agent escaped network isolation just by shelling out.
///
/// Spec: `specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md` section 6
/// ("no network capability unless `--allow-network` is set"), section 7.1
/// (default posture plus `--allow-network` semantics) and section 4 (the
/// interpose DLL is the primary isolation mechanism for the whole sandboxed
/// process tree, not just its root).
#[cfg(target_os = "windows")]
mod windows_network_policy_e2e_tests {
    use ah_sandbox_windows_e2e_tests::inject;
    use ah_sandbox_windows_e2e_tests::{find_helper_path, find_shim_dll_path};
    use serial_test::serial;

    /// A routable off-host address. Nothing is expected to answer: every
    /// assertion below keys off the policy's own `WSAEACCES` rather than off
    /// reachability, so these tests do not require working internet.
    const OFF_HOST_IP: &str = "8.8.8.8";
    const OFF_HOST_PORT: &str = "53";

    /// Launch the helper with the shim injected, the given net policy, and the
    /// FULL parent environment.
    ///
    /// Inheriting the parent environment matters: with a near-empty block the
    /// child cannot initialize Winsock at all, so every case would look
    /// "blocked" and the allow-side assertions would pass vacuously.
    fn run_with_env(args: &[&str], extra: &[(&str, &str)]) -> std::process::Output {
        let mut env_vars: Vec<(String, String)> =
            std::env::vars().filter(|(key, _)| !key.starts_with("AH_SANDBOX_")).collect();
        // An EMPTY overlay drive is the shim's "sandboxed, but no filesystem
        // redirection" mode: `SandboxConfig::from_env` reports a live sandbox
        // while the path rewriter stays uninitialized.
        env_vars.push(("AH_SANDBOX_OVERLAY_DRIVE".to_string(), String::new()));
        env_vars.push((
            "AH_SANDBOX_SESSION_ID".to_string(),
            format!("net-policy-{}", std::process::id()),
        ));
        for (key, value) in extra {
            env_vars.push(((*key).to_string(), (*value).to_string()));
        }

        inject::launch_with_dll(
            &find_helper_path(),
            args,
            &find_shim_dll_path(),
            &env_vars,
            None,
            60_000,
        )
        .expect("failed to launch helper with DLL")
    }

    fn run_with_policy(args: &[&str], policy: &str) -> std::process::Output {
        run_with_env(args, &[("AH_SANDBOX_NET_POLICY", policy)])
    }

    /// `WSAEACCES` is the code the policy hooks return.
    fn denied_by_policy(stdout: &str) -> bool {
        stdout.contains("CONNECT:BLOCKED:WSAEACCES")
    }

    /// Winsock must come up. A sandbox in which no socket can be created
    /// cannot enforce — or be shown to enforce — any of the network policy of
    /// `Local-Sandboxing-on-Windows.md` §7: every `denied_by_policy` assertion
    /// below would be vacuously true and every allow-side assertion vacuously
    /// false. This was a silent `return` until the overlay-drive path-rewriter
    /// defect that broke Winsock provider init was fixed; asserting keeps a
    /// recurrence from quietly emptying this whole module.
    fn assert_winsock_initialized(stdout: &str, stderr: &str) {
        assert!(
            !stdout.contains("PROVIDER_INIT_FAILED"),
            "Winsock failed to initialise inside the sandbox, so this test proves \
             nothing about network policy. stdout={stdout}, stderr={stderr}"
        );
    }

    // ── Policy plumbing ─────────────────────────────────────────────

    /// `loopback_only` (what `--allow-network false` selects) must refuse an
    /// off-host destination.
    #[test]
    #[serial]
    fn e2e_loopback_only_policy_denies_off_host_connect() {
        let output = run_with_policy(&["connect", OFF_HOST_IP, OFF_HOST_PORT], "loopback_only");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert_winsock_initialized(&stdout, &stderr);
        assert!(
            denied_by_policy(&stdout),
            "loopback_only must deny an off-host connect. stdout={stdout}, stderr={stderr}"
        );
    }

    /// `block_all` must also refuse it.
    #[test]
    #[serial]
    fn e2e_block_all_policy_denies_off_host_connect() {
        let output = run_with_policy(&["connect", OFF_HOST_IP, OFF_HOST_PORT], "block_all");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert_winsock_initialized(&stdout, &stderr);
        assert!(
            denied_by_policy(&stdout),
            "block_all must deny an off-host connect. stdout={stdout}, stderr={stderr}"
        );
    }

    /// `allow_all` (what `--allow-network true` selects) must NOT refuse it.
    ///
    /// Asserted as "the policy did not reject it" rather than "the connection
    /// succeeded", so the test states a property of the sandbox rather than of
    /// whatever network the test host happens to have.
    #[test]
    #[serial]
    fn e2e_allow_all_policy_permits_off_host_connect() {
        let output = run_with_policy(&["connect", OFF_HOST_IP, OFF_HOST_PORT], "allow_all");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert_winsock_initialized(&stdout, &stderr);
        assert!(
            !denied_by_policy(&stdout),
            "allow_all must not deny an off-host connect, otherwise \
             --allow-network true cannot be honoured. stdout={stdout}, stderr={stderr}"
        );
    }

    /// An UNSET policy must fail closed.
    ///
    /// A launcher that injects the shim but forgets the policy variable must
    /// end up isolated, never wide open.
    #[test]
    #[serial]
    fn e2e_unset_policy_fails_closed() {
        let output = run_with_env(&["connect", OFF_HOST_IP, OFF_HOST_PORT], &[]);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert_winsock_initialized(&stdout, &stderr);
        assert!(
            denied_by_policy(&stdout),
            "a sandbox with no AH_SANDBOX_NET_POLICY must fail closed. \
             stdout={stdout}, stderr={stderr}"
        );
    }

    /// An UNRECOGNIZED policy spelling must also fail closed.
    #[test]
    #[serial]
    fn e2e_unknown_policy_spelling_fails_closed() {
        let output = run_with_policy(&["connect", OFF_HOST_IP, OFF_HOST_PORT], "wide-open-please");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert_winsock_initialized(&stdout, &stderr);
        assert!(
            denied_by_policy(&stdout),
            "an unrecognized AH_SANDBOX_NET_POLICY must fail closed. \
             stdout={stdout}, stderr={stderr}"
        );
    }

    /// Loopback must stay reachable under `loopback_only`.
    ///
    /// The sandboxed agent talks to its LLM proxy on `127.0.0.1`, so
    /// over-blocking here would break every sandboxed session. The connection
    /// itself is expected to be refused (nothing listens on port 1); what must
    /// NOT appear is the policy's own `WSAEACCES`.
    #[test]
    #[serial]
    fn e2e_loopback_only_still_permits_loopback() {
        let output = run_with_policy(&["connect", "127.0.0.1", "1"], "loopback_only");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert_winsock_initialized(&stdout, &stderr);
        assert!(
            !denied_by_policy(&stdout),
            "loopback_only must not deny loopback, the sandboxed agent reaches \
             its LLM proxy there. stdout={stdout}, stderr={stderr}"
        );
    }

    // ── Child propagation ───────────────────────────────────────────

    /// The policy must hold one process deeper.
    ///
    /// This is the isolation-bypass regression: the helper spawns a child that
    /// performs the same connect. Before the shim re-injected itself into
    /// children, the parent was blocked and the child was not, so any agent
    /// could escape network isolation simply by shelling out.
    #[test]
    #[serial]
    fn e2e_policy_propagates_to_child_processes() {
        let output = run_with_policy(
            &["spawn-connect", OFF_HOST_IP, OFF_HOST_PORT],
            "loopback_only",
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert_winsock_initialized(&stdout, &stderr);

        assert!(
            stdout.contains("CHILD:"),
            "the helper must have reported a child result. stdout={stdout}, stderr={stderr}"
        );
        assert!(
            stdout.contains("CHILD:CONNECT:BLOCKED:WSAEACCES"),
            "network policy MUST be enforced in child processes too, otherwise \
             isolation is escaped by spawning a helper. stdout={stdout}, stderr={stderr}"
        );
    }

    /// The child must be permitted when the policy allows it, proving the
    /// propagated hooks carry the CONFIGURED policy rather than a hardcoded
    /// deny.
    #[test]
    #[serial]
    fn e2e_allow_all_propagates_permission_to_child_processes() {
        let output = run_with_policy(&["spawn-connect", OFF_HOST_IP, OFF_HOST_PORT], "allow_all");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert_winsock_initialized(&stdout, &stderr);

        assert!(
            stdout.contains("CHILD:"),
            "the helper must have reported a child result. stdout={stdout}, stderr={stderr}"
        );
        assert!(
            !stdout.contains("CHILD:CONNECT:BLOCKED:WSAEACCES"),
            "allow_all must propagate as ALLOW, not as a blanket deny. \
             stdout={stdout}, stderr={stderr}"
        );
    }
}

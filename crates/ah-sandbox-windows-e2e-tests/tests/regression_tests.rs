// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression tests for path bypass attempts and shim robustness.
//!
//! These tests verify that the interpose shim correctly handles path
//! manipulation attempts that could be used to escape the sandbox overlay.
//!
//! Unit-level path rewrite tests live in `ah-sandbox-interpose-shim/src/path_rewrite.rs`.
//! This file contains end-to-end tests that exercise the full hook chain
//! through the test helper binary with DLL injection.

#[cfg(target_os = "windows")]
mod windows_regression_tests {
    use ah_sandbox_windows::drive_subst;
    use ah_sandbox_windows_e2e_tests::{
        create_overlay_dir, find_helper_path, find_shim_dll_path, place_overlay_file,
    };
    use ah_sandbox_windows_e2e_tests::inject;
    use serial_test::serial;

    // ── Helpers ─────────────────────────────────────────────────────────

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

    // ── E2E: Dot-dot traversal is contained ─────────────────────────────

    /// Verify that `..` path components inside the sandbox stay within the
    /// overlay. When a sandboxed process tries to access
    /// `C:\Users\..\..\..\Windows\System32\cmd.exe`, the shim rewrites the
    /// entire path to the overlay drive. The OS then resolves `..` within
    /// the overlay, which does not map back to host `C:\Windows`.
    #[test]
    #[serial]
    fn e2e_windows_dot_dot_traversal_contained() {
        let overlay_dir = create_overlay_dir();
        let drive = setup_overlay_drive(overlay_dir.path());

        let env_vars = vec![
            ("AH_SANDBOX_OVERLAY_DRIVE".to_string(), drive.clone()),
            (
                "AH_SANDBOX_SESSION_ID".to_string(),
                "test-dotdot".to_string(),
            ),
            ("AH_SANDBOX_LOG".to_string(), "1".to_string()),
        ];

        // Try to access a path with .. traversal — this goes through
        // CreateFileW which the shim hooks. The rewrite will map it to
        // the overlay, where the file does not exist, so we expect failure.
        let output = run_helper_with_dll(
            &["createfile", r"C:\Users\..\..\Windows\System32\cmd.exe"],
            &env_vars,
        );

        let _ = drive_subst::remove_drive_substitution(&drive);

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        // The file should NOT be found in the overlay (it doesn't exist there).
        // If the path bypass succeeded, the process would find the real cmd.exe.
        // A failure here is the correct outcome: the path was rewritten to the
        // overlay where cmd.exe does not exist.
        assert!(
            !stdout.contains("CONTENT:"),
            "dot-dot traversal should NOT find host file. stdout={stdout}, stderr={stderr}"
        );
    }

    // ── E2E: File read through overlay proves rewrite works ──────────────

    /// Verify that a file placed in the overlay can be read through the
    /// sandboxed helper, confirming the hook chain is active.
    #[test]
    #[serial]
    fn e2e_windows_overlay_read_confirms_hooks() {
        let overlay_dir = create_overlay_dir();
        let test_content = b"regression-overlay-test-data";
        place_overlay_file(overlay_dir.path(), "C", "regression_check.txt", test_content);

        let drive = setup_overlay_drive(overlay_dir.path());

        let env_vars = vec![
            ("AH_SANDBOX_OVERLAY_DRIVE".to_string(), drive.clone()),
            (
                "AH_SANDBOX_SESSION_ID".to_string(),
                "test-overlay-read".to_string(),
            ),
            ("AH_SANDBOX_LOG".to_string(), "1".to_string()),
        ];

        let output =
            run_helper_with_dll(&["createfile", r"C:\regression_check.txt"], &env_vars);

        let _ = drive_subst::remove_drive_substitution(&drive);

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert!(
            output.status.success(),
            "helper should succeed. stdout={stdout}, stderr={stderr}"
        );
        assert!(
            stdout.contains("CONTENT:regression-overlay-test-data"),
            "should read overlay content. stdout={stdout}, stderr={stderr}"
        );
    }

    // ── E2E: Extended-length path (\\?\) rewrite ────────────────────────

    /// Verify that extended-length paths (\\?\C:\...) are correctly rewritten
    /// through the hook chain.
    #[test]
    #[serial]
    fn e2e_windows_extended_length_path_rewrite() {
        let overlay_dir = create_overlay_dir();
        let test_content = b"extended-length-test-data";
        place_overlay_file(overlay_dir.path(), "C", "extpath.txt", test_content);

        let drive = setup_overlay_drive(overlay_dir.path());

        let env_vars = vec![
            ("AH_SANDBOX_OVERLAY_DRIVE".to_string(), drive.clone()),
            (
                "AH_SANDBOX_SESSION_ID".to_string(),
                "test-extpath".to_string(),
            ),
            ("AH_SANDBOX_LOG".to_string(), "1".to_string()),
        ];

        // Use ntcreatefile which prepends \\?\ prefix
        let output =
            run_helper_with_dll(&["ntcreatefile", r"C:\extpath.txt"], &env_vars);

        let _ = drive_subst::remove_drive_substitution(&drive);

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert!(
            output.status.success(),
            "helper should succeed. stdout={stdout}, stderr={stderr}"
        );
        assert!(
            stdout.contains("CONTENT:extended-length-test-data"),
            "should read content via extended-length path. stdout={stdout}, stderr={stderr}"
        );
    }

    // ── E2E: Long path (260+ chars) handled ─────────────────────────────

    /// Verify that very long paths (beyond MAX_PATH = 260 chars) are handled
    /// correctly by the shim. We create a deeply nested overlay structure.
    #[test]
    #[serial]
    fn e2e_windows_long_path_handled() {
        let overlay_dir = create_overlay_dir();

        // Build a long relative path within the overlay. Each segment is
        // 20 chars, we need ~15 segments to exceed 260 total chars.
        let mut long_rel = String::new();
        for i in 0..15 {
            if !long_rel.is_empty() {
                long_rel.push('\\');
            }
            long_rel.push_str(&format!("segment_{:02}_abcdefgh", i));
        }
        long_rel.push_str("\\longfile.txt");

        let test_content = b"long-path-test-data";
        place_overlay_file(overlay_dir.path(), "C", &long_rel.replace('\\', "/"), test_content);

        let drive = setup_overlay_drive(overlay_dir.path());

        let env_vars = vec![
            ("AH_SANDBOX_OVERLAY_DRIVE".to_string(), drive.clone()),
            (
                "AH_SANDBOX_SESSION_ID".to_string(),
                "test-longpath".to_string(),
            ),
            ("AH_SANDBOX_LOG".to_string(), "1".to_string()),
        ];

        let access_path = format!(r"C:\{}", long_rel);
        assert!(
            access_path.len() > 260,
            "test path should exceed MAX_PATH, got {} chars",
            access_path.len()
        );

        // Use ntcreatefile which handles extended-length paths
        let output = run_helper_with_dll(&["ntcreatefile", &access_path], &env_vars);

        let _ = drive_subst::remove_drive_substitution(&drive);

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert!(
            output.status.success(),
            "helper should succeed with long path. stdout={stdout}, stderr={stderr}"
        );
        assert!(
            stdout.contains("CONTENT:long-path-test-data"),
            "should read content from long overlay path. stdout={stdout}, stderr={stderr}"
        );
    }

    // ── E2E: Concurrent hook safety ─────────────────────────────────────

    /// Verify that multiple threads accessing hooked APIs simultaneously
    /// don't cause crashes or data corruption. This test launches multiple
    /// helper processes in parallel.
    #[test]
    #[serial]
    fn e2e_windows_concurrent_hook_safety() {
        let overlay_dir = create_overlay_dir();

        // Create several overlay files
        for i in 0..4 {
            let content = format!("concurrent-test-{i}");
            let name = format!("concurrent_{i}.txt");
            place_overlay_file(
                overlay_dir.path(),
                "C",
                &name,
                content.as_bytes(),
            );
        }

        let drive = setup_overlay_drive(overlay_dir.path());

        let env_vars = vec![
            ("AH_SANDBOX_OVERLAY_DRIVE".to_string(), drive.clone()),
            (
                "AH_SANDBOX_SESSION_ID".to_string(),
                "test-concurrent".to_string(),
            ),
            ("AH_SANDBOX_LOG".to_string(), "0".to_string()),
        ];

        // Launch 4 parallel helper processes, each reading a different file
        let dll_path = find_shim_dll_path();
        let helper_path = find_helper_path();

        let handles: Vec<_> = (0..4)
            .map(|i| {
                let dll = dll_path.clone();
                let helper = helper_path.clone();
                let envs = env_vars.clone();
                let file_path = format!(r"C:\concurrent_{}.txt", i);
                std::thread::spawn(move || {
                    inject::launch_with_dll(
                        &helper,
                        &["createfile", &file_path],
                        &dll,
                        &envs,
                        None,
                        30_000,
                    )
                })
            })
            .collect();

        let results: Vec<_> = handles
            .into_iter()
            .map(|h| h.join().expect("thread panicked"))
            .collect();

        let _ = drive_subst::remove_drive_substitution(&drive);

        // All processes should have succeeded
        for (i, result) in results.iter().enumerate() {
            let output = result
                .as_ref()
                .unwrap_or_else(|e| panic!("helper {i} failed: {e}"));
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                output.status.success(),
                "helper {i} should succeed. stdout={stdout}, stderr={stderr}"
            );
            let expected = format!("CONTENT:concurrent-test-{i}");
            assert!(
                stdout.contains(&expected),
                "helper {i} should read its file. stdout={stdout}, stderr={stderr}"
            );
        }
    }

    // ── E2E: Write-then-read in overlay ─────────────────────────────────

    /// Verify that a file written inside the sandbox goes to the overlay,
    /// and can be read back from the overlay path.
    #[test]
    #[serial]
    fn e2e_windows_write_stays_in_overlay() {
        let overlay_dir = create_overlay_dir();
        let drive = setup_overlay_drive(overlay_dir.path());

        let env_vars = vec![
            ("AH_SANDBOX_OVERLAY_DRIVE".to_string(), drive.clone()),
            (
                "AH_SANDBOX_SESSION_ID".to_string(),
                "test-write-overlay".to_string(),
            ),
            ("AH_SANDBOX_LOG".to_string(), "1".to_string()),
        ];

        // Write a file at C:\regression_write.txt — should end up in overlay
        let output = run_helper_with_dll(
            &["write-file", r"C:\regression_write.txt", "written-inside-sandbox"],
            &env_vars,
        );

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "write should succeed. stdout={stdout}, stderr={stderr}"
        );

        // Now verify the file exists in the overlay directory (not on host C:\)
        let overlay_file = overlay_dir.path().join("C").join("regression_write.txt");
        assert!(
            overlay_file.exists(),
            "written file should appear in overlay at {}",
            overlay_file.display()
        );

        let content = std::fs::read_to_string(&overlay_file)
            .expect("should be able to read overlay file");
        assert_eq!(
            content, "written-inside-sandbox",
            "overlay file content should match what was written"
        );

        // Verify the file does NOT exist at the real host path
        assert!(
            !std::path::Path::new(r"C:\regression_write.txt").exists(),
            "file should NOT exist at real host path C:\\regression_write.txt"
        );

        let _ = drive_subst::remove_drive_substitution(&drive);
    }
}

// Non-Windows: provide empty test module so the file compiles everywhere.
#[cfg(not(target_os = "windows"))]
mod non_windows_placeholder {
    #[test]
    fn regression_tests_skipped_on_non_windows() {
        // E2E regression tests are Windows-only. This placeholder ensures
        // the test file compiles on other platforms without failing.
    }
}

// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M6 tests for package manager caches, path classification, machine-scope
//! installer denial, and virtualization configuration.
//!
//! Cross-platform unit tests exercise the cache path database, path classifier,
//! and virtualization config types. Windows-specific e2e tests verify that
//! pre-approved cache paths are allowed and blacklisted machine-scope paths
//! are denied when the sandbox is active.

// ── Cross-platform unit tests ────────────────────────────────────────────────

#[cfg(test)]
mod cache_unit_tests {
    use ah_sandbox_windows::cache_paths::{
        self, CachePathEntry, KNOWN_CACHES, MACHINE_SCOPE_BLACKLIST, ResolvedCache,
    };
    use ah_sandbox_windows::path_classifier::{PathCategory, PathClassifier};
    use ah_sandbox_windows::virtualization::{ContainerMode, VirtualizationConfig, VmMode};

    #[test]
    fn test_known_caches_has_entries() {
        assert!(
            !KNOWN_CACHES.is_empty(),
            "KNOWN_CACHES should have at least one entry"
        );
    }

    #[test]
    fn test_machine_scope_blacklist_has_entries() {
        assert!(
            !MACHINE_SCOPE_BLACKLIST.is_empty(),
            "MACHINE_SCOPE_BLACKLIST should have at least one entry"
        );
    }

    #[test]
    fn test_known_caches_contains_cargo() {
        let cargo = KNOWN_CACHES.iter().find(|c| c.name == "Cargo");
        assert!(cargo.is_some(), "should contain Cargo cache entry");
        let cargo = cargo.cloned().unwrap_or(CachePathEntry {
            name: "",
            env_var: None,
            default_path: "",
        });
        assert_eq!(cargo.env_var, Some("CARGO_HOME"));
    }

    #[test]
    fn test_resolve_path_with_env_var() {
        std::env::set_var("AH_CACHE_TEST_VAR", r"C:\TestDir");
        let result = cache_paths::resolve_path(r"%AH_CACHE_TEST_VAR%\subpath");
        assert_eq!(result, Some(r"C:\TestDir\subpath".to_string()));
        std::env::remove_var("AH_CACHE_TEST_VAR");
    }

    #[test]
    fn test_resolve_path_missing_env_var() {
        std::env::remove_var("AH_CACHE_NONEXISTENT_VAR");
        let result = cache_paths::resolve_path(r"%AH_CACHE_NONEXISTENT_VAR%\subpath");
        assert!(result.is_none());
    }

    #[test]
    fn test_resolve_path_literal() {
        let result = cache_paths::resolve_path(r"C:\Windows\Installer");
        assert_eq!(result, Some(r"C:\Windows\Installer".to_string()));
    }

    #[test]
    fn test_resolve_all_cache_paths_returns_results() {
        // Set a known env var to ensure at least one cache resolves
        std::env::set_var("CARGO_HOME", r"C:\test\.cargo");
        let caches = cache_paths::resolve_all_cache_paths();
        assert!(!caches.is_empty(), "should resolve at least one cache path");
        let cargo = caches.iter().find(|c| c.name == "Cargo");
        assert!(cargo.is_some(), "should find Cargo in resolved caches");
        std::env::remove_var("CARGO_HOME");
    }

    #[test]
    fn test_resolve_blacklist_paths_includes_installer() {
        let paths = cache_paths::resolve_blacklist_paths();
        assert!(
            paths.iter().any(|p| p.contains("Installer")),
            "should include C:\\Windows\\Installer (literal path, always resolves)"
        );
    }

    // ── Path classifier tests ────────────────────────────────────────────

    #[test]
    fn test_path_classifier_cache_hit() {
        let classifier = PathClassifier::with_config(
            vec![ResolvedCache {
                name: "Cargo".to_string(),
                path: r"C:\Users\test\.cargo".to_string(),
            }],
            vec![],
            vec![],
        );
        assert_eq!(
            classifier.classify(r"C:\Users\test\.cargo\registry"),
            PathCategory::CacheOverlay
        );
    }

    #[test]
    fn test_path_classifier_blacklist() {
        let classifier = PathClassifier::with_config(
            vec![],
            vec![r"C:\ProgramData\chocolatey".to_string()],
            vec![],
        );
        assert_eq!(
            classifier.classify(r"C:\ProgramData\chocolatey\bin\tool.exe"),
            PathCategory::Blacklisted
        );
    }

    #[test]
    fn test_path_classifier_unknown() {
        let classifier = PathClassifier::with_config(vec![], vec![], vec![]);
        assert_eq!(
            classifier.classify(r"C:\random\path\file.txt"),
            PathCategory::Unknown
        );
    }

    #[test]
    fn test_path_classifier_persistent() {
        let classifier =
            PathClassifier::with_config(vec![], vec![], vec![r"D:\persistent\output".to_string()]);
        assert_eq!(
            classifier.classify(r"D:\persistent\output\result.txt"),
            PathCategory::PersistentCarveOut
        );
    }

    #[test]
    fn test_path_classifier_blacklist_priority() {
        // Blacklist should take priority over cache overlay
        let classifier = PathClassifier::with_config(
            vec![ResolvedCache {
                name: "conflict".to_string(),
                path: r"C:\conflict\cache".to_string(),
            }],
            vec![r"C:\conflict".to_string()],
            vec![],
        );
        assert_eq!(
            classifier.classify(r"C:\conflict\cache\pkg"),
            PathCategory::Blacklisted,
            "blacklist should take priority over cache overlay"
        );
    }

    // ── Container/VM config tests ────────────────────────────────────────

    #[test]
    fn test_container_mode_disabled_blacklists_pipes() {
        let config = VirtualizationConfig {
            container_mode: ContainerMode::Disabled,
            vm_mode: VmMode::Disabled,
        };
        let paths = config.blacklisted_paths();
        assert!(
            paths.contains(&r"\\.\pipe\docker_engine"),
            "Docker pipe should be blacklisted when containers disabled"
        );
        assert!(
            paths.contains(&r"\\.\pipe\containerd-containerd"),
            "Containerd pipe should be blacklisted when containers disabled"
        );
    }

    #[test]
    fn test_container_mode_enabled_no_blacklist() {
        let config = VirtualizationConfig {
            container_mode: ContainerMode::Enabled,
            vm_mode: VmMode::Disabled,
        };
        let paths = config.blacklisted_paths();
        assert!(
            !paths.contains(&r"\\.\pipe\docker_engine"),
            "Docker pipe should NOT be blacklisted when containers enabled"
        );
    }

    #[test]
    fn test_vm_mode_defaults() {
        let config = VirtualizationConfig::default();
        assert_eq!(config.container_mode, ContainerMode::Disabled);
        assert_eq!(config.vm_mode, VmMode::Disabled);
        assert!(!config.containers_enabled());
        assert!(!config.vms_enabled());
        assert!(!config.hyperv_enabled());
    }

    #[test]
    fn test_vm_mode_user_networking() {
        let config = VirtualizationConfig {
            container_mode: ContainerMode::Disabled,
            vm_mode: VmMode::UserNetworking,
        };
        assert!(config.vms_enabled());
        assert!(!config.hyperv_enabled());
    }

    #[test]
    fn test_vm_mode_hyperv() {
        let config = VirtualizationConfig {
            container_mode: ContainerMode::Disabled,
            vm_mode: VmMode::HyperV,
        };
        assert!(config.vms_enabled());
        assert!(config.hyperv_enabled());
    }

    // ── Classifier with virtualization integration ────────────────────────

    #[test]
    fn test_classifier_with_virtualization_blacklist() {
        let virt_config = VirtualizationConfig {
            container_mode: ContainerMode::Disabled,
            vm_mode: VmMode::Disabled,
        };

        let mut blacklist: Vec<String> = cache_paths::resolve_blacklist_paths();
        for path in virt_config.blacklisted_paths() {
            blacklist.push(path.to_string());
        }

        let classifier = PathClassifier::with_config(vec![], blacklist, vec![]);

        assert_eq!(
            classifier.classify(r"\\.\pipe\docker_engine"),
            PathCategory::Blacklisted,
            "Docker pipe should be blacklisted in classifier"
        );
    }
}

// ── Windows e2e tests ────────────────────────────────────────────────────────

#[cfg(target_os = "windows")]
mod windows_cache_tests {
    use ah_sandbox_windows::cache_paths;
    use ah_sandbox_windows::drive_subst;
    use ah_sandbox_windows::supervisor::Supervisor;
    use ah_sandbox_windows_e2e_tests::inject;
    use ah_sandbox_windows_e2e_tests::{
        create_overlay_dir, find_helper_path, find_shim_dll_path, place_overlay_file,
    };
    use serial_test::serial;

    /// Generate a unique session ID for each test to avoid pipe name collisions.
    fn unique_session(test_name: &str) -> String {
        format!("{}-{}", test_name, std::process::id())
    }

    /// Run the test helper with DLL injection and the given env vars.
    fn run_helper_with_dll(args: &[&str], env_vars: &[(String, String)]) -> std::process::Output {
        let dll_path = find_shim_dll_path();
        let helper_path = find_helper_path();
        inject::launch_with_dll(&helper_path, args, &dll_path, env_vars, None, 30_000)
            .expect("failed to launch helper with DLL")
    }

    /// Set up a drive substitution pointing at the overlay directory.
    fn setup_overlay_drive(overlay_dir: &std::path::Path) -> String {
        let drive = drive_subst::find_available_subst_drive(&[])
            .expect("no available drive letter for test");
        let target = overlay_dir.to_string_lossy().to_string();
        drive_subst::create_drive_substitution(&drive, &target)
            .expect("failed to create test drive substitution");
        drive
    }

    /// Verify that cache paths are pre-approved and accessible through the
    /// sandbox with the interpose DLL active.
    ///
    /// This test:
    /// 1. Resolves cache paths and puts them in AH_SANDBOX_PRE_APPROVED
    /// 2. Creates a test file in the overlay at the Cargo cache location
    /// 3. Launches the helper with DLL injection to read from the cache path
    /// 4. Verifies the read succeeds (pre-approved path)
    #[test]
    #[serial]
    fn e2e_windows_cache_path_pre_approved() {
        let session_id = unique_session("cache-preapproved");
        let overlay_dir = create_overlay_dir();

        // Simulate a Cargo cache directory in the overlay under C:\
        place_overlay_file(
            overlay_dir.path(),
            "C",
            r"Users\test\.cargo\registry\test-crate.txt",
            b"cache-content",
        );

        let drive = setup_overlay_drive(overlay_dir.path());

        // Use a fixed pre-approved path that includes the cargo cache location
        let pre_approved = r"C:\Users\test\.cargo";

        // Start supervisor (non-interactive, empty policy -- the pre-approved
        // paths env var will handle approval for cache paths)
        let supervisor = Supervisor::new(&session_id, false);
        let pipe_path = supervisor.pipe_path();

        let supervisor_handle = std::thread::spawn(move || {
            let _ = supervisor.run_for(10);
        });

        std::thread::sleep(std::time::Duration::from_millis(500));

        let env_vars = vec![
            ("AH_SANDBOX_OVERLAY_DRIVE".to_string(), drive.clone()),
            ("AH_SANDBOX_SESSION_ID".to_string(), session_id.clone()),
            ("AH_SANDBOX_IPC_PIPE".to_string(), pipe_path),
            (
                "AH_SANDBOX_APPROVAL_TIMEOUT".to_string(),
                "5000".to_string(),
            ),
            (
                "AH_SANDBOX_PRE_APPROVED".to_string(),
                pre_approved.to_string(),
            ),
            ("AH_SANDBOX_LOG".to_string(), "1".to_string()),
        ];

        let output = run_helper_with_dll(
            &[
                "createfile",
                r"C:\Users\test\.cargo\registry\test-crate.txt",
            ],
            &env_vars,
        );

        let _ = drive_subst::remove_drive_substitution(&drive);
        let _ = supervisor_handle.join();

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert!(
            output.status.success(),
            "helper should succeed with pre-approved cache path. stdout={stdout}, stderr={stderr}"
        );
        assert!(
            stdout.contains("CONTENT:cache-content"),
            "should read content from pre-approved cache path. stdout={stdout}, stderr={stderr}"
        );
    }

    /// Verify that machine-scope installer paths are denied when blacklisted.
    ///
    /// This test:
    /// 1. Starts a supervisor with an empty policy (deny by default)
    /// 2. Sets AH_SANDBOX_BLACKLIST to include a chocolatey-like path
    /// 3. Places a file in the overlay at that path
    /// 4. Launches the helper to try to read it
    /// 5. Verifies the read is denied
    #[test]
    #[serial]
    fn e2e_windows_machine_scope_denied() {
        let session_id = unique_session("machine-scope-denied");
        let overlay_dir = create_overlay_dir();

        // Place a file at a "chocolatey" path in the overlay
        place_overlay_file(
            overlay_dir.path(),
            "C",
            r"ProgramData\chocolatey\bin\tool.exe",
            b"blocked-content",
        );

        let drive = setup_overlay_drive(overlay_dir.path());

        let blacklist = r"C:\ProgramData\chocolatey";

        // Start supervisor (non-interactive, empty policy)
        let supervisor = Supervisor::new(&session_id, false);
        let pipe_path = supervisor.pipe_path();

        let supervisor_handle = std::thread::spawn(move || {
            let _ = supervisor.run_for(10);
        });

        std::thread::sleep(std::time::Duration::from_millis(500));

        let env_vars = vec![
            ("AH_SANDBOX_OVERLAY_DRIVE".to_string(), drive.clone()),
            ("AH_SANDBOX_SESSION_ID".to_string(), session_id.clone()),
            ("AH_SANDBOX_IPC_PIPE".to_string(), pipe_path),
            (
                "AH_SANDBOX_APPROVAL_TIMEOUT".to_string(),
                "5000".to_string(),
            ),
            ("AH_SANDBOX_BLACKLIST".to_string(), blacklist.to_string()),
            ("AH_SANDBOX_LOG".to_string(), "1".to_string()),
        ];

        let output = run_helper_with_dll(
            &["createfile", r"C:\ProgramData\chocolatey\bin\tool.exe"],
            &env_vars,
        );

        let _ = drive_subst::remove_drive_substitution(&drive);
        let _ = supervisor_handle.join();

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        // The helper should fail because the path is blacklisted. Require
        // evidence the shim actually denied the CreateFileW (not a process
        // crash that happens to also return non-zero).
        assert!(
            !output.status.success(),
            "helper should fail with blacklisted path. exit={:?}, stdout={stdout}, stderr={stderr}",
            output.status.code()
        );
        assert!(
            stderr.contains("CreateFileW failed")
                || stderr.contains("Access is denied"),
            "helper must report CreateFileW denial. exit={:?}, stdout={stdout}, stderr={stderr}",
            output.status.code()
        );

        // Should NOT contain the file content
        assert!(
            !stdout.contains("CONTENT:blocked-content"),
            "should NOT read content from blacklisted path. stdout={stdout}"
        );
    }

    /// Verify that container pipes are reflected in the blacklist configuration.
    ///
    /// This test exercises the classifier logic rather than trying to access
    /// `\\.\pipe\docker_engine` (which may or may not exist). It verifies that
    /// `VirtualizationConfig::blacklisted_paths()` returns Docker pipes when
    /// containers are disabled, and does not return them when enabled.
    #[test]
    fn e2e_windows_container_pipes_classification() {
        use ah_sandbox_windows::virtualization::{ContainerMode, VirtualizationConfig, VmMode};

        // Containers disabled: Docker pipe should be blacklisted
        let config_disabled = VirtualizationConfig {
            container_mode: ContainerMode::Disabled,
            vm_mode: VmMode::Disabled,
        };
        let disabled_paths = config_disabled.blacklisted_paths();
        assert!(
            disabled_paths.contains(&r"\\.\pipe\docker_engine"),
            "Docker pipe should be blacklisted when containers are disabled"
        );

        // Containers enabled: Docker pipe should NOT be blacklisted
        let config_enabled = VirtualizationConfig {
            container_mode: ContainerMode::Enabled,
            vm_mode: VmMode::Disabled,
        };
        let enabled_paths = config_enabled.blacklisted_paths();
        assert!(
            !enabled_paths.contains(&r"\\.\pipe\docker_engine"),
            "Docker pipe should NOT be blacklisted when containers are enabled"
        );
    }

    /// Verify that `resolve_all_cache_paths` returns reasonable results on
    /// a real Windows system.
    #[test]
    fn e2e_windows_resolve_real_cache_paths() {
        let caches = cache_paths::resolve_all_cache_paths();
        // On any Windows system with USERPROFILE set, we should get results
        if std::env::var("USERPROFILE").is_ok() {
            assert!(
                !caches.is_empty(),
                "should resolve at least one cache path on Windows with USERPROFILE set"
            );
            // Verify paths look like valid Windows paths
            for cache in &caches {
                assert!(
                    cache.path.contains('\\') || cache.path.contains('/'),
                    "resolved path '{}' for '{}' should contain path separators",
                    cache.path,
                    cache.name
                );
            }
        }
    }

    /// Verify that `resolve_blacklist_paths` returns reasonable results on
    /// a real Windows system.
    #[test]
    fn e2e_windows_resolve_real_blacklist_paths() {
        let paths = cache_paths::resolve_blacklist_paths();
        assert!(
            !paths.is_empty(),
            "should resolve at least one blacklist path on Windows"
        );
        // The C:\Windows\Installer entry is a literal path, always resolves
        assert!(
            paths.iter().any(|p| p.contains("Installer")),
            "should include Windows Installer path"
        );
    }
}

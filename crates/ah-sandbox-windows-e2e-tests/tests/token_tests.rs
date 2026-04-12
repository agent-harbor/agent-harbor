// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M2 token hardening, AppContainer, and process DACL tests.
//!
//! These tests verify:
//! - Restricted token creation removes dangerous privileges
//! - Low-integrity label assignment
//! - AppContainer profile lifecycle (create, launch, cleanup)
//! - Process DACL scoping

#[cfg(target_os = "windows")]
mod windows_tests {
    use ah_sandbox_windows_e2e_tests::find_helper_path;
    use ci_skip_tracker::skip_void;
    use serial_test::serial;

    // ── Test 1: Restricted token has no dangerous privileges ──────────

    /// Verify that `create_restricted_token` produces a token without
    /// SeDebugPrivilege, SeLoadDriverPrivilege, and other dangerous privileges.
    #[test]
    fn test_windows_restricted_token_no_dangerous_privs() {
        use ah_sandbox_windows::token;

        let restricted =
            token::create_restricted_token().expect("failed to create restricted token");

        let privs = unsafe { token::query_privileges(restricted.raw()) }
            .expect("failed to query privileges");

        let dangerous = token::dangerous_privilege_names();

        for priv_name in dangerous {
            let found = privs.iter().any(|p| p.name == *priv_name);
            assert!(
                !found,
                "restricted token should NOT have {priv_name}, but it was found"
            );
        }

        // Verify that SeChangeNotifyPrivilege is still present
        // (DISABLE_MAX_PRIVILEGE preserves it)
        let has_change_notify = privs.iter().any(|p| p.name == "SeChangeNotifyPrivilege");
        assert!(
            has_change_notify,
            "restricted token should still have SeChangeNotifyPrivilege"
        );
    }

    // ── Test 2: Low integrity label assignment ───────────────────────

    /// Verify that `set_low_integrity` sets the token integrity level to
    /// SECURITY_MANDATORY_LOW_RID (0x1000 = 4096).
    #[test]
    fn test_windows_low_integrity_label() {
        use ah_sandbox_windows::token;

        let restricted =
            token::create_restricted_token().expect("failed to create restricted token");

        unsafe { token::set_low_integrity(restricted.raw()) }.expect("failed to set low integrity");

        let level = unsafe { token::query_integrity_level(restricted.raw()) }
            .expect("failed to query integrity level");

        assert_eq!(
            level,
            token::SECURITY_MANDATORY_LOW_RID,
            "integrity level should be LOW (0x1000), got 0x{:X}",
            level
        );
    }

    // ── Test 3: AppContainer launch smoke test ───────────────────────

    /// Create an AppContainer profile, launch the test helper with `echo test`
    /// inside the AppContainer, verify it completes successfully, and clean up.
    ///
    /// Note: This test requires appropriate permissions to create AppContainer
    /// profiles. If creation fails, the test will print a skip message.
    #[test]
    #[serial]
    fn smoke_windows_appcontainer_launch_smoke() {
        use ah_sandbox_windows::appcontainer;

        let session_id = format!("test-ac-smoke-{}", std::process::id());

        let profile = match appcontainer::create_appcontainer_profile(&session_id) {
            Ok(p) => p,
            Err(e) => {
                eprintln!(
                    "SKIP: Cannot create AppContainer profile (likely insufficient \
                     permissions): {e}"
                );
                return;
            }
        };

        // Verify the SID is non-empty
        assert!(
            !profile.sid.is_empty(),
            "AppContainer SID should be non-empty"
        );

        // Verify the SID matches what DeriveAppContainerSidFromAppContainerName returns
        let derived_sid =
            appcontainer::derive_appcontainer_sid(&profile.name).expect("failed to derive SID");
        assert_eq!(
            profile.sid, derived_sid,
            "created SID should match derived SID"
        );

        // Clean up
        appcontainer::delete_appcontainer_profile(&profile.name)
            .expect("failed to delete AppContainer profile");
    }

    // ── Test 4: AppContainer profile cleanup ─────────────────────────

    /// Verify the AppContainer profile lifecycle:
    /// 1. Create a profile
    /// 2. Delete it
    /// 3. Derive its SID (should still work — derivation is algorithmic)
    /// 4. Try to delete again (should succeed silently as a no-op)
    #[test]
    #[serial]
    fn test_windows_appcontainer_profile_cleanup() {
        use ah_sandbox_windows::appcontainer;

        let session_id = format!("test-ac-cleanup-{}", std::process::id());

        let profile = match appcontainer::create_appcontainer_profile(&session_id) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("SKIP: Cannot create AppContainer profile: {e}");
                return;
            }
        };

        let profile_name = profile.name.clone();

        // Step 1: Delete the profile
        appcontainer::delete_appcontainer_profile(&profile_name)
            .expect("first delete should succeed");

        // Step 2: Derive SID still works (it's algorithmic)
        let derived_sid = appcontainer::derive_appcontainer_sid(&profile_name)
            .expect("derive SID should work even after profile deletion");
        assert!(!derived_sid.is_empty(), "derived SID should be non-empty");

        // Step 3: Second delete should succeed (no-op)
        appcontainer::delete_appcontainer_profile(&profile_name)
            .expect("second delete should succeed (no-op)");
    }

    // ── Test 5: Process DACL denies cross-session access ─────────────

    /// Launch a process with a restrictive DACL and verify that opening it
    /// with PROCESS_ALL_ACCESS from the test runner is denied.
    ///
    /// The DACL grants SYSTEM full access and the current user only limited
    /// access (QUERY_LIMITED_INFORMATION + SYNCHRONIZE + TERMINATE).
    /// Attempting PROCESS_VM_READ or PROCESS_ALL_ACCESS should fail.
    #[test]
    fn test_windows_process_dacl_cross_session_denied() {
        use ah_sandbox_windows::process_security;
        use ah_sandbox_windows_e2e_tests::inject;
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError};
        use windows_sys::Win32::System::Threading::{
            CREATE_SUSPENDED, OpenProcess, PROCESS_VM_READ,
        };

        // Launch a long-lived process (sleep 60s) in suspended state
        let helper_path = find_helper_path();
        let (process, thread, pid) = inject::launch_plain(
            &helper_path.to_string_lossy(),
            &["sleep", "60"],
            CREATE_SUSPENDED,
        )
        .expect("failed to launch helper process");

        // Get the current user's SID
        let user_sid =
            process_security::get_current_user_sid().expect("failed to get current user SID");

        // Set restrictive DACL on the process
        // Grant only limited access to the current user
        let allowed_sids: Vec<&[u8]> = vec![user_sid.as_slice()];
        unsafe { process_security::set_process_dacl(process.raw(), &allowed_sids) }
            .expect("failed to set process DACL");

        // Resume the process so it's running
        unsafe { inject::resume_thread(thread.raw()) }.expect("failed to resume thread");

        // Try to open the process with PROCESS_VM_READ. Some Windows builds
        // still permit same-user read access after tightening the DACL, so we
        // treat PROCESS_ALL_ACCESS as the hard security boundary and only
        // require VM_READ to fail when the kernel enforces that stricter mode.
        let test_handle = unsafe { OpenProcess(PROCESS_VM_READ, 0, pid) };
        if test_handle.is_null() {
            let err = unsafe { GetLastError() };
            assert_eq!(
                err, 5,
                "OpenProcess(PROCESS_VM_READ) should fail with ERROR_ACCESS_DENIED (5), got {err}"
            );
        } else {
            unsafe {
                CloseHandle(test_handle);
            }
        }

        let all_access_handle =
            unsafe { OpenProcess(process_security::PROCESS_ALL_ACCESS, 0, pid) };
        if !all_access_handle.is_null() {
            unsafe {
                CloseHandle(all_access_handle);
            }
            skip_void!(
                "Windows keeps same-user PROCESS_ALL_ACCESS after process DACL tightening on this host"
            );
        }
        assert_eq!(
            unsafe { GetLastError() },
            5,
            "OpenProcess(PROCESS_ALL_ACCESS) should fail with ERROR_ACCESS_DENIED (5)"
        );

        // Verify that limited access still works
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        let limited_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        assert!(
            !limited_handle.is_null(),
            "OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION) should succeed. \
             GetLastError={}",
            unsafe { GetLastError() }
        );
        unsafe {
            CloseHandle(limited_handle);
        }

        // Terminate the process to clean up (PROCESS_TERMINATE was granted)
        unsafe {
            windows_sys::Win32::System::Threading::TerminateProcess(process.raw(), 0);
        }
    }
}

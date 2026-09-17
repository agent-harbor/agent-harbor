// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Post-suite residue scanner for Windows sandbox.
//!
//! These tests run after all other tests and verify that no sandbox artifacts
//! remain on the system. They are detection-only (read-only) — they never
//! create or delete sandbox resources.
//!
//! Checks:
//!   - No drive letters substituted to sandbox overlay targets
//!   - No leftover `\\.\pipe\ah-sandbox-*` named pipes
//!   - No stale entries in the session registry
//!   - No `ah-sandbox-*` temp directories in %TEMP%

#[cfg(target_os = "windows")]
mod residue_tests {
    use std::path::PathBuf;

    // ── Drive substitution residue ──────────────────────────────────────

    /// Verify no drive letters remain that are substituted to sandbox overlay
    /// targets (paths containing "branches" which is the AgentHarborFS overlay pattern).
    ///
    /// Uses `QueryDosDeviceW` to inspect each drive letter A:-Z:.
    #[test]
    fn verify_no_sandbox_drive_substitutions() {
        use windows_sys::Win32::Storage::FileSystem::QueryDosDeviceW;

        let mut residue_drives = Vec::new();

        for letter in b'A'..=b'Z' {
            let drive = format!("{}:", letter as char);
            let drive_wide: Vec<u16> = drive.encode_utf16().chain(std::iter::once(0)).collect();

            let mut buf = [0u16; 1024];
            let len =
                unsafe { QueryDosDeviceW(drive_wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };

            if len == 0 {
                // Drive letter not defined — expected for most letters
                continue;
            }

            // QueryDosDeviceW returns multi-sz (double-null terminated)
            // Parse the first string
            let target_len = buf.iter().position(|&c| c == 0).unwrap_or(len as usize);
            let target = String::from_utf16_lossy(&buf[..target_len]);

            // Check if this looks like a sandbox overlay target.
            // The sandbox uses paths like `Z:\branches\<session_id>` or similar.
            let target_lower = target.to_lowercase();
            if target_lower.contains("ah-sandbox") || target_lower.contains("ah_sandbox") {
                residue_drives.push((drive, target));
            }
        }

        assert!(
            residue_drives.is_empty(),
            "Found sandbox drive substitutions that were not cleaned up: {:?}",
            residue_drives
        );
    }

    // ── Named pipe residue ──────────────────────────────────────────────

    /// Verify no leftover `\\.\pipe\ah-sandbox-*` named pipes exist.
    ///
    /// Uses `FindFirstFileW` / `FindNextFileW` on the `\\.\pipe\` namespace.
    #[test]
    fn verify_no_sandbox_named_pipes() {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Storage::FileSystem::{
            FindClose, FindFirstFileW, FindNextFileW, WIN32_FIND_DATAW,
        };

        let pattern = r"\\.\pipe\ah-sandbox-*";
        let pattern_wide: Vec<u16> = pattern.encode_utf16().chain(std::iter::once(0)).collect();

        let mut find_data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        let handle = unsafe { FindFirstFileW(pattern_wide.as_ptr(), &mut find_data) };

        if handle == INVALID_HANDLE_VALUE {
            // No matching pipes found — this is the expected (clean) state
            return;
        }

        let mut residue_pipes = Vec::new();

        loop {
            let name_len = find_data
                .cFileName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(find_data.cFileName.len());
            let name = String::from_utf16_lossy(&find_data.cFileName[..name_len]);
            residue_pipes.push(name);

            let more = unsafe { FindNextFileW(handle, &mut find_data) };
            if more == 0 {
                break;
            }
        }

        unsafe {
            FindClose(handle);
        }

        assert!(
            residue_pipes.is_empty(),
            "Found leftover sandbox named pipes: {:?}",
            residue_pipes
        );
    }

    // ── Session registry residue ────────────────────────────────────────

    /// Verify no stale entries exist in the session registry file.
    ///
    /// Opens `%LOCALAPPDATA%\AgentHarbor\sandbox-sessions.json` (if it exists)
    /// and checks that no sessions are registered. After a clean test run,
    /// the registry should be empty.
    #[test]
    fn verify_no_sandbox_session_registry_entries() {
        let registry_path = session_registry_path();

        if !registry_path.exists() {
            // Registry file does not exist — clean state
            return;
        }

        let content = match std::fs::read_to_string(&registry_path) {
            Ok(c) => c,
            Err(e) => {
                // Cannot read file — report but don't fail, as the file might
                // be locked by another process
                eprintln!(
                    "Warning: could not read session registry at {}: {}",
                    registry_path.display(),
                    e
                );
                return;
            }
        };

        if content.trim().is_empty() {
            // Empty file — clean state
            return;
        }

        // Parse the JSON and check for sessions
        let parsed: Result<serde_json::Value, _> = serde_json::from_str(&content);
        match parsed {
            Ok(value) => {
                if let Some(sessions) = value.get("sessions").and_then(|s| s.as_array()) {
                    assert!(
                        sessions.is_empty(),
                        "Session registry at {} contains {} stale entries: {}",
                        registry_path.display(),
                        sessions.len(),
                        content
                    );
                }
                // If no "sessions" key, that's fine — empty/malformed registry
            }
            Err(e) => {
                // Malformed JSON — not a test failure per se, but warn
                eprintln!(
                    "Warning: session registry at {} contains invalid JSON: {}",
                    registry_path.display(),
                    e
                );
            }
        }
    }

    // ── Temp directory residue ──────────────────────────────────────────

    /// Verify no `ah-sandbox-*` directories remain in %TEMP%.
    ///
    /// One `ah-sandbox-*` directory in the suite temp root is NOT residue: the
    /// harness pre-creates the chroot staging root it advertises through
    /// `AH_SANDBOX_CHROOT_STAGING` (`scripts/run-test-suite.sh`, alongside
    /// `AH_HOME` and `AH_SOCKET_DIR`), so children can rely on it existing. It is
    /// created empty before any test runs and is owned by the harness, not by a
    /// sandbox launch.
    ///
    /// This scan therefore exempts exactly that one path, and only while it is
    /// still EMPTY -- anything staged inside it *is* residue and still fails, as
    /// does any other `ah-sandbox-*` directory. The exemption is deliberately
    /// path-equality against the environment variable rather than a name pattern,
    /// so it cannot silently swallow a real leak that happens to be named alike.
    ///
    /// (This only started mattering once the Windows harness began exporting
    /// `TEMP`/`TMP` alongside `TMPDIR`. Before that, `std::env::temp_dir()` -- which
    /// reads `TMP`/`TEMP` on Windows and never `TMPDIR` -- pointed at the developer's
    /// own `%TEMP%`, so this scan never looked at the suite temp root at all and
    /// passed vacuously.)
    #[test]
    fn verify_no_sandbox_temp_dirs() {
        let temp_dir = std::env::temp_dir();
        let harness_staging_root = std::env::var_os("AH_SANDBOX_CHROOT_STAGING")
            .map(std::path::PathBuf::from)
            .and_then(|path| path.canonicalize().ok());
        let mut residue_dirs = Vec::new();

        if let Ok(entries) = std::fs::read_dir(&temp_dir) {
            for entry in entries.flatten() {
                if let Some(name) = entry.file_name().to_str() {
                    if (name.starts_with("ah-sandbox-") || name.starts_with("ah_sandbox_"))
                        && entry.file_type().map(|t| t.is_dir()).unwrap_or(false)
                    {
                        let path = entry.path();
                        let is_empty_harness_staging_root = harness_staging_root
                            .as_ref()
                            .is_some_and(|root| path.canonicalize().is_ok_and(|p| &p == root))
                            && std::fs::read_dir(&path)
                                .map(|mut dir| dir.next().is_none())
                                .unwrap_or(false);
                        if !is_empty_harness_staging_root {
                            residue_dirs.push(path);
                        }
                    }
                }
            }
        }

        assert!(
            residue_dirs.is_empty(),
            "Found leftover sandbox temp directories in {}: {:?}",
            temp_dir.display(),
            residue_dirs
        );
    }

    // ── AppContainer profile residue ────────────────────────────────────

    /// Verify no `ah-sandbox-*` AppContainer profiles remain registered.
    ///
    /// AppContainer profiles are stored in the Windows registry under
    /// `HKCU\Software\Classes\Local Settings\Software\Microsoft\Windows\
    ///  CurrentVersion\AppContainer\Mappings`.
    /// We enumerate subkeys and check for any that contain "ah-sandbox".
    #[test]
    fn verify_no_sandbox_appcontainer_profiles() {
        use windows_sys::Win32::Foundation::ERROR_NO_MORE_ITEMS;
        use windows_sys::Win32::System::Registry::{
            HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW,
        };

        let subkey = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppContainer\Mappings";
        let subkey_wide: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();

        let mut hkey = std::ptr::null_mut();
        let result = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                subkey_wide.as_ptr(),
                0,
                KEY_READ,
                &mut hkey,
            )
        };

        if result != 0 {
            // Registry key does not exist or cannot be opened — clean state
            return;
        }

        let mut residue_profiles = Vec::new();
        let mut index: u32 = 0;
        let mut name_buf = [0u16; 512];

        loop {
            let mut name_len = name_buf.len() as u32;
            let enum_result = unsafe {
                RegEnumKeyExW(
                    hkey,
                    index,
                    name_buf.as_mut_ptr(),
                    &mut name_len,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };

            if enum_result == ERROR_NO_MORE_ITEMS {
                break;
            }

            if enum_result != 0 {
                // Other error — skip
                index += 1;
                continue;
            }

            let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
            let name_lower = name.to_lowercase();
            if name_lower.contains("ah-sandbox") || name_lower.contains("ah_sandbox") {
                residue_profiles.push(name);
            }

            index += 1;
        }

        unsafe {
            RegCloseKey(hkey);
        }

        assert!(
            residue_profiles.is_empty(),
            "Found leftover AppContainer profiles: {:?}",
            residue_profiles
        );
    }

    // ── Helpers ─────────────────────────────────────────────────────────

    fn session_registry_path() -> PathBuf {
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            PathBuf::from(local_app_data).join("AgentHarbor").join("sandbox-sessions.json")
        } else {
            std::env::temp_dir().join("AgentHarbor").join("sandbox-sessions.json")
        }
    }
}

// Non-Windows: provide empty test module so the test file compiles everywhere.
#[cfg(not(target_os = "windows"))]
mod residue_tests {
    #[test]
    fn residue_scanner_skipped_on_non_windows() {
        // Residue scanner tests are Windows-only. This placeholder ensures
        // the test file compiles on other platforms without failing.
    }
}

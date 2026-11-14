// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where a fixture "Google Chrome" lives under a test's own `HOME`.
//!
//! `ah browser-profiles import-cookies --from "Google Chrome:<profile>"`
//! discovers the source browser at its per-OS user-data directory
//! (`browser_credentials_migration::discover_browsers`, rooted at `HOME`;
//! `specs/Credential-Minting-and-Sync.md` § "Browser Scan"). A fixture written
//! only at the Linux path is invisible on macOS and Windows, where the import
//! then fails with "Browser 'Google Chrome' not found on this system".

#![allow(dead_code)] // each including test uses a subset

use std::path::{Path, PathBuf};

/// Chrome's user-data directory under `home`, for the OS the test runs on.
pub fn user_data_dir(home: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    let relative = "Library/Application Support/Google/Chrome";
    #[cfg(target_os = "windows")]
    let relative = "AppData/Local/Google/Chrome/User Data";
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let relative = ".config/google-chrome";
    home.join(relative)
}

/// The `Default` profile directory of that Chrome, which import-cookies
/// names as `Google Chrome:Default`.
pub fn default_profile(home: &Path) -> PathBuf {
    user_data_dir(home).join("Default")
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A macOS login Keychain inside a test's own `HOME`.
//!
//! On macOS the chat history master key lives in the login Keychain and
//! nowhere else (`specs/Encrypted-Chat-History-Database.md` § "Key storage",
//! `ah_local_db::chat_history_keys`): a key file such as
//! `AH_CHAT_HISTORY_KEY_FILE` is only a legacy mirror that is imported into
//! the Keychain and then deleted. The Security framework resolves the user's
//! keychain domain from `$HOME`, so an `ah` started with `HOME` pointing at a
//! fresh temporary directory has no default keychain at all, and every
//! chat-history command fails with "the macOS login Keychain is unavailable:
//! ... A default keychain could not be found". That is a property of the test
//! fixture, not of the host: the developer's own Keychain is never involved.
//!
//! [`provision`] gives such a home what a real account has: an unlocked
//! keychain that is the default and the only entry in the user search list.
//! It is the real Security framework with a real keychain file, not a mock,
//! so the code under test takes its production path. Every `security(1)` call
//! runs with `HOME` set to the test's home, which is what keeps the
//! developer's search list, default keychain and items untouched (`security
//! list-keychains -d user` / `default-keychain -d user` operate on the
//! preferences of the `HOME` they run under). The keychain is deleted with
//! the temporary directory that holds it.
//!
//! Elsewhere this is a no-op: Linux tests run without a Secret Service and
//! use the key file, and Windows uses the Credential Manager of the account.
//!
//! Reference: `man security` (create-keychain, list-keychains,
//! default-keychain, unlock-keychain, set-keychain-settings).

use std::path::Path;

/// Provision an unlocked default login Keychain for `home` (macOS only).
///
/// Idempotent: a second call for the same home reuses the keychain file and
/// re-asserts that it is the default and unlocked.
///
/// # Panics
///
/// When a `security(1)` step fails; the message carries its output.
#[allow(dead_code)] // Not every test binary that includes this module calls it.
pub fn provision(home: &Path) {
    #[cfg(target_os = "macos")]
    macos::provision(home);
    #[cfg(not(target_os = "macos"))]
    let _ = home;
}

#[cfg(target_os = "macos")]
mod macos {
    use std::path::Path;
    use std::process::Command;

    /// The throwaway keychain's password. It protects nothing: the keychain
    /// sits in the test's temporary directory and holds test keys only.
    const PASSWORD: &str = "ah-test-keychain";

    /// The absolute path, so a `security` earlier on `PATH` cannot stand in.
    const SECURITY: &str = "/usr/bin/security";

    pub(super) fn provision(home: &Path) {
        let keychains = home.join("Library/Keychains");
        std::fs::create_dir_all(&keychains).unwrap_or_else(|error| {
            panic!(
                "create {} for the test keychain: {error}",
                keychains.display()
            )
        });
        let keychain = keychains.join("login.keychain-db");
        let keychain_arg = keychain.to_str().expect("UTF-8 test keychain path");
        if !keychain.exists() {
            run(home, &["create-keychain", "-p", PASSWORD, keychain_arg]);
        }
        run(home, &["list-keychains", "-d", "user", "-s", keychain_arg]);
        run(
            home,
            &["default-keychain", "-d", "user", "-s", keychain_arg],
        );
        run(home, &["unlock-keychain", "-p", PASSWORD, keychain_arg]);
        // No options: no auto-lock timeout and no lock on sleep, so a long
        // test never finds its keychain locked.
        run(home, &["set-keychain-settings", keychain_arg]);
    }

    fn run(home: &Path, args: &[&str]) {
        use ah_process_output::ReliableOutput;
        let output = Command::new(SECURITY)
            .args(args)
            .env("HOME", home)
            .reliable_output()
            .unwrap_or_else(|error| panic!("run {SECURITY} {}: {error}", args[0]));
        assert!(
            output.status.success(),
            "{SECURITY} {} failed for the test keychain under {}: {}{}",
            args[0],
            home.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

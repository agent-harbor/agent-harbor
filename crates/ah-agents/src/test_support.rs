// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::env;
use std::ffi::{OsStr, OsString};

/// RAII guard for temporarily setting an environment variable.
/// On drop, restores the previous value (or removes the var if it didn't exist).
pub struct EnvVarGuard {
    key: String,
    old_value: Option<OsString>,
}

impl EnvVarGuard {
    /// Set `key` to `value` for the duration of the guard.
    /// When the guard is dropped, the env var is restored.
    pub fn set<K, V>(key: K, value: V) -> Self
    where
        K: Into<String>,
        V: AsRef<OsStr>,
    {
        let key_string = key.into();
        let old_value = env::var_os(&key_string);
        env::set_var(&key_string, value);
        EnvVarGuard {
            key: key_string,
            old_value,
        }
    }

    /// Remove `key` for the duration of the guard.
    /// When the guard is dropped, the env var is restored to its previous value.
    pub fn remove<K>(key: K) -> Self
    where
        K: Into<String>,
    {
        let key_string = key.into();
        let old_value = env::var_os(&key_string);
        env::remove_var(&key_string);
        EnvVarGuard {
            key: key_string,
            old_value,
        }
    }

    /// Set HOME **and** `_AH_TEST_HOME` to the given path for the duration
    /// of the guard.
    ///
    /// `_AH_TEST_HOME` overrides `ah_core::resolve_real_user_home()`, which
    /// normally reads the passwd database and ignores `$HOME`. Without this,
    /// tests that create files under a temp HOME will never be found by code
    /// that uses `resolve_real_user_home()` for credential / binary discovery.
    pub fn set_home(path: impl AsRef<OsStr>) -> HomeGuard {
        HomeGuard::new(path)
    }
}

/// RAII guard that sets HOME and `_AH_TEST_HOME` on all platforms.
///
/// `_AH_TEST_HOME` overrides `ah_core::resolve_real_user_home()` and
/// `ah_core::resolve_effective_user_home()`, which otherwise read the passwd
/// database / the known-folder API and ignore `$HOME`. Without it, tests that
/// create files under a temp HOME will never be found by code that uses those
/// resolvers for credential / binary discovery.
///
/// `USERPROFILE` is set on Windows as well, because that is what Windows itself
/// and every Node-based agent CLI treat as the home of a **child process**.
///
/// # `dirs::home_dir()` is NOT covered by this guard
///
/// There is no way to redirect it on Windows: `dirs::home_dir()` is
/// `SHGetKnownFolderPath(FOLDERID_Profile)`, a registry read that ignores both
/// `HOME` and `USERPROFILE` (measured against the pinned `dirs` 5.0.1; see
/// `ah_core::user_home`). Code under test that resolves a home through
/// `dirs::home_dir()` and then writes will write into the developer's real
/// profile no matter what this guard sets — and will look perfectly isolated on
/// Linux, where `dirs::home_dir()` does read `$HOME`. If a test needs isolation,
/// the code it exercises has to resolve its home through
/// `ah_core::resolve_effective_user_home()`; setting more environment variables
/// cannot fix it.
pub struct HomeGuard {
    _home: EnvVarGuard,
    _test_home: EnvVarGuard,
    #[cfg(windows)]
    _userprofile: EnvVarGuard,
}

impl HomeGuard {
    /// Set the home directory for the duration of the guard.
    ///
    /// Sets `HOME`, `_AH_TEST_HOME`, and on Windows also `USERPROFILE`.
    pub fn new(path: impl AsRef<OsStr>) -> Self {
        Self {
            _home: EnvVarGuard::set("HOME", path.as_ref()),
            _test_home: EnvVarGuard::set("_AH_TEST_HOME", path.as_ref()),
            #[cfg(windows)]
            _userprofile: EnvVarGuard::set("USERPROFILE", path.as_ref()),
        }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        match &self.old_value {
            Some(v) => env::set_var(&self.key, v),
            None => env::remove_var(&self.key),
        }
    }
}

/// SDS2: plant, in the SQLite store at `path`, a trigger that calls
/// `sqlcipher_export('planted')` after every `event` (`INSERT`, `DELETE`, …)
/// on `table`. `sqlcipher_export` is registered without the innocuous flag,
/// so a connection with `trusted_schema = OFF` (the `ah-foreign-sqlite`
/// hardening) refuses any statement that would fire the trigger with "unsafe
/// use of sqlcipher_export()", while a plain connection runs it (and fails
/// differently, "unknown database planted", or exports the store when a
/// database named `planted` is attached). A call-site test that expects the
/// "unsafe use" refusal therefore fails if its site is switched back to a
/// plain open.
///
/// Asserts first that the linked engine is SQLCipher: on plain SQLite the
/// function does not exist, both kinds of open would fail with "no such
/// function", and the test could not tell them apart.
pub fn plant_unsafe_trigger(path: &std::path::Path, table: &str, event: &str) {
    let conn = rusqlite::Connection::open(path).expect("open store to plant a trigger");
    let cipher: String = conn
        .query_row("PRAGMA cipher_version", [], |row| row.get(0))
        .unwrap_or_default();
    assert!(
        !cipher.is_empty(),
        "the planted-trigger tests need the SQLCipher engine production links"
    );
    conn.execute_batch(&format!(
        "CREATE TRIGGER planted_{table} AFTER {event} ON {table} \
         BEGIN SELECT sqlcipher_export('planted'); END"
    ))
    .expect("plant a trigger that calls sqlcipher_export");
}

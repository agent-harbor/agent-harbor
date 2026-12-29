// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::env;
use std::ffi::{OsStr, OsString};

/// A temporary directory outside the operator's home. A ZCode launch or
/// schema template run is refused when a `.env` above its directory assigns
/// a variable, and a `.env` in home lies above everything under home
/// (specs/3rd-Party-Agents/Zai-ZCode.md), so a test that launches in a
/// directory under home would depend on the host's home. The system temp
/// directory is used unless it lies in home (the test runner's own temp
/// directory may); `/tmp` then.
pub fn tempdir_outside_home() -> tempfile::TempDir {
    #[cfg(unix)]
    {
        let resolve = |path: &std::path::Path| {
            std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
        };
        let temp = resolve(&env::temp_dir());
        let in_home = dirs::home_dir().is_some_and(|home| temp.starts_with(resolve(&home)));
        if in_home {
            return tempfile::tempdir_in("/tmp").expect("a temp directory outside home");
        }
    }
    tempfile::tempdir().expect("a temp directory")
}

/// Seatbelt confinement of the real `muse` in tests (macOS): Muse keeps a
/// store under the password-database home that a synthetic `HOME` does not move.
pub mod muse_seatbelt;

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

/// Every file in `dir`, by name, with its bytes.
fn directory_snapshot(dir: &std::path::Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(dir)
        .expect("list the store's directory")
        .map(|entry| {
            let entry = entry.expect("directory entry");
            (
                entry.file_name().to_string_lossy().into_owned(),
                std::fs::read(entry.path()).unwrap_or_default(),
            )
        })
        .collect()
}

/// Assert that `read` leaves the directory of the native SQLite store at
/// `store` exactly as it was, in the two states a store is found in when
/// its agent is not running: closed (no `-wal` or `-shm` file), and with
/// the empty `-wal` and `-shm` files a plain read-only open leaves behind
/// (FSA2m class M6: the state of 12 Cursor stores on m4).
///
/// The store is switched to WAL mode first, as the agents keep theirs. A
/// read-only open of a WAL database creates the missing side files and writes
/// the WAL index into an empty `-shm` (<https://www.sqlite.org/wal.html#readonly>),
/// so a reader that opens it without `ForeignOpenMode::NoSideFiles` fails
/// here. `read` must read through the reader under test and assert what it
/// read; it runs once per state. The live-writer states are covered in
/// `ah-foreign-sqlite`'s `tests/no_side_files.rs`, which needs a writer in
/// another process.
///
/// The file names and sizes before and after each read go to a log of its
/// own (`<temp>/ah-agents-test-logs/native-store-side-files/<test>-<uuid>.log`),
/// which a failure names.
pub fn assert_reads_leave_store_untouched(
    test_name: &str,
    store: &std::path::Path,
    mut read: impl FnMut(&std::path::Path),
) {
    use std::io::Write as _;
    let log_dir = std::env::temp_dir().join("ah-agents-test-logs/native-store-side-files");
    std::fs::create_dir_all(&log_dir).expect("create the test log directory");
    let log_path = log_dir.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()));
    let mut log = std::fs::File::create(&log_path).expect("create the test log");
    let describe = |files: &std::collections::BTreeMap<String, Vec<u8>>| {
        files
            .iter()
            .map(|(name, bytes)| format!("{name}={}", bytes.len()))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let hint = |log_path: &std::path::Path| {
        let size = std::fs::metadata(log_path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", log_path.display())
    };

    let dir = store.parent().expect("the store's directory");
    let side = |suffix: &str| {
        let mut name = store.as_os_str().to_os_string();
        name.push(suffix);
        std::path::PathBuf::from(name)
    };
    let connection = rusqlite::Connection::open(store).expect("open the store fixture");
    connection
        .query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))
        .expect("switch the store fixture to WAL");
    drop(connection);
    assert!(
        !side("-wal").exists() && !side("-shm").exists(),
        "a closed store fixture has no side files"
    );
    for state in ["closed", "stray empty -wal and -shm"] {
        if state != "closed" {
            std::fs::write(side("-wal"), b"").expect("write a stray -wal");
            std::fs::write(side("-shm"), b"").expect("write a stray -shm");
        }
        let before = directory_snapshot(dir);
        writeln!(log, "{state}: before {}", describe(&before)).expect("write the test log");
        read(store);
        let after = directory_snapshot(dir);
        writeln!(log, "{state}: after {}", describe(&after)).expect("write the test log");
        log.flush().expect("flush the test log");
        assert_eq!(
            before.keys().collect::<Vec<_>>(),
            after.keys().collect::<Vec<_>>(),
            "reading a {state} store created or removed a file beside {}; {}",
            store.display(),
            hint(&log_path)
        );
        for (name, bytes) in &before {
            assert!(
                after.get(name) == Some(bytes),
                "reading a {state} store changed {name} beside {}; {}",
                store.display(),
                hint(&log_path)
            );
        }
    }
    let _ = std::fs::remove_file(side("-wal"));
    let _ = std::fs::remove_file(side("-shm"));
}

/// The log output of a test, captured by a thread-local default subscriber
/// for as long as this value lives.
///
/// The output is formatted without timestamps or ANSI styling, so a test can
/// look for a literal `field=value` substring.
///
/// # Why a second dispatcher is kept alive
///
/// `tracing` decides once, globally, whether a callsite is interesting, when
/// the callsite is first hit, and caches the answer until the set of
/// dispatchers changes. With a single live dispatcher it asks only the
/// hitting thread's default (`tracing_core::callsite`'s `has_just_one` path,
/// which also skips the dispatcher lock). Under a plain `cargo test`, another
/// test's thread with no subscriber can hit the code under test's `info!`
/// first, while this capture's subscriber is the only dispatcher: the callsite
/// is then cached as uninteresting for every thread, this one included, and
/// the expected line never reaches the capture. A second, inert dispatcher
/// kept alive for the capture's lifetime makes every first hit consult all
/// live dispatchers, this capture's included, under the dispatcher lock. The
/// same fix keeps `ah-cli`'s registry-fallback warning test reliable.
pub struct CapturedLogs {
    buffer: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    // Field order is drop order: the default is restored before the
    // companion dispatcher goes away.
    _default: tracing::subscriber::DefaultGuard,
    _companion: tracing::Dispatch,
}

impl CapturedLogs {
    /// Capture every event at `max_level` or more severe on this thread.
    pub fn start(max_level: tracing::Level) -> Self {
        let companion = tracing::Dispatch::new(tracing_subscriber::registry());
        let buffer = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let writer = SharedLogWriter(std::sync::Arc::clone(&buffer));
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(max_level)
            .with_writer(std::sync::Mutex::new(writer))
            .without_time()
            .with_ansi(false)
            .finish();
        let default = tracing::subscriber::set_default(subscriber);
        Self {
            buffer,
            _default: default,
            _companion: companion,
        }
    }

    /// Everything captured so far.
    pub fn contents(&self) -> String {
        let bytes = self.buffer.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        String::from_utf8(bytes).expect("captured log output is UTF-8")
    }
}

/// The [`CapturedLogs`] sink.
struct SharedLogWriter(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for SharedLogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

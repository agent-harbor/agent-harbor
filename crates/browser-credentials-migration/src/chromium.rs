// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Chromium-family cookie store (Chrome, Chromium, Edge, Brave, etc.).
//!
//! All Chromium-based browsers share the same SQLite cookie schema and the
//! same per-user encryption key on a given machine.  This means encrypted
//! cookie blobs can be copied verbatim between Chromium profiles belonging
//! to the same OS user without needing to decrypt/re-encrypt.

use super::{
    BrowserFamily, BrowserInstallation, BrowserProfileInfo, Cookie, CookieError, CookieExpiry,
    CookieReader, CookieValue, CookieWriter, SameSite,
};
use rusqlite::{Connection, OpenFlags, params};
use std::path::{Path, PathBuf};
use tracing::{debug, warn};

// ---------------------------------------------------------------------------
// Epoch conversion
// ---------------------------------------------------------------------------

/// Seconds between the Chromium epoch (1601-01-01) and Unix epoch (1970-01-01).
const CHROMIUM_EPOCH_OFFSET_SECONDS: i64 = 11_644_473_600;

/// Convert a Chromium timestamp (microseconds since 1601-01-01) to Unix seconds.
fn chromium_to_unix_seconds(chromium_us: i64) -> i64 {
    if chromium_us == 0 {
        return 0;
    }
    (chromium_us / 1_000_000) - CHROMIUM_EPOCH_OFFSET_SECONDS
}

/// Convert Unix seconds to a Chromium timestamp (microseconds since 1601-01-01).
fn unix_seconds_to_chromium(unix_s: i64) -> i64 {
    if unix_s == 0 {
        return 0;
    }
    (unix_s + CHROMIUM_EPOCH_OFFSET_SECONDS) * 1_000_000
}

// ---------------------------------------------------------------------------
// ChromiumCookieStore
// ---------------------------------------------------------------------------

/// A cookie store backed by a Chromium profile directory.
///
/// The profile directory should contain a `Cookies` SQLite database file.
/// For agent browser profiles, this is typically:
///   `{agent_profile}/browsers/chromium/Default/`
///
/// For a user's Chrome installation, it's typically:
///   `~/.config/google-chrome/Default/`
#[derive(Debug, Clone)]
pub struct ChromiumCookieStore {
    /// Path to the profile directory containing the `Cookies` file.
    profile_dir: PathBuf,
}

impl ChromiumCookieStore {
    /// Create a new store for the given profile directory.
    pub fn new(profile_dir: impl Into<PathBuf>) -> Self {
        Self {
            profile_dir: profile_dir.into(),
        }
    }

    /// Path to the Cookies SQLite database.
    ///
    /// Newer Chromium versions (≥ ~128) store cookies under `Network/Cookies`
    /// instead of the legacy `Cookies` location. Check both paths.
    pub fn cookie_db_path(&self) -> PathBuf {
        let network_path = self.profile_dir.join("Network").join("Cookies");
        if network_path.exists() {
            return network_path;
        }
        self.profile_dir.join("Cookies")
    }

    /// Open the Cookies database in read-only mode.
    fn open_readonly(&self) -> Result<Connection, CookieError> {
        let db_path = self.cookie_db_path();
        if !db_path.exists() {
            return Err(CookieError::DatabaseNotFound(db_path));
        }
        let conn = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        Ok(conn)
    }

    /// Open the Cookies database in read-write mode, creating it if needed.
    fn open_readwrite(&self) -> Result<Connection, CookieError> {
        let db_path = self.cookie_db_path();

        // Ensure the parent directory exists.
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let needs_init = !db_path.exists();

        let conn = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;

        if needs_init {
            self.initialize_schema(&conn)?;
        }

        Ok(conn)
    }

    /// Create the Chromium cookies table schema in a fresh database.
    fn initialize_schema(&self, conn: &Connection) -> Result<(), CookieError> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS cookies (
                creation_utc INTEGER NOT NULL,
                host_key TEXT NOT NULL,
                top_frame_site_key TEXT NOT NULL DEFAULT '',
                name TEXT NOT NULL,
                value TEXT NOT NULL DEFAULT '',
                encrypted_value BLOB NOT NULL DEFAULT x'',
                path TEXT NOT NULL DEFAULT '/',
                expires_utc INTEGER NOT NULL DEFAULT 0,
                is_secure INTEGER NOT NULL DEFAULT 0,
                is_httponly INTEGER NOT NULL DEFAULT 0,
                last_access_utc INTEGER NOT NULL DEFAULT 0,
                has_expires INTEGER NOT NULL DEFAULT 1,
                is_persistent INTEGER NOT NULL DEFAULT 1,
                priority INTEGER NOT NULL DEFAULT 1,
                samesite INTEGER NOT NULL DEFAULT -1,
                source_scheme INTEGER NOT NULL DEFAULT 0,
                source_port INTEGER NOT NULL DEFAULT -1,
                last_update_utc INTEGER NOT NULL DEFAULT 0,
                source_type INTEGER NOT NULL DEFAULT 0,
                has_cross_site_ancestor INTEGER NOT NULL DEFAULT 0,
                UNIQUE (host_key, top_frame_site_key, name, path, source_scheme, source_port)
            );
            CREATE TABLE IF NOT EXISTS meta (
                key TEXT NOT NULL UNIQUE,
                value TEXT
            );
            INSERT OR IGNORE INTO meta (key, value) VALUES ('version', '24');
            INSERT OR IGNORE INTO meta (key, value) VALUES ('last_compatible_version', '24');",
        )?;
        debug!(path = %self.cookie_db_path().display(), "Created new Chromium Cookies database");
        Ok(())
    }

    /// Build a WHERE clause fragment for domain matching.
    ///
    /// Given domains like `[".chatgpt.com", ".claude.ai"]`, produces SQL
    /// that matches `host_key IN ('.chatgpt.com', 'chatgpt.com', '.claude.ai', 'claude.ai')`.
    fn expand_domains(domains: &[&str]) -> Vec<String> {
        let mut expanded = Vec::new();
        for domain in domains {
            let d = domain.to_string();
            // Add both with-dot and without-dot variants
            if let Some(stripped) = d.strip_prefix('.') {
                expanded.push(d.clone());
                expanded.push(stripped.to_string());
            } else {
                expanded.push(format!(".{d}"));
                expanded.push(d);
            }
        }
        expanded.sort();
        expanded.dedup();
        expanded
    }
}

impl CookieReader for ChromiumCookieStore {
    fn family(&self) -> BrowserFamily {
        BrowserFamily::Chromium
    }

    fn is_accessible(&self) -> bool {
        self.cookie_db_path().exists()
    }

    fn read_cookies(&self, domains: &[&str]) -> Result<Vec<Cookie>, CookieError> {
        let conn = self.open_readonly()?;
        let expanded = Self::expand_domains(domains);

        if expanded.is_empty() {
            return Ok(Vec::new());
        }

        let placeholders: Vec<&str> = expanded.iter().map(|_| "?").collect();
        let sql = format!(
            "SELECT host_key, name, value, encrypted_value, path, \
                    expires_utc, is_secure, is_httponly, samesite, \
                    creation_utc, last_access_utc \
             FROM cookies WHERE host_key IN ({})",
            placeholders.join(", ")
        );

        let mut stmt = conn.prepare(&sql)?;
        let params: Vec<&dyn rusqlite::types::ToSql> =
            expanded.iter().map(|s| s as &dyn rusqlite::types::ToSql).collect();

        let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| {
            let host_key: String = row.get(0)?;
            let name: String = row.get(1)?;
            let value: String = row.get(2)?;
            let encrypted_value: Vec<u8> = row.get(3)?;
            let path: String = row.get(4)?;
            let expires_utc: i64 = row.get(5)?;
            let is_secure: bool = row.get(6)?;
            let is_httponly: bool = row.get(7)?;
            let samesite: i32 = row.get(8)?;
            let creation_utc: i64 = row.get(9)?;
            let last_access_utc: i64 = row.get(10)?;

            let cookie_value = if encrypted_value.is_empty() {
                CookieValue::Plaintext(value)
            } else {
                CookieValue::ChromiumEncrypted {
                    plaintext_field: value,
                    encrypted_blob: encrypted_value,
                }
            };

            let expires = if expires_utc == 0 {
                CookieExpiry::Session
            } else {
                CookieExpiry::AtUnixSeconds(chromium_to_unix_seconds(expires_utc))
            };

            Ok(Cookie {
                domain: host_key,
                name,
                path,
                value: cookie_value,
                expires,
                secure: is_secure,
                http_only: is_httponly,
                same_site: SameSite::from_chromium(samesite),
                created: chromium_to_unix_seconds(creation_utc),
                last_accessed: chromium_to_unix_seconds(last_access_utc),
            })
        })?;

        let mut cookies = Vec::new();
        for row in rows {
            match row {
                Ok(cookie) => cookies.push(cookie),
                Err(e) => warn!("Failed to read cookie row: {e}"),
            }
        }

        debug!(count = cookies.len(), "Read cookies from Chromium store");
        Ok(cookies)
    }
}

impl CookieWriter for ChromiumCookieStore {
    fn write_cookies(&self, cookies: &[Cookie]) -> Result<usize, CookieError> {
        if cookies.is_empty() {
            return Ok(0);
        }

        let conn = self.open_readwrite()?;
        let mut written = 0;

        // Use INSERT OR REPLACE to upsert cookies.
        let mut stmt = conn.prepare(
            "INSERT OR REPLACE INTO cookies (
                creation_utc, host_key, top_frame_site_key, name, value,
                encrypted_value, path, expires_utc, is_secure, is_httponly,
                last_access_utc, has_expires, is_persistent, priority,
                samesite, source_scheme, source_port, last_update_utc,
                source_type, has_cross_site_ancestor
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5,
                ?6, ?7, ?8, ?9, ?10,
                ?11, ?12, ?13, ?14,
                ?15, ?16, ?17, ?18,
                ?19, ?20
            )",
        )?;

        for cookie in cookies {
            let (value_field, encrypted_field): (String, Vec<u8>) = match &cookie.value {
                CookieValue::Plaintext(v) => (v.clone(), Vec::new()),
                CookieValue::ChromiumEncrypted {
                    plaintext_field,
                    encrypted_blob,
                } => (plaintext_field.clone(), encrypted_blob.clone()),
            };

            let (expires_utc, has_expires, is_persistent) = match cookie.expires {
                CookieExpiry::Session => (0i64, 0i32, 0i32),
                CookieExpiry::AtUnixSeconds(s) => (unix_seconds_to_chromium(s), 1, 1),
            };

            // source_scheme: 0 = unset, 1 = non-secure, 2 = secure
            let source_scheme: i32 = if cookie.secure { 2 } else { 0 };

            let result = stmt.execute(params![
                unix_seconds_to_chromium(cookie.created), // creation_utc
                &cookie.domain,                           // host_key
                "",                                       // top_frame_site_key
                &cookie.name,                             // name
                &value_field,                             // value
                &encrypted_field,                         // encrypted_value
                &cookie.path,                             // path
                expires_utc,                              // expires_utc
                cookie.secure,                            // is_secure
                cookie.http_only,                         // is_httponly
                unix_seconds_to_chromium(cookie.last_accessed), // last_access_utc
                has_expires,                              // has_expires
                is_persistent,                            // is_persistent
                1i32,                                     // priority (1 = medium)
                cookie.same_site.to_chromium(),           // samesite
                source_scheme,                            // source_scheme
                -1i32,                                    // source_port (-1 = unset)
                unix_seconds_to_chromium(cookie.last_accessed), // last_update_utc
                0i32,                                     // source_type (0 = unknown)
                0i32,                                     // has_cross_site_ancestor
            ]);

            match result {
                Ok(_) => written += 1,
                Err(e) => warn!(
                    domain = %cookie.domain,
                    name = %cookie.name,
                    "Failed to write cookie: {e}"
                ),
            }
        }

        debug!(
            written,
            total = cookies.len(),
            "Wrote cookies to Chromium store"
        );
        Ok(written)
    }
}

// ---------------------------------------------------------------------------
// Browser discovery
// ---------------------------------------------------------------------------

/// Well-known Chromium-based browser data directories.
///
/// Each entry is `(display_name, relative_path_from_config_or_data_dir)`.
/// The path is OS-specific and resolved by [`discover_installations`].
#[cfg(target_os = "linux")]
const KNOWN_BROWSERS: &[(&str, &str)] = &[
    ("Google Chrome", "google-chrome"),
    ("Chromium", "chromium"),
    ("Microsoft Edge", "microsoft-edge"),
    ("Brave", "BraveSoftware/Brave-Browser"),
    ("Opera", "opera"),
    ("Vivaldi", "vivaldi"),
];

#[cfg(target_os = "macos")]
const KNOWN_BROWSERS: &[(&str, &str)] = &[
    ("Google Chrome", "Google/Chrome"),
    ("Chromium", "Chromium"),
    ("Microsoft Edge", "Microsoft Edge"),
    ("Brave", "BraveSoftware/Brave-Browser"),
    ("Opera", "com.operasoftware.Opera"),
    ("Vivaldi", "Vivaldi"),
];

#[cfg(target_os = "windows")]
const KNOWN_BROWSERS: &[(&str, &str)] = &[
    ("Google Chrome", "Google\\Chrome\\User Data"),
    ("Chromium", "Chromium\\User Data"),
    ("Microsoft Edge", "Microsoft\\Edge\\User Data"),
    ("Brave", "BraveSoftware\\Brave-Browser\\User Data"),
    ("Opera", "Opera Software\\Opera Stable"),
    ("Vivaldi", "Vivaldi\\User Data"),
];

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
const KNOWN_BROWSERS: &[(&str, &str)] = &[];

/// Discover Chromium-based browser installations on the system.
pub fn discover_installations() -> Vec<BrowserInstallation> {
    let mut results = Vec::new();

    for (name, rel_path) in KNOWN_BROWSERS {
        if let Some(data_dir) = resolve_chromium_data_dir(rel_path) {
            if data_dir.is_dir() {
                let profiles = discover_chromium_profiles(&data_dir);
                if !profiles.is_empty() {
                    results.push(BrowserInstallation {
                        family: BrowserFamily::Chromium,
                        name: name.to_string(),
                        data_dir,
                        profiles,
                    });
                }
            }
        }
    }

    results
}

/// Resolve the full data directory path for a Chromium browser.
fn resolve_chromium_data_dir(rel_path: &str) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        // Linux: ~/.config/<rel_path>
        let home = std::env::var_os("HOME")?;
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(&home).join(".config"));
        Some(config.join(rel_path))
    }

    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME")?;
        Some(PathBuf::from(home).join("Library/Application Support").join(rel_path))
    }

    #[cfg(target_os = "windows")]
    {
        let local_app_data = std::env::var_os("LOCALAPPDATA")?;
        Some(PathBuf::from(local_app_data).join(rel_path))
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = rel_path;
        None
    }
}

/// Check if a Chromium profile directory has a Cookies database
/// (either at legacy `Cookies` or newer `Network/Cookies` location).
fn has_cookie_db(profile_dir: &Path) -> bool {
    profile_dir.join("Cookies").exists() || profile_dir.join("Network").join("Cookies").exists()
}

/// Discover profiles within a Chromium data directory.
///
/// Chromium uses `Default/` for the first profile and `Profile N/` for
/// additional profiles.
fn discover_chromium_profiles(data_dir: &Path) -> Vec<BrowserProfileInfo> {
    let mut profiles = Vec::new();

    // Check for Default profile
    let default_dir = data_dir.join("Default");
    if has_cookie_db(&default_dir) {
        profiles.push(BrowserProfileInfo {
            name: "Default".to_string(),
            path: default_dir,
        });
    }

    // Check for numbered profiles (Profile 1, Profile 2, ...)
    if let Ok(entries) = std::fs::read_dir(data_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with("Profile ") && has_cookie_db(&entry.path()) {
                profiles.push(BrowserProfileInfo {
                    name: name_str.to_string(),
                    path: entry.path(),
                });
            }
        }
    }

    // Sort by name for deterministic ordering
    profiles.sort_by(|a, b| a.name.cmp(&b.name));
    profiles
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn make_store_with_cookies(dir: &Path) -> ChromiumCookieStore {
        let store = ChromiumCookieStore::new(dir);
        let conn = store.open_readwrite().unwrap();

        conn.execute(
            "INSERT INTO cookies (
                creation_utc, host_key, name, value, encrypted_value,
                path, expires_utc, is_secure, is_httponly, last_access_utc,
                has_expires, is_persistent, priority, samesite,
                source_scheme, source_port, last_update_utc,
                source_type, has_cross_site_ancestor
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5,
                ?6, ?7, ?8, ?9, ?10,
                ?11, ?12, ?13, ?14,
                ?15, ?16, ?17, ?18, ?19
            )",
            params![
                13_350_000_000_000_000i64, // creation_utc (~2023)
                ".chatgpt.com",
                "__Secure-next-auth.session-token",
                "",
                b"encrypted-blob-data".to_vec(),
                "/",
                13_400_000_000_000_000i64, // expires_utc
                1i32,                      // is_secure
                1i32,                      // is_httponly
                13_350_000_000_000_000i64, // last_access_utc
                1i32,                      // has_expires
                1i32,                      // is_persistent
                1i32,                      // priority
                -1i32,                     // samesite
                2i32,                      // source_scheme
                -1i32,                     // source_port
                13_350_000_000_000_000i64, // last_update_utc
                0i32,                      // source_type
                0i32,                      // has_cross_site_ancestor
            ],
        )
        .unwrap();

        // Add a Claude cookie
        conn.execute(
            "INSERT INTO cookies (
                creation_utc, host_key, name, value, path,
                expires_utc, is_secure, is_httponly, last_access_utc,
                has_expires, is_persistent, priority, samesite,
                source_scheme, source_port, last_update_utc,
                source_type, has_cross_site_ancestor
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5,
                ?6, ?7, ?8, ?9,
                ?10, ?11, ?12, ?13,
                ?14, ?15, ?16, ?17, ?18
            )",
            params![
                13_350_000_000_000_000i64,
                ".claude.ai",
                "sessionKey",
                "sk-session-abc123",
                "/",
                13_400_000_000_000_000i64,
                1i32,
                1i32,
                13_350_000_000_000_000i64,
                1i32,
                1i32,
                1i32,
                -1i32,
                2i32,
                -1i32,
                13_350_000_000_000_000i64,
                0i32,
                0i32,
            ],
        )
        .unwrap();

        drop(conn);
        store
    }

    #[test]
    fn test_read_cookies_by_domain() {
        let dir = TempDir::new().unwrap();
        let store = make_store_with_cookies(dir.path());

        // Read only ChatGPT cookies
        let cookies = store.read_cookies(&[".chatgpt.com"]).unwrap();
        assert_eq!(cookies.len(), 1);
        assert_eq!(cookies[0].name, "__Secure-next-auth.session-token");
        assert!(matches!(
            cookies[0].value,
            CookieValue::ChromiumEncrypted { .. }
        ));

        // Read only Claude cookies
        let cookies = store.read_cookies(&[".claude.ai"]).unwrap();
        assert_eq!(cookies.len(), 1);
        assert_eq!(cookies[0].name, "sessionKey");
        // Claude cookie has plaintext value (no encrypted_value)
        assert!(matches!(cookies[0].value, CookieValue::Plaintext(_)));

        // Read both
        let cookies = store.read_cookies(&[".chatgpt.com", ".claude.ai"]).unwrap();
        assert_eq!(cookies.len(), 2);
    }

    #[test]
    fn test_domain_expansion() {
        // ".chatgpt.com" should match both ".chatgpt.com" and "chatgpt.com"
        let expanded = ChromiumCookieStore::expand_domains(&[".chatgpt.com"]);
        assert!(expanded.contains(&".chatgpt.com".to_string()));
        assert!(expanded.contains(&"chatgpt.com".to_string()));

        // "claude.ai" should also expand to ".claude.ai"
        let expanded = ChromiumCookieStore::expand_domains(&["claude.ai"]);
        assert!(expanded.contains(&".claude.ai".to_string()));
        assert!(expanded.contains(&"claude.ai".to_string()));
    }

    #[test]
    fn test_write_cookies_creates_db() {
        let dir = TempDir::new().unwrap();
        let store = ChromiumCookieStore::new(dir.path());

        assert!(!store.is_accessible());

        let cookies = vec![Cookie {
            domain: ".example.com".to_string(),
            name: "session".to_string(),
            path: "/".to_string(),
            value: CookieValue::Plaintext("abc123".to_string()),
            expires: CookieExpiry::AtUnixSeconds(1700000000),
            secure: true,
            http_only: true,
            same_site: SameSite::Lax,
            created: 1690000000,
            last_accessed: 1690000000,
        }];

        let written = store.write_cookies(&cookies).unwrap();
        assert_eq!(written, 1);
        assert!(store.is_accessible());

        // Read it back
        let read = store.read_cookies(&[".example.com"]).unwrap();
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].name, "session");
        assert!(matches!(read[0].value, CookieValue::Plaintext(ref v) if v == "abc123"));
    }

    #[test]
    fn test_roundtrip_chromium_encrypted() {
        let src_dir = TempDir::new().unwrap();
        let dst_dir = TempDir::new().unwrap();

        let source = make_store_with_cookies(src_dir.path());
        let target = ChromiumCookieStore::new(dst_dir.path());

        // Read encrypted cookies from source
        let cookies = source.read_cookies(&[".chatgpt.com"]).unwrap();
        assert_eq!(cookies.len(), 1);

        // Write to target
        let written = target.write_cookies(&cookies).unwrap();
        assert_eq!(written, 1);

        // Read back from target — encrypted blob should be preserved
        let read_back = target.read_cookies(&[".chatgpt.com"]).unwrap();
        assert_eq!(read_back.len(), 1);
        match (&cookies[0].value, &read_back[0].value) {
            (
                CookieValue::ChromiumEncrypted {
                    encrypted_blob: orig,
                    ..
                },
                CookieValue::ChromiumEncrypted {
                    encrypted_blob: copied,
                    ..
                },
            ) => {
                assert_eq!(orig, copied, "encrypted blob should be preserved");
            }
            _ => panic!("expected ChromiumEncrypted values"),
        }
    }

    #[test]
    fn test_migrate_cookies_across_stores() {
        let src_dir = TempDir::new().unwrap();
        let dst_dir = TempDir::new().unwrap();

        let source = make_store_with_cookies(src_dir.path());
        let target = ChromiumCookieStore::new(dst_dir.path());

        let report =
            crate::migrate_cookies(&source, &target, &[".chatgpt.com", ".claude.ai"]).unwrap();

        assert_eq!(report.cookies_written, 2);
        assert_eq!(report.cookies_skipped, 0);
        assert!(report.domains_found.contains(&".chatgpt.com".to_string()));
        assert!(report.domains_found.contains(&".claude.ai".to_string()));
    }

    #[test]
    fn test_epoch_conversion_roundtrip() {
        let chrome_ts = 13_350_000_000_000_000i64;
        let unix_s = chromium_to_unix_seconds(chrome_ts);
        let back = unix_seconds_to_chromium(unix_s);
        assert_eq!(back, chrome_ts);
    }

    #[test]
    fn test_epoch_conversion_zero() {
        assert_eq!(chromium_to_unix_seconds(0), 0);
        assert_eq!(unix_seconds_to_chromium(0), 0);
    }
}

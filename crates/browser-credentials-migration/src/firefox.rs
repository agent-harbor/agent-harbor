// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Firefox cookie store.
//!
//! Firefox stores cookies in a SQLite database (`cookies.sqlite`) with the
//! `moz_cookies` table.  Unlike Chromium, cookie values are stored in
//! **plaintext** — no encryption is applied.
//!
//! # Profile discovery
//!
//! Firefox profiles live under a browser-specific directory and are listed
//! in `profiles.ini`.  Each profile has a name and either a relative or
//! absolute path.

use super::{
    BrowserFamily, BrowserInstallation, BrowserProfileInfo, Cookie, CookieError, CookieExpiry,
    CookieMetadata, CookieReader, CookieValue, MetadataError, SameSite,
    locations::{BaseDir, BrowserLocations},
    read_metadata_text,
};
use ah_foreign_sqlite::{ForeignOpenOptions, open_foreign_sqlite};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use tracing::{debug, warn};

// ---------------------------------------------------------------------------
// FirefoxCookieStore
// ---------------------------------------------------------------------------

/// A cookie store backed by a Firefox profile directory.
///
/// The profile directory should contain a `cookies.sqlite` file.
#[derive(Debug, Clone)]
pub struct FirefoxCookieStore {
    /// Path to the Firefox profile directory.
    profile_dir: PathBuf,
}

impl FirefoxCookieStore {
    /// Create a new store for the given profile directory.
    pub fn new(profile_dir: impl Into<PathBuf>) -> Self {
        Self {
            profile_dir: profile_dir.into(),
        }
    }

    /// Path to the cookies.sqlite database.
    pub fn cookie_db_path(&self) -> PathBuf {
        self.profile_dir.join("cookies.sqlite")
    }

    /// Open the database read-only, with the untrusted-database hardening
    /// (`ah-foreign-sqlite`): Firefox writes this file, not Agent Harbor.
    ///
    /// `cookies.sqlite` is a WAL-mode database, so the open creates and
    /// writes no file in the profile
    /// ([`ForeignOpenOptions::without_side_files`]): a plain read-only open
    /// would create the `-wal`/`-shm` files a closed Firefox leaves absent,
    /// and write the WAL index into an existing `-shm`
    /// (<https://www.sqlite.org/wal.html#readonly>).
    fn open_readonly(&self) -> Result<Connection, CookieError> {
        let db_path = self.cookie_db_path();
        if !db_path.exists() {
            return Err(CookieError::DatabaseNotFound(db_path));
        }
        Ok(open_foreign_sqlite(
            &db_path,
            ForeignOpenOptions::new().without_side_files(),
        )?)
    }

    /// Read the host, name and expiry of every cookie, and nothing else.
    ///
    /// This is the read `ah credentials scan --browsers` uses; the query
    /// never selects `value`. Schema:
    /// <https://searchfox.org/mozilla-central/source/netwerk/cookie/CookiePersistentStorage.cpp>.
    /// `expiry` is documented as Unix seconds. So that a store written in
    /// milliseconds (as some Firefox builds may write it) is not read as an
    /// expiry thousands of years away, a value too large to be a plausible
    /// second count (beyond the year 5000) is read as milliseconds.
    pub fn read_cookie_metadata(&self) -> Result<Vec<CookieMetadata>, CookieError> {
        ah_foreign_helper::run_or_inline(
            crate::FIREFOX_COOKIES_METADATA_OPERATION,
            self.profile_dir.clone(),
            |profile_dir: PathBuf| Self::new(profile_dir).read_cookie_metadata_in_process(),
        )
    }

    /// [`Self::read_cookie_metadata`] in this process: what the helper runs.
    pub fn read_cookie_metadata_in_process(&self) -> Result<Vec<CookieMetadata>, CookieError> {
        crate::read_cookie_metadata_rows(
            &self.cookie_db_path(),
            &["moz_cookies"],
            "SELECT host, name, expiry FROM moz_cookies",
            firefox_expiry,
        )
    }

    /// Expand domain filters to match Firefox's `host` column conventions.
    ///
    /// Firefox uses a leading dot for domain cookies (e.g., `.google.com`)
    /// and no dot for host-only cookies (`google.com`).  Same as Chromium.
    fn expand_domains(domains: &[&str]) -> Vec<String> {
        let mut expanded = Vec::new();
        for domain in domains {
            let d = domain.to_string();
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

impl CookieReader for FirefoxCookieStore {
    fn family(&self) -> BrowserFamily {
        BrowserFamily::Firefox
    }

    fn is_accessible(&self) -> bool {
        self.cookie_db_path().exists()
    }

    fn read_cookies(&self, domains: &[&str]) -> Result<Vec<Cookie>, CookieError> {
        ah_foreign_helper::run_or_inline(
            crate::FIREFOX_COOKIES_READ_OPERATION,
            (
                self.profile_dir.clone(),
                domains.iter().map(|d| (*d).to_owned()).collect::<Vec<_>>(),
            ),
            |(profile_dir, domains): (PathBuf, Vec<String>)| {
                let domains: Vec<&str> = domains.iter().map(String::as_str).collect();
                Self::new(profile_dir).read_cookies_in_process(&domains)
            },
        )
    }
}

/// Map a `moz_cookies.expiry` value to a [`CookieExpiry`].
///
/// 0 (or a negative value) has no expiry. Values above
/// [`FIREFOX_EXPIRY_MILLIS_THRESHOLD`] are milliseconds.
fn firefox_expiry(raw: i64) -> CookieExpiry {
    if raw <= 0 {
        CookieExpiry::Session
    } else if raw > FIREFOX_EXPIRY_MILLIS_THRESHOLD {
        CookieExpiry::AtUnixSeconds(raw / 1000)
    } else {
        CookieExpiry::AtUnixSeconds(raw)
    }
}

/// 100 billion seconds is past the year 5000, but as milliseconds it is
/// 1973; any real expiry above it is therefore in milliseconds.
const FIREFOX_EXPIRY_MILLIS_THRESHOLD: i64 = 100_000_000_000;

// ---------------------------------------------------------------------------
// Signed-in Firefox Account (`prefs.js`)
// ---------------------------------------------------------------------------

/// The preference holding the signed-in Firefox Account's email.
const SYNC_USERNAME_PREF: &str = "services.sync.username";

/// Read the signed-in Firefox Account email from `<profile_dir>/prefs.js`.
///
/// `prefs.js` is a list of `user_pref("<name>", <value>);` lines
/// (<https://kb.mozillazine.org/Prefs.js_file>); the account email is the
/// string preference `services.sync.username`. `Ok(None)` means the profile
/// is not signed in. This deliberately avoids `signedInUser.json`, which
/// also holds the account's session tokens.
pub fn read_sync_username(profile_dir: &Path) -> Result<Option<String>, MetadataError> {
    let prefs = read_metadata_text(&profile_dir.join("prefs.js"))?;
    Ok(prefs.lines().find_map(parse_sync_username_line))
}

/// Extract the string value from a `user_pref("services.sync.username", "…");`
/// line, or `None` for any other line or a non-string value.
fn parse_sync_username_line(line: &str) -> Option<String> {
    let rest = line.trim().strip_prefix("user_pref(")?.trim_start();
    let rest = rest.strip_prefix('"')?.strip_prefix(SYNC_USERNAME_PREF)?.strip_prefix('"')?;
    let rest = rest.trim_start().strip_prefix(',')?.trim_start().strip_prefix('"')?;
    // Emails contain neither quotes nor backslashes; refuse an escaped value
    // rather than half-decode it.
    let end = rest.find('"')?;
    let value = &rest[..end];
    (!value.is_empty() && !value.contains('\\')).then(|| value.to_string())
}

// ---------------------------------------------------------------------------
// Browser discovery
// ---------------------------------------------------------------------------

/// A Firefox-family browser and the profile roots (the directories holding
/// `profiles.ini`) it may use. Each existing root is reported as its own
/// installation.
struct KnownFirefoxBrowser {
    id: &'static str,
    name: &'static str,
    dirs: &'static [(BaseDir, &'static str)],
}

/// Well-known Firefox-family profile roots, per OS.
///
/// The table is the one in `specs/Credential-Minting-and-Sync.md`
/// § "Browser Scan"; keep the two in step.
#[cfg(target_os = "linux")]
const KNOWN_BROWSERS: &[KnownFirefoxBrowser] = &[
    KnownFirefoxBrowser {
        id: "firefox",
        name: "Firefox",
        dirs: &[
            (BaseDir::Home, ".mozilla/firefox"),
            (BaseDir::Home, "snap/firefox/common/.mozilla/firefox"),
            (
                BaseDir::Home,
                ".var/app/org.mozilla.firefox/.mozilla/firefox",
            ),
        ],
    },
    KnownFirefoxBrowser {
        id: "librewolf",
        name: "LibreWolf",
        dirs: &[(BaseDir::Home, ".librewolf")],
    },
];

#[cfg(target_os = "macos")]
const KNOWN_BROWSERS: &[KnownFirefoxBrowser] = &[
    KnownFirefoxBrowser {
        id: "firefox",
        name: "Firefox",
        dirs: &[(BaseDir::AppSupport, "Firefox")],
    },
    KnownFirefoxBrowser {
        id: "librewolf",
        name: "LibreWolf",
        dirs: &[(BaseDir::AppSupport, "librewolf")],
    },
];

#[cfg(target_os = "windows")]
const KNOWN_BROWSERS: &[KnownFirefoxBrowser] = &[
    KnownFirefoxBrowser {
        id: "firefox",
        name: "Firefox",
        dirs: &[(BaseDir::RoamingAppData, "Mozilla\\Firefox")],
    },
    KnownFirefoxBrowser {
        id: "librewolf",
        name: "LibreWolf",
        dirs: &[(BaseDir::RoamingAppData, "librewolf")],
    },
];

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
const KNOWN_BROWSERS: &[KnownFirefoxBrowser] = &[];

/// Discover Firefox installations under the process environment's home
/// directory.
pub fn discover_installations() -> Vec<BrowserInstallation> {
    match BrowserLocations::from_process_env() {
        Some(locations) => discover_installations_in(&locations),
        None => Vec::new(),
    }
}

/// Discover Firefox-family installations under `locations`.
///
/// Only roots that exist and list at least one profile with a
/// `cookies.sqlite` are reported.
pub fn discover_installations_in(locations: &BrowserLocations) -> Vec<BrowserInstallation> {
    let mut results = Vec::new();

    for browser in KNOWN_BROWSERS {
        for (base, rel_path) in browser.dirs {
            let firefox_dir = locations.resolve(*base, rel_path);
            if !firefox_dir.is_dir() {
                continue;
            }
            let profiles = discover_firefox_profiles(&firefox_dir);
            if !profiles.is_empty() {
                results.push(BrowserInstallation {
                    id: browser.id.to_string(),
                    family: BrowserFamily::Firefox,
                    name: browser.name.to_string(),
                    data_dir: firefox_dir,
                    profiles,
                });
            }
        }
    }

    results
}

/// One `[section]` of an INI file with its `key=value` entries in order.
struct IniSection {
    name: String,
    entries: Vec<(String, String)>,
}

impl IniSection {
    fn get(&self, key: &str) -> Option<&str> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
}

/// Split `profiles.ini` into sections. Lines outside any section, comments
/// (`;` / `#`) and lines without `=` are ignored.
fn parse_ini_sections(content: &str) -> Vec<IniSection> {
    let mut sections: Vec<IniSection> = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
            sections.push(IniSection {
                name: name.trim().to_string(),
                entries: Vec::new(),
            });
            continue;
        }
        if let (Some(section), Some((key, value))) = (sections.last_mut(), line.split_once('=')) {
            section.entries.push((key.trim().to_string(), value.trim().to_string()));
        }
    }
    sections
}

/// Discover profiles by parsing Firefox's `profiles.ini`.
///
/// The file format (<https://kb.mozillazine.org/Profiles.ini_file>) is an INI
/// with one section per profile, plus — since Firefox 67 — one
/// `[Install<hash>]` section per installation naming that installation's
/// default profile:
/// ```text
/// [Profile0]
/// Name=default-release
/// IsRelative=1
/// Path=a1b2c3d4.default-release
/// Default=1
///
/// [Install4F96D1932A9F858E]
/// Default=a1b2c3d4.default-release
/// Locked=1
/// ```
/// When any `[Install…]` section names a default, those are the default
/// profiles; otherwise the legacy `Default=1` marks it. Profiles whose
/// directory resolves outside the root, or that have no `cookies.sqlite`, are
/// skipped.
fn discover_firefox_profiles(firefox_dir: &Path) -> Vec<BrowserProfileInfo> {
    let ini_path = firefox_dir.join("profiles.ini");
    let content = match read_metadata_text(&ini_path) {
        Ok(c) => c,
        Err(e) => {
            debug!("Could not read profiles.ini: {e}");
            return Vec::new();
        }
    };

    let sections = parse_ini_sections(&content);
    let install_defaults: Vec<&str> = sections
        .iter()
        .filter(|section| section.name.starts_with("Install"))
        .filter_map(|section| section.get("Default"))
        .collect();

    let mut profiles = Vec::new();
    for section in sections.iter().filter(|section| section.name.starts_with("Profile")) {
        let (Some(name), Some(rel_path)) = (section.get("Name"), section.get("Path")) else {
            continue;
        };
        let is_relative = section.get("IsRelative").map(|value| value == "1");
        let is_default = if install_defaults.is_empty() {
            section.get("Default") == Some("1")
        } else {
            install_defaults.contains(&rel_path)
        };
        if let Some(profile_path) = resolve_firefox_profile_path(firefox_dir, rel_path, is_relative)
        {
            profiles.push(BrowserProfileInfo {
                name: name.to_string(),
                path: profile_path,
                is_default,
            });
        }
    }

    profiles
}

fn resolve_firefox_profile_path(
    firefox_dir: &Path,
    profile_path: &str,
    is_relative: Option<bool>,
) -> Option<PathBuf> {
    let candidate = if is_relative.unwrap_or(true) {
        firefox_dir.join(profile_path)
    } else {
        PathBuf::from(profile_path)
    };

    let profile_dir = match candidate.canonicalize() {
        Ok(path) => path,
        Err(err) => {
            debug!("Could not canonicalize Firefox profile path {candidate:?}: {err}");
            return None;
        }
    };

    let root = match firefox_dir.canonicalize() {
        Ok(path) => path,
        Err(err) => {
            debug!("Could not canonicalize Firefox profile root {firefox_dir:?}: {err}");
            return None;
        }
    };

    if !profile_dir.starts_with(&root) {
        debug!(
            ?profile_dir,
            ?root,
            "Ignoring Firefox profile outside the profile root"
        );
        return None;
    }

    if !profile_dir.join("cookies.sqlite").exists() {
        return None;
    }

    Some(profile_dir)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// [`CookieReader::read_cookies`] run in this process; the trait method sends
/// it to the foreign-database helper where this process must not parse a
/// browser's store itself (`ah_foreign_helper`).
impl FirefoxCookieStore {
    /// [`CookieReader::read_cookies`] in this process.
    pub fn read_cookies_in_process(&self, domains: &[&str]) -> Result<Vec<Cookie>, CookieError> {
        let conn = self.open_readonly()?;
        let expanded = Self::expand_domains(domains);

        if expanded.is_empty() {
            return Ok(Vec::new());
        }

        let placeholders: Vec<&str> = expanded.iter().map(|_| "?").collect();
        let sql = format!(
            "SELECT host, name, value, path, expiry, \
                    isSecure, isHttpOnly, sameSite, \
                    creationTime, lastAccessed \
             FROM moz_cookies WHERE host IN ({})",
            placeholders.join(", ")
        );

        let mut stmt = conn.prepare(&sql)?;
        let params: Vec<&dyn rusqlite::types::ToSql> =
            expanded.iter().map(|s| s as &dyn rusqlite::types::ToSql).collect();

        let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| {
            let host: String = row.get(0)?;
            let name: String = row.get(1)?;
            let value: String = row.get(2)?;
            let path: String = row.get(3)?;
            let expiry: i64 = row.get(4)?;
            let is_secure: bool = row.get(5)?;
            let is_httponly: bool = row.get(6)?;
            let same_site: i32 = row.get(7)?;
            // Firefox stores creationTime and lastAccessed in microseconds since Unix epoch
            let creation_time: i64 = row.get(8)?;
            let last_accessed: i64 = row.get(9)?;

            let expires = if expiry == 0 {
                CookieExpiry::Session
            } else {
                // Firefox expiry is already in Unix seconds
                CookieExpiry::AtUnixSeconds(expiry)
            };

            Ok(Cookie {
                domain: host,
                name,
                path,
                value: CookieValue::Plaintext(value),
                expires,
                secure: is_secure,
                http_only: is_httponly,
                same_site: SameSite::from_firefox(same_site),
                // Convert Firefox microseconds to seconds
                created: creation_time / 1_000_000,
                last_accessed: last_accessed / 1_000_000,
            })
        })?;

        let mut cookies = Vec::new();
        for row in rows {
            match row {
                Ok(cookie) => cookies.push(cookie),
                Err(e) => warn!("Failed to read Firefox cookie row: {e}"),
            }
        }

        debug!(count = cookies.len(), "Read cookies from Firefox store");
        Ok(cookies)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn create_firefox_cookie_db(dir: &Path) -> PathBuf {
        let db_path = dir.join("cookies.sqlite");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE moz_cookies (
                id INTEGER PRIMARY KEY,
                originAttributes TEXT NOT NULL DEFAULT '',
                name TEXT,
                value TEXT,
                host TEXT,
                path TEXT,
                expiry INTEGER,
                lastAccessed INTEGER,
                creationTime INTEGER,
                isSecure INTEGER,
                isHttpOnly INTEGER,
                inBrowserElement INTEGER DEFAULT 0,
                sameSite INTEGER DEFAULT 0,
                rawSameSite INTEGER DEFAULT 0,
                schemeMap INTEGER DEFAULT 0
            );",
        )
        .unwrap();
        db_path
    }

    fn insert_firefox_cookie(conn: &Connection, host: &str, name: &str, value: &str) {
        conn.execute(
            "INSERT INTO moz_cookies (host, name, value, path, expiry, \
             lastAccessed, creationTime, isSecure, isHttpOnly, sameSite) \
             VALUES (?1, ?2, ?3, '/', ?4, ?5, ?6, 1, 1, 0)",
            rusqlite::params![
                host,
                name,
                value,
                1700000000i64,            // expiry (Unix seconds)
                1_690_000_000_000_000i64, // lastAccessed (microseconds)
                1_690_000_000_000_000i64, // creationTime (microseconds)
            ],
        )
        .unwrap();
    }

    /// SDS2: the store goes through the hardened foreign open, whose
    /// `quick_check` refuses a file that is not a database before any query.
    #[test]
    fn test_read_firefox_cookies_refuses_non_database_store() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("cookies.sqlite"),
            b"invented non-database bytes ".repeat(300),
        )
        .unwrap();
        let store = FirefoxCookieStore::new(dir.path());
        let error = store.read_cookies(&[".example.test"]).unwrap_err();
        assert!(
            matches!(
                error,
                CookieError::ForeignDatabase(
                    ah_foreign_sqlite::ForeignSqliteError::IntegrityCheckFailed { .. }
                )
            ),
            "{error}"
        );
    }

    #[test]
    fn test_read_firefox_cookies() {
        let dir = TempDir::new().unwrap();
        let db_path = create_firefox_cookie_db(dir.path());
        let conn = Connection::open(&db_path).unwrap();

        insert_firefox_cookie(
            &conn,
            ".chatgpt.com",
            "__Secure-next-auth.session-token",
            "tok",
        );
        insert_firefox_cookie(&conn, ".claude.ai", "sessionKey", "sk-abc");
        drop(conn);

        let store = FirefoxCookieStore::new(dir.path());
        assert!(store.is_accessible());

        // Read ChatGPT cookies only
        let cookies = store.read_cookies(&[".chatgpt.com"]).unwrap();
        assert_eq!(cookies.len(), 1);
        assert_eq!(cookies[0].name, "__Secure-next-auth.session-token");
        assert!(matches!(cookies[0].value, CookieValue::Plaintext(ref v) if v == "tok"));

        // Read both services
        let cookies = store.read_cookies(&[".chatgpt.com", ".claude.ai"]).unwrap();
        assert_eq!(cookies.len(), 2);
    }

    #[test]
    fn test_firefox_to_chromium_migration() {
        let ff_dir = TempDir::new().unwrap();
        let chrome_dir = TempDir::new().unwrap();

        let db_path = create_firefox_cookie_db(ff_dir.path());
        let conn = Connection::open(&db_path).unwrap();
        insert_firefox_cookie(&conn, ".claude.ai", "sessionKey", "sk-session-xyz");
        drop(conn);

        let source = FirefoxCookieStore::new(ff_dir.path());
        let target = crate::chromium::ChromiumCookieStore::new(chrome_dir.path());

        let report = crate::migrate_cookies(&source, &target, &[".claude.ai"]).unwrap();

        assert_eq!(report.cookies_written, 1);

        // Verify the cookie was written as plaintext in Chromium format
        let read_back = target.read_cookies(&[".claude.ai"]).unwrap();
        assert_eq!(read_back.len(), 1);
        assert_eq!(read_back[0].name, "sessionKey");
        assert!(matches!(
            read_back[0].value,
            CookieValue::Plaintext(ref v) if v == "sk-session-xyz"
        ));
    }

    #[test]
    fn test_firefox_time_conversion() {
        let dir = TempDir::new().unwrap();
        let db_path = create_firefox_cookie_db(dir.path());
        let conn = Connection::open(&db_path).unwrap();
        insert_firefox_cookie(&conn, ".example.com", "test", "val");
        drop(conn);

        let store = FirefoxCookieStore::new(dir.path());
        let cookies = store.read_cookies(&[".example.com"]).unwrap();
        assert_eq!(cookies.len(), 1);

        // creationTime was 1690000000_000_000 microseconds → 1690000000 seconds
        assert_eq!(cookies[0].created, 1690000000);
        assert_eq!(cookies[0].last_accessed, 1690000000);
        // expiry was 1700000000 (already in seconds)
        assert_eq!(cookies[0].expires, CookieExpiry::AtUnixSeconds(1700000000));
    }

    #[test]
    fn test_parse_profiles_ini() {
        let dir = TempDir::new().unwrap();

        // Create a profiles.ini
        let ini_content = "\
[Profile0]
Name=default-release
IsRelative=1
Path=abc123.default-release
Default=1

[Profile1]
Name=work
IsRelative=1
Path=def456.work
";
        std::fs::write(dir.path().join("profiles.ini"), ini_content).unwrap();

        // Create the profile dirs with cookies.sqlite
        let p0 = dir.path().join("abc123.default-release");
        std::fs::create_dir_all(&p0).unwrap();
        std::fs::write(p0.join("cookies.sqlite"), "").unwrap();

        let p1 = dir.path().join("def456.work");
        std::fs::create_dir_all(&p1).unwrap();
        std::fs::write(p1.join("cookies.sqlite"), "").unwrap();

        let profiles = discover_firefox_profiles(dir.path());
        assert_eq!(profiles.len(), 2);
        assert_eq!(profiles[0].name, "default-release");
        assert_eq!(profiles[1].name, "work");
    }

    #[test]
    fn test_profiles_ini_accepts_absolute_path_inside_profile_root() {
        let dir = TempDir::new().unwrap();
        let profile = dir.path().join("abc123.default-release");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("cookies.sqlite"), "").unwrap();

        let ini_content = format!(
            "\
[Profile0]
Name=default-release
IsRelative=0
Path={}
",
            profile.display()
        );
        std::fs::write(dir.path().join("profiles.ini"), ini_content).unwrap();

        let profiles = discover_firefox_profiles(dir.path());
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].name, "default-release");
        assert_eq!(profiles[0].path, profile.canonicalize().unwrap());
    }

    #[test]
    fn test_profiles_ini_rejects_absolute_path_outside_profile_root() {
        let dir = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let profile = outside.path().join("stolen.default-release");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("cookies.sqlite"), "").unwrap();

        let ini_content = format!(
            "\
[Profile0]
Name=outside
IsRelative=0
Path={}
",
            profile.display()
        );
        std::fs::write(dir.path().join("profiles.ini"), ini_content).unwrap();

        let profiles = discover_firefox_profiles(dir.path());
        assert!(
            profiles.is_empty(),
            "absolute Firefox profile redirects outside the profile root must not be offered for migration"
        );
    }
}

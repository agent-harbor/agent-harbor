// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cookie-based login verification for browser profiles.
//!
//! Checks the Chromium Cookies SQLite database for service-specific session
//! cookies to determine whether a profile is actually logged in, rather than
//! relying solely on metadata declarations.

use std::path::Path;

use ah_foreign_sqlite::{ForeignOpenOptions, open_foreign_sqlite};
use rusqlite::Connection;
use tracing::debug;

/// Result of verifying cookies for a single service.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CookieVerification {
    /// Session cookies were found for this service.
    Verified,
    /// Cookie DB was checked but no matching session cookies were found.
    NoSessionCookies,
    /// Cookie DB file does not exist (profile may not have been used yet).
    NoCookieDb,
    /// Cookie DB could not be opened (locked, corrupted, etc.).
    CookieDbError(String),
}

impl CookieVerification {
    /// Whether this verification result means the user is likely logged in.
    pub fn is_authenticated(&self) -> bool {
        matches!(self, CookieVerification::Verified)
    }
}

impl std::fmt::Display for CookieVerification {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CookieVerification::Verified => write!(f, "verified"),
            CookieVerification::NoSessionCookies => write!(f, "no session cookies"),
            CookieVerification::NoCookieDb => write!(f, "cookie database missing"),
            CookieVerification::CookieDbError(msg) => write!(f, "cookie check failed: {msg}"),
        }
    }
}

/// Which cookies to look for when checking a service.
struct ServiceCookieSpec {
    /// Host keys to match (Chromium stores these with a leading dot for domain cookies).
    host_keys: &'static [&'static str],
    /// Cookie names that indicate an active session.
    /// For most services, finding ANY one of these is sufficient.
    session_cookie_names: &'static [&'static str],
    /// Minimum number of matching cookies required (default 1).
    min_matches: usize,
}

/// Get the cookie spec for a known service.
fn cookie_spec_for_service(service: &str) -> Option<ServiceCookieSpec> {
    match service {
        "ChatGPT" => Some(ServiceCookieSpec {
            host_keys: &[".chatgpt.com", "chatgpt.com", ".openai.com", "openai.com"],
            session_cookie_names: &[
                "__Secure-next-auth.session-token",
                "__Secure-next-auth.session-token.0",
                "__Secure-next-auth.session-token.1",
            ],
            min_matches: 1,
        }),
        "Claude" => Some(ServiceCookieSpec {
            host_keys: &[".claude.ai", "claude.ai"],
            session_cookie_names: &[
                "sessionKey",
                "__Secure-next-auth.session-token",
                "lastActiveOrg",
            ],
            min_matches: 1,
        }),
        "Gemini" => Some(ServiceCookieSpec {
            // Google auth cookies live on .google.com
            host_keys: &[".google.com"],
            session_cookie_names: &["SID", "HSID", "SSID", "APISID", "SAPISID"],
            // Need at least 2 of the 5 Google auth cookies to consider authenticated
            min_matches: 2,
        }),
        "Grok" => Some(ServiceCookieSpec {
            host_keys: &[".x.com", "x.com", ".twitter.com", ".grok.com", "grok.com"],
            session_cookie_names: &["auth_token", "ct0", "sso", "sso-rw"],
            min_matches: 1,
        }),
        "Gmail" => Some(ServiceCookieSpec {
            host_keys: &[".google.com", "mail.google.com"],
            session_cookie_names: &[
                "OSID",
                "__Secure-OSID",
                "GMAIL_AT",
                "SID",
                "HSID",
                "SSID",
                "APISID",
                "SAPISID",
            ],
            min_matches: 2,
        }),
        "Yahoo" => Some(ServiceCookieSpec {
            host_keys: &[
                ".yahoo.com",
                "mail.yahoo.com",
                ".login.yahoo.com",
                "login.yahoo.com",
            ],
            session_cookie_names: &["Y", "T", "F", "PH", "ySID", "A3"],
            min_matches: 2,
        }),
        "Outlook" => Some(ServiceCookieSpec {
            host_keys: &[
                ".live.com",
                "outlook.live.com",
                ".login.live.com",
                "login.live.com",
                ".account.live.com",
                "account.microsoft.com",
                "outlook.office.com",
            ],
            session_cookie_names: &[
                "DefaultAnchorMailbox",
                "MSPAuth",
                "MSPProf",
                "WLSSC",
                "__Host-MSAAUTH",
                "AMRPSSecAuth",
                "AMCAccessToken",
            ],
            min_matches: 2,
        }),
        _ => None,
    }
}

/// Microseconds between the Windows epoch (1601-01-01), which Chromium's
/// cookie times count from, and the Unix epoch.
const CHROMIUM_EPOCH_OFFSET_MICROS: i64 = 11_644_473_600_000_000;

/// The current time as Chromium stores it in `expires_utc`.
fn chromium_now() -> i64 {
    let since_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_micros()).unwrap_or(i64::MAX))
        .unwrap_or(0);
    since_unix.saturating_add(CHROMIUM_EPOCH_OFFSET_MICROS)
}

fn cookies_table_has_column(conn: &Connection, column: &str) -> bool {
    conn.prepare("SELECT name FROM pragma_table_info('cookies')")
        .and_then(|mut stmt| {
            stmt.query_map([], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()
        })
        .map(|columns| columns.iter().any(|name| name == column))
        .unwrap_or(false)
}

/// Check cookies for a single service in the given Cookies database.
fn check_service_cookies(conn: &Connection, spec: &ServiceCookieSpec) -> CookieVerification {
    // Build a query with placeholders for all host_keys and cookie names
    let host_placeholders: Vec<&str> = spec.host_keys.iter().map(|_| "?").collect();
    let name_placeholders: Vec<&str> = spec.session_cookie_names.iter().map(|_| "?").collect();

    // An expired session cookie is not a session: Chromium drops it on load.
    // `expires_utc` is 0 for a cookie that lasts as long as the browser
    // session. A store without the column (older or minimal) is not filtered.
    let unexpired = if cookies_table_has_column(conn, "expires_utc") {
        format!(" AND (expires_utc = 0 OR expires_utc > {})", chromium_now())
    } else {
        String::new()
    };
    let sql = format!(
        "SELECT COUNT(DISTINCT name) FROM cookies WHERE host_key IN ({}) AND name IN ({}){}",
        host_placeholders.join(", "),
        name_placeholders.join(", "),
        unexpired
    );

    let mut stmt = match conn.prepare(&sql) {
        Ok(s) => s,
        Err(e) => return CookieVerification::CookieDbError(e.to_string()),
    };

    // Bind parameters: host_keys first, then cookie names
    let mut params: Vec<&dyn rusqlite::types::ToSql> = Vec::new();
    for host in spec.host_keys {
        params.push(host);
    }
    for name in spec.session_cookie_names {
        params.push(name);
    }

    let count: usize =
        match stmt.query_row(rusqlite::params_from_iter(params.iter()), |row| row.get(0)) {
            Ok(c) => c,
            Err(e) => return CookieVerification::CookieDbError(e.to_string()),
        };

    if count >= spec.min_matches {
        CookieVerification::Verified
    } else {
        CookieVerification::NoSessionCookies
    }
}

/// Verify cookies for a list of services in the given profile.
///
/// The `profile_path` should be the root profile directory (e.g.,
/// `~/.local/share/agent-browser-profiles/chatgpt-main`). The Cookies
/// database is expected at `{profile_path}/browsers/chromium/Default/Cookies`
/// (falling back to `{profile_path}/browsers/chromium/Cookies`).
///
/// Returns a vec of `(service_name, verification_result)` for each service
/// that was checked.
///
/// The profile's cookie store is a foreign file, so in a process that must not
/// parse one (the daemon, SDS3) the check runs in the foreign-database helper
/// ([`VERIFY_PROFILE_COOKIES_OPERATION`]). If the helper cannot run it, every
/// requested service reports [`CookieVerification::CookieDbError`], as an
/// unreadable store does.
pub fn verify_profile_cookies(
    profile_path: &Path,
    services: &[&str],
) -> Vec<(String, CookieVerification)> {
    let owned: Vec<String> = services.iter().map(|s| (*s).to_owned()).collect();
    match ah_foreign_helper::run_or_inline(
        VERIFY_PROFILE_COOKIES_OPERATION,
        (profile_path.to_path_buf(), owned.clone()),
        |(profile_path, services): (std::path::PathBuf, Vec<String>)| {
            let services: Vec<&str> = services.iter().map(String::as_str).collect();
            Ok::<_, String>(verify_profile_cookies_in_process(&profile_path, &services))
        },
    ) {
        Ok(results) => results,
        Err(error) => owned
            .into_iter()
            .map(|service| {
                (
                    service,
                    CookieVerification::CookieDbError(error.to_string()),
                )
            })
            .collect(),
    }
}

/// The `ah foreign-helper` operation of [`verify_profile_cookies`].
pub const VERIFY_PROFILE_COOKIES_OPERATION: &str = "verify-profile-cookies";

/// [`verify_profile_cookies`] in this process: what the helper runs.
pub fn verify_profile_cookies_in_process(
    profile_path: &Path,
    services: &[&str],
) -> Vec<(String, CookieVerification)> {
    let default_db_path =
        profile_path.join("browsers").join("chromium").join("Default").join("Cookies");
    let root_db_path = profile_path.join("browsers").join("chromium").join("Cookies");
    let cookie_db_path = if default_db_path.exists() {
        default_db_path
    } else {
        root_db_path
    };

    if !cookie_db_path.exists() {
        return services
            .iter()
            .map(|s| (s.to_string(), CookieVerification::NoCookieDb))
            .collect();
    }

    // The store is written by Chromium, not by Agent Harbor, so it is opened
    // with the untrusted-database hardening (read-only, so a running browser is
    // not disturbed, plus quick_check and the rest; see `ah-foreign-sqlite`).
    // The check creates and writes no file in the profile: a plain read-only
    // open of a WAL-mode store would create its missing `-wal`/`-shm` files
    // and write the WAL index into an existing `-shm`
    // (<https://www.sqlite.org/wal.html#readonly>).
    let conn = match open_foreign_sqlite(
        &cookie_db_path,
        ForeignOpenOptions::new().without_side_files(),
    ) {
        Ok(c) => c,
        Err(e) => {
            let err = CookieVerification::CookieDbError(e.to_string());
            return services.iter().map(|s| (s.to_string(), err.clone())).collect();
        }
    };

    debug!(path = %cookie_db_path.display(), "Opened Cookies database for verification");

    services
        .iter()
        .map(|service| {
            let result = match cookie_spec_for_service(service) {
                Some(spec) => check_service_cookies(&conn, &spec),
                None => CookieVerification::NoSessionCookies,
            };
            debug!(service = service, result = %result, "Cookie verification");
            (service.to_string(), result)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Create a test Cookies database with the Chromium schema.
    fn create_test_cookie_db(dir: &Path) -> std::path::PathBuf {
        let db_dir = dir.join("browsers/chromium/Default");
        std::fs::create_dir_all(&db_dir).unwrap();
        let db_path = db_dir.join("Cookies");

        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE cookies (
                host_key TEXT NOT NULL,
                name TEXT NOT NULL,
                value TEXT NOT NULL DEFAULT '',
                encrypted_value BLOB NOT NULL DEFAULT x'',
                path TEXT NOT NULL DEFAULT '/',
                expires_utc INTEGER NOT NULL DEFAULT 0,
                is_secure INTEGER NOT NULL DEFAULT 0,
                is_httponly INTEGER NOT NULL DEFAULT 0,
                creation_utc INTEGER NOT NULL DEFAULT 0,
                last_access_utc INTEGER NOT NULL DEFAULT 0
            );",
        )
        .unwrap();

        db_path
    }

    fn insert_cookie(conn: &Connection, host_key: &str, name: &str) {
        conn.execute(
            "INSERT INTO cookies (host_key, name) VALUES (?1, ?2)",
            rusqlite::params![host_key, name],
        )
        .unwrap();
    }

    #[test]
    fn test_no_cookie_db() {
        let dir = TempDir::new().unwrap();
        let results = verify_profile_cookies(dir.path(), &["ChatGPT"]);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].1, CookieVerification::NoCookieDb);
    }

    /// SDS2: the store goes through the hardened foreign open, whose
    /// `quick_check` rejects a file that is not a database before any query.
    #[test]
    fn test_non_database_cookie_store_is_rejected_by_hardened_open() {
        let dir = TempDir::new().unwrap();
        let db_dir = dir.path().join("browsers/chromium/Default");
        std::fs::create_dir_all(&db_dir).unwrap();
        std::fs::write(
            db_dir.join("Cookies"),
            b"invented non-database bytes ".repeat(300),
        )
        .unwrap();

        let results = verify_profile_cookies(dir.path(), &["ChatGPT"]);
        match &results[0].1 {
            CookieVerification::CookieDbError(message) => {
                assert!(
                    message.contains("quick_check"),
                    "unexpected error: {message}"
                )
            }
            other => panic!("expected a hardened-open rejection, got {other:?}"),
        }
    }

    #[test]
    fn test_empty_cookie_db() {
        let dir = TempDir::new().unwrap();
        create_test_cookie_db(dir.path());
        let results = verify_profile_cookies(dir.path(), &["ChatGPT"]);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].1, CookieVerification::NoSessionCookies);
    }

    #[test]
    fn test_chatgpt_verified() {
        let dir = TempDir::new().unwrap();
        let db_path = create_test_cookie_db(dir.path());
        let conn = Connection::open(&db_path).unwrap();
        insert_cookie(&conn, ".chatgpt.com", "__Secure-next-auth.session-token");
        drop(conn);

        let results = verify_profile_cookies(dir.path(), &["ChatGPT"]);
        assert_eq!(results[0].1, CookieVerification::Verified);
    }

    #[test]
    fn an_expired_session_cookie_is_not_a_session() {
        let dir = TempDir::new().unwrap();
        let db_path = create_test_cookie_db(dir.path());
        let conn = Connection::open(&db_path).unwrap();
        let hour = 3_600_000_000_i64;
        conn.execute(
            "INSERT INTO cookies (host_key, name, expires_utc) VALUES \
             ('.chatgpt.com', '__Secure-next-auth.session-token', ?1)",
            [chromium_now() - hour],
        )
        .unwrap();
        drop(conn);

        let results = verify_profile_cookies(dir.path(), &["ChatGPT"]);
        assert_eq!(results[0].1, CookieVerification::NoSessionCookies);

        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE cookies SET expires_utc = ?1",
            [chromium_now() + hour],
        )
        .unwrap();
        drop(conn);
        let results = verify_profile_cookies(dir.path(), &["ChatGPT"]);
        assert_eq!(results[0].1, CookieVerification::Verified);
    }

    #[test]
    fn test_gemini_needs_two_google_cookies() {
        let dir = TempDir::new().unwrap();
        let db_path = create_test_cookie_db(dir.path());
        let conn = Connection::open(&db_path).unwrap();

        // Only one Google cookie — not enough
        insert_cookie(&conn, ".google.com", "SID");
        drop(conn);

        let results = verify_profile_cookies(dir.path(), &["Gemini"]);
        assert_eq!(results[0].1, CookieVerification::NoSessionCookies);

        // Add a second
        let conn = Connection::open(&db_path).unwrap();
        insert_cookie(&conn, ".google.com", "HSID");
        drop(conn);

        let results = verify_profile_cookies(dir.path(), &["Gemini"]);
        assert_eq!(results[0].1, CookieVerification::Verified);
    }

    #[test]
    fn test_grok_verified() {
        let dir = TempDir::new().unwrap();
        let db_path = create_test_cookie_db(dir.path());
        let conn = Connection::open(&db_path).unwrap();
        insert_cookie(&conn, ".x.com", "auth_token");
        drop(conn);

        let results = verify_profile_cookies(dir.path(), &["Grok"]);
        assert_eq!(results[0].1, CookieVerification::Verified);
    }

    #[test]
    fn test_claude_verified() {
        let dir = TempDir::new().unwrap();
        let db_path = create_test_cookie_db(dir.path());
        let conn = Connection::open(&db_path).unwrap();
        insert_cookie(&conn, ".claude.ai", "sessionKey");
        drop(conn);

        let results = verify_profile_cookies(dir.path(), &["Claude"]);
        assert_eq!(results[0].1, CookieVerification::Verified);
    }

    #[test]
    fn test_multiple_services() {
        let dir = TempDir::new().unwrap();
        let db_path = create_test_cookie_db(dir.path());
        let conn = Connection::open(&db_path).unwrap();
        insert_cookie(&conn, ".chatgpt.com", "__Secure-next-auth.session-token");
        // No Claude cookies
        insert_cookie(&conn, ".google.com", "SID");
        insert_cookie(&conn, ".google.com", "HSID");
        drop(conn);

        let results = verify_profile_cookies(dir.path(), &["ChatGPT", "Claude", "Gemini"]);
        assert_eq!(results[0].1, CookieVerification::Verified); // ChatGPT
        assert_eq!(results[1].1, CookieVerification::NoSessionCookies); // Claude
        assert_eq!(results[2].1, CookieVerification::Verified); // Gemini
    }

    #[test]
    fn test_webmail_services_verified() {
        let dir = TempDir::new().unwrap();
        let db_path = create_test_cookie_db(dir.path());
        let conn = Connection::open(&db_path).unwrap();
        insert_cookie(&conn, "mail.google.com", "OSID");
        insert_cookie(&conn, ".google.com", "SID");
        insert_cookie(&conn, ".yahoo.com", "Y");
        insert_cookie(&conn, ".yahoo.com", "T");
        insert_cookie(&conn, "outlook.live.com", "DefaultAnchorMailbox");
        insert_cookie(&conn, ".live.com", "MSPAuth");
        drop(conn);

        let results = verify_profile_cookies(dir.path(), &["Gmail", "Yahoo", "Outlook"]);
        assert_eq!(results[0].1, CookieVerification::Verified);
        assert_eq!(results[1].1, CookieVerification::Verified);
        assert_eq!(results[2].1, CookieVerification::Verified);
    }

    /// The check creates and writes no file in the profile: it is driven over
    /// a WAL-mode `Cookies` store with no side files, with stray empty ones,
    /// and with a crashed writer's `-wal` and `-shm`, and the profile tree
    /// must be byte for byte, size and mtime what it was. A plain read-only
    /// open creates the missing `-wal`/`-shm` and writes the WAL index into
    /// an existing `-shm` (<https://www.sqlite.org/wal.html#readonly>).
    #[test]
    fn test_verification_leaves_wal_cookie_store_untouched() {
        use ah_foreign_sqlite::test_support::{TestLog, assert_reads_leave_store_untouched};

        let mut log = TestLog::new("cookie_check_leaves_wal_store_untouched");
        let root = TempDir::new().unwrap();
        assert_reads_leave_store_untouched(
            root.path(),
            Path::new("browsers/chromium/Default/Cookies"),
            "CREATE TABLE cookies (
                host_key TEXT NOT NULL,
                name TEXT NOT NULL,
                expires_utc INTEGER NOT NULL DEFAULT 0
            );
            INSERT INTO cookies (host_key, name)
            VALUES ('.chatgpt.com', '__Secure-next-auth.session-token');",
            &mut log,
            |profile| {
                // `Verified` proves the store was opened and queried, so the
                // check cannot pass by failing before the open.
                let results = verify_profile_cookies(profile, &["ChatGPT"]);
                assert_eq!(results[0].1, CookieVerification::Verified, "{profile:?}");
            },
        );
    }
}

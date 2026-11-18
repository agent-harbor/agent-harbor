// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-browser cookie reading, writing, and migration.
//!
//! This module provides a browser-agnostic abstraction over cookie storage,
//! enabling cookie migration between different browser families:
//!
//! - **Chromium** (Chrome, Chromium, Edge, Brave, Opera, Vivaldi) — SQLite `cookies` table
//! - **Firefox** — SQLite `cookies.sqlite` with `moz_cookies` table
//! - **Safari** — binary cookies format (not yet implemented)
//!
//! The primary use case is migrating authenticated sessions from a user's
//! personal browser into an agent browser profile so that `ah ask` and
//! `ah research` can reuse existing logins without requiring a manual
//! browser setup step.
//!
//! # Architecture
//!
//! [`CookieReader`] and [`CookieWriter`] are the two core traits.  Every
//! browser family implements `CookieReader`; only Chromium implements
//! `CookieWriter` (since agent profiles always use Chromium via Playwright).
//!
//! [`Cookie`] is the normalized, browser-agnostic representation.  Its
//! [`CookieValue`] enum distinguishes plaintext values (Firefox) from
//! Chromium-encrypted blobs.  When both source and target are Chromium on
//! the same machine, encrypted blobs are copied verbatim — no decryption
//! needed.
//!
//! # Example
//!
//! ```no_run
//! use browser_credentials_migration::{self as bcm, chromium::ChromiumCookieStore};
//!
//! let browsers = bcm::discover_browsers();
//! for browser in &browsers {
//!     println!("{} ({:?}): {} profiles", browser.name, browser.family, browser.profiles.len());
//! }
//!
//! // Migrate ChatGPT + Claude cookies from user's Chrome to an agent profile
//! let source = ChromiumCookieStore::new("/home/user/.config/google-chrome/Default");
//! let mut target = ChromiumCookieStore::new("/home/user/.local/share/agent-browser-profiles/default/browsers/chromium/Default");
//! let report = bcm::migrate_cookies(
//!     &source,
//!     &mut target,
//!     &[".chatgpt.com", ".openai.com", ".claude.ai"],
//! ).unwrap();
//! println!("Migrated {} cookies", report.cookies_written);
//! ```

pub mod chromium;
pub mod firefox;
pub mod import;
pub mod locations;
pub mod scan;
pub mod session;

pub use locations::BrowserLocations;

use ah_foreign_sqlite::{ForeignOpenOptions, open_foreign_sqlite};
use std::fmt;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use tracing::{debug, warn};

// ---------------------------------------------------------------------------
// Browser family
// ---------------------------------------------------------------------------

/// Browser family, determined by cookie storage format.
///
/// Browsers within the same family use identical on-disk formats and
/// (on the same machine/user) compatible encryption.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BrowserFamily {
    /// Chrome, Chromium, Edge, Brave, Opera, Vivaldi.
    /// SQLite `cookies` table with optional OS-level encryption.
    Chromium,
    /// Mozilla Firefox.
    /// SQLite `cookies.sqlite` with `moz_cookies` table, plaintext values.
    Firefox,
    /// Apple Safari (macOS only).
    /// Binary cookies format — not yet implemented.
    Safari,
}

impl fmt::Display for BrowserFamily {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BrowserFamily::Chromium => write!(f, "Chromium"),
            BrowserFamily::Firefox => write!(f, "Firefox"),
            BrowserFamily::Safari => write!(f, "Safari"),
        }
    }
}

// ---------------------------------------------------------------------------
// Cookie value
// ---------------------------------------------------------------------------

/// How the cookie's value is stored.
///
/// Chromium encrypts cookie values with an OS-level key (DPAPI on Windows,
/// Keychain on macOS, GNOME Keyring or a hardcoded key on Linux).  When
/// migrating between Chromium profiles on the **same machine and user**,
/// the encrypted blob can be copied verbatim.
///
/// Firefox stores cookie values in plaintext.  When writing a plaintext
/// value into a Chromium database, it goes into the `value` column with an
/// empty `encrypted_value` — Chromium reads plaintext when no encrypted
/// blob is present.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CookieValue {
    /// Plaintext value (from Firefox, or unencrypted Chromium).
    Plaintext(String),
    /// Chromium encrypted value pair, preserving both DB columns.
    ChromiumEncrypted {
        /// The `value` column (often empty for encrypted cookies).
        plaintext_field: String,
        /// The `encrypted_value` column (the encrypted blob).
        encrypted_blob: Vec<u8>,
    },
}

impl CookieValue {
    /// Get a displayable summary without exposing the actual value.
    pub fn summary(&self) -> &'static str {
        match self {
            CookieValue::Plaintext(_) => "plaintext",
            CookieValue::ChromiumEncrypted { .. } => "chromium-encrypted",
        }
    }
}

// ---------------------------------------------------------------------------
// Cookie expiry
// ---------------------------------------------------------------------------

/// When a cookie expires.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CookieExpiry {
    /// Session cookie — expires when the browser closes.
    Session,
    /// Persistent cookie — expires at this Unix timestamp (seconds since epoch).
    AtUnixSeconds(i64),
}

// ---------------------------------------------------------------------------
// SameSite
// ---------------------------------------------------------------------------

/// The `SameSite` cookie attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SameSite {
    /// Not specified (Chromium value: -1).
    Unspecified,
    /// `SameSite=None` — sent in all contexts.
    None,
    /// `SameSite=Lax` — sent on top-level navigations.
    Lax,
    /// `SameSite=Strict` — sent only for same-site requests.
    Strict,
}

impl SameSite {
    /// Convert from Chromium's integer representation.
    pub fn from_chromium(value: i32) -> Self {
        match value {
            0 => SameSite::None,
            1 => SameSite::Lax,
            2 => SameSite::Strict,
            _ => SameSite::Unspecified,
        }
    }

    /// Convert to Chromium's integer representation.
    pub fn to_chromium(self) -> i32 {
        match self {
            SameSite::Unspecified => -1,
            SameSite::None => 0,
            SameSite::Lax => 1,
            SameSite::Strict => 2,
        }
    }

    /// Convert from Firefox's integer representation.
    pub fn from_firefox(value: i32) -> Self {
        match value {
            0 => SameSite::None,
            1 => SameSite::Lax,
            2 => SameSite::Strict,
            _ => SameSite::Unspecified,
        }
    }
}

// ---------------------------------------------------------------------------
// Cookie (normalized)
// ---------------------------------------------------------------------------

/// A browser cookie in normalized, browser-agnostic form.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Cookie {
    /// Domain or host key (e.g., `.chatgpt.com`).
    pub domain: String,
    /// Cookie name (e.g., `sessionKey`).
    pub name: String,
    /// Cookie path (e.g., `/`).
    pub path: String,
    /// Cookie value — plaintext or encrypted.
    pub value: CookieValue,
    /// When the cookie expires.
    pub expires: CookieExpiry,
    /// Whether this cookie requires HTTPS.
    pub secure: bool,
    /// Whether this cookie is HTTP-only (not accessible via JavaScript).
    pub http_only: bool,
    /// `SameSite` attribute.
    pub same_site: SameSite,
    /// Creation time as Unix timestamp (seconds).
    pub created: i64,
    /// Last access time as Unix timestamp (seconds).
    pub last_accessed: i64,
}

// ---------------------------------------------------------------------------
// Browser discovery types
// ---------------------------------------------------------------------------

/// A browser installation found on the system.
#[derive(Debug, Clone)]
pub struct BrowserInstallation {
    /// Stable kebab-case browser identifier (`chrome`, `brave`, `firefox`, …),
    /// as listed in `specs/Credential-Minting-and-Sync.md` § "Browser Scan".
    pub id: String,
    /// Which family this browser belongs to.
    pub family: BrowserFamily,
    /// Human-readable browser name (e.g., "Google Chrome", "Firefox").
    pub name: String,
    /// Base user-data directory for this browser.
    pub data_dir: PathBuf,
    /// Profiles found within this browser installation.
    pub profiles: Vec<BrowserProfileInfo>,
}

/// A single profile within a browser installation.
#[derive(Debug, Clone)]
pub struct BrowserProfileInfo {
    /// Profile display name (e.g., "Default", "Profile 1", "default-release").
    pub name: String,
    /// Absolute path to the profile directory.
    pub path: PathBuf,
    /// Whether this is the browser's default profile: Chromium `Default`, or
    /// the Firefox profile `profiles.ini` marks with `Default=1` or names in an
    /// `[Install…]` section.
    pub is_default: bool,
}

// ---------------------------------------------------------------------------
// Migration report
// ---------------------------------------------------------------------------

/// Result of a cookie migration operation.
#[derive(Debug, Default)]
pub struct MigrationReport {
    /// Number of cookies successfully written to the target.
    pub cookies_written: usize,
    /// Number of cookies skipped (e.g., duplicates, errors).
    pub cookies_skipped: usize,
    /// Unique domains that had cookies migrated.
    pub domains_found: Vec<String>,
    /// Non-fatal warnings encountered during migration.
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// The `ah foreign-helper` operations of the cookie stores: each parses a
/// browser's cookie database, so a process that must not parse a foreign file
/// itself (the daemon, SDS3) runs them in a helper (`ah_foreign_helper`).
pub const CHROMIUM_COOKIES_READ_OPERATION: &str = "chromium-cookies-read";
/// [`chromium::ChromiumCookieStore::read_all_cookies`].
pub const CHROMIUM_COOKIES_READ_ALL_OPERATION: &str = "chromium-cookies-read-all";
/// [`chromium::ChromiumCookieStore::read_cookie_metadata`].
pub const CHROMIUM_COOKIES_METADATA_OPERATION: &str = "chromium-cookies-metadata";
/// [`CookieWriter::write_cookies`] on a Chromium store.
pub const CHROMIUM_COOKIES_WRITE_OPERATION: &str = "chromium-cookies-write";
/// [`CookieReader::read_cookies`] on a Firefox store.
pub const FIREFOX_COOKIES_READ_OPERATION: &str = "firefox-cookies-read";
/// [`firefox::FirefoxCookieStore::read_cookie_metadata`].
pub const FIREFOX_COOKIES_METADATA_OPERATION: &str = "firefox-cookies-metadata";

/// Errors that can occur during cookie operations.
#[derive(Debug, thiserror::Error)]
pub enum CookieError {
    /// Cookie database file not found at the expected path.
    #[error("cookie database not found: {0}")]
    DatabaseNotFound(PathBuf),

    /// SQLite error while reading or writing cookies.
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),

    /// A source cookie store was refused by the untrusted-database hardening
    /// (`ah-foreign-sqlite`): it failed `quick_check`, or a setting did not
    /// take effect.
    #[error("foreign database error: {0}")]
    ForeignDatabase(#[from] ah_foreign_sqlite::ForeignSqliteError),

    /// Filesystem I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Writing is not supported for this cookie store.
    #[error("write not supported for {0} cookie stores")]
    WriteNotSupported(BrowserFamily),

    /// Other errors.
    #[error("{0}")]
    Other(String),
}

/// A cookie-store operation the foreign-database helper could not run, or
/// whose error arrived from the helper as a message.
impl From<ah_foreign_helper::HelperError> for CookieError {
    fn from(error: ah_foreign_helper::HelperError) -> Self {
        CookieError::Other(error.to_string())
    }
}

// ---------------------------------------------------------------------------
// Traits
// ---------------------------------------------------------------------------

/// Read cookies from a browser's cookie storage.
pub trait CookieReader {
    /// Which browser family this reader handles.
    fn family(&self) -> BrowserFamily;

    /// Whether the underlying cookie database exists and can be opened.
    fn is_accessible(&self) -> bool;

    /// Read cookies whose domain matches any of the given domain filters.
    ///
    /// Domain matching uses suffix-based logic: a filter of `.chatgpt.com`
    /// matches `host_key` values `.chatgpt.com` and `chatgpt.com`.
    fn read_cookies(&self, domains: &[&str]) -> Result<Vec<Cookie>, CookieError>;
}

/// Write cookies into a browser's cookie storage.
///
/// Only Chromium cookie stores support writing, since agent browser profiles
/// always use Chromium (via Playwright).
pub trait CookieWriter {
    /// Write (upsert) cookies into the store.
    ///
    /// Returns the number of cookies successfully written. Existing cookies
    /// with the same `(domain, name, path)` are replaced.
    fn write_cookies(&self, cookies: &[Cookie]) -> Result<usize, CookieError>;
}

// ---------------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------------

/// Discover all browser installations on the current system.
///
/// Scans well-known locations for Chromium-based and Firefox browsers.
/// Only returns installations whose base data directory actually exists.
pub fn discover_browsers() -> Vec<BrowserInstallation> {
    match BrowserLocations::from_process_env() {
        Some(locations) => discover_browsers_in(&locations),
        None => Vec::new(),
    }
}

/// Discover all browser installations under explicit [`BrowserLocations`].
///
/// The same discovery as [`discover_browsers`], rooted wherever `locations`
/// points (for example a fixture home built with
/// [`BrowserLocations::under_home`]).
pub fn discover_browsers_in(locations: &BrowserLocations) -> Vec<BrowserInstallation> {
    let mut browsers = Vec::new();
    browsers.extend(chromium::discover_installations_in(locations));
    browsers.extend(firefox::discover_installations_in(locations));
    browsers
}

// ---------------------------------------------------------------------------
// Cookie metadata (names, hosts, expiry — never values)
// ---------------------------------------------------------------------------

/// The value-free part of a cookie: where it is scoped, what it is called
/// and when it expires.
///
/// Produced by the stores' `read_cookie_metadata` methods for read-only
/// surveys such as `ah credentials scan --browsers`, which must never read
/// cookie values.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CookieMetadata {
    /// Host or domain key (e.g., `.claude.ai`, `mail.google.com`).
    pub host: String,
    /// Cookie name (e.g., `sessionKey`).
    pub name: String,
    /// When the cookie expires.
    pub expires: CookieExpiry,
}

/// Run a fixed `SELECT <host>, <name>, <expiry> FROM <table>` against a
/// browser cookie store and map each row to [`CookieMetadata`].
///
/// The store is opened read-only with the untrusted-database hardening, the
/// integrity scan bounded to `tables`. A running browser can hold a lock that
/// makes the consistent read-only open fail (Chromium keeps its cookie
/// database in exclusive locking mode); the read is then retried as an
/// `immutable=1` snapshot of the main file, which takes no locks and ignores
/// the `-wal` file (<https://www.sqlite.org/uri.html#uriimmutable>). Rows
/// with a NULL host or name are skipped.
///
/// The survey creates and writes no file in the profile directory: the store
/// is opened with [`ForeignOpenOptions::without_side_files`]. A plain
/// read-only connection to a WAL-mode store (Firefox's `cookies.sqlite`)
/// would create a missing `-wal`/`-shm` file and write the WAL index into an
/// existing `-shm` (<https://www.sqlite.org/wal.html#readonly>). That open
/// reads a closed WAL store (no `-wal`) as an immutable snapshot, reads a
/// live one through its `-shm` without writing it, and opens a
/// rollback-journal store plainly. The immutable retry above is unchanged.
pub(crate) fn read_cookie_metadata_rows(
    db_path: &Path,
    tables: &'static [&'static str],
    sql: &str,
    expiry: fn(i64) -> CookieExpiry,
) -> Result<Vec<CookieMetadata>, CookieError> {
    if !db_path.exists() {
        return Err(CookieError::DatabaseNotFound(db_path.to_path_buf()));
    }
    let read = |options: ForeignOpenOptions| -> Result<Vec<CookieMetadata>, CookieError> {
        let conn = open_foreign_sqlite(db_path, options)?;
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<i64>>(2)?,
            ))
        })?;
        let mut cookies = Vec::new();
        for row in rows {
            match row {
                Ok((Some(host), Some(name), raw_expiry)) => cookies.push(CookieMetadata {
                    host,
                    name,
                    expires: expiry(raw_expiry.unwrap_or(0)),
                }),
                Ok(_) => {
                    debug!(path = %db_path.display(), "skipping cookie row without host or name")
                }
                Err(e) => {
                    warn!(path = %db_path.display(), "failed to read cookie metadata row: {e}")
                }
            }
        }
        Ok(cookies)
    };

    let options = ForeignOpenOptions::new().without_side_files().checking_tables(tables);
    match read(options) {
        Ok(cookies) => Ok(cookies),
        Err(first) => {
            debug!(
                path = %db_path.display(),
                "read-only cookie metadata read failed ({first}); retrying as an immutable snapshot"
            );
            read(options.immutable())
        }
    }
}

// ---------------------------------------------------------------------------
// Browser metadata files (`Local State`, `Preferences`, `profiles.ini`, …)
// ---------------------------------------------------------------------------

/// The largest browser metadata file the survey reads (32 MiB).
///
/// `Preferences` and `Local State` are normally well under a megabyte; the
/// bound keeps a corrupt or hostile file from exhausting memory.
pub const MAX_METADATA_FILE_BYTES: u64 = 32 * 1024 * 1024;

/// Why a browser metadata file could not be used.
///
/// Every variant names the file and none carries file contents, so the
/// message is safe to show to the user as a scan issue.
#[derive(Debug, thiserror::Error)]
pub enum MetadataError {
    /// The file does not exist.
    #[error("{} is missing", .path.display())]
    Missing {
        /// The file that was looked for.
        path: PathBuf,
    },
    /// The file exceeds [`MAX_METADATA_FILE_BYTES`].
    #[error("{} is larger than {limit} bytes", .path.display())]
    TooLarge {
        /// The oversized file.
        path: PathBuf,
        /// The limit it exceeded.
        limit: u64,
    },
    /// The file could not be read.
    #[error("cannot read {}: {source}", .path.display())]
    Io {
        /// The unreadable file.
        path: PathBuf,
        /// The underlying error.
        source: std::io::Error,
    },
    /// The file is not UTF-8 text.
    #[error("{} is not valid UTF-8", .path.display())]
    NotUtf8 {
        /// The file with invalid text.
        path: PathBuf,
    },
    /// The file is not valid JSON.
    #[error("{} is not valid JSON ({source})", .path.display())]
    Json {
        /// The malformed file.
        path: PathBuf,
        /// The parser's diagnosis (position only, no file contents).
        source: serde_json::Error,
    },
}

impl MetadataError {
    /// Whether the error only says the file is absent (often expected, e.g.
    /// a Firefox profile without `prefs.js`).
    pub fn is_missing(&self) -> bool {
        matches!(self, MetadataError::Missing { .. })
    }
}

/// Read a browser metadata file as UTF-8 text, refusing files larger than
/// [`MAX_METADATA_FILE_BYTES`].
pub(crate) fn read_metadata_text(path: &Path) -> Result<String, MetadataError> {
    let io_error = |source: std::io::Error| MetadataError::Io {
        path: path.to_path_buf(),
        source,
    };
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(MetadataError::Missing {
                path: path.to_path_buf(),
            });
        }
        Err(e) => return Err(io_error(e)),
    };
    // Read at most one byte past the limit: the length from `metadata()` can
    // change under a concurrent writer, the bounded read cannot.
    let mut bytes = Vec::new();
    file.take(MAX_METADATA_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    if bytes.len() as u64 > MAX_METADATA_FILE_BYTES {
        return Err(MetadataError::TooLarge {
            path: path.to_path_buf(),
            limit: MAX_METADATA_FILE_BYTES,
        });
    }
    String::from_utf8(bytes).map_err(|_| MetadataError::NotUtf8 {
        path: path.to_path_buf(),
    })
}

/// Read and parse a browser metadata JSON file (bounded like
/// [`read_metadata_text`]).
pub(crate) fn read_metadata_json<T: serde::de::DeserializeOwned>(
    path: &Path,
) -> Result<T, MetadataError> {
    let text = read_metadata_text(path)?;
    serde_json::from_str(&text).map_err(|source| MetadataError::Json {
        path: path.to_path_buf(),
        source,
    })
}

// ---------------------------------------------------------------------------
// Migration
// ---------------------------------------------------------------------------

/// Migrate cookies from a source browser profile to a target profile.
///
/// Reads all cookies from `source` whose domain matches any entry in
/// `domains`, then writes them to `target`.  When both source and target
/// are Chromium on the same machine, encrypted blobs are preserved.
///
/// When the source is a different browser family (e.g., Firefox),
/// plaintext values are written to Chromium's `value` column with an
/// empty `encrypted_value`.  Chromium reads plaintext when no encrypted
/// blob is present.
///
/// # Arguments
///
/// * `source` — The browser profile to read cookies from.
/// * `target` — The agent browser profile to write cookies into.
/// * `domains` — Domain filters (e.g., `[".chatgpt.com", ".claude.ai"]`).
///
/// # Returns
///
/// A [`MigrationReport`] with counts and any warnings.
pub fn migrate_cookies(
    source: &dyn CookieReader,
    target: &dyn CookieWriter,
    domains: &[&str],
) -> Result<MigrationReport, CookieError> {
    let cookies = source.read_cookies(domains)?;

    if cookies.is_empty() {
        return Ok(MigrationReport {
            warnings: vec!["No cookies found matching the given domains".to_string()],
            ..Default::default()
        });
    }

    // Collect unique domains for the report
    let mut domains_found: Vec<String> = cookies.iter().map(|c| c.domain.clone()).collect();
    domains_found.sort();
    domains_found.dedup();

    let total = cookies.len();
    let written = target.write_cookies(&cookies)?;

    Ok(MigrationReport {
        cookies_written: written,
        cookies_skipped: total.saturating_sub(written),
        domains_found,
        warnings: Vec::new(),
    })
}

/// Like [`migrate_cookies`], but **decrypts** each Chromium `v10`-encrypted
/// cookie value (Linux basic/"peanuts" OSCrypt) and writes it back as
/// **plaintext** (empty `encrypted_value`).
///
/// This bridges an OSCrypt **backend mismatch**: a standalone Chromium login
/// writes `v10`-encrypted cookies, but an Electron automation profile launched
/// with `--password-store=basic` runs OSCrypt in plaintext mode and cannot
/// decrypt `v10` blobs (it drops them on load, presenting as a logged-out
/// session). Re-encoding the values as plaintext makes them readable by the
/// plaintext-mode target. Non-`v10` values (e.g. `v11` libsecret) are left
/// unchanged and counted in the report's warnings.
pub fn migrate_cookies_decrypted(
    source: &dyn CookieReader,
    target: &dyn CookieWriter,
    domains: &[&str],
) -> Result<MigrationReport, CookieError> {
    let mut cookies = source.read_cookies(domains)?;

    if cookies.is_empty() {
        return Ok(MigrationReport {
            warnings: vec!["No cookies found matching the given domains".to_string()],
            ..Default::default()
        });
    }

    let mut not_v10 = 0usize;
    for cookie in &mut cookies {
        if let CookieValue::ChromiumEncrypted { encrypted_blob, .. } = &cookie.value {
            match crate::chromium::decrypt_v10_value_for_host(encrypted_blob, Some(&cookie.domain))
            {
                Some(plaintext) => {
                    cookie.value =
                        CookieValue::Plaintext(String::from_utf8_lossy(&plaintext).into_owned());
                }
                None => not_v10 += 1,
            }
        }
    }

    let mut domains_found: Vec<String> = cookies.iter().map(|c| c.domain.clone()).collect();
    domains_found.sort();
    domains_found.dedup();

    let total = cookies.len();
    let written = target.write_cookies(&cookies)?;

    let mut warnings = Vec::new();
    if not_v10 > 0 {
        warnings.push(format!(
            "{not_v10} cookie value(s) were not Linux v10/basic-encrypted and were copied unchanged"
        ));
    }

    Ok(MigrationReport {
        cookies_written: written,
        cookies_skipped: total.saturating_sub(written),
        domains_found,
        warnings,
    })
}

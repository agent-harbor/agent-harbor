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
    CookieMetadata, CookieReader, CookieValue, CookieWriter, MetadataError, SameSite,
    locations::{BaseDir, BrowserLocations},
    read_metadata_json,
};
use ah_foreign_sqlite::{
    ForeignOpenOptions, ForeignWriteOptions, open_foreign_sqlite, open_foreign_sqlite_read_write,
};
use rusqlite::{Connection, params};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};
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
// Linux v10 cookie decryption ("basic" / "peanuts" OSCrypt)
// ---------------------------------------------------------------------------

/// Decrypt a Chromium `v10` cookie value as encrypted by the Linux **basic**
/// OSCrypt backend (the hardcoded "peanuts" password).
///
/// Returns the plaintext value (with the 32-byte SHA-256 domain-binding prefix
/// that modern Chromium prepends already stripped), or `None` if the blob is
/// not `v10`-encrypted or cannot be decrypted.
///
/// This exists for the **decrypt-to-plaintext** migration path: when the target
/// browser runs OSCrypt in plaintext mode (e.g. Electron launched with
/// `--password-store=basic`, which on some builds stores cookie values
/// unencrypted), it cannot decrypt `v10` blobs written by a standalone Chromium,
/// and silently drops them on load. Re-encoding the values as plaintext lets the
/// target read them. See `migrate_cookies_decrypted` and the Agent Browser
/// Profiles spec ("Cookie encryption / OSCrypt password store").
pub fn decrypt_v10_value(blob: &[u8]) -> Option<Vec<u8>> {
    decrypt_v10_value_for_host(blob, None)
}

/// Derive a 16-byte AES-128 key using PBKDF2-HMAC-SHA1 (`dkLen = 16`).
fn pbkdf2_hmac_sha1_16(password: &[u8], salt: &[u8], iterations: u32) -> Option<[u8; 16]> {
    use hmac::{Hmac, Mac};
    use sha1::Sha1;

    if iterations == 0 {
        return None;
    }
    let mut mac = Hmac::<Sha1>::new_from_slice(password).ok()?;
    mac.update(salt);
    mac.update(&1u32.to_be_bytes());
    let mut u = mac.finalize().into_bytes();
    let mut t = u;
    for _ in 1..iterations {
        let mut mac = Hmac::<Sha1>::new_from_slice(password).ok()?;
        mac.update(&u);
        u = mac.finalize().into_bytes();
        for (ti, ui) in t.iter_mut().zip(u.iter()) {
            *ti ^= *ui;
        }
    }
    t[..16].try_into().ok()
}

/// Environment variable carrying an explicit Chromium Safe Storage password.
/// When it is set and non-empty it is the *only* source of the Safe Storage
/// key: the OS keychain is not consulted. That makes a run reproducible on a
/// machine whose keychain must not be touched (CI, a hermetic test) and gives
/// an operator a way to supply the password without a keychain prompt.
pub const SAFE_STORAGE_PASSWORD_ENV: &str = "AH_CHROME_SAFE_STORAGE_PASSWORD";

/// How many times this process resolved the Safe Storage key (see
/// [`keystore_unlock_count`]).
static KEYSTORE_UNLOCKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The number of times this process has resolved the Safe Storage key.
///
/// The key is resolved lazily on the first `v10` value and cached for the rest
/// of the process, so the value is `0` before any such value was decrypted and
/// `1` afterwards. On macOS the resolution is the Keychain lookup (an unlock can
/// be an interactive OS prompt) unless [`SAFE_STORAGE_PASSWORD_ENV`] is set, in
/// which case the key is derived from that password and counted the same way.
/// The import report exposes it so a run can show the lookup happened once and
/// not once per profile; two profiles of one installation are tested, several
/// installations in one run are not.
pub fn keystore_unlock_count() -> usize {
    KEYSTORE_UNLOCKS.load(std::sync::atomic::Ordering::SeqCst)
}

/// Return cached macOS Chromium Safe Storage AES-128 keys derived from the user's
/// login Keychain (`PBKDF2-HMAC-SHA1(password, "saltysalt", 1003, 16)`).
fn macos_safe_storage_keys() -> &'static Vec<[u8; 16]> {
    static KEYS: std::sync::OnceLock<Vec<[u8; 16]>> = std::sync::OnceLock::new();
    KEYS.get_or_init(|| {
        // Counted inside the one-time initializer: this is the unlock.
        KEYSTORE_UNLOCKS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut keys = Vec::new();
        let env_pw =
            ah_proc_contain::server_secrets::var(SAFE_STORAGE_PASSWORD_ENV).unwrap_or_default();
        let env_pw = env_pw.trim();
        // Only the macOS branch below consults a keychain; elsewhere the flag is moot.
        #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
        let explicit_password = !env_pw.is_empty();
        if explicit_password {
            if let Some(key) = pbkdf2_hmac_sha1_16(env_pw.as_bytes(), b"saltysalt", 1003) {
                keys.push(key);
            }
        }
        // A test run reads no browser Safe Storage password from the
        // developer's Keychain unless it opted in; it supplies one explicitly.
        #[cfg(target_os = "macos")]
        if !explicit_password && ah_domain_types::test_harness::os_keyring_refusal().is_none() {
            use ah_process_output::ReliableOutput;
            for (account, service) in [
                ("Chrome", "Chrome Safe Storage"),
                ("Chromium", "Chromium Safe Storage"),
                ("Brave", "Brave Safe Storage"),
                ("Microsoft Edge", "Microsoft Edge Safe Storage"),
            ] {
                if let Ok(output) = std::process::Command::new("security")
                    .args(["find-generic-password", "-w", "-a", account, "-s", service])
                    .reliable_output()
                {
                    if output.status.success() {
                        let pw = String::from_utf8_lossy(&output.stdout);
                        let trimmed = pw.trim_end_matches(&['\r', '\n'][..]);
                        if !trimmed.is_empty() {
                            if let Some(key) =
                                pbkdf2_hmac_sha1_16(trimmed.as_bytes(), b"saltysalt", 1003)
                            {
                                if !keys.contains(&key) {
                                    keys.push(key);
                                }
                            }
                        }
                    }
                }
            }
        }
        keys
    })
}

/// Decrypt a Chromium `v10` cookie value (supporting both macOS Keychain
/// Safe Storage and Linux basic/"peanuts" OSCrypt) and strip the 32-byte
/// `SHA256(host_key)` domain-binding prefix introduced in Chromium cookie DB v24.
pub fn decrypt_v10_value_for_host(blob: &[u8], host_key: Option<&str>) -> Option<Vec<u8>> {
    use aes::Aes128;
    use aes::cipher::{BlockDecryptMut, KeyIvInit, block_padding::Pkcs7};
    use sha2::{Digest, Sha256};

    if blob.len() < 3 || &blob[0..3] != b"v10" {
        return None;
    }
    let ciphertext = &blob[3..];
    if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(16) {
        return None;
    }

    let iv = [0x20u8; 16];
    type Dec = cbc::Decryptor<Aes128>;
    let expected_host_hash: Option<[u8; 32]> = host_key.map(|hk| {
        let digest = Sha256::digest(hk.as_bytes());
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&digest);
        arr
    });

    // 1. Try macOS Keychain Safe Storage keys (when on macOS or env override is set).
    for key in macos_safe_storage_keys() {
        if let Ok(plaintext) =
            Dec::new(key.into(), &iv.into()).decrypt_padded_vec_mut::<Pkcs7>(ciphertext)
        {
            if let Some(hash) = &expected_host_hash {
                if plaintext.len() >= 32 && &plaintext[..32] == hash.as_slice() {
                    return Some(plaintext[32..].to_vec());
                }
            }
            if plaintext.len() >= 32
                && std::str::from_utf8(&plaintext).is_err()
                && std::str::from_utf8(&plaintext[32..]).is_ok()
            {
                return Some(plaintext[32..].to_vec());
            }
            if std::str::from_utf8(&plaintext).is_ok() {
                return Some(plaintext);
            }
        }
    }

    // 2. Try Linux basic ("peanuts") OSCrypt key (1 iteration).
    let peanuts_key = pbkdf2_hmac_sha1_16(b"peanuts", b"saltysalt", 1)?;
    let plaintext = Dec::new(&peanuts_key.into(), &iv.into())
        .decrypt_padded_vec_mut::<Pkcs7>(ciphertext)
        .ok()?;

    if let Some(hash) = &expected_host_hash {
        if plaintext.len() >= 32 && &plaintext[..32] == hash.as_slice() {
            return Some(plaintext[32..].to_vec());
        }
    }
    if plaintext.len() >= 32 {
        Some(plaintext[32..].to_vec())
    } else {
        Some(plaintext)
    }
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

    /// Open the Cookies database read-only, with the untrusted-database
    /// hardening (`ah-foreign-sqlite`): a source store is written by a
    /// browser, not by Agent Harbor. Reads of a managed import target go
    /// through the same path; the hardening costs them nothing but the
    /// `quick_check` of a small file.
    ///
    /// The open creates and writes no file in the profile
    /// ([`ForeignOpenOptions::without_side_files`]): a plain read-only open
    /// of a WAL-mode store creates its missing `-wal`/`-shm` files and writes
    /// the WAL index into an existing `-shm`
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

    /// Open the Cookies database in read-write mode, creating it if needed.
    fn open_readwrite(&self) -> Result<Connection, CookieError> {
        let db_path = self.cookie_db_path();

        // Ensure the parent directory exists; directories created for the
        // store are owner-only.
        if let Some(parent) = db_path.parent() {
            create_owner_only_dir_all(parent)?;
        }

        let needs_init = prepare_cookie_db_file_for_write(&db_path)?;

        // The store may be a browser's own (a profile the browser has
        // written), so it is opened with the untrusted-database hardening
        // (`ah-foreign-sqlite`): `quick_check` runs before the first write,
        // and a planted trigger on `cookies` cannot call a function that is
        // not innocuous when the cookies are inserted. A store that
        // `prepare_cookie_db_file_for_write` has just created is empty, which
        // passes the check; the hardened open never creates a file itself.
        let conn = open_foreign_sqlite_read_write(&db_path, ForeignWriteOptions::new())?;

        if needs_init {
            self.initialize_schema(&conn)?;
        }

        harden_cookie_storage_permissions(&db_path)?;
        Ok(conn)
    }

    /// Create the Chromium cookies table schema in a fresh database.
    ///
    /// The unique index is Chromium's own (store version 24), which includes
    /// `has_cross_site_ancestor`, so a store Agent Harbor creates is keyed the
    /// way the Electron automation browser that later reads it expects.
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
                has_cross_site_ancestor INTEGER NOT NULL DEFAULT 0
            );
            CREATE UNIQUE INDEX IF NOT EXISTS cookies_unique_index ON cookies (
                host_key, top_frame_site_key, has_cross_site_ancestor, name, path,
                source_scheme, source_port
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

    /// Read all cookies from this Chromium cookie store without domain filtering.
    pub fn read_all_cookies(&self) -> Result<Vec<Cookie>, CookieError> {
        ah_foreign_helper::run_or_inline(
            crate::CHROMIUM_COOKIES_READ_ALL_OPERATION,
            self.profile_dir.clone(),
            |profile_dir: PathBuf| Self::new(profile_dir).read_all_cookies_in_process(),
        )
    }

    /// [`Self::read_all_cookies`] in this process: what the helper runs.
    pub fn read_all_cookies_in_process(&self) -> Result<Vec<Cookie>, CookieError> {
        let conn = self.open_readonly()?;
        let mut stmt = conn.prepare(
            "SELECT host_key, name, value, encrypted_value, path, \
                    expires_utc, is_secure, is_httponly, samesite, \
                    creation_utc, last_access_utc \
             FROM cookies",
        )?;

        let rows = stmt.query_map([], |row| {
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

        Ok(cookies)
    }

    /// Read the host, name and expiry of every cookie, and nothing else.
    ///
    /// This is the read `ah credentials scan --browsers` uses. The query
    /// never selects `value` or `encrypted_value`, so no cookie value leaves
    /// SQLite, nothing is decrypted, and the OS keystore is never asked for
    /// the browser's key. Column semantics:
    /// <https://source.chromium.org/chromium/chromium/src/+/main:net/extras/sqlite/sqlite_persistent_cookie_store.cc>
    /// (`expires_utc` is microseconds since 1601-01-01 UTC; 0 means a
    /// browser-session cookie).
    pub fn read_cookie_metadata(&self) -> Result<Vec<CookieMetadata>, CookieError> {
        ah_foreign_helper::run_or_inline(
            crate::CHROMIUM_COOKIES_METADATA_OPERATION,
            self.profile_dir.clone(),
            |profile_dir: PathBuf| Self::new(profile_dir).read_cookie_metadata_in_process(),
        )
    }

    /// [`Self::read_cookie_metadata`] in this process: what the helper runs.
    pub fn read_cookie_metadata_in_process(&self) -> Result<Vec<CookieMetadata>, CookieError> {
        crate::read_cookie_metadata_rows(
            &self.cookie_db_path(),
            &["cookies"],
            "SELECT host_key, name, expires_utc FROM cookies",
            |expires_utc| {
                if expires_utc == 0 {
                    CookieExpiry::Session
                } else {
                    CookieExpiry::AtUnixSeconds(chromium_to_unix_seconds(expires_utc))
                }
            },
        )
    }

    /// Read all cookies from this Chromium cookie store, decrypting any `v10`
    /// encrypted cookie values into plaintext so the resulting cookies are
    /// portable across machines/executors when sealed in the vault.
    pub fn read_all_cookies_decrypted(&self) -> Result<Vec<Cookie>, CookieError> {
        let mut cookies = self.read_all_cookies()?;
        for cookie in &mut cookies {
            if let CookieValue::ChromiumEncrypted { encrypted_blob, .. } = &cookie.value {
                if let Some(plaintext) =
                    decrypt_v10_value_for_host(encrypted_blob, Some(&cookie.domain))
                {
                    cookie.value =
                        CookieValue::Plaintext(String::from_utf8_lossy(&plaintext).into_owned());
                }
            }
        }
        Ok(cookies)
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
        ah_foreign_helper::run_or_inline(
            crate::CHROMIUM_COOKIES_READ_OPERATION,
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

/// The `has_cross_site_ancestor` Chromium records for an unpartitioned cookie
/// (empty `top_frame_site_key`).
///
/// Chromium keys a stored cookie by its partition key, `has_cross_site_ancestor`
/// included, and deletes the old row by that key when it updates a cookie. A
/// row written with any other value is missed by that delete, so Chromium's
/// update would leave it beside the new row: two rows for one cookie.
const UNPARTITIONED_HAS_CROSS_SITE_ANCESTOR: i32 = 1;

/// Bring the store's unpartitioned rows to what Chromium records.
///
/// Agent Harbor wrote `has_cross_site_ancestor = 0` before it matched
/// Chromium, and Chromium's own update never replaces such a row: its delete
/// misses the row, and its insert either adds a second row (a store with
/// Chromium's unique index) or fails against the older table constraint, which
/// loses the renewed cookie. A row with 0 that already has a twin with 1 is the
/// stale copy and is removed; every other one is set to 1.
fn normalize_unpartitioned_rows(conn: &Connection) -> Result<(), CookieError> {
    let removed = conn.execute(
        "DELETE FROM cookies WHERE top_frame_site_key = '' AND has_cross_site_ancestor != ?1 \
         AND EXISTS (SELECT 1 FROM cookies AS twin WHERE twin.host_key = cookies.host_key \
         AND twin.name = cookies.name AND twin.path = cookies.path \
         AND twin.top_frame_site_key = '' AND twin.has_cross_site_ancestor = ?1)",
        params![UNPARTITIONED_HAS_CROSS_SITE_ANCESTOR],
    )?;
    let updated = conn.execute(
        "UPDATE cookies SET has_cross_site_ancestor = ?1 \
         WHERE top_frame_site_key = '' AND has_cross_site_ancestor != ?1",
        params![UNPARTITIONED_HAS_CROSS_SITE_ANCESTOR],
    )?;
    if removed + updated > 0 {
        debug!(
            removed,
            updated, "Normalized unpartitioned cookie rows to Chromium's form"
        );
    }
    Ok(())
}

impl CookieWriter for ChromiumCookieStore {
    fn write_cookies(&self, cookies: &[Cookie]) -> Result<usize, CookieError> {
        ah_foreign_helper::run_or_inline(
            crate::CHROMIUM_COOKIES_WRITE_OPERATION,
            (self.profile_dir.clone(), cookies.to_vec()),
            |(profile_dir, cookies): (PathBuf, Vec<Cookie>)| {
                Self::new(profile_dir).write_cookies_in_process(&cookies)
            },
        )
    }
}

/// Prepare a Chromium Cookies database for writing.
///
/// Cookie databases contain bearer tokens and session material. On Unix, create
/// new stores with an owner-only mode before SQLite opens them so permissive
/// process umasks cannot leave a world-readable secret store behind.
fn prepare_cookie_db_file_for_write(db_path: &Path) -> Result<bool, CookieError> {
    if db_path.exists() {
        harden_cookie_storage_permissions(db_path)?;
        return Ok(false);
    }

    create_cookie_db_file_owner_only(db_path)
}

#[cfg(unix)]
fn create_cookie_db_file_owner_only(db_path: &Path) -> Result<bool, CookieError> {
    use std::io::ErrorKind;
    use std::os::unix::fs::OpenOptionsExt;

    match fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(db_path)
    {
        Ok(file) => {
            drop(file);
            Ok(true)
        }
        Err(err) if err.kind() == ErrorKind::AlreadyExists => {
            harden_cookie_storage_permissions(db_path)?;
            Ok(false)
        }
        Err(err) => Err(err.into()),
    }
}

/// Without Unix modes the file is created plainly. It must exist before the
/// hardened read-write open, which never creates a file.
#[cfg(not(unix))]
fn create_cookie_db_file_owner_only(db_path: &Path) -> Result<bool, CookieError> {
    use std::io::ErrorKind;

    match fs::OpenOptions::new().read(true).write(true).create_new(true).open(db_path) {
        Ok(file) => {
            drop(file);
            Ok(true)
        }
        Err(err) if err.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(err) => Err(err.into()),
    }
}

/// `create_dir_all`, with every directory it creates owner-only (`0700`, or
/// narrower if the umask removes owner bits).
///
/// SQLite needs no umask to keep the store's sidecars private: its Unix VFS
/// creates the `-journal`, `-wal` and `-shm` files with the database file's
/// own permission bits (and `fchmod`s them to exactly those), and the
/// database is made `0600` before it is opened. Narrowing the process-wide
/// umask instead would also narrow every directory and file another thread
/// creates meanwhile.
#[cfg(unix)]
fn create_owner_only_dir_all(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;

    fs::DirBuilder::new().recursive(true).mode(0o700).create(path)
}

#[cfg(not(unix))]
fn create_owner_only_dir_all(path: &Path) -> std::io::Result<()> {
    fs::create_dir_all(path)
}

#[cfg(unix)]
fn harden_cookie_storage_permissions(db_path: &Path) -> Result<(), CookieError> {
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt;

    fn sidecar_path(db_path: &Path, suffix: &str) -> Option<PathBuf> {
        let mut file_name: OsString = db_path.file_name()?.to_os_string();
        file_name.push(suffix);
        Some(db_path.with_file_name(file_name))
    }

    let mut paths = vec![db_path.to_path_buf()];
    paths.extend(
        ["-journal", "-wal", "-shm"]
            .into_iter()
            .filter_map(|suffix| sidecar_path(db_path, suffix)),
    );

    for path in paths {
        match fs::metadata(&path) {
            Ok(metadata) if metadata.is_file() => {
                let mut permissions = metadata.permissions();
                permissions.set_mode(0o600);
                fs::set_permissions(&path, permissions)?;
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }

    Ok(())
}

#[cfg(not(unix))]
fn harden_cookie_storage_permissions(_db_path: &Path) -> Result<(), CookieError> {
    Ok(())
}

// ---------------------------------------------------------------------------
// Browser discovery
// ---------------------------------------------------------------------------

/// A Chromium-family browser and the user-data directories it may use.
///
/// `id` is the stable kebab-case identifier reported by
/// `ah credentials scan --browsers`; `name` is the human name. A browser can
/// have several candidate directories (a distribution package next to a
/// Snap or Flatpak build); each existing one is reported as its own
/// installation.
struct KnownChromiumBrowser {
    id: &'static str,
    name: &'static str,
    dirs: &'static [(BaseDir, &'static str)],
}

/// Well-known Chromium-family user-data directories, per OS.
///
/// The table is the one in `specs/Credential-Minting-and-Sync.md`
/// § "Browser Scan"; keep the two in step.
#[cfg(target_os = "linux")]
const KNOWN_BROWSERS: &[KnownChromiumBrowser] = &[
    KnownChromiumBrowser {
        id: "chrome",
        name: "Google Chrome",
        dirs: &[
            (BaseDir::XdgConfig, "google-chrome"),
            (
                BaseDir::Home,
                ".var/app/com.google.Chrome/config/google-chrome",
            ),
        ],
    },
    KnownChromiumBrowser {
        id: "chromium",
        name: "Chromium",
        dirs: &[
            (BaseDir::XdgConfig, "chromium"),
            (BaseDir::Home, "snap/chromium/common/chromium"),
        ],
    },
    KnownChromiumBrowser {
        id: "edge",
        name: "Microsoft Edge",
        dirs: &[(BaseDir::XdgConfig, "microsoft-edge")],
    },
    KnownChromiumBrowser {
        id: "brave",
        name: "Brave",
        dirs: &[(BaseDir::XdgConfig, "BraveSoftware/Brave-Browser")],
    },
    KnownChromiumBrowser {
        id: "opera",
        name: "Opera",
        dirs: &[(BaseDir::XdgConfig, "opera")],
    },
    KnownChromiumBrowser {
        id: "vivaldi",
        name: "Vivaldi",
        dirs: &[(BaseDir::XdgConfig, "vivaldi")],
    },
];

#[cfg(target_os = "macos")]
const KNOWN_BROWSERS: &[KnownChromiumBrowser] = &[
    KnownChromiumBrowser {
        id: "chrome",
        name: "Google Chrome",
        dirs: &[(BaseDir::AppSupport, "Google/Chrome")],
    },
    KnownChromiumBrowser {
        id: "chromium",
        name: "Chromium",
        dirs: &[(BaseDir::AppSupport, "Chromium")],
    },
    KnownChromiumBrowser {
        id: "edge",
        name: "Microsoft Edge",
        dirs: &[(BaseDir::AppSupport, "Microsoft Edge")],
    },
    KnownChromiumBrowser {
        id: "brave",
        name: "Brave",
        dirs: &[(BaseDir::AppSupport, "BraveSoftware/Brave-Browser")],
    },
    KnownChromiumBrowser {
        id: "arc",
        name: "Arc",
        dirs: &[(BaseDir::AppSupport, "Arc/User Data")],
    },
    KnownChromiumBrowser {
        id: "opera",
        name: "Opera",
        dirs: &[(BaseDir::AppSupport, "com.operasoftware.Opera")],
    },
    KnownChromiumBrowser {
        id: "vivaldi",
        name: "Vivaldi",
        dirs: &[(BaseDir::AppSupport, "Vivaldi")],
    },
];

#[cfg(target_os = "windows")]
const KNOWN_BROWSERS: &[KnownChromiumBrowser] = &[
    KnownChromiumBrowser {
        id: "chrome",
        name: "Google Chrome",
        dirs: &[(BaseDir::LocalAppData, "Google\\Chrome\\User Data")],
    },
    KnownChromiumBrowser {
        id: "chromium",
        name: "Chromium",
        dirs: &[(BaseDir::LocalAppData, "Chromium\\User Data")],
    },
    KnownChromiumBrowser {
        id: "edge",
        name: "Microsoft Edge",
        dirs: &[(BaseDir::LocalAppData, "Microsoft\\Edge\\User Data")],
    },
    KnownChromiumBrowser {
        id: "brave",
        name: "Brave",
        dirs: &[(
            BaseDir::LocalAppData,
            "BraveSoftware\\Brave-Browser\\User Data",
        )],
    },
    KnownChromiumBrowser {
        id: "opera",
        name: "Opera",
        // Opera keeps its profile in the roaming profile, unlike the others.
        dirs: &[(BaseDir::RoamingAppData, "Opera Software\\Opera Stable")],
    },
    KnownChromiumBrowser {
        id: "vivaldi",
        name: "Vivaldi",
        dirs: &[(BaseDir::LocalAppData, "Vivaldi\\User Data")],
    },
];

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
const KNOWN_BROWSERS: &[KnownChromiumBrowser] = &[];

/// Discover Chromium-based browser installations under the process
/// environment's home directory.
pub fn discover_installations() -> Vec<BrowserInstallation> {
    match BrowserLocations::from_process_env() {
        Some(locations) => discover_installations_in(&locations),
        None => Vec::new(),
    }
}

/// Discover Chromium-based browser installations under `locations`.
///
/// Only directories that exist and hold at least one profile with a cookie
/// store are reported. Nothing is opened: profiles are recognised by
/// directory listing and `stat` alone.
pub fn discover_installations_in(locations: &BrowserLocations) -> Vec<BrowserInstallation> {
    let mut results = Vec::new();

    for browser in KNOWN_BROWSERS {
        for (base, rel_path) in browser.dirs {
            let data_dir = locations.resolve(*base, rel_path);
            if !data_dir.is_dir() {
                continue;
            }
            let profiles = discover_chromium_profiles(&data_dir);
            if !profiles.is_empty() {
                results.push(BrowserInstallation {
                    id: browser.id.to_string(),
                    family: BrowserFamily::Chromium,
                    name: browser.name.to_string(),
                    data_dir,
                    profiles,
                });
            }
        }
    }

    results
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
            is_default: true,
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
                    is_default: false,
                });
            }
        }
    }

    // Sort by name for deterministic ordering
    profiles.sort_by(|a, b| a.name.cmp(&b.name));
    profiles
}

// ---------------------------------------------------------------------------
// Profile identity (`Local State` / `Preferences`)
// ---------------------------------------------------------------------------

/// One profile's entry in `Local State` → `profile.info_cache`.
///
/// Chromium keeps a cache of every profile's attributes in the user-data
/// directory's `Local State` JSON file, keyed by the profile directory name.
/// The keys used here are written by `ProfileAttributesEntry`
/// (<https://source.chromium.org/chromium/chromium/src/+/main:chrome/browser/profiles/profile_attributes_entry.cc>):
/// `name` is the profile's display name and `user_name` the email of the
/// account signed in to the browser (empty when signed out).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InfoCacheEntry {
    /// The profile's display name (`name`).
    pub display_name: Option<String>,
    /// The signed-in browser account's email (`user_name`).
    pub email: Option<String>,
}

/// Read `<data_dir>/Local State` and return its `profile.info_cache`
/// entries keyed by profile directory name.
///
/// A file without `profile.info_cache` yields an empty map; a missing,
/// oversized or malformed file is an error the caller reports.
pub fn read_local_state_info_cache(
    data_dir: &Path,
) -> Result<BTreeMap<String, InfoCacheEntry>, MetadataError> {
    let path = data_dir.join("Local State");
    let local_state: serde_json::Value = read_metadata_json(&path)?;
    let mut entries = BTreeMap::new();
    let Some(cache) = local_state
        .get("profile")
        .and_then(|profile| profile.get("info_cache"))
        .and_then(|cache| cache.as_object())
    else {
        return Ok(entries);
    };
    for (dir, info) in cache {
        entries.insert(
            dir.clone(),
            InfoCacheEntry {
                display_name: non_empty_str(info.get("name")),
                email: non_empty_str(info.get("user_name")),
            },
        );
    }
    Ok(entries)
}

/// Identity fields read from a profile's `Preferences` file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreferencesIdentity {
    /// `profile.name`: the profile's display name.
    pub display_name: Option<String>,
    /// Every distinct `account_info[].email`, in file order. The list is
    /// maintained by Chromium's `AccountTrackerService`
    /// (<https://source.chromium.org/chromium/chromium/src/+/main:components/signin/internal/identity_manager/account_tracker_service.cc>,
    /// pref `account_info`); its first entry is the primary account.
    pub account_emails: Vec<String>,
}

/// Read the identity fields of `<profile_dir>/Preferences`.
///
/// Absent keys yield empty fields; a missing, oversized or malformed file is
/// an error the caller reports.
pub fn read_preferences_identity(profile_dir: &Path) -> Result<PreferencesIdentity, MetadataError> {
    let path = profile_dir.join("Preferences");
    let preferences: serde_json::Value = read_metadata_json(&path)?;
    let display_name =
        non_empty_str(preferences.get("profile").and_then(|profile| profile.get("name")));
    let mut account_emails: Vec<String> = Vec::new();
    if let Some(accounts) = preferences.get("account_info").and_then(|a| a.as_array()) {
        for email in accounts.iter().filter_map(|account| non_empty_str(account.get("email"))) {
            if !account_emails.contains(&email) {
                account_emails.push(email);
            }
        }
    }
    Ok(PreferencesIdentity {
        display_name,
        account_emails,
    })
}

/// A JSON string value, trimmed, or `None` when absent, not a string, or
/// blank.
fn non_empty_str(value: Option<&serde_json::Value>) -> Option<String> {
    value
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// The cookie-store operations that parse the store, run in this process.
/// The trait methods above send them to the foreign-database helper in a
/// process that must not parse a browser's store itself (the daemon, SDS3;
/// `ah_foreign_helper`); the helper calls these.
impl ChromiumCookieStore {
    /// [`CookieReader::read_cookies`] in this process.
    pub fn read_cookies_in_process(&self, domains: &[&str]) -> Result<Vec<Cookie>, CookieError> {
        let conn = self.open_readonly()?;
        let expanded = Self::expand_domains(domains);

        if expanded.is_empty() {
            return Ok(Vec::new());
        }

        let mut like_patterns: Vec<String> =
            domains.iter().map(|d| format!("%.{}", d.trim_start_matches('.'))).collect();
        like_patterns.sort();
        like_patterns.dedup();

        let placeholders: Vec<&str> = expanded.iter().map(|_| "?").collect();
        let like_clauses: Vec<&str> = like_patterns.iter().map(|_| "host_key LIKE ?").collect();
        let where_clause = if like_clauses.is_empty() {
            format!("host_key IN ({})", placeholders.join(", "))
        } else {
            format!(
                "host_key IN ({}) OR {}",
                placeholders.join(", "),
                like_clauses.join(" OR ")
            )
        };
        let sql = format!(
            "SELECT host_key, name, value, encrypted_value, path, \
                    expires_utc, is_secure, is_httponly, samesite, \
                    creation_utc, last_access_utc \
             FROM cookies WHERE {where_clause}"
        );

        let mut stmt = conn.prepare(&sql)?;
        let mut params: Vec<&dyn rusqlite::types::ToSql> =
            expanded.iter().map(|s| s as &dyn rusqlite::types::ToSql).collect();
        params.extend(like_patterns.iter().map(|s| s as &dyn rusqlite::types::ToSql));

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

    /// [`CookieWriter::write_cookies`] in this process.
    pub fn write_cookies_in_process(&self, cookies: &[Cookie]) -> Result<usize, CookieError> {
        if cookies.is_empty() {
            return Ok(0);
        }

        let conn = self.open_readwrite()?;
        normalize_unpartitioned_rows(&conn)?;
        let mut written = 0;

        let mut delete_stmt =
            conn.prepare("DELETE FROM cookies WHERE host_key = ?1 AND name = ?2 AND path = ?3")?;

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
            let _ = delete_stmt.execute(params![&cookie.domain, &cookie.name, &cookie.path]);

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
            let source_scheme: i32 = if cookie.secure { 2 } else { 1 };
            let source_port: i32 = if cookie.secure { 443 } else { 80 };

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
                source_port,                              // source_port
                unix_seconds_to_chromium(cookie.last_accessed), // last_update_utc
                0i32,                                     // source_type (0 = unknown)
                UNPARTITIONED_HAS_CROSS_SITE_ANCESTOR,    // has_cross_site_ancestor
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
        harden_cookie_storage_permissions(&self.cookie_db_path())?;
        Ok(written)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use ah_process_output::ReliableOutput;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    fn sample_cookie() -> Cookie {
        Cookie {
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
        }
    }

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

    /// SDS2: a source store goes through the hardened foreign open, whose
    /// `quick_check` refuses a file that is not a database before any query.
    #[test]
    fn test_read_cookies_refuses_non_database_store() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("Cookies"),
            b"invented non-database bytes ".repeat(300),
        )
        .unwrap();
        let store = ChromiumCookieStore::new(dir.path());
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

    /// SDS2: the writer opens an existing store with the hardened read-write
    /// open. A planted trigger that calls `sqlcipher_export()` (not innocuous)
    /// on every cookie insert is refused under `trusted_schema = OFF` before
    /// any cookie is written. A plain read-write open would fire it instead
    /// (the crate's `hardened_write_open.rs` has that control), so this test
    /// fails if the writer is switched back to one.
    #[test]
    fn test_write_cookies_refuses_planted_unsafe_trigger_through_hardened_open() {
        let dir = TempDir::new().unwrap();
        let store = ChromiumCookieStore::new(dir.path());
        let db_path = store.cookie_db_path();
        let conn = Connection::open(&db_path).unwrap();
        // The planted function must exist, or a plain open would fail on it
        // too ("no such function") and the test could not tell them apart.
        let cipher: String = conn
            .query_row("PRAGMA cipher_version", [], |row| row.get(0))
            .unwrap_or_default();
        assert!(!cipher.is_empty(), "the test needs the SQLCipher engine");
        store.initialize_schema(&conn).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER planted AFTER INSERT ON cookies
             BEGIN SELECT sqlcipher_export('planted'); END",
        )
        .unwrap();
        drop(conn);

        let error = store.write_cookies(&[sample_cookie()]).unwrap_err();
        assert!(
            error.to_string().contains("unsafe use of sqlcipher_export"),
            "{error}"
        );
        let count: i64 = Connection::open(&db_path)
            .unwrap()
            .query_row("SELECT count(*) FROM cookies", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0, "no cookie was written");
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

        let cookies = vec![sample_cookie()];

        let written = store.write_cookies(&cookies).unwrap();
        assert_eq!(written, 1);
        assert!(store.is_accessible());

        // Read it back
        let read = store.read_cookies(&[".example.com"]).unwrap();
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].name, "session");
        assert!(matches!(read[0].value, CookieValue::Plaintext(ref v) if v == "abc123"));
    }

    #[cfg(unix)]
    #[test]
    fn cookies_db_is_not_group_or_world_accessible_after_create() {
        let dir = TempDir::new().unwrap();
        let store = ChromiumCookieStore::new(dir.path());

        let written = store.write_cookies(&[sample_cookie()]).unwrap();
        assert_eq!(written, 1);

        let mode = store
            .cookie_db_path()
            .metadata()
            .expect("created Cookies DB metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "Cookies DB must be owner-only");
    }

    #[cfg(unix)]
    #[test]
    fn existing_cookies_db_permissions_are_hardened_before_write() {
        let dir = TempDir::new().unwrap();
        let store = ChromiumCookieStore::new(dir.path());
        let db_path = store.cookie_db_path();

        let conn = Connection::open(&db_path).unwrap();
        store.initialize_schema(&conn).unwrap();
        drop(conn);

        let mut permissions = db_path.metadata().unwrap().permissions();
        permissions.set_mode(0o666);
        fs::set_permissions(&db_path, permissions).unwrap();

        let written = store.write_cookies(&[sample_cookie()]).unwrap();
        assert_eq!(written, 1);

        let mode = db_path.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "existing Cookies DB must be hardened");
    }

    /// Run `body` under the umask `0o000` in a child copy of this test binary
    /// running only `test_path`. `umask(2)` is process-wide, and a plain
    /// `cargo test` runs every test of the crate in one process: changing it
    /// here would change the modes of whatever the other tests create.
    #[cfg(unix)]
    fn run_under_permissive_umask(test_path: &str, body: impl FnOnce()) {
        const CHILD_ENV: &str = "AH_COOKIE_PERMISSIVE_UMASK_TEST";
        const DONE_ENV: &str = "AH_COOKIE_PERMISSIVE_UMASK_TEST_DONE";
        if std::env::var(CHILD_ENV).as_deref() == Ok(test_path) {
            // SAFETY: `umask` only swaps a per-process value; this process
            // runs this one test only.
            unsafe { libc::umask(0o000) };
            body();
            let done = std::env::var_os(DONE_ENV).expect("the parent names the done marker");
            fs::write(PathBuf::from(done), b"done").expect("write the done marker");
            return;
        }
        let marker_dir = TempDir::new().unwrap();
        let done = marker_dir.path().join("done");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_path, "--nocapture", "--test-threads=1"])
            .env(CHILD_ENV, test_path)
            .env(DONE_ENV, &done)
            .reliable_output()
            .expect("spawn the permissive-umask child");
        assert!(
            output.status.success() && done.exists(),
            "the permissive-umask child for {test_path} failed (status {:?}, ran to completion: {}):\nstdout:\n{}\nstderr:\n{}",
            output.status,
            done.exists(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    /// The `-journal`, `-wal` and `-shm` sidecars SQLite creates while the
    /// store is written are owner-only from creation, under the most
    /// permissive umask: SQLite gives them the (owner-only) database file's
    /// mode. The post-write hardening sweep does not run here, so it cannot
    /// mask a sidecar that was born readable.
    #[cfg(unix)]
    #[test]
    fn sqlite_sidecars_are_owner_only_from_creation_under_permissive_umask() {
        run_under_permissive_umask(
            "chromium::tests::sqlite_sidecars_are_owner_only_from_creation_under_permissive_umask",
            || {
                let dir = TempDir::new().unwrap();
                let store = ChromiumCookieStore::new(dir.path().join("Default"));
                let db_path = store.cookie_db_path();
                let sidecar = |suffix: &str| {
                    let mut name = db_path.file_name().unwrap().to_os_string();
                    name.push(suffix);
                    db_path.with_file_name(name)
                };
                let mode = |path: &Path| path.metadata().unwrap().permissions().mode() & 0o777;

                let conn = store.open_readwrite().unwrap();
                assert_eq!(mode(db_path.parent().unwrap()), 0o700);
                // A rollback journal that outlives its transaction.
                let journal_mode: String =
                    conn.query_row("PRAGMA journal_mode=PERSIST", [], |row| row.get(0)).unwrap();
                assert_eq!(journal_mode, "persist");
                conn.execute_batch(
                    "INSERT INTO cookies (creation_utc, host_key, name, path, expires_utc, \
                       is_secure, is_httponly, last_access_utc, has_expires, is_persistent, \
                       priority, samesite, source_scheme, source_port, last_update_utc) \
                     VALUES (1, '.a.example', 'n', '/', 0, 0, 0, 1, 0, 0, 1, 0, 1, 80, 1);",
                )
                .unwrap();
                assert_eq!(mode(&sidecar("-journal")), 0o600, "-journal");
                // A write-ahead log and its shared-memory index.
                let journal_mode: String =
                    conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0)).unwrap();
                assert_eq!(journal_mode, "wal");
                conn.execute("DELETE FROM cookies WHERE host_key = '.a.example'", []).unwrap();
                assert_eq!(mode(&sidecar("-wal")), 0o600, "-wal");
                assert_eq!(mode(&sidecar("-shm")), 0o600, "-shm");
            },
        );
    }

    #[cfg(unix)]
    #[test]
    fn write_cookies_under_permissive_umask_leaves_no_world_readable_files() {
        run_under_permissive_umask(
            "chromium::tests::write_cookies_under_permissive_umask_leaves_no_world_readable_files",
            write_cookies_leaves_no_world_readable_files_under_the_current_umask,
        );
    }

    #[cfg(unix)]
    fn write_cookies_leaves_no_world_readable_files_under_the_current_umask() {
        let dir = TempDir::new().unwrap();
        let store = ChromiumCookieStore::new(dir.path());
        let written = store.write_cookies(&[sample_cookie()]).unwrap();
        assert_eq!(written, 1);

        let mut checked = 0usize;
        for entry in fs::read_dir(dir.path()).unwrap() {
            let entry = entry.unwrap();
            let metadata = entry.metadata().unwrap();
            if !metadata.is_file() {
                continue;
            }
            checked += 1;
            let mode = metadata.permissions().mode() & 0o777;
            assert_eq!(
                mode & 0o077,
                0,
                "{} must not be group/world accessible; mode={mode:o}",
                entry.path().display()
            );
        }
        assert!(
            checked > 0,
            "test must inspect at least the Cookies DB file"
        );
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

    /// A cookie store shaped the way Chromium (store version 24) creates it.
    fn chromium_shaped_store(dir: &Path) -> ChromiumCookieStore {
        std::fs::create_dir_all(dir).unwrap();
        let store = ChromiumCookieStore::new(dir);
        let conn = Connection::open(store.cookie_db_path()).unwrap();
        conn.execute_batch(
            "CREATE TABLE cookies (
                creation_utc INTEGER NOT NULL, host_key TEXT NOT NULL,
                top_frame_site_key TEXT NOT NULL, name TEXT NOT NULL, value TEXT NOT NULL,
                encrypted_value BLOB NOT NULL, path TEXT NOT NULL, expires_utc INTEGER NOT NULL,
                is_secure INTEGER NOT NULL, is_httponly INTEGER NOT NULL,
                last_access_utc INTEGER NOT NULL, has_expires INTEGER NOT NULL,
                is_persistent INTEGER NOT NULL, priority INTEGER NOT NULL,
                samesite INTEGER NOT NULL, source_scheme INTEGER NOT NULL,
                source_port INTEGER NOT NULL, last_update_utc INTEGER NOT NULL,
                source_type INTEGER NOT NULL, has_cross_site_ancestor INTEGER NOT NULL
            );
            CREATE UNIQUE INDEX cookies_unique_index ON cookies(host_key, top_frame_site_key,
                has_cross_site_ancestor, name, path, source_scheme, source_port);
            CREATE TABLE meta (key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
            INSERT INTO meta VALUES ('version', '24'), ('last_compatible_version', '24');",
        )
        .unwrap();
        store
    }

    /// What Chromium does when it updates a stored unpartitioned cookie: delete
    /// the old row by its full unique key, then insert the new one.
    fn chromium_updates(store: &ChromiumCookieStore, cookie: &Cookie, new_value: &str) {
        let conn = Connection::open(store.cookie_db_path()).unwrap();
        let (scheme, port) = if cookie.secure { (2, 443) } else { (1, 80) };
        conn.execute(
            "DELETE FROM cookies WHERE host_key = ?1 AND top_frame_site_key = '' \
             AND has_cross_site_ancestor = 1 AND name = ?2 AND path = ?3 \
             AND source_scheme = ?4 AND source_port = ?5",
            params![&cookie.domain, &cookie.name, &cookie.path, scheme, port],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cookies VALUES (0, ?1, '', ?2, ?3, x'', ?4, 0, ?5, 1, 0, 1, 1, 1, 1, \
             ?6, ?7, 0, 1, 1)",
            params![
                &cookie.domain,
                &cookie.name,
                new_value,
                &cookie.path,
                cookie.secure,
                scheme,
                port
            ],
        )
        .unwrap();
    }

    fn rows_per_cookie(store: &ChromiumCookieStore) -> Vec<(String, String, String, i64)> {
        let conn = Connection::open(store.cookie_db_path()).unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT host_key, name, path, count(*) FROM cookies \
                 GROUP BY host_key, name, path ORDER BY host_key, name, path",
            )
            .unwrap();
        stmt.query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    #[test]
    fn a_written_cookie_stays_one_row_after_chromium_updates_it() {
        let dir = TempDir::new().unwrap();
        let store = chromium_shaped_store(dir.path());
        let cookie = sample_cookie();

        store.write_cookies(std::slice::from_ref(&cookie)).unwrap();
        chromium_updates(&store, &cookie, "refreshed");

        assert_eq!(
            rows_per_cookie(&store),
            vec![(
                ".example.com".to_string(),
                "session".to_string(),
                "/".to_string(),
                1
            )],
            "Chromium's update must replace the written row, not add a second one"
        );
    }

    fn other_cookie() -> Cookie {
        Cookie {
            name: "other".to_string(),
            ..sample_cookie()
        }
    }

    /// Insert a row the way Agent Harbor wrote it before it matched Chromium.
    fn insert_old_agent_harbor_row(store: &ChromiumCookieStore, cookie: &Cookie) {
        Connection::open(store.cookie_db_path())
            .unwrap()
            .execute(
                "INSERT INTO cookies VALUES (0, ?1, '', ?2, 'old', x'', ?3, 0, 1, 1, 0, 1, 1, 1, \
                 1, 2, 443, 0, 0, 0)",
                params![&cookie.domain, &cookie.name, &cookie.path],
            )
            .unwrap();
    }

    #[test]
    fn a_store_holding_an_earlier_duplicate_is_left_with_one_row_per_cookie() {
        let dir = TempDir::new().unwrap();
        let store = chromium_shaped_store(dir.path());
        let cookie = sample_cookie();
        insert_old_agent_harbor_row(&store, &cookie);
        chromium_updates(&store, &cookie, "refreshed");
        assert_eq!(
            rows_per_cookie(&store)[0].3,
            2,
            "the fixture holds the duplicate"
        );

        store.write_cookies(&[other_cookie()]).unwrap();

        assert_eq!(
            rows_per_cookie(&store).iter().map(|row| row.3).collect::<Vec<_>>(),
            vec![1, 1]
        );
    }

    #[test]
    fn a_cookie_an_earlier_agent_harbor_wrote_survives_chromiums_update() {
        // A store Agent Harbor created before it matched Chromium: the table's
        // own unique constraint, without has_cross_site_ancestor.
        let dir = TempDir::new().unwrap();
        let store = ChromiumCookieStore::new(dir.path());
        Connection::open(store.cookie_db_path())
            .unwrap()
            .execute_batch(
                "CREATE TABLE cookies (
                    creation_utc INTEGER NOT NULL, host_key TEXT NOT NULL,
                    top_frame_site_key TEXT NOT NULL DEFAULT '', name TEXT NOT NULL,
                    value TEXT NOT NULL DEFAULT '', encrypted_value BLOB NOT NULL DEFAULT x'',
                    path TEXT NOT NULL DEFAULT '/', expires_utc INTEGER NOT NULL DEFAULT 0,
                    is_secure INTEGER NOT NULL DEFAULT 0, is_httponly INTEGER NOT NULL DEFAULT 0,
                    last_access_utc INTEGER NOT NULL DEFAULT 0,
                    has_expires INTEGER NOT NULL DEFAULT 1,
                    is_persistent INTEGER NOT NULL DEFAULT 1,
                    priority INTEGER NOT NULL DEFAULT 1, samesite INTEGER NOT NULL DEFAULT -1,
                    source_scheme INTEGER NOT NULL DEFAULT 0,
                    source_port INTEGER NOT NULL DEFAULT -1,
                    last_update_utc INTEGER NOT NULL DEFAULT 0,
                    source_type INTEGER NOT NULL DEFAULT 0,
                    has_cross_site_ancestor INTEGER NOT NULL DEFAULT 0,
                    UNIQUE (host_key, top_frame_site_key, name, path, source_scheme, source_port)
                );",
            )
            .unwrap();
        let cookie = sample_cookie();
        insert_old_agent_harbor_row(&store, &cookie);

        store.write_cookies(&[other_cookie()]).unwrap();
        chromium_updates(&store, &cookie, "refreshed");

        let value: String = Connection::open(store.cookie_db_path())
            .unwrap()
            .query_row(
                "SELECT value FROM cookies WHERE name = 'session'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            value, "refreshed",
            "Chromium's renewal must replace the old row"
        );
    }

    #[test]
    fn a_store_agent_harbor_creates_is_keyed_like_chromiums() {
        let dir = TempDir::new().unwrap();
        let store = ChromiumCookieStore::new(dir.path());
        let cookie = sample_cookie();

        store.write_cookies(std::slice::from_ref(&cookie)).unwrap();
        chromium_updates(&store, &cookie, "refreshed");

        assert_eq!(
            rows_per_cookie(&store).iter().map(|row| row.3).collect::<Vec<_>>(),
            vec![1]
        );
    }
}

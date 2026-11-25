// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! On-disk persistence of the platform login session (M2).
//!
//! `ah login` obtains a JWT access + refresh token pair from the platform
//! (`specs/Platform-Login-and-Credential-Sync.md` §"`ah login`" step 1)
//! and stores it via `ah-rest-client`'s `AuthMethod::Bearer`. This module owns
//! the *at-rest* representation of that session so `ah login` / `ah logout` and
//! later vault-sync code can share a single source of truth.
//!
//! ## Location
//!
//! The session store lives inside the credentials tree documented in the design
//! ("Storage Layout and Configuration") so that everything tied to the platform
//! binding sits under one directory:
//!
//! ```text
//! {config-dir}/credentials/vault/session.json   # mode 0600
//! ```
//!
//! It is a small map keyed by the resolved server URL, so a single machine can
//! hold sessions against several `--server` targets without clobbering one
//! another. `ah login` is idempotent: re-running for the same server *replaces*
//! that key's entry rather than appending a duplicate (design §"`ah login` is
//! idempotent").
//!
//! ## Secrets
//!
//! The file holds bearer tokens — sensitive but not vault key material. It is
//! written atomically with owner-only (0600) permissions, mirroring how
//! `ah-vault` and `ah-credentials` persist their private blobs. No vault unlock
//! secret is ever written here (design §"Secret material is never written in
//! plaintext to config").

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

/// File name of the session store under `{credentials_dir}/vault/`.
pub const SESSION_FILE: &str = "session.json";

/// How a stored session was obtained, which decides how it is renewed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    /// The hosted platform's OAuth (device or browser) sign-in; renewed at
    /// `POST /api/v1/auth/refresh`.
    Platform,
    /// An OSS single-user server's API-key exchange
    /// (Self-Hosted-Fleet.md §3.1); renewed through the `refresh_token` grant
    /// at `POST /api/v1/auth/token`. Since `specs/Hub-User-Login.md` this is
    /// the host's **device session** (its `ah_scope` claim is `device`): it
    /// authorizes enrolment, and every other call only while the hub still
    /// accepts device credentials (HUL-AREQ5).
    OssApiKey,
    /// A user login an OSS hub granted to this host through the
    /// device-authorization grant (`specs/Hub-User-Login.md` HUL-AREQ3),
    /// stored as a [`UserLogin`]; renewed through the `refresh_token` grant
    /// at `POST /api/v1/auth/token`, whose `ahul_` refresh token rotates on
    /// every use.
    User,
}

/// A single persisted platform session for one `--server` target.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEntry {
    /// Resolved platform base URL this session authenticates against.
    pub server: String,
    /// JWT access token (`Authorization: Bearer <jwt>`).
    pub access_token: String,
    /// JWT refresh token used to mint a fresh access token on expiry.
    pub refresh_token: String,
    /// Unix timestamp (seconds) at which the access token expires, if known.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub access_token_expires_at: Option<i64>,
    /// Human-readable device name advertised to the platform at login time.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub device_name: Option<String>,
    /// How the session was obtained. `None` for a session stored before the
    /// kind was recorded; renewal then infers it from the refresh token
    /// ([`Self::effective_kind`]), and otherwise tries the hosted platform's
    /// endpoint first and the OSS grant when the server does not serve it.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub kind: Option<SessionKind>,
}

// Hand-written so neither token can reach a log line through `{:?}`.
impl std::fmt::Debug for SessionEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionEntry")
            .field("server", &self.server)
            .field("access_token", &"<redacted>")
            .field("refresh_token", &"<redacted>")
            .field("access_token_expires_at", &self.access_token_expires_at)
            .field("device_name", &self.device_name)
            .field("kind", &self.kind)
            .finish()
    }
}

impl SessionEntry {
    /// When the access token expires: the stored expiry, else the `exp` claim
    /// of the token itself when it is a JWT (a refresh that returned no
    /// lifetime stores none). The claim is read without verifying the
    /// signature; it only decides when to renew early, never what to trust.
    pub fn effective_expiry(&self) -> Option<i64> {
        self.access_token_expires_at.or_else(|| jwt_expiry(&self.access_token))
    }

    /// How the session was obtained: the recorded [`Self::kind`], else, for a
    /// session stored before the kind was recorded, what its refresh token
    /// says. The OSS API-key exchange marks its refresh tokens
    /// `token_use = "oss_refresh"` (Self-Hosted-Fleet.md §3.1); an OSS server
    /// answers the hosted `/api/v1/auth/refresh` with `401`, not `404`, so the
    /// renewal could not tell the two apart from the response alone. The claim
    /// is read without verifying the signature: it only picks the endpoint.
    pub fn effective_kind(&self) -> Option<SessionKind> {
        self.kind.or_else(|| {
            (jwt_claim(&self.refresh_token, "token_use")?.as_str()? == "oss_refresh")
                .then_some(SessionKind::OssApiKey)
        })
    }

    /// [`Self::is_access_token_expired`] over [`Self::effective_expiry`].
    pub fn is_effectively_expired(&self, now_unix: i64) -> bool {
        self.effective_expiry().is_some_and(|exp| now_unix >= exp - EXPIRY_SKEW_SECS)
    }

    /// Whether the access token is at or past its expiry (with a small skew so
    /// we refresh slightly early rather than racing the server clock).
    pub fn is_access_token_expired(&self, now_unix: i64) -> bool {
        match self.access_token_expires_at {
            // 30s skew: refresh just before the server would reject the token.
            Some(exp) => now_unix >= exp - EXPIRY_SKEW_SECS,
            None => false,
        }
    }
}

/// Renew this long before the server would reject the token.
const EXPIRY_SKEW_SECS: i64 = 30;

/// The `exp` claim of a JWT, read without verifying it (RFC 7519 §4.1.4).
fn jwt_expiry(token: &str) -> Option<i64> {
    jwt_claim(token, "exp")?.as_i64()
}

/// One claim of a JWT's payload, read without verifying the signature
/// (RFC 7519 §7.2 steps 1-7 without the signature check).
fn jwt_claim(token: &str, name: &str) -> Option<serde_json::Value> {
    use base64::Engine as _;
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    serde_json::from_slice::<serde_json::Value>(&bytes).ok()?.get(name).cloned()
}

/// A user login an OSS hub granted to this host (`specs/Hub-User-Login.md`
/// HUL-AREQ3, HUL-AREQ4): the session (kind [`SessionKind::User`]), the
/// login's id on the hub, the user it runs as, and whether it has ended.
/// Never the device key.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserLogin {
    /// The access and refresh tokens, under the server URL they belong to.
    #[serde(flatten)]
    pub session: SessionEntry,
    /// The login's id on the hub: what `ah login sessions` lists and
    /// `ah login sessions revoke` takes.
    pub login_id: String,
    /// The user the login runs as (`user_id` of the grant).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub user_id: Option<String>,
    /// Unix time (seconds) the login was granted.
    #[serde(default)]
    pub granted_at: i64,
    /// Set when the hub refused to renew it (revoked, expired): the login is
    /// kept, so `ah login status` can say it ended, but nothing presents its
    /// tokens again.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub ended: Option<EndedLogin>,
}

impl std::fmt::Debug for UserLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserLogin")
            .field("session", &self.session)
            .field("login_id", &self.login_id)
            .field("user_id", &self.user_id)
            .field("granted_at", &self.granted_at)
            .field("ended", &self.ended)
            .finish()
    }
}

/// How and when a [`UserLogin`] ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndedLogin {
    /// Unix time (seconds) the CLI or the daemon learned it.
    pub at: i64,
    /// The hub's code: `login_revoked`, `login_expired` or `invalid_grant`.
    pub reason: String,
}

impl UserLogin {
    /// Whether the login still authorizes calls, as far as this host knows.
    pub fn is_active(&self) -> bool {
        self.ended.is_none()
    }
}

/// The session store's exclusive lock ([`SessionStore::lock`]); released when
/// dropped (closing the file releases the `flock`).
pub struct SessionStoreLock {
    _file: fs::File,
}

/// The on-disk session store: a map of server-URL → [`SessionEntry`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionStore {
    #[serde(default)]
    sessions: BTreeMap<String, SessionEntry>,
    /// The user logins OSS hubs granted to this host, by server URL
    /// (`specs/Hub-User-Login.md` HUL-AREQ4). Kept apart from `sessions`,
    /// which holds the device session the same hub's enrolment uses, so
    /// neither replaces the other.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    user_logins: BTreeMap<String, UserLogin>,
}

impl SessionStore {
    /// Resolve the session-file path under a credentials storage directory
    /// (the directory `ah-credentials`' `CredentialsConfig::storage_dir()`
    /// resolves to, e.g. `~/.config/agent-harbor/credentials`).
    pub fn path_in(credentials_dir: &Path) -> PathBuf {
        credentials_dir.join("vault").join(SESSION_FILE)
    }

    /// Load the store from `path`, returning an empty store when absent.
    pub fn load(path: &Path) -> Result<Self> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let bytes =
            fs::read(path).with_context(|| format!("read session store {}", path.display()))?;
        serde_json::from_slice(&bytes)
            .with_context(|| format!("parse session store {}", path.display()))
    }

    /// Look up the session for a server URL.
    pub fn get(&self, server: &str) -> Option<&SessionEntry> {
        self.sessions.get(server)
    }

    /// Look up the session for a server URL, ignoring a trailing `/` on
    /// either side (`ah login` stores the URL as the catalog spells it, while a
    /// parsed base URL always ends in `/`).
    pub fn find_for_url(&self, url: &str) -> Option<&SessionEntry> {
        let wanted = url.trim_end_matches('/');
        self.get(url).or_else(|| {
            self.sessions
                .values()
                .find(|entry| entry.server.trim_end_matches('/') == wanted)
        })
    }

    /// The user login stored for a server URL, ignoring a trailing `/` on
    /// either side ([`Self::find_for_url`]); ended ones included.
    pub fn user_login_for_url(&self, url: &str) -> Option<&UserLogin> {
        let wanted = url.trim_end_matches('/');
        self.user_logins.get(url).or_else(|| {
            self.user_logins
                .values()
                .find(|login| login.session.server.trim_end_matches('/') == wanted)
        })
    }

    /// Insert or replace the user login for its server.
    pub fn upsert_user_login(&mut self, login: UserLogin) {
        let key = self
            .user_login_key(&login.session.server)
            .unwrap_or_else(|| login.session.server.clone());
        self.user_logins.insert(key, login);
    }

    /// Remove the user login of a server URL (trailing `/` ignored),
    /// returning it if present.
    pub fn remove_user_login(&mut self, url: &str) -> Option<UserLogin> {
        let key = self.user_login_key(url)?;
        self.user_logins.remove(&key)
    }

    /// Every stored user login, in server-URL order.
    pub fn user_logins(&self) -> impl Iterator<Item = &UserLogin> {
        self.user_logins.values()
    }

    /// The map key the user login of `url` is stored under.
    fn user_login_key(&self, url: &str) -> Option<String> {
        let wanted = url.trim_end_matches('/');
        self.user_logins
            .iter()
            .find(|(key, login)| {
                key.trim_end_matches('/') == wanted
                    || login.session.server.trim_end_matches('/') == wanted
            })
            .map(|(key, _)| key.clone())
    }

    /// Take the store's exclusive lock (`session.json.lock` beside `path`),
    /// held until the returned guard drops.
    ///
    /// A renewal is a read-modify-write of the whole file: without the lock,
    /// two commands renewing different servers at once could each write back
    /// a store missing the other's new session, and two renewing the same one
    /// could spend one refresh token twice. Every renewal therefore re-reads
    /// the store under this lock.
    pub fn lock(path: &Path) -> Result<SessionStoreLock> {
        use fs2::FileExt as _;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("create session dir {}", parent.display()))?;
            set_dir_private(parent)?;
        }
        let lock_path = path.with_extension("json.lock");
        let mut options = fs::OpenOptions::new();
        options.create(true).truncate(false).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let file = options
            .open(&lock_path)
            .with_context(|| format!("open session lock {}", lock_path.display()))?;
        file.lock_exclusive()
            .with_context(|| format!("lock session store {}", lock_path.display()))?;
        Ok(SessionStoreLock { _file: file })
    }

    /// Read-modify-write the store at `path` under its exclusive lock
    /// ([`Self::lock`]): load the current contents, apply `change`, save
    /// atomically. Every writer goes through this (or holds the lock itself,
    /// as the renewal does), so a concurrent `ah login`, `ah logout` and
    /// session renewal never undo one another or race on the temp file.
    pub fn update<R>(path: &Path, change: impl FnOnce(&mut Self) -> R) -> Result<R> {
        let _lock = Self::lock(path)?;
        let mut store = Self::load(path)?;
        let result = change(&mut store);
        store.save(path)?;
        Ok(result)
    }

    /// Insert or replace the session for its server (idempotent re-login).
    pub fn upsert(&mut self, entry: SessionEntry) {
        self.sessions.insert(entry.server.clone(), entry);
    }

    /// Remove the session for a server, returning it if present.
    pub fn remove(&mut self, server: &str) -> Option<SessionEntry> {
        self.sessions.remove(server)
    }

    /// Whether any session is stored.
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }

    /// Every stored session, in a stable (server-URL) order.
    ///
    /// Fleet Connect M2's reconciler walks this to decide which `auto`
    /// enrollment rows should exist (Executor-Enrollment.md §2.4.4): the login
    /// store is the *only* input on the "should this row exist?" side, so it has
    /// to be enumerable rather than only queryable by name.
    pub fn entries(&self) -> impl Iterator<Item = &SessionEntry> {
        self.sessions.values()
    }

    /// Persist atomically with owner-only (0600) permissions on Unix.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("create session dir {}", parent.display()))?;
            set_dir_private(parent)?;
        }
        let json = serde_json::to_vec_pretty(self).context("serialize session store")?;
        let tmp = path.with_extension("json.tmp");
        // The store holds live access + refresh tokens. Create the temp inode
        // with `0600` already applied and with `O_EXCL` semantics: a
        // `write()`-then-`chmod()` sequence publishes the tokens at the
        // process umask for the duration of the write, and a plain `write()`
        // follows a `session.json.tmp` symlink somebody else planted in the
        // credentials directory.
        {
            use std::io::Write as _;

            let mut file = create_private_file(&tmp)?;
            file.write_all(&json)
                .with_context(|| format!("write temp session store {}", tmp.display()))?;
            // Durable before it replaces the old store: a renewal has already
            // spent the old refresh token, so a crash must not leave an empty
            // or stale store behind the rename.
            file.sync_all()
                .with_context(|| format!("sync temp session store {}", tmp.display()))?;
        }
        fs::rename(&tmp, path)
            .with_context(|| format!("rename session store into place {}", path.display()))?;
        // Persist the rename itself (best effort: not every platform can open
        // a directory for syncing).
        #[cfg(unix)]
        if let Some(parent) = path.parent() {
            if let Ok(dir) = fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
        Ok(())
    }
}

/// Create `path` as a fresh owner-only (`0600` on Unix) file.
///
/// `create_new` is `O_CREAT | O_EXCL`, which never follows a symlink and never
/// inherits an existing inode's mode, and the mode is handed to the creating
/// `open(2)` so the file never exists at the process umask. The temp name is
/// deterministic so a crashed run leaves exactly one reclaimable leftover
/// rather than unbounded litter; a leftover *regular* file is therefore
/// unlinked first, while a symlink or anything else at the path is refused.
/// The reclaim stays fail-closed — losing the race to a planted path can only
/// make the create fail, never make it follow a link.
pub(crate) fn create_private_file(path: &Path) -> Result<fs::File> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => fs::remove_file(path)
            .with_context(|| format!("reclaim stale temp file {}", path.display()))?,
        Ok(meta) => anyhow::bail!(
            "refusing to write session material to {}: it already exists and is {}",
            path.display(),
            if meta.file_type().is_symlink() {
                "a symlink"
            } else if meta.is_dir() {
                "a directory"
            } else {
                "not a regular file"
            }
        ),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err).with_context(|| format!("stat {}", path.display())),
    }

    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options
        .open(path)
        .with_context(|| format!("exclusively create {}", path.display()))
}

#[cfg(unix)]
fn set_dir_private(path: &Path) -> Result<()> {
    let meta = fs::metadata(path).with_context(|| format!("stat {}", path.display()))?;
    let mut perms = meta.permissions();
    perms.set_mode(0o700);
    fs::set_permissions(path, perms).with_context(|| format!("chmod 0700 {}", path.display()))
}

#[cfg(not(unix))]
fn set_dir_private(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn sample(server: &str) -> SessionEntry {
        SessionEntry {
            server: server.to_string(),
            access_token: "access".to_string(),
            refresh_token: "refresh".to_string(),
            access_token_expires_at: Some(1_000),
            device_name: Some("dev".to_string()),
            kind: None,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn roundtrip_and_idempotent_upsert() {
        let dir = tempdir().unwrap();
        let path = SessionStore::path_in(dir.path());

        let mut store = SessionStore::load(&path).unwrap();
        assert!(store.is_empty());

        store.upsert(sample("https://a"));
        store.save(&path).unwrap();

        // Re-login for the same server replaces, does not duplicate.
        let mut store = SessionStore::load(&path).unwrap();
        let mut updated = sample("https://a");
        updated.access_token = "access2".to_string();
        store.upsert(updated);
        store.save(&path).unwrap();

        let store = SessionStore::load(&path).unwrap();
        assert_eq!(store.sessions.len(), 1);
        assert_eq!(store.get("https://a").unwrap().access_token, "access2");
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn saved_file_is_0600() {
        let dir = tempdir().unwrap();
        let path = SessionStore::path_in(dir.path());
        let mut store = SessionStore::default();
        store.upsert(sample("https://a"));
        store.save(&path).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "got 0o{mode:o}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn debug_never_renders_the_tokens() {
        let mut entry = sample("https://a");
        entry.access_token = "secret-access".to_string();
        entry.refresh_token = "secret-refresh".to_string();
        let rendered = format!("{entry:?} {entry:#?}");
        assert!(!rendered.contains("secret-access"), "{rendered}");
        assert!(!rendered.contains("secret-refresh"), "{rendered}");
        assert!(rendered.contains("https://a"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_url_finds_its_session_with_or_without_a_trailing_slash() {
        let mut store = SessionStore::default();
        store.upsert(sample("http://127.0.0.1:8080"));
        assert!(store.find_for_url("http://127.0.0.1:8080/").is_some());
        assert!(store.find_for_url("http://127.0.0.1:8080").is_some());
        assert!(store.find_for_url("http://127.0.0.1:8081").is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn effective_expiry_falls_back_to_the_jwt_exp_claim() {
        use base64::Engine as _;
        let encode = |value: serde_json::Value| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.to_string())
        };
        let jwt = format!(
            "{}.{}.signature",
            encode(serde_json::json!({ "alg": "HS256" })),
            encode(serde_json::json!({ "sub": "owner", "exp": 5_000 }))
        );
        let mut entry = sample("https://a");
        entry.access_token = jwt;
        entry.access_token_expires_at = None;
        assert_eq!(entry.effective_expiry(), Some(5_000));
        assert!(!entry.is_effectively_expired(4_000));
        assert!(entry.is_effectively_expired(4_990), "within the skew");
        // A recorded expiry wins; an opaque token has none.
        entry.access_token_expires_at = Some(9_000);
        assert_eq!(entry.effective_expiry(), Some(9_000));
        entry.access_token = "opaque".to_string();
        entry.access_token_expires_at = None;
        assert_eq!(entry.effective_expiry(), None);
        assert!(!entry.is_effectively_expired(i64::MAX));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_lock_is_exclusive_and_released_on_drop() {
        use fs2::FileExt as _;
        let dir = tempdir().unwrap();
        let path = SessionStore::path_in(dir.path());
        let guard = SessionStore::lock(&path).unwrap();
        let probe = fs::OpenOptions::new()
            .write(true)
            .open(path.with_extension("json.lock"))
            .unwrap();
        assert!(
            probe.try_lock_exclusive().is_err(),
            "held while the guard lives"
        );
        drop(guard);
        probe.try_lock_exclusive().expect("released when the guard drops");
    }

    /// Hub-User-Login.md HUL-AREQ4: a user login is stored beside the
    /// device session of the same server, neither replacing the other, and
    /// survives a reload; its tokens never reach `Debug`.
    #[test]
    #[serial_test::parallel(env)]
    fn a_user_login_is_kept_beside_the_device_session() {
        let dir = tempdir().unwrap();
        let path = SessionStore::path_in(dir.path());
        let mut store = SessionStore::default();
        store.upsert(sample("http://hub:1"));
        let mut session = sample("http://hub:1/");
        session.access_token = "user-access".to_string();
        session.refresh_token = "ahul_secret".to_string();
        session.kind = Some(SessionKind::User);
        store.upsert_user_login(UserLogin {
            session,
            login_id: "login-1".to_string(),
            user_id: Some("single-user".to_string()),
            granted_at: 5,
            ended: None,
        });
        store.save(&path).unwrap();

        let mut store = SessionStore::load(&path).unwrap();
        assert_eq!(store.get("http://hub:1").unwrap().access_token, "access");
        let login = store.user_login_for_url("http://hub:1").expect("found by URL");
        assert!(login.is_active());
        assert_eq!(login.session.kind, Some(SessionKind::User));
        assert_eq!(login.login_id, "login-1");
        assert!(!format!("{login:?}").contains("ahul_secret"));

        assert!(store.remove_user_login("http://hub:1").is_some());
        assert!(store.user_login_for_url("http://hub:1/").is_none());
        assert!(
            store.get("http://hub:1").is_some(),
            "the device session stays"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn expiry_uses_skew() {
        let e = sample("https://a"); // expires_at = 1000
        assert!(!e.is_access_token_expired(900));
        assert!(e.is_access_token_expired(980)); // within 30s skew window
        assert!(e.is_access_token_expired(1_000));
    }
}

// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Blind vault-object relay (Credential-Automation M21).
//!
//! Lets a self-hosted Agent Harbor server be the target of `ah credentials sync`:
//! the open `ah-vault-sync-client` pushes/pulls **opaque ciphertext** objects, and
//! the server stores and returns them verbatim — it never decrypts (zero-knowledge
//! blind relay). Mirrors the wire protocol in `ah-vault-sync-client::wire` and the
//! optimistic-concurrency rules of the platform object store.
//!
//! Endpoints (mounted under `/api/v1`):
//! - `PUT  /vault/objects/{id}` — store/replace, enforcing monotonic `version` +
//!   optional `baseVersion` compare-and-set.
//! - `GET  /vault/objects/{id}` — fetch the object's ciphertext + version.
//! - `GET  /vault/objects`      — list the caller's object ids + versions.
//!
//! Objects belong to the request's owner (`RelayOwner`,
//! `specs/Credential-Minting-and-Sync.md` § "The owner of a relay request"):
//! on a single-user server its one user, stored under
//! `$AH_HOME/vault-objects/{org}/{id}.json`; on a multi-tenant server the
//! caller's account in its organization, stored under
//! `$AH_HOME/vault-objects/{org}/users/{account}/{id}.json`. No DB migration,
//! no `AppState` change. Only ciphertext ever touches disk.

use axum::{
    Extension, Json,
    extract::{Path, State},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::path::{Path as FsPath, PathBuf};

use crate::config::DeploymentMode;
use crate::error::{ServerError, ServerResult};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;
use ah_local_db::TenantContext;

/// `PUT /vault/objects/{id}` request body (camelCase, mirrors the client).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PutObjectRequest {
    /// Opaque ciphertext (hex), stored verbatim — never decrypted.
    pub ciphertext: String,
    /// The version this write establishes (monotonic; starts at 1).
    pub version: i64,
    /// The version the client believes is stored (compare-and-set); absent = 0.
    #[serde(default)]
    pub base_version: Option<i64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PutObjectResponse {
    pub object_id: String,
    pub version: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GetObjectResponse {
    pub object_id: String,
    pub version: i64,
    pub ciphertext: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectSummary {
    pub object_id: String,
    pub version: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListObjectsResponse {
    pub objects: Vec<ObjectSummary>,
}

/// On-disk object: just the version + opaque ciphertext.
#[derive(Debug, Serialize, Deserialize)]
struct StoredObject {
    version: i64,
    ciphertext: String,
}

/// Base directory for the relay's objects. `AH_VAULT_OBJECTS_DIR` overrides (tests),
/// else `$AH_HOME/vault-objects`, else a temp dir.
fn vault_objects_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("AH_VAULT_OBJECTS_DIR") {
        return PathBuf::from(d);
    }
    std::env::var_os("AH_HOME")
        .map(|h| PathBuf::from(h).join("vault-objects"))
        .unwrap_or_else(|| std::env::temp_dir().join("ah-vault-objects"))
}

/// A single path segment that cannot escape its directory.
pub(crate) fn safe_segment(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && !s
            .chars()
            .any(|c| c == '/' || c == '\\' || c == std::path::MAIN_SEPARATOR || c == '\0')
}

/// The folder below an organization's that holds its accounts' stores on a
/// multi-tenant server.
const ACCOUNTS_DIR: &str = "users";

/// Whose store a vault relay request reads and writes: the objects here and
/// the device enrollment entries (`super::vault_enrollments`) alike
/// (`specs/Credential-Minting-and-Sync.md` § "The owner of a relay request").
///
/// - On a single-user server, the server's one user: the request's
///   organization (the default one) alone, whatever `X-User-Id` or API key the
///   request carries. Its store stays where it has always been,
///   `{org}`.
/// - On a multi-tenant server, the caller's account in the caller's
///   organization: `{org}/users/{account}`, where `{account}` is the SHA-256
///   of the authenticated user id in hex, so any user id an identity provider
///   issues is one safe path segment and no two accounts share one. Roles and
///   teams play no part: an owner or operator of the organization reaches only
///   their own store too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RelayOwner(PathBuf);

impl RelayOwner {
    /// The owner of a request on a server in `mode`, from the organization
    /// the tenant middleware resolved and the authenticated principal.
    ///
    /// # Errors
    ///
    /// `401` on a multi-tenant server when the request carries no
    /// authenticated user id (none, or an empty one): it names no account.
    /// `400` when the organization id is not one path segment, which a
    /// resolved organization never is.
    pub(crate) fn of_request(
        mode: DeploymentMode,
        tenant: &TenantContext,
        principal: &AuthenticatedTenantPrincipal,
    ) -> ServerResult<Self> {
        let org = tenant.org_id().as_str();
        if !safe_segment(org) {
            return Err(ServerError::BadRequest(
                "invalid organization for the vault relay".to_string(),
            ));
        }
        match mode {
            DeploymentMode::SingleUser => Ok(Self(PathBuf::from(org))),
            DeploymentMode::MultiTenant => {
                let Some(user) = principal.user_id.as_deref().filter(|user| !user.is_empty())
                else {
                    return Err(ServerError::Auth(
                        "the vault relay needs an authenticated account".to_string(),
                    ));
                };
                let account = hex::encode(Sha256::digest(user.as_bytes()));
                Ok(Self(PathBuf::from(org).join(ACCOUNTS_DIR).join(account)))
            }
        }
    }

    /// The owner's store below the relay's base folder `root`.
    pub(crate) fn store(&self, root: &FsPath) -> PathBuf {
        root.join(&self.0)
    }
}

/// On-disk path of `owner`'s object `id`, or `None` if the id would escape.
fn object_path(owner: &RelayOwner, id: &str) -> Option<PathBuf> {
    if !safe_segment(id) {
        return None;
    }
    Some(owner.store(&vault_objects_dir()).join(format!("{id}.json")))
}

fn read_stored(owner: &RelayOwner, id: &str) -> Option<StoredObject> {
    let path = object_path(owner, id)?;
    let data = std::fs::read_to_string(&path).ok()?;
    serde_json::from_str(&data).ok()
}

/// Optimistic-concurrency check (pure, unit-tested). The write must advance the
/// version by exactly one (1 for a fresh object), and — when `base_version` is
/// given — it must equal the currently stored version.
fn check_version(
    stored: Option<i64>,
    version: i64,
    base_version: Option<i64>,
) -> Result<(), String> {
    let current = stored.unwrap_or(0);
    let expected = current + 1;
    if version != expected {
        return Err(format!("version must advance to {expected}; got {version}"));
    }
    if let Some(base) = base_version {
        if base != current {
            return Err(format!("base version mismatch: have {current}, got {base}"));
        }
    }
    Ok(())
}

/// Why [`store_object`] did not store.
#[derive(Debug)]
enum StoreError {
    /// The version check failed: a `409`.
    Version(String),
    /// The filesystem failed: a `500`.
    Io(std::io::Error),
}

impl From<std::io::Error> for StoreError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<StoreError> for ServerError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Version(message) => ServerError::Conflict(message),
            StoreError::Io(error) => error.into(),
        }
    }
}

/// Check `version` against the object stored at `path` and, if it advances it,
/// replace the object with `json`, as one step.
///
/// Two PUTs of one object can arrive together (a client cycling PUT/GET over
/// its objects; on 2026-12-04 a hub got two 0.18 ms apart). So:
///
/// - The check and the write hold the owner's lock ([`lock_owner`]), so two
///   PUTs establishing the same version cannot both pass the check: one wins,
///   the other gets a `409` and re-reads, and no write silently replaces
///   another.
/// - Each write goes through a temporary file of its own
///   ([`create_private_temp`]) renamed over the object. With one fixed
///   `<id>.json.tmp` the first PUT renamed the second's temporary into place
///   and the second's rename failed with `ENOENT`, a `500`. The rename is
///   atomic, so a concurrent GET sees the old object or the new one
///   (<https://pubs.opengroup.org/onlinepubs/9799919799/functions/rename.html>).
fn store_object(
    path: &std::path::Path,
    version: i64,
    base_version: Option<i64>,
    json: &str,
) -> Result<(), StoreError> {
    use std::io::Write as _;

    let dir = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    std::fs::create_dir_all(dir)?;
    let _lock = lock_owner(dir)?;
    let stored = std::fs::read_to_string(path)
        .ok()
        .and_then(|data| serde_json::from_str::<StoredObject>(&data).ok())
        .map(|s| s.version);
    check_version(stored, version, base_version).map_err(StoreError::Version)?;

    let (temp, mut file) = create_private_temp(dir, path)?;
    let written = file.write_all(json.as_bytes()).and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = written.and_then(|()| std::fs::rename(&temp, path)) {
        let _ = std::fs::remove_file(&temp);
        return Err(error.into());
    }
    Ok(())
}

/// Hold the lock on the owner's object directory `dir` until the returned file
/// is dropped: an exclusive advisory lock (`File::lock`, `flock` on Unix) on
/// `dir/.lock`. It is per open file, so it serializes threads of this server
/// and other processes on the same store alike. The lock file is not an
/// object: [`list_objects`] lists only `*.json`.
fn lock_owner(dir: &std::path::Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options.open(dir.join(".lock"))?;
    file.lock()?;
    Ok(file)
}

/// Create a temporary sibling of `path` that only this write uses:
/// `.<name>.<pid>.<nanoseconds>.<n>.tmp`, created exclusively (`O_CREAT |
/// O_EXCL`: never a symlink followed or a file another writer made), mode 0600
/// on Unix. A name that exists already is skipped for the next.
fn create_private_temp(
    dir: &std::path::Path,
    path: &std::path::Path,
) -> std::io::Result<(PathBuf, std::fs::File)> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("object");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let mut last_error = None;
    for _ in 0..16 {
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let temp = dir.join(format!(".{name}.{}.{nanos}.{n}.tmp", std::process::id()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        match options.open(&temp) {
            Ok(file) => return Ok((temp, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                last_error = Some(error);
            }
            Err(error) => return Err(error),
        }
    }
    Err(last_error.unwrap_or_else(|| std::io::Error::other("no free temporary name")))
}

/// PUT /api/v1/vault/objects/{id}
pub async fn put_object(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(object_id): Path<String>,
    Json(req): Json<PutObjectRequest>,
) -> ServerResult<Json<PutObjectResponse>> {
    let owner = RelayOwner::of_request(state.config.deployment_mode, &tenant_ctx, &principal)?;
    if req.ciphertext.is_empty() {
        return Err(ServerError::BadRequest(
            "ciphertext cannot be empty".to_string(),
        ));
    }
    if req.version < 1 {
        return Err(ServerError::BadRequest("version must be >= 1".to_string()));
    }
    let path = object_path(&owner, &object_id)
        .ok_or_else(|| ServerError::BadRequest("invalid object id".to_string()))?;

    let obj = StoredObject {
        version: req.version,
        ciphertext: req.ciphertext.clone(),
    };
    let json = serde_json::to_string(&obj)
        .map_err(|e| ServerError::Internal(format!("serialize vault object: {e}")))?;
    let (version, base_version) = (req.version, req.base_version);
    // File locking and the write block: off the async workers.
    tokio::task::spawn_blocking(move || store_object(&path, version, base_version, &json))
        .await
        .map_err(|e| ServerError::Internal(format!("vault object write task: {e}")))??;

    Ok(Json(PutObjectResponse {
        object_id,
        version: req.version,
    }))
}

/// GET /api/v1/vault/objects/{id}
pub async fn get_object(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(object_id): Path<String>,
) -> ServerResult<Json<GetObjectResponse>> {
    let owner = RelayOwner::of_request(state.config.deployment_mode, &tenant_ctx, &principal)?;
    match read_stored(&owner, &object_id) {
        Some(s) => Ok(Json(GetObjectResponse {
            object_id,
            version: s.version,
            ciphertext: s.ciphertext,
        })),
        None => Err(ServerError::NotFound(format!(
            "vault object '{object_id}' not found"
        ))),
    }
}

/// GET /api/v1/vault/objects
pub async fn list_objects(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
) -> ServerResult<Json<ListObjectsResponse>> {
    let owner = RelayOwner::of_request(state.config.deployment_mode, &tenant_ctx, &principal)?;
    let mut objects = Vec::new();
    if let Ok(entries) = std::fs::read_dir(owner.store(&vault_objects_dir())) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(id) = name.strip_suffix(".json") else {
                continue;
            };
            if let Some(s) = read_stored(&owner, id) {
                objects.push(ObjectSummary {
                    object_id: id.to_string(),
                    version: s.version,
                });
            }
        }
    }
    Ok(Json(ListObjectsResponse { objects }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn first_write_must_be_version_1() {
        assert!(check_version(None, 1, None).is_ok());
        assert!(check_version(None, 1, Some(0)).is_ok());
        assert!(check_version(None, 2, None).is_err()); // must start at 1
        assert!(check_version(None, 1, Some(1)).is_err()); // base mismatch
    }

    #[test]
    #[serial_test::parallel(env)]
    fn replacement_must_advance_by_one_with_matching_base() {
        assert!(check_version(Some(3), 4, Some(3)).is_ok());
        assert!(check_version(Some(3), 5, Some(3)).is_err()); // skips a version
        assert!(check_version(Some(3), 4, Some(2)).is_err()); // stale base
        assert!(check_version(Some(3), 3, None).is_err()); // not advancing
    }

    const ORG: &str = "77777777-7777-7777-7777-777777777777";

    fn tenant() -> TenantContext {
        TenantContext::new(ah_local_db::TenantId::new(ORG).expect("org id"))
    }

    fn person(user: Option<&str>, role: &str) -> AuthenticatedTenantPrincipal {
        AuthenticatedTenantPrincipal {
            user_id: user.map(str::to_string),
            role: Some(role.to_string()),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn path_escape_is_rejected() {
        let owner = RelayOwner(PathBuf::from("org"));
        assert!(object_path(&owner, "..").is_none());
        assert!(object_path(&owner, "a/b").is_none());
        assert!(object_path(&owner, "obj").is_some());
    }

    /// A single-user server has one owner, the organization, whoever the
    /// request names; its store is the organization's folder, as it always
    /// was.
    #[test]
    #[serial_test::parallel(env)]
    fn a_single_user_server_has_one_owner() {
        let owners: Vec<RelayOwner> = [None, Some("laptop"), Some("someone-else"), Some("")]
            .into_iter()
            .map(|user| {
                RelayOwner::of_request(
                    DeploymentMode::SingleUser,
                    &tenant(),
                    &person(user, "owner"),
                )
                .expect("a single-user owner")
            })
            .collect();
        assert!(owners.iter().all(|owner| owner == &RelayOwner(PathBuf::from(ORG))));
    }

    /// On a multi-tenant server the owner is the account: one per user id,
    /// whatever the role, never the organization alone, and every user id is
    /// one segment below `{org}/users`.
    #[test]
    #[serial_test::parallel(env)]
    fn a_multi_tenant_owner_is_the_account() {
        let of = |user: &str, role: &str| {
            RelayOwner::of_request(
                DeploymentMode::MultiTenant,
                &tenant(),
                &person(Some(user), role),
            )
            .expect("a multi-tenant owner")
        };
        let alice = of("idp|alice", "user");
        assert_eq!(alice, of("idp|alice", "owner"), "the role plays no part");
        assert_ne!(alice, of("idp|bob", "user"));
        assert_ne!(alice, of("idp|carol", "owner"));
        assert_ne!(alice, RelayOwner(PathBuf::from(ORG)));
        for user in ["idp|alice", "..", "a/b", "https://idp.example.test/u/7"] {
            let store = of(user, "user").store(FsPath::new("/root"));
            let below = store.strip_prefix(format!("/root/{ORG}/{ACCOUNTS_DIR}")).expect("below");
            assert_eq!(
                below.components().count(),
                1,
                "{user:?} is one segment: {store:?}"
            );
            assert!(
                safe_segment(&below.to_string_lossy()),
                "{user:?}: {store:?}"
            );
        }
    }

    /// A multi-tenant request without a user id names no account.
    #[test]
    #[serial_test::parallel(env)]
    fn a_multi_tenant_request_without_a_user_has_no_owner() {
        for user in [None, Some("")] {
            let refused = RelayOwner::of_request(
                DeploymentMode::MultiTenant,
                &tenant(),
                &person(user, "owner"),
            );
            assert!(
                matches!(refused, Err(ServerError::Auth(_))),
                "{user:?}: {refused:?}"
            );
        }
    }
}

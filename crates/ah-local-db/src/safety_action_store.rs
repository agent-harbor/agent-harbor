// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Independent safety-action store — Durable-Execution-State-and-HA M8 (§4
//! "Stop/terminate stays available → an independent safety-action store, not a
//! custom WAL").
//!
//! A *newly requested* termination during a Postgres outage cannot follow the
//! normal persist-before-external-effect rule (the OLTP primary is the thing
//! that is down). §4 answers this **not** with a peer-replicated gateway WAL
//! (a second consensus + recovery subsystem) but with a narrow
//! [`SafetyActionStore`]: an *emergency ledger* backed by a **strongly
//! consistent store with conditional creation**, deliberately **independent of
//! the OLTP Postgres pool** so it keeps working while Postgres is unavailable.
//!
//! The trait shape is exactly §4's:
//!
//! ```ignore
//! trait SafetyActionStore {
//!     async fn create_if_absent(&self, action_id, req) -> Result<CreateResult, _>;
//!     async fn append_result(&self, action_id, res) -> Result<(), _>;
//!     async fn list_unreconciled(&self, cursor) -> Result<Page<SafetyActionRecord>, _>;
//! }
//! ```
//!
//! The shipped concrete backend is [`FsSafetyActionStore`], a
//! filesystem-atomic-create store: `create_if_absent` writes
//! `<root>/request/<action_id>.json` via `OpenOptions::create_new` (which maps
//! to `open(2)` with `O_CREAT|O_EXCL`) plus an `fsync` of the file and its
//! parent directory, so the create is **genuinely conditional** — the first
//! writer wins atomically and a concurrent/duplicate create for the same
//! `action_id` observes the existing record ([`CreateResult::AlreadyExists`])
//! rather than overwriting it. The result is written to a separate
//! `<root>/result/<action_id>.json`. Nothing here touches a [`sqlx`] pool, so
//! the safety path survives a full OLTP outage; on a single host the local
//! disk *is* the strongly-consistent tier, and the on-prem harness points
//! `root` at a quorum-replicated object/KV mount (the spec's MinIO with
//! replicated quorum) for cross-node strong consistency. The abstraction is the
//! trait; the backend is swappable behind it.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// Stable identifier of one emergency safety action. It is **also the provider
/// idempotency key** for the stop/terminate call (§4 step 4), so a retried
/// action is a provider no-op rather than a second effect, and it is the
/// conditional-create key in the store.
pub type ActionId = String;

/// The kind of cost-reducing safety action. The capability grants ONLY these
/// two verbs (§4): never start/resize/restore/provision/billing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SafetyActionKind {
    /// `executor.stop` — stop a managed executor host (cost-reducing).
    Stop,
    /// `executor.terminate` — terminate/delete a session instance or host.
    Terminate,
}

impl SafetyActionKind {
    /// The canonical capability-permission string this action requires.
    pub fn permission(&self) -> &'static str {
        match self {
            SafetyActionKind::Stop => "executor.stop",
            SafetyActionKind::Terminate => "executor.terminate",
        }
    }

    /// The operations-ledger `op_type` this action imports as on Postgres
    /// recovery (§4 "import into the operations ledger on recovery").
    pub fn op_type(&self) -> &'static str {
        match self {
            SafetyActionKind::Stop => "stop",
            SafetyActionKind::Terminate => "delete",
        }
    }
}

/// The durable request record written by `create_if_absent` (§4: the
/// `request/{action_id}.json` object). It is the durable trace that MUST exist
/// before any provider mutation — no provider stop/terminate without it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafetyActionRequest {
    /// The action verb (stop/terminate).
    pub kind: SafetyActionKind,
    /// The executor / resource the action targets.
    pub executor_id: String,
    /// The lease this action reaps, when known (for the ledger import).
    pub lease_id: Option<String>,
    /// The canonical fencing identity carried for the eventual ledger import.
    pub cell_id: String,
    pub org_id: String,
    pub shard_id: String,
    pub shard_epoch: i64,
    /// The acting user + session, copied from the capability for audit.
    pub user_id: String,
    pub session_id: String,
    /// The `resource_generation` the action expects (§4 fencing: a delayed
    /// stop whose generation no longer matches the descriptor is rejected
    /// before this record is even created, so a created record always carries
    /// the generation it acted against).
    pub resource_generation: i64,
    /// The provider idempotency key for the stop/terminate call (= `action_id`).
    pub provider_idempotency_key: String,
    /// DB/host-independent creation timestamp (ISO-8601 UTC).
    pub created_at: String,
}

/// The durable result record written by `append_result` (§4: the
/// `result/{action_id}.json` object).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafetyActionResult {
    /// `true` once the provider stop/terminate succeeded (or was confirmed a
    /// no-op via the idempotency key).
    pub provider_succeeded: bool,
    /// The provider handle / resource id acted upon, when known.
    pub provider_handle: Option<String>,
    /// Free-form provider detail / error string.
    pub detail: Option<String>,
    /// Completion timestamp (ISO-8601 UTC).
    pub completed_at: String,
}

/// A full record (request + optional result) for reconciliation/import.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafetyActionRecord {
    pub action_id: ActionId,
    pub request: SafetyActionRequest,
    /// `Some` once `append_result` has run.
    pub result: Option<SafetyActionResult>,
}

/// Outcome of a conditional create (§4: the conditional write that gates the
/// provider call). A second create for the same `action_id` MUST observe the
/// existing record, never overwrite it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateResult {
    /// This call created the record (it did not exist before). The provider
    /// call may proceed.
    Created,
    /// A record already existed for this `action_id`; the existing request is
    /// returned. The provider call is keyed by `action_id`, so a retry remains
    /// idempotent.
    AlreadyExists(Box<SafetyActionRequest>),
}

impl CreateResult {
    /// `true` when this call performed the create.
    pub fn is_created(&self) -> bool {
        matches!(self, CreateResult::Created)
    }
}

/// A page of unreconciled records (request present, not yet imported into the
/// operations ledger), with an opaque continuation cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// `Some` when more records remain; pass back to [`SafetyActionStore::list_unreconciled`].
    pub next_cursor: Option<String>,
}

/// Errors from the safety-action store. Deliberately NOT a [`sqlx::Error`]: the
/// store is independent of the OLTP pool.
#[derive(Debug, thiserror::Error)]
pub enum SafetyStoreError {
    #[error("safety-store I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("safety-store serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("no safety action with id {0:?}")]
    NotFound(ActionId),
    #[error("cannot append a result before the request record exists: {0:?}")]
    ResultBeforeRequest(ActionId),
}

/// Result alias.
pub type SafetyStoreResult<T> = std::result::Result<T, SafetyStoreError>;

/// §4 safety-action store. A strongly-consistent, conditional-create emergency
/// ledger, **independent of the OLTP Postgres**.
#[async_trait]
pub trait SafetyActionStore: Send + Sync {
    /// Conditionally create the request record for `action_id`. Genuinely
    /// conditional: the FIRST caller wins ([`CreateResult::Created`]); any
    /// later caller observes the existing record
    /// ([`CreateResult::AlreadyExists`]) and never overwrites it.
    async fn create_if_absent(
        &self,
        action_id: ActionId,
        req: SafetyActionRequest,
    ) -> SafetyStoreResult<CreateResult>;

    /// Record the provider result for an already-created action. Errors with
    /// [`SafetyStoreError::ResultBeforeRequest`] if no request record exists
    /// (the durable trace must precede any effect).
    async fn append_result(
        &self,
        action_id: ActionId,
        res: SafetyActionResult,
    ) -> SafetyStoreResult<()>;

    /// List records not yet reconciled (imported) into the operations ledger,
    /// paginated by an opaque `cursor`.
    async fn list_unreconciled(
        &self,
        cursor: Option<String>,
    ) -> SafetyStoreResult<Page<SafetyActionRecord>>;

    /// Read one record (request + optional result) by id.
    async fn get(&self, action_id: &str) -> SafetyStoreResult<Option<SafetyActionRecord>>;

    /// Mark a record reconciled (imported into the operations ledger), so a
    /// subsequent [`list_unreconciled`](Self::list_unreconciled) no longer
    /// returns it. Idempotent.
    async fn mark_reconciled(&self, action_id: &str) -> SafetyStoreResult<()>;
}

/// Filesystem-atomic-create backed [`SafetyActionStore`] (§4: the
/// strongly-consistent conditional-create store, local/on-prem). All state
/// lives under `root` as JSON files; **no [`sqlx`] pool is touched**, so the
/// store keeps working during a Postgres outage. On-prem points `root` at a
/// quorum-replicated object/KV mount for cross-node strong consistency.
pub struct FsSafetyActionStore {
    root: PathBuf,
}

impl FsSafetyActionStore {
    /// Open (creating the layout if needed) a store rooted at `root`. The
    /// `request/`, `result/`, and `reconciled/` subdirectories are created and
    /// fsync'd so the layout is durable before any action is recorded.
    pub fn open(root: impl Into<PathBuf>) -> SafetyStoreResult<Self> {
        let root = root.into();
        for sub in [REQUEST_DIR, RESULT_DIR, RECONCILED_DIR] {
            std::fs::create_dir_all(root.join(sub))?;
        }
        fsync_dir(&root)?;
        Ok(Self { root })
    }

    fn request_path(&self, action_id: &str) -> PathBuf {
        self.root.join(REQUEST_DIR).join(format!("{}.json", sanitize(action_id)))
    }
    fn result_path(&self, action_id: &str) -> PathBuf {
        self.root.join(RESULT_DIR).join(format!("{}.json", sanitize(action_id)))
    }
    fn reconciled_path(&self, action_id: &str) -> PathBuf {
        self.root.join(RECONCILED_DIR).join(format!("{}.json", sanitize(action_id)))
    }
}

const REQUEST_DIR: &str = "request";
const RESULT_DIR: &str = "result";
const RECONCILED_DIR: &str = "reconciled";

/// Map an action id to a safe filename component (it is server-minted, but be
/// defensive against path separators all the same).
fn sanitize(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// `fsync` a directory so a freshly-created/renamed entry is durable.
///
/// POSIX-only: on Windows `File::open` on a directory returns
/// `PermissionDenied` (opening a directory handle needs
/// `FILE_FLAG_BACKUP_SEMANTICS`, which `std::fs::OpenOptions` doesn't
/// expose), and `FlushFileBuffers` on a directory handle isn't a
/// meaningful durability primitive there — NTFS journals directory
/// entries on file close, not on a separate directory fsync — so
/// skipping the call is a no-behavior-loss substitute rather than a
/// silent weakening.
fn fsync_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let f = std::fs::File::open(dir)?;
        f.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

/// Atomically (and durably) write `bytes` to `path`, returning `false` without
/// modifying anything if `path` already exists. Uses `create_new`
/// (`O_CREAT|O_EXCL`) so the create is genuinely conditional + a single atomic
/// step at the filesystem layer.
fn create_new_durable(path: &Path, bytes: &[u8]) -> std::io::Result<bool> {
    use std::io::Write;
    let mut f = match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
        Err(e) => return Err(e),
    };
    f.write_all(bytes)?;
    f.sync_all()?;
    if let Some(parent) = path.parent() {
        fsync_dir(parent)?;
    }
    Ok(true)
}

/// Durably write `bytes` to `path` via a temp file + atomic rename (used for
/// the result record, which may legitimately be (re)written).
fn write_durable(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("json.tmp");
    {
        let mut f =
            std::fs::OpenOptions::new().write(true).create(true).truncate(true).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    if let Some(parent) = path.parent() {
        fsync_dir(parent)?;
    }
    Ok(())
}

#[async_trait]
impl SafetyActionStore for FsSafetyActionStore {
    async fn create_if_absent(
        &self,
        action_id: ActionId,
        req: SafetyActionRequest,
    ) -> SafetyStoreResult<CreateResult> {
        let path = self.request_path(&action_id);
        let bytes = serde_json::to_vec_pretty(&req)?;
        // O_CREAT|O_EXCL: the first writer wins; a duplicate observes the
        // existing record. This is the genuine conditional create §4 requires.
        if create_new_durable(&path, &bytes)? {
            Ok(CreateResult::Created)
        } else {
            let existing = std::fs::read(&path)?;
            let existing: SafetyActionRequest = serde_json::from_slice(&existing)?;
            Ok(CreateResult::AlreadyExists(Box::new(existing)))
        }
    }

    async fn append_result(
        &self,
        action_id: ActionId,
        res: SafetyActionResult,
    ) -> SafetyStoreResult<()> {
        if !self.request_path(&action_id).exists() {
            return Err(SafetyStoreError::ResultBeforeRequest(action_id));
        }
        let bytes = serde_json::to_vec_pretty(&res)?;
        write_durable(&self.result_path(&action_id), &bytes)?;
        Ok(())
    }

    async fn list_unreconciled(
        &self,
        cursor: Option<String>,
    ) -> SafetyStoreResult<Page<SafetyActionRecord>> {
        // Enumerate request ids, skip any already reconciled, page deterministic
        // by sorted action id. The cursor is the last-returned action id.
        let mut ids: Vec<String> = Vec::new();
        for entry in std::fs::read_dir(self.root.join(REQUEST_DIR))? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().to_string();
            if let Some(stem) = name.strip_suffix(".json") {
                ids.push(stem.to_string());
            }
        }
        ids.sort();
        let start = match cursor.as_deref() {
            Some(c) => ids.iter().position(|id| id.as_str() > c).unwrap_or(ids.len()),
            None => 0,
        };
        const PAGE: usize = 256;
        let mut items = Vec::new();
        let mut last = None;
        for id in ids.iter().skip(start) {
            if self.reconciled_path(id).exists() {
                last = Some(id.clone());
                continue;
            }
            if let Some(rec) = self.get(id).await? {
                items.push(rec);
            }
            last = Some(id.clone());
            if items.len() >= PAGE {
                break;
            }
        }
        let next_cursor = if items.len() >= PAGE { last } else { None };
        Ok(Page { items, next_cursor })
    }

    async fn get(&self, action_id: &str) -> SafetyStoreResult<Option<SafetyActionRecord>> {
        let req_path = self.request_path(action_id);
        if !req_path.exists() {
            return Ok(None);
        }
        let request: SafetyActionRequest = serde_json::from_slice(&std::fs::read(&req_path)?)?;
        let res_path = self.result_path(action_id);
        let result = if res_path.exists() {
            Some(serde_json::from_slice(&std::fs::read(&res_path)?)?)
        } else {
            None
        };
        Ok(Some(SafetyActionRecord {
            action_id: action_id.to_string(),
            request,
            result,
        }))
    }

    async fn mark_reconciled(&self, action_id: &str) -> SafetyStoreResult<()> {
        if !self.request_path(action_id).exists() {
            return Err(SafetyStoreError::NotFound(action_id.to_string()));
        }
        // A presence marker; idempotent (create_new returning false is fine).
        let path = self.reconciled_path(action_id);
        let _ = create_new_durable(&path, b"{}")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(gen: i64) -> SafetyActionRequest {
        SafetyActionRequest {
            kind: SafetyActionKind::Terminate,
            executor_id: "exec-1".to_string(),
            lease_id: Some("lease-1".to_string()),
            cell_id: "default".to_string(),
            org_id: "org-1".to_string(),
            shard_id: "org-1:session:0".to_string(),
            shard_epoch: 7,
            user_id: "u-1".to_string(),
            session_id: "sess-1".to_string(),
            resource_generation: gen,
            provider_idempotency_key: "act-1".to_string(),
            created_at: "2026-06-20T00:00:00.000Z".to_string(),
        }
    }

    #[tokio::test]
    async fn create_if_absent_is_genuinely_conditional() {
        let dir = tempfile::tempdir().unwrap();
        let store = FsSafetyActionStore::open(dir.path()).unwrap();

        // First create wins.
        let r = store.create_if_absent("act-1".to_string(), req(1)).await.unwrap();
        assert_eq!(r, CreateResult::Created);

        // A second create with the SAME action_id is a no-op that OBSERVES the
        // existing record — it does not overwrite it (note the different gen).
        let r2 = store.create_if_absent("act-1".to_string(), req(99)).await.unwrap();
        match r2 {
            CreateResult::AlreadyExists(existing) => {
                assert_eq!(existing.resource_generation, 1, "existing record preserved");
            }
            CreateResult::Created => panic!("second create must NOT create"),
        }

        // The on-disk record still carries the original generation.
        let rec = store.get("act-1").await.unwrap().unwrap();
        assert_eq!(rec.request.resource_generation, 1);
        assert!(rec.result.is_none());
    }

    #[tokio::test]
    async fn append_result_requires_a_request_first() {
        let dir = tempfile::tempdir().unwrap();
        let store = FsSafetyActionStore::open(dir.path()).unwrap();
        let res = SafetyActionResult {
            provider_succeeded: true,
            provider_handle: Some("vm-1".to_string()),
            detail: None,
            completed_at: "2026-06-20T00:01:00.000Z".to_string(),
        };
        // No request yet → refuse (durable trace must precede any effect).
        let err = store.append_result("missing".to_string(), res.clone()).await.unwrap_err();
        assert!(matches!(err, SafetyStoreError::ResultBeforeRequest(_)));

        store.create_if_absent("act-1".to_string(), req(1)).await.unwrap();
        store.append_result("act-1".to_string(), res).await.unwrap();
        let rec = store.get("act-1").await.unwrap().unwrap();
        assert!(rec.result.as_ref().unwrap().provider_succeeded);
    }

    #[tokio::test]
    async fn list_unreconciled_excludes_reconciled() {
        let dir = tempfile::tempdir().unwrap();
        let store = FsSafetyActionStore::open(dir.path()).unwrap();
        store.create_if_absent("act-a".to_string(), req(1)).await.unwrap();
        store.create_if_absent("act-b".to_string(), req(1)).await.unwrap();

        let page = store.list_unreconciled(None).await.unwrap();
        assert_eq!(page.items.len(), 2);

        store.mark_reconciled("act-a").await.unwrap();
        let page2 = store.list_unreconciled(None).await.unwrap();
        assert_eq!(page2.items.len(), 1);
        assert_eq!(page2.items[0].action_id, "act-b");
    }
}

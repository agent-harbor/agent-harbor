// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The persistent store of an AgentHarborFS core
//! (`specs/AgentHarborFS/AgentHarborFS-Persistence.md`).
//!
//! A store is a directory: `store.lock` (held exclusively by the one process
//! that serves the store), `meta.sqlite` (the metadata) and `blobs/` (file
//! content, owned by [`crate::storage::HostFsBackend`]).
//!
//! # How object tables are stored
//!
//! Every branch and snapshot is a *scope* with an optional *base* scope and
//! a delta: the objects whose version it replaced or removed relative to its
//! base. A scope's table is its base's table with its delta applied, so a
//! snapshot or branch costs rows only for what changed:
//!
//! - creating a branch from a snapshot inserts one scope row (base = the
//!   snapshot);
//! - snapshotting branch `B` moves `B`'s delta to the new snapshot `S`
//!   (`S.base = B.base`), and `B` continues from `S` with an empty delta,
//!   because at that instant the two tables are equal;
//! - deleting a snapshot folds its delta into every scope based on it.
//!
//! Object versions are serialized as JSON documents in `objects.data`; a
//! `NULL` document is a removal.
//!
//! # Reclaiming content
//!
//! `blob_refs` indexes which blobs each stored object version names, so a
//! scope's removal can tell which of its blobs nothing else references any
//! more without reading every other scope: [`Store::delete_branch`] and
//! [`Store::delete_snapshot`] return those blobs, and the caller removes
//! them once the transaction has committed. A crash in between leaves them
//! for the sweep on the next open.
//!
//! A blob a branch stopped referencing (its file was replaced or unlinked)
//! may still be open in that branch, so it is not removed then: `garbage`
//! records it against the branch, and it is removed with the branch, or by
//! the sweep on the next open, whichever comes first.

use crate::config::{MaterializationMode, PathPolicyConfig};
use crate::error::FsError;
use crate::error::FsResult;
use crate::node_tables::{NodeMap, Scope};
use crate::types::{BranchId, ContentId, FileTimes, LinkKind, SnapshotId, SpecialNodeKind};
use crate::vfs::{Branch, Node, NodeId, NodeKind, Snapshot, StreamState};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Bumped on any incompatible change to the layout below.
///
/// 2 added `blob_refs` and `garbage`; a format-1 store is upgraded when it
/// is opened.
const FORMAT_VERSION: i64 = 2;
const LOCK_FILE: &str = "store.lock";
const META_FILE: &str = "meta.sqlite";

fn db_err(e: rusqlite::Error) -> FsError {
    FsError::Io(std::io::Error::other(format!("AgentHarborFS store: {e}")))
}

fn json_err(e: serde_json::Error) -> FsError {
    FsError::Io(std::io::Error::other(format!(
        "AgentHarborFS store record: {e}"
    )))
}

/// The textual key of a scope.
pub(crate) fn scope_key(scope: Scope) -> String {
    match scope {
        Scope::Branch(id) => format!("b:{id}"),
        Scope::Snapshot(id) => format!("s:{}", hex::encode(id.0)),
    }
}

fn parse_scope_key(key: &str) -> FsResult<Scope> {
    let bad = || FsError::Io(std::io::Error::other(format!("bad scope key {key:?}")));
    if let Some(hex_id) = key.strip_prefix("b:") {
        return Ok(Scope::Branch(BranchId(
            u64::from_str_radix(hex_id, 16).map_err(|_| bad())?,
        )));
    }
    if let Some(hex_id) = key.strip_prefix("s:") {
        let bytes = hex::decode(hex_id).map_err(|_| bad())?;
        let arr: [u8; 16] = bytes.try_into().map_err(|_| bad())?;
        return Ok(Scope::Snapshot(SnapshotId(arr)));
    }
    Err(bad())
}

// ── Serialized records ───────────────────────────────────────────────────

#[derive(Serialize, Deserialize)]
struct PStream {
    name: String,
    blob: u64,
    size: u64,
    /// The blob is shared with another table: the first write clones it.
    shared: bool,
}

#[derive(Serialize, Deserialize)]
enum PKind {
    File(Vec<PStream>),
    Dir(BTreeMap<String, u64>),
    Link { target: String, kind: u8 },
}

#[derive(Serialize, Deserialize)]
enum PSpecial {
    Fifo,
    Char(u64),
    Block(u64),
    Socket,
}

#[derive(Serialize, Deserialize)]
struct PNode {
    kind: PKind,
    times: [i64; 4],
    nsecs: [u32; 4],
    mode: u32,
    uid: u32,
    gid: u32,
    special: Option<PSpecial>,
    xattrs: BTreeMap<String, Vec<u8>>,
    acls: BTreeMap<u32, Vec<u8>>,
    flags: u32,
    nlink: u32,
    stable_ino: Option<u64>,
    host_identity: Option<u64>,
}

fn link_kind_code(kind: LinkKind) -> u8 {
    match kind {
        LinkKind::Symlink => 0,
        LinkKind::DirectorySymlink => 1,
        LinkKind::Junction => 2,
    }
}

fn link_kind_from(code: u8) -> LinkKind {
    match code {
        1 => LinkKind::DirectorySymlink,
        2 => LinkKind::Junction,
        _ => LinkKind::Symlink,
    }
}

fn encode_node(node: &Node) -> FsResult<String> {
    let kind = match &node.kind {
        NodeKind::File { streams } => PKind::File(
            streams
                .iter()
                .map(|(name, s)| PStream {
                    name: name.clone(),
                    blob: s.content_id.0,
                    size: s.size,
                    shared: s.is_clean(),
                })
                .collect(),
        ),
        NodeKind::Directory { children } => {
            PKind::Dir(children.iter().map(|(name, id)| (name.clone(), id.0)).collect())
        }
        NodeKind::Symlink { target, kind } => PKind::Link {
            target: target.clone(),
            kind: link_kind_code(*kind),
        },
    };
    let t = &node.times;
    let p = PNode {
        kind,
        times: [t.atime, t.mtime, t.ctime, t.birthtime],
        nsecs: [t.atime_nsec, t.mtime_nsec, t.ctime_nsec, t.birthtime_nsec],
        mode: node.mode,
        uid: node.uid,
        gid: node.gid,
        special: node.special_kind.as_ref().map(|k| match k {
            SpecialNodeKind::Fifo => PSpecial::Fifo,
            SpecialNodeKind::CharDevice { dev } => PSpecial::Char(*dev),
            SpecialNodeKind::BlockDevice { dev } => PSpecial::Block(*dev),
            SpecialNodeKind::Socket => PSpecial::Socket,
        }),
        xattrs: node.xattrs.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        acls: node.acls.iter().map(|(k, v)| (*k, v.clone())).collect(),
        flags: node.flags,
        nlink: node.nlink,
        stable_ino: node.stable_ino,
        host_identity: node.host_identity,
    };
    serde_json::to_string(&p).map_err(json_err)
}

fn decode_node(id: NodeId, data: &str) -> FsResult<Node> {
    let p: PNode = serde_json::from_str(data).map_err(json_err)?;
    let kind = match p.kind {
        PKind::File(streams) => NodeKind::File {
            streams: streams
                .into_iter()
                .map(|s| {
                    let mut state = StreamState::new(ContentId(s.blob), s.size);
                    if s.shared {
                        state.mark_clean();
                    } else {
                        state.mark_dirty();
                    }
                    (s.name, state)
                })
                .collect(),
        },
        PKind::Dir(children) => NodeKind::Directory {
            children: children.into_iter().map(|(name, child)| (name, NodeId(child))).collect(),
        },
        PKind::Link { target, kind } => NodeKind::Symlink {
            target,
            kind: link_kind_from(kind),
        },
    };
    Ok(Node {
        id,
        kind,
        times: FileTimes {
            atime: p.times[0],
            atime_nsec: p.nsecs[0],
            mtime: p.times[1],
            mtime_nsec: p.nsecs[1],
            ctime: p.times[2],
            ctime_nsec: p.nsecs[2],
            birthtime: p.times[3],
            birthtime_nsec: p.nsecs[3],
        },
        mode: p.mode,
        uid: p.uid,
        gid: p.gid,
        special_kind: p.special.map(|s| match s {
            PSpecial::Fifo => SpecialNodeKind::Fifo,
            PSpecial::Char(dev) => SpecialNodeKind::CharDevice { dev },
            PSpecial::Block(dev) => SpecialNodeKind::BlockDevice { dev },
            PSpecial::Socket => SpecialNodeKind::Socket,
        }),
        xattrs: p.xattrs.into_iter().collect(),
        acls: p.acls.into_iter().collect(),
        flags: p.flags,
        nlink: p.nlink,
        stable_ino: p.stable_ino,
        host_identity: p.host_identity,
        #[cfg(unix)]
        passthrough_fd: None,
    })
}

#[derive(Serialize, Deserialize)]
struct PBranch {
    root: u64,
    parent_snapshot: Option<String>,
    /// Genesis parent (absent in stores written before WA3b D1).
    #[serde(default)]
    parent_branch: Option<String>,
    /// The scope that created it (absent in stores written before WA3b A2's
    /// persisted scope; such a branch was created outside every bound
    /// channel's recorded scope, which fails closed).
    #[serde(default)]
    created_within: Vec<String>,
    name: Option<String>,
    materialization_mode: MaterializationMode,
    sealed_from_lower: bool,
    whiteouts: Vec<PathBuf>,
    opaque_dirs: Vec<PathBuf>,
    workspace_prefix: Option<String>,
    path_policy: Option<PathPolicyConfig>,
}

#[derive(Serialize, Deserialize)]
struct PSnapshot {
    root: u64,
    name: Option<String>,
    created_at_unix_ms: u64,
    whiteouts: Vec<PathBuf>,
    opaque_dirs: Vec<PathBuf>,
    sealed_from_lower: bool,
    implicit: bool,
    /// The branch the snapshot was taken of (absent in stores written before
    /// WA3b D1).
    #[serde(default)]
    source_branch: Option<String>,
    /// The scopes that created it (absent in older stores).
    #[serde(default)]
    created_within: Vec<String>,
}

fn encode_branch(b: &Branch) -> FsResult<String> {
    serde_json::to_string(&PBranch {
        root: b.root_id.0,
        parent_snapshot: b.parent_snapshot.map(|s| hex::encode(s.0)),
        parent_branch: b.parent_branch.map(|id| id.to_string()),
        created_within: b.created_within.iter().map(ToString::to_string).collect(),
        name: b.name.clone(),
        materialization_mode: b.materialization_mode,
        sealed_from_lower: b.sealed_from_lower,
        whiteouts: b.whiteouts.iter().cloned().collect(),
        opaque_dirs: b.opaque_dirs.iter().cloned().collect(),
        workspace_prefix: b.workspace_prefix.clone(),
        path_policy: b.path_policy.clone(),
    })
    .map_err(json_err)
}

fn decode_branch(id: BranchId, data: &str) -> FsResult<Branch> {
    let p: PBranch = serde_json::from_str(data).map_err(json_err)?;
    let parent_snapshot = match p.parent_snapshot {
        Some(hex_id) => match parse_scope_key(&format!("s:{hex_id}"))? {
            Scope::Snapshot(s) => Some(s),
            Scope::Branch(_) => None,
        },
        None => None,
    };
    Ok(Branch {
        id,
        root_id: NodeId(p.root),
        parent_snapshot,
        parent_branch: decode_branch_ref(p.parent_branch.as_deref())?,
        created_within: decode_branch_refs(&p.created_within)?,
        name: p.name,
        materialization_mode: p.materialization_mode,
        sealed_from_lower: p.sealed_from_lower,
        whiteouts: p.whiteouts.into_iter().collect(),
        opaque_dirs: p.opaque_dirs.into_iter().collect(),
        workspace_prefix: p.workspace_prefix,
        path_policy: p.path_policy,
    })
}

fn encode_snapshot(s: &Snapshot) -> FsResult<String> {
    serde_json::to_string(&PSnapshot {
        root: s.root_id.0,
        name: s.name.clone(),
        created_at_unix_ms: s.created_at_unix_ms,
        whiteouts: s.whiteouts.iter().cloned().collect(),
        opaque_dirs: s.opaque_dirs.iter().cloned().collect(),
        sealed_from_lower: s.sealed_from_lower,
        implicit: s.implicit,
        source_branch: s.source_branch.map(|id| id.to_string()),
        created_within: s.created_within.iter().map(ToString::to_string).collect(),
    })
    .map_err(json_err)
}

fn decode_snapshot(id: SnapshotId, data: &str) -> FsResult<Snapshot> {
    let p: PSnapshot = serde_json::from_str(data).map_err(json_err)?;
    Ok(Snapshot {
        id,
        root_id: NodeId(p.root),
        name: p.name,
        created_at_unix_ms: p.created_at_unix_ms,
        whiteouts: p.whiteouts.into_iter().collect(),
        opaque_dirs: p.opaque_dirs.into_iter().collect(),
        sealed_from_lower: p.sealed_from_lower,
        implicit: p.implicit,
        source_branch: decode_branch_ref(p.source_branch.as_deref())?,
        created_within: decode_branch_refs(&p.created_within)?,
    })
}

/// Recorded branch ids, as `BranchId`'s display form wrote them.
fn decode_branch_refs(values: &[String]) -> FsResult<Vec<BranchId>> {
    values
        .iter()
        .map(|text| text.parse::<BranchId>().map_err(|_| FsError::InvalidArgument))
        .collect()
}

/// A recorded branch id, as `BranchId`'s display form wrote it.
fn decode_branch_ref(value: Option<&str>) -> FsResult<Option<BranchId>> {
    value
        .map(|text| text.parse::<BranchId>().map_err(|_| FsError::InvalidArgument))
        .transpose()
}

// ── The store ────────────────────────────────────────────────────────────

/// What reopening a store recovered.
pub(crate) struct Loaded {
    pub tables: Vec<(Scope, NodeMap)>,
    pub branches: Vec<Branch>,
    pub snapshots: Vec<Snapshot>,
    pub next_node_id: u64,
}

/// `store.lock`, held exclusively; released explicitly when dropped.
///
/// The lock (`flock`) belongs to the open file description, and a child this
/// process forks shares that description from `fork` until its `exec` closes
/// the close-on-exec descriptor. Closing our descriptor alone would leave the
/// lock held by the child's copy for that window, so a store this process has
/// just closed could still read as owned while any of its threads is starting
/// a process (a restarted service failed "owned by another process" with no
/// other owner anywhere). Unlocking releases it on the shared description, so
/// it is free the moment the store is closed.
struct StoreLock(File);

impl Drop for StoreLock {
    fn drop(&mut self) {
        // Nothing to do on failure: closing the descriptor still releases it
        // once no forked child shares it.
        let _ = self.0.unlock();
    }
}

/// An open store. Holds `store.lock` exclusively for as long as it lives.
pub(crate) struct Store {
    conn: Connection,
    // Declared after `conn`, so the database is closed before the lock is
    // released.
    _lock: StoreLock,
}

impl Store {
    /// Open (creating if needed) the store at `root`, taking its lock.
    /// Returns what it held, or `None` for a new store. `fingerprint`
    /// names the configuration the store's contents are interpreted with;
    /// reopening with a different one is refused.
    pub(crate) fn open(root: &Path, fingerprint: &str) -> FsResult<(Self, Option<Loaded>)> {
        std::fs::create_dir_all(root)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join(LOCK_FILE))?;
        lock.try_lock().map_err(|e| {
            FsError::Io(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                format!(
                    "AgentHarborFS store {} is owned by another process: {e}",
                    root.display()
                ),
            ))
        })?;
        let lock = StoreLock(lock);
        let conn = Connection::open(root.join(META_FILE)).map_err(db_err)?;
        // WAL for concurrent readers, FULL so a committed transaction is
        // durable before `commit` returns.
        // `journal_mode` answers with a row, so it is set on its own.
        conn.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(())).map_err(db_err)?;
        conn.pragma_update(None, "synchronous", "FULL").map_err(db_err)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS scopes (scope TEXT PRIMARY KEY, base TEXT);
             CREATE TABLE IF NOT EXISTS objects (
                 scope TEXT NOT NULL, node INTEGER NOT NULL, data TEXT,
                 PRIMARY KEY (scope, node));
             CREATE TABLE IF NOT EXISTS branches (id TEXT PRIMARY KEY, record TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS snapshots (id TEXT PRIMARY KEY, record TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS blob_refs (
                 scope TEXT NOT NULL, node INTEGER NOT NULL, blob INTEGER NOT NULL,
                 PRIMARY KEY (scope, node, blob));
             CREATE INDEX IF NOT EXISTS blob_refs_by_blob ON blob_refs(blob);
             CREATE TABLE IF NOT EXISTS garbage (
                 scope TEXT NOT NULL, blob INTEGER NOT NULL, PRIMARY KEY (scope, blob));",
        )
        .map_err(db_err)?;
        let mut store = Self { conn, _lock: lock };
        let version: Option<String> = store.meta("format_version")?;
        let Some(version) = version else {
            store.set_meta("format_version", &FORMAT_VERSION.to_string())?;
            store.set_meta("fingerprint", fingerprint)?;
            return Ok((store, None));
        };
        if version == "1" {
            store.upgrade_from_format_1()?;
        } else if version != FORMAT_VERSION.to_string() {
            return Err(FsError::Io(std::io::Error::other(format!(
                "AgentHarborFS store format {version} is not supported (expected {FORMAT_VERSION})"
            ))));
        }
        let stored_fp = store.meta("fingerprint")?.unwrap_or_default();
        if stored_fp != fingerprint {
            return Err(FsError::Io(std::io::Error::other(format!(
                "AgentHarborFS store was created with configuration {stored_fp:?}, \
                 not {fingerprint:?}; refusing to reinterpret it"
            ))));
        }
        store.tidy_on_open()?;
        let loaded = store.load()?;
        Ok((store, Some(loaded)))
    }

    /// Format 1 had no `blob_refs`: index every stored version's blobs.
    fn upgrade_from_format_1(&mut self) -> FsResult<()> {
        let txn = self.txn()?;
        {
            let mut select = txn
                .prepare("SELECT scope, node, data FROM objects WHERE data IS NOT NULL")
                .map_err(db_err)?;
            let mut insert = txn
                .prepare("INSERT OR IGNORE INTO blob_refs(scope, node, blob) VALUES (?1, ?2, ?3)")
                .map_err(db_err)?;
            let rows = select
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })
                .map_err(db_err)?;
            for row in rows {
                let (scope, node, data) = row.map_err(db_err)?;
                let p: PNode = serde_json::from_str(&data).map_err(json_err)?;
                if let PKind::File(streams) = p.kind {
                    for stream in streams {
                        insert.execute(params![scope, node, stream.blob as i64]).map_err(db_err)?;
                    }
                }
            }
        }
        txn.execute(
            "UPDATE meta SET value = ?1 WHERE key = 'format_version'",
            params![FORMAT_VERSION.to_string()],
        )
        .map_err(db_err)?;
        txn.commit().map_err(db_err)
    }

    /// Rows of a scope that no longer exists (a commit that raced the
    /// scope's deletion in an older build) would keep their blobs alive.
    /// `garbage` is cleared: no file is open any more, and the sweep that
    /// follows every open removes every unreferenced blob.
    fn tidy_on_open(&mut self) -> FsResult<()> {
        let txn = self.txn()?;
        txn.execute("DELETE FROM garbage", []).map_err(db_err)?;
        txn.execute(
            "DELETE FROM objects WHERE scope NOT IN (SELECT scope FROM scopes)",
            [],
        )
        .map_err(db_err)?;
        txn.execute(
            "DELETE FROM blob_refs WHERE scope NOT IN (SELECT scope FROM scopes)",
            [],
        )
        .map_err(db_err)?;
        txn.commit().map_err(db_err)
    }

    fn meta(&self, key: &str) -> FsResult<Option<String>> {
        self.conn
            .query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| {
                r.get(0)
            })
            .optional()
            .map_err(db_err)
    }

    fn set_meta(&self, key: &str, value: &str) -> FsResult<()> {
        self.conn
            .execute(
                "INSERT INTO meta(key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map(|_| ())
            .map_err(db_err)
    }

    fn load(&self) -> FsResult<Loaded> {
        let mut bases: HashMap<Scope, Option<Scope>> = HashMap::new();
        {
            let mut stmt = self.conn.prepare("SELECT scope, base FROM scopes").map_err(db_err)?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                })
                .map_err(db_err)?;
            for row in rows {
                let (scope, base) = row.map_err(db_err)?;
                let base = base.map(|b| parse_scope_key(&b)).transpose()?;
                bases.insert(parse_scope_key(&scope)?, base);
            }
        }
        let mut deltas: HashMap<Scope, Vec<(NodeId, Option<Node>)>> = HashMap::new();
        let mut max_node = 0u64;
        {
            let mut stmt =
                self.conn.prepare("SELECT scope, node, data FROM objects").map_err(db_err)?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                })
                .map_err(db_err)?;
            for row in rows {
                let (scope, node, data) = row.map_err(db_err)?;
                let id = NodeId(node as u64);
                max_node = max_node.max(id.0);
                let node = data.map(|d| decode_node(id, &d)).transpose()?;
                deltas.entry(parse_scope_key(&scope)?).or_default().push((id, node));
            }
        }
        // Build every table from its base, bases first.
        let mut built: HashMap<Scope, NodeMap> = HashMap::new();
        fn build(
            scope: Scope,
            bases: &HashMap<Scope, Option<Scope>>,
            deltas: &mut HashMap<Scope, Vec<(NodeId, Option<Node>)>>,
            built: &mut HashMap<Scope, NodeMap>,
            depth: usize,
        ) -> FsResult<()> {
            if built.contains_key(&scope) {
                return Ok(());
            }
            if depth > 100_000 {
                return Err(FsError::Io(std::io::Error::other("cyclic scope bases")));
            }
            let mut table = match bases.get(&scope).copied().flatten() {
                Some(base) => {
                    build(base, bases, deltas, built, depth + 1)?;
                    built.get(&base).cloned().unwrap_or_default()
                }
                None => NodeMap::default(),
            };
            for (id, node) in deltas.remove(&scope).unwrap_or_default() {
                match node {
                    Some(node) => {
                        table.insert(id, Arc::new(node));
                    }
                    None => {
                        table.remove(&id);
                    }
                }
            }
            built.insert(scope, table);
            Ok(())
        }
        let scopes: Vec<Scope> = bases.keys().copied().collect();
        for scope in scopes {
            build(scope, &bases, &mut deltas, &mut built, 0)?;
        }

        let mut branches = Vec::new();
        {
            let mut stmt = self.conn.prepare("SELECT id, record FROM branches").map_err(db_err)?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(db_err)?;
            for row in rows {
                let (id, record) = row.map_err(db_err)?;
                let Scope::Branch(id) = parse_scope_key(&format!("b:{id}"))? else {
                    unreachable!()
                };
                branches.push(decode_branch(id, &record)?);
            }
        }
        let mut snapshots = Vec::new();
        {
            let mut stmt = self.conn.prepare("SELECT id, record FROM snapshots").map_err(db_err)?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(db_err)?;
            for row in rows {
                let (id, record) = row.map_err(db_err)?;
                let Scope::Snapshot(id) = parse_scope_key(&format!("s:{id}"))? else {
                    unreachable!()
                };
                snapshots.push(decode_snapshot(id, &record)?);
            }
        }
        let stored_next: u64 = self.meta("next_node_id")?.and_then(|v| v.parse().ok()).unwrap_or(0);
        let next_node_id = stored_next.max(max_node + 1).max(3);
        // Only tables that still belong to a branch or a snapshot.
        let live: HashSet<Scope> = branches
            .iter()
            .map(|b| Scope::Branch(b.id))
            .chain(snapshots.iter().map(|s| Scope::Snapshot(s.id)))
            .collect();
        let tables = built.into_iter().filter(|(scope, _)| live.contains(scope)).collect();
        Ok(Loaded {
            tables,
            branches,
            snapshots,
            next_node_id,
        })
    }

    fn txn(&mut self) -> FsResult<Transaction<'_>> {
        self.conn.transaction().map_err(db_err)
    }

    /// Commit changed objects and the current branch records.
    /// `released` names blobs branch versions stopped naming since the
    /// last commit; those nothing references become the branch's garbage.
    pub(crate) fn commit(
        &mut self,
        changes: &[(BranchId, NodeId, Option<Node>)],
        released: &[(BranchId, ContentId)],
        branches: &[Branch],
        next_node_id: u64,
    ) -> FsResult<()> {
        let txn = self.txn()?;
        write_objects(&txn, changes, released)?;
        write_branches(&txn, branches)?;
        txn.execute(
            "INSERT INTO meta(key, value) VALUES ('next_node_id', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![next_node_id.to_string()],
        )
        .map_err(db_err)?;
        txn.commit().map_err(db_err)
    }

    /// Register a new branch with no delta over `base` (or with none).
    pub(crate) fn create_branch(
        &mut self,
        branch: &Branch,
        base: Option<Scope>,
        next_node_id: u64,
    ) -> FsResult<()> {
        let txn = self.txn()?;
        txn.execute(
            "INSERT OR REPLACE INTO scopes(scope, base) VALUES (?1, ?2)",
            params![scope_key(branch.id.into()), base.map(scope_key)],
        )
        .map_err(db_err)?;
        write_branches(&txn, std::slice::from_ref(branch))?;
        txn.execute(
            "INSERT INTO meta(key, value) VALUES ('next_node_id', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![next_node_id.to_string()],
        )
        .map_err(db_err)?;
        txn.commit().map_err(db_err)
    }

    /// Snapshot `branch`: write its pending `changes`, move its delta to the
    /// new snapshot, and rebase the branch on it.
    pub(crate) fn snapshot_branch(
        &mut self,
        branch: BranchId,
        changes: &[(BranchId, NodeId, Option<Node>)],
        snapshot: &Snapshot,
    ) -> FsResult<()> {
        let b = scope_key(branch.into());
        let s = scope_key(snapshot.id.into());
        let txn = self.txn()?;
        write_objects(&txn, changes, &[])?;
        let base: Option<String> = txn
            .query_row(
                "SELECT base FROM scopes WHERE scope = ?1",
                params![b],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_err)?
            .flatten();
        txn.execute(
            "INSERT INTO scopes(scope, base) VALUES (?1, ?2)",
            params![s, base],
        )
        .map_err(db_err)?;
        txn.execute(
            "UPDATE objects SET scope = ?1 WHERE scope = ?2",
            params![s, b],
        )
        .map_err(db_err)?;
        txn.execute(
            "UPDATE blob_refs SET scope = ?1 WHERE scope = ?2",
            params![s, b],
        )
        .map_err(db_err)?;
        txn.execute(
            "INSERT INTO scopes(scope, base) VALUES (?1, ?2)
             ON CONFLICT(scope) DO UPDATE SET base = excluded.base",
            params![b, s],
        )
        .map_err(db_err)?;
        txn.execute(
            "INSERT OR REPLACE INTO snapshots(id, record) VALUES (?1, ?2)",
            params![hex::encode(snapshot.id.0), encode_snapshot(snapshot)?],
        )
        .map_err(db_err)?;
        txn.commit().map_err(db_err)
    }

    /// Forget a branch and its delta. Returns the blobs nothing references
    /// any more; the caller removes them.
    pub(crate) fn delete_branch(&mut self, branch: BranchId) -> FsResult<Vec<u64>> {
        let b = scope_key(branch.into());
        let txn = self.txn()?;
        let mut candidates = blobs_of_scope(&txn, &b)?;
        {
            let mut stmt =
                txn.prepare("SELECT blob FROM garbage WHERE scope = ?1").map_err(db_err)?;
            let rows = stmt.query_map(params![b], |r| r.get::<_, i64>(0)).map_err(db_err)?;
            for row in rows {
                candidates.push(row.map_err(db_err)? as u64);
            }
        }
        txn.execute("DELETE FROM garbage WHERE scope = ?1", params![b])
            .map_err(db_err)?;
        txn.execute("DELETE FROM blob_refs WHERE scope = ?1", params![b])
            .map_err(db_err)?;
        txn.execute("DELETE FROM objects WHERE scope = ?1", params![b])
            .map_err(db_err)?;
        txn.execute("DELETE FROM scopes WHERE scope = ?1", params![b]).map_err(db_err)?;
        txn.execute(
            "DELETE FROM branches WHERE id = ?1",
            params![branch.to_string()],
        )
        .map_err(db_err)?;
        let unreferenced = unreferenced(&txn, candidates)?;
        txn.commit().map_err(db_err)?;
        Ok(unreferenced)
    }

    /// Forget a snapshot, folding its delta into every scope based on it.
    /// Returns the blobs nothing references any more (those of versions
    /// every dependent had replaced); the caller removes them.
    pub(crate) fn delete_snapshot(&mut self, snapshot: SnapshotId) -> FsResult<Vec<u64>> {
        let s = scope_key(snapshot.into());
        let txn = self.txn()?;
        let candidates = blobs_of_scope(&txn, &s)?;
        let base: Option<String> = txn
            .query_row(
                "SELECT base FROM scopes WHERE scope = ?1",
                params![s],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_err)?
            .flatten();
        let children: Vec<String> = {
            let mut stmt =
                txn.prepare("SELECT scope FROM scopes WHERE base = ?1").map_err(db_err)?;
            let rows = stmt.query_map(params![s], |r| r.get(0)).map_err(db_err)?;
            rows.collect::<Result<_, _>>().map_err(db_err)?
        };
        for child in &children {
            // The child's own rows win over the snapshot's. The references
            // move first, while the child's own rows still tell which.
            txn.execute(
                "INSERT OR IGNORE INTO blob_refs(scope, node, blob)
                 SELECT ?1, node, blob FROM blob_refs WHERE scope = ?2
                 AND node NOT IN (SELECT node FROM objects WHERE scope = ?1)",
                params![child, s],
            )
            .map_err(db_err)?;
            txn.execute(
                "INSERT OR IGNORE INTO objects(scope, node, data)
                 SELECT ?1, node, data FROM objects WHERE scope = ?2",
                params![child, s],
            )
            .map_err(db_err)?;
            txn.execute(
                "UPDATE scopes SET base = ?1 WHERE scope = ?2",
                params![base, child],
            )
            .map_err(db_err)?;
        }
        txn.execute("DELETE FROM blob_refs WHERE scope = ?1", params![s])
            .map_err(db_err)?;
        txn.execute("DELETE FROM objects WHERE scope = ?1", params![s])
            .map_err(db_err)?;
        txn.execute("DELETE FROM scopes WHERE scope = ?1", params![s]).map_err(db_err)?;
        txn.execute(
            "DELETE FROM snapshots WHERE id = ?1",
            params![hex::encode(snapshot.0)],
        )
        .map_err(db_err)?;
        let unreferenced = unreferenced(&txn, candidates)?;
        txn.commit().map_err(db_err)?;
        Ok(unreferenced)
    }

    /// Every blob the stored objects reference.
    pub(crate) fn referenced_blobs(&self) -> FsResult<HashSet<u64>> {
        let mut stmt = self.conn.prepare("SELECT DISTINCT blob FROM blob_refs").map_err(db_err)?;
        let rows = stmt.query_map([], |r| r.get::<_, i64>(0)).map_err(db_err)?;
        rows.map(|r| r.map(|b| b as u64).map_err(db_err)).collect()
    }
}

/// The blobs the rows of `scope` name.
fn blobs_of_scope(txn: &Transaction<'_>, scope: &str) -> FsResult<Vec<u64>> {
    let mut stmt = txn
        .prepare("SELECT DISTINCT blob FROM blob_refs WHERE scope = ?1")
        .map_err(db_err)?;
    let rows = stmt.query_map(params![scope], |r| r.get::<_, i64>(0)).map_err(db_err)?;
    rows.map(|r| r.map(|b| b as u64).map_err(db_err)).collect()
}

/// Those of `candidates` no row references.
fn unreferenced(txn: &Transaction<'_>, candidates: Vec<u64>) -> FsResult<Vec<u64>> {
    let mut stmt = txn
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM blob_refs WHERE blob = ?1)")
        .map_err(db_err)?;
    let mut out = Vec::new();
    for blob in candidates {
        let referenced: bool =
            stmt.query_row(params![blob as i64], |r| r.get(0)).map_err(db_err)?;
        if !referenced {
            out.push(blob);
        }
    }
    Ok(out)
}

fn write_objects(
    txn: &Transaction<'_>,
    changes: &[(BranchId, NodeId, Option<Node>)],
    released: &[(BranchId, ContentId)],
) -> FsResult<()> {
    let mut stmt = txn
        .prepare_cached(
            "INSERT INTO objects(scope, node, data) VALUES (?1, ?2, ?3)
             ON CONFLICT(scope, node) DO UPDATE SET data = excluded.data",
        )
        .map_err(db_err)?;
    let mut previous = txn
        .prepare_cached("SELECT blob FROM blob_refs WHERE scope = ?1 AND node = ?2")
        .map_err(db_err)?;
    let mut forget = txn
        .prepare_cached("DELETE FROM blob_refs WHERE scope = ?1 AND node = ?2")
        .map_err(db_err)?;
    let mut dropped: Vec<(String, u64)> =
        released.iter().map(|(b, id)| (scope_key((*b).into()), id.0)).collect();
    let mut refer = txn
        .prepare_cached("INSERT OR IGNORE INTO blob_refs(scope, node, blob) VALUES (?1, ?2, ?3)")
        .map_err(db_err)?;
    for (branch, id, node) in changes {
        let scope = scope_key((*branch).into());
        // A removal is recorded as a NULL version: the object may come
        // from the branch's base, and must stay removed there.
        let data = node.as_ref().map(encode_node).transpose()?;
        stmt.execute(params![scope, id.0 as i64, data]).map_err(db_err)?;
        let old = previous
            .query_map(params![scope, id.0 as i64], |r| r.get::<_, i64>(0))
            .map_err(db_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db_err)?;
        dropped.extend(old.into_iter().map(|b| (scope.clone(), b as u64)));
        forget.execute(params![scope, id.0 as i64]).map_err(db_err)?;
        if let Some(Node {
            kind: NodeKind::File { streams },
            ..
        }) = node
        {
            for stream in streams.values() {
                refer
                    .execute(params![scope, id.0 as i64, stream.content_id.0 as i64])
                    .map_err(db_err)?;
            }
        }
    }
    // Blobs no version names any more, once every change is written.
    let mut referenced = txn
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM blob_refs WHERE blob = ?1)")
        .map_err(db_err)?;
    let mut collect = txn
        .prepare_cached("INSERT OR IGNORE INTO garbage(scope, blob) VALUES (?1, ?2)")
        .map_err(db_err)?;
    for (scope, blob) in dropped {
        let still: bool =
            referenced.query_row(params![blob as i64], |r| r.get(0)).map_err(db_err)?;
        if !still {
            collect.execute(params![scope, blob as i64]).map_err(db_err)?;
        }
    }
    Ok(())
}

fn write_branches(txn: &Transaction<'_>, branches: &[Branch]) -> FsResult<()> {
    let mut stmt = txn
        .prepare_cached("INSERT OR REPLACE INTO branches(id, record) VALUES (?1, ?2)")
        .map_err(db_err)?;
    for b in branches {
        stmt.execute(params![b.id.to_string(), encode_branch(b)?]).map_err(db_err)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::Store;

    #[test]
    fn a_closed_store_is_free_while_a_forked_child_still_shares_its_lock() {
        let dir = tempfile::tempdir().expect("store tempdir");
        let (store, _) = Store::open(dir.path(), "fingerprint").expect("open the store");
        // A duplicate shares the open file description, as the copy a forked
        // child holds until its `exec` does.
        let childs_copy = store._lock.0.try_clone().expect("duplicate the lock descriptor");
        assert!(
            Store::open(dir.path(), "fingerprint").is_err(),
            "an open store is refused to a second opener"
        );
        drop(store);
        let (_reopened, loaded) = Store::open(dir.path(), "fingerprint")
            .expect("a closed store reopens while the child's copy lives");
        assert!(loaded.is_some(), "the reopened store is the existing one");
        drop(childs_copy);
    }
}

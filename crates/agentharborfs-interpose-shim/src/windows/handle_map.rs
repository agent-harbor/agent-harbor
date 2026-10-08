// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shim-side `HANDLE → workspace-path` map for handle-based hooks
//! (introduced in M3.6, re-shaped for deferred delete-on-close in
//! M3.9 — 2026-05-27).
//!
//! ## Why this map exists
//!
//! The Win32 / NT handle-based APIs (`SetFileInformationByHandle`,
//! `GetFileInformationByHandle{,Ex}`, `NtSetInformationFile`,
//! `NtQueryInformationFile`, `NtQueryDirectoryFile{,Ex}`,
//! `GetFileTime`, `SetFileTime`, `GetFinalPathNameByHandleW`) take a
//! `HANDLE` rather than a path.  When the shim wants to either:
//!
//!   * route the call through the daemon (e.g. `FileRenameInfo` →
//!     `Request::Rename(old_workspace_path, new_workspace_path)`), or
//!   * synthesize an answer that hides the daemon-side backing-store
//!     path (e.g. `GetFinalPathNameByHandleW` MUST return the original
//!     interpose path, not the path the daemon opened against the
//!     real NTFS volume),
//!
//! it needs to know *which workspace path* the HANDLE refers to.
//!
//! The map is populated at every successful daemon-forward open site
//! (`fd_open_via_daemon`, `nt_fd_open_via_daemon`, `find_first_via_daemon`)
//! and drained at every close site (`CloseHandle`, `NtClose`,
//! `FindClose`).  Handles NOT in the map are real OS handles the
//! daemon never saw — for those, the handle-based hooks must
//! `call_next!` (the M3.6 invariant: only daemon-proxied handles
//! incur the indirection).
//!
//! ## Storage shape (M3.9 — Shape A: two-tier indirection)
//!
//! The map is a two-level indirection:
//!
//! ```text
//!     by_handle: HashMap<usize, u64>             // HANDLE  -> fd_id
//!     by_fd_id : HashMap<u64,    Arc<Mutex<FdState>>>  // fd_id -> state
//! ```
//!
//! Multiple HANDLEs (created by `DuplicateHandle`) can point at the
//! same daemon fd_id.  State (`original_path`, `kind`, `pending_delete`)
//! lives ONCE per fd_id; the HANDLE-keyed map is a pure redirector
//! used to look the fd_id up.  Each `FdState` carries a `refcount`
//! that the close-site hook decrements; when the refcount reaches
//! zero AND `pending_delete` is set, the close site routes
//! `Request::Unlink` through the daemon before the kernel releases
//! the last HANDLE.
//!
//! Why a `Mutex<FdState>` inside the `Arc` (instead of separate
//! atomics): the close-site critical section is "decrement refcount,
//! observe whether it hit zero, if zero observe pending_delete, then
//! either issue Request::Unlink or just call_next" — that's a
//! compound check-and-act that needs a mutex to be atomic with
//! concurrent `DuplicateHandle` calls.  See `unregister` for the
//! lock ordering rationale.
//!
//! ## Invariants
//!
//! 1. The map MUST NOT contain non-daemon handles.  A handle returned
//!    by an unhooked path (e.g. `CreateFileW` on a non-workspace path
//!    that short-circuited to `call_next!`) is NOT registered.  This
//!    keeps lookup-hit rate semantically equivalent to "is this a
//!    daemon-proxied HANDLE?".
//! 2. `call_next!` is the correct fallback when `lookup()` returns
//!    `None`.  That is NOT a "fallback on daemon error" — it's "this
//!    handle isn't ours, the kernel owns it".
//! 3. Every close site (`CloseHandle`, `NtClose`, `FindClose`)
//!    unregisters.  Opening N handles and closing all of them must
//!    leave the map empty (asserted by a unit test).
//! 4. Register-twice REPLACES the prior entry on the HANDLE side
//!    (Win32 occasionally re-issues the same numeric HANDLE value
//!    after a close).  Replacing also decrements the previously-
//!    pointed-to fd_id's refcount so a stale `by_fd_id` row can't
//!    accumulate a phantom reference.
//! 5. Refcount cannot underflow.  `unregister` is idempotent: a
//!    second call for the same HANDLE returns `None`.
//! 6. The close-site critical section in `unregister` holds the
//!    `by_fd_id` write lock while it decrements the refcount and
//!    captures the `(was_last, pending_delete)` snapshot, so a
//!    concurrent `register_existing` (called from `DuplicateHandle`)
//!    cannot race into the same fd_id between the decrement and the
//!    daemon `Request::Unlink` call site.

use std::collections::HashMap;
use std::ffi::OsString;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use agentharborfs_proto::OpenedObject;
use windows_sys::Win32::Foundation::HANDLE;

/// Discriminator bit for synthetic per-open fd_id values used when
/// the daemon returns `fd_id = 0` for a file open (see the
/// `register` doc comment for the FETCH_HEAD-over-shallow.lock
/// aliasing bug this exists to avoid).  Setting bit 63 guarantees the
/// synthetic key never collides with a real `FsCore::HandleId`
/// (monotonic u64 from 1 upward — always < 2^63) nor with any other
/// daemon-returned fd_id that stays inside that range.
const SYNTHETIC_FILE_FD_ID_BIT: u64 = 1u64 << 63;

/// The next synthetic per-open key's number: every file open of this
/// process gets one no other open of it has had.
static NEXT_SYNTHETIC_FILE_FD_ID: AtomicU64 = AtomicU64::new(1);

/// Build a fresh synthetic per-open `fd_id`.  Used for FILE opens whose
/// daemon-returned `fd_id` is 0 (the file sentinel).
///
/// Not derived from the HANDLE value: a row outlives the HANDLE that
/// opened it while a duplicate holds it, and the kernel hands a closed
/// HANDLE's value to the next open.  A key made from the value then named
/// the duplicate's row, and the new open was registered into it — with
/// the other file's path, so a rename through the new HANDLE renamed the
/// other file (measured with `drive_alias_probe handoff-move`, case `RU`).
#[inline]
fn synthesize_file_fd_id() -> u64 {
    NEXT_SYNTHETIC_FILE_FD_ID.fetch_add(1, Ordering::Relaxed) | SYNTHETIC_FILE_FD_ID_BIT
}

/// Is `fd_id` a **synthetic** key rather than a real daemon-side id?
///
/// Synthetic keys exist purely to give each `fd_id = 0` open its own
/// `by_fd_id` row; they mean "the daemon allocated NO server-side
/// stream for this handle".  Any hook that forwards an `fd_id` to the
/// daemon MUST check this first — sending a synthetic key over the
/// wire makes the daemon look up a `HandleId` it never issued.
///
/// That is exactly how the Nim bootstrap bench died: `windows_fd_open`
/// answers `fd_id = 0` when it cannot allocate a directory stream (the
/// documented "fall back to kernel pass-through for that one HANDLE"
/// path), `register` turned the 0 into a synthetic key, and
/// `nt_query_directory_via_daemon`'s `fd_id == 0` guard therefore
/// never fired.  The resulting `Request::DirRead(<synthetic>)` made
/// the daemon's `readdir_all` return `InvalidArgument`, which the shim
/// mapped to `STATUS_UNSUCCESSFUL` → `ERROR_GEN_FAILURE` → the bare
/// `A device attached to the system is not functioning.` that
/// `cmd.exe` printed before `koch tools` gave up.
#[inline]
pub fn is_synthetic_fd_id(fd_id: u64) -> bool {
    fd_id & SYNTHETIC_FILE_FD_ID_BIT != 0
}

/// What kind of object the HANDLE refers to.  Determines which set of
/// handle-based hooks the entry is relevant to (file/dir → `Nt*` /
/// `*FileInformation*` / `*FileTime`; find-handle → `FindNextFileW` /
/// `FindClose`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandleKind {
    /// Regular file or directory opened via `CreateFileW` /
    /// `NtCreateFile` / `NtOpenFile` and forwarded through the daemon.
    File,
    /// Directory opened via `CreateFileW(FILE_FLAG_BACKUP_SEMANTICS)`
    /// (Win32) — handle-based directory I/O routes through the same
    /// `Nt*` family as file handles, so today this is treated
    /// identically to `File` by the hooks.  Kept separate for future
    /// telemetry / dispatch differentiation.
    Directory,
    /// Synthetic find-handle returned by `FindFirstFileExW` /
    /// `FindFirstFileW`.  These are NOT real OS HANDLEs — the shim
    /// fabricates them from a `Box<DirIterState>` raw pointer cast
    /// to `usize` — so `CloseHandle` won't see them (only `FindClose`
    /// will).
    FindHandle,
}

/// The kind to register a daemon-forwarded open under.  A directory is a
/// directory whether the caller said so (`FILE_DIRECTORY_FILE`) or not: the
/// daemon allocates a directory stream (`fd_id != 0`) exactly when the
/// object it opened is a directory, which is what `CreateFileW` with
/// `FILE_FLAG_BACKUP_SEMANTICS` on a directory produces.  Registering such
/// a handle as `File` sent `NtQueryDirectoryFile` on it — the route of
/// `GetFileInformationByHandleEx(FileIdBothDirectoryInfo)` and of every
/// enumerator that opens the directory first — to the kernel, which listed
/// the backstore copy instead of the session's view: no lower-layer
/// entries, and links as plain placeholders (Windows-Sandbox-Transparency
/// M3).
pub fn kind_for_daemon_open(directory_requested: bool, fd_id: u64) -> HandleKind {
    if directory_requested || fd_id != 0 {
        HandleKind::Directory
    } else {
        HandleKind::File
    }
}

/// This process's hold on a workspace open whose HANDLEs other processes
/// hold too: the daemon's id for the shared open and the key this process
/// names its hold by (`super::passed_handles`, "A delete belongs to the
/// open"). Once an open is shared its delete is the daemon's to complete,
/// at the last close in any process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SharedHold {
    /// The daemon's id for the shared open.
    pub share_id: u64,
    /// The key of this process's hold on it.
    pub key: u64,
}

/// Per-fd_id state.  Owned by `HandleMap.by_fd_id`; many HANDLEs may
/// redirect into the same `FdState` via `by_handle`.
#[derive(Debug)]
pub struct FdState {
    /// The original workspace path the caller used to open the
    /// handle.  Stored as `OsString` so it round-trips OS paths
    /// without UTF-8 lossiness.  Always in the "workspace absolute"
    /// form returned by `super::workspace_absolute()`.
    pub original_path: OsString,
    /// What the handle refers to.  See [`HandleKind`].
    pub kind: HandleKind,
    /// Daemon-side identifier (semantics depend on `kind`; see
    /// `HandleEntry::fd_id` docs).
    pub fd_id: u64,
    /// Number of HANDLEs that currently redirect into this FdState.
    /// `register` inserts the row with `refcount = 1`;
    /// `register_existing` (called from `DuplicateHandle`) increments;
    /// `unregister` decrements and removes the row when it hits zero.
    pub refcount: usize,
    /// Whether `Set...DeleteFile=1` has been observed for any HANDLE
    /// that redirects into this FdState.  Set by
    /// `set_pending_delete(true)`; cleared by `set_pending_delete(false)`
    /// (the NT "cancel pending delete" semantics).  At last-close,
    /// the close-site hook reads this flag and — if set — routes
    /// `Request::Unlink` before the kernel releases the HANDLE.
    pub pending_delete: bool,
    /// Directory entries fetched from the daemon that did NOT fit in
    /// the caller's last `NtQueryDirectoryFile(Ex)` buffer, held here
    /// so the caller's NEXT call can consume them.
    ///
    /// The daemon's `Request::DirRead` hands back the whole remaining
    /// listing in one response and advances its own cursor, so the
    /// shim is the only place the surplus can live.  Without this
    /// buffer the surplus was dropped on the floor and the caller saw
    /// a silently TRUNCATED directory — one entry for any
    /// `FindFirstFileW`/`FindNextFileW` caller, since `FindFirstFileW`
    /// sets `ReturnSingleEntry`.
    pub pending_dir_entries: Vec<PendingDirEntry>,
    /// Whether a `NtQueryDirectoryFile(Ex)` has been answered on the
    /// current scan of this directory stream. The query that starts a scan
    /// and finds nothing reports `STATUS_NO_SUCH_FILE`, a later one
    /// `STATUS_NO_MORE_FILES` (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntquerydirectoryfile>,
    /// "Return value"); a restarted scan starts again
    /// ([`HandleMap::begin_dir_query`], [`HandleMap::restart_dir_scan`]).
    pub dir_scan_started: bool,
    /// What the handle reports of the object it names that the object it
    /// is actually open on does not ([`OpenedObject`]): the reparse tag of a
    /// **link node itself** (opened with `FILE_FLAG_OPEN_REPARSE_POINT`; the
    /// handle's object is an empty backstore placeholder, so the
    /// handle-query hooks report it as the link, see `super::links`) and the
    /// identity of a workspace object, which its backstore copy does not
    /// report (see `super::file_identity`).  Recorded from the daemon's
    /// reply to the open ([`HandleMap::record_object`], from
    /// `super::hooks::record_forwarded_open`) and, for a handle another
    /// process passed to this one, from the announcement, which carries it
    /// whole (`super::passed_handles`) — so a field added to
    /// [`OpenedObject`] is reported by every holder of the handle.
    pub object: OpenedObject,
    /// Set once one of the open's HANDLEs has been passed to another
    /// process, or this open was passed to this one: this process's hold on
    /// the shared open. Its last close then ends the hold
    /// (`Request::ReleaseSharedOpen`) instead of completing the delete
    /// itself, and a delete disposition set or cancelled through it is the
    /// shared open's (`Request::SetSharedDelete`).
    pub share: Option<SharedHold>,
}

/// One buffered directory entry (see [`FdState::pending_dir_entries`]).
///
/// Mirrors the fields `nt_hooks`' formatter needs; kept here rather
/// than in `nt_hooks` so the handle map owns its own storage type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingDirEntry {
    /// UTF-16 encoded file name (no NUL terminator).
    pub name_utf16: Vec<u16>,
    /// Whether the entry is a directory.
    pub is_dir: bool,
    /// Entry length in bytes.
    pub len: u64,
    /// A link's `LINK_KIND_*` wire code, `0` for any other entry.
    pub link_kind: u8,
    /// The file index of the object the entry names (`DirEntry::file_index`).
    pub file_index: u64,
    /// The object's `FILE_ATTRIBUTE_*` bits (`DirEntry::attributes`).
    pub attributes: u32,
    /// What an open of the object reports of its size and times
    /// (`DirEntry::windows`).
    pub windows: Option<agentharborfs_proto::messages::WindowsMetadata>,
}

/// A read-only view of a `HandleEntry` reconstructed from the
/// HANDLE-side lookup.  Returned by `lookup`.  Callers that need to
/// mutate state (rename, fd_id-update for RestartScan, pending-delete
/// flag) go through `HandleMap`'s dedicated mutator methods.
#[derive(Clone, Debug)]
pub struct HandleEntry {
    /// The original workspace path the caller used to open the
    /// handle.  See [`FdState::original_path`].
    pub original_path: OsString,
    /// What the handle refers to.  See [`HandleKind`].
    pub kind: HandleKind,
    /// Daemon-side identifier the shim sends back to the daemon when
    /// routing handle-based operations.  Semantics depend on `kind`:
    ///   * `HandleKind::Directory` — the daemon's directory-stream
    ///     HandleId (the same id the daemon's `Request::DirRead`
    ///     consumes).  Set at registration to the `fd_id` field of
    ///     `Response::FdOpenWindows`.
    ///   * `HandleKind::FindHandle` — the daemon's dir-stream
    ///     HandleId returned by `Request::DirOpen` (used by
    ///     `FindFirst/NextFileW`).
    ///   * `HandleKind::File` — currently set to the daemon's
    ///     `fd_id` (zero in practice for file opens until the
    ///     daemon's `windows_fd_open` allocates one).
    pub fd_id: u64,
    /// See [`FdState::object`].
    pub object: OpenedObject,
    /// See [`FdState::pending_delete`].
    pub pending_delete: bool,
    /// See [`FdState::share`].
    pub share: Option<SharedHold>,
}

/// Result of `unregister(handle)`.  Reports whether this drop was the
/// last reference to the fd_id, and what the pending-delete state
/// was at last-close time.  Callers (close-site hooks) use this to
/// decide whether to issue `Request::Unlink` before `call_next!`.
#[derive(Debug, Clone)]
pub struct UnregisterResult {
    /// The daemon-side fd_id associated with the HANDLE.
    pub fd_id: u64,
    /// The original workspace path stored at registration time.
    pub original_path: OsString,
    /// What the HANDLE referred to.
    pub kind: HandleKind,
    /// `true` if this `unregister` dropped the refcount to zero (i.e.
    /// this was the LAST HANDLE pointing at the fd_id).  Only when
    /// this is `true` does the close-site need to inspect
    /// `pending_delete`.
    pub was_last: bool,
    /// The `pending_delete` flag captured at the moment of last-close.
    /// `true` means some caller did `Set...DeleteFile=1` on this fd_id
    /// (and did NOT subsequently cancel).  Only meaningful when
    /// `was_last` is `true` — at non-last close the file MUST NOT be
    /// deleted (other HANDLEs still hold it open).
    pub pending_delete: bool,
    /// This process's hold on the open, when it is shared with other
    /// processes ([`FdState::share`]): at the last close the hold ends and
    /// the daemon decides whether the delete is complete.
    pub share: Option<SharedHold>,
}

/// The map itself.  Thin wrapper around the two-level
/// `(by_handle, by_fd_id)` storage.
pub struct HandleMap {
    /// HANDLE → fd_id.  Multiple HANDLEs may map to the same fd_id
    /// (via `DuplicateHandle`).  A `RwLock` because every hook does
    /// a read-lookup before dispatch; writes are the rarer open /
    /// close / duplicate events.
    by_handle: RwLock<HashMap<usize, u64>>,
    /// fd_id → state.  `Arc<Mutex<FdState>>` because:
    ///   * `Arc` lets callers (e.g. concurrent `DuplicateHandle` and
    ///     `CloseHandle` racing on the same fd_id) hold a stable
    ///     pointer to the state while the outer `RwLock` is dropped.
    ///   * `Mutex<FdState>` serializes refcount mutations and the
    ///     compound check-and-act in the close site.
    by_fd_id: RwLock<HashMap<u64, Arc<Mutex<FdState>>>>,
}

impl HandleMap {
    fn new() -> Self {
        Self {
            by_handle: RwLock::new(HashMap::new()),
            by_fd_id: RwLock::new(HashMap::new()),
        }
    }

    /// Register a daemon-proxied HANDLE with its original workspace
    /// path, kind, and daemon-side `fd_id`.  If a HANDLE with the
    /// same numeric value was already registered against a DIFFERENT
    /// fd_id (Win32 occasionally re-issues HANDLE values from the
    /// kernel's handle-table free-list), the prior fd_id's refcount
    /// is decremented before the new mapping is installed — see
    /// invariant 4.
    ///
    /// The `fd_id` row is inserted with `refcount = 1` and
    /// `pending_delete = false`.  If a row with the same fd_id
    /// somehow already exists (it shouldn't for File / Directory
    /// kinds, since the daemon never reuses an fd_id for a different
    /// open), this falls back to incrementing the existing row's
    /// refcount — the same behaviour as `register_existing`.
    ///
    /// ## fd_id = 0 (file sentinel) special-casing
    ///
    /// The daemon returns `fd_id = 0` for every FILE open (only DIRECTORY
    /// opens allocate a real `HandleId` — see `windows_fd_open` in
    /// `crates/agentharborfs-daemon/src/daemon.rs`).  Using 0 as a real fd_id
    /// key in `by_fd_id` would COLLIDE across every concurrently-open
    /// file — `by_fd_id.get(&0)` would return the state of the first
    /// registered file, and every subsequent file open would silently
    /// alias into it (retaining the first file's `original_path`).
    ///
    /// Symptom (bench-nim `ah_git_init_fetch_checkout` HEAD branch,
    /// 2026-07-21): `git fetch` opened `.git/FETCH_HEAD` (registered
    /// with fd_id=0), the state row was created with
    /// `original_path=FETCH_HEAD`.  A subsequent open of
    /// `.git/shallow.lock` (also fd_id=0) hit the "Existing row" branch
    /// and got refcount=2 without updating `original_path`.  When git
    /// later ran `MoveFileEx(shallow.lock, shallow)` (which lowers to
    /// `NtSetInformationFile(FileRenameInformation)`), the shim looked
    /// up the handle, found `original_path=FETCH_HEAD`, and sent
    /// `Request::rename(FETCH_HEAD, shallow)` to the daemon — deleting
    /// FETCH_HEAD from the overlay and moving it to `shallow`.  The
    /// downstream `git checkout FETCH_HEAD` then failed with
    /// `pathspec 'FETCH_HEAD' did not match any file(s) known to git`.
    ///
    /// Fix: give every open the daemon passes `fd_id = 0` a fresh
    /// synthetic per-open key ([`synthesize_file_fd_id`]), so every file
    /// open has its own `by_fd_id` slot without any daemon protocol
    /// change.  Directory opens (fd_id != 0) preserve the existing
    /// aliasing semantics required by `DuplicateHandle`.
    pub fn register(&self, handle: HANDLE, original_path: OsString, kind: HandleKind, fd_id: u64) {
        let key = handle as usize;
        // For FILE opens the daemon returns fd_id = 0 (no daemon-side
        // dir stream); use a fresh synthetic key with bit 63 set so
        // files do not alias into one `by_fd_id` slot — neither two
        // open at once nor one opened at the value of a closed HANDLE
        // whose duplicate still holds its row — AND so the synthetic
        // key never collides with a real directory HandleId (which is
        // a small monotonic u64 from FsCore).  Every caller registers a
        // new open, so an entry already at the value is a stale one and
        // is released below (invariant 4).  See the doc comment above for
        // the FETCH_HEAD-over-shallow.lock aliasing regression this fixes.
        let effective_fd_id = if fd_id == 0 {
            synthesize_file_fd_id()
        } else {
            fd_id
        };

        // Step 1: install / replace the by_handle entry.  If the
        // HANDLE was previously mapped to a DIFFERENT fd_id,
        // decrement that fd_id's refcount so we don't leak a row.
        let prior_fd_id = {
            let mut by_handle =
                self.by_handle.write().expect("HandleMap by_handle RwLock poisoned");
            by_handle.insert(key, effective_fd_id)
        };
        if let Some(prev) = prior_fd_id {
            if prev != effective_fd_id {
                self.dec_refcount(prev);
            } else {
                // Same fd_id — caller is doing an "update path"-ish
                // re-register.  We already overwrote the by_handle
                // entry; the by_fd_id row stays as-is.  We need to
                // update the path / kind below (caller may have
                // changed them — e.g. the rename-update site).  But
                // we MUST NOT increment refcount, because the
                // by_handle entry was already pointing here.
                if let Some(state_arc) = self.lookup_state(effective_fd_id) {
                    let mut state = state_arc.lock().expect("FdState mutex poisoned");
                    state.original_path = original_path;
                    state.kind = kind;
                }
                return;
            }
        }

        // Step 2: install / increment the by_fd_id row.
        let mut by_fd_id = self.by_fd_id.write().expect("HandleMap by_fd_id RwLock poisoned");
        if let Some(state_arc) = by_fd_id.get(&effective_fd_id) {
            // Existing row (e.g. from a prior DuplicateHandle for the
            // same fd_id).  Increment refcount; the path / kind on
            // file-open are the same value the existing row already
            // holds (the daemon doesn't reuse fd_ids for directories,
            // and files get a synthetic per-handle key above).
            let mut state = state_arc.lock().expect("FdState mutex poisoned");
            state.refcount = state.refcount.saturating_add(1);
            return;
        }
        by_fd_id.insert(
            effective_fd_id,
            Arc::new(Mutex::new(FdState {
                original_path,
                kind,
                fd_id: effective_fd_id,
                refcount: 1,
                pending_delete: false,
                pending_dir_entries: Vec::new(),
                dir_scan_started: false,
                object: OpenedObject::default(),
                share: None,
            })),
        );
    }

    /// Record that `handle` names a link node itself, which reports
    /// `reparse_tag` (Windows-Sandbox-Transparency M2).  A no-op for an
    /// unregistered handle; returns whether it was registered.
    pub fn set_reparse_tag(&self, handle: HANDLE, reparse_tag: u32) -> bool {
        let Some(fd_id) = self.lookup_fd_id(handle) else {
            return false;
        };
        let Some(state_arc) = self.lookup_state(fd_id) else {
            return false;
        };
        state_arc.lock().expect("FdState mutex poisoned").object.reparse_tag = reparse_tag;
        true
    }

    /// The reparse tag recorded for `handle` ([`FdState::object`]); `0` for
    /// any handle that does not name a link itself.
    pub fn reparse_tag(&self, handle: HANDLE) -> u32 {
        self.object(handle).reparse_tag
    }

    /// Record what `handle` reports of the object it names
    /// ([`FdState::object`]), whole: what the daemon reported about the
    /// object an open of `handle` named (`super::hooks::record_forwarded_open`),
    /// or what the announcement of a handle another process passed to this
    /// one carries (`super::passed_handles::adopt_passed_handle`). A no-op
    /// for an unregistered handle; returns whether it was registered.
    pub fn record_object(&self, handle: HANDLE, object: OpenedObject) -> bool {
        let Some(fd_id) = self.lookup_fd_id(handle) else {
            return false;
        };
        let Some(state_arc) = self.lookup_state(fd_id) else {
            return false;
        };
        state_arc.lock().expect("FdState mutex poisoned").object = object;
        true
    }

    /// What `handle` reports of its object ([`FdState::object`]); all zero
    /// for a handle the shim did not open, or whose object is its own.
    pub fn object(&self, handle: HANDLE) -> OpenedObject {
        self.lookup(handle).map(|entry| entry.object).unwrap_or_default()
    }

    /// The file index recorded for `handle` ([`FdState::object`]); `0` for a
    /// handle whose own identity is its object's.
    pub fn file_index(&self, handle: HANDLE) -> u64 {
        self.object(handle).file_index
    }

    /// Record this process's hold on the shared open `handle` belongs to
    /// ([`FdState::share`]). A no-op for an unregistered handle; returns
    /// whether it was registered.
    pub fn set_share(&self, handle: HANDLE, share: SharedHold) -> bool {
        match self.lookup_fd_id(handle) {
            Some(fd_id) => self.set_share_for_fd_id(fd_id, share),
            None => false,
        }
    }

    /// [`Self::set_share`] for the open whose key is `fd_id`, which may be
    /// held by HANDLEs other than one just given up. Returns whether the
    /// open is still in the map.
    pub fn set_share_for_fd_id(&self, fd_id: u64, share: SharedHold) -> bool {
        let Some(state_arc) = self.lookup_state(fd_id) else {
            return false;
        };
        state_arc.lock().expect("FdState mutex poisoned").share = Some(share);
        true
    }

    /// Every registered HANDLE (find handles included — callers filter by
    /// kind), for passing the inheritable ones to a child
    /// (`super::passed_handles::announce_inherited_handles`).
    pub fn handles(&self) -> Vec<HANDLE> {
        let by_handle = self.by_handle.read().expect("HandleMap by_handle RwLock poisoned");
        by_handle.keys().map(|&key| key as HANDLE).collect()
    }

    /// Take (and clear) the directory entries buffered for `fd_id` by a
    /// previous partial `NtQueryDirectoryFile(Ex)` fill.  Returns an
    /// empty vec when nothing is buffered or the fd_id is unknown.
    pub fn take_pending_dir_entries(&self, fd_id: u64) -> Vec<PendingDirEntry> {
        match self.lookup_state(fd_id) {
            Some(state_arc) => {
                let mut state = state_arc.lock().expect("FdState mutex poisoned");
                std::mem::take(&mut state.pending_dir_entries)
            }
            None => Vec::new(),
        }
    }

    /// Buffer directory entries that did not fit in the caller's
    /// buffer so the next call can serve them.  Replaces whatever was
    /// buffered before (the caller has just taken it).
    ///
    /// Passing an EMPTY vec therefore *clears* the surplus.  That is the
    /// documented way to discard a stale tail, which
    /// `NtQueryDirectoryFile(RestartScan = TRUE)` must do — a restarted
    /// scan starts at the first entry of the directory and must not
    /// replay the end of the scan it abandoned.
    ///
    /// A no-op when `fd_id` is not tracked: a handle the shim never
    /// registered has no enumeration to resume.
    pub fn set_pending_dir_entries(&self, fd_id: u64, entries: Vec<PendingDirEntry>) {
        if let Some(state_arc) = self.lookup_state(fd_id) {
            let mut state = state_arc.lock().expect("FdState mutex poisoned");
            state.pending_dir_entries = entries;
        }
    }

    /// Note a directory query answered on `fd_id`'s stream, and say whether
    /// it is the one that starts the scan ([`FdState::dir_scan_started`]).
    /// `false` for an untracked `fd_id`.
    pub fn begin_dir_query(&self, fd_id: u64) -> bool {
        self.lookup_state(fd_id).is_some_and(|state_arc| {
            let mut state = state_arc.lock().expect("FdState mutex poisoned");
            !std::mem::replace(&mut state.dir_scan_started, true)
        })
    }

    /// Start `fd_id`'s scan again (`RestartScan`): its next query is the
    /// first of a scan, and nothing buffered from the abandoned one is
    /// served.
    pub fn restart_dir_scan(&self, fd_id: u64) {
        if let Some(state_arc) = self.lookup_state(fd_id) {
            let mut state = state_arc.lock().expect("FdState mutex poisoned");
            state.dir_scan_started = false;
            state.pending_dir_entries.clear();
        }
    }

    /// Register a NEW HANDLE for an EXISTING fd_id (the
    /// `DuplicateHandle` case).  Increments the FdState's refcount;
    /// does NOT touch path / kind / pending_delete (the original
    /// open's values are preserved).  Returns `true` if the fd_id
    /// was known (refcount was incremented), `false` if it wasn't
    /// (the caller should pass through without further bookkeeping
    /// — see the `NtDuplicateObject` hook's cross-process branch).
    pub fn register_existing(&self, handle: HANDLE, fd_id: u64) -> bool {
        let by_fd_id = self.by_fd_id.read().expect("HandleMap by_fd_id RwLock poisoned");
        let state_arc = match by_fd_id.get(&fd_id) {
            Some(arc) => Arc::clone(arc),
            None => return false,
        };
        drop(by_fd_id);

        // Install the by_handle entry.  If the HANDLE value
        // previously pointed at a DIFFERENT fd_id (HANDLE re-use
        // after close — extremely rare for a HANDLE the kernel just
        // returned from DuplicateHandle, but defensive), drop the
        // prior fd_id's refcount.
        let prior = {
            let mut by_handle =
                self.by_handle.write().expect("HandleMap by_handle RwLock poisoned");
            by_handle.insert(handle as usize, fd_id)
        };
        if let Some(prev) = prior {
            if prev != fd_id {
                self.dec_refcount(prev);
            } else {
                // Same fd_id already mapped — caller asked us to
                // duplicate-into a slot that already exists.  The
                // refcount should NOT double-increment.
                return true;
            }
        }

        let mut state = state_arc.lock().expect("FdState mutex poisoned");
        state.refcount = state.refcount.saturating_add(1);
        true
    }

    /// Look up a HANDLE.  Returns `None` if the handle was not
    /// registered by the shim — the caller should then `call_next!`
    /// to the real OS API.
    pub fn lookup(&self, handle: HANDLE) -> Option<HandleEntry> {
        let fd_id = self.lookup_fd_id(handle)?;
        let state_arc = self.lookup_state(fd_id)?;
        let state = state_arc.lock().expect("FdState mutex poisoned");
        Some(HandleEntry {
            original_path: state.original_path.clone(),
            kind: state.kind,
            fd_id: state.fd_id,
            object: state.object,
            pending_delete: state.pending_delete,
            share: state.share,
        })
    }

    /// Look up the daemon-side fd_id for a HANDLE.  Cheaper than
    /// `lookup` because it skips the FdState mutex.  Used by the
    /// `NtDuplicateObject` hook.
    pub fn lookup_fd_id(&self, handle: HANDLE) -> Option<u64> {
        let by_handle = self.by_handle.read().expect("HandleMap by_handle RwLock poisoned");
        by_handle.get(&(handle as usize)).copied()
    }

    fn lookup_state(&self, fd_id: u64) -> Option<Arc<Mutex<FdState>>> {
        let by_fd_id = self.by_fd_id.read().expect("HandleMap by_fd_id RwLock poisoned");
        by_fd_id.get(&fd_id).map(Arc::clone)
    }

    /// Drain a HANDLE on close.  Returns `Some(UnregisterResult)`
    /// describing whether this drop was the last reference to the
    /// fd_id (`was_last`), and the pending-delete state captured
    /// at the moment of last-close.  Returns `None` if the HANDLE
    /// wasn't in the map (the normal case for non-daemon handles).
    ///
    /// **Lock ordering / atomicity**.  Holds the `by_fd_id` WRITE
    /// lock across the refcount decrement and the `was_last`
    /// determination, so a concurrent `register_existing` (called
    /// from `DuplicateHandle`) cannot increment the refcount
    /// between our "is this the last?" check and the caller's
    /// `Request::Unlink` dispatch.  See the M3.9 milestone block
    /// for the race-condition analysis.
    pub fn unregister(&self, handle: HANDLE) -> Option<UnregisterResult> {
        let key = handle as usize;

        // Step 1: remove the by_handle entry.  If the HANDLE wasn't
        // there, this is a non-daemon handle and the close-site hook
        // should just call_next!.
        let fd_id = {
            let mut by_handle =
                self.by_handle.write().expect("HandleMap by_handle RwLock poisoned");
            by_handle.remove(&key)?
        };

        // Step 2: decrement the by_fd_id row's refcount under the
        // by_fd_id WRITE lock so that a concurrent
        // `register_existing` for the same fd_id cannot interleave
        // between our refcount-read and the row-removal.
        let mut by_fd_id = self.by_fd_id.write().expect("HandleMap by_fd_id RwLock poisoned");
        let state_arc = by_fd_id.get(&fd_id).map(Arc::clone);
        let Some(state_arc) = state_arc else {
            // The by_handle entry pointed at an fd_id that's no
            // longer in by_fd_id.  Shouldn't happen — a row only
            // disappears from by_fd_id when its refcount hits zero,
            // which requires the by_handle removal — but be
            // defensive.
            return None;
        };
        let (snapshot, drop_row) = {
            let mut state = state_arc.lock().expect("FdState mutex poisoned");
            state.refcount = state.refcount.saturating_sub(1);
            let was_last = state.refcount == 0;
            let snap = UnregisterResult {
                fd_id: state.fd_id,
                original_path: state.original_path.clone(),
                kind: state.kind,
                was_last,
                pending_delete: state.pending_delete,
                share: state.share,
            };
            (snap, was_last)
        };
        if drop_row {
            by_fd_id.remove(&fd_id);
        }
        Some(snapshot)
    }

    /// Set or clear the `pending_delete` flag on the FdState the
    /// HANDLE points at.  Used by the `Set...DeleteFile` dispatch
    /// in the disposition hooks: `flag = true` for the
    /// `FileDispositionInformation(DeleteFile=1)` case, `flag = false`
    /// for the NT "cancel pending delete" case.  Returns `false` if
    /// the HANDLE isn't registered (the caller should already have
    /// gated on `lookup` returning `Some`, but this is defensive).
    /// The `pending_delete` flag of the FdState the HANDLE points at;
    /// `None` for an unregistered handle.
    pub fn pending_delete(&self, handle: HANDLE) -> Option<bool> {
        let fd_id = self.lookup_fd_id(handle)?;
        let state_arc = self.lookup_state(fd_id)?;
        let state = state_arc.lock().expect("FdState mutex poisoned");
        Some(state.pending_delete)
    }

    pub fn set_pending_delete(&self, handle: HANDLE, flag: bool) -> bool {
        let Some(fd_id) = self.lookup_fd_id(handle) else {
            return false;
        };
        let Some(state_arc) = self.lookup_state(fd_id) else {
            return false;
        };
        let mut state = state_arc.lock().expect("FdState mutex poisoned");
        state.pending_delete = flag;
        true
    }

    /// Update the `original_path` stored against a HANDLE's fd_id
    /// without touching refcount / pending_delete / kind.  Used by
    /// the rename hooks (`SetFileInformationByHandle(FileRenameInfo)`,
    /// `NtSetInformationFile(FileRenameInformation)`).  Returns
    /// `false` if the HANDLE isn't registered.
    pub fn update_path(&self, handle: HANDLE, new_path: OsString) -> bool {
        let Some(fd_id) = self.lookup_fd_id(handle) else {
            return false;
        };
        let Some(state_arc) = self.lookup_state(fd_id) else {
            return false;
        };
        let mut state = state_arc.lock().expect("FdState mutex poisoned");
        state.original_path = new_path;
        true
    }

    /// Replace the daemon-side `fd_id` associated with a HANDLE
    /// without changing the refcount on the OLD fd_id's row.  This
    /// is the close-and-reopen-the-daemon-dir-stream case used by
    /// `NtQueryDirectoryFile(RestartScan=TRUE)`: the daemon closes
    /// the old stream and opens a new one, so the HANDLE now points
    /// at the new fd_id.  The new row is created with `refcount = 1`
    /// (this HANDLE), and the old fd_id's row is removed iff its
    /// refcount drops to zero.  Returns `false` if the HANDLE
    /// isn't registered.
    pub fn update_fd_id(&self, handle: HANDLE, new_fd_id: u64) -> bool {
        let key = handle as usize;
        let old_fd_id = {
            let mut by_handle =
                self.by_handle.write().expect("HandleMap by_handle RwLock poisoned");
            match by_handle.insert(key, new_fd_id) {
                Some(id) => id,
                None => {
                    // Wasn't registered — restore the missing entry?
                    // Defensive: just remove the insertion and bail.
                    by_handle.remove(&key);
                    return false;
                }
            }
        };
        if old_fd_id == new_fd_id {
            return true;
        }

        // Capture path / kind / pending_delete from the OLD row,
        // then create / increment the NEW row, then decrement the
        // OLD row.  Lock ordering: take by_fd_id WRITE for the
        // duration so the old row can't disappear concurrently.
        let mut by_fd_id = self.by_fd_id.write().expect("HandleMap by_fd_id RwLock poisoned");
        let old_arc = match by_fd_id.get(&old_fd_id) {
            Some(arc) => Arc::clone(arc),
            None => return false,
        };
        let (path, kind, pending_delete, object, share) = {
            let mut state = old_arc.lock().expect("FdState mutex poisoned");
            let snapshot = (
                state.original_path.clone(),
                state.kind,
                state.pending_delete,
                state.object,
                state.share,
            );
            state.refcount = state.refcount.saturating_sub(1);
            snapshot
        };
        let old_dropped = {
            let state = old_arc.lock().expect("FdState mutex poisoned");
            state.refcount == 0
        };
        if old_dropped {
            by_fd_id.remove(&old_fd_id);
        }

        // Install the NEW row (or increment if already present).
        if let Some(arc) = by_fd_id.get(&new_fd_id) {
            let mut state = arc.lock().expect("FdState mutex poisoned");
            state.refcount = state.refcount.saturating_add(1);
            // Carry forward pending_delete if either side has it
            // set — defensive (the daemon's restart-scan path
            // shouldn't normally have either side flagged).
            if pending_delete {
                state.pending_delete = true;
            }
            if state.share.is_none() {
                state.share = share;
            }
            // A fd_id swap only happens on RestartScan, which by
            // definition abandons the previous enumeration position —
            // any buffered surplus from the old scan is stale.
            state.pending_dir_entries.clear();
        } else {
            by_fd_id.insert(
                new_fd_id,
                Arc::new(Mutex::new(FdState {
                    original_path: path,
                    kind,
                    fd_id: new_fd_id,
                    refcount: 1,
                    pending_delete,
                    pending_dir_entries: Vec::new(),
                    dir_scan_started: false,
                    // The handle still names the same object: a restarted
                    // scan changes the daemon's stream, not the directory.
                    object,
                    share,
                })),
            );
        }
        true
    }

    /// Internal: decrement a fd_id's refcount and drop the row if it
    /// hits zero.  Used by `register` / `register_existing` when the
    /// `by_handle` slot was previously pointing at a different
    /// fd_id.  Does NOT touch `by_handle`.
    fn dec_refcount(&self, fd_id: u64) {
        let mut by_fd_id = self.by_fd_id.write().expect("HandleMap by_fd_id RwLock poisoned");
        if let Some(state_arc) = by_fd_id.get(&fd_id).map(Arc::clone) {
            let drop_row = {
                let mut state = state_arc.lock().expect("FdState mutex poisoned");
                state.refcount = state.refcount.saturating_sub(1);
                state.refcount == 0
            };
            if drop_row {
                by_fd_id.remove(&fd_id);
            }
        }
    }

    /// Returns the number of currently-registered HANDLEs.  Used by
    /// tests; the production path never inspects this.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        let guard = self.by_handle.read().expect("HandleMap by_handle RwLock poisoned");
        guard.len()
    }

    /// Test helper: `true` iff no HANDLEs are currently registered.
    /// Paired with [`len`] to satisfy `clippy::len_without_is_empty`.
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the number of distinct fd_ids currently tracked.
    /// Used by tests to verify refcount behaviour.
    #[cfg(test)]
    pub fn fd_id_count(&self) -> usize {
        let guard = self.by_fd_id.read().expect("HandleMap by_fd_id RwLock poisoned");
        guard.len()
    }

    /// Returns the refcount of an fd_id, or `None` if it isn't
    /// tracked.  Used by tests.
    #[cfg(test)]
    pub fn refcount_of(&self, fd_id: u64) -> Option<usize> {
        let by_fd_id = self.by_fd_id.read().expect("HandleMap by_fd_id RwLock poisoned");
        by_fd_id
            .get(&fd_id)
            .map(|arc| arc.lock().expect("FdState mutex poisoned").refcount)
    }
}

/// Global singleton.  Lazily-initialised so the type composes cleanly
/// with the rest of the shim's `OnceCell`-style global state.
static GLOBAL: OnceLock<HandleMap> = OnceLock::new();

/// Get a reference to the process-wide HANDLE-tracking map.
pub fn get() -> &'static HandleMap {
    GLOBAL.get_or_init(HandleMap::new)
}

// ─── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc as StdArc;

    #[test]
    fn a_daemon_directory_stream_makes_a_directory_handle() {
        assert_eq!(kind_for_daemon_open(false, 0), HandleKind::File);
        assert_eq!(kind_for_daemon_open(true, 0), HandleKind::Directory);
        // `CreateFileW(FILE_FLAG_BACKUP_SEMANTICS)` on a directory: no
        // FILE_DIRECTORY_FILE, but the daemon opened a directory stream.
        assert_eq!(kind_for_daemon_open(false, 7), HandleKind::Directory);
    }
    use std::thread;

    /// Helper: turn an arbitrary usize into a HANDLE-typed value
    /// without going through the real Windows handle-table.  Tests
    /// never dereference these — they're opaque tokens.
    fn fake_handle(n: usize) -> HANDLE {
        n as HANDLE
    }

    #[test]
    fn handles_lists_every_registered_handle_and_record_object_records_what_it_reports() {
        let map = HandleMap::new();
        let (a, b) = (fake_handle(0x51), fake_handle(0x52));
        map.register(a, OsString::from("C:/ws/a"), HandleKind::File, 0);
        map.register(b, OsString::from("C:/ws/b"), HandleKind::Directory, 9);
        let mut handles: Vec<usize> = map.handles().into_iter().map(|h| h as usize).collect();
        handles.sort_unstable();
        assert_eq!(handles, vec![0x51, 0x52]);
        let object = OpenedObject {
            file_index: 0x6000_0000_0000_0051,
            reparse_tag: 0xA000_0003,
        };
        assert!(map.record_object(a, object));
        assert_eq!(map.object(a), object);
        assert_eq!(map.file_index(a), 0x6000_0000_0000_0051);
        assert_eq!(map.reparse_tag(a), 0xA000_0003);
        assert_eq!(map.object(b), OpenedObject::default());
        assert!(
            !map.record_object(fake_handle(0x53), object),
            "an unregistered handle"
        );
        assert_eq!(map.object(fake_handle(0x53)), OpenedObject::default());
        map.unregister(a);
        assert_eq!(map.handles().len(), 1);
    }

    /// A file opened at the value of a closed HANDLE whose duplicate is
    /// still open is its own file: it does not join the duplicate's row
    /// (`drive_alias_probe handoff-move`, case `RU`).  With the synthetic
    /// key made from the HANDLE value it did, and reported the other
    /// file's path.
    #[test]
    fn a_file_opened_at_a_closed_duplicates_value_is_its_own_file() {
        let map = HandleMap::new();
        let (first, copy) = (fake_handle(0x61), fake_handle(0x62));
        map.register(
            first,
            OsString::from("C:/ws/reuse1.txt"),
            HandleKind::File,
            0,
        );
        let one = map.lookup_fd_id(first).expect("registered");
        assert!(map.register_existing(copy, one));
        let closed = map.unregister(first).expect("registered");
        assert!(!closed.was_last, "the duplicate still holds reuse1.txt");

        // The kernel hands the closed value to the next open.
        map.register(
            first,
            OsString::from("C:/ws/reuse2.txt"),
            HandleKind::File,
            0,
        );
        let two = map.lookup_fd_id(first).expect("registered");
        assert_ne!(two, one, "a new open gets a new key");
        assert!(is_synthetic_fd_id(two));
        assert_eq!(
            map.lookup(first).expect("registered").original_path,
            OsString::from("C:/ws/reuse2.txt")
        );
        assert_eq!(
            map.lookup(copy).expect("registered").original_path,
            OsString::from("C:/ws/reuse1.txt")
        );
        assert_eq!(map.refcount_of(one), Some(1));
        assert_eq!(map.refcount_of(two), Some(1));
        // An open registered over a stale entry at its value releases it.
        map.register(
            first,
            OsString::from("C:/ws/reuse3.txt"),
            HandleKind::File,
            0,
        );
        assert_eq!(map.refcount_of(two), None);
        assert_eq!(map.fd_id_count(), 2);
    }

    #[test]
    fn register_lookup_roundtrip() {
        let map = HandleMap::new();
        let h = fake_handle(0x1234);
        map.register(
            h,
            OsString::from("C:/ws/foo.txt"),
            HandleKind::File,
            0xDEADBEEF,
        );
        let entry = map.lookup(h).expect("registered handle should be found");
        assert_eq!(entry.original_path, OsString::from("C:/ws/foo.txt"));
        assert_eq!(entry.kind, HandleKind::File);
        assert_eq!(entry.fd_id, 0xDEADBEEF);
    }

    #[test]
    fn lookup_unregistered_returns_none() {
        let map = HandleMap::new();
        assert!(map.lookup(fake_handle(0x5678)).is_none());
    }

    #[test]
    fn unregister_returns_prior_entry() {
        let map = HandleMap::new();
        let h = fake_handle(0xABCD);
        map.register(h, OsString::from("C:/ws/x"), HandleKind::Directory, 42);
        let removed = map.unregister(h).expect("unregister should return entry");
        assert_eq!(removed.original_path, OsString::from("C:/ws/x"));
        assert_eq!(removed.kind, HandleKind::Directory);
        assert_eq!(removed.fd_id, 42);
        assert!(removed.was_last);
        assert!(!removed.pending_delete);
        // Subsequent lookup is None — entry was drained.
        assert!(map.lookup(h).is_none());
    }

    #[test]
    fn unregister_unknown_is_noop_returns_none() {
        let map = HandleMap::new();
        assert!(map.unregister(fake_handle(0xDEAD)).is_none());
    }

    #[test]
    fn register_twice_same_fd_id_updates_path_keeps_refcount() {
        // Invariant 4 / rename-update use case: re-registering the
        // SAME (HANDLE, fd_id) updates path / kind without
        // double-incrementing refcount.
        let map = HandleMap::new();
        let h = fake_handle(0x9999);
        map.register(
            h,
            OsString::from("C:/ws/first.txt"),
            HandleKind::File,
            0xAAAA,
        );
        assert_eq!(map.refcount_of(0xAAAA), Some(1));
        map.register(
            h,
            OsString::from("C:/ws/second.txt"),
            HandleKind::Directory,
            0xAAAA,
        );
        // Refcount unchanged.
        assert_eq!(map.refcount_of(0xAAAA), Some(1));
        let entry = map.lookup(h).expect("handle should still be present");
        assert_eq!(entry.original_path, OsString::from("C:/ws/second.txt"));
        assert_eq!(entry.kind, HandleKind::Directory);
        assert_eq!(entry.fd_id, 0xAAAA);
    }

    #[test]
    fn register_twice_different_fd_id_drops_prior_row() {
        // Win32 occasionally re-issues a HANDLE value after a close
        // — when that happens, the new fd_id is different from the
        // prior fd_id and the prior fd_id's refcount must go away
        // so we don't leak.
        let map = HandleMap::new();
        let h = fake_handle(0xCAFE);
        map.register(h, OsString::from("/a"), HandleKind::File, 1);
        assert_eq!(map.fd_id_count(), 1);
        assert_eq!(map.refcount_of(1), Some(1));

        map.register(h, OsString::from("/b"), HandleKind::File, 2);
        // Old fd_id row is gone, new fd_id row is in.
        assert_eq!(map.refcount_of(1), None);
        assert_eq!(map.refcount_of(2), Some(1));
        assert_eq!(map.fd_id_count(), 1);
    }

    #[test]
    fn register_existing_increments_refcount_for_same_fd_id() {
        // DuplicateHandle case: same fd_id, two HANDLEs.
        let map = HandleMap::new();
        let h_a = fake_handle(0x1);
        let h_b = fake_handle(0x2);
        map.register(h_a, OsString::from("/x"), HandleKind::File, 100);
        assert_eq!(map.refcount_of(100), Some(1));

        let ok = map.register_existing(h_b, 100);
        assert!(ok);
        assert_eq!(map.refcount_of(100), Some(2));

        // Both HANDLEs resolve to the same fd_id / path.
        let a = map.lookup(h_a).unwrap();
        let b = map.lookup(h_b).unwrap();
        assert_eq!(a.fd_id, b.fd_id);
        assert_eq!(a.original_path, b.original_path);
    }

    #[test]
    fn register_existing_returns_false_for_unknown_fd_id() {
        // Cross-process DuplicateHandle: the source HANDLE wasn't
        // in our map → register_existing has nothing to attach to.
        let map = HandleMap::new();
        let h = fake_handle(0x1);
        assert!(!map.register_existing(h, 999));
        assert!(map.lookup(h).is_none());
    }

    #[test]
    fn unregister_decrements_refcount_returns_was_last_false_when_more_remain() {
        let map = HandleMap::new();
        let h_a = fake_handle(0x1);
        let h_b = fake_handle(0x2);
        map.register(h_a, OsString::from("/x"), HandleKind::File, 7);
        assert!(map.register_existing(h_b, 7));
        assert_eq!(map.refcount_of(7), Some(2));

        let r = map.unregister(h_a).expect("h_a was registered");
        assert!(!r.was_last, "h_b still holds the fd_id");
        assert_eq!(r.fd_id, 7);
        assert_eq!(map.refcount_of(7), Some(1));
        // h_b still resolves.
        assert!(map.lookup(h_b).is_some());
    }

    #[test]
    fn unregister_returns_was_last_true_when_last() {
        let map = HandleMap::new();
        let h_a = fake_handle(0x1);
        let h_b = fake_handle(0x2);
        map.register(h_a, OsString::from("/y"), HandleKind::File, 8);
        map.register_existing(h_b, 8);
        let _ = map.unregister(h_a);
        let r = map.unregister(h_b).expect("h_b should drop last");
        assert!(r.was_last);
        assert_eq!(map.refcount_of(8), None);
    }

    #[test]
    fn unregister_returns_pending_delete_state() {
        // Set pending_delete then close: the UnregisterResult must
        // carry the flag so the close-site hook can issue
        // Request::Unlink before call_next!.
        let map = HandleMap::new();
        let h = fake_handle(0x1);
        map.register(h, OsString::from("/z"), HandleKind::File, 9);
        assert!(map.set_pending_delete(h, true));
        let r = map.unregister(h).expect("registered");
        assert!(r.was_last);
        assert!(r.pending_delete);
    }

    #[test]
    fn set_pending_delete_updates_fdstate() {
        let map = HandleMap::new();
        let h = fake_handle(0x1);
        map.register(h, OsString::from("/p"), HandleKind::File, 10);
        assert!(map.set_pending_delete(h, true));
        // Open a second HANDLE on the same fd_id — it should ALSO
        // observe pending_delete (state lives per-fd_id, not
        // per-HANDLE).
        let h2 = fake_handle(0x2);
        map.register_existing(h2, 10);
        let r = map.unregister(h).unwrap();
        assert!(!r.was_last);
        assert!(r.pending_delete);
        let r2 = map.unregister(h2).unwrap();
        assert!(r2.was_last);
        assert!(r2.pending_delete);
    }

    #[test]
    fn set_pending_delete_then_cancel_clears() {
        let map = HandleMap::new();
        let h = fake_handle(0x1);
        map.register(h, OsString::from("/q"), HandleKind::File, 11);
        assert!(map.set_pending_delete(h, true));
        assert!(map.set_pending_delete(h, false));
        let r = map.unregister(h).unwrap();
        assert!(r.was_last);
        assert!(!r.pending_delete, "cancel should clear pending_delete");
    }

    #[test]
    fn register_then_unregister_then_unregister_idempotent() {
        // Second unregister of an already-removed HANDLE returns
        // None and is otherwise a no-op (invariant 5).
        let map = HandleMap::new();
        let h = fake_handle(0x1);
        map.register(h, OsString::from("/r"), HandleKind::File, 12);
        assert!(map.unregister(h).is_some());
        assert!(map.unregister(h).is_none());
    }

    #[test]
    fn update_path_changes_path_without_touching_refcount() {
        // The rename-update use case.
        let map = HandleMap::new();
        let h_a = fake_handle(0x1);
        let h_b = fake_handle(0x2);
        map.register(h_a, OsString::from("/old"), HandleKind::File, 13);
        map.register_existing(h_b, 13);
        assert_eq!(map.refcount_of(13), Some(2));

        assert!(map.update_path(h_a, OsString::from("/new")));
        assert_eq!(map.refcount_of(13), Some(2));
        // Both HANDLEs see the new path (per-fd_id state).
        assert_eq!(
            map.lookup(h_a).unwrap().original_path,
            OsString::from("/new")
        );
        assert_eq!(
            map.lookup(h_b).unwrap().original_path,
            OsString::from("/new")
        );
    }

    #[test]
    fn update_fd_id_swaps_to_new_fd_id() {
        let map = HandleMap::new();
        let h = fake_handle(0x1);
        map.register(h, OsString::from("/d"), HandleKind::Directory, 100);
        assert!(map.update_fd_id(h, 200));
        // Old fd_id row removed (refcount hit 0), new fd_id row in.
        assert_eq!(map.refcount_of(100), None);
        assert_eq!(map.refcount_of(200), Some(1));
        // Lookup still works, now pointing at 200.
        assert_eq!(map.lookup(h).unwrap().fd_id, 200);
    }

    #[test]
    fn open_n_close_n_leaves_map_empty() {
        // Invariant 3.
        let map = HandleMap::new();
        let count = 32usize;
        for i in 0..count {
            map.register(
                fake_handle(0x1_0000 + i),
                OsString::from(format!("C:/ws/file_{i}")),
                HandleKind::File,
                0xDEAD_0000 + i as u64,
            );
        }
        assert_eq!(map.len(), count);
        assert_eq!(map.fd_id_count(), count);
        for i in 0..count {
            let removed = map.unregister(fake_handle(0x1_0000 + i));
            assert!(
                removed.is_some(),
                "registered handle should unregister cleanly"
            );
            assert!(removed.unwrap().was_last);
        }
        assert_eq!(map.len(), 0, "all registered handles should drain");
        assert_eq!(map.fd_id_count(), 0, "all fd_ids should drain");
    }

    #[test]
    fn cross_handle_pending_delete_fires_on_last_close() {
        // The integration-shaped unit test: open H1, dup to H2,
        // set delete via H1, close H1 (not last — pending_delete
        // observable but was_last false), close H2 (last — both
        // was_last AND pending_delete true).  Matches the
        // deferred-delete-on-close NT semantics.
        let map = HandleMap::new();
        let h1 = fake_handle(0x1);
        let h2 = fake_handle(0x2);
        map.register(h1, OsString::from("/c"), HandleKind::File, 17);
        assert!(map.register_existing(h2, 17));
        assert!(map.set_pending_delete(h1, true));

        let r1 = map.unregister(h1).unwrap();
        assert!(!r1.was_last);
        assert!(r1.pending_delete);
        // file must NOT be deleted yet — close-site logic uses
        // `was_last && pending_delete` to gate Request::Unlink.

        let r2 = map.unregister(h2).unwrap();
        assert!(r2.was_last);
        assert!(r2.pending_delete);
        // NOW the close-site issues Request::Unlink.
    }

    #[test]
    fn concurrent_register_lookup_does_not_deadlock() {
        // Concurrency smoke-test: many writers + many readers
        // racing against the same locks.
        let map = StdArc::new(HandleMap::new());
        let writer_count = 8;
        let lookup_count = 8;
        let ops_per_thread = 256;

        let mut handles = Vec::new();

        for tid in 0..writer_count {
            let m = StdArc::clone(&map);
            handles.push(thread::spawn(move || {
                for i in 0..ops_per_thread {
                    let h = fake_handle((tid * ops_per_thread) + i + 1);
                    m.register(
                        h,
                        OsString::from(format!("C:/ws/w_{tid}_{i}")),
                        HandleKind::File,
                        ((tid * ops_per_thread) + i + 1) as u64,
                    );
                }
            }));
        }

        for _ in 0..lookup_count {
            let m = StdArc::clone(&map);
            handles.push(thread::spawn(move || {
                for _ in 0..ops_per_thread {
                    let _ = m.lookup(fake_handle(1));
                    let _ = m.lookup(fake_handle(100));
                    let _ = m.lookup(fake_handle(1000));
                }
            }));
        }

        for h in handles {
            h.join().expect("thread panicked");
        }
        assert_eq!(map.len(), writer_count * ops_per_thread);
    }

    #[test]
    fn concurrent_dup_and_close_no_deadlock_and_no_underflow() {
        // Stress the M3.9 race window: many threads racing
        // register_existing (DuplicateHandle) against unregister
        // (CloseHandle) for the same fd_id.  Final state must be
        // self-consistent (refcount in by_fd_id matches the number
        // of HANDLEs in by_handle for that fd_id).
        let map = StdArc::new(HandleMap::new());
        let h0 = fake_handle(0xFFFF_0000);
        map.register(h0, OsString::from("/race"), HandleKind::File, 0xABCD);

        let dup_threads = 4;
        let close_threads = 4;
        let dups_per_thread = 64usize;
        let mut handles = Vec::new();

        // Pre-create dup_threads * dups_per_thread HANDLEs that
        // each thread will then close.  Avoid handle-value
        // collisions across threads.
        let mut all_dups: Vec<usize> = Vec::new();
        for tid in 0..dup_threads {
            for j in 0..dups_per_thread {
                all_dups.push(0x10_0000 + tid * dups_per_thread + j);
            }
        }
        let all_dups_arc = StdArc::new(all_dups);

        // dup_threads register their slice of HANDLEs via register_existing.
        for tid in 0..dup_threads {
            let m = StdArc::clone(&map);
            let dups = StdArc::clone(&all_dups_arc);
            handles.push(thread::spawn(move || {
                let start = tid * dups_per_thread;
                let end = start + dups_per_thread;
                for slot in &dups[start..end] {
                    let h = fake_handle(*slot);
                    assert!(m.register_existing(h, 0xABCD));
                }
            }));
        }
        for h in handles.drain(..) {
            h.join().unwrap();
        }

        // Now close_threads each close a slice of the same HANDLEs.
        for tid in 0..close_threads {
            let m = StdArc::clone(&map);
            let dups = StdArc::clone(&all_dups_arc);
            handles.push(thread::spawn(move || {
                // Each thread closes the slice it would have produced.
                let start = tid * dups_per_thread;
                let end = start + dups_per_thread;
                for slot in &dups[start..end] {
                    let _ = m.unregister(fake_handle(*slot));
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        // After all dups closed, only the original h0 remains.
        assert_eq!(map.refcount_of(0xABCD), Some(1));
        let r = map.unregister(h0).unwrap();
        assert!(r.was_last);
        assert_eq!(map.fd_id_count(), 0);
    }

    /// The surplus-entry buffer must round-trip per fd_id, be consumed
    /// exactly once, and never leak across handles.  This is what makes
    /// a `FindFirstFileW` / `FindNextFileW` walk over a workspace
    /// directory see every entry instead of only the first one.
    #[test]
    fn the_first_directory_query_of_a_scan_is_told_from_the_later_ones() {
        let map = HandleMap::new();
        map.register(
            fake_handle(0x2100),
            OsString::from("C:/ws/d"),
            HandleKind::Directory,
            9,
        );
        assert!(map.begin_dir_query(9), "the first query starts the scan");
        assert!(!map.begin_dir_query(9), "a second one continues it");
        map.restart_dir_scan(9);
        assert!(map.begin_dir_query(9), "a restarted scan starts again");
        assert!(!map.begin_dir_query(42), "an untracked stream has no scan");
    }

    #[test]
    fn pending_dir_entries_round_trip_and_drain_once() {
        let map = HandleMap::new();
        let dir = fake_handle(0x2000);
        let other = fake_handle(0x2001);
        map.register(dir, OsString::from("C:/ws/bin"), HandleKind::Directory, 7);
        map.register(other, OsString::from("C:/ws/lib"), HandleKind::Directory, 8);

        assert!(
            map.take_pending_dir_entries(7).is_empty(),
            "a freshly registered handle has no buffered surplus"
        );

        let surplus = vec![
            PendingDirEntry {
                name_utf16: "b.txt".encode_utf16().collect(),
                is_dir: false,
                len: 5,
                link_kind: 0,
                file_index: 0x6000_0000_0000_0001,
                attributes: 0x22,
                windows: None,
            },
            PendingDirEntry {
                name_utf16: "sub".encode_utf16().collect(),
                is_dir: true,
                len: 0,
                link_kind: 0,
                file_index: 0x8000_0000_0002,
                attributes: 0x10,
                windows: None,
            },
        ];
        map.set_pending_dir_entries(7, surplus.clone());

        assert!(
            map.take_pending_dir_entries(8).is_empty(),
            "another directory handle must not see fd_id 7's surplus"
        );

        assert_eq!(
            map.take_pending_dir_entries(7),
            surplus,
            "the buffered surplus must come back verbatim"
        );
        assert!(
            map.take_pending_dir_entries(7).is_empty(),
            "the surplus must be consumed exactly once — serving it twice would duplicate \
             directory entries into the caller's listing"
        );

        // An unknown fd_id is a no-op in both directions, never a panic.
        map.set_pending_dir_entries(9999, surplus);
        assert!(map.take_pending_dir_entries(9999).is_empty());
    }

    /// `register` substitutes a synthetic key for the daemon's
    /// `fd_id = 0` sentinel, and that key must be recognisable as
    /// "no daemon-side stream" — otherwise hooks forward it to the
    /// daemon as if it were a real `FsCore::HandleId`.
    #[test]
    fn register_marks_zero_fd_id_opens_as_synthetic() {
        let map = HandleMap::new();
        let h = fake_handle(0x31c8);
        map.register(h, OsString::from("C:/ws/bin"), HandleKind::Directory, 0);
        let entry = map.lookup(h).expect("registered");
        assert_ne!(entry.fd_id, 0, "0 is replaced by a unique synthetic key");
        assert!(
            is_synthetic_fd_id(entry.fd_id),
            "an fd_id = 0 open must stay identifiable as having NO daemon stream; \
             fd_id = 0x{:x} was not recognised as synthetic, which is how a bogus \
             Request::DirRead reached the daemon",
            entry.fd_id
        );

        // A real daemon id is left alone and is NOT synthetic.
        let h2 = fake_handle(0x31cc);
        map.register(h2, OsString::from("C:/ws/lib"), HandleKind::Directory, 12);
        let entry2 = map.lookup(h2).expect("registered");
        assert_eq!(entry2.fd_id, 12);
        assert!(!is_synthetic_fd_id(entry2.fd_id));
    }

    #[test]
    fn global_singleton_is_idempotent() {
        let a = get() as *const HandleMap;
        let b = get() as *const HandleMap;
        assert_eq!(a, b, "get() must return a stable global");
    }
}

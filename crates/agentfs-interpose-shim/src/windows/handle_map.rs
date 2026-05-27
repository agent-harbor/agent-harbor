// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shim-side `HANDLE → workspace-path` map for handle-based hooks (M3.6).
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
//! ## Storage choice
//!
//! `RwLock<HashMap<usize, HandleEntry>>`.  HANDLE is a pointer-typed
//! integer; we store its raw bits as `usize` so the type is `Send +
//! Sync` (`HANDLE` itself isn't because of the raw-pointer field).
//! Read-heavy access (every handle-based hook looks up before
//! dispatch) makes `RwLock` the right choice over `Mutex`:
//! concurrent lookups don't serialise.
//!
//! ## Invariants (from M3.6 plan)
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
//! 4. Register-twice REPLACES the prior entry.  Win32 occasionally
//!    re-issues the same numeric HANDLE value after a close (the
//!    kernel's handle-table is a free-list), so a stale entry from a
//!    previous open MUST be silently overwritten rather than rejected.

use std::collections::HashMap;
use std::ffi::OsString;
use std::sync::{OnceLock, RwLock};

use windows_sys::Win32::Foundation::HANDLE;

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

/// One row in the HANDLE-tracking map.  `original_path` is the
/// workspace path the caller used at open time (the **interpose-side**
/// path, NOT the daemon's backing-store path).  This is the value
/// `GetFinalPathNameByHandleW` returns and the value
/// `NtSetInformationFile(FileRenameInfo)` uses as the rename source.
#[derive(Clone, Debug)]
pub struct HandleEntry {
    /// The original workspace path the caller used to open the
    /// handle.  Stored as `OsString` so it round-trips OS paths
    /// without UTF-8 lossiness.  Always in the "workspace absolute"
    /// form returned by `super::workspace_absolute()`.
    pub original_path: OsString,
    /// What the handle refers to.  See [`HandleKind`].
    pub kind: HandleKind,
    /// Daemon-side identifier the shim sends back to the daemon when
    /// routing handle-based operations.  Semantics depend on `kind`:
    ///   * `HandleKind::Directory` — the daemon's directory-stream
    ///     HandleId (the same id the daemon's `Request::DirRead`
    ///     consumes).  Set at registration to the `fd_id` field of
    ///     `Response::FdOpenWindows`.  Zero means "no dir stream
    ///     allocated; fall back to kernel pass-through" — that
    ///     situation should be rare and is logged at open time.
    ///   * `HandleKind::FindHandle` — the daemon's dir-stream
    ///     HandleId returned by `Request::DirOpen` (used by
    ///     `FindFirst/NextFileW`).  Equivalent to the value
    ///     `DirIterState::daemon_handle` stores; duplicated here so
    ///     audit-level tooling can see "is this a daemon-proxied
    ///     handle?" with a single lookup.
    ///   * `HandleKind::File` — currently unused (set to 0).  Future
    ///     work that needs a daemon-side fd for file handles can
    ///     populate this field without a wire-format change.
    pub fd_id: u64,
}

/// The map itself.  Thin wrapper around `RwLock<HashMap<usize, HandleEntry>>`
/// so callers can't accidentally take the lock in the wrong mode.
pub struct HandleMap {
    inner: RwLock<HashMap<usize, HandleEntry>>,
}

impl HandleMap {
    fn new() -> Self {
        Self { inner: RwLock::new(HashMap::new()) }
    }

    /// Register a daemon-proxied HANDLE with its original workspace
    /// path and the daemon-side identifier (`fd_id`) the shim will
    /// pass back to the daemon for handle-based operations.  For
    /// `HandleKind::Directory` this is the daemon's directory-stream
    /// HandleId returned alongside the duplicated NTFS HANDLE in
    /// `Response::FdOpenWindows`; for `HandleKind::FindHandle` it's
    /// the HandleId from `Request::DirOpen`; for `HandleKind::File`
    /// it's currently 0 (unused).
    ///
    /// Registering the same HANDLE value twice REPLACES the prior
    /// entry — see invariant 4 in the module docs.
    pub fn register(
        &self,
        handle: HANDLE,
        original_path: OsString,
        kind: HandleKind,
        fd_id: u64,
    ) {
        let key = handle as usize;
        let mut guard = self.inner.write().expect("HandleMap RwLock poisoned");
        guard.insert(
            key,
            HandleEntry {
                original_path,
                kind,
                fd_id,
            },
        );
    }

    /// Look up a HANDLE.  Returns `None` if the handle was not
    /// registered by the shim — the caller should then `call_next!`
    /// to the real OS API.
    pub fn lookup(&self, handle: HANDLE) -> Option<HandleEntry> {
        let key = handle as usize;
        let guard = self.inner.read().expect("HandleMap RwLock poisoned");
        guard.get(&key).cloned()
    }

    /// Drain a HANDLE on close.  Returns the previously-registered
    /// entry, or `None` if the handle wasn't in the map (which is the
    /// normal case for non-daemon handles).
    pub fn unregister(&self, handle: HANDLE) -> Option<HandleEntry> {
        let key = handle as usize;
        let mut guard = self.inner.write().expect("HandleMap RwLock poisoned");
        guard.remove(&key)
    }

    /// Returns the number of currently-registered handles.  Used by
    /// tests; the production path never inspects this.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        let guard = self.inner.read().expect("HandleMap RwLock poisoned");
        guard.len()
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
    use std::sync::Arc;
    use std::thread;

    /// Helper: turn an arbitrary usize into a HANDLE-typed value
    /// without going through the real Windows handle-table.  Tests
    /// never dereference these — they're opaque tokens.
    fn fake_handle(n: usize) -> HANDLE {
        n as HANDLE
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
        map.register(
            h,
            OsString::from("C:/ws/x"),
            HandleKind::Directory,
            42,
        );
        let removed = map.unregister(h).expect("unregister should return entry");
        assert_eq!(removed.original_path, OsString::from("C:/ws/x"));
        assert_eq!(removed.kind, HandleKind::Directory);
        assert_eq!(removed.fd_id, 42);
        // Subsequent lookup is None — entry was drained.
        assert!(map.lookup(h).is_none());
    }

    #[test]
    fn unregister_unknown_is_noop_returns_none() {
        let map = HandleMap::new();
        assert!(map.unregister(fake_handle(0xDEAD)).is_none());
    }

    #[test]
    fn register_twice_replaces_prior_entry() {
        // Invariant 4: a HANDLE value re-issued by the kernel after a
        // close must NOT carry forward the previous entry's data.
        // The map silently overwrites — including the fd_id (so a
        // stale dir-stream id can't bleed through to a new directory
        // handle that happens to be issued the same numeric HANDLE).
        let map = HandleMap::new();
        let h = fake_handle(0x9999);
        map.register(
            h,
            OsString::from("C:/ws/first.txt"),
            HandleKind::File,
            0xAAAA,
        );
        map.register(
            h,
            OsString::from("C:/ws/second.txt"),
            HandleKind::Directory,
            0xBBBB,
        );
        let entry = map.lookup(h).expect("handle should still be present");
        assert_eq!(entry.original_path, OsString::from("C:/ws/second.txt"));
        assert_eq!(entry.kind, HandleKind::Directory);
        assert_eq!(entry.fd_id, 0xBBBB);
    }

    #[test]
    fn open_n_close_n_leaves_map_empty() {
        // Invariant 3: open + close balance.  Pinning this is the
        // canonical "no leak" test for the handle map.
        let map = HandleMap::new();
        let count = 32usize;
        for i in 0..count {
            map.register(
                fake_handle(0x1_0000 + i),
                OsString::from(format!("C:/ws/file_{i}")),
                HandleKind::File,
                0xDEADBEEF,
            );
        }
        assert_eq!(map.len(), count);
        for i in 0..count {
            let removed = map.unregister(fake_handle(0x1_0000 + i));
            assert!(removed.is_some(), "registered handle should unregister cleanly");
        }
        assert_eq!(map.len(), 0, "all registered handles should drain");
    }

    #[test]
    fn concurrent_register_lookup_does_not_deadlock() {
        // Concurrency smoke-test: many writers + many readers
        // racing against the same RwLock.  Completes within the
        // test-runner default timeout if the lock implementation
        // is reasonable.
        let map = Arc::new(HandleMap::new());
        let writer_count = 8;
        let lookup_count = 8;
        let ops_per_thread = 256;

        let mut handles = Vec::new();

        for tid in 0..writer_count {
            let m = Arc::clone(&map);
            handles.push(thread::spawn(move || {
                for i in 0..ops_per_thread {
                    let h = fake_handle((tid * ops_per_thread) + i + 1);
                    m.register(
                        h,
                        OsString::from(format!("C:/ws/w_{tid}_{i}")),
                        HandleKind::File,
                        0xDEADBEEF,
                    );
                }
            }));
        }

        for _ in 0..lookup_count {
            let m = Arc::clone(&map);
            handles.push(thread::spawn(move || {
                for _ in 0..ops_per_thread {
                    // Probe a few possibly-existing keys.  We don't
                    // care about the result — the point is to drive
                    // contention on the read-lock path.
                    let _ = m.lookup(fake_handle(1));
                    let _ = m.lookup(fake_handle(100));
                    let _ = m.lookup(fake_handle(1000));
                }
            }));
        }

        for h in handles {
            h.join().expect("thread panicked");
        }
        // The total number of registrations is deterministic.
        assert_eq!(map.len(), writer_count * ops_per_thread);
    }

    #[test]
    fn global_singleton_is_idempotent() {
        // The OnceLock-backed `get()` returns the same instance across
        // calls; this is the property the shim relies on to share
        // entries across hook invocations.
        let a = get() as *const HandleMap;
        let b = get() as *const HandleMap;
        assert_eq!(a, b, "get() must return a stable global");
    }
}

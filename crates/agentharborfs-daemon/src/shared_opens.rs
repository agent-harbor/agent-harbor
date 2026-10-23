// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Workspace opens whose handles more than one process holds, and the
//! delete each of them carries (`specs/Sandboxing/Local-Sandboxing-on-Windows.md`
//! § 1.2, § 5.8 "passed handles").
//!
//! # Why the daemon keeps this
//!
//! A delete is a property of the file, not of a process: an object marked
//! for deletion — a delete disposition
//! (<https://learn.microsoft.com/windows/win32/api/winbase/ns-winbase-file_disposition_info>)
//! or a `FILE_FLAG_DELETE_ON_CLOSE` open
//! (<https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-createfilew>)
//! — goes when the **last** handle to it is closed, in whichever process
//! holds it then, and a cancel (`DeleteFile = FALSE`) through any of its
//! handles cancels it. The kernel tracks that for a workspace handle's
//! backstore copy, but the overlay name is removed by the interpose shim,
//! whose state is per process: it counted only its own process's handles,
//! so a handle passed to another process (inherited, `DuplicateHandle`,
//! `NtDuplicateObject`) left the deciding close to a process that knew
//! nothing of the delete, and the object survived
//! (issue `2026-10-06-a-delete-on-close-set-before-a-handle-is-passed-to-another-process-is-lost`, fixed in `918608689a`).
//!
//! So once a workspace handle is passed on, the open becomes a
//! [`SharedOpen`] here: its delete state, and one [`Hold`] per process
//! that may still hold one of its handles. The process that passed it keeps
//! its hold; the receiving process gets one at the announcement (it holds
//! the handle from that moment, whether or not its shim has met it yet).
//! A hold ends when its process closes its last handle of the open (the
//! shim's close hooks, `Request::ReleaseSharedOpen`) or when the process
//! ends ([`SharedOpens::release_process`]: its connection drops, or the
//! daemon sees the process exit). When the last hold ends and the delete is
//! still pending, the delete is completed — once, here, whichever process
//! closed last.
//!
//! # A delete pending reads as one by name
//!
//! Until its last handle is closed, an object whose delete disposition is
//! set stays in its directory — listed, and taking its name — but no
//! process can open it: NTFS fails every open of a delete-pending file or
//! directory with `STATUS_DELETE_PENDING` (`ERROR_ACCESS_DENIED` from
//! Win32), `GetFileAttributesW` and `NtQueryAttributesFile` among them
//! (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information>).
//! The overlay's view of the session knows nothing of a delete the shim
//! holds, so every open whose delete disposition is set is a shared open
//! from that moment ([`SharedOpens::open`], `Request::ShareOpen`), even
//! one no other process holds, and the daemon answers a request naming it
//! as NTFS would ([`SharedOpens::delete_pending_at`]) — for the process that
//! set it and every other alike. A cancel ends that; a delete-on-close open
//! (`FILE_FLAG_DELETE_ON_CLOSE`) does not start it: NTFS marks such an
//! object delete-pending only when the open that asked for it is cleaned
//! up — its last handle closed — and that is when a shared open's delete
//! completes ([`SharedOpen::disposition`]).
//!
//! # A delete belongs to the object, not to the open
//!
//! An open is not the only one an object may have: a program can open it
//! twice — in one process or in two, neither handle passed — mark it through
//! one open and close that open while the other still holds the object. On
//! NTFS the object then stays, delete-pending, until the last handle of any
//! open of it is closed; a `FILE_FLAG_DELETE_ON_CLOSE` open makes it so at
//! its own last close; only a POSIX-semantics delete
//! (`FILE_DISPOSITION_FLAG_POSIX_SEMANTICS`) takes the name at once
//! (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex>).
//! The daemon counts the holds of one open, not the opens of an object, but
//! every open of a workspace object is an open of one host object — its copy
//! in the backstore — whose handles the kernel counts across every open and
//! process. So when an open's delete is due the object is marked for
//! deletion there, as NTFS marks it
//! (`agentharborfs_core::win_host_object::mark_for_delete`), and while the
//! kernel still has it the delete is a [`DeferredDelete`]: the name reads as
//! delete-pending, and the delete completes in the session once the kernel
//! has deleted the object ([`SharedOpens::settle_deferred`], before the
//! daemon serves any request while one is deferred) — or is dropped when a
//! handle cancelled it.

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

/// One process's hold on a [`SharedOpen`]: the process, and the key its
/// shim names the hold by (unique among that process's holds).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Hold {
    pub pid: u32,
    pub key: u64,
}

/// A workspace open whose handles more than one process may hold.
#[derive(Clone, Debug)]
pub struct SharedOpen {
    /// The workspace path the open names (the last one a holder reported).
    pub path: OsString,
    /// 0 = file, 1 = directory (the shim's `HandleKind`).
    pub kind: u8,
    /// Whether the object is to be deleted when its last handle closes.
    pub delete_pending: bool,
    /// Whether that delete is a delete disposition set through one of its
    /// handles (not only a delete-on-close open's): the object then reads
    /// as delete-pending by name until its last handle is closed (module
    /// docs, "A delete pending reads as one by name").
    pub disposition: bool,
    /// The view of the session the open belongs to (the branch of the
    /// process that made it shared), so a name is delete-pending only for
    /// the processes that see that object; `0` when unknown.
    pub scope: u64,
    /// Every process that may still hold one of its handles.
    pub holds: BTreeSet<Hold>,
    /// The process that first passed one of its handles on: it was
    /// connected to the daemon then, so its view of the session is known
    /// even when the last holder never connected (a child that exits
    /// holding an inherited handle it never used).
    pub origin_pid: u32,
}

/// A delete to complete because the last hold of a [`SharedOpen`] marked
/// for deletion ended: remove `path` from the session as `pid` sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletedDelete {
    pub path: OsString,
    pub kind: u8,
    /// The process whose hold ended last.
    pub pid: u32,
    /// [`SharedOpen::origin_pid`].
    pub origin_pid: u32,
}

/// A delete due at an open's last close whose object another open still
/// holds (module docs, "A delete belongs to the object, not to the open"):
/// the object is marked for deletion in the kernel, and the session's delete
/// waits for the kernel's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeferredDelete {
    /// The delete to complete once the kernel has deleted the object.
    pub done: CompletedDelete,
    /// The host object every open of it is an open of
    /// (`agentharborfs_core::FsCore::host_object_of`).
    pub object: PathBuf,
    /// The view of the session the name reads as delete-pending in
    /// ([`SharedOpen::scope`]); `0` when unknown.
    pub scope: u64,
}

/// What the kernel says of a [`DeferredDelete`]'s object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeferredState {
    /// A handle still holds it: the delete stays pending.
    Pending,
    /// The last handle is closed and the object deleted: the session's
    /// delete completes.
    Gone,
    /// It is there and no longer delete-pending — a handle cancelled the
    /// delete (`DeleteFile = FALSE`): nothing is deleted.
    Present,
}

/// How many shared opens, across every [`SharedOpens`] in this process,
/// carry a pending delete while held — and how many deletes are deferred
/// ([`DeferredDelete`]): lets the per-request sweep for holders that exited
/// without closing ([`SharedOpens::pending_holder_pids`]) and for deferred
/// deletes the kernel has completed ([`SharedOpens::settle_deferred`]) cost
/// one atomic load when there is nothing to complete — the common case.
static PENDING_SHARED_DELETES: AtomicUsize = AtomicUsize::new(0);

/// Whether any shared open in this process carries a pending delete.
pub fn any_pending_shared_delete() -> bool {
    PENDING_SHARED_DELETES.load(Ordering::Acquire) != 0
}

/// The daemon's shared opens.
#[derive(Debug, Default)]
pub struct SharedOpens {
    opens: HashMap<u64, SharedOpen>,
    /// Which open each hold is on.
    by_hold: HashMap<Hold, u64>,
    next_id: u64,
    /// This instance's share of [`PENDING_SHARED_DELETES`].
    pending: usize,
    /// Deletes waiting for the kernel to delete their object.
    deferred: Vec<DeferredDelete>,
}

impl Drop for SharedOpens {
    fn drop(&mut self) {
        PENDING_SHARED_DELETES.fetch_sub(self.pending, Ordering::AcqRel);
    }
}

impl SharedOpens {
    pub fn new() -> Self {
        Self::default()
    }

    /// The open `id`, if it is still shared.
    pub fn get(&self, id: u64) -> Option<&SharedOpen> {
        self.opens.get(&id)
    }

    /// Record that the holder `from` passed a handle of its open to `to`
    /// (an announcement). `id` is the open's id when `from` already shares
    /// it, `0` when this is its first pass — the open is then created with
    /// `from`'s hold and the path, kind and delete state `from` reports.
    /// Returns the open's id. A hold `to` already had on another open names
    /// a handle that was closed without its shim telling the daemon (the
    /// receiver reused the value): that hold ends first, which may complete
    /// that open's delete.
    pub fn pass(
        &mut self,
        id: u64,
        from: Hold,
        path: OsString,
        kind: u8,
        delete_pending: bool,
        to: Hold,
    ) -> (u64, Option<CompletedDelete>) {
        let id = if id != 0 && self.opens.contains_key(&id) {
            id
        } else {
            self.next_id += 1;
            let id = self.next_id;
            self.opens.insert(
                id,
                SharedOpen {
                    path,
                    kind,
                    delete_pending: false,
                    disposition: false,
                    scope: 0,
                    holds: BTreeSet::new(),
                    origin_pid: from.pid,
                },
            );
            self.add_hold(id, from);
            // A first pass reports a delete-on-close open's delete: a
            // disposition made the open shared when it was set (`open`).
            self.set_delete(id, delete_pending, true);
            id
        };
        let completed = match self.by_hold.get(&to).copied() {
            Some(previous) if previous != id => self.release(previous, to, None),
            _ => None,
        };
        self.add_hold(id, to);
        (id, completed)
    }

    /// Make the open `from` holds alone a shared open — a delete
    /// disposition was set through it (`delete`) — with the path and kind it
    /// reports, in the view `scope`. Returns its id. A hold `from` already
    /// has on another open names a handle closed without its shim telling
    /// the daemon: that hold ends first, which may complete that open's
    /// delete.
    pub fn open(
        &mut self,
        from: Hold,
        path: OsString,
        kind: u8,
        scope: u64,
        delete: bool,
    ) -> (u64, Option<CompletedDelete>) {
        let completed = match self.by_hold.get(&from).copied() {
            Some(previous) => self.release(previous, from, None),
            None => None,
        };
        self.next_id += 1;
        let id = self.next_id;
        self.opens.insert(
            id,
            SharedOpen {
                path,
                kind,
                delete_pending: false,
                disposition: false,
                scope,
                holds: BTreeSet::new(),
                origin_pid: from.pid,
            },
        );
        self.add_hold(id, from);
        self.set_delete(id, delete, false);
        (id, completed)
    }

    /// Set the view `scope` of the open `id` (see [`SharedOpen::scope`]),
    /// unless it has one.
    pub fn set_scope(&mut self, id: u64, scope: u64) {
        if let Some(open) = self.opens.get_mut(&id) {
            if open.scope == 0 {
                open.scope = scope;
            }
        }
    }

    /// Whether `path` names, in the view `scope`, an object a shared open
    /// holds with a delete disposition set, or a name inside such a
    /// directory: NTFS fails every open of either with
    /// `STATUS_DELETE_PENDING` until the object's last handle is closed
    /// (module docs). Paths are compared as Windows compares names —
    /// without regard to case or to the separator spelled — and an open
    /// whose view is unknown matches every view.
    pub fn delete_pending_at(&self, path: &std::ffi::OsStr, scope: u64) -> bool {
        if self.pending == 0 {
            return false;
        }
        let key = name_key(path);
        let names = |pending: &std::ffi::OsStr| {
            let pending = name_key(pending);
            key == pending
                || key.strip_prefix(pending.as_str()).is_some_and(|rest| rest.starts_with('\\'))
        };
        let in_view = |of: u64| of == 0 || scope == 0 || of == scope;
        self.opens.values().any(|open| {
            open.delete_pending
                && open.disposition
                && !open.holds.is_empty()
                && in_view(open.scope)
                && names(&open.path)
        }) || self
            .deferred
            .iter()
            .any(|deferred| in_view(deferred.scope) && names(&deferred.done.path))
    }

    /// Keep `deferred` until the kernel has deleted its object: its name
    /// reads as delete-pending ([`SharedOpens::delete_pending_at`]) until
    /// [`SharedOpens::settle_deferred`] finds the object gone or kept.
    pub fn defer(&mut self, deferred: DeferredDelete) {
        self.deferred.push(deferred);
        self.count_pending(1);
    }

    /// The deletes deferred now (tests and diagnostics).
    pub fn deferred(&self) -> &[DeferredDelete] {
        &self.deferred
    }

    /// Ask the kernel (`state`) about each deferred delete's object: the
    /// deletes whose object is gone are returned, to complete in the
    /// session; one whose object is no longer delete-pending (a cancel) is
    /// dropped; the rest stay deferred.
    pub fn settle_deferred(
        &mut self,
        mut state: impl FnMut(&std::path::Path) -> DeferredState,
    ) -> Vec<CompletedDelete> {
        let mut done = Vec::new();
        let mut settled = 0;
        self.deferred.retain(|deferred| match state(&deferred.object) {
            DeferredState::Pending => true,
            DeferredState::Gone => {
                done.push(deferred.done.clone());
                settled += 1;
                false
            }
            DeferredState::Present => {
                settled += 1;
                false
            }
        });
        self.uncount_pending(settled);
        done
    }

    fn add_hold(&mut self, id: u64, hold: Hold) {
        let Some(open) = self.opens.get_mut(&id) else {
            return;
        };
        let was_counted = open.delete_pending && !open.holds.is_empty();
        open.holds.insert(hold);
        if open.delete_pending && !was_counted {
            self.count_pending(1);
        }
        self.by_hold.insert(hold, id);
    }

    /// Set or cancel the open's delete through any of its handles, in any
    /// process: a delete disposition, or — `on_close` — a delete-on-close
    /// state (a delete-on-close open passed on,
    /// `FILE_DISPOSITION_FLAG_ON_CLOSE`), which does not make the object
    /// read as delete-pending by name ([`SharedOpen::disposition`]). A
    /// cancel cancels both. Returns whether the open is shared.
    pub fn set_delete(&mut self, id: u64, delete: bool, on_close: bool) -> bool {
        let Some(open) = self.opens.get_mut(&id) else {
            return false;
        };
        let counted = open.delete_pending && !open.holds.is_empty();
        open.delete_pending = delete;
        if !on_close || !delete {
            open.disposition = delete;
        }
        let counts = open.delete_pending && !open.holds.is_empty();
        match (counted, counts) {
            (false, true) => self.count_pending(1),
            (true, false) => self.uncount_pending(1),
            _ => {}
        }
        true
    }

    /// End `hold` on the open `id` (its process closed its last handle of
    /// it; `path`, when given, is the path it knows the object by now).
    /// Returns the delete to complete when that was the last hold and the
    /// delete is pending; the open is forgotten once no hold is left.
    pub fn release(
        &mut self,
        id: u64,
        hold: Hold,
        path: Option<OsString>,
    ) -> Option<CompletedDelete> {
        if self.by_hold.get(&hold) == Some(&id) {
            self.by_hold.remove(&hold);
        }
        let open = self.opens.get_mut(&id)?;
        if !open.holds.remove(&hold) {
            return None;
        }
        if let Some(path) = path.filter(|p| !p.is_empty()) {
            open.path = path;
        }
        if !open.holds.is_empty() {
            return None;
        }
        let open = self.opens.remove(&id)?;
        if !open.delete_pending {
            return None;
        }
        self.uncount_pending(1);
        Some(CompletedDelete {
            path: open.path,
            kind: open.kind,
            pid: hold.pid,
            origin_pid: open.origin_pid,
        })
    }

    /// End every hold of process `pid` (it has ended). Returns the deletes
    /// to complete.
    pub fn release_process(&mut self, pid: u32) -> Vec<CompletedDelete> {
        let holds: Vec<(Hold, u64)> = self
            .by_hold
            .iter()
            .filter(|(hold, _)| hold.pid == pid)
            .map(|(hold, id)| (*hold, *id))
            .collect();
        holds
            .into_iter()
            .filter_map(|(hold, id)| self.release(id, hold, None))
            .collect()
    }

    /// Whether process `pid` holds any shared open.
    pub fn holds_any(&self, pid: u32) -> bool {
        self.by_hold.keys().any(|hold| hold.pid == pid)
    }

    /// The processes holding an open whose delete is pending: those whose
    /// exit completes a delete.
    pub fn pending_holder_pids(&self) -> BTreeSet<u32> {
        self.opens
            .values()
            .filter(|open| open.delete_pending)
            .flat_map(|open| open.holds.iter().map(|hold| hold.pid))
            .collect()
    }

    fn count_pending(&mut self, n: usize) {
        self.pending += n;
        PENDING_SHARED_DELETES.fetch_add(n, Ordering::AcqRel);
    }

    fn uncount_pending(&mut self, n: usize) {
        self.pending -= n;
        PENDING_SHARED_DELETES.fetch_sub(n, Ordering::AcqRel);
    }
}

/// `path` as Windows compares a name: case-insensitive, either separator,
/// without a `\\?\` or `\??\` prefix or a trailing separator.
fn name_key(path: &std::ffi::OsStr) -> String {
    let path = path.to_string_lossy().replace('/', "\\");
    let path = path
        .strip_prefix(r"\\?\")
        .or_else(|| path.strip_prefix(r"\??\"))
        .unwrap_or(&path);
    path.trim_end_matches('\\').to_lowercase()
}

/// The processes that hold shared opens, watched so a holder that ends
/// without closing its handles — the kernel closes them, and no shim hook
/// runs — ends its holds as soon as anything can observe the result: each
/// request the daemon serves first checks the holders of pending deletes
/// (`AgentHarborFsDaemon::sweep_exited_share_holders`). The process object
/// is signalled only after the kernel has closed the process's handles, so
/// a process that waited for a holder to exit and then asks about the
/// object finds the delete complete.
#[cfg(windows)]
#[derive(Debug, Default)]
pub struct HolderProcesses {
    /// pid → a `SYNCHRONIZE` handle opened while the process held its first
    /// hold (so a reused pid cannot be taken for it).
    handles: HashMap<u32, std::os::windows::io::OwnedHandle>,
}

#[cfg(windows)]
impl HolderProcesses {
    /// Watch `pid`, unless it is watched already. A process that cannot be
    /// opened is not watched; its holds end when its connection drops.
    pub fn watch(&mut self, pid: u32) {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
        if pid == 0 || self.handles.contains_key(&pid) {
            return;
        }
        // SAFETY: plain call; a null result is checked.
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        if !handle.is_null() {
            // SAFETY: a live handle this call owns from here on.
            let owned = unsafe { OwnedHandle::from_raw_handle(handle) };
            self.handles.insert(pid, owned);
        }
    }

    /// Whether `pid` is watched.
    pub fn is_watched(&self, pid: u32) -> bool {
        self.handles.contains_key(&pid)
    }

    /// Stop watching `pid`.
    pub fn unwatch(&mut self, pid: u32) {
        self.handles.remove(&pid);
    }

    /// Whether the watched process `pid` has exited (`false` for a process
    /// that is not watched).
    pub fn has_exited(&self, pid: u32) -> bool {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        self.handles.get(&pid).is_some_and(|handle| {
            // SAFETY: a live process handle; a zero timeout only polls.
            unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) == WAIT_OBJECT_0 }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hold(pid: u32, key: u64) -> Hold {
        Hold { pid, key }
    }

    const OWNER: Hold = Hold { pid: 10, key: 1 };
    const CHILD: Hold = Hold { pid: 20, key: 0x40 };

    #[test]
    fn a_pending_delete_completes_at_the_last_hold_whichever_process_it_is() {
        let mut shared = SharedOpens::new();
        let (id, none) = shared.pass(0, OWNER, "C:\\ws\\a.txt".into(), 0, true, CHILD);
        assert_eq!(none, None);
        assert_eq!(shared.pending_holder_pids(), BTreeSet::from([10, 20]));
        // The owner closes first: the child still holds it.
        assert_eq!(shared.release(id, OWNER, None), None);
        // The child's close is the last: the delete completes, once.
        assert_eq!(
            shared.release(id, CHILD, None),
            Some(CompletedDelete {
                path: "C:\\ws\\a.txt".into(),
                kind: 0,
                pid: 20,
                origin_pid: 10,
            })
        );
        assert_eq!(shared.release(id, CHILD, None), None);
        assert!(shared.get(id).is_none());
        assert!(shared.pending_holder_pids().is_empty());
    }

    #[test]
    fn the_owners_close_completes_it_when_the_owner_holds_last() {
        let mut shared = SharedOpens::new();
        let (id, _) = shared.pass(0, OWNER, "C:\\ws\\b".into(), 1, true, CHILD);
        assert_eq!(shared.release(id, CHILD, None), None);
        let done = shared.release(id, OWNER, None).expect("completed");
        assert_eq!((done.kind, done.pid), (1, 10));
    }

    #[test]
    fn a_cancel_through_any_handle_cancels_it() {
        let mut shared = SharedOpens::new();
        let (id, _) = shared.pass(0, OWNER, "C:\\ws\\c.txt".into(), 0, true, CHILD);
        // The child cancels, then closes; the owner closes last.
        assert!(shared.set_delete(id, false, false));
        assert_eq!(shared.release(id, CHILD, None), None);
        assert_eq!(shared.release(id, OWNER, None), None);
        assert!(shared.get(id).is_none(), "nothing holds it any more");
    }

    #[test]
    fn a_delete_set_after_the_pass_completes_at_the_last_hold() {
        let mut shared = SharedOpens::new();
        let (id, _) = shared.pass(0, OWNER, "C:\\ws\\d.txt".into(), 0, false, CHILD);
        assert!(shared.pending_holder_pids().is_empty());
        assert!(shared.set_delete(id, true, false));
        assert_eq!(shared.release(id, OWNER, None), None);
        assert!(shared.release(id, CHILD, None).is_some());
    }

    #[test]
    fn a_pass_onward_joins_the_same_open() {
        let mut shared = SharedOpens::new();
        let (id, _) = shared.pass(0, OWNER, "C:\\ws\\e.txt".into(), 0, true, CHILD);
        let grandchild = hold(30, 0x80);
        // The child passes its handle on; the path and state it reports are
        // the open's already.
        let (again, _) = shared.pass(id, CHILD, "ignored".into(), 0, false, grandchild);
        assert_eq!(again, id);
        assert!(shared.get(id).expect("shared").delete_pending);
        assert_eq!(shared.release(id, OWNER, None), None);
        assert_eq!(shared.release(id, CHILD, None), None);
        let done = shared.release(id, grandchild, None).expect("completed");
        assert_eq!((done.path, done.pid), (OsString::from("C:\\ws\\e.txt"), 30));
    }

    #[test]
    fn an_ended_process_releases_every_hold_it_had() {
        let mut shared = SharedOpens::new();
        let (a, _) = shared.pass(0, OWNER, "C:\\ws\\f1.txt".into(), 0, true, CHILD);
        let (b, _) = shared.pass(
            0,
            hold(10, 2),
            "C:\\ws\\f2.txt".into(),
            0,
            false,
            hold(20, 0x44),
        );
        assert_eq!(shared.release(a, OWNER, None), None);
        assert!(shared.holds_any(20));
        let done = shared.release_process(20);
        assert_eq!(done.len(), 1, "only the open marked for deletion completes");
        assert_eq!(done[0].path, OsString::from("C:\\ws\\f1.txt"));
        assert!(!shared.holds_any(20));
        assert!(
            shared.get(b).is_some(),
            "the owner still holds the other open"
        );
    }

    #[test]
    fn a_value_passed_again_ends_the_hold_its_closed_handle_had() {
        let mut shared = SharedOpens::new();
        let (a, _) = shared.pass(0, OWNER, "C:\\ws\\g1.txt".into(), 0, true, CHILD);
        assert_eq!(shared.release(a, OWNER, None), None);
        // The child closed its handle without its shim telling the daemon,
        // and the value now names a handle of another open: the first open's
        // last handle is closed, so its delete completes.
        let (b, done) = shared.pass(0, hold(10, 3), "C:\\ws\\g2.txt".into(), 0, false, CHILD);
        assert_ne!(a, b);
        assert_eq!(done.map(|d| d.path), Some(OsString::from("C:\\ws\\g1.txt")));
        assert!(shared.get(b).expect("shared").holds.contains(&CHILD));
    }

    #[test]
    fn a_release_reports_the_path_the_object_has_now() {
        let mut shared = SharedOpens::new();
        let (id, _) = shared.pass(0, OWNER, "C:\\ws\\old.txt".into(), 0, true, CHILD);
        assert_eq!(
            shared.release(id, OWNER, Some("C:\\ws\\new.txt".into())),
            None
        );
        let done = shared.release(id, CHILD, None).expect("completed");
        assert_eq!(done.path, OsString::from("C:\\ws\\new.txt"));
    }

    #[test]
    fn the_pending_count_follows_the_opens() {
        let mut shared = SharedOpens::new();
        let (id, _) = shared.pass(0, OWNER, "C:\\ws\\h.txt".into(), 0, true, CHILD);
        assert_eq!(shared.pending, 1);
        assert!(any_pending_shared_delete());
        shared.set_delete(id, false, false);
        assert_eq!(shared.pending, 0);
        shared.set_delete(id, true, false);
        assert_eq!(shared.pending, 1);
        shared.release_process(10);
        shared.release_process(20);
        assert_eq!(shared.pending, 0);
    }

    #[test]
    fn a_disposition_reads_as_delete_pending_by_name_until_the_last_hold() {
        let mut shared = SharedOpens::new();
        let (id, none) = shared.open(OWNER, r"C:\ws\Dir".into(), 1, 7, true);
        assert_eq!(none, None);
        let pending = |shared: &SharedOpens, path: &str, scope: u64| {
            shared.delete_pending_at(std::ffi::OsStr::new(path), scope)
        };
        // The name itself, however it is spelled, and every name inside it.
        for path in [
            r"C:\ws\Dir",
            r"c:\WS\dir",
            "C:/ws/dir/",
            r"\\?\C:\ws\dir",
            r"C:\ws\dir\x.txt",
            r"C:\ws\dir\sub\y",
        ] {
            assert!(pending(&shared, path, 7), "{path}");
        }
        // Not a sibling that shares its prefix, a parent, or another view.
        for (path, scope) in [
            (r"C:\ws\dir2", 7),
            (r"C:\ws\dir.txt", 7),
            (r"C:\ws", 7),
            (r"C:\ws\dir", 8),
        ] {
            assert!(!pending(&shared, path, scope), "{path} in {scope}");
        }
        // A view that is not known matches.
        assert!(pending(&shared, r"C:\ws\dir", 0));
        // A cancel ends it; a disposition set again restores it.
        assert!(shared.set_delete(id, false, false));
        assert!(!pending(&shared, r"C:\ws\dir", 7));
        assert!(shared.set_delete(id, true, false));
        assert!(pending(&shared, r"C:\ws\dir", 7));
        // The last close completes the delete; the name is free again.
        let done = shared.release(id, OWNER, None).expect("completed");
        assert_eq!((done.kind, done.pid), (1, OWNER.pid));
        assert!(!pending(&shared, r"C:\ws\dir", 7));
    }

    #[test]
    fn a_delete_on_close_does_not_read_as_delete_pending_by_name() {
        let mut shared = SharedOpens::new();
        // A delete-on-close open passed on: its delete completes at the last
        // close, but NTFS marks it pending only then.
        let (id, _) = shared.pass(0, OWNER, r"C:\ws\doc.txt".into(), 0, true, CHILD);
        assert!(!shared.delete_pending_at(std::ffi::OsStr::new(r"C:\ws\doc.txt"), 0));
        // FILE_DISPOSITION_FLAG_ON_CLOSE through a handle does not either.
        assert!(shared.set_delete(id, true, true));
        assert!(!shared.delete_pending_at(std::ffi::OsStr::new(r"C:\ws\doc.txt"), 0));
        // A delete disposition through any handle does.
        assert!(shared.set_delete(id, true, false));
        assert!(shared.delete_pending_at(std::ffi::OsStr::new(r"C:\ws\doc.txt"), 0));
        assert_eq!(shared.release(id, OWNER, None), None);
        assert!(shared.release(id, CHILD, None).is_some());
    }

    #[test]
    fn an_open_made_shared_alone_joins_its_passes() {
        let mut shared = SharedOpens::new();
        let (id, _) = shared.open(OWNER, r"C:\ws\a.txt".into(), 0, 3, true);
        assert_eq!(shared.pending_holder_pids(), BTreeSet::from([OWNER.pid]));
        // A pass of one of its handles names the open it is.
        let (again, _) = shared.pass(id, OWNER, "ignored".into(), 0, false, CHILD);
        assert_eq!(again, id);
        assert_eq!(shared.release(id, OWNER, None), None);
        assert!(shared.delete_pending_at(std::ffi::OsStr::new(r"C:\ws\a.txt"), 3));
        assert!(shared.release(id, CHILD, None).is_some());
        // A hold the process already had on another open names a closed
        // handle: that open's delete completes first.
        let (first, _) = shared.open(OWNER, r"C:\ws\b.txt".into(), 0, 3, true);
        let (second, done) = shared.open(OWNER, r"C:\ws\c.txt".into(), 0, 3, true);
        assert_ne!(first, second);
        assert_eq!(done.map(|d| d.path), Some(OsString::from(r"C:\ws\b.txt")));
    }

    #[test]
    fn an_unknown_open_is_neither_released_nor_set() {
        let mut shared = SharedOpens::new();
        assert_eq!(shared.release(7, OWNER, None), None);
        assert!(!shared.set_delete(7, true, false));
        // A pass naming an open the daemon no longer has starts a new one.
        let (id, _) = shared.pass(7, OWNER, "C:\\ws\\i.txt".into(), 0, true, CHILD);
        assert!(shared.get(id).is_some());
    }

    fn deferred(path: &str, scope: u64) -> DeferredDelete {
        DeferredDelete {
            done: CompletedDelete {
                path: path.into(),
                kind: 0,
                pid: OWNER.pid,
                origin_pid: OWNER.pid,
            },
            // Spelled, not `join`ed: `Path::join` synthesizes the HOST's
            // separator, so the object came out `C:\backstore\ws/Kept` on a
            // POSIX host while every other Windows path in this module is a
            // backslash literal -- which is what the daemon really receives.
            object: PathBuf::from(format!(
                r"C:\backstore\ws\{}",
                path.rsplit('\\').next().unwrap_or(path)
            )),
            scope,
        }
    }

    #[test]
    fn a_deferred_delete_reads_as_delete_pending_until_the_kernel_deletes_the_object() {
        let mut shared = SharedOpens::new();
        let pending = |shared: &SharedOpens, path: &str, scope: u64| {
            shared.delete_pending_at(std::ffi::OsStr::new(path), scope)
        };
        shared.defer(deferred(r"C:\ws\Kept", 5));
        assert_eq!(shared.pending, 1);
        assert!(any_pending_shared_delete());
        // The name, however it is spelled, and every name inside it; not a
        // sibling, nor another view.
        for path in [r"C:\ws\Kept", r"c:\WS\kept\", r"C:\ws\kept\x.txt"] {
            assert!(pending(&shared, path, 5), "{path}");
        }
        for (path, scope) in [(r"C:\ws\kept2", 5), (r"C:\ws\kept", 6)] {
            assert!(!pending(&shared, path, scope), "{path} in {scope}");
        }
        // While a handle holds the object nothing completes.
        let mut asked = Vec::new();
        let done = shared.settle_deferred(|object| {
            asked.push(object.to_path_buf());
            DeferredState::Pending
        });
        assert!(done.is_empty());
        assert_eq!(asked, vec![PathBuf::from(r"C:\backstore\ws\Kept")]);
        assert!(pending(&shared, r"C:\ws\kept", 5));
        // The kernel deleted it: the session's delete completes, once.
        let done = shared.settle_deferred(|_| DeferredState::Gone);
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].path, OsString::from(r"C:\ws\Kept"));
        assert!(!pending(&shared, r"C:\ws\kept", 5));
        assert!(shared.settle_deferred(|_| DeferredState::Gone).is_empty());
        assert_eq!(shared.pending, 0);
        assert!(shared.deferred().is_empty());
    }

    #[test]
    fn a_deferred_delete_a_handle_cancelled_completes_nothing() {
        let mut shared = SharedOpens::new();
        shared.defer(deferred(r"C:\ws\a.txt", 0));
        shared.defer(deferred(r"C:\ws\b.txt", 0));
        // `a.txt`'s delete was cancelled through another handle; `b.txt` is
        // still held.
        let done = shared.settle_deferred(|object| {
            // A string suffix, not `Path::ends_with`, which compares whole
            // COMPONENTS: a Windows path is one opaque component on a POSIX
            // host, so the component form matched here only while `deferred()`
            // built the object with `Path::join` and the host separator got
            // injected into the middle of it.
            if object.to_string_lossy().ends_with("a.txt") {
                DeferredState::Present
            } else {
                DeferredState::Pending
            }
        });
        assert!(done.is_empty(), "a cancelled delete deletes nothing");
        assert!(!shared.delete_pending_at(std::ffi::OsStr::new(r"C:\ws\a.txt"), 3));
        assert!(shared.delete_pending_at(std::ffi::OsStr::new(r"C:\ws\b.txt"), 3));
        assert_eq!(shared.pending, 1);
        assert_eq!(shared.deferred().len(), 1);
    }
}

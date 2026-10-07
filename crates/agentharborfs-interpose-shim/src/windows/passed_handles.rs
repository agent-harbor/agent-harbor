// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Workspace handles one process **passes** to another — by inheritance
//! (`CreateProcessW(bInheritHandles=TRUE)`) or with `DuplicateHandle` into
//! another process — keep what the shim knows about them
//! (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.8 "File identity").
//!
//! # Why
//!
//! A workspace handle is a real handle on the object's copy in the session
//! backstore, and what the shim adds to it — the workspace path, the
//! object's identity (`FdState::file_index`), the delete-on-close state —
//! lives in the opening process's `HandleMap`. A process that is handed the
//! handle has none of it: its `GetFileInformationByHandle` reported the
//! backstore copy's file index instead of the object's, and its close could
//! not complete a delete-on-close the owner asked for.
//!
//! # How (Windows-Interpose-Parity M3.10, extended)
//!
//! The owner **announces** each passed handle to the daemon
//! (`Request::AnnounceCrossProcessHandle`: the receiving process, the
//! handle's value there, and what the owner knows of it), and the receiver
//! **adopts** the announcement into its own map: in bulk when it connects
//! (`Request::ListCrossProcessHandlesForPid`) and for one handle on demand
//! (`Request::ResolveUnknownHandle`) — see `super::hooks::resolve_unknown_handle_via_daemon`.
//!
//! * `DuplicateHandle` or `NtDuplicateObject` into another process announces
//!   the duplicate (`super::hooks`' `NtDuplicateObject` hook, which both
//!   reach) — the kernel returns its value.
//! * Inheritance is announced by the `CreateProcess*` hooks
//!   ([`announce_inherited_handles`]) while the child is still suspended, so
//!   the child's first query sees them: every inheritable workspace handle,
//!   at the same value — an inherited handle keeps its value in the child
//!   ([`Inheritance`](https://learn.microsoft.com/windows/win32/procthread/inheritance)).
//!
//! # Adopting only the handle that was passed
//!
//! An announcement can name a handle the receiver does not have: a child
//! started with `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` inherits only the listed
//! handles
//! ([`UpdateProcThreadAttribute`](https://learn.microsoft.com/windows/win32/api/processthreadsapi/nf-processthreadsapi-updateprocthreadattribute)),
//! and the daemon keeps an announcement until the receiver disconnects, by
//! which time the value may name another object of the receiver's. Adopting
//! such an entry would give an unrelated handle a workspace path — and a
//! delete-on-close of that path. So an announcement carries the kernel's
//! identity of the passed handle's own object (its volume serial and file
//! index: the backstore copy's), and the receiver adopts it only for a handle
//! whose kernel identity is that one ([`adopt_passed_handle`]).
//!
//! # Learning that something was passed
//!
//! A process that has already connected does not otherwise learn that a
//! handle was duplicated into it later. A session-wide counter in a small
//! named section ([`announcement_generation`]) is incremented after every
//! duplication's announcement; a process that meets a handle it does not
//! know re-reads its announcements when the counter has moved since it last
//! read them. The announcement is acknowledged before the duplication call
//! returns the value, so it is in place before the receiver can be told the
//! value. When the section cannot be made, the shim falls back to the
//! sparse re-query schedule (`super::revalidate_cross_process_handles_lazy`).

use std::ffi::OsString;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use agentharborfs_proto::messages::{PassedHandleIdentity, Request, Response};
use windows_sys::Win32::Foundation::HANDLE;

use super::handle_map::{self, HandleKind};
use super::log::{Outcome, log_hook_str};

/// What an announcement says about a passed handle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PassedHandle {
    /// The owner's `fd_id` for it (a synthetic per-handle key for a file).
    pub fd_id: u64,
    /// The workspace path the owner opened.
    pub original_path: OsString,
    /// `0` for a file, `1` for a directory.
    pub kind: u8,
    /// The object's identity and the handle's own kernel identity.
    pub identity: PassedHandleIdentity,
}

/// The `(volume serial, file index)` the kernel reports for the object
/// `handle` itself is open on — for a workspace handle, its backstore copy.
/// `None` when the handle answers neither (it is not a file handle, or not a
/// valid handle in this process). Reads past the shim's own hooks, and keeps
/// the caller's last-error value.
pub(crate) fn kernel_identity(handle: HANDLE) -> Option<(u32, u64)> {
    use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    // Every hook passes straight through while the guard is held, so the
    // answer is the kernel's, not the identity the shim reports.
    let _guard = stackable_hooks::HookGuard::new();
    // SAFETY: reads the calling thread's last-error value.
    let last_error = unsafe { GetLastError() };
    // SAFETY: plain-data out structure.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is writable; an invalid `handle` only fails the call.
    let ok = unsafe { GetFileInformationByHandle(handle, &mut info) } != 0;
    // SAFETY: restores the value read above.
    unsafe { SetLastError(last_error) };
    if !ok {
        return None;
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    identity_is_known(info.dwVolumeSerialNumber, index)
        .then_some((info.dwVolumeSerialNumber, index))
}

/// An identity of all zeroes says nothing (an announcement made without
/// one, or a file system that reports none), so nothing may be adopted on
/// the strength of it.
fn identity_is_known(volume_serial: u32, file_index: u64) -> bool {
    volume_serial != 0 || file_index != 0
}

/// Whether a handle whose kernel identity is `actual` is the handle an
/// announcement carrying `identity` was made for.
fn is_the_announced_handle(identity: &PassedHandleIdentity, actual: Option<(u32, u64)>) -> bool {
    identity_is_known(identity.handle_volume_serial, identity.handle_file_index)
        && actual == Some((identity.handle_volume_serial, identity.handle_file_index))
}

/// Adopt the announcement `passed` for `handle` into this process's
/// `HandleMap`, so the handle hooks treat it as the owner's handle is
/// treated: it reports the object's identity, its final path is the
/// workspace path, and a delete-on-close completes. Returns whether `handle`
/// is now known — a handle already in the map is left as it is (a forked
/// child's copy of its parent's map already knows its inherited handles) —
/// and refuses an announcement whose handle identity is not `handle`'s
/// (module docs, "Adopting only the handle that was passed").
pub(crate) fn adopt_passed_handle(handle: HANDLE, passed: &PassedHandle) -> bool {
    let map = handle_map::get();
    if map.lookup_fd_id(handle).is_some() {
        return true;
    }
    if !is_the_announced_handle(&passed.identity, kernel_identity(handle)) {
        log_hook_str(
            "AdoptPassedHandle",
            None,
            Some(&passed.original_path.to_string_lossy()),
            "PassedHandle[not-this-handle]",
            Outcome::Ok,
        );
        return false;
    }
    let kind = if passed.kind == 1 {
        HandleKind::Directory
    } else {
        HandleKind::File
    };
    // A file's key is the owner's synthetic per-handle key, which can equal a
    // key of this process's own; key it by this process's handle instead. A
    // directory's is the daemon's stream id, which `DirRead` needs.
    let fd_id = if handle_map::is_synthetic_fd_id(passed.fd_id) {
        0
    } else {
        passed.fd_id
    };
    map.register(handle, passed.original_path.clone(), kind, fd_id);
    map.set_file_index(handle, passed.identity.file_index);
    log_hook_str(
        "AdoptPassedHandle",
        None,
        Some(&passed.original_path.to_string_lossy()),
        "PassedHandle[adopted]",
        Outcome::Ok,
    );
    true
}

/// What to announce for this process's workspace handle `source`: `None`
/// for a handle the shim did not open (nothing to pass on) or whose kernel
/// identity cannot be read (the receiver could not check it).
pub(crate) fn passed_handle_for(source: HANDLE) -> Option<PassedHandle> {
    let entry = handle_map::get().lookup(source)?;
    let kind = match entry.kind {
        HandleKind::File => 0u8,
        HandleKind::Directory => 1u8,
        // A find handle is the shim's own pointer, not a kernel handle.
        HandleKind::FindHandle => return None,
    };
    let (handle_volume_serial, handle_file_index) = kernel_identity(source)?;
    Some(PassedHandle {
        fd_id: entry.fd_id,
        original_path: entry.original_path,
        kind,
        identity: PassedHandleIdentity {
            file_index: entry.file_index,
            handle_volume_serial,
            handle_file_index,
        },
    })
}

/// Announce to the daemon that the workspace handle `passed` describes
/// ([`passed_handle_for`]) is `target_handle` in process `target_pid`. With
/// `signal`, then move the session's announcement counter, for a receiver
/// that is already running (module docs, "Learning that something was
/// passed"). Returns whether the daemon recorded it.
pub(crate) fn announce_passed_handle(
    passed: &PassedHandle,
    target_pid: u32,
    target_handle: u64,
    signal: bool,
) -> bool {
    let request = Request::announce_cross_process_handle(
        passed.fd_id,
        target_pid,
        target_handle,
        passed.original_path.to_string_lossy().into_owned().into_bytes(),
        passed.kind,
        passed.identity,
    );
    let recorded = matches!(
        super::hooks::send_daemon_request(request),
        Some(Ok(Response::AnnounceCrossProcessHandleAck(_)))
    );
    if recorded && signal {
        if let Some(generation) = announcement_generation() {
            generation.fetch_add(1, Ordering::AcqRel);
        }
    }
    recorded
}

/// Announce every inheritable workspace handle of this process to the child
/// `child_pid`, which was created with `bInheritHandles=TRUE` and has not
/// run yet: an inherited handle has the same value in the child. The child's
/// first daemon query adopts them, checking each against the handle it
/// actually has, so a handle the child did not inherit (a
/// `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` launch) is not adopted. Returns how
/// many were announced.
pub(crate) fn announce_inherited_handles(child_pid: u32) -> usize {
    use windows_sys::Win32::Foundation::{GetHandleInformation, HANDLE_FLAG_INHERIT};
    let mut announced = 0;
    for handle in handle_map::get().handles() {
        let mut flags = 0u32;
        // SAFETY: `flags` is writable; an invalid handle only fails the call.
        let inheritable = unsafe { GetHandleInformation(handle, &mut flags) } != 0
            && flags & HANDLE_FLAG_INHERIT != 0;
        // The child has not run, so its first query will see these; no
        // running process needs to be told.
        if !inheritable {
            continue;
        }
        let Some(passed) = passed_handle_for(handle) else {
            continue;
        };
        if announce_passed_handle(&passed, child_pid, handle as usize as u64, false) {
            announced += 1;
        }
    }
    if announced > 0 {
        log_hook_str(
            "CreateProcess",
            Some(&format!("child_pid={child_pid} handles={announced}")),
            None,
            "PassedHandle[inherited-announce]",
            Outcome::Ok,
        );
    }
    announced
}

// ─── The session's announcement counter ─────────────────────────────────

/// The PID that opened [`GENERATION_CELL`]: a Cygwin/MSYS2 fork child
/// inherits this memory but not the parent's mapped view, and must map the
/// section again.
static GENERATION_PID: AtomicU32 = AtomicU32::new(0);
/// The mapped counter's address in [`GENERATION_PID`], or `0` when the
/// section could not be made (then there is no counter in this process).
static GENERATION_CELL: AtomicUsize = AtomicUsize::new(0);
static GENERATION_INIT: Mutex<()> = Mutex::new(());

/// The generation this process last read its announcements at, and the PID
/// that read them (a forked child has read nothing).
static SEEN_GENERATION: AtomicU64 = AtomicU64::new(0);
static SEEN_PID: AtomicU32 = AtomicU32::new(0);

/// The name of the session's counter section for the daemon pipe
/// `pipe_name`: one per session, in the session's local namespace
/// ([Kernel object namespaces](https://learn.microsoft.com/windows/win32/termserv/kernel-object-namespaces)).
pub(crate) fn generation_section_name(pipe_name: &str) -> String {
    // FNV-1a: a stable, dependency-free digest of the pipe name, which is
    // unique to the session's daemon.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in pipe_name.to_ascii_lowercase().bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!(r"Local\agentharborfs-passed-handles-{hash:016x}")
}

/// The session's announcement counter, mapped into this process on first
/// use; `None` when this process is not in a session or the section cannot
/// be made or mapped.
pub(crate) fn announcement_generation() -> Option<&'static AtomicU64> {
    let pid = std::process::id();
    if GENERATION_PID.load(Ordering::Acquire) != pid {
        let _init = GENERATION_INIT.lock().unwrap_or_else(|p| p.into_inner());
        if GENERATION_PID.load(Ordering::Acquire) != pid {
            let cell = super::daemon_pipe_name()
                .map(|pipe| map_generation_section(&generation_section_name(pipe)))
                .unwrap_or(0);
            GENERATION_CELL.store(cell, Ordering::Release);
            GENERATION_PID.store(pid, Ordering::Release);
        }
    }
    let cell = GENERATION_CELL.load(Ordering::Acquire);
    // SAFETY: a non-zero cell is the 8-byte-aligned start of a view this
    // process mapped and never unmaps.
    (cell != 0).then(|| unsafe { &*(cell as *const AtomicU64) })
}

/// Open or create the named section `name` and map its counter; the view's
/// address, or `0`. The section and view live as long as the process.
fn map_generation_section(name: &str) -> usize {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE,
    };
    let _guard = stackable_hooks::HookGuard::new();
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is NUL-terminated; a page-file-backed section of 8 bytes.
    let section = unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            std::ptr::null(),
            PAGE_READWRITE,
            0,
            8,
            wide.as_ptr(),
        )
    };
    if section.is_null() {
        return 0;
    }
    // SAFETY: `section` is a live section of at least 8 bytes.
    let view = unsafe { MapViewOfFile(section, FILE_MAP_ALL_ACCESS, 0, 0, 8) };
    // The section handle is deliberately kept open: the counter must outlive
    // every process that announces into it.
    view.Value as usize
}

/// The counter's value now, to be recorded with [`mark_announcements_read`]
/// once the announcements have been read; `None` without a counter.
pub(crate) fn generation_now() -> Option<u64> {
    announcement_generation().map(|cell| cell.load(Ordering::Acquire))
}

/// Record that this process read its announcements at `generation`.
pub(crate) fn mark_announcements_read(generation: u64) {
    SEEN_GENERATION.store(generation, Ordering::Release);
    SEEN_PID.store(std::process::id(), Ordering::Release);
}

/// Whether a handle may have been passed to this process since it last read
/// its announcements: `Some(true)` when the counter moved (or this process
/// never read them), `Some(false)` when it did not, `None` without a counter.
pub(crate) fn announcements_may_be_unread() -> Option<bool> {
    let now = generation_now()?;
    Some(
        SEEN_PID.load(Ordering::Acquire) != std::process::id()
            || SEEN_GENERATION.load(Ordering::Acquire) != now,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsRawHandle;

    fn identity(serial: u32, index: u64, file_index: u64) -> PassedHandleIdentity {
        PassedHandleIdentity {
            file_index,
            handle_volume_serial: serial,
            handle_file_index: index,
        }
    }

    #[test]
    fn only_the_handle_an_announcement_names_is_adopted() {
        let dir = tempfile::tempdir().expect("tempdir");
        let a = std::fs::File::create(dir.path().join("a.txt")).expect("a");
        let b = std::fs::File::create(dir.path().join("b.txt")).expect("b");
        let (ha, hb) = (a.as_raw_handle() as HANDLE, b.as_raw_handle() as HANDLE);
        let (serial, index) = kernel_identity(ha).expect("a file handle has a kernel identity");
        assert_ne!(
            kernel_identity(hb),
            Some((serial, index)),
            "two files, two identities"
        );
        let announced = identity(serial, index, 0x8000_0000_0042);
        assert!(is_the_announced_handle(&announced, kernel_identity(ha)));
        // Another object at the announced value: not the handle that was
        // passed (a handle-list launch, or a value reused after a close).
        assert!(!is_the_announced_handle(&announced, kernel_identity(hb)));
        // No handle at the value at all.
        let invalid = 0x7FFF_FFF0usize as HANDLE;
        assert_eq!(kernel_identity(invalid), None);
        assert!(!is_the_announced_handle(
            &announced,
            kernel_identity(invalid)
        ));
        // An announcement without a handle identity names nothing.
        assert!(!is_the_announced_handle(&identity(0, 0, 7), Some((0, 0))));
    }

    #[test]
    fn an_adopted_handle_reports_the_objects_identity_under_its_own_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = std::fs::File::create(dir.path().join("passed.txt")).expect("file");
        let other = std::fs::File::create(dir.path().join("other.txt")).expect("other");
        let handle = file.as_raw_handle() as HANDLE;
        let (serial, index) = kernel_identity(handle).expect("kernel identity");
        // The owner's synthetic key for its own handle value 0x1234.
        let owners_key = 0x1234u64 | (1u64 << 63);
        let passed = PassedHandle {
            fd_id: owners_key,
            original_path: OsString::from(r"C:\ws\passed.txt"),
            kind: 0,
            identity: identity(serial, index, 0x6000_0000_0000_0099),
        };
        // Announced for another object: refused, nothing registered.
        let wrong = other.as_raw_handle() as HANDLE;
        assert!(!adopt_passed_handle(wrong, &passed));
        assert!(handle_map::get().lookup(wrong).is_none());

        assert!(adopt_passed_handle(handle, &passed));
        let map = handle_map::get();
        let entry = map.lookup(handle).expect("adopted");
        assert_eq!(entry.original_path, OsString::from(r"C:\ws\passed.txt"));
        assert_eq!(entry.kind, HandleKind::File);
        assert_eq!(map.file_index(handle), 0x6000_0000_0000_0099);
        assert_ne!(
            entry.fd_id, owners_key,
            "a file is keyed by this process's handle, not the owner's synthetic key"
        );
        assert!(handle_map::is_synthetic_fd_id(entry.fd_id));
        // Adopting again leaves the entry as it is.
        assert!(adopt_passed_handle(handle, &passed));
        assert_eq!(map.refcount_of(entry.fd_id), Some(1));
        map.unregister(handle);
    }

    #[test]
    fn a_handle_the_shim_did_not_open_is_not_announced() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = std::fs::File::create(dir.path().join("host.txt")).expect("file");
        assert_eq!(passed_handle_for(file.as_raw_handle() as HANDLE), None);
    }

    #[test]
    fn a_registered_handle_is_announced_with_its_object_and_kernel_identities() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = std::fs::File::create(dir.path().join("ws.txt")).expect("file");
        let handle = file.as_raw_handle() as HANDLE;
        let map = handle_map::get();
        map.register(handle, OsString::from(r"C:\ws\ws.txt"), HandleKind::File, 0);
        map.set_file_index(handle, 0x6000_0000_0000_0123);
        let passed = passed_handle_for(handle).expect("a workspace handle is passed on");
        assert_eq!(passed.original_path, OsString::from(r"C:\ws\ws.txt"));
        assert_eq!(passed.kind, 0);
        assert_eq!(passed.identity.file_index, 0x6000_0000_0000_0123);
        assert_eq!(
            Some((
                passed.identity.handle_volume_serial,
                passed.identity.handle_file_index
            )),
            kernel_identity(handle)
        );
        map.unregister(handle);
    }

    #[test]
    fn the_counter_section_is_named_per_session() {
        let a = generation_section_name(r"\\.\pipe\agentharborfs-interpose-1");
        assert_eq!(
            a,
            generation_section_name(r"\\.\PIPE\AgentHarborFS-Interpose-1")
        );
        assert_ne!(
            a,
            generation_section_name(r"\\.\pipe\agentharborfs-interpose-2")
        );
        assert!(a.starts_with(r"Local\agentharborfs-passed-handles-"));
    }

    #[test]
    fn a_counter_section_is_shared_by_every_mapping_of_its_name() {
        let name = generation_section_name(&format!("unit-test-{}", std::process::id()));
        let (a, b) = (map_generation_section(&name), map_generation_section(&name));
        assert_ne!(a, 0);
        assert_ne!(b, 0);
        // SAFETY: both are live views of the same 8-byte section.
        let (a, b) = unsafe { (&*(a as *const AtomicU64), &*(b as *const AtomicU64)) };
        let before = b.load(Ordering::Acquire);
        a.fetch_add(1, Ordering::AcqRel);
        assert_eq!(b.load(Ordering::Acquire), before + 1);
    }
}

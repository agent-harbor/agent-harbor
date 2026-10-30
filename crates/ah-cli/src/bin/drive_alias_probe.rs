// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Windows-only test-helper binary (see the `[[bin]]` block in
// `crates/ah-cli/Cargo.toml`). Its stdout is the wire signal the integration
// test parses. It runs inside a sandboxed child (no tracing subscriber), so
// opt out of the workspace `println!` ban at the file level.
#![allow(clippy::disallowed_methods)]

//! `drive_alias_probe` — does a drive-letter alias defined **inside** the
//! sandbox (`subst`, `DefineDosDevice`) work as it does on a normal system?
//!
//! `Local-Sandboxing-on-Windows.md` § 1.2 virtualizes such an alias as an
//! entry in the session's private device map (§ 5.8), owned by the session,
//! with every path through it classified by where it leads. This probe is the
//! in-sandbox half of milestone M5 of
//! `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org`:
//! `e2e_windows_sandbox_drive_aliases_*` in
//! `crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs` run it as
//! several separate processes, so an alias one process defines is used by
//! others after it has exited.
//!
//! Subcommands (each prints `KEY=OK[:detail]` or `KEY=ERR:<win32 code>`):
//!
//! * `guard` — `ALIAS_GUARD=present version=<n>` when the injected interpose
//!   shim intercepts `DefineDosDevice` (exit 0), `ALIAS_GUARD=absent`
//!   (exit 3) otherwise. **Every caller checks this before defining an
//!   alias**: without the shim, `DefineDosDevice` is serviced by CSRSS in the
//!   logon session's device map — the host's — which a test must never touch.
//! * `define <key> <flags-hex> <letter> <target|->` — `DefineDosDeviceW`.
//! * `query <key> <letter>` — `QueryDosDeviceW`; every name it returns,
//!   joined with `|`.
//! * `read <key> <path>` / `write <key> <path> <payload>`.
//! * `ops <key> <dir>` — a fixed battery of operations under `<dir>` (read,
//!   attributes, write + read back, mkdir, rename, delete, listing, a read
//!   relative to `<dir>` as the current directory, and the final path of an
//!   open handle). Run once through an alias and once through the real path
//!   of an identical directory, the two outputs must agree line for line.
//! * `sequence <key> <letter> <target> <subst-exe>` — first touch
//!   `<letter>\` while the letter names nothing, then run `subst <letter>
//!   <target>` as a child and write `<letter>\<key>.txt` from this same,
//!   still-running process: a process that looked at a letter before another
//!   process defined it must see the new alias.
//! * `nt-link <key> <letter> <target>` — `NtCreateSymbolicLinkObject` of
//!   `\??\<letter>`, then a read of `<letter>\seed.txt` through it.
//! * `volume <key> <letter> <path>` — every API that reports which device or
//!   volume a drive letter names, for `<letter>` and for `<path>` on it.
//!   Run once on the host and once in the sandbox, the two outputs must agree
//!   (`Local-Sandboxing-on-Windows.md` § 1.2, § 5.8): `QueryDosDeviceW` /
//!   `QueryDosDeviceA` (all names, and with a buffer too small for them),
//!   `NtQuerySymbolicLinkObject` on `\??\<letter>`, the drive letter's entries
//!   in the `QueryDosDeviceW(NULL)` listing,
//!   `GetVolumeNameForVolumeMountPointW`, `GetVolumePathNameW`,
//!   `GetDriveTypeW` and `GetLogicalDrives`; and what the volume says about
//!   itself — `GetVolumeInformationW` (and with a file-system name buffer too
//!   small for the name), `GetVolumeInformationByHandleW` on `<path>`,
//!   `GetDiskFreeSpaceW`, `GetDiskFreeSpaceExW`, and
//!   `NtQueryVolumeInformationFile` on the root and on `<path>` for the
//!   volume, size, device, attribute, full-size, sector-size and extended
//!   full-size classes (and the volume and attribute classes with a
//!   buffer too small for their names). A key ending `_FLAGS` holds `FILE_*`
//!   feature flags and one ending `_FREE` an amount of free space in bytes;
//!   the e2e test compares those by kind and every other key exactly.
//! * `features <key> <dir>` — try each file-system feature a `FILE_*` flag
//!   advertises (case-preserved and Unicode names, ACLs, named streams,
//!   reparse points, sparse files, hard links, object IDs, compression,
//!   extended attributes, open by file ID, POSIX unlink) on new files in
//!   `<dir>`: `<key>_<FLAG>=OK`, `FAIL:<what>` (the calls succeeded but the
//!   feature did not do what it promises) or `ERR:<code>`.
//! * `identity <key> <label>=<path>…` — every identity a program can read
//!   for the object each path names (`Local-Sandboxing-on-Windows.md` § 5.8
//!   "File identity"): `<key>_<label>_LISTED` (the `FileId` of the parent
//!   directory's `FileIdBothDirectoryInfo` listing, read before the object
//!   is opened), `_LISTED128` (the 128-bit `FileId` of its
//!   `FileIdExtdDirectoryInfo` listing), and on one handle `_INFO`
//!   (`GetFileInformationByHandle`:
//!   `<volume serial>:<file index>`), `_ID128` (`FileIdInfo`:
//!   `<volume serial>:<128-bit id>`) and `_INTERNAL`
//!   (`FileInternalInformation`).
//! * `crt <key> <dir>` — does every C runtime open entry (msvcrt.dll's and
//!   the UCRT's `_open`, `_wopen`, `_sopen`, `_wsopen`, `_sopen_s`,
//!   `_wsopen_s`, `fopen`, `_wfopen`) of the objects in `<dir>` report what
//!   the same open reports outside the sandbox: the identity of its handle
//!   (against a `CreateFileW` handle's), its inheritability, the last-error
//!   value a success leaves, `errno` / `_doserrno` of a failure, and what
//!   is left of a file it creates read-only, `_O_TEMPORARY` or
//!   `_O_SHORT_LIVED` once it is closed; and does every directory and
//!   file-management entry (`_mkdir`, `_rmdir`, `_unlink`, `remove`,
//!   `rename`, `_chmod`, `_access`, the `stat` family, narrow and wide)
//!   succeed or fail as there, with the same `errno` / `_doserrno` / last
//!   error, and leave what it leaves there. See `crt` and `crt_manage` for
//!   the keys.
//! * `by-name <key> <label>=<path>…` — what a query of each object **by
//!   name** reports — `GetFileInformationByName` and
//!   `NtQueryInformationByName` in each class they take (Python ≥ 3.12's
//!   `os.stat` asks them first), with a buffer too short and a class they do
//!   not take — and what the same classes report on a handle of the object.
//!   `pending:<path>` reads it while a delete is pending. See `by_name`.
//! * `meta <key> <dir>` — does every way a program reads an object's size,
//!   allocation size and four times — the finds (`FindFirstFileW`,
//!   `FindFirstFileExW` at both levels, `FindFirstFileA`), every
//!   `NtQueryDirectoryFile` class that carries them and
//!   `NtQueryDirectoryFileEx`, `GetFileAttributesExW`,
//!   `NtQueryFullAttributesFile` — report what an open of it reports
//!   (`FileBasicInfo`, `FileStandardInfo`), for a host file, files the
//!   process truncates, extends, appends to, overwrites, creates and closes,
//!   and creates and keeps open, a directory and a junction in `<dir>`? See
//!   `meta` for the objects and keys.
//! * `listing-access <key> <dir>` — when an open, a create and a listing
//!   of a directory move its times, and whether a listing
//!   through a handle holds what was made after the open. See
//!   `listing_access`.
//! * `dots <key> <label>=<path>…` — where each directory's listing holds
//!   `.` and `..` (every finds and directory-query route, every pattern
//!   that matches them, one entry per call) and what those entries report;
//!   `removed:<path>` lists a directory through an open of it after it is
//!   removed. See `dots`.
//! * `times <key> <path>` — the four times (creation, access, write,
//!   change; hexadecimal) `NtQueryInformationByName(FileStatInformation)`
//!   reports for `<path>`, opening nothing: `<key>=<c>,<a>,<w>,<ch>`.
//! * `create2 <key> <dir>` — does a `CreateFile2` open do everything its
//!   `CREATEFILE2_EXTENDED_PARAMETERS` ask (attributes of a new file, the
//!   refusal of a hidden file replaced without naming it, delete-on-close,
//!   backup semantics, inheritance, a template file, `dwSize`), as the same
//!   `CreateFileW` open does and as both do outside the sandbox. See
//!   `create2` for the keys.
//! * `handoff <key> <path>` — does a process handed a handle on `path` by
//!   another read the identity its owner reads (§ 5.8 "File identity")?
//!   `<key>_OWNER_{INFO,ID128,INTERNAL}` for this process's handle, then
//!   `<key>_<HOW>_{INFO,ID128,INTERNAL}` from a child given a handle
//!   `<HOW>`: `INHERIT_OPEN` (opened inheritable), `INHERIT_SET` (made
//!   inheritable with `SetHandleInformation`), `DUP_SUSPENDED`
//!   (`DuplicateHandle` into a child created suspended) and `DUP_RUNNING`
//!   (into a running child that has used the workspace); `<key>_<HOW>` is
//!   the child's exit. The child half is `handle-identity <k> <handle|->
//!   [<path> <event>]`.
//! * `handoff-move <key> <dir> <other>` — does a handle this process gives
//!   up (moved into another process or within this one with
//!   `DUPLICATE_CLOSE_SOURCE`, or closed while a duplicate lives on — through
//!   `DuplicateHandle` and through `NtDuplicateObject`) leave
//!   anything behind at its value? Opens `<other>` (or another file in
//!   `<dir>`) until an open lands on the freed value and reports what that
//!   handle names and what a rename or a close through it does; see
//!   `handoff_move` for the keys.
//! * `handoff-link <key>=<path>…` — does a process handed a handle on a
//!   link opened as itself (`FILE_FLAG_OPEN_REPARSE_POINT`) —
//!   inherited, or duplicated or moved with `DuplicateHandle` and
//!   `NtDuplicateObject` — see the link its owner sees: its attributes,
//!   reparse tag and reparse data, identity, final path and a listing
//!   through it? See `handoff_link` for the keys; the child half is
//!   `link-handle <first class> [WARM=<event>,<path>] <k>=<handle|->…`.
//! * `handoff-delete <key> <dir>` — does a delete pending on a handle (a
//!   delete disposition, or a `FILE_FLAG_DELETE_ON_CLOSE` open) travel with
//!   the handle into another process — inherited, or duplicated or moved
//!   with `DuplicateHandle` and `NtDuplicateObject` — so the file or empty
//!   directory goes when the last handle anywhere closes? See
//!   `handoff_delete` for the names and keys; the child half is
//!   `hold-handle <k> <handle|-> <close|exit|cancel>`.
//! * `delete-pending <key> <dir>` — what every path-based call reports for
//!   a file or an empty directory with a delete pending — a delete
//!   disposition held by this process, by a child it was passed to, read
//!   from this process or another; cancelled; a `FILE_FLAG_DELETE_ON_CLOSE`
//!   open, alone or closed while another open holds the object; a
//!   disposition (with POSIX semantics or not) set through one open while
//!   another holds it — in this process, in a child, through a handle
//!   passed to a child; cancelled through the other open. See
//!   `delete_pending` for the names and keys; the child halves are
//!   `hold-handle`, `keep-open`, `mark-close` and
//!   `pending-reads <k> <path> <spare> <F|D> <0|1|2>`.
//! * `surviving-handle <key> <dir>` — does an open of a file or a
//!   directory keep working — every query, read, write, size and time
//!   change, flush, listing, relative create and rename through it — once
//!   its name is taken from under it by a POSIX-semantics delete through
//!   another open, `DeleteFileW` / `RemoveDirectoryW`, a rename through
//!   another open, or (a file) another file renamed onto it with POSIX
//!   semantics? See `surviving_handle` for the names and keys.
//! * `replace <key> <path> <CREATE_ALWAYS|TRUNCATE_EXISTING|SUPERSEDE>
//!   <attributes-hex> <payload>` — replace the existing file `path` with an
//!   overwriting disposition and the given `FILE_ATTRIBUTE_*` bits, write
//!   `payload`, and report the open, the content, the attributes and whether
//!   the file is still the one it was (`Local-Sandboxing-on-Windows.md`
//!   § 1.2; WinFsp's `Overwrite`). Run once on the host and once in the
//!   sandbox on identical files, the outputs must agree.
//! * `open (<key> <path> <how>)…` — for each triple, in order: open `path`
//!   with the disposition `how` (a
//!   `CreateFileW` one: `CREATE_NEW`, `CREATE_ALWAYS`, `OPEN_EXISTING`,
//!   `OPEN_ALWAYS`, `TRUNCATE_EXISTING`; or an `NtCreateFile` one:
//!   `FILE_SUPERSEDE`, `FILE_OPEN`, `FILE_CREATE`, `FILE_OPEN_IF`,
//!   `FILE_OVERWRITE`, `FILE_OVERWRITE_IF`) and report what the call says
//!   it did: the last-error value of a successful `CreateFileW`
//!   (`ERROR_ALREADY_EXISTS` or 0) or the `IoStatusBlock.Information` of a
//!   successful `NtCreateFile` (`FILE_SUPERSEDED`, `FILE_OPENED`,
//!   `FILE_CREATED`, `FILE_OVERWRITTEN`); a failure's code otherwise. The
//!   pseudo-disposition `WRITE` writes `BRANCH` into `path` instead (as
//!   `write` does), and `READ` reports what `path` holds afterwards (as
//!   `read` does) — what an open left of a file's content. One process runs
//!   a whole matrix: a sandboxed process costs far more to start than its
//!   opens.
//! * `attrs <step> <prefix>=<path>…` — for each path, every way a program
//!   reads its `FILE_ATTRIBUTE_*` bits, keyed `<prefix>_<step>_…`:
//!   `GetFileAttributesW`, `GetFileAttributesExW`, `FindFirstFileW`, a
//!   `FileIdBothDirectoryInfo` listing of the parent,
//!   `GetFileInformationByHandle` and `FileBasicInfo` on a handle.
//! * `setattrs <prefix>=<API|BASIC>=<attributes-hex>=<path>…` — set them with
//!   `SetFileAttributesW` or `SetFileInformationByHandle(FileBasicInfo)`,
//!   keyed `<prefix>_SET`.
//! * `semantics <prefix>=<path>…` — what the attributes decide, keyed
//!   `<prefix>_SEM_…`: a write open, a read open, a delete-on-close and
//!   `DeleteFileW` (refused for a read-only file on NTFS), a file added to a
//!   directory.
//! * `link <key> <path>` — how the link `path` is reported — its
//!   `FindFirstFileW` entry, `FileAttributeTagInfo` and
//!   `FSCTL_GET_REPARSE_POINT` on the link itself — and what a
//!   `FileIdBothDirectoryInfo` listing through it returns.
//! * `list <key> <dir>` — the names `FindFirstFileW` lists in `<dir>`,
//!   sorted and joined with `,`.
//! * `delete <key> <path>` — `DeleteFileW`.
//! * `rename <key> <from> <to>` — `MoveFileExW(from, to, 0)`: a rename that
//!   neither replaces an existing name nor copies across volumes.
//! * `rmdir <key> <path>` — `RemoveDirectoryW`.
//! * `mkdir <key> <path>` — `CreateDirectoryW`.
//! * `rmdir-disposition <key> <path> [info|info-ex|nt|nt-ex|on-close]` —
//!   remove a directory through its handle, as the native API (and
//!   MSYS/Cygwin `rmdir`) does: open it for `DELETE`, set a delete
//!   disposition through the named API (`<key>_SET`) — or open it
//!   `FILE_DELETE_ON_CLOSE` (`on-close`) —, close, and report whether the
//!   name is still there (`<key>_AFTER`, its attributes or `ERR:2`).
//! * `missing <key> <path> <spare>` — every path-based call a program makes
//!   on a name, run on `path`, which does not exist
//!   (`Local-Sandboxing-on-Windows.md` § 1.2). Windows tells a missing
//!   *name* (`ERROR_FILE_NOT_FOUND`, `STATUS_OBJECT_NAME_NOT_FOUND`) from a
//!   missing *path* — a component before the last that is not there or is
//!   not a directory (`ERROR_PATH_NOT_FOUND`, `STATUS_OBJECT_PATH_NOT_FOUND`)
//!   — and `mkdir -p`, build scripts and runtimes branch on the difference.
//!   Keys `<key>_<CALL>`: `FIND_IN` (`FindFirstFileW` of `<path>\*`), `FIND`
//!   (`FindFirstFileW` of `<path>`), `ATTRS` (`GetFileAttributesW`),
//!   `ATTRS_EX` (`GetFileAttributesExW`), `OPEN` (`CreateFileW`
//!   `OPEN_EXISTING`, backup semantics), `NT_OPEN` / `NT_OPEN_DIR`
//!   (`NtOpenFile`, the second with `FILE_DIRECTORY_FILE`), `NT_ATTRS`
//!   (`NtQueryAttributesFile`), `RMDIR` (`RemoveDirectoryW`), `DELETE`
//!   (`DeleteFileW`), `MOVE_FROM` (`MoveFileExW` of `<path>` to a free name
//!   beside `<spare>`), and the calls that make `<path>`, each undone when it
//!   succeeds: `MOVE_TO` (`MoveFileExW` of the existing file `<spare>` to
//!   `<path>`), `MKDIR` (`CreateDirectoryW`), `CREATE_NEW` (`CreateFileW`
//!   `CREATE_NEW`) and `NT_CREATE` (`NtCreateFile` `FILE_CREATE`). A Win32
//!   failure is `ERR:<code>`, an NT one `ERR:<NTSTATUS hex>`.
//! * `batch <subcommand> <args>… [; <subcommand> <args>…]…` — run each
//!   `;`-separated call in turn in this one process, as if each had been
//!   its own invocation, and print what each prints. The exit status is the
//!   first non-zero one a call returns (0 when none does); every call runs
//!   regardless. A test that makes dozens of single-operation calls in a
//!   row makes them here: a process start inside a sandbox costs far more
//!   than the operations (on a loaded host, 1–5 s each; see
//!   `Local-Sandboxing-on-Windows.md` § 22, "Evidence a stopped test
//!   leaves"). Only calls that keep nothing for a later call belong in one
//!   batch — the single-operation subcommands (`read`, `write`, `list`,
//!   `delete`, `rename`, `rmdir`, `mkdir`, `open`, `missing`,
//!   `rmdir-disposition`) close every handle they open before they return,
//!   and the shim keeps no per-path state between calls. `batch` does not
//!   nest, and a call that must observe what *another* process left belongs
//!   in a separate invocation.

#[cfg(not(target_os = "windows"))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(1)
}

#[cfg(target_os = "windows")]
fn main() -> std::process::ExitCode {
    win::main()
}

#[cfg(target_os = "windows")]
mod win {
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE, SetLastError, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateDirectoryW, CreateFileW, DefineDosDeviceW, DeleteFileW, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FindClose, FindFirstFileW, FindNextFileW,
        GetFileAttributesW, GetFinalPathNameByHandleW, INVALID_FILE_ATTRIBUTES, MoveFileExW,
        OPEN_EXISTING, QueryDosDeviceW, ReadFile, WIN32_FIND_DATAW, WriteFile,
    };
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    use windows_sys::Win32::System::ProcessStatus::EnumProcessModules;
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, GetCurrentProcess, GetExitCodeProcess, PROCESS_INFORMATION, STARTUPINFOW,
        WaitForSingleObject,
    };

    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const CREATE_ALWAYS: u32 = 2;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;

    fn to_wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    fn last_error() -> u32 {
        // SAFETY: reads the calling thread's last-error value.
        unsafe { GetLastError() }
    }

    /// The injected interpose shim's alias-guard version, looked up as the
    /// exported `agentharborfs_alias_guard_version` symbol in any module
    /// loaded into this process. `None` when no loaded module exports it.
    fn alias_guard_version() -> Option<u32> {
        let mut modules = vec![std::ptr::null_mut(); 1024];
        let mut needed = 0u32;
        // SAFETY: the buffer is writable for `modules.len()` handles.
        let ok = unsafe {
            EnumProcessModules(
                GetCurrentProcess(),
                modules.as_mut_ptr(),
                (modules.len() * std::mem::size_of::<windows_sys::Win32::Foundation::HMODULE>())
                    as u32,
                &mut needed,
            )
        };
        if ok == 0 {
            return None;
        }
        let count = (needed as usize
            / std::mem::size_of::<windows_sys::Win32::Foundation::HMODULE>())
        .min(modules.len());
        for module in &modules[..count] {
            // SAFETY: `module` is a live module handle of this process.
            let proc = unsafe {
                GetProcAddress(
                    *module,
                    c"agentharborfs_alias_guard_version".as_ptr().cast(),
                )
            };
            if let Some(f) = proc {
                // SAFETY: the shim exports it as `extern "C" fn() -> u32`.
                let f: extern "C" fn() -> u32 = unsafe { std::mem::transmute(f) };
                return Some(f());
            }
        }
        None
    }

    fn open(path: &str, access: u32, disposition: u32) -> Result<HANDLE, u32> {
        let wide = to_wide(path);
        // SAFETY: `wide` is NUL-terminated and outlives the call.
        let h = unsafe {
            CreateFileW(
                wide.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                disposition,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            Err(last_error())
        } else {
            Ok(h)
        }
    }

    fn read_file(path: &str) -> Result<String, u32> {
        let h = open(path, GENERIC_READ, OPEN_EXISTING)?;
        let mut buf = vec![0u8; 4096];
        let mut read = 0u32;
        // SAFETY: `h` is a live handle; the buffer is writable for its length.
        let ok = unsafe {
            ReadFile(
                h,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut read,
                std::ptr::null_mut(),
            )
        };
        let err = last_error();
        // SAFETY: closes the handle opened above.
        unsafe { CloseHandle(h) };
        if ok == 0 {
            return Err(err);
        }
        Ok(String::from_utf8_lossy(&buf[..read as usize]).into_owned())
    }

    fn write_file(path: &str, payload: &[u8]) -> Result<(), u32> {
        let h = open(path, GENERIC_WRITE, CREATE_ALWAYS)?;
        let mut written = 0u32;
        // SAFETY: `h` is a live handle; the payload is readable for its length.
        let ok = unsafe {
            WriteFile(
                h,
                payload.as_ptr(),
                payload.len() as u32,
                &mut written,
                std::ptr::null_mut(),
            )
        };
        let err = last_error();
        // SAFETY: closes the handle opened above.
        unsafe { CloseHandle(h) };
        if ok == 0 {
            return Err(err);
        }
        Ok(())
    }

    /// `GetFinalPathNameByHandleW(VOLUME_NAME_DOS)` of `path` opened for read.
    fn final_path(path: &str) -> Result<String, u32> {
        let h = open(path, GENERIC_READ, OPEN_EXISTING)?;
        let mut buf = vec![0u16; 1024];
        // SAFETY: `h` is live; the buffer length is passed in characters.
        let len = unsafe { GetFinalPathNameByHandleW(h, buf.as_mut_ptr(), buf.len() as u32, 0) };
        let err = last_error();
        // SAFETY: closes the handle opened above.
        unsafe { CloseHandle(h) };
        if len == 0 || len as usize >= buf.len() {
            return Err(err);
        }
        Ok(String::from_utf16_lossy(&buf[..len as usize]))
    }

    /// Names `FindFirstFileW(<dir>\*)` lists (without `.` / `..`), sorted.
    fn list(dir: &str) -> Result<Vec<String>, u32> {
        let pattern = to_wide(&format!(r"{}\*", dir.trim_end_matches('\\')));
        // SAFETY: an all-zero WIN32_FIND_DATAW is a valid output buffer.
        let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        // SAFETY: `pattern` is NUL-terminated; `data` is writable.
        let h = unsafe { FindFirstFileW(pattern.as_ptr(), &mut data) };
        if h == INVALID_HANDLE_VALUE {
            return Err(last_error());
        }
        let mut names = Vec::new();
        loop {
            let len = data.cFileName.iter().position(|&c| c == 0).unwrap_or(data.cFileName.len());
            let name = String::from_utf16_lossy(&data.cFileName[..len]);
            if name != "." && name != ".." {
                names.push(name);
            }
            // SAFETY: `h` is a live find handle; `data` is writable.
            if unsafe { FindNextFileW(h, &mut data) } == 0 {
                break;
            }
        }
        // SAFETY: closes the find handle opened above.
        unsafe { FindClose(h) };
        names.sort();
        Ok(names)
    }

    fn query(letter: &str) -> Result<String, u32> {
        let wide = to_wide(letter);
        let mut buf = vec![0u16; 4096];
        // SAFETY: `wide` is NUL-terminated; the buffer length is in characters.
        let len = unsafe { QueryDosDeviceW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        if len == 0 {
            return Err(last_error());
        }
        let names: Vec<String> = buf[..len as usize]
            .split(|&c| c == 0)
            .filter(|s| !s.is_empty())
            .map(String::from_utf16_lossy)
            .collect();
        Ok(names.join("|"))
    }

    fn print_result<T: std::fmt::Display>(key: &str, result: Result<T, u32>) {
        match result {
            Ok(detail) => {
                let detail = detail.to_string();
                if detail.is_empty() {
                    println!("{key}=OK");
                } else {
                    println!("{key}=OK:{detail}");
                }
            }
            Err(code) => println!("{key}=ERR:{code}"),
        }
    }

    fn bool_result(ok: i32) -> Result<String, u32> {
        if ok == 0 {
            Err(last_error())
        } else {
            Ok(String::new())
        }
    }

    /// The operation battery of `ops`. Every key is relative to `<key>_`.
    fn ops(key: &str, dir: &str) {
        let dir = dir.trim_end_matches('\\');
        let p = |name: &str| format!(r"{dir}\{name}");
        print_result(&format!("{key}_READ"), read_file(&p("seed.txt")));
        let wide_seed = to_wide(&p("seed.txt"));
        // SAFETY: `wide_seed` is NUL-terminated.
        let attrs = unsafe { GetFileAttributesW(wide_seed.as_ptr()) };
        if attrs == INVALID_FILE_ATTRIBUTES {
            println!("{key}_ATTR=ERR:{}", last_error());
        } else {
            println!("{key}_ATTR=OK:{attrs:#x}");
        }
        print_result(
            &format!("{key}_WRITE"),
            write_file(&p("new.txt"), b"NEW").map(|()| String::new()),
        );
        print_result(&format!("{key}_READBACK"), read_file(&p("new.txt")));
        let wide_dir = to_wide(&p("newdir"));
        // SAFETY: `wide_dir` is NUL-terminated.
        print_result(
            &format!("{key}_MKDIR"),
            bool_result(unsafe { CreateDirectoryW(wide_dir.as_ptr(), std::ptr::null()) }),
        );
        let from = to_wide(&p("new.txt"));
        let to = to_wide(&p("renamed.txt"));
        // SAFETY: both names are NUL-terminated.
        print_result(
            &format!("{key}_RENAME"),
            bool_result(unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) }),
        );
        let doomed = to_wide(&p("doomed.txt"));
        // SAFETY: `doomed` is NUL-terminated.
        print_result(
            &format!("{key}_DELETE"),
            bool_result(unsafe { DeleteFileW(doomed.as_ptr()) }),
        );
        print_result(
            &format!("{key}_LIST"),
            list(dir).map(|names| names.join(",")),
        );
        // A path relative to the alias as the current directory: what
        // `subst X: … && cd /d X:\ && build` does.
        let cwd_before = std::env::current_dir().ok();
        match std::env::set_current_dir(format!(r"{dir}\")) {
            Ok(()) => print_result(&format!("{key}_CWDREAD"), read_file("seed.txt")),
            Err(e) => println!("{key}_CWDREAD=ERR:cd:{}", e.raw_os_error().unwrap_or(-1)),
        }
        if let Some(cwd) = cwd_before {
            let _ = std::env::set_current_dir(cwd);
        }
        print_result(&format!("{key}_FINAL"), final_path(&p("seed.txt")));
    }

    /// Run `<exe> <args>` and wait for it; the exit code.
    fn run_child(exe: &str, args: &str) -> Result<u32, u32> {
        let mut cmd = to_wide(&format!("\"{exe}\" {args}"));
        // SAFETY: an all-zero STARTUPINFOW with `cb` set is a valid input.
        let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        // SAFETY: an all-zero PROCESS_INFORMATION is a valid output buffer.
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `cmd` is a writable NUL-terminated command line.
        let ok = unsafe {
            CreateProcessW(
                std::ptr::null(),
                cmd.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                0,
                std::ptr::null(),
                std::ptr::null(),
                &si,
                &mut pi,
            )
        };
        if ok == 0 {
            return Err(last_error());
        }
        let mut code = 0u32;
        // SAFETY: the handles are live and closed below.
        unsafe {
            if WaitForSingleObject(pi.hProcess, 120_000) != WAIT_OBJECT_0 {
                CloseHandle(pi.hThread);
                CloseHandle(pi.hProcess);
                return Err(1460); // ERROR_TIMEOUT
            }
            GetExitCodeProcess(pi.hProcess, &mut code);
            CloseHandle(pi.hThread);
            CloseHandle(pi.hProcess);
        }
        Ok(code)
    }

    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *mut u16,
    }

    #[repr(C)]
    struct ObjectAttributes {
        length: u32,
        root_directory: HANDLE,
        object_name: *mut UnicodeString,
        attributes: u32,
        security_descriptor: *mut core::ffi::c_void,
        security_quality_of_service: *mut core::ffi::c_void,
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtCreateSymbolicLinkObject(
            link_handle: *mut HANDLE,
            desired_access: u32,
            object_attributes: *mut ObjectAttributes,
            link_target: *mut UnicodeString,
        ) -> i32;
    }

    /// `NtCreateSymbolicLinkObject(\??\<letter>, <target>)` — the
    /// object-manager primitive under a drive-letter alias. The link lives
    /// while the returned handle is open.
    fn nt_create_drive_link(letter: &str, target: &str) -> Result<HANDLE, u32> {
        const SYMBOLIC_LINK_ALL_ACCESS: u32 = 0x000F_0001;
        const OBJ_CASE_INSENSITIVE: u32 = 0x40;
        let mut name: Vec<u16> = format!(r"\??\{letter}").encode_utf16().collect();
        let mut target: Vec<u16> = target.encode_utf16().collect();
        let mut name_us = UnicodeString {
            length: (name.len() * 2) as u16,
            maximum_length: (name.len() * 2) as u16,
            buffer: name.as_mut_ptr(),
        };
        let mut target_us = UnicodeString {
            length: (target.len() * 2) as u16,
            maximum_length: (target.len() * 2) as u16,
            buffer: target.as_mut_ptr(),
        };
        let mut attrs = ObjectAttributes {
            length: std::mem::size_of::<ObjectAttributes>() as u32,
            root_directory: std::ptr::null_mut(),
            object_name: &mut name_us,
            attributes: OBJ_CASE_INSENSITIVE,
            security_descriptor: std::ptr::null_mut(),
            security_quality_of_service: std::ptr::null_mut(),
        };
        let mut handle: HANDLE = std::ptr::null_mut();
        // SAFETY: every pointer is live for the call.
        let status = unsafe {
            NtCreateSymbolicLinkObject(
                &mut handle,
                SYMBOLIC_LINK_ALL_ACCESS,
                &mut attrs,
                &mut target_us,
            )
        };
        if status < 0 {
            Err(status as u32)
        } else {
            Ok(handle)
        }
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtOpenSymbolicLinkObject(
            link_handle: *mut HANDLE,
            desired_access: u32,
            object_attributes: *mut ObjectAttributes,
        ) -> i32;
        fn NtQuerySymbolicLinkObject(
            link_handle: HANDLE,
            link_target: *mut UnicodeString,
            returned_length: *mut u32,
        ) -> i32;
    }

    /// `NtQuerySymbolicLinkObject` on `\??\<letter>`: the link's active target,
    /// its `Length` and the returned length, or the failing NTSTATUS.
    fn nt_query_drive_link(letter: &str) -> Result<String, String> {
        const SYMBOLIC_LINK_QUERY: u32 = 0x0001;
        const OBJ_CASE_INSENSITIVE: u32 = 0x40;
        let mut name: Vec<u16> = format!(r"\??\{letter}").encode_utf16().collect();
        let mut name_us = UnicodeString {
            length: (name.len() * 2) as u16,
            maximum_length: (name.len() * 2) as u16,
            buffer: name.as_mut_ptr(),
        };
        let mut attrs = ObjectAttributes {
            length: std::mem::size_of::<ObjectAttributes>() as u32,
            root_directory: std::ptr::null_mut(),
            object_name: &mut name_us,
            attributes: OBJ_CASE_INSENSITIVE,
            security_descriptor: std::ptr::null_mut(),
            security_quality_of_service: std::ptr::null_mut(),
        };
        let mut handle: HANDLE = std::ptr::null_mut();
        // SAFETY: every pointer is live for the call.
        let status =
            unsafe { NtOpenSymbolicLinkObject(&mut handle, SYMBOLIC_LINK_QUERY, &mut attrs) };
        if status < 0 {
            return Err(format!("open:{:#010x}", status as u32));
        }
        let mut buf = vec![0u16; 2048];
        let mut target = UnicodeString {
            length: 0,
            maximum_length: (buf.len() * 2) as u16,
            buffer: buf.as_mut_ptr(),
        };
        let mut returned = 0u32;
        // SAFETY: `handle` is live; `target` describes `buf`.
        let status = unsafe { NtQuerySymbolicLinkObject(handle, &mut target, &mut returned) };
        // SAFETY: closes the link handle opened above.
        unsafe { CloseHandle(handle) };
        if status < 0 {
            return Err(format!("query:{:#010x}", status as u32));
        }
        // `Length` covers the active target and the returned length the whole
        // stored value (a NUL, or every stacked `DefineDosDevice` target).
        Ok(format!(
            "{} length={} returned={returned}",
            String::from_utf16_lossy(&buf[..target.length as usize / 2]),
            target.length
        ))
    }

    /// A `NUL`-separated, double-`NUL`-terminated name list, `|`-joined.
    fn multi_string<T: Copy + PartialEq + Default>(
        buf: &[T],
        to: impl Fn(&[T]) -> String,
    ) -> String {
        buf.split(|c| *c == T::default())
            .filter(|s| !s.is_empty())
            .map(to)
            .collect::<Vec<_>>()
            .join("|")
    }

    /// The `volume` battery (see the module docs). Every key is relative to
    /// `<key>_`.
    fn volume(key: &str, letter: &str, path: &str) {
        use windows_sys::Win32::Storage::FileSystem::{
            GetDriveTypeW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, QueryDosDeviceA,
        };
        let letter = letter.trim_end_matches(['\\', ':']).to_ascii_uppercase() + ":";
        let root = format!(r"{letter}\");
        print_result(&format!("{key}_QDD_W"), query(&letter));
        let ansi: Vec<u8> = letter.bytes().chain(Some(0)).collect();
        let mut abuf = vec![0u8; 4096];
        // SAFETY: `ansi` is NUL-terminated; the buffer length is in characters.
        let len = unsafe { QueryDosDeviceA(ansi.as_ptr(), abuf.as_mut_ptr(), abuf.len() as u32) };
        print_result(
            &format!("{key}_QDD_A"),
            if len == 0 {
                Err(last_error())
            } else {
                Ok(multi_string(&abuf[..len as usize], |s| {
                    String::from_utf8_lossy(s).into_owned()
                }))
            },
        );
        // A buffer too small for the answer fails the call, on any system.
        let wide = to_wide(&letter);
        let mut small = [0u16; 4];
        // SAFETY: as above.
        let len = unsafe { QueryDosDeviceW(wide.as_ptr(), small.as_mut_ptr(), small.len() as u32) };
        print_result(
            &format!("{key}_QDD_SMALL"),
            if len == 0 {
                Err(last_error())
            } else {
                Ok(format!("len={len}"))
            },
        );
        match nt_query_drive_link(&letter) {
            Ok(target) => println!("{key}_NT_LINK=OK:{target}"),
            Err(e) => println!("{key}_NT_LINK=ERR:{e}"),
        }
        // `QueryDosDeviceW(NULL)`: how often the letter is listed.
        let mut list = vec![0u16; 1 << 20];
        // SAFETY: a null name lists every DOS device; the length is in characters.
        let len =
            unsafe { QueryDosDeviceW(std::ptr::null(), list.as_mut_ptr(), list.len() as u32) };
        print_result(
            &format!("{key}_QDD_LIST"),
            if len == 0 {
                Err(last_error())
            } else {
                let names = multi_string(&list[..len as usize], String::from_utf16_lossy);
                let count = names.split('|').filter(|n| n.eq_ignore_ascii_case(&letter)).count();
                Ok(format!("{letter}x{count}"))
            },
        );
        let wroot = to_wide(&root);
        let mut vbuf = vec![0u16; 260];
        // SAFETY: `wroot` is NUL-terminated; the length is in characters.
        let ok = unsafe {
            GetVolumeNameForVolumeMountPointW(wroot.as_ptr(), vbuf.as_mut_ptr(), vbuf.len() as u32)
        };
        print_result(
            &format!("{key}_VOLUME_NAME"),
            if ok == 0 {
                Err(last_error())
            } else {
                Ok(multi_string(&vbuf, String::from_utf16_lossy))
            },
        );
        // A buffer too small for a volume GUID path.
        let mut vsmall = [0u16; 10];
        // SAFETY: as above.
        let ok = unsafe {
            GetVolumeNameForVolumeMountPointW(
                wroot.as_ptr(),
                vsmall.as_mut_ptr(),
                vsmall.len() as u32,
            )
        };
        print_result(
            &format!("{key}_VOLUME_NAME_SMALL"),
            if ok == 0 {
                Err(last_error())
            } else {
                Ok(String::new())
            },
        );
        let wpath = to_wide(path);
        let mut pbuf = vec![0u16; 1024];
        // SAFETY: `wpath` is NUL-terminated; the length is in characters.
        let ok =
            unsafe { GetVolumePathNameW(wpath.as_ptr(), pbuf.as_mut_ptr(), pbuf.len() as u32) };
        print_result(
            &format!("{key}_VOLUME_PATH"),
            if ok == 0 {
                Err(last_error())
            } else {
                Ok(multi_string(&pbuf, String::from_utf16_lossy))
            },
        );
        // A buffer too small for the mount point.
        let mut psmall = [0u16; 2];
        // SAFETY: as above.
        let ok =
            unsafe { GetVolumePathNameW(wpath.as_ptr(), psmall.as_mut_ptr(), psmall.len() as u32) };
        print_result(
            &format!("{key}_VOLUME_PATH_SMALL"),
            if ok == 0 {
                Err(last_error())
            } else {
                Ok(String::new())
            },
        );
        volume_information(key, &root, path);
        // SAFETY: `wroot` is NUL-terminated.
        let drive_type = unsafe { GetDriveTypeW(wroot.as_ptr()) };
        println!("{key}_DRIVE_TYPE=OK:{drive_type}");
        // `GetLogicalDrives`: is the letter's bit set?
        // SAFETY: no arguments.
        let drives = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
        let bit = u32::from(letter.as_bytes()[0] - b'A');
        println!("{key}_LOGICAL_DRIVE=OK:{}", (drives >> bit) & 1);
    }

    // ── Volume information (`volume`, continued) ────────────────────────
    //
    // What a volume says about itself: identity (file-system name, label,
    // serial, creation time), geometry and sizes, and the file-system
    // feature flags. Printed one value per key so the e2e test can compare
    // each with the host's by its kind, which the key's suffix names:
    //
    // * `…_FLAGS` — `FILE_*` file-system attribute flags; the sandbox must
    //   report the host's flags restricted to the set AgentHarborFS supports
    //   (`agentharborfs_proto::volume_features`);
    // * `…_FREE` — free or available space in bytes, which changes from one
    //   moment to the next on a live machine and, inside the sandbox, is
    //   bounded by the overlay store's own free space;
    // * everything else — exactly the host's answer.

    #[repr(C)]
    struct IoStatusBlock {
        status: isize,
        information: usize,
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryVolumeInformationFile(
            file_handle: HANDLE,
            io_status_block: *mut IoStatusBlock,
            fs_information: *mut core::ffi::c_void,
            length: u32,
            fs_information_class: u32,
        ) -> i32;
    }

    /// `FS_INFORMATION_CLASS` values, per
    /// <https://learn.microsoft.com/windows-hardware/drivers/ddi/wdm/ne-wdm-_fsinfoclass>.
    const FILE_FS_VOLUME_INFORMATION: u32 = 1;
    const FILE_FS_SIZE_INFORMATION: u32 = 3;
    const FILE_FS_DEVICE_INFORMATION: u32 = 4;
    const FILE_FS_ATTRIBUTE_INFORMATION: u32 = 5;
    const FILE_FS_FULL_SIZE_INFORMATION: u32 = 7;
    const FILE_FS_SECTOR_SIZE_INFORMATION: u32 = 11;
    const FILE_FS_FULL_SIZE_INFORMATION_EX: u32 = 14;

    /// `NtQueryVolumeInformationFile(handle, class)` into a buffer of
    /// `length` bytes: the status, the bytes returned and the buffer.
    fn nt_query_volume(handle: HANDLE, class: u32, length: usize) -> (i32, usize, Vec<u8>) {
        // `u64` storage keeps every member of the structures naturally aligned.
        let mut storage = vec![0u64; length.div_ceil(8).max(1)];
        let mut iosb = IoStatusBlock {
            status: 0,
            information: 0,
        };
        // SAFETY: `storage` is writable for at least `length` bytes and
        // `iosb` for the call.
        let status = unsafe {
            NtQueryVolumeInformationFile(
                handle,
                &mut iosb,
                storage.as_mut_ptr().cast(),
                length as u32,
                class,
            )
        };
        // SAFETY: plain bytes of the `u64` storage.
        let bytes =
            unsafe { std::slice::from_raw_parts(storage.as_ptr().cast::<u8>(), storage.len() * 8) }
                [..length]
                .to_vec();
        (status, iosb.information, bytes)
    }

    fn u32_at(b: &[u8], at: usize) -> u32 {
        b.get(at..at + 4)
            .and_then(|s| s.try_into().ok())
            .map(u32::from_le_bytes)
            .unwrap_or_default()
    }

    fn u64_at(b: &[u8], at: usize) -> u64 {
        b.get(at..at + 8)
            .and_then(|s| s.try_into().ok())
            .map(u64::from_le_bytes)
            .unwrap_or_default()
    }

    fn utf16_at(b: &[u8], at: usize, bytes: usize) -> String {
        let end = (at + bytes).min(b.len());
        let units: Vec<u16> = b[at.min(end)..end]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    }

    /// Print one `NtQueryVolumeInformationFile` class, decoded, under
    /// `<key>_<label>` (and its `_FREE` / `_FLAGS` companions).
    fn print_nt_volume_class(key: &str, label: &str, handle: HANDLE, class: u32) {
        let k = format!("{key}_{label}");
        let (status, info, b) = nt_query_volume(handle, class, 4096);
        if status < 0 {
            println!("{k}=ERR:{:#010x}", status as u32);
            return;
        }
        match class {
            FILE_FS_VOLUME_INFORMATION => {
                // LARGE_INTEGER VolumeCreationTime; ULONG VolumeSerialNumber;
                // ULONG VolumeLabelLength; BOOLEAN SupportsObjects; WCHAR
                // VolumeLabel[] at 18.
                println!(
                    "{k}=OK:created={} serial={:#010x} label={} info={info}",
                    u64_at(&b, 0),
                    u32_at(&b, 8),
                    utf16_at(&b, 18, u32_at(&b, 12) as usize)
                );
                // `SupportsObjects` says what `FILE_SUPPORTS_OBJECT_IDS` says,
                // so it is printed as that flag and compared like the flags.
                const FILE_SUPPORTS_OBJECT_IDS: u32 = 0x0001_0000;
                println!(
                    "{k}_OBJECTS_FLAGS=OK:{:#010x}",
                    if b[16] != 0 {
                        FILE_SUPPORTS_OBJECT_IDS
                    } else {
                        0
                    }
                );
            }
            FILE_FS_SIZE_INFORMATION => {
                let (spu, bps) = (u32_at(&b, 16), u32_at(&b, 20));
                let unit = u64::from(spu) * u64::from(bps);
                println!(
                    "{k}=OK:total_units={} spu={spu} bps={bps} info={info}",
                    u64_at(&b, 0)
                );
                println!("{k}_AVAIL_FREE=OK:{}", u64_at(&b, 8).saturating_mul(unit));
            }
            FILE_FS_FULL_SIZE_INFORMATION => {
                let (spu, bps) = (u32_at(&b, 24), u32_at(&b, 28));
                let unit = u64::from(spu) * u64::from(bps);
                println!(
                    "{k}=OK:total_units={} spu={spu} bps={bps} info={info}",
                    u64_at(&b, 0)
                );
                println!("{k}_CALLER_FREE=OK:{}", u64_at(&b, 8).saturating_mul(unit));
                println!("{k}_ACTUAL_FREE=OK:{}", u64_at(&b, 16).saturating_mul(unit));
            }
            FILE_FS_FULL_SIZE_INFORMATION_EX => {
                // Eleven ULONGLONG unit counts, then SectorsPerAllocationUnit
                // and BytesPerSector.
                let (spu, bps) = (u32_at(&b, 88), u32_at(&b, 92));
                let unit = u64::from(spu) * u64::from(bps);
                println!(
                    "{k}=OK:actual_total={} caller_total={} spu={spu} bps={bps} info={info}",
                    u64_at(&b, 0),
                    u64_at(&b, 24)
                );
                println!("{k}_ACTUAL_FREE=OK:{}", u64_at(&b, 8).saturating_mul(unit));
                println!("{k}_CALLER_FREE=OK:{}", u64_at(&b, 32).saturating_mul(unit));
            }
            FILE_FS_DEVICE_INFORMATION => {
                println!(
                    "{k}=OK:type={:#x} characteristics={:#x}",
                    u32_at(&b, 0),
                    u32_at(&b, 4)
                );
            }
            FILE_FS_ATTRIBUTE_INFORMATION => {
                // ULONG FileSystemAttributes; LONG MaximumComponentNameLength;
                // ULONG FileSystemNameLength; WCHAR FileSystemName[] at 12.
                println!(
                    "{k}=OK:max={} fs={} info={info}",
                    u32_at(&b, 4),
                    utf16_at(&b, 12, u32_at(&b, 8) as usize)
                );
                println!("{k}_FLAGS=OK:{:#010x}", u32_at(&b, 0));
            }
            FILE_FS_SECTOR_SIZE_INFORMATION => {
                let fields: Vec<String> = (0..7).map(|i| u32_at(&b, i * 4).to_string()).collect();
                println!("{k}=OK:{}", fields.join(","));
            }
            _ => println!("{k}=OK:info={info}"),
        }
    }

    /// A variable-length class with the smallest buffer the I/O manager
    /// accepts, `size` (the structure's `sizeof`: its fixed part, one name
    /// character and padding): what the file system does when the name does
    /// not fit (`STATUS_BUFFER_OVERFLOW` with the bytes it filled).
    fn print_nt_volume_short(key: &str, label: &str, handle: HANDLE, class: u32, size: usize) {
        let (status, info, b) = nt_query_volume(handle, class, size);
        let detail = match class {
            FILE_FS_ATTRIBUTE_INFORMATION => format!("name_length={}", u32_at(&b, 8)),
            _ => format!("label_length={}", u32_at(&b, 12)),
        };
        println!(
            "{key}_{label}=OK:status={:#010x} info={info} {detail}",
            status as u32
        );
    }

    struct VolumeOutputs {
        label: Vec<u16>,
        fs_name: Vec<u16>,
        serial: u32,
        max_component: u32,
        flags: u32,
    }

    impl Default for VolumeOutputs {
        fn default() -> Self {
            Self {
                label: vec![0; 261],
                fs_name: vec![0; 261],
                serial: 0,
                max_component: 0,
                flags: 0,
            }
        }
    }

    /// `GetVolumeInformationW` / `GetVolumeInformationByHandleW` answers, one
    /// key per value.
    fn print_volume_information(k: &str, query: impl Fn(&mut VolumeOutputs) -> i32) {
        let mut out = VolumeOutputs::default();
        if query(&mut out) == 0 {
            println!("{k}=ERR:{}", last_error());
            return;
        }
        println!("{k}=OK");
        println!(
            "{k}_FS=OK:{}",
            multi_string(&out.fs_name, String::from_utf16_lossy)
        );
        println!(
            "{k}_LABEL=OK:{}",
            multi_string(&out.label, String::from_utf16_lossy)
        );
        println!("{k}_SERIAL=OK:{:#010x}", out.serial);
        println!("{k}_MAX=OK:{}", out.max_component);
        println!("{k}_FLAGS=OK:{:#010x}", out.flags);
    }

    /// Open `path` (a file or a directory) for attribute reads only — what a
    /// volume query needs, and what `GetVolumeInformationW` itself opens a
    /// root with.
    fn open_for_query(path: &str) -> Result<HANDLE, u32> {
        const FILE_READ_ATTRIBUTES: u32 = 0x80;
        const SYNCHRONIZE: u32 = 0x0010_0000;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        let wide = to_wide(path);
        // SAFETY: `wide` is NUL-terminated and outlives the call.
        let h = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            Err(last_error())
        } else {
            Ok(h)
        }
    }

    /// Every API that reports a volume's identity, sizes and features, for
    /// the volume `root` names and the one `path` is on.
    fn volume_information(key: &str, root: &str, path: &str) {
        use windows_sys::Win32::Storage::FileSystem::{
            GetDiskFreeSpaceExW, GetDiskFreeSpaceW, GetVolumeInformationByHandleW,
            GetVolumeInformationW,
        };
        let wroot = to_wide(root);
        print_volume_information(&format!("{key}_VOLUME"), |o| {
            // SAFETY: every output buffer is writable for the length passed.
            unsafe {
                GetVolumeInformationW(
                    wroot.as_ptr(),
                    o.label.as_mut_ptr(),
                    o.label.len() as u32,
                    &mut o.serial,
                    &mut o.max_component,
                    &mut o.flags,
                    o.fs_name.as_mut_ptr(),
                    o.fs_name.len() as u32,
                )
            }
        });
        // A file-system name buffer too small for the name fails the call.
        let mut small = [0u16; 3];
        // SAFETY: as above; the label and the numbers are not asked for.
        let ok = unsafe {
            GetVolumeInformationW(
                wroot.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                small.as_mut_ptr(),
                small.len() as u32,
            )
        };
        print_result(
            &format!("{key}_VOLUME_SMALL"),
            if ok == 0 {
                Err(last_error())
            } else {
                Ok(String::new())
            },
        );
        match open_for_query(path) {
            Ok(h) => {
                print_volume_information(&format!("{key}_HANDLE"), |o| {
                    // SAFETY: `h` is live; the buffers are writable.
                    unsafe {
                        GetVolumeInformationByHandleW(
                            h,
                            o.label.as_mut_ptr(),
                            o.label.len() as u32,
                            &mut o.serial,
                            &mut o.max_component,
                            &mut o.flags,
                            o.fs_name.as_mut_ptr(),
                            o.fs_name.len() as u32,
                        )
                    }
                });
                // SAFETY: closes the handle opened above.
                unsafe { CloseHandle(h) };
            }
            Err(e) => println!("{key}_HANDLE=ERR:open:{e}"),
        }
        let (mut spc, mut bps, mut free_clusters, mut total_clusters) = (0u32, 0u32, 0u32, 0u32);
        // SAFETY: `wroot` is NUL-terminated; the outputs are writable.
        let ok = unsafe {
            GetDiskFreeSpaceW(
                wroot.as_ptr(),
                &mut spc,
                &mut bps,
                &mut free_clusters,
                &mut total_clusters,
            )
        };
        if ok == 0 {
            println!("{key}_DISK=ERR:{}", last_error());
        } else {
            // The cluster counts are clamped to 32 bits by the API.
            println!("{key}_DISK=OK:spc={spc} bps={bps} clusters={total_clusters}");
            println!(
                "{key}_DISK_FREE=OK:{}",
                u64::from(free_clusters) * u64::from(spc) * u64::from(bps)
            );
        }
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        // SAFETY: `wroot` is NUL-terminated; the outputs are writable.
        let ok = unsafe { GetDiskFreeSpaceExW(wroot.as_ptr(), &mut avail, &mut total, &mut free) };
        if ok == 0 {
            println!("{key}_DISK_TOTAL=ERR:{}", last_error());
        } else {
            println!("{key}_DISK_TOTAL=OK:{total}");
            println!("{key}_DISK_AVAIL_FREE=OK:{avail}");
            println!("{key}_DISK_TOTAL_FREE=OK:{free}");
        }
        // The native layer, on a handle to the root and to `path`.
        for (label, target) in [("NT_ROOT", root), ("NT_PATH", path)] {
            let h = match open_for_query(target) {
                Ok(h) => h,
                Err(e) => {
                    println!("{key}_{label}=ERR:open:{e}");
                    continue;
                }
            };
            for (class_label, class) in [
                ("FS_VOLUME", FILE_FS_VOLUME_INFORMATION),
                ("FS_SIZE", FILE_FS_SIZE_INFORMATION),
                ("FS_DEVICE", FILE_FS_DEVICE_INFORMATION),
                ("FS_ATTRIBUTE", FILE_FS_ATTRIBUTE_INFORMATION),
                ("FS_FULL_SIZE", FILE_FS_FULL_SIZE_INFORMATION),
                ("FS_SECTOR_SIZE", FILE_FS_SECTOR_SIZE_INFORMATION),
                ("FS_FULL_SIZE_EX", FILE_FS_FULL_SIZE_INFORMATION_EX),
            ] {
                print_nt_volume_class(key, &format!("{label}_{class_label}"), h, class);
            }
            // The names do not fit: the fixed part is filled and the status
            // says so.
            print_nt_volume_short(
                key,
                &format!("{label}_FS_VOLUME_SHORT"),
                h,
                FILE_FS_VOLUME_INFORMATION,
                24,
            );
            print_nt_volume_short(
                key,
                &format!("{label}_FS_ATTRIBUTE_SHORT"),
                h,
                FILE_FS_ATTRIBUTE_INFORMATION,
                16,
            );
            // SAFETY: closes the handle opened above.
            unsafe { CloseHandle(h) };
        }
    }

    // ── File-system features (`features`) ───────────────────────────────
    //
    // For each `FILE_*` flag `GetVolumeInformationW` can report, an attempt
    // to use the feature in `<dir>`, so what a volume advertises can be held
    // against what works on it. Every key is `<key>_<FLAG NAME>`.
    // `FILE_SUPPORTS_ENCRYPTION` is deliberately not exercised: `EncryptFileW`
    // creates an EFS certificate in the calling user's profile the first time
    // it is used, which a test must not do to a developer's machine.

    const FILE_FLAG_BACKUP_SEMANTICS_: u32 = 0x0200_0000;
    const OPEN_ALWAYS: u32 = 4;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn DeviceIoControl(
            device: HANDLE,
            code: u32,
            input: *const core::ffi::c_void,
            input_len: u32,
            output: *mut core::ffi::c_void,
            output_len: u32,
            returned: *mut u32,
            overlapped: *mut core::ffi::c_void,
        ) -> i32;
        fn CreateHardLinkW(
            new: *const u16,
            existing: *const u16,
            security: *const core::ffi::c_void,
        ) -> i32;
        fn FindFirstStreamW(
            name: *const u16,
            level: u32,
            data: *mut core::ffi::c_void,
            flags: u32,
        ) -> HANDLE;
        fn FindNextStreamW(find: HANDLE, data: *mut core::ffi::c_void) -> i32;
        fn GetFileInformationByHandleEx(
            file: HANDLE,
            class: u32,
            info: *mut core::ffi::c_void,
            size: u32,
        ) -> i32;
        fn SetFileInformationByHandle(
            file: HANDLE,
            class: u32,
            info: *const core::ffi::c_void,
            size: u32,
        ) -> i32;
        fn OpenFileById(
            volume_hint: HANDLE,
            id: *const core::ffi::c_void,
            access: u32,
            share: u32,
            security: *const core::ffi::c_void,
            flags: u32,
        ) -> HANDLE;
        fn RemoveDirectoryW(path: *const u16) -> i32;
        fn LocalFree(mem: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl: *const u16,
            revision: u32,
            descriptor: *mut *mut core::ffi::c_void,
            size: *mut u32,
        ) -> i32;
        fn ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor: *const core::ffi::c_void,
            revision: u32,
            information: u32,
            sddl: *mut *mut u16,
            len: *mut u32,
        ) -> i32;
        fn SetFileSecurityW(
            path: *const u16,
            information: u32,
            descriptor: *const core::ffi::c_void,
        ) -> i32;
        fn GetFileSecurityW(
            path: *const u16,
            information: u32,
            descriptor: *mut core::ffi::c_void,
            length: u32,
            needed: *mut u32,
        ) -> i32;
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtSetEaFile(
            handle: HANDLE,
            iosb: *mut IoStatusBlock,
            buffer: *const core::ffi::c_void,
            length: u32,
        ) -> i32;
        fn NtQueryEaFile(
            handle: HANDLE,
            iosb: *mut IoStatusBlock,
            buffer: *mut core::ffi::c_void,
            length: u32,
            return_single_entry: u8,
            ea_list: *const core::ffi::c_void,
            ea_list_length: u32,
            ea_index: *const u32,
            restart_scan: u8,
        ) -> i32;
    }

    /// Open `path` with `access` (creating it when `disposition` says so),
    /// following no reparse point and allowing directories.
    fn open_with(path: &str, access: u32, disposition: u32, flags: u32) -> Result<HANDLE, u32> {
        let wide = to_wide(path);
        // SAFETY: `wide` is NUL-terminated and outlives the call.
        let h = unsafe {
            CreateFileW(
                wide.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                disposition,
                flags,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            Err(last_error())
        } else {
            Ok(h)
        }
    }

    /// `DeviceIoControl` with a byte input and an output buffer of `out_len`.
    fn fsctl(handle: HANDLE, code: u32, input: &[u8], out_len: usize) -> Result<Vec<u8>, u32> {
        let mut out = vec![0u8; out_len];
        let mut returned = 0u32;
        // SAFETY: both buffers are live for their lengths.
        let ok = unsafe {
            DeviceIoControl(
                handle,
                code,
                if input.is_empty() {
                    std::ptr::null()
                } else {
                    input.as_ptr().cast()
                },
                input.len() as u32,
                if out.is_empty() {
                    std::ptr::null_mut()
                } else {
                    out.as_mut_ptr().cast()
                },
                out.len() as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(last_error());
        }
        out.truncate(returned as usize);
        Ok(out)
    }

    fn attributes(path: &str) -> Result<u32, u32> {
        let wide = to_wide(path);
        // SAFETY: `wide` is NUL-terminated.
        let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
        if attrs == INVALID_FILE_ATTRIBUTES {
            Err(last_error())
        } else {
            Ok(attrs)
        }
    }

    /// `rmdir-disposition`: the directory `path` removed through its handle,
    /// the way `how` names:
    ///
    /// * `info` (the default) — `SetFileInformationByHandle(FileDispositionInfo)`;
    /// * `info-ex` — `SetFileInformationByHandle(FileDispositionInfoEx)` with
    ///   `FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS`
    ///   (what the MSYS2/Cygwin runtime's `rmdir` sets);
    /// * `nt` — `NtSetInformationFile(FileDispositionInformation)`;
    /// * `nt-ex` — `NtSetInformationFile(FileDispositionInformationEx)`, the
    ///   same flags as `info-ex`;
    /// * `on-close` — `CreateFileW` with `FILE_FLAG_DELETE_ON_CLOSE`
    ///   (`FILE_DELETE_ON_CLOSE`), and nothing set.
    ///
    /// `<key>_SET` is what setting the disposition returned (a Win32 code for
    /// the `info` forms, the `NTSTATUS` in hex for the `nt` forms) or, for
    /// `on-close`, what the open returned; `<key>_AFTER` is whether the name
    /// is still there once the handle is closed (its attributes, or `ERR:2`).
    ///
    /// The host refuses the disposition of a non-empty directory at the set
    /// call — `ERROR_DIR_NOT_EMPTY` (145), `STATUS_DIRECTORY_NOT_EMPTY`
    /// (0xc0000101) — and leaves it in place; a `FILE_DELETE_ON_CLOSE` open of
    /// one succeeds, and the directory survives the close
    /// (<https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex>).
    fn rmdir_disposition(key: &str, path: &str, how: &str) {
        const DELETE: u32 = 0x0001_0000;
        const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
        /// `FILE_INFO_BY_HANDLE_CLASS` values.
        const FILE_DISPOSITION_INFO: u32 = 4;
        const FILE_DISPOSITION_INFO_EX: u32 = 21;
        /// `FILE_INFORMATION_CLASS` values.
        const FILE_DISPOSITION_INFORMATION: u32 = 13;
        const FILE_DISPOSITION_INFORMATION_EX: u32 = 64;
        /// `FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS`.
        const EX_FLAGS: u32 = 0x1 | 0x2;

        #[link(name = "ntdll")]
        unsafe extern "system" {
            fn NtSetInformationFile(
                file_handle: HANDLE,
                io_status_block: *mut IoStatusBlock,
                file_information: *const core::ffi::c_void,
                length: u32,
                file_information_class: u32,
            ) -> i32;
        }
        let nt_set = |h: HANDLE, class: u32, info: *const core::ffi::c_void, len: u32| {
            let mut iosb = IoStatusBlock {
                status: 0,
                information: 0,
            };
            // SAFETY: `h` is live and `info` holds `len` bytes.
            let status = unsafe { NtSetInformationFile(h, &mut iosb, info, len, class) };
            if status < 0 {
                Err(format!("{:#010x}", status as u32))
            } else {
                Ok(String::new())
            }
        };
        let win32 = |result: Result<String, u32>| result.map_err(|code| code.to_string());

        let delete: u8 = 1;
        let flags = if how == "on-close" {
            FILE_FLAG_BACKUP_SEMANTICS_ | FILE_FLAG_DELETE_ON_CLOSE
        } else {
            FILE_FLAG_BACKUP_SEMANTICS_
        };
        let set: Result<String, String> = match open_with(path, DELETE, OPEN_EXISTING, flags) {
            Err(code) => Err(code.to_string()),
            Ok(h) => {
                let byte = (&delete as *const u8).cast();
                let ex = (&EX_FLAGS as *const u32).cast();
                // SAFETY (every arm): `h` is live, and each buffer is the
                // class's structure — one BOOLEAN or one ULONG of flags.
                let result = match how {
                    "" | "info" => win32(bool_result(unsafe {
                        SetFileInformationByHandle(h, FILE_DISPOSITION_INFO, byte, 1)
                    })),
                    "info-ex" => win32(bool_result(unsafe {
                        SetFileInformationByHandle(h, FILE_DISPOSITION_INFO_EX, ex, 4)
                    })),
                    "nt" => nt_set(h, FILE_DISPOSITION_INFORMATION, byte, 1),
                    "nt-ex" => nt_set(h, FILE_DISPOSITION_INFORMATION_EX, ex, 4),
                    "on-close" => Ok(String::new()),
                    other => Err(format!("unknown-form-{other}")),
                };
                // SAFETY: closes the handle opened above.
                unsafe { CloseHandle(h) };
                result
            }
        };
        match set {
            Ok(_) => println!("{key}_SET=OK"),
            Err(code) => println!("{key}_SET=ERR:{code}"),
        }
        print_result(
            &format!("{key}_AFTER"),
            attributes(path).map(|a| format!("{a:#x}")),
        );
    }

    /// Run `f` with a handle on `path`, closing it afterwards.
    fn with_handle<T>(
        path: &str,
        access: u32,
        disposition: u32,
        flags: u32,
        f: impl FnOnce(HANDLE) -> Result<T, u32>,
    ) -> Result<T, u32> {
        let h = open_with(path, access, disposition, flags)?;
        let result = f(h);
        // SAFETY: closes the handle opened above.
        unsafe { CloseHandle(h) };
        result
    }

    /// A feature check's outcome: `Ok(None)` when the feature works,
    /// `Ok(Some(what))` when the calls succeeded but did not do what the
    /// feature promises, `Err(code)` when a call failed (a Win32 error or an
    /// NTSTATUS).
    type FeatureResult = Result<Option<String>, u32>;

    /// `<key>=OK`, `<key>=FAIL:<what>` or `<key>=ERR:<code>`.
    fn print_feature(key: &str, result: FeatureResult) {
        match result {
            Ok(None) => println!("{key}=OK"),
            Ok(Some(what)) => println!("{key}=FAIL:{what}"),
            Err(code) => println!("{key}=ERR:{code:#x}"),
        }
    }

    fn feature_case_preserved(dir: &str, key: &str) -> FeatureResult {
        let name = format!("{key}-MiXeD.txt");
        write_file(&format!(r"{dir}\{name}"), b"x")?;
        if list(dir)?.contains(&name) {
            Ok(None)
        } else {
            Ok(Some("name-not-listed".into()))
        }
    }

    fn feature_unicode(dir: &str, key: &str) -> FeatureResult {
        let name = format!("{key}-\u{fc}n\u{ef}-\u{540d}.txt");
        write_file(&format!(r"{dir}\{name}"), b"x")?;
        if list(dir)?.contains(&name) {
            Ok(None)
        } else {
            Ok(Some("name-not-listed".into()))
        }
    }

    fn feature_persistent_acls(dir: &str, key: &str) -> FeatureResult {
        const DACL_SECURITY_INFORMATION: u32 = 0x4;
        const SDDL_REVISION_1: u32 = 1;
        let path = format!(r"{dir}\{key}-acl.txt");
        write_file(&path, b"x")?;
        let wide = to_wide(&path);
        let wanted = "D:P(A;;FA;;;WD)";
        let sddl = to_wide(wanted);
        let mut sd: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: `sddl` is NUL-terminated; `sd` receives a LocalAlloc'd
        // descriptor freed below.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                std::ptr::null_mut(),
            )
        } == 0
        {
            return Err(last_error());
        }
        // SAFETY: `sd` is a valid self-relative descriptor.
        let set = unsafe { SetFileSecurityW(wide.as_ptr(), DACL_SECURITY_INFORMATION, sd) };
        let set_err = last_error();
        // SAFETY: allocated by the conversion above.
        unsafe { LocalFree(sd) };
        if set == 0 {
            return Err(set_err);
        }
        let mut buf = vec![0u8; 4096];
        let mut needed = 0u32;
        // SAFETY: `buf` is writable for its length.
        if unsafe {
            GetFileSecurityW(
                wide.as_ptr(),
                DACL_SECURITY_INFORMATION,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                &mut needed,
            )
        } == 0
        {
            return Err(last_error());
        }
        let mut out: *mut u16 = std::ptr::null_mut();
        // SAFETY: `buf` holds the descriptor just read; `out` receives a
        // LocalAlloc'd string freed below.
        if unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                buf.as_ptr().cast(),
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut out,
                std::ptr::null_mut(),
            )
        } == 0
        {
            return Err(last_error());
        }
        let mut len = 0;
        // SAFETY: `out` is NUL-terminated.
        while unsafe { *out.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: `len` units are readable.
        let got = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(out, len) });
        // SAFETY: allocated by the conversion above.
        unsafe { LocalFree(out.cast()) };
        if got == wanted {
            Ok(None)
        } else {
            Ok(Some(format!("dacl:{got}")))
        }
    }

    fn feature_named_streams(dir: &str, key: &str) -> FeatureResult {
        let path = format!(r"{dir}\{key}-ads.txt");
        write_file(&path, b"MAIN")?;
        write_file(&format!("{path}:extra"), b"STREAM")?;
        if read_file(&format!("{path}:extra"))? != "STREAM" || read_file(&path)? != "MAIN" {
            return Ok(Some("content".into()));
        }
        // WIN32_FIND_STREAM_DATA: LARGE_INTEGER StreamSize; WCHAR
        // cStreamName[MAX_PATH + 36].
        let mut data = vec![0u64; (8 + 2 * (260 + 36)) / 8 + 1];
        let wide = to_wide(&path);
        // SAFETY: `data` is large enough for FindStreamInfoStandard.
        let h = unsafe { FindFirstStreamW(wide.as_ptr(), 0, data.as_mut_ptr().cast(), 0) };
        if h == INVALID_HANDLE_VALUE {
            return Err(last_error());
        }
        let mut names = Vec::new();
        loop {
            // SAFETY: plain bytes of `data`.
            let bytes =
                unsafe { std::slice::from_raw_parts(data.as_ptr().cast::<u8>(), data.len() * 8) };
            let units: Vec<u16> = bytes[8..]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .take_while(|u| *u != 0)
                .collect();
            names.push(String::from_utf16_lossy(&units));
            // SAFETY: `h` is a live find handle; `data` is writable.
            if unsafe { FindNextStreamW(h, data.as_mut_ptr().cast()) } == 0 {
                break;
            }
        }
        // SAFETY: closes the find handle.
        unsafe { FindClose(h) };
        names.sort();
        if names.iter().any(|n| n.eq_ignore_ascii_case(":extra:$DATA")) {
            Ok(None)
        } else {
            Ok(Some(format!("unlisted:{}", names.join("|"))))
        }
    }

    fn feature_reparse_points(dir: &str, key: &str) -> FeatureResult {
        const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
        const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00A8;
        const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        let link = format!(r"{dir}\{key}-junction");
        let wide = to_wide(&link);
        // SAFETY: `wide` is NUL-terminated.
        if unsafe { CreateDirectoryW(wide.as_ptr(), std::ptr::null()) } == 0 {
            return Err(last_error());
        }
        let substitute: Vec<u16> = format!(r"\??\{dir}").encode_utf16().collect();
        let print: Vec<u16> = dir.encode_utf16().collect();
        // REPARSE_DATA_BUFFER, MountPointReparseBuffer: substitute name, NUL,
        // print name, NUL.
        let path_bytes = (substitute.len() + 1 + print.len() + 1) * 2;
        let mut buf: Vec<u8> = Vec::new();
        buf.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
        buf.extend_from_slice(&((8 + path_bytes) as u16).to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&((substitute.len() * 2) as u16).to_le_bytes());
        buf.extend_from_slice(&(((substitute.len() + 1) * 2) as u16).to_le_bytes());
        buf.extend_from_slice(&((print.len() * 2) as u16).to_le_bytes());
        for u in substitute.iter().chain([0u16].iter()).chain(print.iter()).chain([0u16].iter()) {
            buf.extend_from_slice(&u.to_le_bytes());
        }
        let result = with_handle(
            &link,
            GENERIC_WRITE | GENERIC_READ,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS_ | FILE_FLAG_OPEN_REPARSE_POINT,
            |h| {
                fsctl(h, FSCTL_SET_REPARSE_POINT, &buf, 0)?;
                let back = fsctl(h, FSCTL_GET_REPARSE_POINT, &[], 16 * 1024)?;
                Ok(u32_at(&back, 0))
            },
        );
        // SAFETY: `wide` is NUL-terminated; a junction is removed as a
        // directory, without touching its target.
        unsafe { RemoveDirectoryW(wide.as_ptr()) };
        match result? {
            IO_REPARSE_TAG_MOUNT_POINT => Ok(None),
            tag => Ok(Some(format!("tag:{tag:#x}"))),
        }
    }

    fn feature_sparse(dir: &str, key: &str) -> FeatureResult {
        const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;
        const FILE_ATTRIBUTE_SPARSE_FILE: u32 = 0x200;
        let path = format!(r"{dir}\{key}-sparse.bin");
        with_handle(&path, GENERIC_READ | GENERIC_WRITE, OPEN_ALWAYS, 0, |h| {
            fsctl(h, FSCTL_SET_SPARSE, &[], 0)
        })?;
        if attributes(&path)? & FILE_ATTRIBUTE_SPARSE_FILE != 0 {
            Ok(None)
        } else {
            Ok(Some("not-sparse".into()))
        }
    }

    fn feature_hard_links(dir: &str, key: &str) -> FeatureResult {
        let first = format!(r"{dir}\{key}-hl1.txt");
        let second = format!(r"{dir}\{key}-hl2.txt");
        write_file(&first, b"LINKED")?;
        let (a, b) = (to_wide(&second), to_wide(&first));
        // SAFETY: both names are NUL-terminated.
        if unsafe { CreateHardLinkW(a.as_ptr(), b.as_ptr(), std::ptr::null()) } == 0 {
            return Err(last_error());
        }
        if read_file(&second)? == "LINKED" {
            Ok(None)
        } else {
            Ok(Some("content".into()))
        }
    }

    fn feature_object_ids(dir: &str, key: &str) -> FeatureResult {
        const FSCTL_CREATE_OR_GET_OBJECT_ID: u32 = 0x0009_00C0;
        let path = format!(r"{dir}\{key}-oid.txt");
        write_file(&path, b"x")?;
        let out = with_handle(&path, GENERIC_READ | GENERIC_WRITE, OPEN_EXISTING, 0, |h| {
            fsctl(h, FSCTL_CREATE_OR_GET_OBJECT_ID, &[], 64)
        })?;
        Ok((out.len() != 64).then(|| format!("bytes={}", out.len())))
    }

    fn feature_compression(dir: &str, key: &str) -> FeatureResult {
        const FSCTL_SET_COMPRESSION: u32 = 0x0009_C040;
        const FILE_ATTRIBUTE_COMPRESSED: u32 = 0x800;
        let path = format!(r"{dir}\{key}-compressed.txt");
        write_file(&path, b"x")?;
        with_handle(&path, GENERIC_READ | GENERIC_WRITE, OPEN_EXISTING, 0, |h| {
            // COMPRESSION_FORMAT_DEFAULT
            fsctl(h, FSCTL_SET_COMPRESSION, &1u16.to_le_bytes(), 0)
        })?;
        if attributes(&path)? & FILE_ATTRIBUTE_COMPRESSED != 0 {
            Ok(None)
        } else {
            Ok(Some("not-compressed".into()))
        }
    }

    fn feature_extended_attributes(dir: &str, key: &str) -> FeatureResult {
        const FILE_WRITE_EA: u32 = 0x10;
        const FILE_READ_EA: u32 = 0x8;
        let path = format!(r"{dir}\{key}-ea.txt");
        write_file(&path, b"x")?;
        // FILE_FULL_EA_INFORMATION: ULONG NextEntryOffset; UCHAR Flags;
        // UCHAR EaNameLength; USHORT EaValueLength; CHAR EaName[] (NUL
        // terminated), then the value.
        let (name, value) = (b"AHPROBE", b"VALUE");
        let mut ea: Vec<u8> = Vec::new();
        ea.extend_from_slice(&0u32.to_le_bytes());
        ea.push(0);
        ea.push(name.len() as u8);
        ea.extend_from_slice(&(value.len() as u16).to_le_bytes());
        ea.extend_from_slice(name);
        ea.push(0);
        ea.extend_from_slice(value);
        while !ea.len().is_multiple_of(4) {
            ea.push(0);
        }
        with_handle(
            &path,
            FILE_WRITE_EA | FILE_READ_EA | GENERIC_READ,
            OPEN_EXISTING,
            0,
            |h| {
                let mut iosb = IoStatusBlock {
                    status: 0,
                    information: 0,
                };
                // SAFETY: `ea` is a well-formed single-entry list.
                let status =
                    unsafe { NtSetEaFile(h, &mut iosb, ea.as_ptr().cast(), ea.len() as u32) };
                if status < 0 {
                    return Err(status as u32);
                }
                let mut out = vec![0u8; 1024];
                // SAFETY: `out` is writable for its length.
                let status = unsafe {
                    NtQueryEaFile(
                        h,
                        &mut iosb,
                        out.as_mut_ptr().cast(),
                        out.len() as u32,
                        0,
                        std::ptr::null(),
                        0,
                        std::ptr::null(),
                        1,
                    )
                };
                if status < 0 {
                    return Err(status as u32);
                }
                let found = out.windows(name.len()).any(|w| w == name)
                    && out.windows(value.len()).any(|w| w == value);
                Ok((!found).then(|| "missing".to_string()))
            },
        )
    }

    fn feature_open_by_file_id(dir: &str, key: &str) -> FeatureResult {
        const FILE_ID_INFO: u32 = 0x12;
        const EXTENDED_FILE_ID_TYPE: u32 = 2;
        let path = format!(r"{dir}\{key}-byid.txt");
        write_file(&path, b"BYID")?;
        // FILE_ID_INFO: ULONGLONG VolumeSerialNumber; FILE_ID_128 FileId.
        let id = with_handle(&path, GENERIC_READ, OPEN_EXISTING, 0, |h| {
            let mut info = [0u8; 24];
            // SAFETY: `info` is writable for its length.
            if unsafe {
                GetFileInformationByHandleEx(h, FILE_ID_INFO, info.as_mut_ptr().cast(), 24)
            } == 0
            {
                return Err(last_error());
            }
            Ok(info)
        })?;
        if id[8..].iter().all(|b| *b == 0) {
            return Ok(Some("zero-id".into()));
        }
        // FILE_ID_DESCRIPTOR: DWORD dwSize; FILE_ID_TYPE Type; union (16
        // bytes, 8-aligned) at 8.
        let mut descriptor = [0u8; 24];
        descriptor[0..4].copy_from_slice(&24u32.to_le_bytes());
        descriptor[4..8].copy_from_slice(&EXTENDED_FILE_ID_TYPE.to_le_bytes());
        descriptor[8..24].copy_from_slice(&id[8..24]);
        let hint = open_with(
            dir,
            GENERIC_READ,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS_,
        )?;
        // SAFETY: `descriptor` is a FILE_ID_DESCRIPTOR; `hint` is live.
        let h = unsafe {
            OpenFileById(
                hint,
                descriptor.as_ptr().cast(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                0,
            )
        };
        let err = last_error();
        // SAFETY: closes the hint handle.
        unsafe { CloseHandle(hint) };
        if h == INVALID_HANDLE_VALUE {
            return Err(err);
        }
        let mut buf = [0u8; 16];
        let mut read = 0u32;
        // SAFETY: `h` is live; `buf` is writable.
        let ok = unsafe {
            ReadFile(
                h,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut read,
                std::ptr::null_mut(),
            )
        };
        // SAFETY: closes the handle OpenFileById returned.
        unsafe { CloseHandle(h) };
        if ok != 0 && &buf[..read as usize] == b"BYID" {
            Ok(None)
        } else {
            Ok(Some("other-file".into()))
        }
    }

    fn feature_posix_unlink(dir: &str, key: &str) -> FeatureResult {
        const DELETE: u32 = 0x0001_0000;
        const FILE_DISPOSITION_INFO_EX: u32 = 21;
        // FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
        const FLAGS: u32 = 0x1 | 0x2;
        let path = format!(r"{dir}\{key}-posix.txt");
        write_file(&path, b"x")?;
        let keeper = open_with(&path, GENERIC_READ, OPEN_EXISTING, 0)?;
        let result = with_handle(&path, DELETE, OPEN_EXISTING, 0, |h| {
            // SAFETY: a ULONG flags argument.
            if unsafe {
                SetFileInformationByHandle(
                    h,
                    FILE_DISPOSITION_INFO_EX,
                    (&FLAGS as *const u32).cast(),
                    4,
                )
            } == 0
            {
                return Err(last_error());
            }
            Ok(())
        });
        // The name is gone once the deleting handle closes, although
        // `keeper` is still open.
        let after = attributes(&path);
        // SAFETY: closes `keeper`.
        unsafe { CloseHandle(keeper) };
        result?;
        match after {
            Err(2) => Ok(None),
            Err(e) => Ok(Some(format!("after:{e}"))),
            Ok(_) => Ok(Some("still-named".into())),
        }
    }

    fn features(key: &str, dir: &str) {
        let dir = dir.trim_end_matches('\\');
        type Check = fn(&str, &str) -> FeatureResult;
        let checks: [(&str, Check); 11] = [
            ("CASE_PRESERVED_NAMES", feature_case_preserved),
            ("UNICODE_ON_DISK", feature_unicode),
            ("PERSISTENT_ACLS", feature_persistent_acls),
            ("NAMED_STREAMS", feature_named_streams),
            ("SUPPORTS_REPARSE_POINTS", feature_reparse_points),
            ("SUPPORTS_SPARSE_FILES", feature_sparse),
            ("SUPPORTS_HARD_LINKS", feature_hard_links),
            ("SUPPORTS_OBJECT_IDS", feature_object_ids),
            ("FILE_COMPRESSION", feature_compression),
            ("SUPPORTS_EXTENDED_ATTRIBUTES", feature_extended_attributes),
            ("SUPPORTS_OPEN_BY_FILE_ID", feature_open_by_file_id),
        ];
        for (name, check) in checks {
            print_feature(&format!("{key}_{name}"), check(dir, key));
        }
        print_feature(
            &format!("{key}_SUPPORTS_POSIX_UNLINK_RENAME"),
            feature_posix_unlink(dir, key),
        );
    }

    /// `FILE_INFO_BY_HANDLE_CLASS::FileIdInfo`.
    const FILE_ID_INFO_CLASS: u32 = 0x12;
    /// `FILE_INFO_BY_HANDLE_CLASS::FileIdBothDirectoryInfo` and its restart
    /// form.
    const FILE_ID_BOTH_DIRECTORY_INFO_CLASS: u32 = 0x0a;
    const FILE_ID_BOTH_DIRECTORY_RESTART_INFO_CLASS: u32 = 0x0b;
    /// `FILE_INFO_BY_HANDLE_CLASS::FileIdExtdDirectoryInfo` and its restart
    /// form: the listing with each entry's 128-bit `FILE_ID_128`.
    const FILE_ID_EXTD_DIRECTORY_INFO_CLASS: u32 = 0x13;
    const FILE_ID_EXTD_DIRECTORY_RESTART_INFO_CLASS: u32 = 0x14;
    /// `FILE_INFORMATION_CLASS::FileInternalInformation`.
    const FILE_INTERNAL_INFORMATION_CLASS: u32 = 6;
    const FILE_READ_ATTRIBUTES_: u32 = 0x80;
    const FILE_LIST_DIRECTORY_: u32 = 0x01;
    const SYNCHRONIZE_: u32 = 0x0010_0000;

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryInformationFile(
            file_handle: HANDLE,
            io_status_block: *mut IoStatusBlock,
            file_information: *mut core::ffi::c_void,
            length: u32,
            file_information_class: u32,
        ) -> i32;
    }

    /// `GetFileInformationByHandle`: `<serial>:<index>`, the pair programs
    /// compare to decide whether two handles name the same file (Rust's
    /// `same-file`, `std::fs` hard-link checks).
    fn identity_by_handle(h: HANDLE) -> Result<String, u32> {
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        // SAFETY: plain-data out structure.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `h` is live and `info` writable.
        if unsafe { GetFileInformationByHandle(h, &mut info) } == 0 {
            return Err(last_error());
        }
        let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
        Ok(format!("{:08x}:{index:016x}", info.dwVolumeSerialNumber))
    }

    /// `GetFileInformationByHandleEx(FileIdInfo)`: `<serial>:<128-bit id>`.
    fn identity_128(h: HANDLE) -> Result<String, u32> {
        // FILE_ID_INFO: ULONGLONG VolumeSerialNumber; FILE_ID_128 FileId.
        let mut info = [0u64; 3];
        // SAFETY: `info` is writable for 24 bytes.
        if unsafe {
            GetFileInformationByHandleEx(h, FILE_ID_INFO_CLASS, info.as_mut_ptr().cast(), 24)
        } == 0
        {
            return Err(last_error());
        }
        Ok(format!("{:016x}:{:016x}{:016x}", info[0], info[2], info[1]))
    }

    /// `NtQueryInformationFile(FileInternalInformation)`: the file system's
    /// 64-bit file index, as the I/O manager returns it.
    fn identity_internal(h: HANDLE) -> Result<String, u32> {
        let mut index = 0u64;
        let mut iosb = IoStatusBlock {
            status: 0,
            information: 0,
        };
        // SAFETY: `index` is writable for 8 bytes, `iosb` for the call.
        let status = unsafe {
            NtQueryInformationFile(
                h,
                &mut iosb,
                (&mut index as *mut u64).cast(),
                8,
                FILE_INTERNAL_INFORMATION_CLASS,
            )
        };
        if status < 0 {
            return Err(status as u32);
        }
        Ok(format!("{index:016x}"))
    }

    /// The `FileId` the parent directory's `FileIdBothDirectoryInfo` listing
    /// reports for `path`'s last component (MSYS2/Cygwin's `readdir` takes
    /// `d_ino` from it), matched case-insensitively.
    fn identity_listed(path: &str) -> Result<String, u32> {
        // FILE_ID_BOTH_DIR_INFO: FileNameLength @60, FileId @96 (8 bytes),
        // FileName @104.
        let id = listed_file_id(
            path,
            (
                FILE_ID_BOTH_DIRECTORY_RESTART_INFO_CLASS,
                FILE_ID_BOTH_DIRECTORY_INFO_CLASS,
            ),
            96,
            104,
        )?;
        Ok(format!("{:016x}", u64_at(&id, 0)))
    }

    /// The 128-bit `FileId` the parent directory's `FileIdExtdDirectoryInfo`
    /// listing reports for `path`'s last component, printed as `FileIdInfo`
    /// prints it (high half first).
    fn identity_listed_128(path: &str) -> Result<String, u32> {
        // FILE_ID_EXTD_DIR_INFO: FileNameLength @60, FileId @72 (16 bytes),
        // FileName @88.
        let id = listed_file_id(
            path,
            (
                FILE_ID_EXTD_DIRECTORY_RESTART_INFO_CLASS,
                FILE_ID_EXTD_DIRECTORY_INFO_CLASS,
            ),
            72,
            88,
        )?;
        Ok(format!("{:016x}{:016x}", u64_at(&id, 8), u64_at(&id, 0)))
    }

    /// The 16 bytes at `id_at` of the entry for `path`'s last component in
    /// its parent's listing of the class pair `(restart, next)`, whose
    /// entries have `NextEntryOffset` @0, `FileNameLength` @60 and the name
    /// at `name_at`; the bytes after an 8-byte id are the next field's.
    fn listed_file_id(
        path: &str,
        (restart, next): (u32, u32),
        id_at: usize,
        name_at: usize,
    ) -> Result<[u8; 16], u32> {
        let (dir, name) = path.rsplit_once('\\').ok_or(87u32)?;
        let dir = if dir.ends_with(':') {
            format!(r"{dir}\")
        } else {
            dir.to_string()
        };
        with_handle(
            &dir,
            FILE_LIST_DIRECTORY_ | SYNCHRONIZE_,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS_,
            |h| {
                let mut buf = vec![0u64; 8192];
                let mut class = restart;
                loop {
                    // SAFETY: `buf` is writable for its byte length.
                    let ok = unsafe {
                        GetFileInformationByHandleEx(
                            h,
                            class,
                            buf.as_mut_ptr().cast(),
                            (buf.len() * 8) as u32,
                        )
                    };
                    if ok == 0 {
                        return Err(last_error());
                    }
                    class = next;
                    // SAFETY: plain bytes of the `u64` storage.
                    let bytes = unsafe {
                        std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), buf.len() * 8)
                    };
                    let mut at = 0usize;
                    loop {
                        let next_entry = u32_at(bytes, at) as usize;
                        let name_len = u32_at(bytes, at + 60) as usize;
                        let entry = utf16_at(bytes, at + name_at, name_len);
                        if entry.eq_ignore_ascii_case(name) {
                            let mut id = [0u8; 16];
                            id.copy_from_slice(
                                bytes.get(at + id_at..at + id_at + 16).ok_or(87u32)?,
                            );
                            return Ok(id);
                        }
                        if next_entry == 0 {
                            break;
                        }
                        at += next_entry;
                    }
                }
            },
        )
    }

    /// `identity <key> <label>=<path>…` — for each path, every identity a
    /// program can read for the object it names: the parent listing's
    /// `FileId` (taken first, before the object is opened), then on one
    /// handle `GetFileInformationByHandle`, `FileIdInfo` and
    /// `FileInternalInformation`.
    fn identity(key: &str, items: &[String]) {
        for item in items {
            let Some((label, path)) = item.split_once('=') else {
                continue;
            };
            let k = format!("{key}_{label}");
            print_result(&format!("{k}_LISTED"), identity_listed(path));
            print_result(&format!("{k}_LISTED128"), identity_listed_128(path));
            match open_with(
                path,
                FILE_READ_ATTRIBUTES_,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS_,
            ) {
                Ok(h) => {
                    print_result(&format!("{k}_INFO"), identity_by_handle(h));
                    print_result(&format!("{k}_ID128"), identity_128(h));
                    print_result(&format!("{k}_INTERNAL"), identity_internal(h));
                    // SAFETY: closes the handle opened above.
                    unsafe { CloseHandle(h) };
                }
                Err(code) => {
                    for class in ["INFO", "ID128", "INTERNAL"] {
                        println!("{k}_{class}=ERR:{code}");
                    }
                }
            }
        }
    }

    // ── A handle another process holds (`handoff`) ──────────────────────

    const HANDLE_FLAG_INHERIT_: u32 = 0x1;
    const STARTF_USESTDHANDLES_: u32 = 0x100;
    const CREATE_SUSPENDED_: u32 = 0x4;
    const STD_OUTPUT_HANDLE_: u32 = -11i32 as u32;
    const STD_ERROR_HANDLE_: u32 = -12i32 as u32;
    const DUPLICATE_SAME_ACCESS_: u32 = 0x2;

    /// `SECURITY_ATTRIBUTES` (`minwinbase.h`).
    #[repr(C)]
    struct SecurityAttributes {
        length: u32,
        security_descriptor: *mut core::ffi::c_void,
        inherit_handle: i32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreatePipe(
            read_pipe: *mut HANDLE,
            write_pipe: *mut HANDLE,
            attributes: *const SecurityAttributes,
            size: u32,
        ) -> i32;
        fn SetHandleInformation(handle: HANDLE, mask: u32, flags: u32) -> i32;
        fn GetHandleInformation(handle: HANDLE, flags: *mut u32) -> i32;
        fn GetStdHandle(which: u32) -> HANDLE;
        fn ResumeThread(thread: HANDLE) -> u32;
        fn CreateEventW(
            attributes: *const SecurityAttributes,
            manual_reset: i32,
            initial_state: i32,
            name: *const u16,
        ) -> HANDLE;
        fn SetEvent(event: HANDLE) -> i32;
        fn DuplicateHandle(
            source_process: HANDLE,
            source: HANDLE,
            target_process: HANDLE,
            target: *mut HANDLE,
            access: u32,
            inherit: i32,
            options: u32,
        ) -> i32;
        #[link_name = "CreateFileW"]
        fn CreateFileWithAttributes(
            name: *const u16,
            access: u32,
            share: u32,
            attributes: *const SecurityAttributes,
            disposition: u32,
            flags: u32,
            template: HANDLE,
        ) -> HANDLE;
    }

    /// How `handoff` passes its handle to a child.
    #[derive(Clone, Copy)]
    enum Handoff {
        /// Inherited: opened inheritable (`SECURITY_ATTRIBUTES::bInheritHandle`).
        InheritOpen,
        /// Inherited: made inheritable after the open (`SetHandleInformation`).
        InheritSet,
        /// `DuplicateHandle` into a child created suspended, before it runs.
        DupSuspended,
        /// `DuplicateHandle` into a child that is running and has already
        /// used the workspace.
        DupRunning,
    }

    const HANDOFFS: [(&str, Handoff); 4] = [
        ("INHERIT_OPEN", Handoff::InheritOpen),
        ("INHERIT_SET", Handoff::InheritSet),
        ("DUP_SUSPENDED", Handoff::DupSuspended),
        ("DUP_RUNNING", Handoff::DupRunning),
    ];

    /// The identity classes of the handle `h`, keyed `<k>_INFO`, `_ID128`
    /// and `_INTERNAL`.
    fn print_handle_identity(k: &str, h: HANDLE) {
        print_result(&format!("{k}_INFO"), identity_by_handle(h));
        print_result(&format!("{k}_ID128"), identity_128(h));
        print_result(&format!("{k}_INTERNAL"), identity_internal(h));
    }

    /// `handoff <key> <path>` — does a process handed a handle on `path` by
    /// another process read the identity the owner reads
    /// (`Local-Sandboxing-on-Windows.md` § 5.8 "File identity")? Prints
    /// `<key>_OWNER_{INFO,ID128,INTERNAL}` for this process's own handle,
    /// then for each [`HANDOFFS`] entry runs this executable as
    /// `handle-identity`, which prints `<key>_<HOW>_{INFO,ID128,INTERNAL}`
    /// for the handle it was given. `<key>_<HOW>` is the child's exit code
    /// (or the error that kept it from running), and `<key>_<HOW>_FLAGS` an
    /// inherited handle's `GetHandleInformation` flags.
    fn handoff(key: &str, path: &str) {
        let exe = match std::env::current_exe() {
            Ok(exe) => exe.to_string_lossy().into_owned(),
            Err(e) => {
                println!("{key}=ERR:{}", e.raw_os_error().unwrap_or(0));
                return;
            }
        };
        let owner = match open_with(
            path,
            GENERIC_READ | FILE_READ_ATTRIBUTES_,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS_,
        ) {
            Ok(h) => h,
            Err(code) => {
                println!("{key}=ERR:{code}");
                return;
            }
        };
        print_handle_identity(&format!("{key}_OWNER"), owner);
        for (how, mode) in HANDOFFS {
            let k = format!("{key}_{how}");
            let result = handoff_one(&exe, &k, path, owner, mode);
            print_result(&k, result.map(|code| format!("exit={code}")));
        }
        // SAFETY: closes the handle opened above.
        unsafe { CloseHandle(owner) };
    }

    /// Pass a handle on `path` (or `owner` itself) to a child running
    /// `handle-identity <k>`, the way `mode` names; the child's exit code.
    fn handoff_one(
        exe: &str,
        k: &str,
        path: &str,
        owner: HANDLE,
        mode: Handoff,
    ) -> Result<u32, u32> {
        let inheritable = SecurityAttributes {
            length: std::mem::size_of::<SecurityAttributes>() as u32,
            security_descriptor: std::ptr::null_mut(),
            inherit_handle: 1,
        };
        // SAFETY: `GetStdHandle` only reads this process's parameters.
        let (stdout, stderr) = unsafe {
            (
                GetStdHandle(STD_OUTPUT_HANDLE_),
                GetStdHandle(STD_ERROR_HANDLE_),
            )
        };
        match mode {
            Handoff::InheritOpen | Handoff::InheritSet => {
                let h = if matches!(mode, Handoff::InheritOpen) {
                    let wide = to_wide(path);
                    // SAFETY: `wide` is NUL-terminated; `inheritable` outlives the call.
                    let h = unsafe {
                        CreateFileWithAttributes(
                            wide.as_ptr(),
                            GENERIC_READ | FILE_READ_ATTRIBUTES_,
                            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                            &inheritable,
                            OPEN_EXISTING,
                            FILE_FLAG_BACKUP_SEMANTICS_,
                            std::ptr::null_mut(),
                        )
                    };
                    if h == INVALID_HANDLE_VALUE {
                        return Err(last_error());
                    }
                    h
                } else {
                    let h = open_with(
                        path,
                        GENERIC_READ | FILE_READ_ATTRIBUTES_,
                        OPEN_EXISTING,
                        FILE_FLAG_BACKUP_SEMANTICS_,
                    )?;
                    // SAFETY: `h` is live.
                    if unsafe {
                        SetHandleInformation(h, HANDLE_FLAG_INHERIT_, HANDLE_FLAG_INHERIT_)
                    } == 0
                    {
                        let code = last_error();
                        // SAFETY: closes the handle opened above.
                        unsafe { CloseHandle(h) };
                        return Err(code);
                    }
                    h
                };
                let mut flags = 0u32;
                // SAFETY: `h` is live and `flags` writable.
                let flags = if unsafe { GetHandleInformation(h, &mut flags) } != 0 {
                    Ok(format!("{flags:#x}"))
                } else {
                    Err(last_error())
                };
                print_result(&format!("{k}_FLAGS"), flags);
                let args = format!("handle-identity {k} {}", h as usize);
                let result =
                    spawn_probe_child(exe, &args, [std::ptr::null_mut(), stdout, stderr], 0)
                        .and_then(|child| wait_child(child, |_| Ok(())));
                // SAFETY: closes the handle opened above.
                unsafe { CloseHandle(h) };
                result
            }
            Handoff::DupSuspended | Handoff::DupRunning => {
                let running = matches!(mode, Handoff::DupRunning);
                // The child reads the handle's value from its stdin; a running
                // child sets an inheritable event once it has used the
                // workspace (its stdout and stderr stay this process's, which
                // carry the shim's log lines when they are enabled).
                let (stdin_read, stdin_write) = anonymous_pipe(&inheritable)?;
                let ready = if running {
                    // SAFETY: `inheritable` outlives the call; an unnamed,
                    // manual-reset, initially unset event.
                    let event = unsafe { CreateEventW(&inheritable, 1, 0, std::ptr::null()) };
                    if event.is_null() {
                        let code = last_error();
                        // SAFETY: closes the pipe made above.
                        unsafe {
                            CloseHandle(stdin_read);
                            CloseHandle(stdin_write);
                        }
                        return Err(code);
                    }
                    Some(event)
                } else {
                    None
                };
                // SAFETY: the child must not inherit this process's end.
                unsafe { SetHandleInformation(stdin_write, HANDLE_FLAG_INHERIT_, 0) };
                let args = match ready {
                    Some(event) => {
                        format!("handle-identity {k} - \"{path}\" {}", event as usize)
                    }
                    None => format!("handle-identity {k} -"),
                };
                let flags = if running { 0 } else { CREATE_SUSPENDED_ };
                let spawned = spawn_probe_child(exe, &args, [stdin_read, stdout, stderr], flags);
                // SAFETY: the child holds its own copy of its end.
                unsafe { CloseHandle(stdin_read) };
                let result = spawned.and_then(|child| {
                    wait_child(child, |(process, thread)| {
                        if let Some(event) = ready {
                            // Wait until the child has used the workspace.
                            // SAFETY: `event` is live.
                            if unsafe { WaitForSingleObject(event, 120_000) } != WAIT_OBJECT_0 {
                                return Err(1460); // ERROR_TIMEOUT
                            }
                        }
                        let mut in_child: HANDLE = std::ptr::null_mut();
                        // SAFETY: `owner` and `process` are live.
                        let ok = unsafe {
                            DuplicateHandle(
                                GetCurrentProcess(),
                                owner,
                                process,
                                &mut in_child,
                                0,
                                0,
                                DUPLICATE_SAME_ACCESS_,
                            )
                        };
                        let value = if ok == 0 {
                            println!("{k}_DUP=ERR:{}", last_error());
                            0
                        } else {
                            in_child as usize
                        };
                        let line = format!("{value}\n");
                        let mut written = 0u32;
                        // SAFETY: `line` is live for its length; `thread` is live.
                        unsafe {
                            WriteFile(
                                stdin_write,
                                line.as_ptr(),
                                line.len() as u32,
                                &mut written,
                                std::ptr::null_mut(),
                            );
                            if !running {
                                ResumeThread(thread);
                            }
                        }
                        Ok(())
                    })
                });
                // SAFETY: closes the handles this process still holds.
                unsafe {
                    CloseHandle(stdin_write);
                    if let Some(event) = ready {
                        CloseHandle(event);
                    }
                }
                result
            }
        }
    }

    /// An anonymous pipe made with `attributes`; its read and write ends.
    fn anonymous_pipe(attributes: &SecurityAttributes) -> Result<(HANDLE, HANDLE), u32> {
        let (mut read, mut write): (HANDLE, HANDLE) = (std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: both outputs are writable; `attributes` outlives the call.
        if unsafe { CreatePipe(&mut read, &mut write, attributes, 0) } == 0 {
            return Err(last_error());
        }
        Ok((read, write))
    }

    /// Start `"exe" args` with handle inheritance on, `flags`, and the
    /// standard handles `std` (stdin, stdout, stderr); its process and
    /// thread handles.
    fn spawn_probe_child(
        exe: &str,
        args: &str,
        std: [HANDLE; 3],
        flags: u32,
    ) -> Result<(HANDLE, HANDLE), u32> {
        let mut cmd = to_wide(&format!("\"{exe}\" {args}"));
        // SAFETY: an all-zero STARTUPINFOW with `cb` set is a valid input.
        let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        si.dwFlags = STARTF_USESTDHANDLES_;
        si.hStdInput = std[0];
        si.hStdOutput = std[1];
        si.hStdError = std[2];
        // SAFETY: an all-zero PROCESS_INFORMATION is a valid output buffer.
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `cmd` is a writable NUL-terminated command line.
        let ok = unsafe {
            CreateProcessW(
                std::ptr::null(),
                cmd.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
                flags,
                std::ptr::null(),
                std::ptr::null(),
                &si,
                &mut pi,
            )
        };
        if ok == 0 {
            return Err(last_error());
        }
        Ok((pi.hProcess, pi.hThread))
    }

    /// Run `before` on a started child's process and thread handles, then
    /// wait for the child to exit; its exit code.
    fn wait_child(
        (process, thread): (HANDLE, HANDLE),
        before: impl FnOnce((HANDLE, HANDLE)) -> Result<(), u32>,
    ) -> Result<u32, u32> {
        let result = before((process, thread)).and_then(|()| {
            let mut code = 0u32;
            // SAFETY: `process` is live.
            unsafe {
                if WaitForSingleObject(process, 120_000) != WAIT_OBJECT_0 {
                    return Err(1460); // ERROR_TIMEOUT
                }
                GetExitCodeProcess(process, &mut code);
            }
            Ok(code)
        });
        // SAFETY: closes the handles `spawn_probe_child` returned.
        unsafe {
            CloseHandle(thread);
            CloseHandle(process);
        }
        result
    }

    /// `handle-identity <k> <handle|-> [<path> <event>]` — the child half of
    /// `handoff`: the identity classes of the handle whose value is given, or
    /// read from stdin (`-`). With `<path>`, first open and query it — so this
    /// process has used the workspace before it is handed the handle — and
    /// then set the inherited event whose value is `<event>` to say so.
    fn handle_identity(k: &str, value: &str, warm: Option<(&str, &str)>) {
        if let Some((path, event)) = warm {
            if let Ok(h) = open_with(
                path,
                FILE_READ_ATTRIBUTES_,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS_,
            ) {
                let _ = identity_by_handle(h);
                // SAFETY: closes the handle opened above.
                unsafe { CloseHandle(h) };
            }
            if let Ok(event) = event.parse::<usize>() {
                // SAFETY: the event this process inherited; setting another
                // handle's value only fails.
                unsafe { SetEvent(event as HANDLE) };
            }
        }
        let value = if value == "-" {
            let mut line = String::new();
            let _ = std::io::stdin().read_line(&mut line);
            line.trim().to_string()
        } else {
            value.to_string()
        };
        let Ok(raw) = value.parse::<usize>() else {
            println!("{k}=ERR:87");
            return;
        };
        let h = raw as HANDLE;
        print_handle_identity(k, h);
        // SAFETY: the handle was given to this process, which owns it now.
        unsafe { CloseHandle(h) };
    }

    // ── A handle value that names something else later (`handoff-move`) ──

    const DUPLICATE_CLOSE_SOURCE_: u32 = 0x1;
    const DELETE_ACCESS_: u32 = 0x0001_0000;
    /// `FILE_INFO_BY_HANDLE_CLASS` values (`minwinbase.h`).
    const FILE_RENAME_INFO_CLASS: u32 = 3;
    const FILE_DISPOSITION_INFO_CLASS: u32 = 4;
    /// How many opens `open_at_value` tries before giving up on a value.
    const REUSE_ATTEMPTS: usize = 64;
    /// How many times the `MV` case moves a handle before giving up on an
    /// open landing on its value.
    const MOVE_ATTEMPTS: usize = 8;

    /// `<path>:present` or `<path>:ERR:<code>` for the name `path`.
    fn presence(path: &str) -> String {
        let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
        match attributes(path) {
            Ok(_) => format!("{name}:present"),
            Err(code) => format!("{name}:ERR:{code}"),
        }
    }

    /// `GetFinalPathNameByHandleW(VOLUME_NAME_DOS)` of the open handle `h`.
    fn final_path_of(h: HANDLE) -> Result<String, u32> {
        let mut buf = vec![0u16; 1024];
        // SAFETY: `h` is a handle value; the buffer length is in characters.
        let len = unsafe { GetFinalPathNameByHandleW(h, buf.as_mut_ptr(), buf.len() as u32, 0) };
        if len == 0 || len as usize >= buf.len() {
            return Err(last_error());
        }
        Ok(String::from_utf16_lossy(&buf[..len as usize]))
    }

    /// `SetFileInformationByHandle(FileRenameInfo)`: rename what `h` names to
    /// the absolute path `to`, not replacing an existing file.
    fn rename_by_handle(h: HANDLE, to: &str) -> Result<String, u32> {
        rename_by_handle_with(h, to, FILE_RENAME_INFO_CLASS, 0)
    }

    /// `SetFileInformationByHandle` of the rename class `class` —
    /// `FileRenameInfo`, whose first member is `ReplaceIfExists`, or
    /// `FileRenameInfoEx`, whose first member is the `FILE_RENAME_FLAG_*`
    /// bits — with `flags` in that member: rename what `h` names to the
    /// absolute path `to`
    /// (<https://learn.microsoft.com/windows/win32/api/winbase/ns-winbase-file_rename_info>).
    fn rename_by_handle_with(h: HANDLE, to: &str, class: u32, flags: u32) -> Result<String, u32> {
        // FILE_RENAME_INFO (x64): Flags/ReplaceIfExists @0, RootDirectory
        // @8, FileNameLength @16, FileName @20.
        let name: Vec<u16> = std::ffi::OsStr::new(to).encode_wide().collect();
        let mut buf = vec![0u8; 20 + name.len() * 2 + 2];
        buf[0..4].copy_from_slice(&flags.to_le_bytes());
        buf[16..20].copy_from_slice(&((name.len() * 2) as u32).to_le_bytes());
        for (i, unit) in name.iter().enumerate() {
            buf[20 + i * 2..22 + i * 2].copy_from_slice(&unit.to_le_bytes());
        }
        // SAFETY: `buf` is a FILE_RENAME_INFO of its length.
        bool_result(unsafe {
            SetFileInformationByHandle(h, class, buf.as_ptr().cast(), buf.len() as u32)
        })
    }

    /// Open `path` for `access` until an open returns the handle value
    /// `value` (the kernel hands out a freed value again); the handle at
    /// `value`, if one landed there, and every other handle opened on the
    /// way, which the caller closes with [`close_all`].
    fn open_at_value(path: &str, access: u32, value: HANDLE) -> (Option<HANDLE>, Vec<HANDLE>) {
        let mut others = Vec::new();
        for _ in 0..REUSE_ATTEMPTS {
            match open_with(path, access, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS_) {
                Ok(h) if h == value => return (Some(h), others),
                Ok(h) => others.push(h),
                Err(_) => break,
            }
        }
        (None, others)
    }

    fn close_all(handles: &[HANDLE]) {
        for &h in handles {
            // SAFETY: each is a handle this process opened and still owns.
            unsafe { CloseHandle(h) };
        }
    }

    /// How a handle is moved into another process.
    #[derive(Clone, Copy)]
    enum MoveWith {
        /// `kernel32!DuplicateHandle`.
        DuplicateHandle,
        /// `ntdll!NtDuplicateObject`, as a program that skips kernel32 calls it.
        NtDuplicateObject,
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtDuplicateObject(
            source_process: HANDLE,
            source: HANDLE,
            target_process: HANDLE,
            target: *mut HANDLE,
            access: u32,
            attributes: u32,
            options: u32,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> HANDLE;
        fn GetCurrentProcessId() -> u32;
    }

    /// Duplicate this process's handle `h` into `process` `with`
    /// `DUPLICATE_SAME_ACCESS` and `options`, writing the duplicate's value to
    /// `target`. `Err` carries the last error, or the `NTSTATUS` for
    /// `NtDuplicateObject`
    /// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-zwduplicateobject>).
    fn duplicate_with(
        with: MoveWith,
        h: HANDLE,
        process: HANDLE,
        target: &mut HANDLE,
        options: u32,
    ) -> Result<String, u32> {
        let options = DUPLICATE_SAME_ACCESS_ | options;
        match with {
            // SAFETY: `h` and `process` are live; `target` is writable.
            MoveWith::DuplicateHandle => bool_result(unsafe {
                DuplicateHandle(GetCurrentProcess(), h, process, target, 0, 0, options)
            }),
            MoveWith::NtDuplicateObject => {
                // SAFETY: as above.
                let status = unsafe {
                    NtDuplicateObject(GetCurrentProcess(), h, process, target, 0, 0, options)
                };
                if status < 0 {
                    Err(status as u32)
                } else {
                    Ok(String::new())
                }
            }
        }
    }

    /// `PROCESS_DUP_HANDLE` (`winnt.h`).
    const PROCESS_DUP_HANDLE_: u32 = 0x40;

    /// Start `handle-identity <k> -` suspended, move `h` into it `with`
    /// `DUPLICATE_SAME_ACCESS | DUPLICATE_CLOSE_SOURCE` and tell it the value;
    /// `<k>_DUP` is the call's result and `<k>_VALUES`
    /// `<value here>-><value there>`. Returns the child's process and thread
    /// handles (still suspended) for [`wait_child`].
    fn move_into_suspended_child(
        exe: &str,
        k: &str,
        h: HANDLE,
        with: MoveWith,
    ) -> Result<(HANDLE, HANDLE), u32> {
        pass_into_suspended_child(
            exe,
            &format!("handle-identity {k} -"),
            &[(k, h)],
            with,
            DUPLICATE_CLOSE_SOURCE_,
            None,
        )
    }

    /// Start this executable with `args` (a child half that reads handle
    /// values from its stdin, one per line) suspended, duplicate each handle
    /// of `passes` into it `with` `DUPLICATE_SAME_ACCESS | options` and write
    /// the duplicates' values to its stdin, in order; for each `(k, h)`,
    /// `<k>_DUP` is the call's result and `<k>_VALUES`
    /// `<value here>-><value there>`. Returns the child's process and thread
    /// handles (still suspended) for [`wait_child`].
    ///
    /// With `ready`, an inheritable event the child sets once it has used
    /// the workspace (named in `args`), the child is started running instead
    /// and the handles are duplicated into it once it has set the event: a
    /// process that is already running when a handle is passed to it
    /// (`<k>_READY` is the wait's failure, if it times out).
    fn pass_into_suspended_child(
        exe: &str,
        args: &str,
        passes: &[(&str, HANDLE)],
        with: MoveWith,
        options: u32,
        ready: Option<HANDLE>,
    ) -> Result<(HANDLE, HANDLE), u32> {
        let inheritable = SecurityAttributes {
            length: std::mem::size_of::<SecurityAttributes>() as u32,
            security_descriptor: std::ptr::null_mut(),
            inherit_handle: 1,
        };
        // SAFETY: `GetStdHandle` only reads this process's parameters.
        let (stdout, stderr) = unsafe {
            (
                GetStdHandle(STD_OUTPUT_HANDLE_),
                GetStdHandle(STD_ERROR_HANDLE_),
            )
        };
        let (stdin_read, stdin_write) = anonymous_pipe(&inheritable)?;
        // SAFETY: the child must not inherit this process's end.
        unsafe { SetHandleInformation(stdin_write, HANDLE_FLAG_INHERIT_, 0) };
        let flags = if ready.is_some() {
            0
        } else {
            CREATE_SUSPENDED_
        };
        let spawned = spawn_probe_child(exe, args, [stdin_read, stdout, stderr], flags);
        // SAFETY: the child holds its own copy of its end.
        unsafe { CloseHandle(stdin_read) };
        let (process, thread) = match spawned {
            Ok(child) => child,
            Err(code) => {
                // SAFETY: closes the pipe end made above.
                unsafe { CloseHandle(stdin_write) };
                return Err(code);
            }
        };
        if let Some(event) = ready {
            // SAFETY: `event` is a live event handle.
            if unsafe { WaitForSingleObject(event, 120_000) } != WAIT_OBJECT_0 {
                for &(k, _) in passes {
                    println!("{k}_READY=ERR:1460"); // ERROR_TIMEOUT
                }
            }
        }
        let mut line = String::new();
        for &(k, h) in passes {
            let mut in_child: HANDLE = std::ptr::null_mut();
            let ok = duplicate_with(with, h, process, &mut in_child, options);
            print_result(&format!("{k}_DUP"), ok);
            println!("{k}_VALUES={}->{}", h as usize, in_child as usize);
            line.push_str(&format!("{}\n", in_child as usize));
        }
        let mut written = 0u32;
        // SAFETY: `line` is live for its length.
        unsafe {
            WriteFile(
                stdin_write,
                line.as_ptr(),
                line.len() as u32,
                &mut written,
                std::ptr::null_mut(),
            );
            CloseHandle(stdin_write);
        }
        Ok((process, thread))
    }

    /// Resume a child [`move_into_suspended_child`] started and wait for it;
    /// `<k>` is its exit.
    fn finish_child(k: &str, child: Result<(HANDLE, HANDLE), u32>) {
        let result = child.and_then(|child| {
            wait_child(child, |(_, thread)| {
                // SAFETY: `thread` is the suspended child's primary thread.
                unsafe { ResumeThread(thread) };
                Ok(())
            })
        });
        print_result(k, result.map(|code| format!("exit={code}")));
    }

    /// One move-then-reuse case of [`handoff_move`], keyed `<k>`: open
    /// `path`, give the handle up — moved into a suspended child `with`
    /// `DUPLICATE_CLOSE_SOURCE`, or, for `None`, pulled out of this process by
    /// a running child that duplicates it into itself with
    /// `DUPLICATE_CLOSE_SOURCE` (`pull-handle`) — and open `other` until an
    /// open lands on the value. The shim may itself take the freed value
    /// while it handles the move (a connection to its daemon), so the move is
    /// repeated, `_ATTEMPTS` times at most [`MOVE_ATTEMPTS`], until an open
    /// lands on it. Then: the identity and final path at the value
    /// (`_REUSED_*`), a rename through it to `rename_to` (`_RENAME`), and
    /// which of the two names exist afterwards (`_AFTER`).
    fn move_case(
        exe: &str,
        k: &str,
        path: &str,
        other: &str,
        rename_to: &str,
        with: Option<MoveWith>,
    ) {
        let read = GENERIC_READ | FILE_READ_ATTRIBUTES_;
        for attempt in 1..=MOVE_ATTEMPTS {
            let h = match open_with(path, read, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS_) {
                Ok(h) => h,
                Err(code) => {
                    println!("{k}=ERR:{code}");
                    break;
                }
            };
            print_handle_identity(&format!("{k}_OWNER"), h);
            let child_key = format!("{k}_CHILD");
            let child = match with {
                Some(with) => move_into_suspended_child(exe, &child_key, h, with),
                None => {
                    // SAFETY: reads this process's id.
                    let pid = unsafe { GetCurrentProcessId() };
                    let args = format!("pull-handle {child_key} {pid} {}", h as usize);
                    // SAFETY: `GetStdHandle` only reads this process's parameters.
                    let std = unsafe {
                        [
                            std::ptr::null_mut(),
                            GetStdHandle(STD_OUTPUT_HANDLE_),
                            GetStdHandle(STD_ERROR_HANDLE_),
                        ]
                    };
                    let pulled = spawn_probe_child(exe, &args, std, 0)
                        .and_then(|child| wait_child(child, |_| Ok(())));
                    print_result(&child_key, pulled.map(|code| format!("exit={code}")));
                    let mut flags = 0u32;
                    // SAFETY: only reads this process's handle table.
                    if unsafe { GetHandleInformation(h, &mut flags) } != 0 {
                        // The child could not pull it (`<k>_CHILD_DUP` says
                        // why): the handle is still this process's.
                        println!("{k}_PULLED=no");
                        close_all(&[h]);
                        break;
                    }
                    Err(0)
                }
            };
            let (reused, others) = open_at_value(other, read, h);
            let finish = |child: Result<(HANDLE, HANDLE), u32>| {
                if with.is_some() {
                    finish_child(&child_key, child);
                }
            };
            let Some(r) = reused else {
                close_all(&others);
                finish(child);
                if attempt == MOVE_ATTEMPTS {
                    println!("{k}_REUSED=no");
                }
                continue;
            };
            println!("{k}_REUSED=yes");
            println!("{k}_ATTEMPTS={attempt}");
            print_handle_identity(&format!("{k}_REUSED"), r);
            print_result(&format!("{k}_REUSED_PATH"), final_path_of(r));
            print_result(&format!("{k}_RENAME"), rename_by_handle(r, rename_to));
            close_all(&[r]);
            close_all(&others);
            finish(child);
            break;
        }
        println!("{k}_AFTER={},{}", presence(path), presence(rename_to));
    }

    /// `pull-handle <k> <pid> <value>` — the child half of `handoff-move`'s
    /// `PL` case: duplicate the handle `<value>` of process `<pid>` into this
    /// process with `DUPLICATE_CLOSE_SOURCE`, which closes it there
    /// (`<k>_DUP`), and report the identity of the copy (`<k>_*`).
    fn pull_handle(k: &str, pid: &str, value: &str) {
        let (Ok(pid), Ok(value)) = (pid.parse::<u32>(), value.parse::<usize>()) else {
            println!("{k}_DUP=ERR:87");
            return;
        };
        // SAFETY: plain call; a null result is checked.
        let process = unsafe { OpenProcess(PROCESS_DUP_HANDLE_, 0, pid) };
        if process.is_null() {
            println!("{k}_DUP=ERR:open:{}", last_error());
            return;
        }
        let mut pulled: HANDLE = std::ptr::null_mut();
        // SAFETY: `process` is live; `pulled` is writable.
        let ok = unsafe {
            DuplicateHandle(
                process,
                value as HANDLE,
                GetCurrentProcess(),
                &mut pulled,
                0,
                0,
                DUPLICATE_SAME_ACCESS_ | DUPLICATE_CLOSE_SOURCE_,
            )
        };
        print_result(&format!("{k}_DUP"), bool_result(ok));
        if ok != 0 {
            print_handle_identity(k, pulled);
            close_all(&[pulled]);
        }
        close_all(&[process]);
    }

    /// `handoff-move <key> <dir> <other>` — a handle this process gives up
    /// leaves nothing behind at its value
    /// (`Local-Sandboxing-on-Windows.md` § 1.2, § 5.8 "File identity"). Every
    /// case frees a handle on a file in `<dir>` and then opens another object
    /// until an open lands on the freed value, and reports what the new
    /// handle names and what operations through it do:
    ///
    /// * `<key>_MV` — `move.txt` moved into a suspended child with
    ///   `DuplicateHandle(DUPLICATE_CLOSE_SOURCE)`: the child's identity of
    ///   it (`_CHILD_{INFO,ID128,INTERNAL}`, against `_OWNER_*`); then
    ///   `<other>` opened at the value (`_REUSED`; see [`move_case`]): its
    ///   identity and final path (`_REUSED_*`, against `<key>_OTHER_*` from
    ///   an open elsewhere), a rename of it to `<dir>\moved-away.txt`
    ///   (`_RENAME`) and which of the two names exist afterwards (`_AFTER`).
    /// * `<key>_NT` — the same for `ntmove.txt` moved with
    ///   `NtDuplicateObject(DUPLICATE_CLOSE_SOURCE)`.
    /// * `<key>_PL` — the same for `pull.txt` pulled out of this process by a
    ///   running child with `DuplicateHandle(<this process>, …,
    ///   DUPLICATE_CLOSE_SOURCE)`; `_PULLED=no` when the child could not
    ///   (`_CHILD_DUP`: a sandboxed process may not open this one for
    ///   `PROCESS_DUP_HANDLE`).
    /// * `<key>_MD` — `movedel.txt`, opened for `DELETE` and marked
    ///   delete-on-close (`_SET`), moved into a suspended child the same way;
    ///   `<other>` opened at the value and closed (`_REUSED`); whether
    ///   `movedel.txt` exists while the child still holds it (`_HELD`) and
    ///   after the child has closed it (`_AFTER`).
    /// * `<key>_NTMD` — the same for `ntmovedel.txt` moved with
    ///   `NtDuplicateObject`.
    /// * `<key>_SM` — `same.txt` moved within this process
    ///   (`DUPLICATE_CLOSE_SOURCE` into this process): `_VALUES`, the moved
    ///   handle's identity (`_MOVED_*`, against `_OWNER_*`), and, when the
    ///   value changed, `<other>` opened at the old value (`_REUSED_*`).
    /// * `<key>_NTSM` — the same for `ntsame.txt` moved with
    ///   `NtDuplicateObject`.
    /// * `<key>_RU` — `reuse1.txt` duplicated within this process and its
    ///   first handle closed; `reuse2.txt` opened at the freed value
    ///   (`_REUSED`): its identity (`_REUSED_*`, against `_TWO_*`), a rename
    ///   of it to `<dir>\reuse-renamed.txt` (`_RENAME`), and afterwards the
    ///   content of `reuse-renamed.txt` (`_RENAMED`: which file moved) and of
    ///   `reuse1.txt` (`_ONE`). Every file holds its own name.
    /// * `<key>_CP` — `copy.txt` duplicated within this process (no
    ///   `DUPLICATE_CLOSE_SOURCE`) and its first handle closed: the copy's
    ///   identity and final path (`_COPY_*`, against `_OWNER_*`).
    /// * `<key>_NTCP` — the same for `ntcopy.txt` copied with
    ///   `NtDuplicateObject`.
    ///
    /// The `_DUP` results are keyed `<key>_<case>_CHILD_DUP`. The `_RENAME`, `_AFTER`, `_RENAMED` and `_ONE`
    /// results are compared with a host run on identical files.
    fn handoff_move(key: &str, dir: &str, other: &str) {
        let exe = match std::env::current_exe() {
            Ok(exe) => exe.to_string_lossy().into_owned(),
            Err(e) => {
                println!("{key}=ERR:{}", e.raw_os_error().unwrap_or(0));
                return;
            }
        };
        let file = |name: &str| format!(r"{dir}\{name}");
        let read = GENERIC_READ | FILE_READ_ATTRIBUTES_;
        // The other object's own identity and final path, at whatever value.
        match open_with(other, read, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS_) {
            Ok(h) => {
                print_handle_identity(&format!("{key}_OTHER"), h);
                print_result(&format!("{key}_OTHER_PATH"), final_path_of(h));
                close_all(&[h]);
            }
            Err(code) => println!("{key}_OTHER=ERR:{code}"),
        }

        // MV: moved into another process, the value then reused.
        move_case(
            &exe,
            &format!("{key}_MV"),
            &file("move.txt"),
            other,
            &file("moved-away.txt"),
            Some(MoveWith::DuplicateHandle),
        );
        // NT: the same move through `NtDuplicateObject`.
        move_case(
            &exe,
            &format!("{key}_NT"),
            &file("ntmove.txt"),
            other,
            &file("nt-moved-away.txt"),
            Some(MoveWith::NtDuplicateObject),
        );
        // PL: pulled out of this process by another.
        move_case(
            &exe,
            &format!("{key}_PL"),
            &file("pull.txt"),
            other,
            &file("pulled-away.txt"),
            None,
        );

        // MD: moved with a delete pending, the value reused and closed;
        // NTMD: the same through `NtDuplicateObject`.
        for (case, name, with) in [
            ("MD", "movedel.txt", MoveWith::DuplicateHandle),
            ("NTMD", "ntmovedel.txt", MoveWith::NtDuplicateObject),
        ] {
            let k = format!("{key}_{case}");
            match open_with(
                &file(name),
                read | DELETE_ACCESS_,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS_,
            ) {
                Ok(h) => {
                    let delete: u8 = 1;
                    // SAFETY: `h` is live; the buffer is one BOOLEAN.
                    let set = bool_result(unsafe {
                        SetFileInformationByHandle(
                            h,
                            FILE_DISPOSITION_INFO_CLASS,
                            (&delete as *const u8).cast(),
                            1,
                        )
                    });
                    print_result(&format!("{k}_SET"), set);
                    let child = move_into_suspended_child(&exe, &format!("{k}_CHILD"), h, with);
                    let (reused, others) = open_at_value(other, read, h);
                    println!("{k}_REUSED={}", if reused.is_some() { "yes" } else { "no" });
                    close_all(reused.as_slice());
                    close_all(&others);
                    println!("{k}_HELD={}", presence(&file(name)));
                    finish_child(&format!("{k}_CHILD"), child);
                    println!("{k}_AFTER={}", presence(&file(name)));
                }
                Err(code) => println!("{k}=ERR:{code}"),
            }
        }

        // SM: moved within this process; NTSM: the same through
        // `NtDuplicateObject`.
        for (case, name, with) in [
            ("SM", "same.txt", MoveWith::DuplicateHandle),
            ("NTSM", "ntsame.txt", MoveWith::NtDuplicateObject),
        ] {
            let k = format!("{key}_{case}");
            match open_with(
                &file(name),
                read,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS_,
            ) {
                Ok(h) => {
                    print_handle_identity(&format!("{k}_OWNER"), h);
                    let mut moved: HANDLE = std::ptr::null_mut();
                    let ok = duplicate_with(
                        with,
                        h,
                        // SAFETY: the pseudo-handle names this process.
                        unsafe { GetCurrentProcess() },
                        &mut moved,
                        DUPLICATE_CLOSE_SOURCE_,
                    );
                    let moved_ok = ok.is_ok();
                    print_result(&format!("{k}_DUP"), ok);
                    println!("{k}_VALUES={}->{}", h as usize, moved as usize);
                    if moved_ok {
                        print_handle_identity(&format!("{k}_MOVED"), moved);
                        if moved != h {
                            let (reused, others) = open_at_value(other, read, h);
                            println!("{k}_REUSED={}", if reused.is_some() { "yes" } else { "no" });
                            if let Some(r) = reused {
                                print_handle_identity(&format!("{k}_REUSED"), r);
                            }
                            close_all(reused.as_slice());
                            close_all(&others);
                        }
                        close_all(&[moved]);
                    }
                }
                Err(code) => println!("{k}=ERR:{code}"),
            }
        }

        // RU: a workspace file opened at the value a closed duplicate's
        // first handle had.
        let k = format!("{key}_RU");
        let rw = read | DELETE_ACCESS_;
        match open_with(
            &file("reuse2.txt"),
            read,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS_,
        ) {
            Ok(h) => {
                print_handle_identity(&format!("{k}_TWO"), h);
                close_all(&[h]);
            }
            Err(code) => println!("{k}_TWO=ERR:{code}"),
        }
        match open_with(
            &file("reuse1.txt"),
            rw,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS_,
        ) {
            Ok(h) => {
                let mut copy: HANDLE = std::ptr::null_mut();
                // SAFETY: `h` is live; `copy` is writable.
                let ok = unsafe {
                    DuplicateHandle(
                        GetCurrentProcess(),
                        h,
                        GetCurrentProcess(),
                        &mut copy,
                        0,
                        0,
                        DUPLICATE_SAME_ACCESS_,
                    )
                };
                print_result(&format!("{k}_DUP"), bool_result(ok));
                close_all(&[h]);
                let (reused, others) = open_at_value(&file("reuse2.txt"), rw, h);
                println!("{k}_REUSED={}", if reused.is_some() { "yes" } else { "no" });
                if let Some(r) = reused {
                    print_handle_identity(&format!("{k}_REUSED"), r);
                    print_result(
                        &format!("{k}_RENAME"),
                        rename_by_handle(r, &file("reuse-renamed.txt")),
                    );
                    close_all(&[r]);
                }
                close_all(&others);
                if ok != 0 {
                    close_all(&[copy]);
                }
                // Which file the rename moved: the new name's content, and
                // the duplicate's file's.
                print_result(
                    &format!("{k}_RENAMED"),
                    read_file(&file("reuse-renamed.txt")),
                );
                print_result(&format!("{k}_ONE"), read_file(&file("reuse1.txt")));
            }
            Err(code) => println!("{k}=ERR:{code}"),
        }

        // CP: copied within this process, the first handle then closed;
        // NTCP: the same through `NtDuplicateObject`.
        for (case, name, with) in [
            ("CP", "copy.txt", MoveWith::DuplicateHandle),
            ("NTCP", "ntcopy.txt", MoveWith::NtDuplicateObject),
        ] {
            let k = format!("{key}_{case}");
            match open_with(
                &file(name),
                read,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS_,
            ) {
                Ok(h) => {
                    print_handle_identity(&format!("{k}_OWNER"), h);
                    print_result(&format!("{k}_OWNER_PATH"), final_path_of(h));
                    let mut copy: HANDLE = std::ptr::null_mut();
                    let ok = duplicate_with(
                        with,
                        h,
                        // SAFETY: the pseudo-handle names this process.
                        unsafe { GetCurrentProcess() },
                        &mut copy,
                        0,
                    );
                    let copied = ok.is_ok();
                    print_result(&format!("{k}_DUP"), ok);
                    close_all(&[h]);
                    if copied {
                        print_handle_identity(&format!("{k}_COPY"), copy);
                        print_result(&format!("{k}_COPY_PATH"), final_path_of(copy));
                        close_all(&[copy]);
                    }
                }
                Err(code) => println!("{k}=ERR:{code}"),
            }
        }
    }

    // ── A delete pending on a passed handle (`handoff-delete`) ───────────

    /// `FILE_FLAG_DELETE_ON_CLOSE` (`fileapi.h`).
    const FILE_FLAG_DELETE_ON_CLOSE_: u32 = 0x0400_0000;

    /// How `handoff-delete` passes a handle marked for deletion to a child,
    /// and who closes the last handle.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum DeleteHandoff {
        /// Inherited (opened inheritable); the owner closes its handle, the
        /// child closes the one it inherited.
        Inherit,
        /// Inherited; the owner closes its handle, the child exits without
        /// closing the one it inherited (the kernel closes it).
        InheritExit,
        /// Duplicated into the child (`DuplicateHandle`); the owner closes
        /// its own handle, then the child closes the duplicate.
        Dup,
        /// Moved into the child (`DuplicateHandle(DUPLICATE_CLOSE_SOURCE)`);
        /// the child closes it.
        DupMove,
        /// Moved into the child; the child exits without closing it.
        DupMoveExit,
        /// Duplicated with `NtDuplicateObject`; the owner closes its own
        /// handle, then the child closes the duplicate.
        NtDup,
        /// Moved with `NtDuplicateObject(DUPLICATE_CLOSE_SOURCE)`; the child
        /// closes it.
        NtMove,
        /// Duplicated into the child; the child closes the duplicate first
        /// and the owner's handle is the last.
        OwnerLast,
        /// Duplicated into the child; the child cancels the delete
        /// (`FileDispositionInfo` `DeleteFile = FALSE`) and closes the
        /// duplicate, then the owner closes its handle: nothing is deleted.
        Cancel,
    }

    const DELETE_HANDOFFS: [(&str, DeleteHandoff); 9] = [
        ("INHERIT", DeleteHandoff::Inherit),
        ("INHERIT_EXIT", DeleteHandoff::InheritExit),
        ("DUP", DeleteHandoff::Dup),
        ("DUP_MOVE", DeleteHandoff::DupMove),
        ("DUP_MOVE_EXIT", DeleteHandoff::DupMoveExit),
        ("NT_DUP", DeleteHandoff::NtDup),
        ("NT_MOVE", DeleteHandoff::NtMove),
        ("OWNER_LAST", DeleteHandoff::OwnerLast),
        ("CANCEL", DeleteHandoff::Cancel),
    ];

    /// The name `handoff-delete` works on for one case: `object` is `F` (a
    /// file, `hd-f-<mark>-<how>.txt`) or `D` (an empty directory,
    /// `hd-d-<mark>-<how>`), `mark` `DISP` or `DOC`.
    fn handoff_delete_name(object: &str, mark: &str, how: &str) -> String {
        let stem = format!("hd-{object}-{mark}-{how}").to_ascii_lowercase();
        if object == "F" {
            format!("{stem}.txt")
        } else {
            stem
        }
    }

    /// `FileDispositionInfo` with `DeleteFile = delete` on `h`.
    fn set_delete_disposition(h: HANDLE, delete: bool) -> Result<String, u32> {
        let flag: u8 = u8::from(delete);
        // SAFETY: `h` is a handle value; the buffer is one BOOLEAN.
        bool_result(unsafe {
            SetFileInformationByHandle(
                h,
                FILE_DISPOSITION_INFO_CLASS,
                (&flag as *const u8).cast(),
                1,
            )
        })
    }

    /// `handoff-delete <key> <dir>` — does a delete pending on a handle (a
    /// delete disposition, `<mark>` `DISP`, or a `FILE_FLAG_DELETE_ON_CLOSE`
    /// open, `DOC`) travel with the handle into another process, so the
    /// object goes when the last handle anywhere is closed, as on the host
    /// (`Local-Sandboxing-on-Windows.md` § 1.2, § 5.8)? For each `<object>`
    /// — `F`, the file `hd-f-<mark>-<how>.txt`, and `D`, the empty directory
    /// `hd-d-<mark>-<how>`, both in `<dir>` and made by the caller (see
    /// [`handoff_delete_name`]) — and each [`DELETE_HANDOFFS`] entry `<how>`
    /// (`CANCEL` for `DISP` only), keyed `<key>_<object>_<mark>_<how>`:
    ///
    /// * `_SET` — the disposition (`DISP`) or the delete-on-close open
    ///   (`DOC`);
    /// * `_PASS` — the duplication (absent for inheritance);
    /// * `_HELD` — the name's presence while only the child holds the
    ///   object (the owner's handle closed or moved; the child suspended),
    ///   or, for `OWNER_LAST` and `CANCEL`, while only the owner does;
    /// * `_CHILD` — the child's exit, and `_CHILD_CANCEL` its cancel;
    /// * `_AFTER` — the name's presence once every handle is closed.
    ///
    /// The child half is `hold-handle <k> <handle|-> <close|exit|cancel>`.
    fn handoff_delete(key: &str, dir: &str) {
        let exe = match std::env::current_exe() {
            Ok(exe) => exe.to_string_lossy().into_owned(),
            Err(e) => {
                println!("{key}=ERR:{}", e.raw_os_error().unwrap_or(0));
                return;
            }
        };
        for object in ["F", "D"] {
            for mark in ["DISP", "DOC"] {
                for (how, mode) in DELETE_HANDOFFS {
                    if mark == "DOC" && mode == DeleteHandoff::Cancel {
                        continue;
                    }
                    let k = format!("{key}_{object}_{mark}_{how}");
                    let path = format!(r"{dir}\{}", handoff_delete_name(object, mark, how));
                    handoff_delete_case(&exe, &k, &path, mark == "DOC", mode);
                }
            }
        }
    }

    /// The `DuplicateHandle` / `NtDuplicateObject` call and options a
    /// duplicating [`DeleteHandoff`] passes its handle with.
    fn delete_handoff_duplication(mode: DeleteHandoff) -> (MoveWith, u32) {
        match mode {
            DeleteHandoff::NtDup => (MoveWith::NtDuplicateObject, 0),
            DeleteHandoff::NtMove => (MoveWith::NtDuplicateObject, DUPLICATE_CLOSE_SOURCE_),
            DeleteHandoff::DupMove | DeleteHandoff::DupMoveExit => {
                (MoveWith::DuplicateHandle, DUPLICATE_CLOSE_SOURCE_)
            }
            _ => (MoveWith::DuplicateHandle, 0),
        }
    }

    /// One case of [`handoff_delete`].
    fn handoff_delete_case(exe: &str, k: &str, path: &str, on_close: bool, mode: DeleteHandoff) {
        let inherit = matches!(mode, DeleteHandoff::Inherit | DeleteHandoff::InheritExit);
        let attributes = SecurityAttributes {
            length: std::mem::size_of::<SecurityAttributes>() as u32,
            security_descriptor: std::ptr::null_mut(),
            inherit_handle: i32::from(inherit),
        };
        let flags = FILE_FLAG_BACKUP_SEMANTICS_
            | if on_close {
                FILE_FLAG_DELETE_ON_CLOSE_
            } else {
                0
            };
        let wide = to_wide(path);
        // SAFETY: `wide` is NUL-terminated; `attributes` outlives the call.
        let h = unsafe {
            CreateFileWithAttributes(
                wide.as_ptr(),
                GENERIC_READ | FILE_READ_ATTRIBUTES_ | DELETE_ACCESS_,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                &attributes,
                OPEN_EXISTING,
                flags,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            println!("{k}_SET=ERR:{}", last_error());
            return;
        }
        if on_close {
            println!("{k}_SET=OK");
        } else {
            print_result(&format!("{k}_SET"), set_delete_disposition(h, true));
        }
        let child_mode = match mode {
            DeleteHandoff::InheritExit | DeleteHandoff::DupMoveExit => "exit",
            DeleteHandoff::Cancel => "cancel",
            _ => "close",
        };
        // SAFETY: `GetStdHandle` only reads this process's parameters.
        let (stdout, stderr) = unsafe {
            (
                GetStdHandle(STD_OUTPUT_HANDLE_),
                GetStdHandle(STD_ERROR_HANDLE_),
            )
        };
        let child_key = format!("{k}_CHILD");
        let mut owner_open = true;
        let child = if inherit {
            let args = format!("hold-handle {child_key} {} {child_mode}", h as usize);
            let child = spawn_probe_child(
                exe,
                &args,
                [std::ptr::null_mut(), stdout, stderr],
                CREATE_SUSPENDED_,
            );
            // The child holds the inherited handle; this one goes.
            close_all(&[h]);
            owner_open = false;
            child
        } else {
            let inheritable = SecurityAttributes {
                length: std::mem::size_of::<SecurityAttributes>() as u32,
                security_descriptor: std::ptr::null_mut(),
                inherit_handle: 1,
            };
            let (stdin_read, stdin_write) = match anonymous_pipe(&inheritable) {
                Ok(pipe) => pipe,
                Err(code) => {
                    println!("{child_key}=ERR:{code}");
                    close_all(&[h]);
                    return;
                }
            };
            // SAFETY: the child must not inherit this process's end.
            unsafe { SetHandleInformation(stdin_write, HANDLE_FLAG_INHERIT_, 0) };
            let spawned = spawn_probe_child(
                exe,
                &format!("hold-handle {child_key} - {child_mode}"),
                [stdin_read, stdout, stderr],
                CREATE_SUSPENDED_,
            );
            close_all(&[stdin_read]);
            let child = spawned.map(|(process, thread)| {
                let (with, options) = delete_handoff_duplication(mode);
                let mut in_child: HANDLE = std::ptr::null_mut();
                let passed = duplicate_with(with, h, process, &mut in_child, options);
                if options & DUPLICATE_CLOSE_SOURCE_ != 0 {
                    // Closed by the call, "regardless of any error status".
                    owner_open = false;
                }
                print_result(&format!("{k}_PASS"), passed);
                let line = format!("{}\n", in_child as usize);
                let mut written = 0u32;
                // SAFETY: `line` is live for its length.
                unsafe {
                    WriteFile(
                        stdin_write,
                        line.as_ptr(),
                        line.len() as u32,
                        &mut written,
                        std::ptr::null_mut(),
                    );
                }
                (process, thread)
            });
            close_all(&[stdin_write]);
            if owner_open && !matches!(mode, DeleteHandoff::OwnerLast | DeleteHandoff::Cancel) {
                close_all(&[h]);
                owner_open = false;
            }
            child
        };
        let child = match child {
            Ok(child) => child,
            Err(code) => {
                println!("{child_key}=ERR:{code}");
                if owner_open {
                    close_all(&[h]);
                }
                return;
            }
        };
        if owner_open {
            // OWNER_LAST / CANCEL: the child runs and closes its handle
            // first; the owner's is then the only one.
            finish_child(&child_key, Ok(child));
            println!("{k}_HELD={}", presence(path));
            close_all(&[h]);
        } else {
            // The suspended child holds the only handle.
            println!("{k}_HELD={}", presence(path));
            finish_child(&child_key, Ok(child));
        }
        println!("{k}_AFTER={}", presence(path));
    }

    /// `hold-handle <k> <handle|-> <close|exit|cancel>` — the child half of
    /// `handoff-delete`: take the handle whose value is given (or read from
    /// stdin, `-`) and close it (`close`), leave it to the kernel to close
    /// when this process exits (`exit`), or cancel its delete disposition
    /// (`<k>_CANCEL`) and then close it (`cancel`).
    fn hold_handle(k: &str, value: &str, mode: &str) {
        let value = if value == "-" {
            let mut line = String::new();
            let _ = std::io::stdin().read_line(&mut line);
            line.trim().to_string()
        } else {
            value.to_string()
        };
        let Ok(raw) = value.parse::<usize>() else {
            println!("{k}_HANDLE=ERR:87");
            return;
        };
        let h = raw as HANDLE;
        match mode {
            "exit" => {}
            "cancel" => {
                print_result(&format!("{k}_CANCEL"), set_delete_disposition(h, false));
                close_all(&[h]);
            }
            _ => close_all(&[h]),
        }
    }

    // ── A workspace object with a delete pending (`delete-pending`) ──────

    /// How `delete-pending` puts a delete on an object, who holds it while
    /// the names are read, and who reads them.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum PendingCase {
        /// A delete disposition set through this process's handle; this
        /// process reads while it holds the handle.
        SelfHeld,
        /// The same; a child that was given nothing reads.
        Other,
        /// A delete disposition set, the handle duplicated into a child
        /// (created suspended) and this process's handle closed: this
        /// process reads while only the child holds the object.
        Passed,
        /// The same; another child, given nothing, reads.
        PassedOther,
        /// A delete disposition set and cancelled through the same handle;
        /// this process reads while it holds the handle.
        Cancelled,
        /// Opened `FILE_FLAG_DELETE_ON_CLOSE`; this process reads while it
        /// holds that handle.
        OnClose,
        /// A second, ordinary open of the object is made first; the
        /// object is then opened `FILE_FLAG_DELETE_ON_CLOSE` and that handle
        /// closed. This process reads while the ordinary open holds it.
        OnCloseOtherOpen,
        /// A second, ordinary open of the object is made first; a delete
        /// disposition is set through another open, which is closed. This
        /// process reads while the ordinary open holds it.
        DispOtherOpen,
        /// The same with POSIX semantics
        /// (`FILE_DISPOSITION_FLAG_POSIX_SEMANTICS`): the name goes when the
        /// marking open's handle is closed, while the ordinary open still
        /// holds the object.
        DispPosixOtherOpen,
        /// A child holds an ordinary open of the object (`keep-open`); this
        /// process opens it `FILE_FLAG_DELETE_ON_CLOSE`, closes that handle
        /// and reads while the child holds it.
        OnCloseKeptByChild,
        /// The same with a delete disposition set through this process's
        /// open.
        DispKeptByChild,
        /// This process holds an ordinary open; a child (`mark-close`) opens
        /// the object `FILE_FLAG_DELETE_ON_CLOSE`, closes it and exits. This
        /// process reads while it holds its open.
        OnCloseSetByChild,
        /// The same with a delete disposition set in the child.
        DispSetByChild,
        /// This process holds an ordinary open; it opens the object
        /// `FILE_FLAG_DELETE_ON_CLOSE`, duplicates that handle into a child,
        /// closes its own, and the child closes the duplicate. This process
        /// reads while it holds the ordinary open.
        OnClosePassedOtherOpen,
        /// The same with a delete disposition set before the duplication.
        DispPassedOtherOpen,
        /// An ordinary open is duplicated into a child (created suspended)
        /// and this process's handle of it closed; this process then opens
        /// the object `FILE_FLAG_DELETE_ON_CLOSE` and closes that handle. It
        /// reads while only the child holds the ordinary open.
        OnCloseKeeperPassed,
        /// The same with a delete disposition set through this process's
        /// second open.
        DispKeeperPassed,
        /// An ordinary open with `DELETE` access is made first; a delete
        /// disposition is set through another open, which is closed, and
        /// then cancelled through the ordinary open. This process reads
        /// while the ordinary open holds it.
        DispKeeperCancelled,
    }

    const PENDING_CASES: [(&str, PendingCase); 18] = [
        ("SELF", PendingCase::SelfHeld),
        ("OTHER", PendingCase::Other),
        ("PASSED", PendingCase::Passed),
        ("PASSED_OTHER", PendingCase::PassedOther),
        ("CANCELLED", PendingCase::Cancelled),
        ("ON_CLOSE", PendingCase::OnClose),
        ("ON_CLOSE_OTHER_OPEN", PendingCase::OnCloseOtherOpen),
        ("DISP_OTHER_OPEN", PendingCase::DispOtherOpen),
        ("DISP_POSIX_OTHER_OPEN", PendingCase::DispPosixOtherOpen),
        ("ON_CLOSE_KEPT_BY_CHILD", PendingCase::OnCloseKeptByChild),
        ("DISP_KEPT_BY_CHILD", PendingCase::DispKeptByChild),
        ("ON_CLOSE_SET_BY_CHILD", PendingCase::OnCloseSetByChild),
        ("DISP_SET_BY_CHILD", PendingCase::DispSetByChild),
        (
            "ON_CLOSE_PASSED_OTHER_OPEN",
            PendingCase::OnClosePassedOtherOpen,
        ),
        ("DISP_PASSED_OTHER_OPEN", PendingCase::DispPassedOtherOpen),
        ("ON_CLOSE_KEEPER_PASSED", PendingCase::OnCloseKeeperPassed),
        ("DISP_KEEPER_PASSED", PendingCase::DispKeeperPassed),
        ("DISP_KEEPER_CANCELLED", PendingCase::DispKeeperCancelled),
    ];

    /// What a case leaves at the name while it is read, as NTFS leaves it,
    /// and so which reads [`pending_reads`] may make there.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum PendingState {
        /// An ordinary object: the reads that would change it are left out.
        Present,
        /// A delete is pending: every read, the ones that would remove or
        /// replace an ordinary object too, as the object must survive them.
        Pending,
        /// The name is gone (a POSIX-semantics delete whose marking open is
        /// closed): only the reads that make nothing.
        Gone,
    }

    impl PendingState {
        /// The `pending-reads` argument naming it.
        fn arg(self) -> u8 {
            match self {
                PendingState::Present => 0,
                PendingState::Pending => 1,
                PendingState::Gone => 2,
            }
        }

        /// The state a `pending-reads` argument names.
        fn from_arg(arg: &str) -> Self {
            match arg {
                "1" => PendingState::Pending,
                "2" => PendingState::Gone,
                _ => PendingState::Present,
            }
        }
    }

    impl PendingCase {
        /// Whether the marking open is `FILE_FLAG_DELETE_ON_CLOSE` (otherwise
        /// a delete disposition is set through it).
        fn on_close(self) -> bool {
            matches!(
                self,
                PendingCase::OnClose
                    | PendingCase::OnCloseOtherOpen
                    | PendingCase::OnCloseKeptByChild
                    | PendingCase::OnCloseSetByChild
                    | PendingCase::OnClosePassedOtherOpen
                    | PendingCase::OnCloseKeeperPassed
            )
        }

        /// Whether this process makes an ordinary open of the object first
        /// and holds it ("the keeper") while the names are read.
        fn keeps_locally(self) -> bool {
            matches!(
                self,
                PendingCase::OnCloseOtherOpen
                    | PendingCase::DispOtherOpen
                    | PendingCase::DispPosixOtherOpen
                    | PendingCase::OnCloseSetByChild
                    | PendingCase::DispSetByChild
                    | PendingCase::OnClosePassedOtherOpen
                    | PendingCase::DispPassedOtherOpen
                    | PendingCase::OnCloseKeeperPassed
                    | PendingCase::DispKeeperPassed
                    | PendingCase::DispKeeperCancelled
            )
        }

        /// Whether the marking open is made in a child (`mark-close`).
        fn set_by_child(self) -> bool {
            matches!(
                self,
                PendingCase::OnCloseSetByChild | PendingCase::DispSetByChild
            )
        }

        /// Whether a child holds an ordinary open of its own while the names
        /// are read (`keep-open`).
        fn kept_by_child(self) -> bool {
            matches!(
                self,
                PendingCase::OnCloseKeptByChild | PendingCase::DispKeptByChild
            )
        }

        /// Whether the keeper is duplicated into a suspended child and this
        /// process's handle of it closed before the object is marked.
        fn keeper_passed(self) -> bool {
            matches!(
                self,
                PendingCase::OnCloseKeeperPassed | PendingCase::DispKeeperPassed
            )
        }

        /// Whether the marking handle is duplicated into a child, which
        /// closes it, while the keeper holds the object.
        fn marking_passed(self) -> bool {
            matches!(
                self,
                PendingCase::OnClosePassedOtherOpen | PendingCase::DispPassedOtherOpen
            )
        }

        /// What NTFS leaves at the name while the case reads it (measured on
        /// the host): a delete-on-close open alone and a cancelled delete
        /// leave an ordinary object; a POSIX-semantics delete whose marking
        /// open is closed leaves no name; every other case a delete-pending
        /// object.
        fn state(self) -> PendingState {
            match self {
                PendingCase::Cancelled
                | PendingCase::OnClose
                | PendingCase::DispKeeperCancelled => PendingState::Present,
                PendingCase::DispPosixOtherOpen => PendingState::Gone,
                _ => PendingState::Pending,
            }
        }
    }

    /// The name `delete-pending` works on for one case: `object` `F` (a file,
    /// `dp-f-<how>.txt`) or `D` (an empty directory, `dp-d-<how>`).
    fn delete_pending_name(object: &str, how: &str) -> String {
        let stem = format!("dp-{object}-{how}").to_ascii_lowercase().replace('_', "-");
        if object == "F" {
            format!("{stem}.txt")
        } else {
            stem
        }
    }

    /// `MOVEFILE_REPLACE_EXISTING` (`winbase.h`).
    const MOVEFILE_REPLACE_EXISTING_: u32 = 0x1;

    /// `delete-pending <key> <dir>` — what every path-based call a program
    /// makes reports for a workspace object with a delete pending, as NTFS
    /// reports it (`Local-Sandboxing-on-Windows.md` § 1.2, § 5.8): on the
    /// host a file or directory whose delete disposition is set stays in its
    /// directory until its last handle closes, and an open of it fails
    /// `STATUS_DELETE_PENDING` (`ERROR_ACCESS_DENIED` from Win32;
    /// <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information>).
    /// The delete belongs to the object, not to the open that asked for it:
    /// marked through one open while another holds the object — in this
    /// process or another, a passed handle or not — it is pending until the
    /// last open's last handle is closed, unless it has POSIX semantics
    /// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex>).
    /// For each `<object>` — `F`, the file `dp-f-<how>.txt`, and `D`, the
    /// empty directory `dp-d-<how>`, both in `<dir>` and made by the caller
    /// (see [`delete_pending_name`]), as is `<dir>\dp-spare.txt` — and each
    /// [`PENDING_CASES`] entry `<how>`, keyed `<key>_<object>_<how>`:
    ///
    /// * `_KEEP` — the keeper's open (only when it fails, or the child's),
    ///   `_SET` the open that marks it (and the disposition, when set),
    ///   `_PASS` the duplication into the holder, `_HOLDER` the holder's exit,
    ///   `_READER` the reading child's exit, `_MARKER` the marking child's,
    ///   `_KEEPER` the keeping child's, `_CANCEL` the keeper's cancel;
    /// * the reads, made while the object is held ([`pending_reads`] lists
    ///   them; [`PendingCase::state`] says which are made);
    /// * `_RENAME_HELD` (`SELF` only) — a rename through the holding handle
    ///   to `<name>.renamed`;
    /// * `_AFTER` — the name's presence once every handle is closed, and
    ///   `_AFTER_RENAMED` that of `<name>.renamed`.
    ///
    /// The child halves are `hold-handle <k> - close`, `keep-open <k> <path>
    /// <event>`, `mark-close <k> <path> <doc|disp>` and
    /// `pending-reads <k> <path> <spare> <F|D> <0|1|2>`.
    fn delete_pending(key: &str, dir: &str) {
        let exe = match std::env::current_exe() {
            Ok(exe) => exe.to_string_lossy().into_owned(),
            Err(e) => {
                println!("{key}=ERR:{}", e.raw_os_error().unwrap_or(0));
                return;
            }
        };
        let dir = dir.trim_end_matches('\\');
        let spare = format!(r"{dir}\dp-spare.txt");
        for object in ["F", "D"] {
            for (how, case) in PENDING_CASES {
                let k = format!("{key}_{object}_{how}");
                let path = format!(r"{dir}\{}", delete_pending_name(object, how));
                delete_pending_case(&exe, &k, &path, &spare, object == "D", case);
            }
        }
    }

    /// Open `path` (a file or a directory) with `access`, sharing
    /// everything, `extra` added to the flags.
    fn open_object(path: &str, access: u32, extra: u32) -> Result<HANDLE, u32> {
        open_with(
            path,
            access,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS_ | extra,
        )
    }

    /// `FILE_INFO_BY_HANDLE_CLASS` `FileDispositionInfoEx`.
    const FILE_DISPOSITION_INFO_EX_CLASS: u32 = 21;
    /// `FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS`.
    const DISPOSITION_DELETE_POSIX: u32 = 0x1 | 0x2;

    /// `FileDispositionInfoEx` with `FILE_DISPOSITION_FLAG_DELETE |
    /// FILE_DISPOSITION_FLAG_POSIX_SEMANTICS` on `h`
    /// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex>).
    fn set_posix_delete_disposition(h: HANDLE) -> Result<String, u32> {
        // SAFETY: `h` is a handle value; the buffer is one ULONG of flags.
        bool_result(unsafe {
            SetFileInformationByHandle(
                h,
                FILE_DISPOSITION_INFO_EX_CLASS,
                (&DISPOSITION_DELETE_POSIX as *const u32).cast(),
                4,
            )
        })
    }

    /// Open `path` to mark it for deletion — `FILE_FLAG_DELETE_ON_CLOSE`
    /// (`on_close`), or a delete disposition set through the open (with
    /// POSIX semantics when `posix`) — printing `<k>_SET`; the open's
    /// handle, or `None` when it failed (reported).
    fn open_marked(k: &str, path: &str, on_close: bool, posix: bool) -> Option<HANDLE> {
        let access = GENERIC_READ | FILE_READ_ATTRIBUTES_ | DELETE_ACCESS_;
        let extra = if on_close {
            FILE_FLAG_DELETE_ON_CLOSE_
        } else {
            0
        };
        let h = match open_object(path, access, extra) {
            Ok(h) => h,
            Err(code) => {
                println!("{k}_SET=ERR:{code}");
                return None;
            }
        };
        if on_close {
            println!("{k}_SET=OK");
            return Some(h);
        }
        let set = if posix {
            set_posix_delete_disposition(h)
        } else {
            set_delete_disposition(h, true)
        };
        let failed = set.is_err();
        print_result(&format!("{k}_SET"), set);
        if failed {
            close_all(&[h]);
            return None;
        }
        Some(h)
    }

    /// The process and thread of a child that holds an ordinary open of the
    /// object (`keep-open`), and the write end of its stdin, whose close
    /// tells it to close its open and exit.
    struct ChildKeeper {
        child: (HANDLE, HANDLE),
        stdin_write: HANDLE,
    }

    /// Start `keep-open <k> <path> <event>` and wait until it holds its open
    /// of `path`.
    fn start_child_keeper(exe: &str, k: &str, path: &str) -> Result<ChildKeeper, u32> {
        let inheritable = SecurityAttributes {
            length: std::mem::size_of::<SecurityAttributes>() as u32,
            security_descriptor: std::ptr::null_mut(),
            inherit_handle: 1,
        };
        let (stdin_read, stdin_write) = anonymous_pipe(&inheritable)?;
        // SAFETY: the child must not inherit this process's end.
        unsafe { SetHandleInformation(stdin_write, HANDLE_FLAG_INHERIT_, 0) };
        // SAFETY: `inheritable` outlives the call; an unnamed, manual-reset,
        // initially unset event.
        let event = unsafe { CreateEventW(&inheritable, 1, 0, std::ptr::null()) };
        if event.is_null() {
            let code = last_error();
            close_all(&[stdin_read, stdin_write]);
            return Err(code);
        }
        // SAFETY: `GetStdHandle` only reads this process's parameters.
        let (stdout, stderr) = unsafe {
            (
                GetStdHandle(STD_OUTPUT_HANDLE_),
                GetStdHandle(STD_ERROR_HANDLE_),
            )
        };
        let spawned = spawn_probe_child(
            exe,
            &format!("keep-open {k}_KEEPER \"{path}\" {}", event as usize),
            [stdin_read, stdout, stderr],
            0,
        );
        close_all(&[stdin_read]);
        let child = match spawned {
            Ok(child) => child,
            Err(code) => {
                close_all(&[stdin_write, event]);
                return Err(code);
            }
        };
        // SAFETY: `event` and the child's process handle are live.
        let ready = unsafe { WaitForSingleObject(event, 120_000) } == WAIT_OBJECT_0;
        close_all(&[event]);
        let keeper = ChildKeeper { child, stdin_write };
        if !ready {
            finish_child_keeper(k, keeper);
            return Err(1460); // ERROR_TIMEOUT
        }
        Ok(keeper)
    }

    /// Tell a [`ChildKeeper`] to close its open, and wait for it to exit;
    /// `<k>_KEEPER_EXIT` is its exit.
    fn finish_child_keeper(k: &str, keeper: ChildKeeper) {
        close_all(&[keeper.stdin_write]);
        print_result(
            &format!("{k}_KEEPER_EXIT"),
            wait_child(keeper.child, |_| Ok(())).map(|code| format!("exit={code}")),
        );
    }

    /// `keep-open <k> <path> <event>` — the child half of the `delete-pending`
    /// cases a child keeps: make an ordinary open of `path` (`<k>`, reported
    /// only when it fails), set the inherited event whose value is `<event>`,
    /// and hold the open until stdin ends.
    fn keep_open(k: &str, path: &str, event: &str) {
        let held = open_object(path, GENERIC_READ | FILE_READ_ATTRIBUTES_, 0);
        if let Err(code) = held {
            println!("{k}=ERR:{code}");
        }
        if let Ok(event) = event.parse::<usize>() {
            // SAFETY: the event this process inherited; setting another
            // handle's value only fails.
            unsafe { SetEvent(event as HANDLE) };
        }
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        if let Ok(h) = held {
            close_all(&[h]);
        }
    }

    /// `mark-close <k> <path> <doc|disp>` — the child half of the
    /// `delete-pending` cases a child marks: open `path`
    /// `FILE_FLAG_DELETE_ON_CLOSE` (`doc`) or set a delete disposition
    /// through the open (`disp`), `<k>_SET`, and close it.
    fn mark_close(k: &str, path: &str, how: &str) {
        if let Some(h) = open_marked(k, path, how == "doc", false) {
            close_all(&[h]);
        }
    }

    /// One case of [`delete_pending`].
    fn delete_pending_case(
        exe: &str,
        k: &str,
        path: &str,
        spare: &str,
        is_dir: bool,
        case: PendingCase,
    ) {
        let object = if is_dir { "D" } else { "F" };
        // The ordinary open the cases with another open hold while they
        // read (or pass to a holder first).
        let mut keeper: Option<HANDLE> = None;
        if case.keeps_locally() {
            let access = if case == PendingCase::DispKeeperCancelled {
                GENERIC_READ | FILE_READ_ATTRIBUTES_ | DELETE_ACCESS_
            } else {
                GENERIC_READ | FILE_READ_ATTRIBUTES_
            };
            match open_object(path, access, 0) {
                Ok(h) => keeper = Some(h),
                Err(code) => {
                    println!("{k}_KEEP=ERR:{code}");
                    return;
                }
            }
        }
        // The keeper passed to a suspended child, which holds it alone.
        let mut keeper_holder: Option<(HANDLE, HANDLE)> = None;
        if case.keeper_passed() {
            if let Some(h) = keeper.take() {
                match pass_to_holder(exe, &format!("{k}_KEEPER"), h) {
                    Ok(child) => keeper_holder = Some(child),
                    Err(code) => println!("{k}_KEEPER_HOLDER=ERR:{code}"),
                }
                close_all(&[h]);
            }
        }
        let child_keeper = if case.kept_by_child() {
            match start_child_keeper(exe, k, path) {
                Ok(keeper) => Some(keeper),
                Err(code) => {
                    println!("{k}_KEEPER=ERR:{code}");
                    return;
                }
            }
        } else {
            None
        };
        let state = case.state();
        let mut owner: Option<HANDLE> = None;
        let mut holder: Option<(HANDLE, HANDLE)> = None;
        if case.set_by_child() {
            let how = if case.on_close() { "doc" } else { "disp" };
            let args = format!("mark-close {k} \"{path}\" {how}");
            // SAFETY: `GetStdHandle` only reads this process's parameters.
            let (stdout, stderr) = unsafe {
                (
                    GetStdHandle(STD_OUTPUT_HANDLE_),
                    GetStdHandle(STD_ERROR_HANDLE_),
                )
            };
            let marker = spawn_probe_child(exe, &args, [std::ptr::null_mut(), stdout, stderr], 0);
            print_result(
                &format!("{k}_MARKER"),
                marker
                    .and_then(|child| wait_child(child, |_| Ok(())))
                    .map(|code| format!("exit={code}")),
            );
        } else {
            let posix = case == PendingCase::DispPosixOtherOpen;
            let Some(h) = open_marked(k, path, case.on_close(), posix) else {
                close_all(keeper.as_slice());
                if let Some(child) = keeper_holder {
                    finish_child(&format!("{k}_KEEPER_HOLDER"), Ok(child));
                }
                if let Some(child_keeper) = child_keeper {
                    finish_child_keeper(k, child_keeper);
                }
                return;
            };
            owner = Some(h);
        }
        if case == PendingCase::Cancelled {
            if let Some(h) = owner {
                print_result(&format!("{k}_CANCEL"), set_delete_disposition(h, false));
            }
        }
        if matches!(case, PendingCase::Passed | PendingCase::PassedOther) {
            if let Some(h) = owner.take() {
                match pass_to_holder(exe, k, h) {
                    Ok(child) => holder = Some(child),
                    Err(code) => println!("{k}_HOLDER=ERR:{code}"),
                }
                close_all(&[h]);
            }
        }
        if case.marking_passed() {
            // The marking open is held by the child alone, which closes it:
            // that open's last handle goes while the keeper holds the object.
            if let Some(h) = owner.take() {
                let passed = pass_to_holder(exe, k, h);
                close_all(&[h]);
                finish_child(&format!("{k}_HOLDER"), passed);
            }
        }
        if case.keeps_locally() || case.kept_by_child() || case.keeper_passed() {
            // The marking open goes; another open holds the object.
            if let Some(h) = owner.take() {
                close_all(&[h]);
            }
        }
        if case == PendingCase::DispKeeperCancelled {
            if let Some(h) = keeper {
                print_result(&format!("{k}_CANCEL"), set_delete_disposition(h, false));
            }
        }
        if matches!(case, PendingCase::Other | PendingCase::PassedOther) {
            let args = format!(
                "pending-reads {k} \"{path}\" \"{spare}\" {object} {}",
                state.arg()
            );
            // SAFETY: `GetStdHandle` only reads this process's parameters.
            let (stdout, stderr) = unsafe {
                (
                    GetStdHandle(STD_OUTPUT_HANDLE_),
                    GetStdHandle(STD_ERROR_HANDLE_),
                )
            };
            let reader = spawn_probe_child(exe, &args, [std::ptr::null_mut(), stdout, stderr], 0);
            print_result(
                &format!("{k}_READER"),
                reader
                    .and_then(|child| wait_child(child, |_| Ok(())))
                    .map(|code| format!("exit={code}")),
            );
        } else {
            pending_reads(k, path, spare, is_dir, state);
        }
        // A rename through the handle that holds the delete: the name the
        // object goes from at the last close is the one it has then.
        let renamed = format!("{path}.renamed");
        if case == PendingCase::SelfHeld {
            if let Some(h) = owner {
                print_result(&format!("{k}_RENAME_HELD"), rename_by_handle(h, &renamed));
            }
        }
        close_all(owner.as_slice());
        if let Some(child) = holder {
            finish_child(&format!("{k}_HOLDER"), Ok(child));
        }
        close_all(keeper.as_slice());
        if let Some(child) = keeper_holder {
            finish_child(&format!("{k}_KEEPER_HOLDER"), Ok(child));
        }
        if let Some(child_keeper) = child_keeper {
            finish_child_keeper(k, child_keeper);
        }
        println!("{k}_AFTER={}", presence(path));
        if case == PendingCase::SelfHeld {
            println!("{k}_AFTER_RENAMED={}", presence(&renamed));
        }
    }

    /// Start `hold-handle <k>_HOLDER - close` suspended and duplicate `h`
    /// into it (`<k>_PASS`), telling it the value; its process and thread
    /// handles, for [`finish_child`].
    fn pass_to_holder(exe: &str, k: &str, h: HANDLE) -> Result<(HANDLE, HANDLE), u32> {
        let inheritable = SecurityAttributes {
            length: std::mem::size_of::<SecurityAttributes>() as u32,
            security_descriptor: std::ptr::null_mut(),
            inherit_handle: 1,
        };
        let (stdin_read, stdin_write) = anonymous_pipe(&inheritable)?;
        // SAFETY: the child must not inherit this process's end.
        unsafe { SetHandleInformation(stdin_write, HANDLE_FLAG_INHERIT_, 0) };
        // SAFETY: `GetStdHandle` only reads this process's parameters.
        let (stdout, stderr) = unsafe {
            (
                GetStdHandle(STD_OUTPUT_HANDLE_),
                GetStdHandle(STD_ERROR_HANDLE_),
            )
        };
        let spawned = spawn_probe_child(
            exe,
            &format!("hold-handle {k}_HOLDER - close"),
            [stdin_read, stdout, stderr],
            CREATE_SUSPENDED_,
        );
        close_all(&[stdin_read]);
        let child = spawned.map(|(process, thread)| {
            let mut in_child: HANDLE = std::ptr::null_mut();
            let passed = duplicate_with(MoveWith::DuplicateHandle, h, process, &mut in_child, 0);
            print_result(&format!("{k}_PASS"), passed);
            let line = format!("{}\n", in_child as usize);
            let mut written = 0u32;
            // SAFETY: `line` is live for its length.
            unsafe {
                WriteFile(
                    stdin_write,
                    line.as_ptr(),
                    line.len() as u32,
                    &mut written,
                    std::ptr::null_mut(),
                );
            }
            (process, thread)
        });
        close_all(&[stdin_write]);
        child
    }

    /// Whether `FindFirstFileW(<dir>\*)` lists `name`: `yes`, `no`, or the
    /// listing's error.
    fn listed(names: Result<Vec<String>, u32>, name: &str) -> Result<String, u32> {
        names.map(|names| {
            if names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
                "yes".to_string()
            } else {
                "no".to_string()
            }
        })
    }

    /// `pending-reads <k> <path> <spare> <F|D> <0|1|2>` — every path-based
    /// call on `path`, a file (`F`) or a directory (`D`), keyed
    /// `<k>_<CALL>`, as far as the [`PendingState`] the last argument names
    /// (`0` present, `1` pending, `2` gone; [`PendingState::arg`]) allows:
    ///
    /// * `ATTRS` (`GetFileAttributesW`), `ATTRS_EX` (`GetFileAttributesExW`),
    ///   `NT_ATTRS` (`NtQueryAttributesFile`);
    /// * `OPEN` (`CreateFileW` `OPEN_EXISTING`, backup semantics),
    ///   `NT_OPEN` (`NtOpenFile`), `OPEN_ALWAYS` (`CreateFileW`
    ///   `OPEN_ALWAYS`, backup semantics; not when gone);
    /// * `FIND` (`FindFirstFileW` of `<path>`), `LISTED` / `NT_LISTED` —
    ///   whether a `FindFirstFileW` / `FileIdBothDirectoryInfo` listing of
    ///   its directory names it;
    /// * `CREATE_NEW` (`CreateFileW` `CREATE_NEW` for a file,
    ///   `CreateDirectoryW` for a directory), which fails on any object
    ///   there (not when gone);
    /// * `MOVE_FROM` (`MoveFileExW` of `<path>` to `<path>.moved-from`,
    ///   moved back when it succeeds);
    /// * for a directory, `IN_LIST` (the names `FindFirstFileW` of
    ///   `<path>\*` lists), `IN_ATTRS` and `IN_CREATE` — `GetFileAttributesW`
    ///   and `CreateFileW` `CREATE_NEW` of `<path>\x.txt` (undone; not when
    ///   gone);
    /// * `MOVE_TO` — `MoveFileExW` of a new file `<path>.spare` to `<path>`
    ///   without `MOVEFILE_REPLACE_EXISTING`, which fails on any object
    ///   there; the last of the reads that leave the object alone on the
    ///   host, as a call that wrongly replaces it cannot be undone (not when
    ///   gone);
    /// * when pending (the object must survive them), `MOVE_TO_REPLACE`
    ///   (`MoveFileExW` with `MOVEFILE_REPLACE_EXISTING`) and `REMOVE`
    ///   (`DeleteFileW`, `RemoveDirectoryW`).
    fn pending_reads(k: &str, path: &str, spare: &str, is_dir: bool, state: PendingState) {
        let key = |call: &str| format!("{k}_{call}");
        // A name that is gone stays gone: the calls that would make an object
        // there are left out.
        let gone = state == PendingState::Gone;
        let wide = to_wide(path);
        print_result(&key("ATTRS"), attributes(path).map(|_| String::new()));
        // WIN32_FILE_ATTRIBUTE_DATA (GetFileExInfoStandard) is 36 bytes.
        let mut data = [0u8; 36];
        // SAFETY: `wide` is NUL-terminated; `data` holds the reply.
        let attrs_ex = unsafe { GetFileAttributesExW(wide.as_ptr(), 0, data.as_mut_ptr().cast()) };
        print_result(&key("ATTRS_EX"), bool_result(attrs_ex));
        print_nt(
            &key("NT_ATTRS"),
            nt_call(path, |object| {
                // FILE_BASIC_INFORMATION is 40 bytes.
                let mut basic = [0u8; 40];
                // SAFETY: `object` is live; `basic` holds the reply.
                unsafe { NtQueryAttributesFile(object, basic.as_mut_ptr().cast()) }
            }),
        );
        let opened = open_object(path, FILE_READ_ATTRIBUTES_, 0).map(|h| {
            close_all(&[h]);
            String::new()
        });
        print_result(&key("OPEN"), opened);
        print_nt(&key("NT_OPEN"), nt_open(path, MISSING_READ_ATTRIBUTES, 0));
        if !gone {
            let always = open_with(
                path,
                FILE_READ_ATTRIBUTES_,
                OPEN_ALWAYS,
                FILE_FLAG_BACKUP_SEMANTICS_,
            )
            .map(|h| {
                close_all(&[h]);
                String::new()
            });
            print_result(&key("OPEN_ALWAYS"), always);
        }
        print_result(&key("FIND"), find_first(path));
        let (dir, name) = path.rsplit_once('\\').unwrap_or((".", path));
        print_result(&key("LISTED"), listed(list(dir), name));
        print_result(&key("NT_LISTED"), listed(list_nt(dir), name));
        if !gone {
            let created = if is_dir {
                // SAFETY: `wide` is NUL-terminated; no security attributes.
                bool_result(unsafe { CreateDirectoryW(wide.as_ptr(), std::ptr::null()) })
            } else {
                open_with(path, GENERIC_WRITE, CREATE_NEW, FILE_ATTRIBUTE_NORMAL).map(|h| {
                    close_all(&[h]);
                    String::new()
                })
            };
            print_result(&key("CREATE_NEW"), created);
        }
        let aside = to_wide(&format!("{path}.moved-from"));
        // SAFETY: both names are NUL-terminated.
        let moved_from = bool_result(unsafe { MoveFileExW(wide.as_ptr(), aside.as_ptr(), 0) });
        if moved_from.is_ok() {
            // SAFETY: both names are NUL-terminated.
            unsafe { MoveFileExW(aside.as_ptr(), wide.as_ptr(), 0) };
        }
        print_result(&key("MOVE_FROM"), moved_from);
        if is_dir {
            print_result(&key("IN_LIST"), list(path).map(|names| names.join(",")));
            let inner = format!(r"{path}\x.txt");
            print_result(&key("IN_ATTRS"), attributes(&inner).map(|_| String::new()));
            if !gone {
                let made =
                    open_with(&inner, GENERIC_WRITE, CREATE_NEW, FILE_ATTRIBUTE_NORMAL).map(|h| {
                        close_all(&[h]);
                        let inner_w = to_wide(&inner);
                        // SAFETY: `inner_w` is NUL-terminated.
                        unsafe { DeleteFileW(inner_w.as_ptr()) };
                        String::new()
                    });
                print_result(&key("IN_CREATE"), made);
            }
        }
        if gone {
            return;
        }
        let fresh = format!("{path}.spare");
        let fresh_w = to_wide(&fresh);
        let moved_to = write_file(&fresh, b"spare").and_then(|()| {
            // SAFETY: both names are NUL-terminated.
            bool_result(unsafe { MoveFileExW(fresh_w.as_ptr(), wide.as_ptr(), 0) })
        });
        // SAFETY: `fresh_w` is NUL-terminated; it is gone already when it moved.
        unsafe { DeleteFileW(fresh_w.as_ptr()) };
        print_result(&key("MOVE_TO"), moved_to);
        let spare_w = to_wide(spare);
        if state == PendingState::Pending {
            // SAFETY: both names are NUL-terminated.
            let replaced =
                unsafe { MoveFileExW(spare_w.as_ptr(), wide.as_ptr(), MOVEFILE_REPLACE_EXISTING_) };
            let replaced = bool_result(replaced);
            print_result(&key("MOVE_TO_REPLACE"), replaced);
            let removed = if is_dir {
                // SAFETY: `wide` is NUL-terminated.
                bool_result(unsafe { RemoveDirectoryW(wide.as_ptr()) })
            } else {
                // SAFETY: `wide` is NUL-terminated.
                bool_result(unsafe { DeleteFileW(wide.as_ptr()) })
            };
            print_result(&key("REMOVE"), removed);
        }
    }

    // ── A handle that outlives its object's name (`surviving-handle`) ───

    /// `FILE_INFO_BY_HANDLE_CLASS` values (`minwinbase.h`).
    const FILE_STANDARD_INFO_CLASS: u32 = 1;
    const FILE_NAME_INFO_CLASS: u32 = 2;
    const FILE_END_OF_FILE_INFO_CLASS: u32 = 6;
    const FILE_RENAME_INFO_EX_CLASS: u32 = 22;
    /// `FILE_RENAME_FLAG_REPLACE_IF_EXISTS | FILE_RENAME_FLAG_POSIX_SEMANTICS`
    /// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information>).
    const RENAME_REPLACE_POSIX: u32 = 0x1 | 0x2;
    /// The `LastWriteTime` `surviving-handle` sets through a surviving
    /// handle: 2021-01-01T00:00:00Z as a `FILETIME`.
    const SURVIVOR_WRITE_TIME: i64 = 132_539_328_000_000_000;
    /// `FILE_BEGIN` (`SetFilePointerEx`).
    const FILE_BEGIN_: u32 = 0;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetFilePointerEx(file: HANDLE, distance: i64, new: *mut i64, method: u32) -> i32;
        fn FlushFileBuffers(file: HANDLE) -> i32;
    }

    /// What takes the name from under the object `surviving-handle` holds
    /// open, through another handle or by name.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum SurvivorEvent {
        /// A delete disposition with POSIX semantics set through another
        /// open, which is then closed: the name goes at that close.
        PosixDelete,
        /// `DeleteFileW` / `RemoveDirectoryW` of the name, which ask for
        /// POSIX semantics first on Windows 10 1709+.
        DeleteByName,
        /// Another open renames the object to `<name>.moved`.
        Moved,
        /// Another file, `<name>.src`, is renamed onto the name with
        /// `FILE_RENAME_FLAG_REPLACE_IF_EXISTS |
        /// FILE_RENAME_FLAG_POSIX_SEMANTICS`, which replaces an open file
        /// (files only).
        Replaced,
    }

    const SURVIVOR_EVENTS: [(&str, SurvivorEvent); 4] = [
        ("POSIX", SurvivorEvent::PosixDelete),
        ("DELETE", SurvivorEvent::DeleteByName),
        ("MOVED", SurvivorEvent::Moved),
        ("REPLACED", SurvivorEvent::Replaced),
    ];

    /// The objects `surviving-handle` holds: `(letter, is_dir, made here)`.
    /// `F` and `D` are a file and a directory the caller made — in a session,
    /// objects of the lower layer — and `N` and `E` a file and a directory
    /// this process makes, objects of the session's own.
    const SURVIVOR_OBJECTS: [(&str, bool, bool); 4] = [
        ("F", false, false),
        ("N", false, true),
        ("D", true, false),
        ("E", true, true),
    ];

    /// The name `surviving-handle` works on for `object` and `event` (the
    /// lower-case `sh-<object>-<event>`, a file's with `.txt`), and a file's
    /// content, which is its name.
    fn survivor_name(object: &str, is_dir: bool, event: &str) -> String {
        let stem = format!("sh-{object}-{event}").to_ascii_lowercase();
        if is_dir { stem } else { format!("{stem}.txt") }
    }

    /// The last component of a name a handle reports, or `$Deleted` for a
    /// name in NTFS's `\$Extend\$Deleted` directory — where NTFS moves an
    /// object whose last name a POSIX-semantics delete took while it is
    /// open — which names nothing a program made.
    fn reported_leaf(name: &str) -> String {
        if name.to_ascii_lowercase().contains(r"\$extend\$deleted\") {
            return "$Deleted".to_string();
        }
        name.rsplit('\\').next().unwrap_or(name).to_string()
    }

    /// `GetFileInformationByHandleEx(FileStandardInfo)`:
    /// `eof=<EndOfFile>,links=<NumberOfLinks>,pending=<DeletePending>,dir=<Directory>`.
    fn survivor_standard(h: HANDLE) -> Result<String, u32> {
        // FILE_STANDARD_INFO: AllocationSize @0, EndOfFile @8,
        // NumberOfLinks @16, DeletePending @20, Directory @21.
        let mut b = [0u8; 24];
        // SAFETY: `b` is writable for its length.
        if unsafe {
            GetFileInformationByHandleEx(h, FILE_STANDARD_INFO_CLASS, b.as_mut_ptr().cast(), 24)
        } == 0
        {
            return Err(last_error());
        }
        Ok(format!(
            "eof={},links={},pending={},dir={}",
            u64_at(&b, 8),
            u32_at(&b, 16),
            b[20],
            b[21]
        ))
    }

    /// `GetFileInformationByHandleEx(FileBasicInfo)`: the 40-byte reply.
    fn survivor_basic(h: HANDLE) -> Result<[u8; 40], u32> {
        let mut b = [0u8; 40];
        // SAFETY: `b` is writable for its length.
        if unsafe {
            GetFileInformationByHandleEx(h, FILE_BASIC_INFO_CLASS, b.as_mut_ptr().cast(), 40)
        } == 0
        {
            return Err(last_error());
        }
        Ok(b)
    }

    /// `GetFileInformationByHandle`'s file index of `h`.
    fn survivor_index(h: HANDLE) -> Result<u64, u32> {
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        // SAFETY: plain-data out structure.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `h` is live and `info` writable.
        if unsafe { GetFileInformationByHandle(h, &mut info) } == 0 {
            return Err(last_error());
        }
        Ok((u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow))
    }

    /// `GetFileInformationByHandle`: `attrs=<hex>,size=<n>,links=<n>,index=<same|changed>`,
    /// the index compared with `before`, the one read before the event.
    fn survivor_info(h: HANDLE, before: u64) -> Result<String, u32> {
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        // SAFETY: plain-data out structure.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `h` is live and `info` writable.
        if unsafe { GetFileInformationByHandle(h, &mut info) } == 0 {
            return Err(last_error());
        }
        let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
        let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
        Ok(format!(
            "attrs={:#x},size={size},links={},index={}",
            info.dwFileAttributes,
            info.nNumberOfLinks,
            if index == before { "same" } else { "changed" }
        ))
    }

    /// `GetFileInformationByHandleEx(FileNameInfo)`'s last component
    /// ([`reported_leaf`]).
    fn survivor_name_info(h: HANDLE) -> Result<String, u32> {
        let mut b = vec![0u8; 4 + 2048];
        // SAFETY: `b` is writable for its length.
        if unsafe {
            GetFileInformationByHandleEx(
                h,
                FILE_NAME_INFO_CLASS,
                b.as_mut_ptr().cast(),
                b.len() as u32,
            )
        } == 0
        {
            return Err(last_error());
        }
        let len = (u32_at(&b, 0) as usize).min(b.len() - 4);
        Ok(reported_leaf(&utf16_at(&b, 4, len)))
    }

    /// Everything a file read from offset 0 through `h` (lossy UTF-8).
    fn survivor_read(h: HANDLE) -> Result<String, u32> {
        // SAFETY: `h` is a handle value; no new position is asked for.
        if unsafe { SetFilePointerEx(h, 0, std::ptr::null_mut(), FILE_BEGIN_) } == 0 {
            return Err(last_error());
        }
        let mut buf = vec![0u8; 256];
        let mut read = 0u32;
        // SAFETY: `buf` is writable for its length.
        let ok = unsafe {
            ReadFile(
                h,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut read,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(last_error());
        }
        Ok(String::from_utf8_lossy(&buf[..read as usize]).into_owned())
    }

    /// Append `+w` to the file through `h`.
    fn survivor_write(h: HANDLE) -> Result<String, u32> {
        let mut end = 0i64;
        // SAFETY: `end` is writable. FILE_END = 2.
        if unsafe { SetFilePointerEx(h, 0, &mut end, 2) } == 0 {
            return Err(last_error());
        }
        let mut written = 0u32;
        // SAFETY: the payload is live for its length.
        let ok = unsafe { WriteFile(h, b"+w".as_ptr(), 2, &mut written, std::ptr::null_mut()) };
        if ok == 0 {
            return Err(last_error());
        }
        Ok(format!("at={end},wrote={written}"))
    }

    /// `SetFileInformationByHandle(FileEndOfFileInfo)` to `length`.
    fn survivor_set_eof(h: HANDLE, length: i64) -> Result<String, u32> {
        // SAFETY: the buffer is one LARGE_INTEGER.
        bool_result(unsafe {
            SetFileInformationByHandle(
                h,
                FILE_END_OF_FILE_INFO_CLASS,
                (&length as *const i64).cast(),
                8,
            )
        })
    }

    /// Set the object's `LastWriteTime` to [`SURVIVOR_WRITE_TIME`] through
    /// `h` (`FileBasicInfo`, every other field 0: left alone) and read it
    /// back: `mtime=<same|value>`.
    fn survivor_times(h: HANDLE) -> Result<String, u32> {
        let mut b = [0u8; 40];
        b[16..24].copy_from_slice(&SURVIVOR_WRITE_TIME.to_le_bytes());
        // SAFETY: `b` is a FILE_BASIC_INFO.
        bool_result(unsafe {
            SetFileInformationByHandle(h, FILE_BASIC_INFO_CLASS, b.as_ptr().cast(), 40)
        })?;
        let read = survivor_basic(h)?;
        let mtime = u64_at(&read, 16) as i64;
        Ok(if mtime == SURVIVOR_WRITE_TIME {
            "mtime=same".to_string()
        } else {
            format!("mtime={mtime}")
        })
    }

    /// `NtCreateFile` of `child.txt` relative to the directory `h`
    /// (`OBJECT_ATTRIBUTES::RootDirectory`), `FILE_CREATE`: the `NTSTATUS`.
    fn survivor_create_in(h: HANDLE) -> Result<String, String> {
        let mut name: Vec<u16> = "child.txt".encode_utf16().collect();
        let mut name_us = UnicodeString {
            length: (name.len() * 2) as u16,
            maximum_length: (name.len() * 2) as u16,
            buffer: name.as_mut_ptr(),
        };
        let mut object = ObjectAttributes {
            length: std::mem::size_of::<ObjectAttributes>() as u32,
            root_directory: h,
            object_name: &mut name_us,
            attributes: OBJ_CASE_INSENSITIVE_,
            security_descriptor: std::ptr::null_mut(),
            security_quality_of_service: std::ptr::null_mut(),
        };
        let mut iosb = IoStatusBlock {
            status: 0,
            information: 0,
        };
        let mut child: HANDLE = std::ptr::null_mut();
        // SAFETY: every pointer is live for the call.
        let status = unsafe {
            NtCreateFile(
                &mut child,
                GENERIC_WRITE | SYNCHRONIZE_,
                &mut object,
                &mut iosb,
                std::ptr::null(),
                FILE_ATTRIBUTE_NORMAL,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                FILE_CREATE,
                FILE_NON_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT,
                std::ptr::null(),
                0,
            )
        };
        if status < 0 {
            return Err(format!("ERR:{:#010x}", status as u32));
        }
        close_all(&[child]);
        Ok(String::new())
    }

    /// Make the object `surviving-handle` makes itself: a file holding its
    /// name, or a directory (holding `inner.txt` when it is to be moved).
    fn survivor_make(
        path: &str,
        name: &str,
        is_dir: bool,
        event: SurvivorEvent,
    ) -> Result<(), u32> {
        if !is_dir {
            return write_file(path, name.as_bytes());
        }
        let wide = to_wide(path);
        // SAFETY: `wide` is NUL-terminated; no security attributes.
        bool_result(unsafe { CreateDirectoryW(wide.as_ptr(), std::ptr::null()) })?;
        if event == SurvivorEvent::Moved {
            write_file(&format!(r"{path}\inner.txt"), b"inner")?;
        }
        Ok(())
    }

    /// Take the name `path` from under the object through another handle or
    /// by name, as `event` says.
    fn survivor_event(path: &str, is_dir: bool, event: SurvivorEvent) -> Result<String, u32> {
        let wide = to_wide(path);
        match event {
            SurvivorEvent::PosixDelete => {
                let h = open_object(path, DELETE_ACCESS_ | FILE_READ_ATTRIBUTES_, 0)?;
                let set = set_posix_delete_disposition(h);
                close_all(&[h]);
                set
            }
            SurvivorEvent::DeleteByName => bool_result(if is_dir {
                // SAFETY: `wide` is NUL-terminated.
                unsafe { RemoveDirectoryW(wide.as_ptr()) }
            } else {
                // SAFETY: `wide` is NUL-terminated.
                unsafe { DeleteFileW(wide.as_ptr()) }
            }),
            SurvivorEvent::Moved => {
                let h = open_object(path, DELETE_ACCESS_ | FILE_READ_ATTRIBUTES_, 0)?;
                let moved = rename_by_handle(h, &format!("{path}.moved"));
                close_all(&[h]);
                moved
            }
            SurvivorEvent::Replaced => {
                let src = format!("{path}.src");
                write_file(&src, b"replacement")?;
                let h = open_object(&src, DELETE_ACCESS_ | FILE_READ_ATTRIBUTES_, 0)?;
                let replaced =
                    rename_by_handle_with(h, path, FILE_RENAME_INFO_EX_CLASS, RENAME_REPLACE_POSIX);
                close_all(&[h]);
                replaced
            }
        }
    }

    /// `surviving-handle <key> <dir>` — does an open of an object keep
    /// working once the object's name is taken from under it through another
    /// handle or by name, as on the host? On NTFS a delete with POSIX
    /// semantics takes the name when the deleting open closes — and
    /// `DeleteFileW` asks for POSIX semantics first — while every other open
    /// keeps the object, and a rename through another open, or another file
    /// renamed onto the name, leaves the open on its object
    /// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex>,
    /// <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information>).
    ///
    /// For each object of [`SURVIVOR_OBJECTS`] and each [`SURVIVOR_EVENTS`]
    /// entry (`REPLACED` for a file only) — the name [`survivor_name`], in
    /// `<dir>`; the caller makes `F`'s and `D`'s, a file holding its name and
    /// an empty directory, and `sh-d-moved\inner.txt` — keyed
    /// `<key>_<object>_<event>`, this process opens the object sharing
    /// everything (`_OPEN`, `_MAKE`, reported only when they fail), takes
    /// its name (`_EVENT`), reads whether the name is there (`_NAME_AFTER`)
    /// and then, through the open:
    ///
    /// * `_STD` (`FileStandardInfo`), `_INFO` (`GetFileInformationByHandle`,
    ///   the file index compared with the one read before the event),
    ///   `_ATTRS` (`FileBasicInfo`) and `_NAME` (`FileNameInfo`, as its last
    ///   component — `GetFinalPathNameByHandleW` reads the same name, and
    ///   fails `ERROR_UNRECOGNIZED_VOLUME` on a WinFsp drive outside the
    ///   sandbox, which has no volume GUID);
    /// * a file: `_READ`, `_WRITE` (appends `+w`), `_READBACK`, `_EOF`
    ///   (`FileEndOfFileInfo` 3, then `_EOF_STD`), `_FLUSH`
    ///   (`FlushFileBuffers`);
    /// * a directory: `_LIST` (a `FileIdBothDirectoryInfo` listing through
    ///   it) and `_CREATE_IN` (`NtCreateFile` of `child.txt` relative to it);
    /// * `_TIMES` (`LastWriteTime` set and read back), `_RENAME` (a rename to
    ///   `<name>.renamed`) and `_NAME_RENAMED`;
    ///
    /// and once it is closed `_AFTER`, `_AFTER_MOVED` and `_AFTER_RENAMED`:
    /// whether `<name>`, `<name>.moved` and `<name>.renamed` are there.
    fn surviving_handle(key: &str, dir: &str) {
        let dir = dir.trim_end_matches('\\');
        for (object, is_dir, made_here) in SURVIVOR_OBJECTS {
            for (event_name, event) in SURVIVOR_EVENTS {
                if is_dir && event == SurvivorEvent::Replaced {
                    continue;
                }
                let k = format!("{key}_{object}_{event_name}");
                let name = survivor_name(object, is_dir, event_name);
                let path = format!(r"{dir}\{name}");
                if made_here {
                    if let Err(code) = survivor_make(&path, &name, is_dir, event) {
                        println!("{k}_MAKE=ERR:{code}");
                        continue;
                    }
                }
                surviving_handle_case(&k, &path, is_dir, event);
            }
        }
    }

    /// One case of [`surviving_handle`].
    fn surviving_handle_case(k: &str, path: &str, is_dir: bool, event: SurvivorEvent) {
        let key = |what: &str| format!("{k}_{what}");
        let access = if is_dir {
            FILE_LIST_DIRECTORY_
                | FILE_READ_ATTRIBUTES_
                | FILE_WRITE_ATTRIBUTES_
                | DELETE_ACCESS_
                | SYNCHRONIZE_
        } else {
            GENERIC_READ | GENERIC_WRITE | DELETE_ACCESS_
        };
        let h = match open_object(path, access, 0) {
            Ok(h) => h,
            Err(code) => {
                println!("{}=ERR:{code}", key("OPEN"));
                return;
            }
        };
        let before = survivor_index(h).unwrap_or(u64::MAX);
        print_result(&key("EVENT"), survivor_event(path, is_dir, event));
        println!("{}={}", key("NAME_AFTER"), presence(path));
        print_result(&key("STD"), survivor_standard(h));
        print_result(&key("INFO"), survivor_info(h, before));
        print_result(
            &key("ATTRS"),
            survivor_basic(h).map(|b| format!("{:#x}", u32_at(&b, 32))),
        );
        print_result(&key("NAME"), survivor_name_info(h));
        if is_dir {
            print_result(&key("LIST"), list_nt_handle(h).map(|names| names.join("|")));
            match survivor_create_in(h) {
                Ok(_) => println!("{}=OK", key("CREATE_IN")),
                Err(status) => println!("{}={status}", key("CREATE_IN")),
            }
        } else {
            print_result(&key("READ"), survivor_read(h));
            print_result(&key("WRITE"), survivor_write(h));
            print_result(&key("READBACK"), survivor_read(h));
            print_result(&key("EOF"), survivor_set_eof(h, 3));
            print_result(&key("EOF_STD"), survivor_standard(h));
            // SAFETY: `h` is a handle value.
            print_result(&key("FLUSH"), bool_result(unsafe { FlushFileBuffers(h) }));
        }
        print_result(&key("TIMES"), survivor_times(h));
        let renamed = format!("{path}.renamed");
        print_result(&key("RENAME"), rename_by_handle(h, &renamed));
        print_result(&key("NAME_RENAMED"), survivor_name_info(h));
        close_all(&[h]);
        println!("{}={}", key("AFTER"), presence(path));
        println!(
            "{}={}",
            key("AFTER_MOVED"),
            presence(&format!("{path}.moved"))
        );
        println!("{}={}", key("AFTER_RENAMED"), presence(&renamed));
    }

    // ── Opening with a disposition (`replace`, `open`) ──────────────────

    const CREATE_NEW: u32 = 1;
    const TRUNCATE_EXISTING: u32 = 5;
    /// `NtCreateFile` dispositions (`wdm.h`;
    /// <https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntcreatefile>).
    /// `FILE_SUPERSEDE` is the one no Win32 disposition maps to.
    const FILE_SUPERSEDE: u32 = 0;
    const FILE_OPEN: u32 = 1;
    const FILE_CREATE: u32 = 2;
    const FILE_OPEN_IF: u32 = 3;
    const FILE_OVERWRITE: u32 = 4;
    const FILE_OVERWRITE_IF: u32 = 5;
    const FILE_NON_DIRECTORY_FILE: u32 = 0x40;
    const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x20;
    const DELETE_: u32 = 0x0001_0000;
    const OBJ_CASE_INSENSITIVE_: u32 = 0x40;
    /// What the last-error value and `IoStatusBlock.Information` hold before
    /// an open: a value no open reports, so one the open leaves alone shows
    /// as itself rather than as a plausible answer.
    const UNTOUCHED: u32 = 0xBEEF;

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtCreateFile(
            handle: *mut HANDLE,
            access: u32,
            object_attributes: *mut ObjectAttributes,
            iosb: *mut IoStatusBlock,
            allocation_size: *const i64,
            file_attributes: u32,
            share: u32,
            disposition: u32,
            options: u32,
            ea: *const core::ffi::c_void,
            ea_length: u32,
        ) -> i32;
    }

    /// The `NtCreateFile` disposition a probe name spells, for the names
    /// that open through `NtCreateFile`: `SUPERSEDE` (the `replace` cases'
    /// spelling) and every `FILE_*` disposition.
    fn nt_disposition(how: &str) -> Option<u32> {
        Some(match how {
            "SUPERSEDE" | "FILE_SUPERSEDE" => FILE_SUPERSEDE,
            "FILE_OPEN" => FILE_OPEN,
            "FILE_CREATE" => FILE_CREATE,
            "FILE_OPEN_IF" => FILE_OPEN_IF,
            "FILE_OVERWRITE" => FILE_OVERWRITE,
            "FILE_OVERWRITE_IF" => FILE_OVERWRITE_IF,
            _ => return None,
        })
    }

    /// Open `path` for reading and writing with the disposition `how` and
    /// the attributes `attributes`, and report what the call says it did.
    ///
    /// A Win32 disposition (`CREATE_NEW`, `CREATE_ALWAYS` — what `cmd`'s `>`
    /// uses —, `OPEN_EXISTING`, `OPEN_ALWAYS`, `TRUNCATE_EXISTING`) opens
    /// through `CreateFileW`; on success the detail is the last-error value,
    /// which `CREATE_ALWAYS` and `OPEN_ALWAYS` set to 183
    /// (`ERROR_ALREADY_EXISTS`) for a file that existed and to 0 otherwise
    /// (<https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew>).
    /// A failure is the Win32 code.
    ///
    /// An `NtCreateFile` disposition ([`nt_disposition`]) opens through
    /// `NtCreateFile`; on success the detail is `IoStatusBlock.Information`
    /// — `FILE_SUPERSEDED` (0), `FILE_OPENED` (1), `FILE_CREATED` (2) or
    /// `FILE_OVERWRITTEN` (3) — and a failure is the `NTSTATUS` in hex.
    ///
    /// Both values start as [`UNTOUCHED`], so a call that leaves them alone
    /// reports 48879.
    fn open_disposed(path: &str, how: &str, attributes: u32) -> Result<(HANDLE, String), String> {
        if let Some(disposition) = nt_disposition(how) {
            let mut name: Vec<u16> = format!(r"\??\{path}").encode_utf16().collect();
            let mut name_us = UnicodeString {
                length: (name.len() * 2) as u16,
                maximum_length: (name.len() * 2) as u16,
                buffer: name.as_mut_ptr(),
            };
            let mut object = ObjectAttributes {
                length: std::mem::size_of::<ObjectAttributes>() as u32,
                root_directory: std::ptr::null_mut(),
                object_name: &mut name_us,
                attributes: OBJ_CASE_INSENSITIVE_,
                security_descriptor: std::ptr::null_mut(),
                security_quality_of_service: std::ptr::null_mut(),
            };
            let mut iosb = IoStatusBlock {
                status: 0,
                information: UNTOUCHED as usize,
            };
            let mut handle: HANDLE = std::ptr::null_mut();
            // SAFETY: every pointer is live for the call.
            let status = unsafe {
                NtCreateFile(
                    &mut handle,
                    GENERIC_READ | GENERIC_WRITE | DELETE_ | SYNCHRONIZE_,
                    &mut object,
                    &mut iosb,
                    std::ptr::null(),
                    attributes,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    disposition,
                    FILE_NON_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT,
                    std::ptr::null(),
                    0,
                )
            };
            return if status < 0 {
                Err(format!("{:#010x}", status as u32))
            } else {
                Ok((handle, format!("{}", iosb.information)))
            };
        }
        let disposition = match how {
            "CREATE_NEW" => CREATE_NEW,
            "CREATE_ALWAYS" => CREATE_ALWAYS,
            "OPEN_EXISTING" => OPEN_EXISTING,
            "OPEN_ALWAYS" => OPEN_ALWAYS,
            "TRUNCATE_EXISTING" => TRUNCATE_EXISTING,
            other => return Err(format!("unknown disposition {other}")),
        };
        // SAFETY: sets the calling thread's last-error value.
        unsafe { SetLastError(UNTOUCHED) };
        let h = open_with(path, GENERIC_READ | GENERIC_WRITE, disposition, attributes)
            .map_err(|code| code.to_string())?;
        Ok((h, last_error().to_string()))
    }

    /// `open <key> <path> <how>`: open `path` with the disposition `how`
    /// ([`open_disposed`], `FILE_ATTRIBUTE_NORMAL`), close it, and report
    /// `<key>=OK:<detail>` or `<key>=ERR:<code>`.
    fn open_reporting(key: &str, path: &str, how: &str) {
        match open_disposed(path, how, FILE_ATTRIBUTE_NORMAL) {
            Ok((h, detail)) => {
                println!("{key}=OK:{detail}");
                // SAFETY: closes the handle opened above.
                unsafe { CloseHandle(h) };
            }
            Err(e) => println!("{key}=ERR:{e}"),
        }
    }

    /// `replace <key> <path> <how> <attributes-hex> <payload>`: replace the
    /// existing file `path` ([`open_disposed`] with an overwriting
    /// disposition) and write `payload` into it, then report what is left:
    /// `<key>` (the open), `<key>_WRITE`,
    /// `<key>_DATA` (the file's content), `<key>_ATTRS`
    /// (`GetFileAttributesW`, hex) and `<key>_SAME` (`yes` when
    /// `GetFileInformationByHandle` names the file it named before the
    /// replacement — an overwrite empties a file, it does not make a new
    /// one).
    fn replace(key: &str, path: &str, how: &str, requested: u32, payload: &[u8]) {
        let identity = || {
            open_with(
                path,
                FILE_READ_ATTRIBUTES_,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS_,
            )
            .and_then(|h| {
                let id = identity_by_handle(h);
                // SAFETY: closes the handle opened above.
                unsafe { CloseHandle(h) };
                id
            })
        };
        let before = identity();
        match open_disposed(path, how, requested) {
            Ok((h, detail)) => {
                println!("{key}=OK:{detail}");
                let mut written = 0u32;
                // SAFETY: `h` is live; the payload is readable for its length.
                let ok = unsafe {
                    WriteFile(
                        h,
                        payload.as_ptr(),
                        payload.len() as u32,
                        &mut written,
                        std::ptr::null_mut(),
                    )
                };
                print_result(&format!("{key}_WRITE"), bool_result(ok));
                // SAFETY: closes the handle opened above.
                unsafe { CloseHandle(h) };
            }
            Err(e) => println!("{key}=ERR:{e}"),
        }
        print_result(&format!("{key}_DATA"), read_file(path));
        print_result(
            &format!("{key}_ATTRS"),
            attributes(path).map(|a| format!("{a:#x}")),
        );
        let same = match (before, identity()) {
            (Ok(a), Ok(b)) => Ok(if a == b {
                "yes".to_string()
            } else {
                format!("no:{a}->{b}")
            }),
            (Err(e), _) | (_, Err(e)) => Err(e),
        };
        print_result(&format!("{key}_SAME"), same);
    }

    // ── File attributes (`attrs`, `setattrs`, `semantics`) ──────────────

    /// `FILE_INFO_BY_HANDLE_CLASS::FileBasicInfo`: a `FILE_BASIC_INFO` —
    /// four `LARGE_INTEGER` times, then `DWORD FileAttributes` at 32.
    const FILE_BASIC_INFO_CLASS: u32 = 0;
    const FILE_WRITE_ATTRIBUTES_: u32 = 0x100;

    /// `GetFileAttributesExW(GetFileExInfoStandard)` — the
    /// `NtQueryFullAttributesFile` route, where `GetFileAttributesW` is
    /// `NtQueryAttributesFile`'s.
    fn attributes_ex(path: &str) -> Result<u32, u32> {
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileAttributesExW, GetFileExInfoStandard, WIN32_FILE_ATTRIBUTE_DATA,
        };
        let wide = to_wide(path);
        // SAFETY: plain-data out structure.
        let mut data: WIN32_FILE_ATTRIBUTE_DATA = unsafe { std::mem::zeroed() };
        // SAFETY: `wide` is NUL-terminated; `data` is writable.
        let ok = unsafe {
            GetFileAttributesExW(
                wide.as_ptr(),
                GetFileExInfoStandard,
                (&mut data as *mut WIN32_FILE_ATTRIBUTE_DATA).cast(),
            )
        };
        if ok == 0 {
            return Err(last_error());
        }
        Ok(data.dwFileAttributes)
    }

    /// `FindFirstFileW(path)`: the attributes of the entry the parent's
    /// listing returns for `path`'s last component.
    fn attributes_found(path: &str) -> Result<u32, u32> {
        let wide = to_wide(path);
        // SAFETY: plain-data out structure.
        let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        // SAFETY: `wide` is NUL-terminated; `data` is writable.
        let find = unsafe { FindFirstFileW(wide.as_ptr(), &mut data) };
        if find == INVALID_HANDLE_VALUE {
            return Err(last_error());
        }
        // SAFETY: closes the search handle opened above.
        unsafe { FindClose(find) };
        Ok(data.dwFileAttributes)
    }

    /// `GetFileInformationByHandle` and `GetFileInformationByHandleEx
    /// (FileBasicInfo)` on one handle opened for `FILE_READ_ATTRIBUTES` only.
    fn attributes_by_handle(path: &str) -> (Result<u32, u32>, Result<u32, u32>) {
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let h = match open_with(
            path,
            FILE_READ_ATTRIBUTES_,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS_,
        ) {
            Ok(h) => h,
            Err(code) => return (Err(code), Err(code)),
        };
        // SAFETY: plain-data out structure.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `h` is live and `info` writable.
        let by_handle = if unsafe { GetFileInformationByHandle(h, &mut info) } == 0 {
            Err(last_error())
        } else {
            Ok(info.dwFileAttributes)
        };
        let mut basic = [0u64; 5];
        // SAFETY: `basic` is writable for 40 bytes.
        let basic_attrs = if unsafe {
            GetFileInformationByHandleEx(h, FILE_BASIC_INFO_CLASS, basic.as_mut_ptr().cast(), 40)
        } == 0
        {
            Err(last_error())
        } else {
            Ok(basic[4] as u32)
        };
        // SAFETY: closes the handle opened above.
        unsafe { CloseHandle(h) };
        (by_handle, basic_attrs)
    }

    /// The attributes the parent directory's `FileIdBothDirectoryInfo`
    /// listing (`NtQueryDirectoryFile`) reports for `path`'s last component.
    fn attributes_listed(path: &str) -> Result<u32, u32> {
        // FILE_ID_BOTH_DIR_INFO: FileAttributes @56, FileName @104.
        let bytes = listed_file_id(
            path,
            (
                FILE_ID_BOTH_DIRECTORY_RESTART_INFO_CLASS,
                FILE_ID_BOTH_DIRECTORY_INFO_CLASS,
            ),
            56,
            104,
        )?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// `attrs <key> <path>`: every way a program reads the attributes of
    /// `path` — `<key>_PATH` (`GetFileAttributesW`), `<key>_PATHEX`
    /// (`GetFileAttributesExW`), `<key>_FIND` (`FindFirstFileW`),
    /// `<key>_LIST` (a `FileIdBothDirectoryInfo` listing of the parent),
    /// `<key>_HANDLE` (`GetFileInformationByHandle`) and `<key>_BASIC`
    /// (`GetFileInformationByHandleEx(FileBasicInfo)`), each in hex. The
    /// path-based answers come first, so a workspace object nothing opened
    /// before is asked about before anything opens it.
    fn attrs(key: &str, path: &str) {
        let hex = |r: Result<u32, u32>| r.map(|a| format!("{a:#x}"));
        print_result(&format!("{key}_PATH"), hex(attributes(path)));
        print_result(&format!("{key}_PATHEX"), hex(attributes_ex(path)));
        print_result(&format!("{key}_FIND"), hex(attributes_found(path)));
        print_result(&format!("{key}_LIST"), hex(attributes_listed(path)));
        let (by_handle, basic) = attributes_by_handle(path);
        print_result(&format!("{key}_HANDLE"), hex(by_handle));
        print_result(&format!("{key}_BASIC"), hex(basic));
    }

    /// `setattrs <key> <path> <API|BASIC> <attributes-hex>`: set the
    /// attributes of `path` with `SetFileAttributesW` (`API`) or with
    /// `SetFileInformationByHandle(FileBasicInfo)` on a handle opened for
    /// `FILE_WRITE_ATTRIBUTES` (`BASIC`, the times left as they are).
    fn setattrs(key: &str, path: &str, how: &str, attributes: u32) {
        use windows_sys::Win32::Storage::FileSystem::SetFileAttributesW;
        let result = match how {
            "API" => {
                let wide = to_wide(path);
                // SAFETY: `wide` is NUL-terminated.
                bool_result(unsafe { SetFileAttributesW(wide.as_ptr(), attributes) })
            }
            "BASIC" => with_handle(
                path,
                FILE_WRITE_ATTRIBUTES_ | FILE_READ_ATTRIBUTES_,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS_,
                |h| {
                    // Zero times leave the times as they are.
                    let basic = [0u64, 0, 0, 0, u64::from(attributes)];
                    // SAFETY: `basic` is readable for 40 bytes.
                    bool_result(unsafe {
                        SetFileInformationByHandle(
                            h,
                            FILE_BASIC_INFO_CLASS,
                            basic.as_ptr().cast(),
                            40,
                        )
                    })
                },
            ),
            other => Ok(format!("unknown method {other}")),
        };
        print_result(key, result);
    }

    /// `semantics <key> <path>`: the operations an object's attributes
    /// decide on NTFS — `<key>_OPENW` (`CreateFileW(GENERIC_WRITE,
    /// OPEN_EXISTING)`, refused for a read-only file and allowed for a
    /// read-only directory, whose read-only attribute NTFS does not honour),
    /// `<key>_OPENR` (a read open); then for a file `<key>_DISPOSE`
    /// (delete-on-close set on an open handle, `FileDispositionInfo`) and
    /// `<key>_DELETE` (`DeleteFileW`), both refused for a read-only file, and
    /// `<key>_GONE` (whether the name is gone after them); for a directory
    /// `<key>_ADD` (a new file written in it).
    fn semantics(key: &str, path: &str) {
        let is_dir = attributes(path).is_ok_and(|a| a & 0x10 != 0);
        let open_close = |access: u32| {
            open_with(path, access, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS_).map(|h| {
                // SAFETY: closes the handle just opened.
                unsafe { CloseHandle(h) };
                String::new()
            })
        };
        print_result(&format!("{key}_OPENW"), open_close(GENERIC_WRITE));
        print_result(&format!("{key}_OPENR"), open_close(GENERIC_READ));
        if is_dir {
            print_result(
                &format!("{key}_ADD"),
                write_file(&format!(r"{path}\added.txt"), b"ADDED").map(|()| String::new()),
            );
            return;
        }
        // Delete-on-close asked of an open handle (`FileDispositionInfo`),
        // the route `DeleteFileW` does not take: refused for a read-only
        // file, which is then still there.
        print_result(
            &format!("{key}_DISPOSE"),
            with_handle(path, DELETE_ | SYNCHRONIZE_, OPEN_EXISTING, 0, |h| {
                const FILE_DISPOSITION_INFO_CLASS: u32 = 4;
                let delete: u32 = 1;
                // SAFETY: `delete` is readable for the 4 bytes of a
                // `FILE_DISPOSITION_INFO` (a `BOOLEAN` padded to 4).
                bool_result(unsafe {
                    SetFileInformationByHandle(
                        h,
                        FILE_DISPOSITION_INFO_CLASS,
                        (&delete as *const u32).cast(),
                        4,
                    )
                })
            }),
        );
        let wide = to_wide(path);
        // SAFETY: `wide` is NUL-terminated.
        print_result(
            &format!("{key}_DELETE"),
            bool_result(unsafe { DeleteFileW(wide.as_ptr()) }),
        );
        let gone = match attributes(path) {
            Err(2) => "yes".to_string(),
            Err(code) => format!("err:{code}"),
            Ok(_) => "no".to_string(),
        };
        println!("{key}_GONE={gone}");
    }

    /// `FILE_INFO_BY_HANDLE_CLASS::FileAttributeTagInfo`.
    const FILE_ATTRIBUTE_TAG_INFO_CLASS: u32 = 9;
    const FILE_FLAG_OPEN_REPARSE_POINT_: u32 = 0x0020_0000;
    const FSCTL_GET_REPARSE_POINT_: u32 = 0x0009_00A8;
    /// The two attribute bits that say what kind of object a name is.
    const KIND_ATTRIBUTES: u32 = 0x10 /* DIRECTORY */ | 0x400 /* REPARSE_POINT */;

    /// The SubstituteName of a `REPARSE_DATA_BUFFER` for a mount point or a
    /// symbolic link (MS-FSCC 2.1.2.4 / 2.1.2.5): offsets are relative to
    /// the path buffer, which follows a 4-byte (mount point) or 8-byte
    /// (symbolic link, after its `Flags`) header past the 8-byte common one.
    fn substitute_name(buf: &[u8]) -> Option<String> {
        const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
        const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
        let path_buffer = match u32_at(buf, 0) {
            IO_REPARSE_TAG_MOUNT_POINT => 16,
            IO_REPARSE_TAG_SYMLINK => 20,
            _ => return None,
        };
        let offset = u16::from_le_bytes([*buf.get(8)?, *buf.get(9)?]) as usize;
        let len = u16::from_le_bytes([*buf.get(10)?, *buf.get(11)?]) as usize;
        let start = path_buffer + offset;
        buf.get(start..start + len)?;
        Some(utf16_at(buf, start, len))
    }

    /// The names a `FileIdBothDirectoryInfo` listing of `dir` returns
    /// (without `.` / `..`), sorted — the `NtQueryDirectoryFile` route.
    fn list_nt(dir: &str) -> Result<Vec<String>, u32> {
        with_handle(
            dir,
            FILE_LIST_DIRECTORY_ | SYNCHRONIZE_,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS_,
            list_nt_handle,
        )
    }

    /// The names a `FileIdBothDirectoryInfo` listing through the open handle
    /// `h` returns (without `.` / `..`), sorted.
    fn list_nt_handle(h: HANDLE) -> Result<Vec<String>, u32> {
        list_nt_handle_from(h, FILE_ID_BOTH_DIRECTORY_RESTART_INFO_CLASS)
    }

    /// [`list_nt_handle`], its first query in `class`: the restarting one,
    /// or `FileIdBothDirectoryInfo` — a scan that goes on from where the
    /// handle's last one stopped, which on a handle not yet read is its
    /// first, and which asks the file system for no fresh start.
    fn list_nt_handle_from(h: HANDLE, first_class: u32) -> Result<Vec<String>, u32> {
        let mut names = Vec::new();
        let mut buf = vec![0u64; 8192];
        let mut class = first_class;
        loop {
            // SAFETY: `buf` is writable for its byte length.
            let ok = unsafe {
                GetFileInformationByHandleEx(
                    h,
                    class,
                    buf.as_mut_ptr().cast(),
                    (buf.len() * 8) as u32,
                )
            };
            if ok == 0 {
                let err = last_error();
                if err == 18 {
                    // ERROR_NO_MORE_FILES
                    break;
                }
                return Err(err);
            }
            class = FILE_ID_BOTH_DIRECTORY_INFO_CLASS;
            // SAFETY: plain bytes of the `u64` storage.
            let bytes =
                unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), buf.len() * 8) };
            let mut at = 0usize;
            loop {
                let next = u32_at(bytes, at) as usize;
                let name = utf16_at(bytes, at + 104, u32_at(bytes, at + 60) as usize);
                if name != "." && name != ".." {
                    names.push(name);
                }
                if next == 0 {
                    break;
                }
                at += next;
            }
        }
        names.sort();
        Ok(names)
    }

    /// `link <key> <path>` — how `path`, a link, is reported, and what a
    /// listing through it returns (`Local-Sandboxing-on-Windows.md` § 1.2:
    /// a link in the workspace is reported and followed as on the host):
    ///
    /// * `_FIND` — its `FindFirstFileW` entry: `kind=<attributes & (DIRECTORY
    ///   | REPARSE_POINT)>:tag=<dwReserved0>`;
    /// * `_TAG` — `FileAttributeTagInfo` on the link itself
    ///   (`FILE_FLAG_OPEN_REPARSE_POINT`), in the same form;
    /// * `_REPARSE` — `FSCTL_GET_REPARSE_POINT` on it: `tag=<tag>:target=<SubstituteName>`;
    /// * `_THROUGH` — the names a `FileIdBothDirectoryInfo` listing of the
    ///   directory it leads to returns, joined with `|`.
    fn link(key: &str, path: &str) {
        let wide = to_wide(path);
        // SAFETY: an all-zero WIN32_FIND_DATAW is a valid output buffer.
        let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        // SAFETY: `wide` is NUL-terminated; `data` is writable.
        let h = unsafe { FindFirstFileW(wide.as_ptr(), &mut data) };
        if h == INVALID_HANDLE_VALUE {
            println!("{key}_FIND=ERR:{}", last_error());
        } else {
            println!(
                "{key}_FIND=OK:kind={:#x}:tag={:#x}",
                data.dwFileAttributes & KIND_ATTRIBUTES,
                data.dwReserved0
            );
            // SAFETY: closes the find handle opened above.
            unsafe { FindClose(h) };
        }
        let itself = |f: &dyn Fn(HANDLE) -> Result<String, u32>| {
            with_handle(
                path,
                FILE_READ_ATTRIBUTES_ | SYNCHRONIZE_,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS_ | FILE_FLAG_OPEN_REPARSE_POINT_,
                f,
            )
        };
        print_result(
            &format!("{key}_TAG"),
            itself(&|h| {
                // FILE_ATTRIBUTE_TAG_INFO: FileAttributes, ReparseTag.
                let mut info = [0u32; 2];
                // SAFETY: `info` is writable for 8 bytes.
                if unsafe {
                    GetFileInformationByHandleEx(
                        h,
                        FILE_ATTRIBUTE_TAG_INFO_CLASS,
                        info.as_mut_ptr().cast(),
                        8,
                    )
                } == 0
                {
                    return Err(last_error());
                }
                Ok(format!(
                    "kind={:#x}:tag={:#x}",
                    info[0] & KIND_ATTRIBUTES,
                    info[1]
                ))
            }),
        );
        print_result(
            &format!("{key}_REPARSE"),
            itself(&|h| {
                let buf = fsctl(h, FSCTL_GET_REPARSE_POINT_, &[], 16 * 1024)?;
                Ok(format!(
                    "tag={:#x}:target={}",
                    u32_at(&buf, 0),
                    substitute_name(&buf).unwrap_or_else(|| "<unparsed>".into())
                ))
            }),
        );
        print_result(
            &format!("{key}_THROUGH"),
            list_nt(path).map(|names| names.join("|")),
        );
    }

    // ─── A link opened as itself, passed to another process (`handoff-link`)

    /// How `handoff-link` passes a handle on a link to a child.
    struct LinkHandoff {
        /// The key's `<HOW>`.
        how: &'static str,
        /// `None`: inherited — opened inheritable and the child created with
        /// `CreateProcessW(bInheritHandles=TRUE)`. Otherwise duplicated into
        /// the child `with` the API and the `DUPLICATE_*` options given:
        /// copied, or moved (`DUPLICATE_CLOSE_SOURCE`).
        pass: Option<(MoveWith, u32)>,
        /// Duplicated into a child that is already running and has used the
        /// workspace (its shim has connected and read its announcements),
        /// not into one created suspended.
        running: bool,
        /// The class the child reads first ([`print_link_handle`]): the
        /// first query through a passed handle is the one that must find out
        /// what the handle is.
        first: &'static str,
    }

    const LINK_HANDOFFS: [LinkHandoff; 7] = [
        LinkHandoff {
            how: "INHERIT",
            pass: None,
            running: false,
            first: "TAG",
        },
        LinkHandoff {
            how: "DUP",
            pass: Some((MoveWith::DuplicateHandle, 0)),
            running: false,
            first: "LIST",
        },
        LinkHandoff {
            how: "NTDUP",
            pass: Some((MoveWith::NtDuplicateObject, 0)),
            running: false,
            first: "REPARSE",
        },
        LinkHandoff {
            how: "DUPMOVE",
            pass: Some((MoveWith::DuplicateHandle, DUPLICATE_CLOSE_SOURCE_)),
            running: false,
            first: "BASIC",
        },
        LinkHandoff {
            how: "NTMOVE",
            pass: Some((MoveWith::NtDuplicateObject, DUPLICATE_CLOSE_SOURCE_)),
            running: false,
            first: "ATTRS",
        },
        LinkHandoff {
            how: "DUPRUN",
            pass: Some((MoveWith::DuplicateHandle, 0)),
            running: true,
            first: "TAG",
        },
        LinkHandoff {
            how: "NTMOVERUN",
            pass: Some((MoveWith::NtDuplicateObject, DUPLICATE_CLOSE_SOURCE_)),
            running: true,
            first: "REPARSE",
        },
    ];

    /// Open the link `path` itself (`FILE_FLAG_OPEN_REPARSE_POINT`), for
    /// reading and listing, inheritable when `inherit`.
    fn open_link_itself(path: &str, inherit: bool) -> Result<HANDLE, u32> {
        let attributes = SecurityAttributes {
            length: std::mem::size_of::<SecurityAttributes>() as u32,
            security_descriptor: std::ptr::null_mut(),
            inherit_handle: i32::from(inherit),
        };
        let wide = to_wide(path);
        // SAFETY: `wide` is NUL-terminated; `attributes` outlives the call.
        let h = unsafe {
            CreateFileWithAttributes(
                wide.as_ptr(),
                GENERIC_READ | FILE_READ_ATTRIBUTES_,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                &attributes,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS_ | FILE_FLAG_OPEN_REPARSE_POINT_,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(last_error());
        }
        Ok(h)
    }

    /// What a handle on a link says of it, by class, in the order the owner
    /// reads them (`<k>_<CLASS>` in [`print_link_handle`]):
    ///
    /// * `TAG` — `FileAttributeTagInfo`: `<attributes>:<reparse tag>`, hex;
    /// * `ATTRS` — `GetFileInformationByHandle`'s attributes;
    /// * `BASIC` — `FileBasicInfo`'s attributes;
    /// * `REPARSE` — `FSCTL_GET_REPARSE_POINT`: `tag=<tag>:target=<SubstituteName>`;
    /// * `INFO` — the identity (`GetFileInformationByHandle`);
    /// * `FINAL` — `GetFinalPathNameByHandleW`;
    /// * `LIST` — the names a `FileIdBothDirectoryInfo` listing through the
    ///   handle returns, joined with `|`.
    const LINK_HANDLE_CLASSES: [&str; 7] =
        ["TAG", "ATTRS", "BASIC", "REPARSE", "INFO", "FINAL", "LIST"];

    /// One of [`LINK_HANDLE_CLASSES`] on the handle `h`.
    fn link_handle_class(class: &str, h: HANDLE) -> Result<String, u32> {
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        match class {
            "TAG" => {
                let mut tag = [0u32; 2];
                // SAFETY: `tag` is writable for the 8 bytes of FILE_ATTRIBUTE_TAG_INFO.
                if unsafe {
                    GetFileInformationByHandleEx(
                        h,
                        FILE_ATTRIBUTE_TAG_INFO_CLASS,
                        tag.as_mut_ptr().cast(),
                        8,
                    )
                } == 0
                {
                    return Err(last_error());
                }
                Ok(format!("{:x}:{:x}", tag[0], tag[1]))
            }
            "ATTRS" => {
                // SAFETY: plain-data out structure.
                let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
                // SAFETY: `h` is a handle value and `info` writable.
                if unsafe { GetFileInformationByHandle(h, &mut info) } == 0 {
                    return Err(last_error());
                }
                Ok(format!("{:x}", info.dwFileAttributes))
            }
            "BASIC" => {
                // FILE_BASIC_INFO: four LARGE_INTEGER times, then
                // FileAttributes @32.
                let mut basic = [0u64; 5];
                // SAFETY: `basic` is writable for the 40 bytes of FILE_BASIC_INFO.
                if unsafe {
                    GetFileInformationByHandleEx(
                        h,
                        FILE_BASIC_INFO_CLASS,
                        basic.as_mut_ptr().cast(),
                        40,
                    )
                } == 0
                {
                    return Err(last_error());
                }
                Ok(format!("{:x}", basic[4] as u32))
            }
            "REPARSE" => fsctl(h, FSCTL_GET_REPARSE_POINT_, &[], 16 * 1024).map(|buf| {
                format!(
                    "tag={:#x}:target={}",
                    u32_at(&buf, 0),
                    substitute_name(&buf).unwrap_or_else(|| "<unparsed>".into())
                )
            }),
            "INFO" => identity_by_handle(h),
            "FINAL" => final_path_of(h),
            "LIST" => list_nt_handle(h).map(|names| names.join("|")),
            _ => Err(87), // ERROR_INVALID_PARAMETER
        }
    }

    /// Every [`LINK_HANDLE_CLASSES`] class of the handle `h`, keyed
    /// `<k>_<CLASS>`, `first` first: the first query a process makes
    /// through a handle passed to it is the one that must find out what the
    /// handle is, so each way of passing starts with another class.
    fn print_link_handle(k: &str, h: HANDLE, first: &str) {
        let rest = LINK_HANDLE_CLASSES.into_iter().filter(|class| *class != first);
        for class in std::iter::once(first).chain(rest) {
            print_result(&format!("{k}_{class}"), link_handle_class(class, h));
        }
    }

    /// `handoff-link <key>=<path>…` — does a process handed a handle on a
    /// link opened as itself (`FILE_FLAG_OPEN_REPARSE_POINT`) see the link
    /// its owner sees (`Local-Sandboxing-on-Windows.md` § 1.2, § 5.8
    /// "passed handles", § 5.11)? Prints [`print_link_handle`]'s keys for
    /// this process's own handle on each link as `<key>_OWNER_…`, then, for
    /// each [`LINK_HANDOFFS`] way, opens a new handle on every link and passes
    /// them all to one child (`link-handle`), which prints them as
    /// `<key>_<HOW>_…`. `<key>_<HOW>` is that child's exit, and
    /// `<key>_<HOW>_DUP` / `_VALUES` what [`pass_into_suspended_child`]
    /// reports of a duplication. One child per way, not per link: a process
    /// costs far more to start in the sandbox than its queries.
    fn handoff_link(items: &[String]) {
        let links: Vec<(&str, &str)> =
            items.iter().filter_map(|item| item.split_once('=')).collect();
        let exe = match std::env::current_exe() {
            Ok(exe) => exe.to_string_lossy().into_owned(),
            Err(e) => {
                println!("HANDOFF_LINK=ERR:{}", e.raw_os_error().unwrap_or(0));
                return;
            }
        };
        let mut opened = Vec::new();
        for &(key, path) in &links {
            match open_link_itself(path, false) {
                Ok(h) => {
                    print_link_handle(&format!("{key}_OWNER"), h, LINK_HANDLE_CLASSES[0]);
                    // SAFETY: closes the handle opened above.
                    unsafe { CloseHandle(h) };
                    opened.push((key, path));
                }
                Err(code) => println!("{key}_OWNER=ERR:{code}"),
            }
        }
        // SAFETY: `GetStdHandle` only reads this process's parameters.
        let std = unsafe {
            [
                std::ptr::null_mut(),
                GetStdHandle(STD_OUTPUT_HANDLE_),
                GetStdHandle(STD_ERROR_HANDLE_),
            ]
        };
        let inheritable = SecurityAttributes {
            length: std::mem::size_of::<SecurityAttributes>() as u32,
            security_descriptor: std::ptr::null_mut(),
            inherit_handle: 1,
        };
        for LinkHandoff {
            how,
            pass,
            running,
            first,
        } in LINK_HANDOFFS
        {
            let mut handles: Vec<(String, HANDLE)> = Vec::new();
            for &(key, path) in &opened {
                match open_link_itself(path, pass.is_none()) {
                    Ok(h) => handles.push((format!("{key}_{how}"), h)),
                    Err(code) => println!("{key}_{how}=ERR:{code}"),
                }
            }
            let result = match pass {
                None => {
                    let values: Vec<String> =
                        handles.iter().map(|(k, h)| format!("{k}={}", *h as usize)).collect();
                    let args = format!("link-handle {first} {}", values.join(" "));
                    spawn_probe_child(&exe, &args, std, 0)
                        .and_then(|child| wait_child(child, |_| Ok(())))
                }
                Some((with, options)) => {
                    let mut items: Vec<String> =
                        handles.iter().map(|(k, _)| format!("{k}=-")).collect();
                    // A running child first uses the workspace (a link it
                    // opens and queries), then sets the event; only then is
                    // it handed the handles.
                    let ready = if running {
                        // SAFETY: `inheritable` outlives the call; an
                        // unnamed, manual-reset, initially unset event.
                        let event = unsafe { CreateEventW(&inheritable, 1, 0, std::ptr::null()) };
                        (!event.is_null()).then_some(event)
                    } else {
                        None
                    };
                    if let (Some(event), Some(&(_, path))) = (ready, opened.first()) {
                        items.insert(0, format!("WARM={},{path}", event as usize));
                    }
                    let passes: Vec<(&str, HANDLE)> =
                        handles.iter().map(|(k, h)| (k.as_str(), *h)).collect();
                    let result = pass_into_suspended_child(
                        &exe,
                        &format!("link-handle {first} {}", items.join(" ")),
                        &passes,
                        with,
                        options,
                        ready,
                    )
                    .and_then(|child| {
                        wait_child(child, |(_, thread)| {
                            if !running {
                                // SAFETY: `thread` is the suspended child's primary thread.
                                unsafe { ResumeThread(thread) };
                            }
                            Ok(())
                        })
                    });
                    if let Some(event) = ready {
                        // SAFETY: closes the event made above.
                        unsafe { CloseHandle(event) };
                    }
                    result
                }
            };
            // A move closed this process's handles inside the calls.
            let moved = pass.is_some_and(|(_, options)| options & DUPLICATE_CLOSE_SOURCE_ != 0);
            for (k, h) in &handles {
                print_result(k, result.map(|code| format!("exit={code}")));
                if !moved {
                    // SAFETY: closes a handle opened above, which this process still owns.
                    unsafe { CloseHandle(*h) };
                }
            }
        }
    }

    /// `link-handle <first> [WARM=<event>,<path>] <k>=<handle|->…` — the
    /// child half of `handoff-link`: [`print_link_handle`] for each handle,
    /// whose value is given or read from stdin (`-`, one line per handle, in
    /// order), reading the class `first` first. With `WARM`, first open the
    /// link `path` itself and read its attributes — so this process has used
    /// the workspace before it is handed anything — and then set the
    /// inherited event whose value is `<event>`.
    fn link_handle(first: &str, items: &[String]) {
        for item in items {
            let Some((k, value)) = item.split_once('=') else {
                continue;
            };
            if k == "WARM" {
                let Some((event, path)) = value.split_once(',') else {
                    continue;
                };
                if let Ok(h) = open_link_itself(path, false) {
                    let _ = link_handle_class("TAG", h);
                    // SAFETY: closes the handle opened above.
                    unsafe { CloseHandle(h) };
                }
                if let Ok(event) = event.parse::<usize>() {
                    // SAFETY: the event this process inherited; setting
                    // another handle's value only fails.
                    unsafe { SetEvent(event as HANDLE) };
                }
                continue;
            }
            let value = if value == "-" {
                let mut line = String::new();
                let _ = std::io::stdin().read_line(&mut line);
                line.trim().to_string()
            } else {
                value.to_string()
            };
            let Ok(raw) = value.parse::<usize>() else {
                println!("{k}=ERR:87");
                continue;
            };
            let h = raw as HANDLE;
            print_link_handle(k, h, first);
            // SAFETY: the handle was given to this process, which owns it now.
            unsafe { CloseHandle(h) };
        }
    }

    // ─── `missing`: what each path-based call says about a name that is not there

    /// `FILE_READ_ATTRIBUTES`, the least access an open can ask for.
    const MISSING_READ_ATTRIBUTES: u32 = 0x80;
    /// `FILE_OPEN_FOR_BACKUP_INTENT`: an open that may name a directory.
    const MISSING_OPEN_FOR_BACKUP_INTENT: u32 = 0x4000;
    /// `FILE_DIRECTORY_FILE`.
    const MISSING_DIRECTORY_FILE: u32 = 0x1;

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtOpenFile(
            handle: *mut HANDLE,
            access: u32,
            object_attributes: *mut ObjectAttributes,
            iosb: *mut IoStatusBlock,
            share: u32,
            options: u32,
        ) -> i32;
        fn NtQueryAttributesFile(
            object_attributes: *mut ObjectAttributes,
            basic_information: *mut core::ffi::c_void,
        ) -> i32;
        fn NtClose(handle: HANDLE) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileAttributesExW(path: *const u16, level: u32, info: *mut core::ffi::c_void) -> i32;
    }

    /// Run `f` with the `OBJECT_ATTRIBUTES` of the NT name `\??\<path>`
    /// (case-insensitive, as the Win32 layer opens it) and return what it
    /// returns: `Ok` for a success `NTSTATUS`, the status in hex otherwise.
    fn nt_call(path: &str, f: impl FnOnce(*mut ObjectAttributes) -> i32) -> Result<(), String> {
        let mut name: Vec<u16> = format!(r"\??\{path}").encode_utf16().collect();
        let mut name_us = UnicodeString {
            length: (name.len() * 2) as u16,
            maximum_length: (name.len() * 2) as u16,
            buffer: name.as_mut_ptr(),
        };
        let mut object = ObjectAttributes {
            length: std::mem::size_of::<ObjectAttributes>() as u32,
            root_directory: std::ptr::null_mut(),
            object_name: &mut name_us,
            attributes: OBJ_CASE_INSENSITIVE_,
            security_descriptor: std::ptr::null_mut(),
            security_quality_of_service: std::ptr::null_mut(),
        };
        let status = f(&mut object);
        if status < 0 {
            Err(format!("{:#010x}", status as u32))
        } else {
            Ok(())
        }
    }

    /// Print `<key>=OK` or `<key>=ERR:<status>` for an NT call's result.
    fn print_nt(key: &str, result: Result<(), String>) {
        match result {
            Ok(()) => println!("{key}=OK"),
            Err(status) => println!("{key}=ERR:{status}"),
        }
    }

    /// `NtOpenFile(path)` with `access` and `options` (plus synchronous I/O
    /// and backup intent), the handle closed again on success.
    fn nt_open(path: &str, access: u32, options: u32) -> Result<(), String> {
        nt_call(path, |object| {
            let mut handle: HANDLE = std::ptr::null_mut();
            let mut iosb = IoStatusBlock {
                status: 0,
                information: 0,
            };
            // SAFETY: every pointer is live for the call.
            let status = unsafe {
                NtOpenFile(
                    &mut handle,
                    access | SYNCHRONIZE_,
                    object,
                    &mut iosb,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    FILE_SYNCHRONOUS_IO_NONALERT | MISSING_OPEN_FOR_BACKUP_INTENT | options,
                )
            };
            if status >= 0 {
                // SAFETY: closes the handle opened above.
                unsafe { NtClose(handle) };
            }
            status
        })
    }

    /// `FindFirstFileW(pattern)`: `Ok` (the handle closed again) or the
    /// last-error value.
    fn find_first(pattern: &str) -> Result<String, u32> {
        let wide = to_wide(pattern);
        // SAFETY: an all-zero WIN32_FIND_DATAW is a valid output buffer.
        let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        // SAFETY: `wide` is NUL-terminated; `data` is writable.
        let h = unsafe { FindFirstFileW(wide.as_ptr(), &mut data) };
        if h == INVALID_HANDLE_VALUE {
            return Err(last_error());
        }
        // SAFETY: closes the find handle opened above.
        unsafe { FindClose(h) };
        Ok(String::new())
    }

    /// `missing <key> <path> <spare>`: see the module documentation. A call
    /// that makes `path` is undone when it succeeds, so the calls after it
    /// still find nothing there.
    fn missing(key: &str, path: &str, spare: &str) {
        let k = |call: &str| format!("{key}_{call}");
        let wide = to_wide(path);
        print_result(&k("FIND_IN"), find_first(&format!(r"{path}\*")));
        print_result(&k("FIND"), find_first(path));
        print_result(&k("ATTRS"), attributes(path).map(|_| String::new()));
        // WIN32_FILE_ATTRIBUTE_DATA (GetFileExInfoStandard) is 36 bytes.
        let mut data = [0u8; 36];
        // SAFETY: `wide` is NUL-terminated; `data` holds the reply.
        let attrs_ex = unsafe { GetFileAttributesExW(wide.as_ptr(), 0, data.as_mut_ptr().cast()) };
        print_result(&k("ATTRS_EX"), bool_result(attrs_ex));
        let opened = open_with(
            path,
            MISSING_READ_ATTRIBUTES,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS_,
        )
        .map(|h| {
            // SAFETY: closes the handle opened above.
            unsafe { CloseHandle(h) };
            String::new()
        });
        print_result(&k("OPEN"), opened);
        print_nt(&k("NT_OPEN"), nt_open(path, MISSING_READ_ATTRIBUTES, 0));
        print_nt(
            &k("NT_OPEN_DIR"),
            nt_open(path, FILE_LIST_DIRECTORY_, MISSING_DIRECTORY_FILE),
        );
        print_nt(
            &k("NT_ATTRS"),
            nt_call(path, |object| {
                // FILE_BASIC_INFORMATION is 40 bytes.
                let mut basic = [0u8; 40];
                // SAFETY: `object` is live; `basic` holds the reply.
                unsafe { NtQueryAttributesFile(object, basic.as_mut_ptr().cast()) }
            }),
        );
        // SAFETY: `wide` is NUL-terminated.
        print_result(
            &k("RMDIR"),
            bool_result(unsafe { RemoveDirectoryW(wide.as_ptr()) }),
        );
        // SAFETY: `wide` is NUL-terminated.
        print_result(
            &k("DELETE"),
            bool_result(unsafe { DeleteFileW(wide.as_ptr()) }),
        );

        let spare_w = to_wide(spare);
        let aside = to_wide(&format!("{spare}.moved-from-{key}"));
        // SAFETY: both names are NUL-terminated.
        let moved_from = bool_result(unsafe { MoveFileExW(wide.as_ptr(), aside.as_ptr(), 0) });
        if moved_from.is_ok() {
            // SAFETY: both names are NUL-terminated.
            unsafe { MoveFileExW(aside.as_ptr(), wide.as_ptr(), 0) };
        }
        print_result(&k("MOVE_FROM"), moved_from);
        // SAFETY: both names are NUL-terminated.
        let moved_to = bool_result(unsafe { MoveFileExW(spare_w.as_ptr(), wide.as_ptr(), 0) });
        if moved_to.is_ok() {
            // SAFETY: both names are NUL-terminated.
            let back = bool_result(unsafe { MoveFileExW(wide.as_ptr(), spare_w.as_ptr(), 0) });
            print_result(&k("MOVE_BACK"), back);
        }
        print_result(&k("MOVE_TO"), moved_to);

        // SAFETY: `wide` is NUL-terminated; no security attributes.
        let made = bool_result(unsafe { CreateDirectoryW(wide.as_ptr(), std::ptr::null()) });
        if made.is_ok() {
            // SAFETY: `wide` is NUL-terminated.
            unsafe { RemoveDirectoryW(wide.as_ptr()) };
        }
        print_result(&k("MKDIR"), made);
        let created = open_with(path, GENERIC_WRITE, CREATE_NEW, FILE_ATTRIBUTE_NORMAL).map(|h| {
            // SAFETY: closes the handle opened above; `wide` is NUL-terminated.
            unsafe {
                CloseHandle(h);
                DeleteFileW(wide.as_ptr());
            }
            String::new()
        });
        print_result(&k("CREATE_NEW"), created);
        print_nt(
            &k("NT_CREATE"),
            nt_call(path, |object| {
                let mut handle: HANDLE = std::ptr::null_mut();
                let mut iosb = IoStatusBlock {
                    status: 0,
                    information: 0,
                };
                // SAFETY: every pointer is live for the call.
                let status = unsafe {
                    NtCreateFile(
                        &mut handle,
                        GENERIC_WRITE | DELETE_ | SYNCHRONIZE_,
                        object,
                        &mut iosb,
                        std::ptr::null(),
                        FILE_ATTRIBUTE_NORMAL,
                        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                        FILE_CREATE,
                        FILE_NON_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT,
                        std::ptr::null(),
                        0,
                    )
                };
                if status >= 0 {
                    // SAFETY: closes the handle opened above; `wide` is
                    // NUL-terminated.
                    unsafe {
                        NtClose(handle);
                        DeleteFileW(wide.as_ptr());
                    }
                }
                status
            }),
        );
    }

    // ─── crt: every C runtime open entry ────────────────────────────────

    // Keeps msvcrt.dll a static import of this executable, so the loader
    // maps it before the interpose shim initializes — as in a MinGW program
    // built against msvcrt.dll, the case in which the shim used to attach
    // its own msvcrt.dll `_open` / `_wopen` hooks. `__lconv_init` is
    // exported by msvcrt.dll and not by the UCRT, so this import names
    // nothing the UCRT import library this executable also links defines.
    // It is never called.
    #[link(name = "msvcrt", kind = "raw-dylib")]
    unsafe extern "C" {
        fn __lconv_init() -> i32;
    }

    /// `_O_*` open flags and `_S_*` permission bits (`fcntl.h`, `sys/stat.h`;
    /// <https://learn.microsoft.com/cpp/c-runtime-library/reference/open-wopen>).
    const CRT_O_RDONLY: i32 = 0x0000;
    const CRT_O_WRONLY: i32 = 0x0001;
    const CRT_O_NOINHERIT: i32 = 0x0080;
    const CRT_O_CREAT: i32 = 0x0100;
    const CRT_O_EXCL: i32 = 0x0400;
    const CRT_O_BINARY: i32 = 0x8000;
    const CRT_O_RDWR: i32 = 0x0002;
    /// `_O_TEMPORARY`: delete the file when its last descriptor closes
    /// (`FILE_FLAG_DELETE_ON_CLOSE`); `fopen`'s `D`.
    const CRT_O_TEMPORARY: i32 = 0x0040;
    /// `_O_SHORT_LIVED`: `FILE_ATTRIBUTE_TEMPORARY`; `fopen`'s `T`.
    const CRT_O_SHORT_LIVED: i32 = 0x1000;
    const CRT_S_IREAD: i32 = 0x0100;
    const CRT_S_IWRITE: i32 = 0x0080;
    /// `_SH_DENYNO` (`share.h`): what `_open` itself shares.
    const CRT_SH_DENYNO: i32 = 0x40;
    /// `_O_RDONLY | _O_BINARY`.
    const CRT_O_RDONLY_BINARY: i32 = CRT_O_RDONLY | CRT_O_BINARY;

    type CrtFile = *mut core::ffi::c_void;

    /// One C runtime's open entry points, and what the probe reads back
    /// through the same runtime (its `errno`, `_doserrno`, the handle under a
    /// descriptor). Signatures:
    /// <https://learn.microsoft.com/cpp/c-runtime-library/reference/open-wopen>,
    /// <https://learn.microsoft.com/cpp/c-runtime-library/reference/sopen-wsopen>,
    /// <https://learn.microsoft.com/cpp/c-runtime-library/reference/sopen-s-wsopen-s>,
    /// <https://learn.microsoft.com/cpp/c-runtime-library/reference/fopen-wfopen>.
    struct Crt {
        open: unsafe extern "C" fn(*const u8, i32, ...) -> i32,
        wopen: unsafe extern "C" fn(*const u16, i32, ...) -> i32,
        sopen: unsafe extern "C" fn(*const u8, i32, i32, ...) -> i32,
        wsopen: unsafe extern "C" fn(*const u16, i32, i32, ...) -> i32,
        sopen_s: unsafe extern "C" fn(*mut i32, *const u8, i32, i32, i32) -> i32,
        wsopen_s: unsafe extern "C" fn(*mut i32, *const u16, i32, i32, i32) -> i32,
        fopen: unsafe extern "C" fn(*const u8, *const u8) -> CrtFile,
        wfopen: unsafe extern "C" fn(*const u16, *const u16) -> CrtFile,
        fileno: unsafe extern "C" fn(CrtFile) -> i32,
        fclose: unsafe extern "C" fn(CrtFile) -> i32,
        close: unsafe extern "C" fn(i32) -> i32,
        get_osfhandle: unsafe extern "C" fn(i32) -> isize,
        errno: unsafe extern "C" fn() -> *mut i32,
        doserrno: unsafe extern "C" fn() -> *mut u32,
    }

    /// `proc` as the function-pointer type `F` of the field it fills.
    ///
    /// # Safety
    ///
    /// `F` must be the export's own signature.
    unsafe fn crt_entry_as<F: Copy>(proc: unsafe extern "system" fn() -> isize) -> F {
        assert_eq!(std::mem::size_of::<F>(), std::mem::size_of_val(&proc));
        // SAFETY: both are function pointers of one size; the caller vouches
        // for the signature.
        unsafe { std::mem::transmute_copy(&proc) }
    }

    impl Crt {
        /// The runtime in `dll` (loaded if it is not), or the name of the
        /// first entry point it lacks.
        fn load(dll: &str) -> Result<Self, String> {
            use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
            let wide = to_wide(dll);
            // SAFETY: `wide` is NUL-terminated.
            let module = unsafe { LoadLibraryW(wide.as_ptr()) };
            if module.is_null() {
                return Err(format!("LoadLibraryW:{}", last_error()));
            }
            macro_rules! entry {
                ($name:literal) => {{
                    // SAFETY: `module` is loaded; the name is NUL-terminated.
                    let proc = unsafe { GetProcAddress(module, concat!($name, "\0").as_ptr()) }
                        .ok_or_else(|| $name.to_string())?;
                    // SAFETY: the export has the signature of the field it
                    // fills (the reference pages on `Crt`).
                    unsafe { crt_entry_as(proc) }
                }};
            }
            Ok(Self {
                open: entry!("_open"),
                wopen: entry!("_wopen"),
                sopen: entry!("_sopen"),
                wsopen: entry!("_wsopen"),
                sopen_s: entry!("_sopen_s"),
                wsopen_s: entry!("_wsopen_s"),
                fopen: entry!("fopen"),
                wfopen: entry!("_wfopen"),
                fileno: entry!("_fileno"),
                fclose: entry!("fclose"),
                close: entry!("_close"),
                get_osfhandle: entry!("_get_osfhandle"),
                errno: entry!("_errno"),
                doserrno: entry!("__doserrno"),
            })
        }
    }

    /// The open entry points `crt` calls, in each runtime.
    const CRT_ENTRIES: [&str; 8] = [
        "OPEN", "WOPEN", "SOPEN", "WSOPEN", "SOPEN_S", "WSOPEN_S", "FOPEN", "WFOPEN",
    ];

    /// What an entry point opened: a descriptor, or a stream.
    enum CrtOpened {
        Fd(i32),
        Stream(CrtFile),
    }

    /// How an entry point failed: the runtime's `errno` and `_doserrno`, and
    /// the thread's last-error value, right after the call.
    struct CrtFailure {
        errno: i32,
        doserrno: u32,
        last_error: u32,
    }

    impl std::fmt::Display for CrtFailure {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(
                f,
                "errno={},doserrno={},lasterr={}",
                self.errno, self.doserrno, self.last_error
            )
        }
    }

    /// Open `path` through `entry` of `crt` with the low-level `oflag` /
    /// `pmode` (the descriptor entries) or the stream `mode` (`fopen`,
    /// `_wfopen`). `errno`, `_doserrno` and the last-error value are cleared
    /// first, so what a failure reports is this call's; a success returns the
    /// last-error value it leaves.
    fn crt_open(
        crt: &Crt,
        entry: &str,
        path: &str,
        oflag: i32,
        pmode: i32,
        mode: &str,
    ) -> Result<(CrtOpened, u32), CrtFailure> {
        let narrow = format!("{path}\0");
        let wide = to_wide(path);
        let narrow_mode = format!("{mode}\0");
        let wide_mode = to_wide(mode);
        let mut fd = -1i32;
        // SAFETY: the runtime's own thread-local error slots.
        unsafe {
            *(crt.errno)() = 0;
            *(crt.doserrno)() = 0;
            SetLastError(0);
        }
        // SAFETY: every string is NUL-terminated and outlives the call; the
        // signatures are the CRT's (see `Crt`).
        let opened = unsafe {
            match entry {
                "OPEN" => Some(CrtOpened::Fd((crt.open)(narrow.as_ptr(), oflag, pmode))),
                "WOPEN" => Some(CrtOpened::Fd((crt.wopen)(wide.as_ptr(), oflag, pmode))),
                "SOPEN" => Some(CrtOpened::Fd((crt.sopen)(
                    narrow.as_ptr(),
                    oflag,
                    CRT_SH_DENYNO,
                    pmode,
                ))),
                "WSOPEN" => Some(CrtOpened::Fd((crt.wsopen)(
                    wide.as_ptr(),
                    oflag,
                    CRT_SH_DENYNO,
                    pmode,
                ))),
                "SOPEN_S" => {
                    (crt.sopen_s)(&mut fd, narrow.as_ptr(), oflag, CRT_SH_DENYNO, pmode);
                    Some(CrtOpened::Fd(fd))
                }
                "WSOPEN_S" => {
                    (crt.wsopen_s)(&mut fd, wide.as_ptr(), oflag, CRT_SH_DENYNO, pmode);
                    Some(CrtOpened::Fd(fd))
                }
                "FOPEN" => Some(CrtOpened::Stream((crt.fopen)(
                    narrow.as_ptr(),
                    narrow_mode.as_ptr(),
                ))),
                "WFOPEN" => Some(CrtOpened::Stream((crt.wfopen)(
                    wide.as_ptr(),
                    wide_mode.as_ptr(),
                ))),
                _ => None,
            }
        };
        let last = last_error();
        let failed = match &opened {
            Some(CrtOpened::Fd(fd)) => *fd < 0,
            Some(CrtOpened::Stream(file)) => file.is_null(),
            None => true,
        };
        match opened {
            Some(opened) if !failed => Ok((opened, last)),
            // SAFETY: the runtime's own thread-local error slots.
            _ => Err(unsafe {
                CrtFailure {
                    errno: *(crt.errno)(),
                    doserrno: *(crt.doserrno)(),
                    last_error: last,
                }
            }),
        }
    }

    /// The handle under what `crt_open` opened.
    fn crt_handle(crt: &Crt, opened: &CrtOpened) -> HANDLE {
        // SAFETY: `opened` is a live descriptor or stream of `crt`.
        unsafe {
            let fd = match opened {
                CrtOpened::Fd(fd) => *fd,
                CrtOpened::Stream(file) => (crt.fileno)(*file),
            };
            (crt.get_osfhandle)(fd) as HANDLE
        }
    }

    fn crt_close(crt: &Crt, opened: CrtOpened) {
        // SAFETY: `opened` is a live descriptor or stream of `crt`, closed
        // once.
        unsafe {
            match opened {
                CrtOpened::Fd(fd) => {
                    (crt.close)(fd);
                }
                CrtOpened::Stream(file) => {
                    (crt.fclose)(file);
                }
            }
        }
    }

    /// `GetHandleInformation`'s `HANDLE_FLAG_INHERIT` of `h`: `1` or `0`.
    fn inherit_flag(h: HANDLE) -> Result<String, u32> {
        let mut flags = 0u32;
        // SAFETY: `h` is live and `flags` writable.
        if unsafe { GetHandleInformation(h, &mut flags) } == 0 {
            return Err(last_error());
        }
        Ok((flags & 1).to_string())
    }

    /// `crt <key> <dir>` — does every C runtime open of a workspace object
    /// report what the same open reports outside the sandbox
    /// (`Local-Sandboxing-on-Windows.md` § 1.2, § 5.8 "File identity")?
    /// `<dir>` holds `one.txt` and the directory `sub`. `<key>_WIN32_INFO` is
    /// the identity a `CreateFileW` handle on `one.txt` reports; then, for
    /// msvcrt.dll (`MSVCRT`) and the UCRT (`UCRT`) and each of their
    /// [`CRT_ENTRIES`], keyed `<key>_<CRT>_<ENTRY>_<CASE>`:
    ///
    /// * `READ` — `one.txt` for reading: `_INFO`, the identity its handle
    ///   reports, and `_INHERIT`, whether the handle is inheritable (a CRT
    ///   opens inheritable unless told `_O_NOINHERIT` / `N`);
    /// * `NOINHERIT` — the same with `_O_NOINHERIT` (`"rbN"`): `_INHERIT`;
    /// * `CREAT_EXISTING` — `one.txt` with `_O_CREAT` (`"ab"`): `_LASTERR`,
    ///   the last-error value the success leaves (the `ERROR_ALREADY_EXISTS`
    ///   of the `OPEN_ALWAYS` `CreateFileW` the CRT makes);
    /// * `EXCL_EXISTING` — `one.txt` with `_O_CREAT | _O_EXCL` (descriptor
    ///   entries only: msvcrt.dll's `fopen` has no `x`);
    /// * `MISSING_PATH` — `missing\none.txt`, under a directory that does not
    ///   exist;
    /// * `DIR` — the directory `sub`, which a CRT open refuses;
    /// * `CREATE_RO` — a new file made with `_O_CREAT | _O_EXCL` and `pmode`
    ///   `_S_IREAD` (descriptor entries only): `_AFTER`, its
    ///   `FILE_ATTRIBUTE_*` bits after the close — read-only, as the CRT
    ///   names it to `CreateFileW`;
    /// * `TEMPORARY` — a new file made with `_O_TEMPORARY` (`"w+bD"`):
    ///   `_AFTER` is `ERR:2`, the close removed it
    ///   (`FILE_FLAG_DELETE_ON_CLOSE`);
    /// * `SHORT_LIVED` — a new file made with `_O_SHORT_LIVED` (`"wbT"`):
    ///   `_AFTER`, its attributes, `FILE_ATTRIBUTE_TEMPORARY` among them.
    ///
    /// `<key>_WIN32_DIR` and `<key>_NT_DIR` are the opens a CRT open of `sub`
    /// becomes — `CreateFileW` without `FILE_FLAG_BACKUP_SEMANTICS`, and
    /// `NtOpenFile` with `FILE_NON_DIRECTORY_FILE` (`FILE_READ_DATA`) — and
    /// `<key>_NT_DIR_ANY` an `NtOpenFile` that names neither kind.
    ///
    /// Each case's own key is `OK` or `ERR:errno=<e>,doserrno=<d>,lasterr=<l>`
    /// (the runtime's `errno` and `_doserrno` and the thread's last-error
    /// value right after the call). `<key>_MSVCRT_LOADED_AT_START` says
    /// whether msvcrt.dll was mapped before this function loaded anything.
    ///
    /// Each runtime's directory and file-management entries follow
    /// ([`crt_manage`], keyed the same way).
    fn crt(key: &str, dir: &str) {
        let dir = dir.trim_end_matches('\\');
        let one = format!(r"{dir}\one.txt");
        // Use the import so the linker keeps it (it is never called).
        std::hint::black_box(__lconv_init as unsafe extern "C" fn() -> i32);
        let msvcrt_w = to_wide("msvcrt.dll");
        // SAFETY: `msvcrt_w` is NUL-terminated.
        let loaded = !unsafe {
            windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(msvcrt_w.as_ptr())
        }
        .is_null();
        println!(
            "{key}_MSVCRT_LOADED_AT_START={}",
            if loaded { "yes" } else { "no" }
        );
        print_result(
            &format!("{key}_WIN32_INFO"),
            open(&one, GENERIC_READ, OPEN_EXISTING).and_then(|h| {
                let identity = identity_by_handle(h);
                // SAFETY: closes the handle opened above.
                unsafe { CloseHandle(h) };
                identity
            }),
        );
        // The opens a CRT open of the directory `sub` becomes: `CreateFileW`
        // without `FILE_FLAG_BACKUP_SEMANTICS`, which is `NtCreateFile` with
        // `FILE_NON_DIRECTORY_FILE` — refused for a directory
        // (`STATUS_FILE_IS_A_DIRECTORY`, `ERROR_ACCESS_DENIED`) — and, for
        // contrast, `NtOpenFile` saying neither.
        let sub = format!(r"{dir}\sub");
        print_result(
            &format!("{key}_WIN32_DIR"),
            open(&sub, GENERIC_READ, OPEN_EXISTING).map(|h| {
                // SAFETY: closes the handle opened above.
                unsafe { CloseHandle(h) };
                String::new()
            }),
        );
        print_nt(
            &format!("{key}_NT_DIR"),
            nt_open(&sub, MISSING_READ_ATTRIBUTES | 0x1, FILE_NON_DIRECTORY_FILE),
        );
        print_nt(
            &format!("{key}_NT_DIR_ANY"),
            nt_open(&sub, MISSING_READ_ATTRIBUTES, 0),
        );
        for (label, dll) in [("MSVCRT", "msvcrt.dll"), ("UCRT", "ucrtbase.dll")] {
            let crt = match Crt::load(dll) {
                Ok(crt) => crt,
                Err(missing) => {
                    println!("{key}_{label}=ERR:missing {missing}");
                    continue;
                }
            };
            for entry in CRT_ENTRIES {
                let k = |case: &str| format!("{key}_{label}_{entry}_{case}");
                let stream = entry.ends_with("FOPEN");
                let rb = CRT_O_RDONLY_BINARY;
                let create = CRT_O_WRONLY | CRT_O_CREAT | CRT_O_BINARY;
                let read_write = CRT_S_IREAD | CRT_S_IWRITE;
                // (case, path, oflag, pmode, stream mode if `fopen` has the case)
                let cases: [(&str, String, i32, i32, Option<&str>); 9] = [
                    ("READ", one.clone(), rb, 0, Some("rb")),
                    (
                        "NOINHERIT",
                        one.clone(),
                        rb | CRT_O_NOINHERIT,
                        0,
                        Some("rbN"),
                    ),
                    (
                        "CREAT_EXISTING",
                        one.clone(),
                        create,
                        read_write,
                        Some("ab"),
                    ),
                    (
                        "EXCL_EXISTING",
                        one.clone(),
                        create | CRT_O_EXCL,
                        read_write,
                        None,
                    ),
                    (
                        "MISSING_PATH",
                        format!(r"{dir}\missing\none.txt"),
                        rb,
                        0,
                        Some("rb"),
                    ),
                    ("DIR", format!(r"{dir}\sub"), rb, 0, Some("rb")),
                    (
                        "CREATE_RO",
                        format!(r"{dir}\ro-{label}-{entry}.txt"),
                        create | CRT_O_EXCL,
                        CRT_S_IREAD,
                        None,
                    ),
                    (
                        "TEMPORARY",
                        format!(r"{dir}\tmp-{label}-{entry}.txt"),
                        CRT_O_RDWR | CRT_O_CREAT | CRT_O_EXCL | CRT_O_BINARY | CRT_O_TEMPORARY,
                        read_write,
                        Some("w+bD"),
                    ),
                    (
                        "SHORT_LIVED",
                        format!(r"{dir}\sl-{label}-{entry}.txt"),
                        create | CRT_O_EXCL | CRT_O_SHORT_LIVED,
                        read_write,
                        Some("wbT"),
                    ),
                ];
                for (case, path, oflag, pmode, mode) in cases {
                    let mode = match (stream, mode) {
                        (true, Some(mode)) => mode,
                        (true, None) => continue,
                        (false, _) => "",
                    };
                    let (opened, last) = match crt_open(&crt, entry, &path, oflag, pmode, mode) {
                        Ok(done) => done,
                        Err(failure) => {
                            println!("{}=ERR:{failure}", k(case));
                            continue;
                        }
                    };
                    println!("{}=OK", k(case));
                    let h = crt_handle(&crt, &opened);
                    match case {
                        "READ" => {
                            print_result(&k("READ_INFO"), identity_by_handle(h));
                            print_result(&k("READ_INHERIT"), inherit_flag(h));
                        }
                        "NOINHERIT" => print_result(&k("NOINHERIT_INHERIT"), inherit_flag(h)),
                        "CREAT_EXISTING" => println!("{}=OK:{last}", k("CREAT_EXISTING_LASTERR")),
                        _ => {}
                    }
                    crt_close(&crt, opened);
                    // What is left of the file once it is closed: its
                    // attributes, or `ERR:2` when the close removed it.
                    if matches!(case, "CREATE_RO" | "TEMPORARY" | "SHORT_LIVED") {
                        print_result(
                            &k(&format!("{case}_AFTER")),
                            attributes(&path).map(|a| format!("{a:#x}")),
                        );
                    }
                }
            }
            crt_manage(key, label, dll, dir);
        }
    }

    // ─── crt: every C runtime directory and file-management entry ───────

    /// `_A_RDONLY`-free `pmode` bits for `_chmod` (`sys/stat.h`).
    const CRT_S_IREAD_WRITE: i32 = CRT_S_IREAD | CRT_S_IWRITE;
    /// `_access` modes (`io.h`): existence, write permission.
    const CRT_ACCESS_EXISTS: i32 = 0;
    const CRT_ACCESS_WRITE: i32 = 2;

    /// The shape of a C runtime directory or file-management entry point,
    /// whose path is narrow (`const char *`) or wide (`const wchar_t *`).
    /// Signatures:
    /// <https://learn.microsoft.com/cpp/c-runtime-library/reference/mkdir-wmkdir>,
    /// <https://learn.microsoft.com/cpp/c-runtime-library/reference/rmdir-wrmdir>,
    /// <https://learn.microsoft.com/cpp/c-runtime-library/reference/unlink-wunlink>,
    /// <https://learn.microsoft.com/cpp/c-runtime-library/reference/remove-wremove>,
    /// <https://learn.microsoft.com/cpp/c-runtime-library/reference/rename-wrename>,
    /// <https://learn.microsoft.com/cpp/c-runtime-library/reference/chmod-wchmod>,
    /// <https://learn.microsoft.com/cpp/c-runtime-library/reference/access-waccess>,
    /// <https://learn.microsoft.com/cpp/c-runtime-library/reference/stat-functions>.
    #[derive(Clone, Copy)]
    enum CrtFsKind {
        /// `int f(path)`: `_mkdir`, `_rmdir`, `_unlink`, `remove`.
        Path,
        /// `int f(path, path)`: `rename`.
        TwoPaths,
        /// `int f(path, int)`: `_chmod`, `_access`.
        PathInt,
        /// `int f(path, struct _stat32 *)`, whose `st_size` is a 32-bit
        /// `long` at offset 20.
        Stat32,
        /// `int f(path, struct __stat64 *)` or `struct _stat32i64 *`, laid
        /// out alike up to `st_size`, an `__int64` at offset 24.
        StatI64,
    }

    /// The management entries `crt` calls in each runtime, as
    /// `(probe name, export in msvcrt.dll, export in the UCRT, wide?, kind)`.
    /// The 32-bit `stat` is `_stat` / `_wstat` in msvcrt.dll and `_stat32` /
    /// `_wstat32` in the UCRT (whose `_stat` is an inline header function),
    /// and `_stati64` there `_stat32i64`.
    const CRT_FS_ENTRIES: [(&str, &str, &str, bool, CrtFsKind); 20] = [
        ("MKDIR", "_mkdir", "_mkdir", false, CrtFsKind::Path),
        ("WMKDIR", "_wmkdir", "_wmkdir", true, CrtFsKind::Path),
        ("RMDIR", "_rmdir", "_rmdir", false, CrtFsKind::Path),
        ("WRMDIR", "_wrmdir", "_wrmdir", true, CrtFsKind::Path),
        ("UNLINK", "_unlink", "_unlink", false, CrtFsKind::Path),
        ("WUNLINK", "_wunlink", "_wunlink", true, CrtFsKind::Path),
        ("REMOVE", "remove", "remove", false, CrtFsKind::Path),
        ("WREMOVE", "_wremove", "_wremove", true, CrtFsKind::Path),
        ("RENAME", "rename", "rename", false, CrtFsKind::TwoPaths),
        ("WRENAME", "_wrename", "_wrename", true, CrtFsKind::TwoPaths),
        ("CHMOD", "_chmod", "_chmod", false, CrtFsKind::PathInt),
        ("WCHMOD", "_wchmod", "_wchmod", true, CrtFsKind::PathInt),
        ("ACCESS", "_access", "_access", false, CrtFsKind::PathInt),
        ("WACCESS", "_waccess", "_waccess", true, CrtFsKind::PathInt),
        ("STAT32", "_stat", "_stat32", false, CrtFsKind::Stat32),
        ("WSTAT32", "_wstat", "_wstat32", true, CrtFsKind::Stat32),
        ("STAT64", "_stat64", "_stat64", false, CrtFsKind::StatI64),
        ("WSTAT64", "_wstat64", "_wstat64", true, CrtFsKind::StatI64),
        (
            "STATI64",
            "_stati64",
            "_stat32i64",
            false,
            CrtFsKind::StatI64,
        ),
        (
            "WSTATI64",
            "_wstati64",
            "_wstat32i64",
            true,
            CrtFsKind::StatI64,
        ),
    ];

    /// The fixture every management entry works on, in a directory of its
    /// own: `(name, directory?, content, attributes)`.
    const CRT_FS_FIXTURE: [(&str, bool, &str, u32); 7] = [
        ("file.txt", false, "FILE", 0),
        ("ro.txt", false, "RO", 0x1),
        ("a.txt", false, "A", 0),
        ("b.txt", false, "BB", 0),
        ("d", true, "", 0),
        ("full", true, "", 0),
        (r"full\x.txt", false, "X", 0),
    ];

    /// Every name a management entry may leave in its directory, reported
    /// after its cases (`_FINAL_<NAME>`).
    const CRT_FS_FINAL: [&str; 11] = [
        "file.txt",
        "ro.txt",
        "a.txt",
        "b.txt",
        "d",
        "full",
        r"full\x.txt",
        "new",
        "moved.txt",
        "d2",
        "b-moved.txt",
    ];

    /// Make the fixture of [`CRT_FS_FIXTURE`] in `dir` through the Win32 API.
    fn crt_fs_seed(dir: &str) -> Result<(), String> {
        let make_dir = |path: &str| {
            let wide = to_wide(path);
            // SAFETY: `wide` is NUL-terminated.
            if unsafe { CreateDirectoryW(wide.as_ptr(), std::ptr::null()) } == 0 {
                Err(format!("CreateDirectoryW {path}: {}", last_error()))
            } else {
                Ok(())
            }
        };
        make_dir(dir)?;
        for (name, is_dir, content, attrs) in CRT_FS_FIXTURE {
            let path = format!(r"{dir}\{name}");
            if is_dir {
                make_dir(&path)?;
            } else {
                write_file(&path, content.as_bytes()).map_err(|e| format!("write {path}: {e}"))?;
            }
            if attrs != 0 {
                let wide = to_wide(&path);
                // SAFETY: `wide` is NUL-terminated.
                if unsafe {
                    windows_sys::Win32::Storage::FileSystem::SetFileAttributesW(
                        wide.as_ptr(),
                        attrs,
                    )
                } == 0
                {
                    return Err(format!("SetFileAttributesW {path}: {}", last_error()));
                }
            }
        }
        Ok(())
    }

    /// `crt` for the directory and file-management entries of the runtime
    /// `dll` (`label`), keyed `<key>_<label>_<ENTRY>_<CASE>`: each entry of
    /// [`CRT_FS_ENTRIES`] works on a fresh [`CRT_FS_FIXTURE`] in
    /// `<dir>\m-<label>-<ENTRY>` (`<key>_<label>_<ENTRY>_SEED` when making it
    /// fails). A case's own key is `OK:lasterr=<l>` — the thread's
    /// last-error value the success leaves; a `stat` adds the structure's
    /// `st_mode`, `st_nlink` and `st_size` — or
    /// `ERR:errno=<e>,doserrno=<d>,lasterr=<l>`. After an entry's cases,
    /// `_FINAL_<NAME>` is every [`CRT_FS_FINAL`] name's `GetFileAttributesW`
    /// (`ERR:2` when it is gone) and `_LIST` the directory's listing — what
    /// the entry did, as the file system reports it.
    ///
    /// The cases (`E` the entry's directory):
    /// * `mkdir`: `NEW` (`E\new`), `EXISTS` (`E\d`), `FILE` (`E\file.txt`),
    ///   `MISSING_PARENT` (`E\missing\x`);
    /// * `rmdir`: `EMPTY` (`E\d`), `NONEMPTY` (`E\full`), `FILE`, `MISSING`,
    ///   `MISSING_PARENT`;
    /// * `unlink`, `remove`: `FILE`, `RO` (read-only `E\ro.txt`), `DIR`
    ///   (`E\d`), `MISSING`, `MISSING_PARENT`;
    /// * `rename`: `ONTO_EXISTING` (`a.txt` → `b.txt`), `FILE` (`a.txt` →
    ///   `moved.txt`), `DIR` (`d` → `d2`), `MISSING`, `TO_MISSING_PARENT`
    ///   (`b.txt` → `missing\b.txt`), `RO` (the read-only `ro.txt` →
    ///   `b-moved.txt`);
    /// * `chmod`: `RO` (`file.txt` to `_S_IREAD`), `RW` (`ro.txt` to
    ///   `_S_IREAD | _S_IWRITE`), `DIR` (`d` to `_S_IREAD`), `MISSING`;
    /// * `access`: `FILE` and `FILE_W` (`file.txt`, modes 0 and 2), `RO_W`
    ///   (`ro.txt`, mode 2), `DIR_W` (`d`, mode 2), `MISSING`,
    ///   `MISSING_PARENT`;
    /// * `stat`: `FILE`, `RO`, `DIR`, `DIR_SLASH` (`E\d\`), `MISSING`,
    ///   `MISSING_PARENT`.
    fn crt_manage(key: &str, label: &str, dll: &str, dir: &str) {
        use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
        let wide_dll = to_wide(dll);
        // SAFETY: `wide_dll` is NUL-terminated.
        let module = unsafe { LoadLibraryW(wide_dll.as_ptr()) };
        if module.is_null() {
            println!("{key}_{label}_FS=ERR:LoadLibraryW:{}", last_error());
            return;
        }
        // SAFETY: the runtime's own thread-local error slots, as `Crt` reads
        // them.
        let (errno_fn, doserrno_fn) = unsafe {
            let errno = GetProcAddress(module, c"_errno".as_ptr().cast());
            let doserrno = GetProcAddress(module, c"__doserrno".as_ptr().cast());
            match (errno, doserrno) {
                (Some(e), Some(d)) => (
                    crt_entry_as::<unsafe extern "C" fn() -> *mut i32>(e),
                    crt_entry_as::<unsafe extern "C" fn() -> *mut u32>(d),
                ),
                _ => {
                    println!("{key}_{label}_FS=ERR:missing _errno");
                    return;
                }
            }
        };
        for (entry, msvcrt_name, ucrt_name, wide, kind) in CRT_FS_ENTRIES {
            let k = |case: &str| format!("{key}_{label}_{entry}_{case}");
            let export = if label == "MSVCRT" {
                msvcrt_name
            } else {
                ucrt_name
            };
            let export_z = format!("{export}\0");
            // SAFETY: `export_z` is NUL-terminated.
            let Some(proc) = (unsafe { GetProcAddress(module, export_z.as_ptr()) }) else {
                println!("{}=ERR:missing {export}", k("FS"));
                continue;
            };
            let e = format!(r"{dir}\m-{label}-{entry}");
            if let Err(why) = crt_fs_seed(&e) {
                println!("{}=ERR:{why}", k("SEED"));
                continue;
            }
            let p = |name: &str| format!(r"{e}\{name}");
            let family = entry.trim_start_matches('W');
            // (case, path, second path, int argument)
            let cases: Vec<(&str, String, String, i32)> = match family {
                "MKDIR" => vec![
                    ("NEW", p("new"), String::new(), 0),
                    ("EXISTS", p("d"), String::new(), 0),
                    ("FILE", p("file.txt"), String::new(), 0),
                    ("MISSING_PARENT", p(r"missing\x"), String::new(), 0),
                ],
                "RMDIR" => vec![
                    ("EMPTY", p("d"), String::new(), 0),
                    ("NONEMPTY", p("full"), String::new(), 0),
                    ("FILE", p("file.txt"), String::new(), 0),
                    ("MISSING", p("nope"), String::new(), 0),
                    ("MISSING_PARENT", p(r"missing\x"), String::new(), 0),
                ],
                "UNLINK" | "REMOVE" => vec![
                    ("FILE", p("file.txt"), String::new(), 0),
                    ("RO", p("ro.txt"), String::new(), 0),
                    ("DIR", p("d"), String::new(), 0),
                    ("MISSING", p("nope"), String::new(), 0),
                    ("MISSING_PARENT", p(r"missing\x"), String::new(), 0),
                ],
                "RENAME" => vec![
                    ("ONTO_EXISTING", p("a.txt"), p("b.txt"), 0),
                    ("FILE", p("a.txt"), p("moved.txt"), 0),
                    ("DIR", p("d"), p("d2"), 0),
                    ("MISSING", p("nope"), p("nope2"), 0),
                    ("TO_MISSING_PARENT", p("b.txt"), p(r"missing\b.txt"), 0),
                    ("RO", p("ro.txt"), p("b-moved.txt"), 0),
                ],
                "CHMOD" => vec![
                    ("RO", p("file.txt"), String::new(), CRT_S_IREAD),
                    ("RW", p("ro.txt"), String::new(), CRT_S_IREAD_WRITE),
                    ("DIR", p("d"), String::new(), CRT_S_IREAD),
                    ("MISSING", p("nope"), String::new(), CRT_S_IREAD),
                ],
                "ACCESS" => vec![
                    ("FILE", p("file.txt"), String::new(), CRT_ACCESS_EXISTS),
                    ("FILE_W", p("file.txt"), String::new(), CRT_ACCESS_WRITE),
                    ("RO_W", p("ro.txt"), String::new(), CRT_ACCESS_WRITE),
                    ("DIR_W", p("d"), String::new(), CRT_ACCESS_WRITE),
                    ("MISSING", p("nope"), String::new(), CRT_ACCESS_EXISTS),
                    (
                        "MISSING_PARENT",
                        p(r"missing\x"),
                        String::new(),
                        CRT_ACCESS_EXISTS,
                    ),
                ],
                _ => vec![
                    ("FILE", p("file.txt"), String::new(), 0),
                    ("RO", p("ro.txt"), String::new(), 0),
                    ("DIR", p("d"), String::new(), 0),
                    ("DIR_SLASH", format!(r"{e}\d\"), String::new(), 0),
                    ("MISSING", p("nope"), String::new(), 0),
                    ("MISSING_PARENT", p(r"missing\x"), String::new(), 0),
                ],
            };
            for (case, path, other, int_arg) in cases {
                println!(
                    "{}={}",
                    k(case),
                    crt_fs_call(
                        kind,
                        proc,
                        wide,
                        &path,
                        &other,
                        int_arg,
                        errno_fn,
                        doserrno_fn
                    )
                );
            }
            for name in CRT_FS_FINAL {
                // A key is `[A-Z0-9_]` (`drive_alias_results`).
                let suffix: String = name
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() {
                            c.to_ascii_uppercase()
                        } else {
                            '_'
                        }
                    })
                    .collect();
                print_result(
                    &k(&format!("FINAL_{suffix}")),
                    attributes(&p(name)).map(|a| format!("{a:#x}")),
                );
            }
            print_result(&k("LIST"), list(&e).map(|names| names.join("|")));
        }
    }

    /// What a `stat` entry fills: room for a `__stat64` (56 bytes) or a
    /// `_stat32` (36), aligned as the former.
    #[repr(C, align(8))]
    struct CrtStatBuffer([u8; 64]);

    /// Call the management entry `proc` (of `kind`, with a narrow or `wide`
    /// path) on `path` (and `other`, `int_arg` where it takes them), with
    /// `errno`, `_doserrno` and the last-error value cleared first; what
    /// [`crt_manage`] reports.
    #[allow(clippy::too_many_arguments)]
    fn crt_fs_call(
        kind: CrtFsKind,
        proc: unsafe extern "system" fn() -> isize,
        wide: bool,
        path: &str,
        other: &str,
        int_arg: i32,
        errno_fn: unsafe extern "C" fn() -> *mut i32,
        doserrno_fn: unsafe extern "C" fn() -> *mut u32,
    ) -> String {
        type Ptr = *const core::ffi::c_void;
        let narrow = format!("{path}\0");
        let narrow_other = format!("{other}\0");
        let wide_path = to_wide(path);
        let wide_other = to_wide(other);
        let (p1, p2): (Ptr, Ptr) = if wide {
            (wide_path.as_ptr().cast(), wide_other.as_ptr().cast())
        } else {
            (narrow.as_ptr().cast(), narrow_other.as_ptr().cast())
        };
        let mut stat = CrtStatBuffer([0; 64]);
        // SAFETY: the runtime's own thread-local error slots.
        unsafe {
            *errno_fn() = 0;
            *doserrno_fn() = 0;
            SetLastError(0);
        }
        // SAFETY: `proc` is the export of the signature its kind names
        // (`CRT_FS_ENTRIES`); every string is NUL-terminated and outlives
        // the call, and `stat` is large enough for either structure.
        let rc = unsafe {
            match kind {
                CrtFsKind::Path => crt_entry_as::<unsafe extern "C" fn(Ptr) -> i32>(proc)(p1),
                CrtFsKind::TwoPaths => {
                    crt_entry_as::<unsafe extern "C" fn(Ptr, Ptr) -> i32>(proc)(p1, p2)
                }
                CrtFsKind::PathInt => {
                    crt_entry_as::<unsafe extern "C" fn(Ptr, i32) -> i32>(proc)(p1, int_arg)
                }
                CrtFsKind::Stat32 | CrtFsKind::StatI64 => crt_entry_as::<
                    unsafe extern "C" fn(Ptr, *mut CrtStatBuffer) -> i32,
                >(proc)(p1, &mut stat),
            }
        };
        let last = last_error();
        if rc != 0 {
            // SAFETY: the runtime's own thread-local error slots.
            let (errno, doserrno) = unsafe { (*errno_fn(), *doserrno_fn()) };
            return format!("ERR:errno={errno},doserrno={doserrno},lasterr={last}");
        }
        let bytes = &stat.0;
        let size = match kind {
            CrtFsKind::Stat32 => i64::from(i32::from_le_bytes([
                bytes[20], bytes[21], bytes[22], bytes[23],
            ])),
            CrtFsKind::StatI64 => {
                let mut size = [0u8; 8];
                size.copy_from_slice(&bytes[24..32]);
                i64::from_le_bytes(size)
            }
            _ => return format!("OK:lasterr={last}"),
        };
        // `st_mode` (`unsigned short`) at 6, `st_nlink` (`short`) at 8.
        let mode = u16::from_le_bytes([bytes[6], bytes[7]]);
        let nlink = i16::from_le_bytes([bytes[8], bytes[9]]);
        format!("OK:lasterr={last},mode={mode:#o},nlink={nlink},size={size}")
    }

    // ─── create2: what CreateFile2's extended parameters ask for ────────

    const FILE_ATTRIBUTE_READONLY_: u32 = 0x1;
    const FILE_ATTRIBUTE_HIDDEN_: u32 = 0x2;
    const FILE_ATTRIBUTE_SYSTEM_: u32 = 0x4;
    const FILE_ATTRIBUTE_TEMPORARY_: u32 = 0x100;
    const FILE_ATTRIBUTE_NOT_CONTENT_INDEXED_: u32 = 0x2000;
    const FILE_FLAG_WRITE_THROUGH_: u32 = 0x8000_0000;
    /// `SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION`
    /// (`dwSecurityQosFlags`, `CreateFileW`'s `dwFlagsAndAttributes`).
    const SECURITY_SQOS_IDENTIFICATION: u32 = 0x0010_0000 | (1 << 16);

    /// One [`create2`] case: the open it makes of the file `name`.
    #[derive(Clone, Copy)]
    struct Create2Case {
        case: &'static str,
        name: &'static str,
        access: u32,
        disposition: u32,
        /// `CreateFileW`'s `dwFlagsAndAttributes`, which [`create2_open`]
        /// splits into `CreateFile2`'s three fields.
        flags: u32,
        /// An inheritable `SECURITY_ATTRIBUTES`.
        inherit: bool,
        /// `hTemplateFile`.
        template: HANDLE,
        /// `dwSize`, when it is not the structure's own.
        size: Option<u32>,
    }

    /// How [`create2`] opens: through `CreateFileW` (`W`), whose
    /// `dwFlagsAndAttributes` carries attributes, flags and quality-of-service
    /// bits together, or through `CreateFile2` (`F2`), whose
    /// `CREATEFILE2_EXTENDED_PARAMETERS` carries them in `dwFileAttributes`,
    /// `dwFileFlags` and `dwSecurityQosFlags`
    /// (<https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-createfile2>,
    /// <https://learn.microsoft.com/windows/win32/api/fileapi/ns-fileapi-createfile2_extended_parameters>).
    fn create2_open(api: &str, path: &str, c: &Create2Case) -> Result<HANDLE, u32> {
        let Create2Case {
            access,
            disposition,
            flags: flags_and_attributes,
            inherit,
            template,
            size,
            ..
        } = *c;
        use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
        use windows_sys::Win32::Storage::FileSystem::{
            CREATEFILE2_EXTENDED_PARAMETERS, CreateFile2,
        };
        let wide = to_wide(path);
        let mut security = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: 1,
        };
        let security_ptr: *mut SECURITY_ATTRIBUTES = if inherit {
            &mut security
        } else {
            std::ptr::null_mut()
        };
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        // SAFETY: sets the calling thread's last-error value.
        unsafe { SetLastError(UNTOUCHED) };
        // SAFETY: `wide` is NUL-terminated; every pointer is live for the
        // call.
        let h = unsafe {
            if api == "W" {
                CreateFileW(
                    wide.as_ptr(),
                    access,
                    share,
                    security_ptr,
                    disposition,
                    flags_and_attributes,
                    template,
                )
            } else {
                // Room past the structure, so a `dwSize` larger than it
                // names memory the call may read.
                #[repr(C)]
                struct Padded {
                    params: CREATEFILE2_EXTENDED_PARAMETERS,
                    tail: [u64; 4],
                }
                let padded = Padded {
                    params: CREATEFILE2_EXTENDED_PARAMETERS {
                        dwSize: size.unwrap_or(
                            std::mem::size_of::<CREATEFILE2_EXTENDED_PARAMETERS>() as u32,
                        ),
                        dwFileAttributes: flags_and_attributes & 0xFFFF,
                        dwFileFlags: flags_and_attributes & 0xFFF0_0000,
                        dwSecurityQosFlags: flags_and_attributes & 0x000F_0000,
                        lpSecurityAttributes: security_ptr,
                        hTemplateFile: template,
                    },
                    tail: [0; 4],
                };
                CreateFile2(wide.as_ptr(), access, share, disposition, &padded.params)
            }
        };
        if h == INVALID_HANDLE_VALUE {
            Err(last_error())
        } else {
            Ok(h)
        }
    }

    /// `create2 <key> <dir>` — does a `CreateFile2` open of a workspace object
    /// do everything its `CREATEFILE2_EXTENDED_PARAMETERS` ask, as the same
    /// `CreateFileW` open does and as both do outside the sandbox
    /// (`Local-Sandboxing-on-Windows.md` § 1.2, "File attributes")? For
    /// `W` (`CreateFileW`) and `F2` (`CreateFile2`), keyed
    /// `<key>_<API>_<CASE>`, on objects the probe makes in `<dir>`:
    ///
    /// * `NEW_RO`, `NEW_HS`, `NEW_TEMP`, `NEW_NCI` — a new file created
    ///   read-only, hidden and system, temporary, not content-indexed;
    /// * `OVER_HIDDEN` — `CREATE_ALWAYS` over a hidden file without naming it
    ///   hidden (NTFS refuses it), `OVER_HIDDEN_NAMED` naming it;
    /// * `MERGE` — `CREATE_ALWAYS` with `FILE_ATTRIBUTE_TEMPORARY` over a
    ///   not-content-indexed file, `TRUNC_MERGE` the same with
    ///   `TRUNCATE_EXISTING`;
    /// * `DELETE_ON_CLOSE` — a new file with `FILE_FLAG_DELETE_ON_CLOSE`;
    /// * `FLAGS` — a new file with `FILE_FLAG_WRITE_THROUGH` and the
    ///   `SECURITY_SQOS_PRESENT` quality-of-service bits (which change
    ///   nothing a file reports);
    /// * `DIR` / `DIR_BACKUP` — the directory `d`, without and with
    ///   `FILE_FLAG_BACKUP_SEMANTICS`;
    /// * `INHERIT` — an existing file with an inheritable
    ///   `SECURITY_ATTRIBUTES`: `_INHERIT`, the handle's inherit flag;
    /// * `TEMPLATE` — a new file with `hTemplateFile` a handle on a hidden,
    ///   read-only file and no attributes of its own: a new file takes the
    ///   template's attributes;
    /// * `SIZE0` (`F2` only) — `dwSize` 0, `SIZE_SHORT` 12 (up to
    ///   `dwFileFlags`), `SIZE_LONG` 8 bytes more than the structure's.
    ///
    /// A case's own key is `OK:<last error>` or `ERR:<code>`; `_AFTER` is the
    /// object's attributes once the handle is closed (`ERR:2` when the close
    /// removed it).
    fn create2(key: &str, dir: &str) {
        let dir = dir.trim_end_matches('\\');
        let rw = GENERIC_READ | GENERIC_WRITE;
        for api in ["W", "F2"] {
            let p = |name: &str| format!(r"{dir}\{api}-{name}");
            let k = |case: &str| format!("{key}_{api}_{case}");
            // The objects the cases open: hidden, not content-indexed and
            // template files, and a directory.
            let seed = (|| -> Result<(), String> {
                for (name, attrs) in [
                    ("hidden.txt", FILE_ATTRIBUTE_HIDDEN_),
                    ("hidden-named.txt", FILE_ATTRIBUTE_HIDDEN_),
                    ("nci.txt", FILE_ATTRIBUTE_NOT_CONTENT_INDEXED_),
                    ("nci-trunc.txt", FILE_ATTRIBUTE_NOT_CONTENT_INDEXED_),
                    ("plain.txt", 0),
                    (
                        "template.txt",
                        FILE_ATTRIBUTE_HIDDEN_ | FILE_ATTRIBUTE_READONLY_,
                    ),
                ] {
                    let path = p(name);
                    write_file(&path, b"OLD").map_err(|e| format!("write {path}: {e}"))?;
                    if attrs != 0 {
                        let wide = to_wide(&path);
                        // SAFETY: `wide` is NUL-terminated.
                        if unsafe {
                            windows_sys::Win32::Storage::FileSystem::SetFileAttributesW(
                                wide.as_ptr(),
                                attrs,
                            )
                        } == 0
                        {
                            return Err(format!("SetFileAttributesW {path}: {}", last_error()));
                        }
                    }
                }
                let d = to_wide(&p("d"));
                // SAFETY: `d` is NUL-terminated.
                if unsafe { CreateDirectoryW(d.as_ptr(), std::ptr::null()) } == 0 {
                    return Err(format!("CreateDirectoryW: {}", last_error()));
                }
                Ok(())
            })();
            if let Err(why) = seed {
                println!("{}=ERR:{why}", k("SEED"));
                continue;
            }
            let template = open(&p("template.txt"), GENERIC_READ, OPEN_EXISTING);
            let template_handle = *template.as_ref().unwrap_or(&std::ptr::null_mut());
            let null = std::ptr::null_mut();
            let case = |case, name, access, disposition, flags| Create2Case {
                case,
                name,
                access,
                disposition,
                flags,
                inherit: false,
                template: null,
                size: None,
            };
            let mut cases = vec![
                case(
                    "NEW_RO",
                    "new-ro.txt",
                    rw,
                    CREATE_NEW,
                    FILE_ATTRIBUTE_READONLY_,
                ),
                case(
                    "NEW_HS",
                    "new-hs.txt",
                    rw,
                    CREATE_NEW,
                    FILE_ATTRIBUTE_HIDDEN_ | FILE_ATTRIBUTE_SYSTEM_,
                ),
                case(
                    "NEW_TEMP",
                    "new-temp.txt",
                    rw,
                    CREATE_NEW,
                    FILE_ATTRIBUTE_TEMPORARY_,
                ),
                case(
                    "NEW_NCI",
                    "new-nci.txt",
                    rw,
                    CREATE_NEW,
                    FILE_ATTRIBUTE_NOT_CONTENT_INDEXED_,
                ),
                case(
                    "OVER_HIDDEN",
                    "hidden.txt",
                    rw,
                    CREATE_ALWAYS,
                    FILE_ATTRIBUTE_NORMAL,
                ),
                case(
                    "OVER_HIDDEN_NAMED",
                    "hidden-named.txt",
                    rw,
                    CREATE_ALWAYS,
                    FILE_ATTRIBUTE_HIDDEN_,
                ),
                case(
                    "MERGE",
                    "nci.txt",
                    rw,
                    CREATE_ALWAYS,
                    FILE_ATTRIBUTE_TEMPORARY_,
                ),
                case(
                    "TRUNC_MERGE",
                    "nci-trunc.txt",
                    rw,
                    TRUNCATE_EXISTING,
                    FILE_ATTRIBUTE_TEMPORARY_,
                ),
                case(
                    "DELETE_ON_CLOSE",
                    "doc.txt",
                    rw | DELETE_,
                    CREATE_NEW,
                    FILE_FLAG_DELETE_ON_CLOSE_,
                ),
                case(
                    "FLAGS",
                    "flags.txt",
                    rw,
                    CREATE_NEW,
                    FILE_FLAG_WRITE_THROUGH_ | SECURITY_SQOS_IDENTIFICATION,
                ),
                case("DIR", "d", GENERIC_READ, OPEN_EXISTING, 0),
                case(
                    "DIR_BACKUP",
                    "d",
                    GENERIC_READ,
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS_,
                ),
                Create2Case {
                    inherit: true,
                    ..case("INHERIT", "plain.txt", GENERIC_READ, OPEN_EXISTING, 0)
                },
                Create2Case {
                    template: template_handle,
                    ..case("TEMPLATE", "from-template.txt", rw, CREATE_NEW, 0)
                },
            ];
            if api == "F2" {
                // `dwSize` 0, 12 (up to `dwFileFlags`) and 8 bytes past the structure.
                let own = std::mem::size_of::<
                    windows_sys::Win32::Storage::FileSystem::CREATEFILE2_EXTENDED_PARAMETERS,
                >() as u32;
                for (name, file, size) in [
                    ("SIZE0", "size0.txt", 0),
                    ("SIZE_SHORT", "size12.txt", 12),
                    ("SIZE_LONG", "size-long.txt", own + 8),
                ] {
                    cases.push(Create2Case {
                        size: Some(size),
                        ..case(name, file, rw, CREATE_NEW, FILE_ATTRIBUTE_HIDDEN_)
                    });
                }
            }
            if let Err(code) = template {
                println!("{}=ERR:{code}", k("TEMPLATE_OPEN"));
            }
            for c in cases {
                let case = c.case;
                let path = p(c.name);
                match create2_open(api, &path, &c) {
                    Ok(h) => {
                        println!("{}=OK:{}", k(case), last_error());
                        if case == "INHERIT" {
                            print_result(&k("INHERIT_INHERIT"), inherit_flag(h));
                        }
                        // SAFETY: closes the handle opened above.
                        unsafe { CloseHandle(h) };
                    }
                    Err(code) => println!("{}=ERR:{code}", k(case)),
                }
                print_result(
                    &k(&format!("{case}_AFTER")),
                    attributes(&path).map(|a| format!("{a:#x}")),
                );
            }
            if let Ok(h) = template {
                // SAFETY: closes the template handle opened above.
                unsafe { CloseHandle(h) };
            }
        }
    }

    // ─── by-name: GetFileInformationByName / NtQueryInformationByName ─────

    /// The `FILE_INFO_BY_NAME_CLASS` values of `GetFileInformationByName`
    /// (`winbase.h`) and the `FILE_INFORMATION_CLASS` each is the
    /// `NtQueryInformationByName` of (kernelbase maps them so on Windows 11
    /// 26200): `FileStatByNameInfo` → `FileStatInformation` (68),
    /// `FileStatLxByNameInfo` → `FileStatLxInformation` (70),
    /// `FileCaseSensitiveByNameInfo` → `FileCaseSensitiveInformation` (71),
    /// `FileStatBasicByNameInfo` → `FileStatBasicInformation` (77); with the
    /// reply size of each.
    const BY_NAME_CLASSES: [(&str, u32, u32, usize); 4] = [
        ("STAT", 0, 68, 72),
        ("STATLX", 1, 70, 96),
        ("CASE", 2, 71, 4),
        ("BASIC", 3, 77, 104),
    ];

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryInformationByName(
            object_attributes: *mut ObjectAttributes,
            io_status_block: *mut IoStatusBlock,
            file_information: *mut core::ffi::c_void,
            length: u32,
            file_information_class: u32,
        ) -> i32;
    }

    /// `kernelbase!GetFileInformationByName`, looked up at run time as
    /// CPython does: it exists from Windows 11 24H2 / Server 2025 on.
    type GetFileInformationByNameFn =
        unsafe extern "system" fn(*const u16, u32, *mut core::ffi::c_void, u32) -> i32;

    fn get_file_information_by_name() -> Option<GetFileInformationByNameFn> {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        let module = to_wide("kernelbase.dll");
        // SAFETY: `module` is NUL-terminated; kernelbase is always loaded.
        let handle = unsafe { GetModuleHandleW(module.as_ptr()) };
        if handle.is_null() {
            return None;
        }
        // SAFETY: a NUL-terminated export name of a loaded module.
        let proc = unsafe { GetProcAddress(handle, c"GetFileInformationByName".as_ptr().cast()) }?;
        // SAFETY: the export has this signature (`winbase.h`).
        Some(unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, GetFileInformationByNameFn>(
                proc,
            )
        })
    }

    /// The fields of a `class` reply, `name=value` joined with `,`: every
    /// field the layout has (`winnt.h` `FILE_STAT_INFORMATION`,
    /// `FILE_STAT_LX_INFORMATION`, `FILE_CASE_SENSITIVE_INFORMATION`,
    /// `FILE_STAT_BASIC_INFORMATION`), in hex.
    fn by_name_fields(class: u32, b: &[u8]) -> String {
        let mut out: Vec<String> = Vec::new();
        if class == 71 {
            out.push(format!("flags={:x}", u32_at(b, 0)));
            return out.join(",");
        }
        for (name, at) in [
            ("id", 0),
            ("ctime", 8),
            ("atime", 16),
            ("wtime", 24),
            ("chtime", 32),
            ("alloc", 40),
            ("eof", 48),
        ] {
            out.push(format!("{name}={:x}", u64_at(b, at)));
        }
        for (name, at) in [("attr", 56), ("tag", 60), ("links", 64)] {
            out.push(format!("{name}={:x}", u32_at(b, at)));
        }
        match class {
            68 | 70 => out.push(format!("access={:x}", u32_at(b, 68))),
            _ => {
                for (name, at) in [("devtype", 68), ("devchars", 72), ("reserved", 76)] {
                    out.push(format!("{name}={:x}", u32_at(b, at)));
                }
                out.push(format!("serial={:x}", u64_at(b, 80)));
                out.push(format!(
                    "id128={:016x}{:016x}",
                    u64_at(b, 96),
                    u64_at(b, 88)
                ));
            }
        }
        if class == 70 {
            for (name, at) in [
                ("lxflags", 72),
                ("lxuid", 76),
                ("lxgid", 80),
                ("lxmode", 84),
                ("lxmajor", 88),
                ("lxminor", 92),
            ] {
                out.push(format!("{name}={:x}", u32_at(b, at)));
            }
        }
        out.join(",")
    }

    /// `NtQueryInformationByName(\??\<path>, class)` into a `length`-byte
    /// buffer: `OK:<fields>/<IoStatusBlock.Information>`, or
    /// `ERR:<NTSTATUS>`.
    fn nt_by_name(path: &str, class: u32, length: usize) -> String {
        let mut buf = vec![0xCDu8; length.max(1)];
        let mut iosb = IoStatusBlock {
            status: 0,
            information: 0,
        };
        let result = nt_call(path, |object| {
            // SAFETY: every pointer is live for the call; `buf` is writable
            // for `length` bytes.
            unsafe {
                NtQueryInformationByName(
                    object,
                    &mut iosb,
                    buf.as_mut_ptr().cast(),
                    length as u32,
                    class,
                )
            }
        });
        match result {
            Ok(()) => format!(
                "OK:{}/{}",
                by_name_fields(class, &buf[..length]),
                iosb.information
            ),
            Err(status) => format!("ERR:{status}"),
        }
    }

    /// `GetFileInformationByName(path, by_name_class)` into a `length`-byte
    /// buffer: `OK:<fields>` (of `class`'s layout) or `ERR:<last error>`.
    fn win32_by_name(
        f: GetFileInformationByNameFn,
        path: &str,
        by_name_class: u32,
        class: u32,
        length: usize,
    ) -> String {
        let wide = to_wide(path);
        let mut buf = vec![0xCDu8; length.max(1)];
        // SAFETY: `wide` is NUL-terminated, `buf` writable for `length`.
        let ok = unsafe {
            f(
                wide.as_ptr(),
                by_name_class,
                buf.as_mut_ptr().cast(),
                length as u32,
            )
        };
        if ok == 0 {
            format!("ERR:{}", last_error())
        } else {
            format!("OK:{}", by_name_fields(class, &buf[..length]))
        }
    }

    /// `NtQueryInformationFile(class)` on `h`: `OK:<fields>/<information>`
    /// or `ERR:<NTSTATUS>`.
    fn handle_by_class(h: HANDLE, class: u32, length: usize) -> String {
        let mut buf = vec![0xCDu8; length];
        let mut iosb = IoStatusBlock {
            status: 0,
            information: 0,
        };
        // SAFETY: `buf` is writable for `length` bytes, `iosb` for the call.
        let status = unsafe {
            NtQueryInformationFile(h, &mut iosb, buf.as_mut_ptr().cast(), length as u32, class)
        };
        if status < 0 {
            format!("ERR:{:#010x}", status as u32)
        } else {
            format!("OK:{}/{}", by_name_fields(class, &buf), iosb.information)
        }
    }

    /// `NtQueryInformationFile` of the identity classes on `h`:
    /// `FileInternalInformation` (6) — `OK:index=<hex>/<information>` — or
    /// `FileIdInformation` (59) — `OK:serial=<hex>,id128=<hex>/<information>`,
    /// the 128-bit id high half first as `by_name_fields` prints it — or
    /// `ERR:<NTSTATUS>`
    /// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_id_information>).
    fn handle_identity_class(h: HANDLE, class: u32) -> String {
        let length = if class == 59 { 24 } else { 8 };
        let mut buf = vec![0xCDu8; length];
        let mut iosb = IoStatusBlock {
            status: 0,
            information: 0,
        };
        // SAFETY: `buf` is writable for `length` bytes, `iosb` for the call.
        let status = unsafe {
            NtQueryInformationFile(h, &mut iosb, buf.as_mut_ptr().cast(), length as u32, class)
        };
        if status < 0 {
            format!("ERR:{:#010x}", status as u32)
        } else if class == 59 {
            format!(
                "OK:serial={:x},id128={:016x}{:016x}/{}",
                u64_at(&buf, 0),
                u64_at(&buf, 16),
                u64_at(&buf, 8),
                iosb.information
            )
        } else {
            format!("OK:index={:x}/{}", u64_at(&buf, 0), iosb.information)
        }
    }

    /// `FILE_OPEN_REPARSE_POINT` (`NtOpenFile` `OpenOptions`).
    const FILE_OPEN_REPARSE_POINT_OPTION: u32 = 0x0020_0000;
    /// `FILE_READ_EA`: what `FileStatLxInformation` needs besides
    /// `FILE_READ_ATTRIBUTES` (the host refuses it `STATUS_ACCESS_DENIED`
    /// on a handle without it).
    const FILE_READ_EA_ACCESS: u32 = 0x8;

    /// Open `path` itself (a link as the link, a directory too) for
    /// `FILE_READ_ATTRIBUTES` — what a query on a handle needs — through
    /// `NtOpenFile`, as `NtQueryInformationByName` names it.
    fn nt_open_itself(path: &str) -> Result<HANDLE, String> {
        nt_open_itself_for(path, FILE_READ_ATTRIBUTES_)
    }

    /// [`nt_open_itself`] for `access` (with `SYNCHRONIZE`).
    fn nt_open_itself_for(path: &str, access: u32) -> Result<HANDLE, String> {
        let mut handle: HANDLE = std::ptr::null_mut();
        nt_call(path, |object| {
            let mut iosb = IoStatusBlock {
                status: 0,
                information: 0,
            };
            // SAFETY: every pointer is live for the call.
            unsafe {
                NtOpenFile(
                    &mut handle,
                    access | SYNCHRONIZE_,
                    object,
                    &mut iosb,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    FILE_SYNCHRONOUS_IO_NONALERT
                        | MISSING_OPEN_FOR_BACKUP_INTENT
                        | FILE_OPEN_REPARSE_POINT_OPTION,
                )
            }
        })?;
        Ok(handle)
    }

    /// `by-name <key> <label>=<path>…` — what a query of an object **by
    /// name** reports, against what the same query on a handle of the
    /// object reports (`Local-Sandboxing-on-Windows.md` § 1.2).
    /// `GetFileInformationByName` (Windows 11 24H2+; CPython ≥ 3.12's
    /// `os.stat` tries it first) is `NtQueryInformationByName`
    /// (<https://learn.microsoft.com/windows/win32/api/winbase/nf-winbase-getfileinformationbyname>,
    /// <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntqueryinformationbyname>).
    /// For each path and each class `<C>` of [`BY_NAME_CLASSES`], keyed
    /// `<key>_<label>_…`:
    ///
    /// * `W_<C>` — `GetFileInformationByName` (`UNAVAILABLE` where the
    ///   system has none);
    /// * `NT_<C>` — `NtQueryInformationByName`;
    /// * `NT_SHORT` / `W_SHORT` — the stat class with a buffer one byte too
    ///   short, `NT_BADCLASS` — `FileBasicInformation`, a class the call
    ///   does not take;
    /// * `H_<C>` — `NtQueryInformationFile` on a handle `NtOpenFile` opened
    ///   on the object itself for `FILE_READ_ATTRIBUTES` (`H_OPEN` the open
    ///   when it fails), and on it `H_INTERNAL` (`FileInternalInformation`)
    ///   and `H_ID` (`FileIdInformation`), the object's identity in the
    ///   classes that are not stat classes;
    /// * `HX_STATLX` — `FileStatLxInformation` on a handle opened for
    ///   `FILE_READ_ATTRIBUTES | FILE_READ_EA`, which that class needs
    ///   (`HX_OPEN` the open when it fails).
    ///
    /// Every query by name is made before any object is opened: in the
    /// sandbox an open copies a workspace object up, after which its
    /// metadata is its copy's.
    ///
    /// A path written `pending:<path>` is read while this process holds a
    /// delete disposition on it (`<label>_PENDING_SET`); it is deleted when
    /// the handle is closed, at the end.
    ///
    /// A path written `nameless-pending:`, `nameless-posix:` or
    /// `nameless-moved:<path>` is asked only through the handles, after its
    /// object has lost its name with them open ([`by_name_nameless`]; `H_…`
    /// and `HX_…` as above, `PRE_H_…` / `PRE_HX_…` before the name went).
    /// `<label>=signal:<dir>` names the directory the probe signals in for
    /// the `nameless-moved:` objects to be renamed on the host.
    fn by_name(key: &str, items: &[String]) {
        let win32 = get_file_information_by_name();
        let pairs: Vec<(&str, &str)> =
            items.iter().filter_map(|item| item.split_once('=')).collect();
        let signal = pairs
            .iter()
            .find_map(|(_, path)| path.strip_prefix("signal:"))
            .map(str::to_string);
        let nameless: Vec<(String, String, Nameless)> = pairs
            .iter()
            .filter_map(|(label, path)| {
                NAMELESS_PREFIXES.iter().find_map(|(prefix, how)| {
                    path.strip_prefix(prefix).map(|p| (label.to_string(), p.to_string(), *how))
                })
            })
            .collect();
        let items: Vec<(String, String, bool)> = pairs
            .iter()
            .filter(|(_, path)| !path.starts_with("signal:") && !path.starts_with("nameless-"))
            .map(|(label, path)| match path.strip_prefix("pending:") {
                Some(p) => (label.to_string(), p.to_string(), true),
                None => (label.to_string(), path.to_string(), false),
            })
            .collect();
        let k = |label: &str, s: &str| format!("{key}_{label}_{s}");
        let by_win32 = |path: &str, by_name_class: u32, class: u32, size: usize| match win32 {
            Some(f) => win32_by_name(f, path, by_name_class, class, size),
            None => "UNAVAILABLE".to_string(),
        };
        let mut holders: Vec<HANDLE> = Vec::new();
        for (label, path, pending) in &items {
            if *pending {
                match open_object(path, DELETE_ACCESS_ | FILE_READ_ATTRIBUTES_, 0) {
                    Ok(h) => {
                        print_result(&k(label, "PENDING_SET"), set_delete_disposition(h, true));
                        holders.push(h);
                    }
                    Err(code) => println!("{}=ERR:{code}", k(label, "PENDING_SET")),
                }
            }
            for (name, by_name_class, class, size) in BY_NAME_CLASSES {
                println!(
                    "{}={}",
                    k(label, &format!("W_{name}")),
                    by_win32(path, by_name_class, class, size)
                );
                println!(
                    "{}={}",
                    k(label, &format!("NT_{name}")),
                    nt_by_name(path, class, size)
                );
            }
            println!("{}={}", k(label, "NT_SHORT"), nt_by_name(path, 68, 71));
            println!("{}={}", k(label, "NT_BADCLASS"), nt_by_name(path, 4, 40));
            println!("{}={}", k(label, "W_SHORT"), by_win32(path, 0, 68, 71));
        }
        for (label, path, _) in &items {
            let handles = ByNameHandles::open(path);
            handles.print(&|s| k(label, s));
            handles.close();
        }
        for h in holders {
            // SAFETY: closes a handle opened above.
            unsafe { CloseHandle(h) };
        }
        by_name_nameless(key, &nameless, signal.as_deref());
    }

    /// The two handles `by-name` asks the handle classes of, on one object:
    /// `h` opened for `FILE_READ_ATTRIBUTES`, `hx` for that and
    /// `FILE_READ_EA` (which `FileStatLxInformation` needs); each the
    /// `NtOpenFile` status when it failed.
    struct ByNameHandles {
        h: Result<HANDLE, String>,
        hx: Result<HANDLE, String>,
    }

    impl ByNameHandles {
        fn open(path: &str) -> Self {
            ByNameHandles {
                h: nt_open_itself(path),
                hx: nt_open_itself_for(path, FILE_READ_ATTRIBUTES_ | FILE_READ_EA_ACCESS),
            }
        }

        /// Print what each class reports on the handles, keyed by `k`:
        /// `H_<C>`, `H_INTERNAL`, `H_ID`, `HX_STATLX` (`H_OPEN` / `HX_OPEN`
        /// for an open that failed).
        fn print(&self, k: &dyn Fn(&str) -> String) {
            match self.h {
                Ok(h) => {
                    for (name, _, class, size) in BY_NAME_CLASSES {
                        println!(
                            "{}={}",
                            k(&format!("H_{name}")),
                            handle_by_class(h, class, size)
                        );
                    }
                    println!("{}={}", k("H_INTERNAL"), handle_identity_class(h, 6));
                    println!("{}={}", k("H_ID"), handle_identity_class(h, 59));
                }
                Err(ref status) => println!("{}=ERR:{status}", k("H_OPEN")),
            }
            match self.hx {
                Ok(h) => println!("{}={}", k("HX_STATLX"), handle_by_class(h, 70, 96)),
                Err(ref status) => println!("{}=ERR:{status}", k("HX_OPEN")),
            }
        }

        fn close(self) {
            for h in [self.h, self.hx].into_iter().flatten() {
                // SAFETY: closes a handle `open` opened.
                unsafe { NtClose(h) };
            }
        }
    }

    /// How a `by-name` handle loses its object's name: a delete pending on
    /// the object (`nameless-pending:`), a delete with POSIX semantics that
    /// took the name (`nameless-posix:`), or a rename of the object made on
    /// the host, outside the sandbox (`nameless-moved:`).
    #[derive(Clone, Copy, PartialEq)]
    enum Nameless {
        Pending,
        Posix,
        Moved,
    }

    /// The `nameless-<how>:` prefixes [`by_name`] takes, and what each does.
    const NAMELESS_PREFIXES: [(&str, Nameless); 3] = [
        ("nameless-pending:", Nameless::Pending),
        ("nameless-posix:", Nameless::Posix),
        ("nameless-moved:", Nameless::Moved),
    ];

    /// How long `by-name` waits for the host to rename the `nameless-moved:`
    /// objects (`<signal>\GO`) once it holds its handles on them.
    const NAMELESS_MOVE_WAIT: std::time::Duration = std::time::Duration::from_secs(120);

    /// The `nameless-<how>:` part of `by-name`: open the handles on every
    /// such object, take each object's name from it as its item says, then
    /// ask the handles the classes, keyed `<key>_<label>_…` as for an
    /// object that keeps its name (`<key>_<label>_NL_SET` the step that took
    /// the name; `<key>_<label>_PRE_…` what the same handles reported
    /// before).
    ///
    /// The objects to be renamed on the host are renamed by whoever runs
    /// the probe: once it holds its handles the probe makes
    /// `<signal>\READY` and waits for `<signal>\GO` ([`NAMELESS_MOVE_WAIT`];
    /// `<key>_NL_MOVED` is `OK`, or `ERR:<why>` when it does not come).
    /// Pending deletes are held until the end; the handles are closed then,
    /// which deletes those objects.
    fn by_name_nameless(key: &str, items: &[(String, String, Nameless)], signal: Option<&str>) {
        if items.is_empty() {
            return;
        }
        let k = |label: &str, s: &str| format!("{key}_{label}_{s}");
        let opened: Vec<ByNameHandles> =
            items.iter().map(|(_, path, _)| ByNameHandles::open(path)).collect();
        // What the handles report while their objects have their names.
        for ((label, _, _), handles) in items.iter().zip(&opened) {
            handles.print(&|s| k(label, &format!("PRE_{s}")));
        }
        let mut holders: Vec<HANDLE> = Vec::new();
        for (label, path, how) in items {
            let set = k(label, "NL");
            match how {
                Nameless::Pending => holders.extend(open_marked(&set, path, false, false)),
                Nameless::Posix => {
                    // The name goes as the deleting open is closed.
                    if let Some(h) = open_marked(&set, path, false, true) {
                        close_all(&[h]);
                    }
                }
                Nameless::Moved => {}
            }
        }
        if items.iter().any(|(_, _, how)| *how == Nameless::Moved) {
            println!("{key}_NL_MOVED={}", wait_for_host_moves(signal));
        }
        for ((label, _, _), handles) in items.iter().zip(&opened) {
            handles.print(&|s| k(label, s));
        }
        for handles in opened {
            handles.close();
        }
        close_all(&holders);
    }

    /// Make `<signal>\READY` and wait for `<signal>\GO`: `OK`, or
    /// `ERR:<why>`.
    fn wait_for_host_moves(signal: Option<&str>) -> String {
        let Some(dir) = signal else {
            return "ERR:no signal directory".to_string();
        };
        let dir = std::path::Path::new(dir);
        if let Err(e) = std::fs::write(dir.join("READY"), b"READY") {
            return format!("ERR:READY:{e}");
        }
        let go = dir.join("GO");
        let deadline = std::time::Instant::now() + NAMELESS_MOVE_WAIT;
        while !go.exists() {
            if std::time::Instant::now() >= deadline {
                return "ERR:timeout".to_string();
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        "OK".to_string()
    }

    // ─── `meta`: an object's size, allocation size and times, every way a
    // program reads them

    /// What one class reports about an object: `None` for a field the class
    /// does not carry. Times are `FILETIME`s.
    #[derive(Default)]
    struct Reported {
        size: Option<u64>,
        allocation: Option<u64>,
        creation: Option<u64>,
        access: Option<u64>,
        write: Option<u64>,
        change: Option<u64>,
    }

    impl std::fmt::Display for Reported {
        /// `<size>/<allocation>/<creation>/<access>/<write>/<change>`, each
        /// in decimal, `-` for a field the class does not carry.
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            let fields = [
                self.size,
                self.allocation,
                self.creation,
                self.access,
                self.write,
                self.change,
            ];
            let text: Vec<String> = fields
                .iter()
                .map(|v| v.map_or_else(|| "-".to_string(), |v| v.to_string()))
                .collect();
            write!(f, "{}", text.join("/"))
        }
    }

    /// The objects `meta` reports on, by key and name in its directory: an
    /// untouched host file, files the session truncates, extends (past the
    /// next cluster), appends to, overwrites (`CREATE_ALWAYS`), creates and
    /// closes, and creates and keeps open while it asks; a directory; a
    /// junction.
    const META_OBJECTS: [(&str, &str); 9] = [
        ("HOST", "host.txt"),
        ("TRUNC", "trunc.txt"),
        ("EXT", "ext.txt"),
        ("APP", "app.txt"),
        ("OVER", "over.txt"),
        ("CLOSED", "closed.txt"),
        ("OPEN", "open.txt"),
        ("SUB", "sub"),
        ("JN", "jn"),
    ];

    /// The `NtQueryDirectoryFile` classes `meta` lists with, and the offset
    /// of each one's `FileName`; every one of them has the times, the
    /// `EndOfFile` and the `AllocationSize` at the same offsets (8, 16, 24,
    /// 32, 40, 48) and `FileNameLength` at 60
    /// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntquerydirectoryfile>).
    const META_DIR_CLASSES: [(&str, u32, usize); 7] = [
        ("DIR1", 1, 64),    // FileDirectoryInformation
        ("DIR2", 2, 68),    // FileFullDirectoryInformation
        ("DIR3", 3, 94),    // FileBothDirectoryInformation
        ("DIR37", 37, 104), // FileIdBothDirectoryInformation
        ("DIR38", 38, 80),  // FileIdFullDirectoryInformation
        ("DIR60", 60, 88),  // FileIdExtdDirectoryInformation
        ("DIR63", 63, 114), // FileIdExtdBothDirectoryInformation
    ];

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryDirectoryFile(
            file_handle: HANDLE,
            event: HANDLE,
            apc_routine: *mut core::ffi::c_void,
            apc_context: *mut core::ffi::c_void,
            io_status_block: *mut IoStatusBlock,
            file_information: *mut core::ffi::c_void,
            length: u32,
            file_information_class: u32,
            return_single_entry: u8,
            file_name: *mut UnicodeString,
            restart_scan: u8,
        ) -> i32;
        fn NtQueryDirectoryFileEx(
            file_handle: HANDLE,
            event: HANDLE,
            apc_routine: *mut core::ffi::c_void,
            apc_context: *mut core::ffi::c_void,
            io_status_block: *mut IoStatusBlock,
            file_information: *mut core::ffi::c_void,
            length: u32,
            file_information_class: u32,
            query_flags: u32,
            file_name: *mut UnicodeString,
        ) -> i32;
        fn NtQueryFullAttributesFile(
            object_attributes: *mut ObjectAttributes,
            network_open_information: *mut core::ffi::c_void,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn FindFirstFileExW(
            name: *const u16,
            info_level: i32,
            find_data: *mut WIN32_FIND_DATAW,
            search_op: i32,
            search_filter: *const core::ffi::c_void,
            additional_flags: u32,
        ) -> HANDLE;
        fn FindFirstFileA(name: *const u8, find_data: *mut core::ffi::c_void) -> HANDLE;
    }

    /// What a `WIN32_FIND_DATA{W,A}` (whose leading fields are the same)
    /// reports: the size and three times, no allocation size or change time.
    fn reported_by_find_data(bytes: &[u8]) -> Reported {
        Reported {
            size: Some((u64::from(u32_at(bytes, 28)) << 32) | u64::from(u32_at(bytes, 32))),
            creation: Some(u64_at(bytes, 4)),
            access: Some(u64_at(bytes, 12)),
            write: Some(u64_at(bytes, 20)),
            ..Reported::default()
        }
    }

    /// `FindFirstFileExW(path, level, flags)`: the find data of the one
    /// entry it returns.
    fn meta_find_w(path: &str, level: i32, flags: u32) -> Result<Reported, u32> {
        let wide = to_wide(path);
        // SAFETY: an all-zero WIN32_FIND_DATAW is a valid output buffer.
        let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        // SAFETY: `wide` is NUL-terminated; `data` is writable.
        let h = unsafe {
            FindFirstFileExW(wide.as_ptr(), level, &mut data, 0, std::ptr::null(), flags)
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(last_error());
        }
        // SAFETY: closes the find handle opened above.
        unsafe { FindClose(h) };
        // SAFETY: plain bytes of the structure.
        let bytes = unsafe {
            std::slice::from_raw_parts(
                (&data as *const WIN32_FIND_DATAW).cast::<u8>(),
                std::mem::size_of::<WIN32_FIND_DATAW>(),
            )
        };
        Ok(reported_by_find_data(bytes))
    }

    /// `FindFirstFileA(path)` — the narrow find, which KernelBase answers
    /// with `NtQueryDirectoryFileEx` rather than through the wide entry.
    fn meta_find_a(path: &str) -> Result<Reported, u32> {
        let narrow: Vec<u8> = path.bytes().chain(std::iter::once(0)).collect();
        // WIN32_FIND_DATAA is 320 bytes; the fields read are the wide one's.
        let mut data = [0u64; 48];
        // SAFETY: `narrow` is NUL-terminated; `data` is writable for 384 bytes.
        let h = unsafe { FindFirstFileA(narrow.as_ptr(), data.as_mut_ptr().cast()) };
        if h == INVALID_HANDLE_VALUE {
            return Err(last_error());
        }
        // SAFETY: closes the find handle opened above.
        unsafe { FindClose(h) };
        // SAFETY: plain bytes of the `u64` storage.
        let bytes = unsafe { std::slice::from_raw_parts(data.as_ptr().cast::<u8>(), 384) };
        Ok(reported_by_find_data(bytes))
    }

    /// One `NtQueryDirectoryFile` (or, with `ex`, `NtQueryDirectoryFileEx`)
    /// of `path`'s directory for `path`'s name, in `class`, restarting the
    /// scan and returning a single entry: what the entry reports. A failed
    /// query is its `NTSTATUS`.
    fn meta_dir_query(path: &str, class: u32, name_at: usize, ex: bool) -> Result<Reported, u32> {
        let (dir, name) = path.rsplit_once('\\').ok_or(87u32)?;
        let dir = if dir.ends_with(':') {
            format!(r"{dir}\")
        } else {
            dir.to_string()
        };
        with_handle(
            &dir,
            FILE_LIST_DIRECTORY_ | SYNCHRONIZE_,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS_,
            |h| {
                let mut pattern: Vec<u16> = name.encode_utf16().collect();
                let mut pattern_us = UnicodeString {
                    length: (pattern.len() * 2) as u16,
                    maximum_length: (pattern.len() * 2) as u16,
                    buffer: pattern.as_mut_ptr(),
                };
                let mut buf = vec![0u64; 512];
                let mut iosb = IoStatusBlock {
                    status: 0,
                    information: 0,
                };
                // SAFETY: every pointer is live for the call; the handle is
                // synchronous, so the call completes before it returns.
                let status = unsafe {
                    if ex {
                        // SL_RESTART_SCAN | SL_RETURN_SINGLE_ENTRY.
                        NtQueryDirectoryFileEx(
                            h,
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            &mut iosb,
                            buf.as_mut_ptr().cast(),
                            (buf.len() * 8) as u32,
                            class,
                            0x1 | 0x2,
                            &mut pattern_us,
                        )
                    } else {
                        NtQueryDirectoryFile(
                            h,
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            &mut iosb,
                            buf.as_mut_ptr().cast(),
                            (buf.len() * 8) as u32,
                            class,
                            1,
                            &mut pattern_us,
                            1,
                        )
                    }
                };
                if status < 0 {
                    return Err(status as u32);
                }
                // SAFETY: plain bytes of the `u64` storage.
                let bytes =
                    unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), buf.len() * 8) };
                let listed = utf16_at(bytes, name_at, u32_at(bytes, 60) as usize);
                if !listed.eq_ignore_ascii_case(name) {
                    // A name the query did not ask for: report it, so the
                    // comparison shows it rather than its numbers.
                    return Err(0xFFFF_FFFF);
                }
                Ok(Reported {
                    size: Some(u64_at(bytes, 40)),
                    allocation: Some(u64_at(bytes, 48)),
                    creation: Some(u64_at(bytes, 8)),
                    access: Some(u64_at(bytes, 16)),
                    write: Some(u64_at(bytes, 24)),
                    change: Some(u64_at(bytes, 32)),
                })
            },
        )
    }

    /// `GetFileAttributesExW(path, GetFileExInfoStandard)`.
    fn meta_attributes_ex(path: &str) -> Result<Reported, u32> {
        let wide = to_wide(path);
        // WIN32_FILE_ATTRIBUTE_DATA: attributes, three FILETIMEs, size high
        // and low — 36 bytes.
        let mut data = [0u32; 9];
        // SAFETY: `wide` is NUL-terminated; `data` is writable for 36 bytes.
        let ok = unsafe { GetFileAttributesExW(wide.as_ptr(), 0, data.as_mut_ptr().cast()) };
        if ok == 0 {
            return Err(last_error());
        }
        // SAFETY: plain bytes of the `u32` storage.
        let bytes = unsafe { std::slice::from_raw_parts(data.as_ptr().cast::<u8>(), 36) };
        Ok(reported_by_find_data(bytes))
    }

    /// `NtQueryFullAttributesFile(path)`: its `FILE_NETWORK_OPEN_INFORMATION`.
    fn meta_nt_full(path: &str) -> Result<Reported, u32> {
        let mut info = [0u64; 7];
        nt_call(path, |object| {
            // SAFETY: `object` is live for the call; `info` is writable for
            // the 56 bytes of FILE_NETWORK_OPEN_INFORMATION.
            unsafe { NtQueryFullAttributesFile(object, info.as_mut_ptr().cast()) }
        })
        .map_err(|status| u32::from_str_radix(status.trim_start_matches("0x"), 16).unwrap_or(1))?;
        Ok(Reported {
            size: Some(info[5]),
            allocation: Some(info[4]),
            creation: Some(info[0]),
            access: Some(info[1]),
            write: Some(info[2]),
            change: Some(info[3]),
        })
    }

    /// An open of `path` itself (a link not followed) for its attributes,
    /// and `FileBasicInfo` and `FileStandardInfo` on it — what an open
    /// reports.
    fn meta_handle(path: &str) -> Result<Reported, u32> {
        with_handle(
            path,
            FILE_READ_ATTRIBUTES_ | SYNCHRONIZE_,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS_ | FILE_FLAG_OPEN_REPARSE_POINT_,
            |h| {
                // FILE_BASIC_INFO: four times and the attributes (40 bytes);
                // FILE_STANDARD_INFO: allocation size, end of file, links,
                // delete pending, directory (24 bytes).
                let mut basic = [0u64; 5];
                let mut standard = [0u64; 3];
                // SAFETY: each buffer is writable for its byte length.
                let ok = unsafe {
                    GetFileInformationByHandleEx(
                        h,
                        FILE_BASIC_INFO_CLASS,
                        basic.as_mut_ptr().cast(),
                        40,
                    ) != 0
                        && GetFileInformationByHandleEx(
                            h,
                            1, // FileStandardInfo
                            standard.as_mut_ptr().cast(),
                            24,
                        ) != 0
                };
                if !ok {
                    return Err(last_error());
                }
                Ok(Reported {
                    size: Some(standard[1]),
                    allocation: Some(standard[0]),
                    creation: Some(basic[0]),
                    access: Some(basic[1]),
                    write: Some(basic[2]),
                    change: Some(basic[3]),
                })
            },
        )
    }

    /// Every way `meta` reads one object, keyed `<key>_<class>`: the finds
    /// (`FIND` `FindFirstFileW`, `FINDBASIC` `FindFirstFileExW`
    /// `FindExInfoBasic`, `FINDLARGE` with `FIND_FIRST_EX_LARGE_FETCH`,
    /// `FINDA` the narrow `FindFirstFileA`), the directory queries of each
    /// class in [`META_DIR_CLASSES`] and `DIREX37`
    /// (`NtQueryDirectoryFileEx`, `FileIdBothDirectoryInformation`), the
    /// by-name queries (`ATTREX` `GetFileAttributesExW`, `NTFULL`
    /// `NtQueryFullAttributesFile`) — all before anything opens the object —
    /// and then `HANDLE`, what an open of it reports.
    fn meta_object(key: &str, path: &str) {
        let k = |class: &str| format!("{key}_{class}");
        print_result(&k("FIND"), meta_find_w(path, 0, 0));
        print_result(&k("FINDBASIC"), meta_find_w(path, 1, 0));
        print_result(&k("FINDLARGE"), meta_find_w(path, 0, 2));
        print_result(&k("FINDA"), meta_find_a(path));
        for (label, class, name_at) in META_DIR_CLASSES {
            print_result(&k(label), meta_dir_query(path, class, name_at, false));
        }
        print_result(&k("DIREX37"), meta_dir_query(path, 37, 104, true));
        print_result(&k("ATTREX"), meta_attributes_ex(path));
        print_result(&k("NTFULL"), meta_nt_full(path));
        print_result(&k("HANDLE"), meta_handle(path));
    }

    /// `meta <key> <dir>`: the session's changes to the files of `dir` (see
    /// [`META_OBJECTS`]; `<key>_DO_<obj>` says whether each worked), then
    /// every way a program reads the size, allocation size and four times
    /// of each object ([`meta_object`]) as `<key>_<obj>_<class>`, and once
    /// more — after every object has been opened — as `<key>2_<obj>_<class>`.
    /// `open.txt` stays open, written, until both passes are done.
    fn meta(key: &str, dir: &str) {
        const FILE_APPEND_DATA: u32 = 0x4;
        const CREATE_NEW: u32 = 1;
        const FILE_END_OF_FILE_INFO_CLASS: u32 = 6;
        let path = |name: &str| format!(r"{dir}\{name}");
        let set_end = |name: &str, end: u64| {
            with_handle(&path(name), GENERIC_WRITE, OPEN_EXISTING, 0, |h| {
                // SAFETY: `end` is readable for the 8 bytes of FILE_END_OF_FILE_INFO.
                bool_result(unsafe {
                    SetFileInformationByHandle(
                        h,
                        FILE_END_OF_FILE_INFO_CLASS,
                        (&end as *const u64).cast(),
                        8,
                    )
                })
            })
        };
        // `pause` waits between the open and the write (see `open.txt` below).
        let write_with = |name: &str, access: u32, disposition: u32, data: &[u8], pause: u64| {
            let h = open_with(&path(name), access, disposition, FILE_ATTRIBUTE_NORMAL)?;
            std::thread::sleep(std::time::Duration::from_millis(pause));
            let mut written = 0u32;
            // SAFETY: `data` is readable for its length; `h` is open for writing.
            let ok = unsafe {
                WriteFile(
                    h,
                    data.as_ptr(),
                    data.len() as u32,
                    &mut written,
                    std::ptr::null_mut(),
                )
            };
            let result = if ok == 0 { Err(last_error()) } else { Ok(h) };
            if result.is_err() {
                // SAFETY: closes the handle opened above.
                unsafe { CloseHandle(h) };
            }
            result
        };
        let close = |r: Result<HANDLE, u32>| {
            r.map(|h| {
                // SAFETY: closes the handle opened above.
                unsafe { CloseHandle(h) };
                String::new()
            })
        };
        print_result(&format!("{key}_DO_TRUNC"), set_end("trunc.txt", 2));
        print_result(&format!("{key}_DO_EXT"), set_end("ext.txt", 70_000));
        print_result(
            &format!("{key}_DO_APP"),
            close(write_with(
                "app.txt",
                FILE_APPEND_DATA,
                OPEN_EXISTING,
                b"+app",
                0,
            )),
        );
        print_result(
            &format!("{key}_DO_OVER"),
            close(write_with(
                "over.txt",
                GENERIC_WRITE,
                CREATE_ALWAYS,
                b"ov",
                0,
            )),
        );
        print_result(
            &format!("{key}_DO_CLOSED"),
            close(write_with(
                "closed.txt",
                GENERIC_WRITE,
                CREATE_NEW,
                b"new!",
                0,
            )),
        );
        // The file kept open is written a clock tick after it is created
        // (the system time NTFS stamps files with advances in ticks of up to
        // 15.6 ms), so its times as well as its size show whether a listing
        // reports its directory entry as last recorded or as an open reports
        // it. Written in the tick it was created in, the entry's times only
        // lag where the write happens to cross a tick — on the host rarely,
        // through the WinFsp transport often — and the comparison of a listing
        // with the open measured that race instead of the file system.
        let open = write_with("open.txt", GENERIC_WRITE, CREATE_NEW, b"open", 50);
        print_result(&format!("{key}_DO_OPEN"), open.map(|_| String::new()));
        for pass in [key.to_string(), format!("{key}2")] {
            for (label, name) in META_OBJECTS {
                meta_object(&format!("{pass}_{label}"), &path(name));
            }
        }
        if let Ok(h) = open {
            // SAFETY: closes the handle opened above.
            unsafe { CloseHandle(h) };
        }
        meta_finds(key, dir);
    }

    /// `FindFirstFileExA(path, level)`: `Ok` (the handle closed again) or
    /// the last-error value.
    fn find_first_a(path: &str, level: i32) -> Result<String, u32> {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn FindFirstFileExA(
                name: *const u8,
                info_level: i32,
                find_data: *mut core::ffi::c_void,
                search_op: i32,
                search_filter: *const core::ffi::c_void,
                additional_flags: u32,
            ) -> HANDLE;
        }
        let narrow: Vec<u8> = path.bytes().chain(std::iter::once(0)).collect();
        let mut data = [0u64; 48];
        // SAFETY: `narrow` is NUL-terminated; `data` is writable for the
        // 320 bytes of a WIN32_FIND_DATAA.
        let h = unsafe {
            FindFirstFileExA(
                narrow.as_ptr(),
                level,
                data.as_mut_ptr().cast(),
                0,
                std::ptr::null(),
                0,
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(last_error());
        }
        // SAFETY: closes the find handle opened above.
        unsafe { FindClose(h) };
        Ok(String::new())
    }

    /// The `NTSTATUS`es of two `NtQueryDirectoryFile` calls on one handle of
    /// `dir` with the search pattern `pattern`, joined with `,`: the first
    /// starts the scan, the second continues it.
    fn nt_query_twice(dir: &str, pattern: &str) -> Result<String, u32> {
        with_handle(
            dir,
            FILE_LIST_DIRECTORY_ | SYNCHRONIZE_,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS_,
            |h| nt_query_twice_handle(h, pattern),
        )
    }

    /// [`nt_query_twice`] on the open directory handle `h`.
    fn nt_query_twice_handle(h: HANDLE, pattern: &str) -> Result<String, u32> {
        let mut statuses = Vec::new();
        for _ in 0..2 {
            let mut name: Vec<u16> = pattern.encode_utf16().collect();
            let mut name_us = UnicodeString {
                length: (name.len() * 2) as u16,
                maximum_length: (name.len() * 2) as u16,
                buffer: name.as_mut_ptr(),
            };
            let mut buf = vec![0u64; 512];
            let mut iosb = IoStatusBlock {
                status: 0,
                information: 0,
            };
            // SAFETY: every pointer is live for the call; the handle is
            // synchronous.
            let status = unsafe {
                NtQueryDirectoryFile(
                    h,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut iosb,
                    buf.as_mut_ptr().cast(),
                    (buf.len() * 8) as u32,
                    37, // FileIdBothDirectoryInformation
                    0,
                    &mut name_us,
                    0,
                )
            };
            statuses.push(format!("{:#010x}", status as u32));
        }
        Ok(statuses.join(","))
    }

    /// How a find of a name `dir` does not hold, and of a directory spelled
    /// with a trailing separator, fails — the wide finds (which the
    /// interpose shim answers itself), the narrow ones (which reach the
    /// directory query) and the directory query itself:
    /// `<key>_NONE_{FIND,FINDEX,FINDA,FINDEXA_BASIC,NTQ}` for
    /// `<dir>\nope.txt`, `<key>_SLASH_{FIND,FINDEX,FINDA}` for `<dir>\sub\`
    /// and `<key>_SLASH_MISSING_{FIND,FINDA}` for `<dir>\nodir\`.
    fn meta_finds(key: &str, dir: &str) {
        let none = format!(r"{dir}\nope.txt");
        let k = |what: &str| format!("{key}_{what}");
        print_result(
            &k("NONE_FIND"),
            meta_find_w(&none, 0, 0).map(|r| r.to_string()),
        );
        print_result(
            &k("NONE_FINDEX"),
            meta_find_w(&none, 1, 2).map(|r| r.to_string()),
        );
        print_result(&k("NONE_FINDA"), find_first_a(&none, 0));
        print_result(&k("NONE_FINDEXA_BASIC"), find_first_a(&none, 1));
        print_result(&k("NONE_NTQ"), nt_query_twice(dir, "nope.txt"));
        let slash = format!(r"{dir}\sub\");
        print_result(
            &k("SLASH_FIND"),
            meta_find_w(&slash, 0, 0).map(|r| r.to_string()),
        );
        print_result(
            &k("SLASH_FINDEX"),
            meta_find_w(&slash, 1, 0).map(|r| r.to_string()),
        );
        print_result(&k("SLASH_FINDA"), find_first_a(&slash, 0));
        let missing = format!(r"{dir}\nodir\");
        print_result(
            &k("SLASH_MISSING_FIND"),
            meta_find_w(&missing, 0, 0).map(|r| r.to_string()),
        );
        print_result(&k("SLASH_MISSING_FINDA"), find_first_a(&missing, 0));
    }

    /// A directory's four times as `FileStatInformation`
    /// ([`FILE_STAT_INFORMATION`](https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_stat_information))
    /// reports them: creation, last access, last write, change.
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct StatTimes([u64; 4]);

    impl StatTimes {
        /// The times at their offsets in a `FILE_STAT_INFORMATION` reply.
        fn from_stat(buf: &[u8]) -> Self {
            Self([
                u64_at(buf, 8),
                u64_at(buf, 16),
                u64_at(buf, 24),
                u64_at(buf, 32),
            ])
        }

        fn last_access(self) -> u64 {
            self.0[1]
        }
    }

    impl std::fmt::Display for StatTimes {
        /// `<creation>,<access>,<write>,<change>`, hexadecimal.
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            let [c, a, w, ch] = self.0;
            write!(f, "{c:x},{a:x},{w:x},{ch:x}")
        }
    }

    /// The times `NtQueryInformationByName(FileStatInformation)` reports
    /// for `path`, or the failure (`ERR:<NTSTATUS>`).
    fn times_by_name(path: &str) -> Result<StatTimes, String> {
        let mut buf = [0u8; 72];
        let mut iosb = IoStatusBlock {
            status: 0,
            information: 0,
        };
        nt_call(path, |object| {
            // SAFETY: every pointer is live for the call; `buf` is writable
            // for its length.
            unsafe {
                NtQueryInformationByName(
                    object,
                    &mut iosb,
                    buf.as_mut_ptr().cast(),
                    buf.len() as u32,
                    68,
                )
            }
        })
        .map_err(|status| format!("ERR:{status}"))?;
        Ok(StatTimes::from_stat(&buf))
    }

    /// The times `NtQueryInformationFile(FileStatInformation)` reports on
    /// `h`.
    fn times_by_handle(h: HANDLE) -> Result<StatTimes, String> {
        let mut buf = [0u8; 72];
        let mut iosb = IoStatusBlock {
            status: 0,
            information: 0,
        };
        // SAFETY: `buf` is writable for its length, `iosb` for the call.
        let status = unsafe {
            NtQueryInformationFile(h, &mut iosb, buf.as_mut_ptr().cast(), buf.len() as u32, 68)
        };
        if status < 0 {
            Err(format!("ERR:{:#010x}", status as u32))
        } else {
            Ok(StatTimes::from_stat(&buf))
        }
    }

    /// `listing-access <key> <dir>` — when a directory is listed, and what
    /// that does to its times (`Local-Sandboxing-on-Windows.md` § 1.2 "A
    /// query by name"; an enumeration is an access, which NTFS with
    /// last-access updates on records,
    /// <https://learn.microsoft.com/windows/win32/sysinfo/file-times>). In
    /// order, 50 ms apart so that two system-clock ticks never share one
    /// time:
    ///
    /// 1. the times by name, `T0`;
    /// 2. an open of `<dir>` only to read its attributes (`NtOpenFile`,
    ///    `FILE_READ_ATTRIBUTES`) and the times on it, `T1`, closed;
    /// 3. by name, `T2`;
    /// 4. an open of `<dir>` to list it (`CreateFileW`,
    ///    `FILE_LIST_DIRECTORY`), then by name, `T3`;
    /// 5. `<dir>\late.txt` made (by name, its handle closed), then by name,
    ///    `T4`;
    /// 6. the listing through the handle of step 4 — the handle's first
    ///    query, `FileIdBothDirectoryInfo`, not a restarting one — then by
    ///    name, `T5`, and on that handle, `T6`.
    ///
    /// Reported, keyed `<key>_…`: `T0` … `T6`, the four times each step
    /// read (creation, access, write, change; hexadecimal), which a caller
    /// compares with the host object's own times and with the host's
    /// answers for a directory made the same way; for the last-access time,
    /// `ATTR_OPEN` (`T1` against `T0`), `AFTER_ATTR_OPEN` (`T2` against
    /// `T1`), `LIST_OPEN` (`T3` against `T2`), `CREATE` (`T4` against `T3`),
    /// `LISTING` (`T5` against `T4`) and `HANDLE_AFTER_LISTING` (`T6`
    /// against `T5`), each `same` or `moved`; `NAMES` — the listing, sorted,
    /// `,`-joined, which holds `late.txt` when the directory is listed when
    /// it is read, not when it is opened. A failed step prints
    /// `<key>_FAIL=<step>:<error>` and stops.
    fn listing_access(key: &str, dir: &str) {
        let pause = || std::thread::sleep(std::time::Duration::from_millis(50));
        let relation = |a: StatTimes, b: StatTimes| {
            if a.last_access() == b.last_access() {
                "same"
            } else {
                "moved"
            }
        };
        let step = |name: &str, times: StatTimes| println!("{key}_{name}={times}");
        let run = || -> Result<(), String> {
            let t0 = times_by_name(dir).map_err(|e| format!("T0:{e}"))?;
            step("T0", t0);
            pause();
            let h = nt_open_itself(dir).map_err(|e| format!("ATTR_OPEN:{e}"))?;
            let t1 = times_by_handle(h);
            // SAFETY: closes the handle opened above.
            unsafe { NtClose(h) };
            let t1 = t1.map_err(|e| format!("T1:{e}"))?;
            step("T1", t1);
            println!("{key}_ATTR_OPEN={}", relation(t0, t1));
            pause();
            let t2 = times_by_name(dir).map_err(|e| format!("T2:{e}"))?;
            step("T2", t2);
            println!("{key}_AFTER_ATTR_OPEN={}", relation(t1, t2));
            pause();
            let lister = open_object(
                dir,
                FILE_LIST_DIRECTORY_ | FILE_READ_ATTRIBUTES_ | SYNCHRONIZE_,
                0,
            )
            .map_err(|e| format!("LIST_OPEN:{e}"))?;
            let listed = (|| {
                pause();
                let t3 = times_by_name(dir).map_err(|e| format!("T3:{e}"))?;
                step("T3", t3);
                println!("{key}_LIST_OPEN={}", relation(t2, t3));
                pause();
                write_file(&format!("{dir}\\late.txt"), b"LATE")
                    .map_err(|e| format!("CREATE:{e}"))?;
                pause();
                let t4 = times_by_name(dir).map_err(|e| format!("T4:{e}"))?;
                step("T4", t4);
                println!("{key}_CREATE={}", relation(t3, t4));
                pause();
                // Not a restarting query: a restart lists the directory
                // afresh wherever it was listed before, so only the first,
                // plain one tells when the handle's listing was taken.
                let names = list_nt_handle_from(lister, FILE_ID_BOTH_DIRECTORY_INFO_CLASS)
                    .map_err(|e| format!("LISTING:{e}"))?;
                println!("{key}_NAMES={}", names.join(","));
                pause();
                let t5 = times_by_name(dir).map_err(|e| format!("T5:{e}"))?;
                step("T5", t5);
                println!("{key}_LISTING={}", relation(t4, t5));
                let t6 = times_by_handle(lister).map_err(|e| format!("T6:{e}"))?;
                step("T6", t6);
                println!("{key}_HANDLE_AFTER_LISTING={}", relation(t5, t6));
                Ok(())
            })();
            // SAFETY: closes the handle opened above.
            unsafe { CloseHandle(lister) };
            listed
        };
        if let Err(failure) = run() {
            println!("{key}_FAIL={failure}");
        }
    }

    /// One entry of a `FileIdBothDirectoryInformation` listing, as `dots`
    /// reads it
    /// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_id_both_dir_information>).
    struct DotListed {
        name: String,
        attributes: u32,
        size: u64,
        allocation: u64,
        /// Creation, last-write and change times. The last-access time is
        /// not compared: every read of a directory may move it, and a
        /// listing reports it as the directory entry last recorded it.
        times: [u64; 3],
        file_id: u64,
    }

    /// What an open of a directory reports of what a `.` or `..` entry
    /// reports: its creation, last-write and change times and its file
    /// index.
    struct DotOwner {
        times: [u64; 3],
        index: u64,
    }

    /// [`DotOwner`] of the open handle `h`.
    fn dot_owner_of_handle(h: HANDLE) -> Result<DotOwner, u32> {
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        // FILE_BASIC_INFO: the four times, then the attributes.
        let mut basic = [0u64; 5];
        // SAFETY: `h` is live; `basic` is writable for its 40 bytes.
        if unsafe { GetFileInformationByHandleEx(h, 0, basic.as_mut_ptr().cast(), 40) } == 0 {
            return Err(last_error());
        }
        // SAFETY: plain-data out structure.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `h` is live and `info` writable.
        if unsafe { GetFileInformationByHandle(h, &mut info) } == 0 {
            return Err(last_error());
        }
        Ok(DotOwner {
            times: [basic[0], basic[2], basic[3]],
            index: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        })
    }

    /// [`DotOwner`] of the directory `path`.
    fn dot_owner(path: &str) -> Result<DotOwner, u32> {
        with_handle(
            path,
            FILE_READ_ATTRIBUTES_ | SYNCHRONIZE_,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS_,
            dot_owner_of_handle,
        )
    }

    /// The directory `path` is in; a volume root is its own.
    fn dot_parent(path: &str) -> String {
        let trimmed = path.trim_end_matches('\\');
        match trimmed.rsplit_once('\\') {
            Some((parent, _)) if parent.ends_with(':') => format!(r"{parent}\"),
            Some((parent, _)) => parent.to_string(),
            None => format!(r"{trimmed}\"),
        }
    }

    /// Every entry one scan of the directory handle `h` returns —
    /// restarted, with the search pattern `pattern`, one entry per call
    /// with `single` — in the order it returns them; a scan whose first call
    /// fails is that call's `NTSTATUS`.
    fn dot_scan(h: HANDLE, pattern: Option<&str>, single: bool) -> Result<Vec<DotListed>, u32> {
        const STATUS_NO_MORE_FILES: u32 = 0x8000_0006;
        // Far more than any directory `dots` is given holds: a listing that
        // never ends repeats itself, and must fail rather than hang.
        const MOST: usize = 100_000;
        let mut name: Vec<u16> = pattern.unwrap_or_default().encode_utf16().collect();
        let mut name_us = UnicodeString {
            length: (name.len() * 2) as u16,
            maximum_length: (name.len() * 2) as u16,
            buffer: name.as_mut_ptr(),
        };
        let mut entries = Vec::new();
        let mut buf = vec![0u64; 8192];
        for call in 0usize.. {
            let mut iosb = IoStatusBlock {
                status: 0,
                information: 0,
            };
            // SAFETY: every pointer is live for the call; the handle is
            // synchronous, so the call completes before it returns.
            let status = unsafe {
                NtQueryDirectoryFile(
                    h,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut iosb,
                    buf.as_mut_ptr().cast(),
                    (buf.len() * 8) as u32,
                    37, // FileIdBothDirectoryInformation
                    u8::from(single),
                    if pattern.is_some() {
                        &mut name_us
                    } else {
                        std::ptr::null_mut()
                    },
                    u8::from(call == 0),
                )
            } as u32;
            if status == STATUS_NO_MORE_FILES && call > 0 {
                return Ok(entries);
            }
            if status >= 0x8000_0000 {
                return Err(status);
            }
            // SAFETY: plain bytes of the `u64` storage.
            let bytes =
                unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), buf.len() * 8) };
            let mut at = 0usize;
            loop {
                entries.push(DotListed {
                    name: utf16_at(bytes, at + 104, u32_at(bytes, at + 60) as usize),
                    attributes: u32_at(bytes, at + 56),
                    size: u64_at(bytes, at + 40),
                    allocation: u64_at(bytes, at + 48),
                    times: [
                        u64_at(bytes, at + 8),
                        u64_at(bytes, at + 24),
                        u64_at(bytes, at + 32),
                    ],
                    file_id: u64_at(bytes, at + 96),
                });
                let next = u32_at(bytes, at) as usize;
                if next == 0 {
                    break;
                }
                at += next;
            }
            if entries.len() > MOST {
                return Err(0xFFFF_FFFE);
            }
        }
        Ok(entries)
    }

    /// [`print_result`] of a directory query, whose failure is an `NTSTATUS`
    /// (printed in hexadecimal).
    fn print_dir_query(key: &str, result: Result<String, u32>) {
        match result {
            Err(status) => println!("{key}=ERR:{status:#010x}"),
            ok => print_result(key, ok),
        }
    }

    /// The order of a listing as `dots` reports it: `.` and `..` where they
    /// are listed, every run of other names as one `*`, joined with `,`.
    fn dot_sequence<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
        let mut out: Vec<&str> = Vec::new();
        for name in names {
            let item = if matches!(name, "." | "..") {
                name
            } else {
                "*"
            };
            if !(item == "*" && out.last() == Some(&"*")) {
                out.push(item);
            }
        }
        out.join(",")
    }

    /// Which object `value` is the value of: `self` (the directory's own
    /// open reports it), `parent` (its parent's open does), `self=parent`
    /// (both do), `zero`, or `other`.
    fn dot_relation<T: PartialEq + Default>(
        value: &T,
        own: Option<&T>,
        parent: Option<&T>,
    ) -> &'static str {
        match (Some(value) == own, Some(value) == parent) {
            (true, true) => "self=parent",
            (true, false) => "self",
            (false, true) => "parent",
            _ if *value == T::default() => "zero",
            _ => "other",
        }
    }

    /// `.` / `..` entry `name` of a listing, as `dots` reports it: its
    /// attributes, size and allocation size, and whose file id and times it
    /// carries ([`dot_relation`]); `none` when the listing has no such entry.
    fn dot_entry(
        entries: &[DotListed],
        name: &str,
        own: Option<&DotOwner>,
        parent: Option<&DotOwner>,
    ) -> String {
        let Some(e) = entries.iter().find(|e| e.name == name) else {
            return "none".to_string();
        };
        format!(
            "attrs={:#x},size={}/{},id={},times={}",
            e.attributes,
            e.size,
            e.allocation,
            dot_relation(&e.file_id, own.map(|o| &o.index), parent.map(|p| &p.index)),
            dot_relation(&e.times, own.map(|o| &o.times), parent.map(|p| &p.times)),
        )
    }

    /// The names `FindFirstFileW` / `FindNextFileW` (or, `narrow`, the `A`
    /// pair) list for `pattern`, in their order, and the `.` / `..` entries'
    /// attributes, sizes and (creation, last-write) times.
    #[allow(clippy::type_complexity)]
    fn dot_find(pattern: &str, narrow: bool) -> Result<Vec<(String, u32, u64, [u64; 2])>, u32> {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn FindNextFileA(find: HANDLE, data: *mut core::ffi::c_void) -> i32;
        }
        // WIN32_FIND_DATA{W,A}: the attributes @0, the creation, access and
        // write times @4/@12/@20, the size @28 (high) / @32 (low), the name
        // @44 — 260 UTF-16 units or 260 ANSI bytes.
        let mut data = [0u64; 75];
        let wide = to_wide(pattern);
        let ansi: Vec<u8> = pattern.bytes().chain(std::iter::once(0)).collect();
        // SAFETY: both names are NUL-terminated; `data` is writable for the
        // 592 bytes of a WIN32_FIND_DATAW (and the 320 of an A one).
        let h = unsafe {
            if narrow {
                FindFirstFileA(ansi.as_ptr(), data.as_mut_ptr().cast())
            } else {
                FindFirstFileW(wide.as_ptr(), data.as_mut_ptr().cast())
            }
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(last_error());
        }
        let mut out = Vec::new();
        loop {
            // SAFETY: plain bytes of the `u64` storage.
            let bytes = unsafe { std::slice::from_raw_parts(data.as_ptr().cast::<u8>(), 600) };
            let name = if narrow {
                let raw = &bytes[44..44 + 260];
                let len = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
                String::from_utf8_lossy(&raw[..len]).into_owned()
            } else {
                let len = (0..260)
                    .position(|i| bytes[44 + 2 * i] == 0 && bytes[45 + 2 * i] == 0)
                    .unwrap_or(260);
                utf16_at(bytes, 44, len * 2)
            };
            out.push((
                name,
                u32_at(bytes, 0),
                (u64::from(u32_at(bytes, 28)) << 32) | u64::from(u32_at(bytes, 32)),
                [u64_at(bytes, 4), u64_at(bytes, 20)],
            ));
            // SAFETY: `h` is a live find handle; `data` is writable.
            let more = unsafe {
                if narrow {
                    FindNextFileA(h, data.as_mut_ptr().cast())
                } else {
                    FindNextFileW(h, data.as_mut_ptr().cast())
                }
            };
            if more == 0 || out.len() > 100_000 {
                break;
            }
        }
        // SAFETY: closes the find handle opened above.
        unsafe { FindClose(h) };
        Ok(out)
    }

    /// `dots <key> <label>=<path>…` — the `.` and `..` entries of each
    /// directory's listing, as NTFS and ReFS list them in every directory
    /// but a volume root (`Local-Sandboxing-on-Windows.md` § 1.2; a wildcard
    /// find of an empty directory succeeds with them,
    /// <https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-findfirstfilew>).
    /// Keys `<key>_<label>_…`:
    ///
    /// * `FIND`, `FINDA` — the order `FindFirstFileW` / `FindFirstFileA` of
    ///   `<path>\*` lists in ([`dot_sequence`]), `FIND_DOT`, `FIND_DOTDOT`
    ///   — those finds' `.` and `..` entries: attributes, size and whose
    ///   creation and write times they carry;
    /// * `NT`, `NT_SINGLE` — the order a `FileIdBothDirectoryInformation`
    ///   scan lists in, filling the buffer and one entry per call;
    ///   `DOT`, `DOTDOT` — its `.` and `..` entries ([`dot_entry`]);
    /// * `NOMATCH` — the statuses of the query that starts a scan for a
    ///   pattern nothing matches and of the one after it;
    /// * `PAT_<p>` — what a scan for the pattern `.` (`DOT`), `..`
    ///   (`DOTDOT`), `?` (`Q`), `.*` (`DOTSTAR`) or `*.*`
    ///   (`STARDOTSTAR`) lists, or its first status.
    ///
    /// `<label>=removed:<path>` opens the directory, removes it
    /// (`RemoveDirectoryW`, `<…>_RMDIR`) and lists it through the open:
    /// `NT`, `NT_SINGLE`, `DOT`, `DOTDOT` and `NOMATCH`.
    fn dots(key: &str, items: &[String]) {
        for item in items {
            let Some((label, spec)) = item.split_once('=') else {
                continue;
            };
            let k = |what: &str| format!("{key}_{label}_{what}");
            let (path, removed) = match spec.strip_prefix("removed:") {
                Some(path) => (path, true),
                None => (spec, false),
            };
            let parent = dot_owner(&dot_parent(path)).ok();
            let access = FILE_LIST_DIRECTORY_ | FILE_READ_ATTRIBUTES_ | SYNCHRONIZE_;
            // Every scan on a handle of its own: a handle's search pattern is
            // the one its first query gave, and only that query reports that
            // nothing matched (`STATUS_NO_SUCH_FILE`).
            let open_dir = || open_with(path, access, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS_);
            let (scan, single, nomatch) = (open_dir(), open_dir(), open_dir());
            let own = if removed {
                let wide = to_wide(path);
                // SAFETY: `wide` is NUL-terminated.
                print_result(
                    &k("RMDIR"),
                    bool_result(unsafe { RemoveDirectoryW(wide.as_ptr()) }),
                );
                // What the open of the removed directory reports.
                scan.as_ref().ok().and_then(|h| dot_owner_of_handle(*h).ok())
            } else {
                dot_owner(path).ok()
            };
            let listed = scan.and_then(|h| {
                let entries = dot_scan(h, None, false);
                // SAFETY: closes the handle opened above.
                unsafe { CloseHandle(h) };
                entries
            });
            print_dir_query(
                &k("NT"),
                listed
                    .as_ref()
                    .map(|e| dot_sequence(e.iter().map(|e| e.name.as_str())))
                    .map_err(|e| *e),
            );
            print_dir_query(
                &k("NT_SINGLE"),
                single.and_then(|h| {
                    let entries = dot_scan(h, None, true);
                    // SAFETY: closes the handle opened above.
                    unsafe { CloseHandle(h) };
                    entries.map(|e| dot_sequence(e.iter().map(|e| e.name.as_str())))
                }),
            );
            let entries = listed.unwrap_or_default();
            println!(
                "{}={}",
                k("DOT"),
                dot_entry(&entries, ".", own.as_ref(), parent.as_ref())
            );
            println!(
                "{}={}",
                k("DOTDOT"),
                dot_entry(&entries, "..", own.as_ref(), parent.as_ref())
            );
            print_result(
                &k("NOMATCH"),
                nomatch.and_then(|h| {
                    let statuses = nt_query_twice_handle(h, "zz-none*");
                    // SAFETY: closes the handle opened above.
                    unsafe { CloseHandle(h) };
                    statuses
                }),
            );
            if removed {
                continue;
            }
            let pattern = format!(r"{}\*", path.trim_end_matches('\\'));
            for (what, narrow) in [("FIND", false), ("FINDA", true)] {
                let found = dot_find(&pattern, narrow);
                print_result(
                    &k(what),
                    found
                        .as_ref()
                        .map(|f| dot_sequence(f.iter().map(|e| e.0.as_str())))
                        .map_err(|e| *e),
                );
                if narrow {
                    continue;
                }
                let found = found.unwrap_or_default();
                for (entry, name) in [("FIND_DOT", "."), ("FIND_DOTDOT", "..")] {
                    let value = match found.iter().find(|e| e.0 == name) {
                        Some((_, attributes, size, times)) => {
                            let pick = |o: &DotOwner| [o.times[0], o.times[1]];
                            format!(
                                "attrs={attributes:#x},size={size},times={}",
                                dot_relation(
                                    times,
                                    own.as_ref().map(pick).as_ref(),
                                    parent.as_ref().map(pick).as_ref()
                                )
                            )
                        }
                        None => "none".to_string(),
                    };
                    println!("{}={value}", k(entry));
                }
            }
            for (what, pattern) in [
                ("PAT_DOT", "."),
                ("PAT_DOTDOT", ".."),
                ("PAT_Q", "?"),
                ("PAT_DOTSTAR", ".*"),
                ("PAT_STARDOTSTAR", "*.*"),
            ] {
                print_dir_query(
                    &k(what),
                    with_handle(
                        path,
                        access,
                        OPEN_EXISTING,
                        FILE_FLAG_BACKUP_SEMANTICS_,
                        |h| dot_scan(h, Some(pattern), false),
                    )
                    .map(|e| dot_sequence(e.iter().map(|e| e.name.as_str()))),
                );
            }
        }
    }

    fn require_guard() -> bool {
        if alias_guard_version().is_some() {
            true
        } else {
            println!("ALIAS_GUARD=absent");
            false
        }
    }

    /// The separator between the calls of a `batch`.
    const BATCH_SEPARATOR: &str = ";";

    /// Split the arguments of `batch` into its calls, at each
    /// [`BATCH_SEPARATOR`]; empty calls (two separators in a row, a leading
    /// or trailing one) are dropped.
    pub(super) fn batch_calls(args: &[String]) -> Vec<&[String]> {
        args.split(|a| a == BATCH_SEPARATOR).filter(|call| !call.is_empty()).collect()
    }

    /// `batch`: run each call of [`batch_calls`] through [`run`] in this
    /// process. Every call runs; the result is the first failing call's exit
    /// status, or success.
    fn batch(program: &str, args: &[String]) -> std::process::ExitCode {
        let mut status = std::process::ExitCode::SUCCESS;
        let mut failed = false;
        for call in batch_calls(args) {
            if call[0] == "batch" {
                eprintln!("drive_alias_probe batch: a batch does not nest");
                return std::process::ExitCode::from(2);
            }
            let mut argv = Vec::with_capacity(call.len() + 1);
            argv.push(program.to_string());
            argv.extend(call.iter().cloned());
            let code = run(&argv);
            if !failed && code != std::process::ExitCode::SUCCESS {
                status = code;
                failed = true;
            }
        }
        status
    }

    pub(super) fn main() -> std::process::ExitCode {
        let args: Vec<String> = std::env::args().collect();
        run(&args)
    }

    /// One invocation: `args[0]` is the program, `args[1]` the subcommand.
    fn run(args: &[String]) -> std::process::ExitCode {
        let arg = |i: usize| args.get(i).cloned().unwrap_or_default();
        match arg(1).as_str() {
            "batch" => batch(&arg(0), args.get(2..).unwrap_or_default()),
            "guard" => match alias_guard_version() {
                Some(v) => {
                    println!("ALIAS_GUARD=present version={v}");
                    std::process::ExitCode::SUCCESS
                }
                None => {
                    println!("ALIAS_GUARD=absent");
                    std::process::ExitCode::from(3)
                }
            },
            "define" => {
                if !require_guard() {
                    return std::process::ExitCode::from(3);
                }
                let flags = u32::from_str_radix(arg(3).trim_start_matches("0x"), 16).unwrap_or(0);
                let letter = to_wide(&arg(4));
                let target = arg(5);
                let target_w = to_wide(&target);
                let target_ptr = if target == "-" {
                    std::ptr::null()
                } else {
                    target_w.as_ptr()
                };
                // SAFETY: both strings are NUL-terminated (or the target null).
                let ok = unsafe { DefineDosDeviceW(flags, letter.as_ptr(), target_ptr) };
                print_result(&arg(2), bool_result(ok));
                std::process::ExitCode::SUCCESS
            }
            "query" => {
                print_result(&arg(2), query(&arg(3)));
                std::process::ExitCode::SUCCESS
            }
            "volume" => {
                volume(&arg(2), &arg(3), &arg(4));
                std::process::ExitCode::SUCCESS
            }
            "features" => {
                features(&arg(2), &arg(3));
                std::process::ExitCode::SUCCESS
            }
            "identity" => {
                identity(&arg(2), args.get(3..).unwrap_or_default());
                std::process::ExitCode::SUCCESS
            }
            "by-name" => {
                by_name(&arg(2), args.get(3..).unwrap_or_default());
                std::process::ExitCode::SUCCESS
            }
            "listing-access" => {
                listing_access(&arg(2), &arg(3));
                std::process::ExitCode::SUCCESS
            }
            "times" => {
                match times_by_name(&arg(3)) {
                    Ok(times) => println!("{}={times}", arg(2)),
                    Err(e) => println!("{}={e}", arg(2)),
                }
                std::process::ExitCode::SUCCESS
            }
            "crt" => {
                crt(&arg(2), &arg(3));
                std::process::ExitCode::SUCCESS
            }
            "meta" => {
                meta(&arg(2), &arg(3));
                std::process::ExitCode::SUCCESS
            }
            "create2" => {
                create2(&arg(2), &arg(3));
                std::process::ExitCode::SUCCESS
            }
            "handoff" => {
                handoff(&arg(2), &arg(3));
                std::process::ExitCode::SUCCESS
            }
            "pull-handle" => {
                pull_handle(&arg(2), &arg(3), &arg(4));
                std::process::ExitCode::SUCCESS
            }
            "handoff-move" => {
                handoff_move(&arg(2), &arg(3), &arg(4));
                std::process::ExitCode::SUCCESS
            }
            "handoff-delete" => {
                handoff_delete(&arg(2), &arg(3));
                std::process::ExitCode::SUCCESS
            }
            "handoff-link" => {
                handoff_link(args.get(2..).unwrap_or_default());
                std::process::ExitCode::SUCCESS
            }
            "link-handle" => {
                link_handle(&arg(2), args.get(3..).unwrap_or_default());
                std::process::ExitCode::SUCCESS
            }
            "hold-handle" => {
                hold_handle(&arg(2), &arg(3), &arg(4));
                std::process::ExitCode::SUCCESS
            }
            "delete-pending" => {
                delete_pending(&arg(2), &arg(3));
                std::process::ExitCode::SUCCESS
            }
            "surviving-handle" => {
                surviving_handle(&arg(2), &arg(3));
                std::process::ExitCode::SUCCESS
            }
            "dots" => {
                dots(&arg(2), args.get(3..).unwrap_or_default());
                std::process::ExitCode::SUCCESS
            }
            "pending-reads" => {
                pending_reads(
                    &arg(2),
                    &arg(3),
                    &arg(4),
                    arg(5) == "D",
                    PendingState::from_arg(&arg(6)),
                );
                std::process::ExitCode::SUCCESS
            }
            "keep-open" => {
                keep_open(&arg(2), &arg(3), &arg(4));
                std::process::ExitCode::SUCCESS
            }
            "mark-close" => {
                mark_close(&arg(2), &arg(3), &arg(4));
                std::process::ExitCode::SUCCESS
            }
            "handle-identity" => {
                let warm = args.get(4).zip(args.get(5));
                handle_identity(
                    &arg(2),
                    &arg(3),
                    warm.map(|(p, e)| (p.as_str(), e.as_str())),
                );
                std::process::ExitCode::SUCCESS
            }
            "link" => {
                link(&arg(2), &arg(3));
                std::process::ExitCode::SUCCESS
            }
            "list" => {
                print_result(&arg(2), list(&arg(3)).map(|names| names.join(",")));
                std::process::ExitCode::SUCCESS
            }
            "rename" => {
                let (from, to) = (to_wide(&arg(3)), to_wide(&arg(4)));
                // SAFETY: both names are NUL-terminated.
                print_result(
                    &arg(2),
                    bool_result(unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) }),
                );
                std::process::ExitCode::SUCCESS
            }
            "delete" => {
                let wide = to_wide(&arg(3));
                // SAFETY: `wide` is NUL-terminated.
                print_result(&arg(2), bool_result(unsafe { DeleteFileW(wide.as_ptr()) }));
                std::process::ExitCode::SUCCESS
            }
            "rmdir" => {
                let wide = to_wide(&arg(3));
                // SAFETY: `wide` is NUL-terminated.
                print_result(
                    &arg(2),
                    bool_result(unsafe { RemoveDirectoryW(wide.as_ptr()) }),
                );
                std::process::ExitCode::SUCCESS
            }
            "missing" => {
                missing(&arg(2), &arg(3), &arg(4));
                std::process::ExitCode::SUCCESS
            }
            "mkdir" => {
                let wide = to_wide(&arg(3));
                // SAFETY: `wide` is NUL-terminated; no security attributes.
                print_result(
                    &arg(2),
                    bool_result(unsafe { CreateDirectoryW(wide.as_ptr(), std::ptr::null()) }),
                );
                std::process::ExitCode::SUCCESS
            }
            "rmdir-disposition" => {
                rmdir_disposition(&arg(2), &arg(3), &arg(4));
                std::process::ExitCode::SUCCESS
            }
            "read" => {
                print_result(&arg(2), read_file(&arg(3)));
                std::process::ExitCode::SUCCESS
            }
            "open" => {
                for case in args.get(2..).unwrap_or_default().chunks(3) {
                    let [key, path, how] = case else {
                        eprintln!("drive_alias_probe open: an incomplete case {case:?}");
                        return std::process::ExitCode::from(2);
                    };
                    if how.as_str() == "WRITE" {
                        print_result(key, write_file(path, b"BRANCH").map(|()| String::new()));
                    } else if how.as_str() == "READ" {
                        print_result(key, read_file(path));
                    } else {
                        open_reporting(key, path, how);
                    }
                }
                std::process::ExitCode::SUCCESS
            }
            "replace" => {
                let attributes =
                    u32::from_str_radix(arg(5).trim_start_matches("0x"), 16).unwrap_or(0);
                replace(&arg(2), &arg(3), &arg(4), attributes, arg(6).as_bytes());
                std::process::ExitCode::SUCCESS
            }
            "attrs" => {
                let step = arg(2);
                for item in args.get(3..).unwrap_or_default() {
                    if let Some((prefix, path)) = item.split_once('=') {
                        attrs(&format!("{prefix}_{step}"), path);
                    }
                }
                std::process::ExitCode::SUCCESS
            }
            "setattrs" => {
                for item in args.get(2..).unwrap_or_default() {
                    let parts: Vec<&str> = item.splitn(4, '=').collect();
                    if let [prefix, how, attributes, path] = parts[..] {
                        let attributes =
                            u32::from_str_radix(attributes.trim_start_matches("0x"), 16)
                                .unwrap_or(0);
                        setattrs(&format!("{prefix}_SET"), path, how, attributes);
                    }
                }
                std::process::ExitCode::SUCCESS
            }
            "semantics" => {
                for item in args.get(2..).unwrap_or_default() {
                    if let Some((prefix, path)) = item.split_once('=') {
                        semantics(&format!("{prefix}_SEM"), path);
                    }
                }
                std::process::ExitCode::SUCCESS
            }
            "write" => {
                print_result(
                    &arg(2),
                    write_file(&arg(3), arg(4).as_bytes()).map(|()| String::new()),
                );
                std::process::ExitCode::SUCCESS
            }
            "ops" => {
                ops(&arg(2), &arg(3));
                std::process::ExitCode::SUCCESS
            }
            "sequence" => {
                if !require_guard() {
                    return std::process::ExitCode::from(3);
                }
                let (key, letter, target, subst) = (arg(2), arg(3), arg(4), arg(5));
                // Look at the letter while it names nothing.
                print_result(
                    &format!("{key}_BEFORE"),
                    read_file(&format!(r"{letter}\seed.txt")),
                );
                // Another process defines it.
                print_result(
                    &format!("{key}_SUBST"),
                    run_child(&subst, &format!("{letter} \"{target}\""))
                        .map(|c| format!("exit={c}")),
                );
                // This process uses it.
                print_result(
                    &format!("{key}_WRITE"),
                    write_file(&format!(r"{letter}\{key}.txt"), key.as_bytes())
                        .map(|()| String::new()),
                );
                std::process::ExitCode::SUCCESS
            }
            "nt-link" => {
                if !require_guard() {
                    return std::process::ExitCode::from(3);
                }
                let (key, letter, target) = (arg(2), arg(3), arg(4));
                match nt_create_drive_link(&letter, &target) {
                    Ok(handle) => {
                        println!("{key}=OK");
                        print_result(
                            &format!("{key}_READ"),
                            read_file(&format!(r"{letter}\seed.txt")),
                        );
                        // SAFETY: closes the link handle created above.
                        unsafe { CloseHandle(handle) };
                    }
                    Err(status) => println!("{key}=ERR:{status:#010x}"),
                }
                std::process::ExitCode::SUCCESS
            }
            other => {
                eprintln!("drive_alias_probe: unknown subcommand {other:?}");
                std::process::ExitCode::from(2)
            }
        }
    }
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::win::batch_calls;

    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(str::to_string).collect()
    }

    /// Each `;`-separated call of a `batch` is one invocation's arguments,
    /// in order, its subcommand first.
    #[test]
    #[serial_test::parallel(env)]
    fn a_batch_is_split_into_its_calls_at_each_separator() {
        let args = words("rmdir K1 a ; list K2 b ; open K3 c CREATE_NEW");
        let calls = batch_calls(&args);
        assert_eq!(
            calls,
            vec![
                &words("rmdir K1 a")[..],
                &words("list K2 b")[..],
                &words("open K3 c CREATE_NEW")[..],
            ]
        );
    }

    /// A leading, trailing or doubled separator makes no empty call, so a
    /// script that builds the list with a separator after every call runs
    /// exactly its calls.
    #[test]
    #[serial_test::parallel(env)]
    fn empty_calls_are_dropped() {
        let args = words("; read K1 a ; ; delete K2 b ;");
        assert_eq!(
            batch_calls(&args),
            vec![&words("read K1 a")[..], &words("delete K2 b")[..]]
        );
        assert!(batch_calls(&[]).is_empty());
    }
}

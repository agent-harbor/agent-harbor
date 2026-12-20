// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-owned drive-letter aliases (`Local-Sandboxing-on-Windows.md`
//! § 1.2, § 5.8; milestone M5 of
//! `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org`).
//!
//! A process inside the sandbox that runs `subst X: C:\work`, or calls
//! `DefineDosDevice` itself, gets the alias in the session's **private**
//! device map — the directory the launcher created and binds every sandboxed
//! process to — never in the host's. The alias belongs to the session, not to
//! the process that asked: it stays usable after that process exits, exactly
//! as a `subst` drive does on a normal system, and it is removed at teardown.
//!
//! # Why the launcher owns it
//!
//! A symbolic link in an object directory is a *temporary* object unless it
//! was created `OBJ_PERMANENT` (which needs `SeCreatePermanentPrivilege`):
//! its name is unlinked when the last handle to it closes. That is the rule
//! [`crate::device_map_per_process::DeviceMapHandles`] documents for the
//! launcher's own drive-letter redirects, and it applies here unchanged. So
//! an alias needs a handle held for as long as the session lives, by a
//! process that lives that long — the launcher, which already holds the
//! private directory and its redirect entries for exactly that span
//! (`run_in_job_object_with_dlls_and_device_map`, until the job is drained).
//! The broker is that holder: it creates each alias with the same primitive
//! the launcher uses for its own entries and keeps the handle until it is
//! removed or the session ends.
//!
//! The shim's `DefineDosDevice` hook reaches the broker over a named pipe
//! published in [`ah_win_device_map::alias::ENV_ALIAS_BROKER_PIPE`]
//! (protocol: [`ah_win_device_map::alias::AliasRequest`]). Only processes in
//! the session's job object are served.
//!
//! # What it does, and where it differs from CSRSS
//!
//! `DefineDosDevice` semantics as documented
//! (<https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-definedosdevicew>):
//! a definition is pushed on top of the letter's earlier ones; a removal
//! takes the most recent, or the one matching a target (by prefix, or
//! exactly with `DDD_EXACT_MATCH_ON_REMOVE`); `QueryDosDevice` reports every
//! definition, newest first. A DOS target is stored as its NT path
//! (`C:\work` → `\??\C:\work`), as `DefineDosDevice` stores it.
//!
//! Two deliberate differences, both for isolation:
//!
//! * The letters the launcher itself redirects (§ 5.8) cannot be redefined or
//!   removed — that would take the safety net away for the whole session.
//!   Refused with `ERROR_ACCESS_DENIED`.
//! * A raw target is kept only in a form that resolves **through the
//!   session's device map**: `\??\X:\…` or `\??\UNC\…`. A device or volume
//!   spelling (`\Device\HarddiskVolume3\work`, `\??\Volume{…}\work`,
//!   `\GLOBAL??\C:\work`) is rewritten to the drive letter that volume has on
//!   the host (`\??\C:\work`); one that has no drive letter is refused with
//!   `ERROR_ACCESS_DENIED`. A device spelling would reach the volume past the
//!   § 5.8 redirect of its drive letter, and the classifier could not name
//!   what is behind it (§ 5.11).
//!
//! After every change the broker bumps a generation counter in a named
//! section ([`ah_win_device_map::alias::ENV_ALIAS_GENERATION`]); the shim's
//! cache of what each letter resolves to is valid only for one generation.

use std::collections::BTreeMap;

use ah_win_device_map::alias::{
    DDD_EXACT_MATCH_ON_REMOVE, DDD_LUID_BROADCAST_DRIVE, DDD_NO_BROADCAST_SYSTEM,
    DDD_RAW_TARGET_PATH, DDD_REMOVE_DEFINITION,
};

/// `ERROR_FILE_NOT_FOUND` — removing a definition that does not exist.
pub const ERROR_FILE_NOT_FOUND: u32 = 2;
/// `ERROR_ACCESS_DENIED`.
pub const ERROR_ACCESS_DENIED: u32 = 5;
/// `ERROR_SHARING_VIOLATION` — the old link is still held open elsewhere.
pub const ERROR_SHARING_VIOLATION: u32 = 32;
/// `ERROR_INVALID_PARAMETER`.
pub const ERROR_INVALID_PARAMETER: u32 = 87;
/// `ERROR_ALREADY_EXISTS`.
pub const ERROR_ALREADY_EXISTS: u32 = 183;

/// Every flag `DefineDosDevice` documents.
const KNOWN_FLAGS: u32 = DDD_RAW_TARGET_PATH
    | DDD_REMOVE_DEFINITION
    | DDD_EXACT_MATCH_ON_REMOVE
    | DDD_NO_BROADCAST_SYSTEM
    | DDD_LUID_BROADCAST_DRIVE;

/// The definitions the session made, per letter, newest first.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AliasTable {
    stacks: BTreeMap<char, Vec<String>>,
}

impl AliasTable {
    /// The definitions of `letter`, newest first (empty when it has none).
    pub fn targets(&self, letter: char) -> &[String] {
        self.stacks.get(&letter).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Push `target` on `letter`; the letter's definitions afterwards.
    /// `exclusive` refuses a letter that already has one.
    pub fn define(
        &mut self,
        letter: char,
        target: String,
        exclusive: bool,
    ) -> Result<Vec<String>, u32> {
        let stack = self.stacks.entry(letter).or_default();
        if exclusive && !stack.is_empty() {
            return Err(ERROR_ALREADY_EXISTS);
        }
        stack.insert(0, target);
        Ok(stack.clone())
    }

    /// Remove one definition of `letter`: the most recent when `target` is
    /// `None`, else the most recent one `target` names — exactly (`exact`),
    /// or as a prefix, case-insensitively, as `DefineDosDevice` matches.
    /// The letter's definitions afterwards.
    pub fn remove(
        &mut self,
        letter: char,
        target: Option<&str>,
        exact: bool,
    ) -> Result<Vec<String>, u32> {
        let stack = self.stacks.get_mut(&letter).ok_or(ERROR_FILE_NOT_FOUND)?;
        let index = match target {
            None => 0,
            Some(t) => {
                let t = t.to_lowercase();
                stack
                    .iter()
                    .position(|entry| {
                        let entry = entry.to_lowercase();
                        if exact {
                            entry == t
                        } else {
                            entry.starts_with(&t)
                        }
                    })
                    .ok_or(ERROR_FILE_NOT_FOUND)?
            }
        };
        if index >= stack.len() {
            return Err(ERROR_FILE_NOT_FOUND);
        }
        stack.remove(index);
        let remaining = stack.clone();
        if remaining.is_empty() {
            self.stacks.remove(&letter);
        }
        Ok(remaining)
    }

    /// Every letter that has a definition.
    pub fn letters(&self) -> Vec<char> {
        self.stacks.keys().copied().collect()
    }
}

/// Is `p` a DOS drive path (`X:` or `X:\…`)?
fn is_drive_path(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b.len() == 2 || b[2] == b'\\')
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    (s.len() >= prefix.len()
        && s.is_char_boundary(prefix.len())
        && s[..prefix.len()].eq_ignore_ascii_case(prefix))
    .then(|| &s[prefix.len()..])
}

/// The NT form `DefineDosDevice` stores for an absolute DOS `path`:
/// `C:\work` → `\??\C:\work`, `\\server\share` → `\??\UNC\server\share`,
/// `\\?\C:\work` → `\??\C:\work`. `None` for anything that is not a drive or
/// UNC path.
pub fn dos_target_to_nt(path: &str) -> Option<String> {
    let p = path.replace('/', "\\");
    if let Some(rest) = strip_prefix_ci(&p, r"\\?\").or_else(|| strip_prefix_ci(&p, r"\\.\")) {
        if is_drive_path(rest) {
            return Some(format!(r"\??\{rest}"));
        }
        if let Some(unc) = strip_prefix_ci(rest, r"UNC\") {
            return (!unc.is_empty()).then(|| format!(r"\??\UNC\{unc}"));
        }
        return None;
    }
    if let Some(unc) = p.strip_prefix(r"\\") {
        return (!unc.is_empty() && !unc.starts_with('\\')).then(|| format!(r"\??\UNC\{unc}"));
    }
    is_drive_path(&p).then(|| format!(r"\??\{p}"))
}

/// The target an alias is stored with — see the module docs.
///
/// `resolve_volume` maps a volume spelling (`\Device\HarddiskVolume3\work`,
/// `Volume{…}\work`) to the DOS path it has on the host (`C:\work`, or a
/// `\\server\share\…` UNC path), or `None`.
///
/// Errors: `ERROR_INVALID_PARAMETER` for an empty or malformed target,
/// `ERROR_ACCESS_DENIED` for a raw target that cannot be expressed through
/// the session's device map.
pub fn normalize_alias_target(
    flags: u32,
    target: &str,
    resolve_volume: &dyn Fn(&str) -> Option<String>,
) -> Result<String, u32> {
    if target.is_empty() {
        return Err(ERROR_INVALID_PARAMETER);
    }
    if flags & DDD_RAW_TARGET_PATH == 0 {
        return dos_target_to_nt(target).ok_or(ERROR_INVALID_PARAMETER);
    }
    raw_target_to_nt(target, resolve_volume, 0).ok_or(ERROR_ACCESS_DENIED)
}

fn raw_target_to_nt(
    target: &str,
    resolve_volume: &dyn Fn(&str) -> Option<String>,
    depth: u8,
) -> Option<String> {
    if depth > 4 {
        return None;
    }
    let via_volume =
        |spelling: &str| resolve_volume(spelling).and_then(|dos| dos_target_to_nt(&dos));
    for prefix in [r"\??\", r"\DosDevices\", r"\GLOBAL??\"] {
        if let Some(rest) = strip_prefix_ci(target, prefix) {
            if is_drive_path(rest) {
                return Some(format!(r"\??\{rest}"));
            }
            if let Some(unc) = strip_prefix_ci(rest, r"UNC\") {
                return (!unc.is_empty()).then(|| format!(r"\??\UNC\{unc}"));
            }
            if let Some(below) = strip_prefix_ci(rest, r"GLOBALROOT\") {
                return raw_target_to_nt(&format!(r"\{below}"), resolve_volume, depth + 1);
            }
            if strip_prefix_ci(rest, "Volume{").is_some() {
                return via_volume(rest);
            }
            return None;
        }
    }
    if strip_prefix_ci(target, r"\Device\").is_some() {
        return via_volume(target);
    }
    None
}

/// The DOS path of a volume spelling, given the host's drive letters as
/// `(letter, first QueryDosDevice target)` pairs and its UNC device prefix:
/// `\Device\HarddiskVolume3\work` → `C:\work` when `C:` names
/// `\Device\HarddiskVolume3`; `\Device\Mup\server\share` →
/// `\\server\share`. Only letters whose target is a device (not a `subst`
/// onto another path) are considered.
pub fn device_path_to_dos(path: &str, letters: &[(char, String)]) -> Option<String> {
    if let Some(unc) = strip_prefix_ci(path, r"\Device\Mup\") {
        return (!unc.is_empty()).then(|| format!(r"\\{unc}"));
    }
    for (letter, device) in letters {
        if strip_prefix_ci(device, r"\Device\").is_none() {
            continue;
        }
        if let Some(rest) = strip_prefix_ci(path, device) {
            if rest.is_empty() || rest.starts_with('\\') {
                return Some(format!("{letter}:{rest}"));
            }
        }
    }
    None
}

/// What [`plan_request`] decided: the letter's definitions afterwards, or
/// nothing to change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AliasPlan {
    /// Re-create the letter's link with these targets (newest first), or
    /// remove it when empty.
    Apply(Vec<String>),
    /// A request that changes nothing (`DDD_LUID_BROADCAST_DRIVE`).
    Nothing,
}

/// Validate and apply `request` to `table` (the decision half of the broker,
/// free of NT calls so every rule is unit-tested). On error `table` is
/// unchanged.
pub fn plan_request(
    table: &mut AliasTable,
    request: &ah_win_device_map::alias::AliasRequest,
    reserved: &[char],
    resolve_volume: &dyn Fn(&str) -> Option<String>,
) -> Result<AliasPlan, u32> {
    if request.flags & !KNOWN_FLAGS != 0 || !request.letter.is_ascii_uppercase() {
        return Err(ERROR_INVALID_PARAMETER);
    }
    if reserved.contains(&request.letter) {
        return Err(ERROR_ACCESS_DENIED);
    }
    if request.flags & DDD_LUID_BROADCAST_DRIVE != 0 {
        // A broadcast of a drive-letter change to the windows of a logon
        // session: inside the sandbox there is no one to tell, and nothing
        // to define.
        return Ok(AliasPlan::Nothing);
    }
    let target = request.target.as_deref().filter(|t| !t.is_empty());
    if request.flags & DDD_REMOVE_DEFINITION != 0 {
        let normalized = match target {
            Some(t) => Some(normalize_alias_target(request.flags, t, resolve_volume)?),
            None => None,
        };
        let exact = request.flags & DDD_EXACT_MATCH_ON_REMOVE != 0;
        return table.remove(request.letter, normalized.as_deref(), exact).map(AliasPlan::Apply);
    }
    let target = target.ok_or(ERROR_INVALID_PARAMETER)?;
    let normalized = normalize_alias_target(request.flags, target, resolve_volume)?;
    table
        .define(request.letter, normalized, request.exclusive)
        .map(AliasPlan::Apply)
}

#[cfg(windows)]
pub use native::DriveAliasBroker;

#[cfg(windows)]
mod native {
    use super::{
        AliasPlan, AliasTable, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER,
        ERROR_SHARING_VIOLATION,
    };
    use crate::device_map_per_process::{DeviceMapError, native as nt};
    use ah_win_device_map::alias::{AliasRequest, MAX_FRAME_BYTES};
    use std::collections::BTreeMap;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use windows_sys::Win32::Foundation::{
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_PIPE_CONNECTED, GetLastError,
        HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FlushFileBuffers,
        GetVolumePathNamesForVolumeNameW, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, QueryDosDeviceW,
        ReadFile, WriteFile,
    };
    use windows_sys::Win32::System::IO::CancelSynchronousIo;
    use windows_sys::Win32::System::JobObjects::IsProcessInJob;
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
        PAGE_READWRITE, UnmapViewOfFile,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    const STATUS_OBJECT_NAME_COLLISION: u32 = 0xC000_0035;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    /// A raw handle the broker owns, closed on drop.
    struct Owned(HANDLE);
    // SAFETY: a kernel handle is a process-wide value usable from any
    // thread; the pipe instances are used by the server thread only, and the
    // job handle is only passed to `IsProcessInJob`, which is thread-safe.
    unsafe impl Send for Owned {}
    // SAFETY: as above.
    unsafe impl Sync for Owned {}
    impl Drop for Owned {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                // SAFETY: the handle is owned and closed exactly once.
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    /// The generation counter's mapped view.
    struct Generation {
        _section: Owned,
        view: *mut AtomicU64,
    }
    // SAFETY: the view is an `AtomicU64` in shared memory.
    unsafe impl Send for Generation {}
    impl Generation {
        fn bump(&self) {
            // SAFETY: `view` points at the live, 8-byte-aligned mapped view.
            unsafe { (*self.view).fetch_add(1, Ordering::SeqCst) };
        }
    }
    impl Drop for Generation {
        fn drop(&mut self) {
            // SAFETY: unmaps the view this value mapped.
            unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.view.cast(),
                })
            };
        }
    }

    struct State {
        /// `None` once the broker is shut down: no more links are made.
        directory: Option<nt::Handle>,
        links: BTreeMap<char, nt::Handle>,
        table: AliasTable,
        reserved: Vec<char>,
        generation: Generation,
    }

    // SAFETY: `State` is only reached through `Shared::state`'s mutex; the
    // NT handles in it are process-wide values usable from any thread.
    unsafe impl Send for State {}

    struct Shared {
        stop: AtomicBool,
        job: Owned,
        state: Mutex<State>,
    }

    /// The session's alias broker. Created by the launcher before the first
    /// sandboxed process starts; dropping it removes every alias the session
    /// defined.
    pub struct DriveAliasBroker {
        pipe_name: String,
        generation_name: String,
        shared: Arc<Shared>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl std::fmt::Debug for DriveAliasBroker {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("DriveAliasBroker")
                .field("pipe_name", &self.pipe_name)
                .field("generation_name", &self.generation_name)
                .finish()
        }
    }

    impl DriveAliasBroker {
        /// Start the broker for the private directory `directory`
        /// (`\??\ah-sandbox-<session-id>`, created or opened here), refusing
        /// the drive letters in `reserved` (the launcher's own redirects),
        /// and serving only processes in `job`.
        ///
        /// # Safety
        ///
        /// `job` must be a live job-object handle for the duration of the
        /// call; the broker duplicates it and keeps its own reference.
        pub unsafe fn start(
            directory: &str,
            reserved: &[&str],
            job: HANDLE,
        ) -> Result<Self, String> {
            let dir = nt::create_or_open_directory(directory)
                .map_err(|e| format!("alias broker: cannot open {directory}: {e}"))?;
            let mut own_job: HANDLE = std::ptr::null_mut();
            // SAFETY: duplicates the caller's job handle into this process, so
            // the broker owns a reference that outlives the caller's.
            let ok = unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    job,
                    GetCurrentProcess(),
                    &mut own_job,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                )
            };
            if ok == 0 {
                return Err(format!(
                    "alias broker: DuplicateHandle(job): {}",
                    std::io::Error::last_os_error()
                ));
            }
            let job = Owned(own_job);
            let nonce = nonce();
            // Not the session id: it can be long enough (it embeds a path) to
            // overflow the 256-character pipe-name limit. The process id and
            // a random nonce are unique enough, and unguessable.
            let leaf = format!("ah-sandbox-alias-{}-{nonce:016x}", std::process::id());
            let pipe_name = format!(r"\\.\pipe\{leaf}");
            let generation_name = format!(r"Local\{leaf}");
            let generation = create_generation(&generation_name)?;
            let first = create_pipe_instance(&pipe_name, true)?;
            let reserved = reserved
                .iter()
                .filter_map(|d| ah_win_device_map::alias::drive_letter_of_device_name(d))
                .collect();
            let shared = Arc::new(Shared {
                stop: AtomicBool::new(false),
                job,
                state: Mutex::new(State {
                    directory: Some(dir),
                    links: BTreeMap::new(),
                    table: AliasTable::default(),
                    reserved,
                    generation,
                }),
            });
            let thread_shared = Arc::clone(&shared);
            let thread_pipe = pipe_name.clone();
            let thread = std::thread::Builder::new()
                .name("ah-drive-alias-broker".to_string())
                .spawn(move || serve(&thread_pipe, first, &thread_shared))
                .map_err(|e| format!("alias broker: spawn: {e}"))?;
            Ok(Self {
                pipe_name,
                generation_name,
                shared,
                thread: Some(thread),
            })
        }

        /// The pipe name to publish in
        /// [`ah_win_device_map::alias::ENV_ALIAS_BROKER_PIPE`].
        pub fn pipe_name(&self) -> &str {
            &self.pipe_name
        }

        /// The section name to publish in
        /// [`ah_win_device_map::alias::ENV_ALIAS_GENERATION`].
        pub fn generation_name(&self) -> &str {
            &self.generation_name
        }

        /// The letters the session has defined (for diagnostics and tests).
        pub fn defined_letters(&self) -> Vec<char> {
            self.shared.state.lock().map(|s| s.table.letters()).unwrap_or_default()
        }

        /// Serve one request directly (the pipe server's own path, exposed
        /// for tests): the Win32 error code the caller reports.
        pub fn handle(&self, request: &AliasRequest) -> u32 {
            handle_request(&self.shared, request)
        }
    }

    impl Drop for DriveAliasBroker {
        fn drop(&mut self) {
            self.shared.stop.store(true, Ordering::SeqCst);
            if let Some(thread) = self.thread.take() {
                // Wake the server: a blocked ConnectNamedPipe returns when a
                // client connects; a blocked read is cancelled.
                for _ in 0..50 {
                    if thread.is_finished() {
                        break;
                    }
                    wake(&self.pipe_name);
                    // SAFETY: the thread handle is live until `join`.
                    unsafe { CancelSynchronousIo(thread.as_raw_handle() as HANDLE) };
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                if thread.is_finished() {
                    let _ = thread.join();
                } else {
                    tracing::warn!(
                        target: "ah::sandbox::windows",
                        pipe = %self.pipe_name,
                        "drive-alias broker thread did not stop; removing the aliases anyway"
                    );
                }
            }
            // Remove every alias: closing the last handle to a temporary
            // symbolic link unlinks its name (see `DeviceMapHandles`).
            if let Ok(mut state) = self.shared.state.lock() {
                state.links.clear();
                state.table = AliasTable::default();
                state.directory = None;
            }
        }
    }

    fn nonce() -> u64 {
        use std::hash::{BuildHasher, Hasher};
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u32(std::process::id());
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default(),
        );
        h.finish()
    }

    fn create_generation(name: &str) -> Result<Generation, String> {
        let name_w = wide(name);
        // An explicit descriptor, as the broker's pipe has, so the shim in a
        // sandboxed workload opens the section whatever this process's
        // default DACL denies.
        let security = ah_ipc::UserAndSystemDescriptor::new()
            .map_err(|e| format!("alias broker: section descriptor: {e}"))?;
        let security_attributes = security.attributes();
        // SAFETY: a pagefile-backed section of 8 bytes, named `name`;
        // `security_attributes` names a descriptor that outlives the call.
        let section = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                &security_attributes,
                PAGE_READWRITE,
                0,
                8,
                name_w.as_ptr(),
            )
        };
        if section.is_null() {
            return Err(format!(
                "alias broker: CreateFileMappingW({name}): {}",
                std::io::Error::last_os_error()
            ));
        }
        let section = Owned(section);
        // SAFETY: maps the whole 8-byte section for writing.
        let view = unsafe { MapViewOfFile(section.0, FILE_MAP_WRITE, 0, 0, 8) };
        if view.Value.is_null() {
            return Err(format!(
                "alias broker: MapViewOfFile({name}): {}",
                std::io::Error::last_os_error()
            ));
        }
        let generation = Generation {
            _section: section,
            view: view.Value.cast(),
        };
        // Start at 1: the shim reads 0 only from a section it failed to map.
        generation.bump();
        Ok(generation)
    }

    fn create_pipe_instance(name: &str, first: bool) -> Result<Owned, String> {
        let name_w = wide(name);
        let mut open_mode = PIPE_ACCESS_DUPLEX;
        if first {
            // Fail rather than join a pipe someone else already created
            // under this (random) name.
            open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        // An explicit descriptor (SYSTEM and the launcher's user), never this process's default DACL, which the Windows state
        // hiding narrows.
        let security = ah_ipc::UserAndSystemDescriptor::new()
            .map_err(|e| format!("alias broker: pipe descriptor: {e}"))?;
        let security_attributes = security.attributes();
        // SAFETY: `name_w` is NUL-terminated; `security_attributes` names a
        // descriptor that outlives the call.
        let pipe = unsafe {
            CreateNamedPipeW(
                name_w.as_ptr(),
                open_mode,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                4096,
                4096,
                0,
                &security_attributes,
            )
        };
        if pipe == INVALID_HANDLE_VALUE {
            return Err(format!(
                "alias broker: CreateNamedPipeW({name}): {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(Owned(pipe))
    }

    /// Connect to the pipe and leave at once, to return a blocked
    /// `ConnectNamedPipe`.
    fn wake(name: &str) {
        let name_w = wide(name);
        // SAFETY: opens and closes a client end of our own pipe.
        let h = unsafe {
            CreateFileW(
                name_w.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if h != INVALID_HANDLE_VALUE {
            // SAFETY: closes the handle just opened.
            unsafe { CloseHandle(h) };
        }
    }

    fn serve(name: &str, first: Owned, shared: &Shared) {
        let mut current = first;
        loop {
            // SAFETY: `current` is a live server instance.
            let connected = unsafe { ConnectNamedPipe(current.0, std::ptr::null_mut()) } != 0
                || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
            if shared.stop.load(Ordering::SeqCst) {
                return;
            }
            // The next instance exists before this one is served, so a
            // client never finds the name missing.
            let next = match create_pipe_instance(name, false) {
                Ok(next) => next,
                Err(e) => {
                    tracing::warn!(target: "ah::sandbox::windows", error = %e, "drive-alias broker stopped");
                    return;
                }
            };
            if connected {
                serve_client(&current, shared);
            }
            current = next;
        }
    }

    fn read_exact(pipe: HANDLE, buf: &mut [u8]) -> bool {
        let mut done = 0usize;
        while done < buf.len() {
            let mut read = 0u32;
            // SAFETY: the buffer tail is writable for its length.
            let ok = unsafe {
                ReadFile(
                    pipe,
                    buf[done..].as_mut_ptr(),
                    (buf.len() - done) as u32,
                    &mut read,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 || read == 0 {
                return false;
            }
            done += read as usize;
        }
        true
    }

    fn serve_client(pipe: &Owned, shared: &Shared) {
        let code = if client_in_job(pipe.0, shared.job.0) {
            let mut len = [0u8; 4];
            if !read_exact(pipe.0, &mut len) {
                return;
            }
            let len = u32::from_le_bytes(len) as usize;
            if len > MAX_FRAME_BYTES {
                ERROR_INVALID_PARAMETER
            } else {
                let mut body = vec![0u8; len];
                if !read_exact(pipe.0, &mut body) {
                    return;
                }
                match AliasRequest::decode(&body) {
                    Some(request) => handle_request(shared, &request),
                    None => ERROR_INVALID_PARAMETER,
                }
            }
        } else {
            ERROR_ACCESS_DENIED
        };
        let reply = code.to_le_bytes();
        let mut written = 0u32;
        // SAFETY: writes four bytes from a live buffer to a live pipe.
        unsafe {
            WriteFile(
                pipe.0,
                reply.as_ptr(),
                4,
                &mut written,
                std::ptr::null_mut(),
            );
            FlushFileBuffers(pipe.0);
        }
    }

    /// Is the process at the other end of `pipe` in the session's job?
    fn client_in_job(pipe: HANDLE, job: HANDLE) -> bool {
        let mut pid = 0u32;
        // SAFETY: `pipe` is a connected server instance.
        if unsafe { GetNamedPipeClientProcessId(pipe, &mut pid) } == 0 {
            return false;
        }
        // SAFETY: opens the client for a membership query only.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return false;
        }
        let process = Owned(process);
        let mut in_job = 0i32;
        // SAFETY: both handles are live.
        let ok = unsafe { IsProcessInJob(process.0, job, &mut in_job) };
        ok != 0 && in_job != 0
    }

    fn handle_request(shared: &Shared, request: &AliasRequest) -> u32 {
        let Ok(mut state) = shared.state.lock() else {
            return ERROR_ACCESS_DENIED;
        };
        let state = &mut *state;
        let Some(directory) = state.directory.as_ref().map(nt::Handle::raw) else {
            return ERROR_ACCESS_DENIED;
        };
        let before = state.table.clone();
        let plan = match super::plan_request(
            &mut state.table,
            request,
            &state.reserved,
            &host_volume_to_dos,
        ) {
            Ok(plan) => plan,
            Err(code) => return code,
        };
        let AliasPlan::Apply(targets) = plan else {
            return 0;
        };
        let code = apply(directory, &mut state.links, request.letter, &targets);
        if code != 0 {
            state.table = before;
        }
        state.generation.bump();
        code
    }

    /// Make `<directory>\<letter>:` name `targets` (newest first), or remove
    /// it when `targets` is empty.
    fn apply(
        directory: HANDLE,
        links: &mut BTreeMap<char, nt::Handle>,
        letter: char,
        targets: &[String],
    ) -> u32 {
        // Closing our handle unlinks the old name (no one else holds one,
        // except a lookup in flight — hence the short retry below).
        let had = links.remove(&letter).is_some();
        if targets.is_empty() {
            return 0;
        }
        let drive = format!("{letter}:");
        for attempt in 0..50 {
            match nt::create_drive_symlink_targets(directory, &drive, targets) {
                Ok(handle) => {
                    links.insert(letter, handle);
                    return 0;
                }
                Err(DeviceMapError::NtStatus {
                    status: STATUS_OBJECT_NAME_COLLISION,
                    ..
                }) => {
                    if !had {
                        // A name in the private directory the session did
                        // not make: one of the launcher's own (refused above)
                        // or something that bypassed the shim. Never replace it.
                        return ERROR_ACCESS_DENIED;
                    }
                    if attempt < 49 {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                }
                Err(e) => {
                    tracing::warn!(target: "ah::sandbox::windows", letter = %drive, error = %e, "drive alias not created");
                    return ERROR_ACCESS_DENIED;
                }
            }
        }
        ERROR_SHARING_VIOLATION
    }

    /// [`super::device_path_to_dos`] against the host's drive letters (this
    /// process is the launcher: its device map is the host's), plus volume
    /// GUID names.
    fn host_volume_to_dos(spelling: &str) -> Option<String> {
        if let Some(rest) = super::strip_prefix_ci(spelling, "Volume{") {
            let (guid, tail) = match rest.find('\\') {
                Some(i) => (&rest[..i], &rest[i..]),
                None => (rest, ""),
            };
            let name = wide(&format!(r"\\?\Volume{{{guid}\"));
            let mut buf = vec![0u16; 1024];
            let mut needed = 0u32;
            // SAFETY: `name` is NUL-terminated; the buffer length is in
            // characters.
            let ok = unsafe {
                GetVolumePathNamesForVolumeNameW(
                    name.as_ptr(),
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    &mut needed,
                )
            };
            if ok == 0 {
                return None;
            }
            return buf
                .split(|&c| c == 0)
                .map(String::from_utf16_lossy)
                .find(|p| p.len() == 3 && super::is_drive_path(&p[..2]))
                .map(|root| format!("{}{tail}", &root[..2]));
        }
        let mut letters = Vec::new();
        for letter in 'A'..='Z' {
            let name = wide(&format!("{letter}:"));
            let mut buf = vec![0u16; 1024];
            // SAFETY: as above.
            let len = unsafe { QueryDosDeviceW(name.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
            if len > 0 {
                let first = buf.split(|&c| c == 0).next().map(String::from_utf16_lossy);
                if let Some(first) = first {
                    letters.push((letter, first));
                }
            }
        }
        super::device_path_to_dos(spelling, &letters)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_win_device_map::alias::AliasRequest;

    fn no_volumes(_: &str) -> Option<String> {
        None
    }

    fn req(flags: u32, letter: char, target: Option<&str>) -> AliasRequest {
        AliasRequest {
            flags,
            letter,
            target: target.map(str::to_string),
            exclusive: false,
        }
    }

    #[test]
    fn dos_targets_are_stored_as_define_dos_device_stores_them() {
        assert_eq!(dos_target_to_nt(r"C:\work"), Some(r"\??\C:\work".into()));
        assert_eq!(
            dos_target_to_nt(r"C:/work/a"),
            Some(r"\??\C:\work\a".into())
        );
        assert_eq!(dos_target_to_nt("D:"), Some(r"\??\D:".into()));
        assert_eq!(
            dos_target_to_nt(r"\\?\C:\work"),
            Some(r"\??\C:\work".into())
        );
        assert_eq!(
            dos_target_to_nt(r"\\server\share\x"),
            Some(r"\??\UNC\server\share\x".into())
        );
        assert_eq!(
            dos_target_to_nt(r"\\?\UNC\server\share"),
            Some(r"\??\UNC\server\share".into())
        );
        assert_eq!(dos_target_to_nt(r"relative\path"), None);
        assert_eq!(dos_target_to_nt(r"\\.\PhysicalDrive0"), None);
        assert_eq!(dos_target_to_nt(r"\\"), None);
    }

    #[test]
    fn raw_targets_resolve_through_the_session_map_or_are_refused() {
        let volumes = |s: &str| -> Option<String> {
            device_path_to_dos(
                s,
                &[
                    ('C', r"\Device\HarddiskVolume3".into()),
                    ('S', r"\??\C:\subst".into()),
                ],
            )
            .or_else(|| s.strip_prefix("Volume{abc}").map(|rest| format!("C:{rest}")))
        };
        let raw = |t: &str| normalize_alias_target(DDD_RAW_TARGET_PATH, t, &volumes);
        assert_eq!(raw(r"\??\D:\ws"), Ok(r"\??\D:\ws".into()));
        assert_eq!(raw(r"\DosDevices\D:\ws"), Ok(r"\??\D:\ws".into()));
        // `\GLOBAL??\D:` would reach D: past the session's redirect of D:.
        assert_eq!(raw(r"\GLOBAL??\D:\ws"), Ok(r"\??\D:\ws".into()));
        assert_eq!(
            raw(r"\Device\HarddiskVolume3\work"),
            Ok(r"\??\C:\work".into())
        );
        assert_eq!(raw(r"\Device\HarddiskVolume3"), Ok(r"\??\C:".into()));
        assert_eq!(
            raw(r"\??\GLOBALROOT\Device\HarddiskVolume3\w"),
            Ok(r"\??\C:\w".into())
        );
        assert_eq!(raw(r"\??\Volume{abc}\w"), Ok(r"\??\C:\w".into()));
        assert_eq!(
            raw(r"\Device\Mup\server\share"),
            Ok(r"\??\UNC\server\share".into())
        );
        assert_eq!(
            raw(r"\??\UNC\server\share"),
            Ok(r"\??\UNC\server\share".into())
        );
        // A volume with no drive letter, a device that is no volume, a
        // prefix that only looks like a known device.
        assert_eq!(
            raw(r"\Device\HarddiskVolumeShadowCopy1\x"),
            Err(ERROR_ACCESS_DENIED)
        );
        assert_eq!(raw(r"\Device\HarddiskVolume33\x"), Err(ERROR_ACCESS_DENIED));
        assert_eq!(raw(r"\Device\Null"), Err(ERROR_ACCESS_DENIED));
        assert_eq!(raw(r"\??\PhysicalDrive0"), Err(ERROR_ACCESS_DENIED));
        assert_eq!(raw(r"C:\not-raw"), Err(ERROR_ACCESS_DENIED));
        assert_eq!(raw(""), Err(ERROR_INVALID_PARAMETER));
        assert_eq!(
            normalize_alias_target(0, r"not\absolute", &no_volumes),
            Err(ERROR_INVALID_PARAMETER)
        );
    }

    #[test]
    fn definitions_stack_and_removals_match_as_define_dos_device_documents() {
        let mut table = AliasTable::default();
        let mut run = |flags, target: Option<&str>| {
            plan_request(&mut table, &req(flags, 'X', target), &[], &no_volumes)
        };
        assert_eq!(
            run(0, Some(r"C:\a")),
            Ok(AliasPlan::Apply(vec![r"\??\C:\a".into()]))
        );
        assert_eq!(
            run(0, Some(r"C:\b")),
            Ok(AliasPlan::Apply(vec![
                r"\??\C:\b".into(),
                r"\??\C:\a".into()
            ]))
        );
        assert_eq!(
            run(0, Some(r"C:\abc")),
            Ok(AliasPlan::Apply(vec![
                r"\??\C:\abc".into(),
                r"\??\C:\b".into(),
                r"\??\C:\a".into()
            ]))
        );
        // Exact match: `C:\a` is the oldest, not the prefix-matching newest.
        assert_eq!(
            run(
                DDD_REMOVE_DEFINITION | DDD_EXACT_MATCH_ON_REMOVE,
                Some(r"c:\A")
            ),
            Ok(AliasPlan::Apply(vec![
                r"\??\C:\abc".into(),
                r"\??\C:\b".into()
            ]))
        );
        // Prefix match takes the newest that starts with the target.
        assert_eq!(
            run(DDD_REMOVE_DEFINITION, Some(r"C:\")),
            Ok(AliasPlan::Apply(vec![r"\??\C:\b".into()]))
        );
        assert_eq!(
            run(
                DDD_REMOVE_DEFINITION | DDD_EXACT_MATCH_ON_REMOVE,
                Some(r"C:\zzz")
            ),
            Err(ERROR_FILE_NOT_FOUND)
        );
        // No target: the most recent.
        assert_eq!(
            run(DDD_REMOVE_DEFINITION, None),
            Ok(AliasPlan::Apply(vec![]))
        );
        assert_eq!(run(DDD_REMOVE_DEFINITION, None), Err(ERROR_FILE_NOT_FOUND));
        assert!(table.letters().is_empty());
    }

    #[test]
    fn the_launchers_own_letters_and_malformed_requests_are_refused() {
        let mut table = AliasTable::default();
        assert_eq!(
            plan_request(&mut table, &req(0, 'D', Some(r"C:\x")), &['D'], &no_volumes),
            Err(ERROR_ACCESS_DENIED)
        );
        assert_eq!(
            plan_request(
                &mut table,
                &req(DDD_REMOVE_DEFINITION, 'D', None),
                &['D'],
                &no_volumes
            ),
            Err(ERROR_ACCESS_DENIED)
        );
        assert_eq!(
            plan_request(
                &mut table,
                &req(0x100, 'X', Some(r"C:\x")),
                &[],
                &no_volumes
            ),
            Err(ERROR_INVALID_PARAMETER)
        );
        assert_eq!(
            plan_request(&mut table, &req(0, 'X', None), &[], &no_volumes),
            Err(ERROR_INVALID_PARAMETER)
        );
        assert_eq!(
            plan_request(
                &mut table,
                &req(DDD_LUID_BROADCAST_DRIVE, 'X', None),
                &[],
                &no_volumes
            ),
            Ok(AliasPlan::Nothing)
        );
        // A refused request leaves the table as it was.
        assert_eq!(table, AliasTable::default());
    }

    #[test]
    fn exclusive_definitions_do_not_stack() {
        let mut table = AliasTable::default();
        let mut exclusive = req(DDD_RAW_TARGET_PATH, 'Y', Some(r"\??\C:\a"));
        exclusive.exclusive = true;
        assert!(plan_request(&mut table, &exclusive, &[], &no_volumes).is_ok());
        assert_eq!(
            plan_request(&mut table, &exclusive, &[], &no_volumes),
            Err(ERROR_ALREADY_EXISTS)
        );
        assert_eq!(table.targets('Y'), [r"\??\C:\a".to_string()]);
    }

    #[test]
    fn device_paths_map_only_onto_device_letters() {
        let letters = [
            ('S', r"\??\C:\subst".to_string()),
            ('C', r"\Device\HarddiskVolume3".to_string()),
        ];
        assert_eq!(
            device_path_to_dos(r"\Device\HarddiskVolume3\x", &letters),
            Some(r"C:\x".into())
        );
        assert_eq!(
            device_path_to_dos(r"\Device\HarddiskVolume30\x", &letters),
            None
        );
        assert_eq!(device_path_to_dos(r"\??\C:\subst\x", &letters), None);
        assert_eq!(
            device_path_to_dos(r"\Device\Mup\srv\share", &letters),
            Some(r"\\srv\share".into())
        );
    }
}

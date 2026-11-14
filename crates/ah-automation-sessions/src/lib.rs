// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session lifecycle primitives shared by `ah browser` and `ah desktop`.
//!
//! See `specs/Automation-Session-Lifecycle.md` for the full contract.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const SCHEMA_VERSION: u32 = 1;

// ---------- Errors ----------

#[derive(Error, Debug)]
pub enum Error {
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("JSON parse error in {path}: {source}")]
    Json {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error("entity not found: {0}")]
    NotFound(String),
    #[error("entity already exists: {0}")]
    AlreadyExists(String),
    #[error("runtime dir is not available (no XDG_RUNTIME_DIR / no LOCALAPPDATA / no HOME)")]
    NoRuntimeDir,
    #[error("unsupported platform for this operation")]
    UnsupportedPlatform,
}

impl Error {
    fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Error::Io {
            path: path.into(),
            source,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

// ---------- Data model ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EntityKind {
    Browser,
    Desktop,
}

impl EntityKind {
    /// Directory name under the runtime root, e.g. `browser-entities`.
    pub fn dir_name(self) -> &'static str {
        match self {
            EntityKind::Browser => "browser-entities",
            EntityKind::Desktop => "desktop-entities",
        }
    }

    /// Environment variable that the CLI honours for this kind.
    pub fn env_var(self) -> &'static str {
        match self {
            EntityKind::Browser => "AH_BROWSER_INSTANCE",
            EntityKind::Desktop => "AH_DESKTOP_SESSION",
        }
    }
}

/// On-disk registration record. Mirrors the JSON schema in
/// `specs/Automation-Session-Lifecycle.md#on-disk-discovery`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entity {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub kind: EntityKind,
    pub profile: String,
    pub pid: u32,
    pub started_at: DateTime<Utc>,
    /// Kernel-relative process start time of `pid` (proc(5) field 22 on Linux).
    /// Used together with `pid` to detect PID reuse.
    pub pid_start_time: u64,
    pub owner_pid: u32,
    pub owner_pid_start_time: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rpc_endpoint: Option<String>,
    pub idle_timeout_seconds: u32,
    pub last_active_at: DateTime<Utc>,
    pub schema_version: u32,
}

/// Inputs to `Registry::register`. Fields not listed here are filled by the registry.
#[derive(Debug, Clone)]
pub struct NewEntity {
    pub id: String,
    pub name: Option<String>,
    pub profile: String,
    pub pid: u32,
    pub pid_start_time: u64,
    pub owner_pid: u32,
    pub owner_pid_start_time: u64,
    pub rpc_endpoint: Option<String>,
    pub idle_timeout: Duration,
}

// ---------- Process introspection ----------

/// A reference to a running process, suitable for matching against `Entity`
/// owners. PID alone is not enough because PIDs are reused; the pair
/// `(pid, start_time)` uniquely identifies a running process for the lifetime
/// of its boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessRef {
    pub pid: u32,
    pub start_time: u64,
}

/// Read `(pid, ppid, start_time)` for a single PID.
///
/// Returns `None` if the process does not exist or cannot be inspected.
/// On unsupported platforms this returns `Err(UnsupportedPlatform)` until an
/// implementation lands for that OS.
pub fn read_process_info(pid: u32) -> Result<Option<ProcessInfo>> {
    #[cfg(target_os = "linux")]
    {
        linux::read_process_info(pid)
    }
    #[cfg(target_os = "macos")]
    {
        macos::read_process_info(pid)
    }
    #[cfg(target_os = "windows")]
    {
        windows::read_process_info(pid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = pid;
        Err(Error::UnsupportedPlatform)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessInfo {
    pub pid: u32,
    pub ppid: u32,
    pub start_time: u64,
}

/// Walks the process tree from `start_pid` upward (via successive `ppid`
/// lookups), yielding each ancestor's `(pid, start_time)`. Stops at PID 1
/// (init) and at the first PID that cannot be looked up.
///
/// The starting PID itself is **not** included — only its ancestors.
pub fn ancestor_walk(start_pid: u32) -> Vec<ProcessRef> {
    let mut out = Vec::new();
    let mut cursor = start_pid;
    // Cap the walk so a malformed /proc cannot loop us forever.
    for _ in 0..1024 {
        let info = match read_process_info(cursor) {
            Ok(Some(info)) => info,
            _ => break,
        };
        if info.ppid == 0 || info.ppid == cursor {
            break;
        }
        let parent_info = match read_process_info(info.ppid) {
            Ok(Some(info)) => info,
            _ => break,
        };
        out.push(ProcessRef {
            pid: parent_info.pid,
            start_time: parent_info.start_time,
        });
        if parent_info.pid <= 1 {
            break;
        }
        cursor = parent_info.pid;
    }
    out
}

/// Returns `true` iff the recorded `(pid, start_time)` pair still refers to
/// the same alive process.
pub fn process_alive(reference: ProcessRef) -> bool {
    match read_process_info(reference.pid) {
        Ok(Some(info)) => info.start_time == reference.start_time,
        _ => false,
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;

    pub fn read_process_info(pid: u32) -> Result<Option<ProcessInfo>> {
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
        let expected = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let read = unsafe {
            libc::proc_pidinfo(
                pid as libc::c_int,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                expected,
            )
        };
        if read == 0 {
            return Ok(None);
        }
        if read < 0 {
            return Err(Error::io(
                format!("proc_pidinfo({pid})"),
                std::io::Error::last_os_error(),
            ));
        }
        if read != expected {
            return Err(Error::Json {
                path: format!("proc_pidinfo({pid})").into(),
                source: serde::de::Error::custom("short proc_pidinfo(PROC_PIDTBSDINFO) read"),
            });
        }
        let info = unsafe { info.assume_init() };
        Ok(Some(ProcessInfo {
            pid: info.pbi_pid,
            ppid: info.pbi_ppid,
            start_time: info
                .pbi_start_tvsec
                .saturating_mul(1_000_000)
                .saturating_add(info.pbi_start_tvusec),
        }))
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;

    pub fn read_process_info(pid: u32) -> Result<Option<ProcessInfo>> {
        let path = format!("/proc/{pid}/stat");
        let content = match std::fs::read_to_string(&path) {
            Ok(c) => c,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(Error::io(&path, err)),
        };

        // proc(5) layout: "<pid> (<comm>) <state> <ppid> ... <starttime> ..."
        // The comm field can contain spaces and parentheses; split after the
        // *last* `)` so we work post-comm regardless of pathological names.
        let close = content.rfind(')').ok_or_else(|| Error::Json {
            path: path.clone().into(),
            source: serde::de::Error::custom("missing ')' in /proc/<pid>/stat"),
        })?;
        let rest = &content[close + 1..];
        let fields: Vec<&str> = rest.split_whitespace().collect();
        // After comm: 0=state, 1=ppid, ..., 19=starttime (proc(5) field 22).
        if fields.len() < 20 {
            return Err(Error::Json {
                path: path.clone().into(),
                source: serde::de::Error::custom("too few fields in /proc/<pid>/stat"),
            });
        }
        let ppid: u32 = fields[1].parse().map_err(|_| Error::Json {
            path: path.clone().into(),
            source: serde::de::Error::custom("non-numeric ppid"),
        })?;
        let start_time: u64 = fields[19].parse().map_err(|_| Error::Json {
            path: path.clone().into(),
            source: serde::de::Error::custom("non-numeric starttime"),
        })?;
        Ok(Some(ProcessInfo {
            pid,
            ppid,
            start_time,
        }))
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use super::*;
    use ::windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
    use ::windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use ::windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    /// RAII wrapper that closes a Win32 HANDLE on drop.
    struct SafeHandle(HANDLE);
    impl Drop for SafeHandle {
        fn drop(&mut self) {
            // SAFETY: `SafeHandle` owns the HANDLE exclusively and only drops
            // it here; the HANDLE was returned by `OpenProcess` /
            // `CreateToolhelp32Snapshot` (both non-null on success).
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    /// Read `(pid, ppid, start_time)` for a single PID on Windows.
    ///
    /// Uses two API calls:
    ///   * `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` +
    ///     `GetProcessTimes` to obtain the process creation time as a
    ///     Windows `FILETIME` (100-nanosecond intervals since 1601-01-01
    ///     UTC). This is the same monotonic-per-PID identity that
    ///     `process_alive()` compares to detect PID reuse. Returned as a
    ///     `u64` in the same units as the FILETIME wire format so it round-
    ///     trips through `ProcessRef` and `EntityRecord::start_time`.
    ///   * `CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS)` + iterate
    ///     `Process32FirstW`/`Process32NextW` to find the target PID's
    ///     `th32ParentProcessID`. `NtQueryInformationProcess`'s
    ///     `ProcessBasicInformation::InheritedFromUniqueProcessId` would be
    ///     more direct but requires an ntdll FFI declaration; the toolhelp
    ///     path is stable public API and adequate for the ancestor-walk
    ///     traffic shape here.
    ///
    /// Returns `Ok(None)` if the process no longer exists (`OpenProcess`
    /// returns 0 with `ERROR_INVALID_PARAMETER` for a dead PID, or the
    /// toolhelp iteration doesn't find the PID). Any other error is
    /// surfaced as `Err(Error::Io { ... })`.
    pub fn read_process_info(pid: u32) -> Result<Option<ProcessInfo>> {
        // SAFETY: `OpenProcess` is a straightforward FFI. We check the
        // return value for null and never dereference it.
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if raw.is_null() {
            // Any failure to open (dead process, insufficient privilege on a
            // protected process) collapses to "not visible" so ancestor-walk
            // can stop cleanly rather than blowing up. `process_alive`'s
            // `Err(_) => false` path in `lib.rs` already assumes this shape.
            return Ok(None);
        }
        let handle = SafeHandle(raw);
        let start_time = process_start_filetime(handle.0, pid)?;

        // Toolhelp iteration to find ppid. We look up the target PID's
        // parent; if the snapshot iterator doesn't find it (rare — process
        // was alive at `OpenProcess` above), treat it as gone.
        let ppid = match parent_pid_via_toolhelp(pid)? {
            Some(ppid) => ppid,
            None => return Ok(None),
        };

        Ok(Some(ProcessInfo {
            pid,
            ppid,
            start_time,
        }))
    }

    fn process_start_filetime(handle: HANDLE, pid: u32) -> Result<u64> {
        let mut creation = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut exit = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut kernel = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut user = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        // SAFETY: `handle` is a live process HANDLE obtained just above; the
        // four FILETIME out-params are on the stack and outlive the call.
        let ok =
            unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };
        if ok == 0 {
            return Err(Error::io(
                format!("GetProcessTimes({pid})"),
                std::io::Error::last_os_error(),
            ));
        }
        // Compose the FILETIME back into a single u64 (100-ns ticks since
        // 1601-01-01 UTC). This preserves the exact wire format used in
        // `SYSTEMTIME`/`FILETIME` conversions elsewhere in the Windows API,
        // matching the "monotonic-per-PID identity" contract of
        // `process_alive()`.
        Ok(((creation.dwHighDateTime as u64) << 32) | (creation.dwLowDateTime as u64))
    }

    fn parent_pid_via_toolhelp(target_pid: u32) -> Result<Option<u32>> {
        // SAFETY: `CreateToolhelp32Snapshot` returns `INVALID_HANDLE_VALUE`
        // on failure; we check for that below and never dereference.
        let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if raw == INVALID_HANDLE_VALUE {
            return Err(Error::io(
                "CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS)",
                std::io::Error::last_os_error(),
            ));
        }
        let snapshot = SafeHandle(raw);
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        // SAFETY: `snapshot.0` is a valid toolhelp snapshot HANDLE; `entry`
        // is a fully-zeroed struct with `dwSize` set as required by the API.
        let mut ok = unsafe { Process32FirstW(snapshot.0, &mut entry) };
        while ok != 0 {
            if entry.th32ProcessID == target_pid {
                return Ok(Some(entry.th32ParentProcessID));
            }
            // SAFETY: Same handle + entry lifetimes as `Process32FirstW`.
            ok = unsafe { Process32NextW(snapshot.0, &mut entry) };
        }
        // Process was in `OpenProcess` above but not in this snapshot — it
        // vanished mid-call. Treat as "not visible", matching the
        // ancestor-walk termination shape.
        Ok(None)
    }
}

// ---------- Registry ----------

/// Returns the per-user runtime directory for entity registration files.
///
/// - Linux: `$XDG_RUNTIME_DIR/agent-harbor` (tmpfs, cleaned at logout).
/// - macOS: `$HOME/Library/Caches/agent-harbor`.
/// - Windows: `%LOCALAPPDATA%\agent-harbor`.
///
/// Callers can override with `AH_AUTOMATION_SESSIONS_DIR` (used by tests).
pub fn runtime_dir() -> Result<PathBuf> {
    if let Ok(p) = std::env::var("AH_AUTOMATION_SESSIONS_DIR") {
        return Ok(PathBuf::from(p));
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(p) = std::env::var("XDG_RUNTIME_DIR") {
            return Ok(PathBuf::from(p).join("agent-harbor"));
        }
        Err(Error::NoRuntimeDir)
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            return Ok(PathBuf::from(home).join("Library/Caches/agent-harbor"));
        }
        Err(Error::NoRuntimeDir)
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(p) = std::env::var("LOCALAPPDATA") {
            return Ok(PathBuf::from(p).join("agent-harbor"));
        }
        Err(Error::NoRuntimeDir)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        Err(Error::UnsupportedPlatform)
    }
}

/// Per-kind directory holding all live registration files.
pub fn registry_dir(kind: EntityKind) -> Result<PathBuf> {
    Ok(runtime_dir()?.join(kind.dir_name()))
}

/// Handle on the per-kind on-disk registry.
pub struct Registry {
    kind: EntityKind,
    dir: PathBuf,
}

impl Registry {
    /// Opens or creates the registry directory for `kind`.
    pub fn open(kind: EntityKind) -> Result<Self> {
        let dir = registry_dir(kind)?;
        fs::create_dir_all(&dir).map_err(|e| Error::io(&dir, e))?;
        Ok(Self { kind, dir })
    }

    pub fn kind(&self) -> EntityKind {
        self.kind
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path_for(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// Atomically writes `entity` to disk. The caller is responsible for
    /// having already filled in `kind`, `started_at`, `last_active_at`, and
    /// `schema_version`.
    fn write_atomic(&self, entity: &Entity) -> Result<()> {
        let final_path = self.path_for(&entity.id);
        let tmp_path = self.dir.join(format!(".{}.tmp", entity.id));
        let body = serde_json::to_vec_pretty(entity).map_err(|e| Error::Json {
            path: final_path.clone(),
            source: e,
        })?;
        let mut f = fs::File::create(&tmp_path).map_err(|e| Error::io(&tmp_path, e))?;
        f.write_all(&body).map_err(|e| Error::io(&tmp_path, e))?;
        f.sync_all().map_err(|e| Error::io(&tmp_path, e))?;
        drop(f);
        fs::rename(&tmp_path, &final_path).map_err(|e| Error::io(&final_path, e))?;
        Ok(())
    }

    fn read_one(&self, path: &Path) -> Result<Entity> {
        let body = fs::read(path).map_err(|e| Error::io(path, e))?;
        serde_json::from_slice(&body).map_err(|e| Error::Json {
            path: path.to_path_buf(),
            source: e,
        })
    }

    /// Registers a new entity for the current `Registry`'s kind.
    pub fn register(&self, new: NewEntity) -> Result<Entity> {
        let path = self.path_for(&new.id);
        if path.exists() {
            return Err(Error::AlreadyExists(new.id));
        }
        let now = Utc::now();
        let entity = Entity {
            id: new.id,
            name: new.name,
            kind: self.kind,
            profile: new.profile,
            pid: new.pid,
            started_at: now,
            pid_start_time: new.pid_start_time,
            owner_pid: new.owner_pid,
            owner_pid_start_time: new.owner_pid_start_time,
            rpc_endpoint: new.rpc_endpoint,
            idle_timeout_seconds: new.idle_timeout.as_secs() as u32,
            last_active_at: now,
            schema_version: SCHEMA_VERSION,
        };
        self.write_atomic(&entity)?;
        Ok(entity)
    }

    /// Lists every registered entity, garbage-collecting stale files inline.
    /// An entity is "stale" when its recorded `(pid, pid_start_time)` no
    /// longer refers to an alive process — i.e. the host died without
    /// cleaning up its registration.
    pub fn list(&self) -> Result<Vec<Entity>> {
        let mut out = Vec::new();
        let read = fs::read_dir(&self.dir).map_err(|e| Error::io(&self.dir, e))?;
        for entry in read {
            let entry = entry.map_err(|e| Error::io(&self.dir, e))?;
            let path = entry.path();
            // Skip hidden / non-json entries (e.g. our `.<id>.tmp` write-ahead files).
            if path.extension().is_none_or(|e| e != "json") {
                continue;
            }
            // A broken/in-progress file should not crash list(); just skip it.
            let entity = match self.read_one(&path) {
                Ok(e) => e,
                Err(_) => continue,
            };
            if entity.schema_version != SCHEMA_VERSION {
                // Forward/back-compat: future readers may relax this, but for
                // now we ignore unknown schema versions rather than crash.
                continue;
            }
            let reference = ProcessRef {
                pid: entity.pid,
                start_time: entity.pid_start_time,
            };
            if process_alive(reference) {
                out.push(entity);
            } else {
                // Stale — remove and continue. A best-effort removal failure
                // is not propagated to the caller; the next list() will try again.
                let _ = fs::remove_file(&path);
            }
        }
        Ok(out)
    }

    /// Looks up by id first, then by `name`. Stale entries are reaped as a
    /// side-effect (`list` semantics).
    pub fn get(&self, id_or_name: &str) -> Result<Option<Entity>> {
        for entity in self.list()? {
            if entity.id == id_or_name || entity.name.as_deref().is_some_and(|n| n == id_or_name) {
                return Ok(Some(entity));
            }
        }
        Ok(None)
    }

    /// Re-targets `id_or_name` so that future ancestor walks from
    /// `new_owner` find it. The previous owner loses implicit access.
    /// `last_active_at` is bumped to "now" as part of the same write.
    pub fn attach(&self, id_or_name: &str, new_owner: ProcessRef) -> Result<Entity> {
        let mut entity =
            self.get(id_or_name)?.ok_or_else(|| Error::NotFound(id_or_name.to_string()))?;
        entity.owner_pid = new_owner.pid;
        entity.owner_pid_start_time = new_owner.start_time;
        entity.last_active_at = Utc::now();
        self.write_atomic(&entity)?;
        Ok(entity)
    }

    /// Bumps `last_active_at` to "now" without changing anything else.
    /// Hosts call this on every RPC to keep the reaper at bay.
    pub fn touch(&self, id_or_name: &str) -> Result<Entity> {
        let mut entity =
            self.get(id_or_name)?.ok_or_else(|| Error::NotFound(id_or_name.to_string()))?;
        entity.last_active_at = Utc::now();
        self.write_atomic(&entity)?;
        Ok(entity)
    }

    /// The idle-pause marker `holder` keeps on entity `id`.
    ///
    /// Pauses live in sidecar files rather than in the entity's JSON so a
    /// concurrent [`Self::touch`] (a read-modify-write of the entity file by
    /// another `ah` process) can never drop a pause, and so a holder that
    /// dies without resuming is detected from the file name alone.
    fn idle_pause_path(&self, id: &str, holder: ProcessRef) -> PathBuf {
        self.dir.join(format!(
            "{id}.{IDLE_PAUSE_EXTENSION}.{}-{}",
            holder.pid, holder.start_time
        ))
    }

    /// Pause the idle reaper of entity `id` on behalf of `holder` (the process
    /// waiting on a person, e.g. an `ah browser run-script` blocked in
    /// `ah.requestHumanAttention`; `specs/Automation-Session-Lifecycle.md`
    /// § "Pausing the reaper").
    ///
    /// Pauses stack: every call increments the holder's count and needs one
    /// [`Self::resume_idle`]. The reaper skips the entity while any marker's
    /// holder is alive; a marker whose holder died is ignored and removed, so
    /// a crashed waiter cannot keep an entity alive forever.
    pub fn pause_idle(&self, id: &str, holder: ProcessRef) -> Result<u32> {
        let path = self.idle_pause_path(id, holder);
        let count = read_pause_count(&path) + 1;
        write_pause_count(&self.dir, &path, count)?;
        Ok(count)
    }

    /// Undo one [`Self::pause_idle`] of `holder`. When the holder's last
    /// pause is resumed its marker is removed and the entity's
    /// `last_active_at` is bumped, so the idle window restarts from the end
    /// of the wait rather than from before it. Resuming more often than
    /// pausing is a no-op.
    pub fn resume_idle(&self, id: &str, holder: ProcessRef) -> Result<u32> {
        let path = self.idle_pause_path(id, holder);
        let count = read_pause_count(&path);
        if count == 0 {
            return Ok(0);
        }
        if count > 1 {
            write_pause_count(&self.dir, &path, count - 1)?;
            return Ok(count - 1);
        }
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::io(&path, e)),
        }
        // The entity may already be gone (killed while the person worked);
        // there is then nothing to keep alive.
        match self.touch(id) {
            Ok(_) | Err(Error::NotFound(_)) => Ok(0),
            Err(other) => Err(other),
        }
    }

    /// Whether entity `id`'s idle reaper is paused by a live holder.
    /// Markers of dead holders are removed as a side effect.
    pub fn idle_paused(&self, id: &str) -> Result<bool> {
        let prefix = format!("{id}.{IDLE_PAUSE_EXTENSION}.");
        let read = fs::read_dir(&self.dir).map_err(|e| Error::io(&self.dir, e))?;
        let mut paused = false;
        for entry in read {
            let entry = entry.map_err(|e| Error::io(&self.dir, e))?;
            let name = entry.file_name();
            let Some(holder) = name.to_str().and_then(|n| n.strip_prefix(&prefix)) else {
                continue;
            };
            let Some(holder) = parse_holder(holder) else {
                continue;
            };
            if process_alive(holder) {
                paused = true;
            } else {
                let _ = fs::remove_file(entry.path());
            }
        }
        Ok(paused)
    }

    /// Remove every idle-pause marker of entity `id` (its registration is
    /// going away).
    fn remove_idle_pauses(&self, id: &str) {
        let prefix = format!("{id}.{IDLE_PAUSE_EXTENSION}.");
        if let Ok(read) = fs::read_dir(&self.dir) {
            for entry in read.flatten() {
                if entry.file_name().to_str().is_some_and(|n| n.starts_with(&prefix)) {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
    }

    /// Removes the entity by id or name. Returns `Ok(false)` when the entity
    /// did not exist (matches `rm -f` semantics — useful for `kill --all`).
    pub fn remove(&self, id_or_name: &str) -> Result<bool> {
        let entity = match self.get(id_or_name)? {
            Some(e) => e,
            None => return Ok(false),
        };
        self.remove_idle_pauses(&entity.id);
        let path = self.path_for(&entity.id);
        match fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(Error::io(&path, e)),
        }
    }

    /// Implements the default-resolution algorithm specified in
    /// `Automation-Session-Lifecycle § Default-resolution algorithm`:
    /// process-tree ancestor walk → unique-alive fallback.
    ///
    /// `current_pid` is the PID of the `ah` invocation calling in.
    /// `profile_filter`, when set, restricts the search to entities whose
    /// `profile` field matches.
    ///
    /// Env-var resolution and "auto-create" are caller concerns: this
    /// function never spawns and never reads `AH_*`.
    pub fn resolve_default(
        &self,
        current_pid: u32,
        profile_filter: Option<&str>,
    ) -> Result<Option<Entity>> {
        let mut alive = self.list()?;
        if let Some(filter) = profile_filter {
            alive.retain(|e| e.profile == filter);
        }
        if alive.is_empty() {
            return Ok(None);
        }

        // Step: ancestor walk. For each ancestor (nearest first), look for
        // alive entities whose owner matches that ancestor. Within a single
        // ancestor's hits, take the most-recently-active.
        for anc in ancestor_walk(current_pid) {
            let mut hits: Vec<&Entity> = alive
                .iter()
                .filter(|e| e.owner_pid == anc.pid && e.owner_pid_start_time == anc.start_time)
                .collect();
            if !hits.is_empty() {
                hits.sort_by_key(|e| std::cmp::Reverse(e.last_active_at));
                return Ok(Some(hits[0].clone()));
            }
        }

        // Step: unique-alive fallback.
        if alive.len() == 1 {
            return Ok(Some(alive.into_iter().next().unwrap()));
        }

        Ok(None)
    }
}

/// Middle component of an idle-pause marker's file name
/// (`<id>.idle-pause.<pid>-<start_time>`). It is not `json`, so
/// [`Registry::list`] never reads a marker as an entity.
const IDLE_PAUSE_EXTENSION: &str = "idle-pause";

/// The pause count a marker holds; a missing or unreadable marker is zero.
fn read_pause_count(path: &Path) -> u32 {
    fs::read_to_string(path)
        .ok()
        .and_then(|body| body.trim().parse().ok())
        .unwrap_or(0)
}

/// Write `count` into the marker at `path` atomically (temp file + rename),
/// so a reader never sees a half-written count.
fn write_pause_count(dir: &Path, path: &Path, count: u32) -> Result<()> {
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("idle-pause");
    let tmp = dir.join(format!(".{file_name}.tmp"));
    fs::write(&tmp, count.to_string()).map_err(|e| Error::io(&tmp, e))?;
    fs::rename(&tmp, path).map_err(|e| Error::io(path, e))
}

/// Parse the `<pid>-<start_time>` suffix of a marker's file name.
fn parse_holder(raw: &str) -> Option<ProcessRef> {
    let (pid, start_time) = raw.split_once('-')?;
    Some(ProcessRef {
        pid: pid.parse().ok()?,
        start_time: start_time.parse().ok()?,
    })
}

// ---------- Idle clock ----------

/// Tracks the last-activity time for a single live entity. The host process
/// calls `touch()` on every RPC and consults `should_reap()` from its
/// reaper task. The clock itself does not exit the process — the caller
/// owns that decision.
pub struct IdleClock {
    timeout: Duration,
    last_active: Mutex<Instant>,
}

impl IdleClock {
    /// `timeout == 0` disables the reaper (always returns `false` from
    /// `should_reap`).
    pub fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            last_active: Mutex::new(Instant::now()),
        }
    }

    pub fn touch(&self) {
        *self.last_active.lock().expect("idle-clock poisoned") = Instant::now();
    }

    /// Test-only: push `last_active` back by `by`, simulating that much idle
    /// time having elapsed. Lets the idle-window tests assert `should_reap`
    /// transitions deterministically instead of racing real `thread::sleep`
    /// against tight millisecond margins (which flakes under host load).
    #[cfg(test)]
    fn rewind_last_active(&self, by: Duration) {
        let mut last = self.last_active.lock().expect("idle-clock poisoned");
        *last = last.checked_sub(by).expect("rewind within Instant epoch");
    }

    pub fn should_reap(&self) -> bool {
        if self.timeout.is_zero() {
            return false;
        }
        let last = *self.last_active.lock().expect("idle-clock poisoned");
        last.elapsed() >= self.timeout
    }

    pub fn time_until_reap(&self) -> Option<Duration> {
        if self.timeout.is_zero() {
            return None;
        }
        let last = *self.last_active.lock().expect("idle-clock poisoned");
        Some(self.timeout.saturating_sub(last.elapsed()))
    }
}

// ---------- Tests ----------

// The tests drive `read_process_info(std::process::id())` — implemented
// for Linux, macOS, and (since the Toolhelp32 / GetProcessTimes fix)
// Windows.
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::OnceLock;

    /// Test-only override of `runtime_dir()` so each test gets a private
    /// directory. Setting an env var is safe because `runtime_dir()` checks
    /// `AH_AUTOMATION_SESSIONS_DIR` first.
    fn isolated_registry(kind: EntityKind) -> (tempfile::TempDir, Registry) {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        let _guard = LOCK.get_or_init(|| Mutex::new(())).lock().unwrap();
        let tmp = tempfile::tempdir().expect("tempdir");
        std::env::set_var("AH_AUTOMATION_SESSIONS_DIR", tmp.path());
        let reg = Registry::open(kind).expect("registry open");
        (tmp, reg)
    }

    fn self_ref() -> ProcessRef {
        let me = std::process::id();
        let info = read_process_info(me).expect("read self info").expect("self alive");
        ProcessRef {
            pid: me,
            start_time: info.start_time,
        }
    }

    fn make_new(id: &str, profile: &str, owner: ProcessRef) -> NewEntity {
        NewEntity {
            id: id.to_string(),
            name: None,
            profile: profile.to_string(),
            pid: owner.pid,
            pid_start_time: owner.start_time,
            owner_pid: owner.pid,
            owner_pid_start_time: owner.start_time,
            rpc_endpoint: None,
            idle_timeout: Duration::from_secs(1800),
        }
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn test_read_process_info_self() {
        let me = std::process::id();
        let info = read_process_info(me).expect("ok").expect("alive");
        assert_eq!(info.pid, me);
        assert!(info.ppid > 0);
        assert!(info.start_time > 0);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn test_read_process_info_nonexistent() {
        // PID 0xFFFF_FFFE is reserved-and-never-allocated on Linux.
        let res = read_process_info(0xFFFF_FFFE).expect("ok");
        assert!(res.is_none(), "expected None for nonexistent pid");
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn test_ancestor_walk_reaches_init() {
        let me = std::process::id();
        let walk = ancestor_walk(me);
        assert!(!walk.is_empty(), "self should have at least one ancestor");
        // Last element should be PID 1 (init) or close to it (some test runners
        // reparent under a subreaper; allow either).
        let last = walk.last().unwrap();
        assert!(last.pid >= 1, "walk should terminate at init");
    }

    #[test]
    fn test_register_and_get() {
        let (_tmp, reg) = isolated_registry(EntityKind::Browser);
        let me = self_ref();
        let entity = reg.register(make_new("b-1", "claude", me)).expect("register");
        assert_eq!(entity.id, "b-1");
        assert_eq!(entity.profile, "claude");

        let got = reg.get("b-1").expect("get").expect("present");
        assert_eq!(got.id, "b-1");
    }

    #[test]
    fn test_register_rejects_duplicate_id() {
        let (_tmp, reg) = isolated_registry(EntityKind::Browser);
        let me = self_ref();
        reg.register(make_new("b-1", "claude", me)).expect("first");
        let err = reg.register(make_new("b-1", "claude", me)).expect_err("duplicate");
        assert!(matches!(err, Error::AlreadyExists(_)));
    }

    #[test]
    fn test_list_returns_alive_only() {
        let (_tmp, reg) = isolated_registry(EntityKind::Browser);
        let me = self_ref();
        reg.register(make_new("b-1", "claude", me)).expect("register");

        // Plant a stale registration with a dead PID.
        let stale = Entity {
            id: "b-stale".into(),
            name: None,
            kind: EntityKind::Browser,
            profile: "claude".into(),
            pid: 0xFFFF_FFFE, // reserved, will never be alive
            started_at: Utc::now(),
            pid_start_time: 0,
            owner_pid: 0xFFFF_FFFE,
            owner_pid_start_time: 0,
            rpc_endpoint: None,
            idle_timeout_seconds: 1800,
            last_active_at: Utc::now(),
            schema_version: SCHEMA_VERSION,
        };
        reg.write_atomic(&stale).expect("write stale");

        let alive = reg.list().expect("list");
        assert_eq!(alive.len(), 1);
        assert_eq!(alive[0].id, "b-1");
    }

    #[test]
    fn test_stale_registration_files_garbage_collected() {
        let (_tmp, reg) = isolated_registry(EntityKind::Browser);

        let stale = Entity {
            id: "b-stale".into(),
            name: None,
            kind: EntityKind::Browser,
            profile: "claude".into(),
            pid: 0xFFFF_FFFE,
            started_at: Utc::now(),
            pid_start_time: 0,
            owner_pid: 0xFFFF_FFFE,
            owner_pid_start_time: 0,
            rpc_endpoint: None,
            idle_timeout_seconds: 1800,
            last_active_at: Utc::now(),
            schema_version: SCHEMA_VERSION,
        };
        reg.write_atomic(&stale).expect("write");
        let path = reg.path_for("b-stale");
        assert!(path.exists(), "stale file should exist before list()");

        let alive = reg.list().expect("list");
        assert!(alive.is_empty());
        assert!(!path.exists(), "list() should have GC'd the stale file");
    }

    #[test]
    fn test_attach_replaces_owner_pid_atomically() {
        let (_tmp, reg) = isolated_registry(EntityKind::Browser);
        let me = self_ref();
        // Create with owner = original (use self for the host PID; pretend
        // a different owner was recorded by overwriting after register).
        let entity = reg.register(make_new("b-1", "claude", me)).expect("register");
        // Sanity check.
        assert_eq!(entity.owner_pid, me.pid);

        let new_owner = ProcessRef {
            pid: 999_999,
            start_time: 12345,
        };
        let updated = reg.attach("b-1", new_owner).expect("attach");
        assert_eq!(updated.owner_pid, 999_999);
        assert_eq!(updated.owner_pid_start_time, 12345);

        // Read back from disk to confirm the rename succeeded atomically.
        let from_disk = reg.get("b-1").expect("get").expect("present");
        assert_eq!(from_disk.owner_pid, 999_999);
        assert_eq!(from_disk.owner_pid_start_time, 12345);
    }

    #[test]
    fn test_attach_missing_entity_errors() {
        let (_tmp, reg) = isolated_registry(EntityKind::Browser);
        let err = reg
            .attach(
                "does-not-exist",
                ProcessRef {
                    pid: 1,
                    start_time: 1,
                },
            )
            .expect_err("error");
        assert!(matches!(err, Error::NotFound(_)));
    }

    #[test]
    fn test_idle_pause_stacks_and_resume_restarts_the_idle_window() {
        let (_tmp, reg) = isolated_registry(EntityKind::Browser);
        let me = self_ref();
        reg.register(make_new("b-pause", "claude", me)).expect("register");
        assert!(!reg.idle_paused("b-pause").expect("probe"));

        // Two concurrent waits by the same process stack.
        assert_eq!(reg.pause_idle("b-pause", me).expect("pause"), 1);
        assert_eq!(reg.pause_idle("b-pause", me).expect("pause"), 2);
        assert!(reg.idle_paused("b-pause").expect("probe"));
        // A marker is never read as an entity.
        assert_eq!(reg.list().expect("list").len(), 1);

        let before = reg.get("b-pause").unwrap().unwrap().last_active_at;
        assert_eq!(reg.resume_idle("b-pause", me).expect("resume"), 1);
        assert!(
            reg.idle_paused("b-pause").expect("probe"),
            "one pause still held"
        );
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(reg.resume_idle("b-pause", me).expect("resume"), 0);
        assert!(!reg.idle_paused("b-pause").expect("probe"));
        let after = reg.get("b-pause").unwrap().unwrap().last_active_at;
        assert!(after > before, "the last resume restarts the idle window");

        // Resuming more often than pausing is a no-op.
        assert_eq!(reg.resume_idle("b-pause", me).expect("resume"), 0);
    }

    #[test]
    fn test_idle_pause_of_a_dead_holder_is_ignored_and_removed() {
        let (tmp, reg) = isolated_registry(EntityKind::Browser);
        let me = self_ref();
        reg.register(make_new("b-dead", "claude", me)).expect("register");
        // Same pid, other start time: a holder that has since exited.
        let dead = ProcessRef {
            pid: me.pid,
            start_time: me.start_time.wrapping_add(1),
        };
        reg.pause_idle("b-dead", dead).expect("pause");
        assert!(!reg.idle_paused("b-dead").expect("probe"));
        let leftovers = std::fs::read_dir(tmp.path().join(EntityKind::Browser.dir_name()))
            .expect("dir")
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(IDLE_PAUSE_EXTENSION))
            .count();
        assert_eq!(leftovers, 0, "the dead holder's marker is removed");
    }

    #[test]
    fn test_remove_drops_idle_pauses() {
        let (tmp, reg) = isolated_registry(EntityKind::Browser);
        let me = self_ref();
        reg.register(make_new("b-gone", "claude", me)).expect("register");
        reg.pause_idle("b-gone", me).expect("pause");
        assert!(reg.remove("b-gone").expect("remove"));
        let leftovers = std::fs::read_dir(tmp.path().join(EntityKind::Browser.dir_name()))
            .expect("dir")
            .flatten()
            .count();
        assert_eq!(leftovers, 0);
        // Resuming after the entity went away is not an error.
        assert_eq!(reg.resume_idle("b-gone", me).expect("resume"), 0);
    }

    #[test]
    fn test_pid_reuse_disambiguated_by_start_time() {
        // Simulate a recorded entity whose owner PID is the current process
        // but with a wrong start_time. process_alive() must reject it.
        let me = std::process::id();
        let info = read_process_info(me).expect("ok").expect("alive");
        let real = ProcessRef {
            pid: me,
            start_time: info.start_time,
        };
        let masquerader = ProcessRef {
            pid: me,
            start_time: info.start_time.wrapping_add(1),
        };
        assert!(process_alive(real));
        assert!(!process_alive(masquerader));
    }

    #[test]
    fn test_resolve_default_unique_alive_fallback() {
        let (_tmp, reg) = isolated_registry(EntityKind::Browser);
        let me = self_ref();
        // Register one entity whose owner is NOT in our ancestor chain
        // (force the unique-alive path).
        let mut new = make_new("b-1", "claude", me);
        new.owner_pid = 0xFFFF_FFFE;
        new.owner_pid_start_time = 0;
        reg.register(new).expect("register");

        // No profile filter: should fall back to unique-alive.
        let resolved = reg.resolve_default(me.pid, None).expect("resolve").expect("found");
        assert_eq!(resolved.id, "b-1");

        // Profile filter that excludes the only entity: returns None.
        let none = reg.resolve_default(me.pid, Some("chatgpt")).expect("resolve");
        assert!(none.is_none());
    }

    #[test]
    fn test_ancestor_walk_resolves_owned_session() {
        let (_tmp, reg) = isolated_registry(EntityKind::Browser);
        let me_pid = std::process::id();
        let me_info = read_process_info(me_pid).expect("ok").expect("alive");
        let me = ProcessRef {
            pid: me_pid,
            start_time: me_info.start_time,
        };

        // Walk one step up — our parent — and use that as the owner.
        let parent = ancestor_walk(me_pid).into_iter().next().expect("has parent");
        let mut new = make_new("b-mine", "claude", me);
        new.owner_pid = parent.pid;
        new.owner_pid_start_time = parent.start_time;
        reg.register(new).expect("register mine");

        // And a second entity owned by something completely unrelated, to
        // force the resolver to *choose* rather than fall back.
        let mut other = make_new("b-other", "claude", me);
        other.owner_pid = 0xFFFF_FFFE;
        other.owner_pid_start_time = 0;
        reg.register(other).expect("register other");

        // Sanity: the stale-PID owner survives in the listing because the
        // host PID (the entity's `pid`) is still alive — only owners can be
        // disconnected. Both entries should be present.
        assert_eq!(reg.list().expect("list").len(), 2);

        // Resolution from `me`'s PID should find the parent-owned entry.
        let resolved = reg.resolve_default(me_pid, None).expect("resolve").expect("found");
        assert_eq!(resolved.id, "b-mine");
    }

    #[test]
    fn test_idle_reaper_unregisters_on_timeout() {
        let clock = IdleClock::new(Duration::from_millis(20));
        assert!(!clock.should_reap());
        std::thread::sleep(Duration::from_millis(40));
        assert!(clock.should_reap(), "should reap after 2x timeout");
    }

    #[test]
    fn test_idle_clock_touch_resets() {
        let clock = IdleClock::new(Duration::from_millis(20));
        // Simulate the whole idle window having elapsed: without a touch this
        // clock is now reapable.
        clock.rewind_last_active(Duration::from_millis(100));
        assert!(
            clock.should_reap(),
            "elapsed past timeout should be reapable"
        );
        // touch() resets last_active to now, restarting the window — so the
        // clock must no longer be reapable. Deterministic: no wall-clock races.
        clock.touch();
        assert!(!clock.should_reap(), "touch should reset the idle window");
    }

    #[test]
    fn test_idle_clock_zero_timeout_never_reaps() {
        let clock = IdleClock::new(Duration::ZERO);
        std::thread::sleep(Duration::from_millis(50));
        assert!(!clock.should_reap(), "zero timeout disables reaping");
    }
}

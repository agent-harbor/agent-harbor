// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Structured per-hook logging for the Windows interpose shim.
//!
//! When `AGENTHARBORFS_INTERPOSE_LOG=1` is set in the spawning environment,
//! every shim hook emits one stderr line per invocation with enough
//! context to reproduce the call: the API name, the raw path the
//! application passed in, the resolved (canonicalised) path the
//! daemon saw, the daemon-request shape, and the daemon-response
//! shape (ok with FD / dir-handle / stat / etc., or error with the
//! errno / NTSTATUS the hook returned).
//!
//! ## Silent when disabled
//!
//! Logging is gated on an `AtomicBool` populated once at shim init
//! from `getenv("AGENTHARBORFS_INTERPOSE_LOG")`. Every hook invocation does a
//! single relaxed load; on the `false` fast-path the call lowers to a
//! single compare-and-branch and a return. There is no env-var read,
//! no `format!`, no heap allocation, no I/O on the hot path when the
//! channel is disabled.
//!
//! ## Format
//!
//! Each log line is structured for greppability. The shape is:
//!
//! ```text
//! [agentharborfs-interpose-shim] ts=<UTC HH:MM:SS.mmm> ft=<FILETIME ticks> \
//!   pid=<pid> tid=<tid> hook=<API> raw=<raw_path> resolved=<resolved|->\
//!   req=<RequestKind> outcome=<ok|error:<errno_or_status>>
//! ```
//!
//! For example:
//!
//! ```text
//! [agentharborfs-interpose-shim] ts=11:02:33.418 ft=133912345678901234 pid=1234 tid=5678 \
//!   hook=CreateFileW raw=foo.txt resolved=C:\workspace\foo.txt req=FdOpen outcome=ok
//! [agentharborfs-interpose-shim] ts=11:02:33.419 ft=133912345678911234 pid=1234 tid=5678 \
//!   hook=NtCreateFile raw=\??\C:\workspace\bar resolved=C:\workspace\bar \
//!   req=FdOpen outcome=error:0xC0000022
//! ```
//!
//! `ft=` is the raw `GetSystemTimeAsFileTime` tick count (100 ns units
//! since 1601-01-01 UTC).  It exists so lines coming from *different*
//! processes can be merged into a single total order with `sort -t= -k3`
//! without having to parse the human-readable `ts=` field.
//!
//! The leading `[agentharborfs-interpose-shim] ` prefix matches the existing
//! init log line format in `windows/mod.rs:64` so a single grep
//! pattern catches both.
//!
//! ## Sinks: shared stderr vs. per-process files
//!
//! There are two sinks, selected by environment:
//!
//! * **Shared stderr** (default).  Every process in the tree writes to
//!   whatever stderr it inherited.  Cheap and requires no setup, but
//!   under a heavily parallel workload (the Nim bootstrap benchmark runs
//!   `koch`, `nim` and dozens of concurrent `gcc` processes, all with the
//!   shim injected) the single pipe interleaves partial writes from
//!   different processes and the log becomes undiagnosable.
//!
//! * **Per-process files**, enabled by pointing
//!   `AGENTHARBORFS_INTERPOSE_LOG_DIR` at a directory.  Each shimmed process
//!   opens exactly one file, `agentharborfs-shim-<image>-<pid>.log`, and writes
//!   all of its diagnostics there.  The directory must already exist (the
//!   shim deliberately does not create it — `CreateDirectoryW` is itself
//!   hooked).  Setting the variable also *implies* logging is enabled, so
//!   `AGENTHARBORFS_INTERPOSE_LOG=1` is not additionally required.
//!
//!   The file name embeds both the PID and the process image basename so
//!   a build tree can be reconstructed from a directory listing, and the
//!   `ppid=` field on the `dll-loaded` line (emitted by
//!   `windows::mod::init`) links each file to its parent.
//!
//!   **Where to point it.** It MUST be a directory on a drive the sandbox
//!   does *not* redirect — `%TEMP%` on the system drive when that is not
//!   the workspace's drive, otherwise `%LOCALAPPDATA%\Temp`.  A sandbox
//!   launch installs a per-process device map that re-points the
//!   workspace's whole drive letter at the AgentHarborFS branch (see
//!   `crates/ah-cli/src/sandbox.rs`), and per
//!   `specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md` §5.2 row 3
//!   non-workspace paths on that drive are exposed **read-only** — so a
//!   log directory there cannot be written at all.  Since the device map
//!   started covering every descendant (`9d5735213`) that applies to the
//!   whole process tree, not just the first process.
//!
//!   A process whose file cannot be opened does **not** fall back to the
//!   shared stderr: that would inject shim lines into the sandboxed
//!   program's own output stream, which is the one thing this channel may
//!   never do (see [`write_line`]).  Its lines go to the debugger channel
//!   (`OutputDebugStringW`) instead, together with a one-shot line naming
//!   the path and the `GetLastError()` value, so the misconfiguration is
//!   diagnosable without corrupting the program under test.
//!
//! ### Why the per-process sink is safe inside an injected DLL
//!
//! The shim is injected into *every* process in the tree, including ones
//! it does not control, so the file sink is written to a deliberately
//! conservative set of rules:
//!
//! * **No locking on the write path.**  The log file is opened with
//!   `FILE_APPEND_DATA` (and *not* `FILE_WRITE_DATA`).  Windows
//!   guarantees that a write through such a handle is appended at the
//!   current end of file, so concurrent `WriteFile` calls from multiple
//!   threads cannot interleave *within* a single call.  Because each log
//!   line is emitted as exactly one `WriteFile`, lines never shred and no
//!   mutex is needed — which also means two threads logging concurrently
//!   can never deadlock.
//!   See <https://learn.microsoft.com/en-us/windows/win32/fileio/appending-one-file-to-another-file>
//!   and the `FILE_APPEND_DATA` remarks in
//!   <https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew>.
//!
//! * **Bounded handles.**  Exactly one handle per process, published once
//!   through an atomic.  A failed open is remembered (per PID) so the
//!   shim does not retry the open on every subsequent log line.
//!
//! * **Re-entrancy safe.**  Opening the log file calls `CreateFileW`,
//!   which the shim *hooks*; the hook logs its own decision, which would
//!   recurse back into the opener.  A thread-id guard
//!   (`SINK_OPENER_TID`) makes the nested call a no-op, so the recursion
//!   terminates at depth one and cannot deadlock against the open mutex.
//!
//! * **No panics across FFI.**  Every step is a raw Win32 call whose
//!   failure is swallowed; nothing on the logging path can unwind into a
//!   hooked C caller.
//!
//! * **Fork-emulation safe.**  MSYS2/Cygwin `fork()` copies the shim's
//!   initialised statics into the child, so an inherited handle would
//!   make the child append to its *parent's* file under the parent's
//!   name.  The sink therefore records the owning PID next to the handle
//!   (the same pattern `windows::mod::CONNECTION_OWNER_PID` uses) and
//!   re-opens under the child's own name when the PID does not match.

use std::ffi::OsStr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

/// Environment variable selecting the per-process file sink.  Its value
/// is a directory that must already exist; the shim writes one
/// `agentharborfs-shim-<image>-<pid>.log` file per process into it.
pub const ENV_INTERPOSE_LOG_DIR: &str = "AGENTHARBORFS_INTERPOSE_LOG_DIR";

/// Set once at shim init from `AGENTHARBORFS_INTERPOSE_LOG`. All per-hook
/// log paths consult this with a single relaxed load.
static LOG_ENABLED: AtomicBool = AtomicBool::new(false);

/// Set at shim init when `AGENTHARBORFS_INTERPOSE_LOG_DIR` names a
/// directory, i.e. when the operator explicitly asked for the per-process
/// **file** sink.
///
/// Read on the (cold) fallback path in [`write_line`] to decide what to do
/// when the file cannot be opened. An atomic rather than a peek at
/// [`LOG_DIR`] because that one is behind a `Mutex` that must never be
/// taken per log line.
static FILE_SINK_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Initialise the logging gate from the environment.  Called exactly
/// once during shim init (after `init()` reads the pipe/workdir env
/// vars).  Safe to call multiple times — subsequent calls re-read the
/// env vars, useful in tests.
pub fn init() {
    let explicit = std::env::var("AGENTHARBORFS_INTERPOSE_LOG").map(|v| v == "1").unwrap_or(false);
    // Capture the log directory once.  Reading it here (rather than on
    // the logging path) keeps `getenv` off the hot path and makes the
    // sink choice stable for the lifetime of the process even if the
    // program mutates its own environment.
    let dir = std::env::var(ENV_INTERPOSE_LOG_DIR).ok().filter(|d| !d.trim().is_empty());
    let dir_enabled = dir.is_some();
    // Register the directory with the skip-list so the shim's own log
    // writes bypass path classification.  Without this the M4
    // outside-workspace write-deny refuses the log file whenever the
    // operator points the sink at a directory that is not inside the
    // workspace — which is the normal case — and the file sink silently
    // degrades back to the interleaved shared stderr pipe.
    if let Some(ref d) = dir {
        super::skiplist::set_log_dir_prefix(d);
    }
    set_log_dir(dir);
    // Publish the "file sink was explicitly requested" flag BEFORE
    // enabling the channel, so no log line can observe logging as enabled
    // while still believing the shared-stderr sink is the intended one.
    FILE_SINK_REQUESTED.store(dir_enabled, Ordering::Release);
    LOG_ENABLED.store(explicit || dir_enabled, Ordering::Release);
}

/// Cheapest possible probe: a single relaxed atomic load.  Hooks call
/// this on every invocation; when logging is off it returns `false` in
/// constant time and the calling hook short-circuits.
#[inline]
pub fn is_enabled() -> bool {
    LOG_ENABLED.load(Ordering::Relaxed)
}

// ─── Per-process file sink ──────────────────────────────────────────────
//
// See the module docs for the safety rules this section implements.

/// Directory configured via `AGENTHARBORFS_INTERPOSE_LOG_DIR`, captured at
/// `init()`.  `None` ⇒ the shared-stderr sink is used.
///
/// A `Mutex` rather than a `OnceLock` because `init()` is deliberately
/// re-callable (tests re-run it after mutating the environment).  It is
/// only read on the cold open path, never per log line.
static LOG_DIR: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Raw `HANDLE` (as `usize`) of this process's log file, or 0 when not
/// yet opened.  `usize` so the static is `Sync` without a wrapper.
static SINK_HANDLE: AtomicUsize = AtomicUsize::new(0);

/// PID that opened [`SINK_HANDLE`].  A mismatch means the handle was
/// inherited through MSYS2/Cygwin fork emulation and must be re-opened
/// under this process's own name.
static SINK_OWNER_PID: AtomicU32 = AtomicU32::new(0);

/// PID for which opening the log file failed.  Remembered so a bad
/// `AGENTHARBORFS_INTERPOSE_LOG_DIR` costs one failed `CreateFileW` per
/// process rather than one per log line.
static SINK_FAILED_PID: AtomicU32 = AtomicU32::new(0);

/// Thread that is currently inside `open_sink`.  Opening the log file
/// calls the *hooked* `CreateFileW`, whose hook logs its own routing
/// decision; without this guard that nested log call would recurse back
/// into `open_sink` and deadlock on [`SINK_OPEN_LOCK`].  0 = no thread.
static SINK_OPENER_TID: AtomicU32 = AtomicU32::new(0);

/// Serialises the one-time open so two threads racing on the first log
/// line cannot leak a second handle.
static SINK_OPEN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Minimal raw Win32 surface used by the file sink.
///
/// Declared with the canonical `windows-sys` types so this `extern` block
/// agrees with the ones the `stackable_hooks::hook!` macro emits for the
/// same symbols — two divergent declarations of one symbol trip
/// `-Wclashing-extern-declarations` and can miscompile stack layouts.
/// Same rationale as `windows::mod::write_fork_probe_marker`.
mod raw {
    use windows_sys::Win32::Foundation::{FILETIME, HANDLE, SYSTEMTIME};
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn CreateFileW(
            lpFileName: *const u16,
            dwDesiredAccess: u32,
            dwShareMode: u32,
            lpSecurityAttributes: *const SECURITY_ATTRIBUTES,
            dwCreationDisposition: u32,
            dwFlagsAndAttributes: u32,
            hTemplateFile: HANDLE,
        ) -> HANDLE;
        pub fn WriteFile(
            hFile: HANDLE,
            lpBuffer: *const u8,
            nNumberOfBytesToWrite: u32,
            lpNumberOfBytesWritten: *mut u32,
            lpOverlapped: *mut core::ffi::c_void,
        ) -> i32;
        pub fn GetCurrentProcessId() -> u32;
        pub fn GetCurrentThreadId() -> u32;
        pub fn GetLastError() -> u32;
        pub fn SetLastError(dwErrCode: u32);
        pub fn GetSystemTimeAsFileTime(lpSystemTimeAsFileTime: *mut FILETIME);
        pub fn FileTimeToSystemTime(
            lpFileTime: *const FILETIME,
            lpSystemTime: *mut SYSTEMTIME,
        ) -> i32;
        pub fn GetModuleFileNameW(
            hModule: *mut core::ffi::c_void,
            lpFilename: *mut u16,
            nSize: u32,
        ) -> u32;
        /// Debugger-only output channel; a no-op when nothing is
        /// listening.  Used as the fallback sink so a failed log-file open
        /// can never write into the sandboxed program's own streams.
        /// <https://learn.microsoft.com/en-us/windows/win32/api/debugapi/nf-debugapi-outputdebugstringw>
        pub fn OutputDebugStringW(lpOutputString: *const u16);
    }

    /// `FILE_APPEND_DATA` *without* `FILE_WRITE_DATA`: writes through such
    /// a handle are always appended at the end of file, which is what makes
    /// concurrent lock-free `WriteFile` calls non-interleaving.
    pub const FILE_APPEND_DATA: u32 = 0x0004;
    pub const FILE_SHARE_READ: u32 = 0x0000_0001;
    pub const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    pub const FILE_SHARE_DELETE: u32 = 0x0000_0004;
    pub const OPEN_ALWAYS: u32 = 4;
    pub const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
}

/// Store the configured log directory.  Separate function so `init()`
/// stays readable and so poisoning is handled in exactly one place.
fn set_log_dir(dir: Option<String>) {
    if let Ok(mut slot) = LOG_DIR.lock() {
        // A changed (or cleared) directory invalidates any previously
        // opened sink; drop the cached handle bookkeeping so the next log
        // line re-opens against the new destination.  The old handle is
        // intentionally *not* closed here: another thread may be mid
        // `WriteFile` on it, and leaking one handle for the lifetime of the
        // process is strictly safer than a use-after-close in a DLL we
        // injected into someone else's process.  In production `init()`
        // runs once, so this path is test-only.
        if *slot != dir {
            SINK_HANDLE.store(0, Ordering::Release);
            SINK_OWNER_PID.store(0, Ordering::Release);
            SINK_FAILED_PID.store(0, Ordering::Release);
        }
        *slot = dir;
    }
}

/// Sanitise a process image basename for use inside a file name.
/// Anything outside `[A-Za-z0-9._-]` becomes `_` so a weird image name
/// can never escape the configured directory or produce an invalid path.
fn sanitize_image(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '.' || ch == '_' || ch == '-' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        out.push_str("unknown");
    }
    out
}

/// This process's image basename (e.g. `gcc.exe`), resolved through the
/// raw `GetModuleFileNameW(NULL)` rather than `std::env::current_exe()`
/// so it cannot re-enter the shim's own path hooks.
fn process_image_name() -> String {
    let mut buf = [0u16; 512];
    // SAFETY: `hModule = NULL` asks for the current process image; the
    // buffer length is passed in elements as the API requires.
    let len = unsafe {
        raw::GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32)
    };
    if len == 0 {
        return "unknown".to_string();
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    let base = full.rsplit(['\\', '/']).next().unwrap_or(&full);
    sanitize_image(base)
}

/// Return this process's log-file `HANDLE`, opening it on first use.
/// Returns `None` when no directory is configured or the open failed.
fn sink_handle() -> Option<*mut core::ffi::c_void> {
    // SAFETY: plain kernel32 queries with no arguments.
    let pid = unsafe { raw::GetCurrentProcessId() };

    let cached = SINK_HANDLE.load(Ordering::Acquire);
    if cached != 0 && SINK_OWNER_PID.load(Ordering::Acquire) == pid {
        return Some(cached as *mut core::ffi::c_void);
    }
    if SINK_FAILED_PID.load(Ordering::Acquire) == pid {
        return None;
    }
    open_sink(pid)
}

/// Cold path of [`sink_handle`].
#[cold]
fn open_sink(pid: u32) -> Option<*mut core::ffi::c_void> {
    // SAFETY: plain kernel32 query.
    let tid = unsafe { raw::GetCurrentThreadId() };
    // Re-entrancy guard: the `CreateFileW` below is hooked, and the hook
    // logs, which lands back here.  Bail out on the nested call so the
    // recursion terminates and we never try to re-acquire the open lock
    // from the thread that already holds it.
    if SINK_OPENER_TID.load(Ordering::Acquire) == tid {
        return None;
    }

    let Ok(_open_guard) = SINK_OPEN_LOCK.lock() else {
        // Poisoned: another thread panicked while opening.  Treat the sink
        // as unavailable rather than propagating a panic through FFI.
        return None;
    };

    // Re-check under the lock: another thread may have opened it while we
    // were blocked.
    let cached = SINK_HANDLE.load(Ordering::Acquire);
    if cached != 0 && SINK_OWNER_PID.load(Ordering::Acquire) == pid {
        return Some(cached as *mut core::ffi::c_void);
    }
    if SINK_FAILED_PID.load(Ordering::Acquire) == pid {
        return None;
    }

    let dir = match LOG_DIR.lock() {
        Ok(slot) => slot.clone(),
        Err(_) => None,
    };
    let dir = dir?;

    let path = format!(
        "{}\\agentharborfs-shim-{}-{}.log",
        dir.trim_end_matches(['\\', '/']),
        process_image_name(),
        pid
    );
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();

    SINK_OPENER_TID.store(tid, Ordering::Release);
    // SAFETY: `wide` is NUL-terminated and outlives the call.  Share flags
    // are maximally permissive so a developer can `tail` the file while the
    // build runs and so a stale handle in another process never blocks us.
    let handle = unsafe {
        raw::CreateFileW(
            wide.as_ptr(),
            raw::FILE_APPEND_DATA,
            raw::FILE_SHARE_READ | raw::FILE_SHARE_WRITE | raw::FILE_SHARE_DELETE,
            std::ptr::null(),
            raw::OPEN_ALWAYS,
            raw::FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    SINK_OPENER_TID.store(0, Ordering::Release);

    // INVALID_HANDLE_VALUE is (HANDLE)-1.
    if handle.is_null() || handle as usize == usize::MAX {
        // SAFETY: plain kernel32 query, no pointer arguments.
        let err = unsafe { raw::GetLastError() };
        SINK_FAILED_PID.store(pid, Ordering::Release);
        // Report exactly once per process (this branch runs once — the
        // failure is memoized in SINK_FAILED_PID), on the debugger
        // channel rather than stderr: this process's diagnostics are
        // about to be dropped, and saying so on the program's own stderr
        // would be the very corruption `write_line` exists to prevent.
        // A log directory on the workspace's drive is the expected cause
        // — the sandbox redirects that whole drive letter at the
        // AgentHarborFS branch, where non-workspace paths are read-only
        // (`specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md`
        // §5.2 row 3). Point the variable at a drive the sandbox does
        // not redirect.
        write_debugger_line(&format!(
            "[agentharborfs-interpose-shim] pid={pid} cannot open its log file \
             {path}: CreateFileW failed with GetLastError()={err}. This \
             process's diagnostics are DROPPED rather than written to its \
             own stderr. Point AGENTHARBORFS_INTERPOSE_LOG_DIR at a \
             directory on a drive the sandbox does not redirect."
        ));
        return None;
    }

    SINK_HANDLE.store(handle as usize, Ordering::Release);
    SINK_OWNER_PID.store(pid, Ordering::Release);
    Some(handle)
}

/// UTC wall-clock timestamp fields for one log line: the raw FILETIME
/// tick count and a human `HH:MM:SS.mmm` rendering of it.
fn timestamp() -> (u64, String) {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};

    let mut ft = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    // SAFETY: out-parameter is a live, correctly typed local.
    unsafe { raw::GetSystemTimeAsFileTime(&mut ft) };
    let ticks = ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64;

    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers reference live, correctly typed locals.
    let ok = unsafe { raw::FileTimeToSystemTime(&ft, &mut st) };
    if ok == 0 {
        return (ticks, "-".to_string());
    }
    (
        ticks,
        format!(
            "{:02}:{:02}:{:02}.{:03}",
            st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
        ),
    )
}

/// Emit one line on the debugger channel (`OutputDebugStringW`).
///
/// The escape hatch for a process whose per-process log file could not be
/// opened. It reaches a debugger / DebugView / ETW consumer and is a no-op
/// otherwise, and — crucially — it is **not** one of the program's own
/// streams, so it cannot appear in anything the sandboxed program writes.
/// See [`write_line`] for why that property is required.
///
/// <https://learn.microsoft.com/en-us/windows/win32/api/debugapi/nf-debugapi-outputdebugstringw>
#[cold]
fn write_debugger_line(line: &str) {
    // One allocation, NUL-terminated UTF-16, as the API requires.
    let wide: Vec<u16> = line
        .encode_utf16()
        .chain("\r\n".encode_utf16())
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    unsafe { raw::OutputDebugStringW(wide.as_ptr()) };
}

/// Write one already-formatted line (without trailing newline) to the
/// active sink.
///
/// Sink selection:
///
/// * per-process file, when `AGENTHARBORFS_INTERPOSE_LOG_DIR` is
///   configured and the file opened;
/// * the debugger channel ([`write_debugger_line`]), when that directory
///   was configured but the file could NOT be opened;
/// * the shared stderr the process inherited, when no directory was
///   configured at all (the historical default).
///
/// ## Why a failed file sink must not fall back to stderr
///
/// It used to, and that broke the invariant this module is built on:
/// **the logging channel is observationally transparent, so enabling
/// diagnostics can never change program behaviour** (see the last-error
/// save/restore in [`log_line_inner`] and its comment, which exists for
/// exactly that reason). Writing shim diagnostics onto the sandboxed
/// program's own stderr is not transparent — it injects lines into a
/// stream the program produces, and anything that merges that stream
/// (`cmd /c dir /b listing 2>&1 | grep -c .`, `VAR="$(mkdir … 2>&1)"`)
/// silently mixes shim output into program output. Measured: a 12-entry
/// directory counted as 58 lines, and the first line of a `$(mkdir …
/// 2>&1)` capture was a hook trace instead of `mkdir`'s error text.
///
/// This is not a hypothetical misconfiguration. A sandbox launch
/// redirects the workspace's whole DOS drive letter at the AgentHarborFS
/// branch (`crates/ah-cli/src/sandbox.rs`), and per
/// `specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md` §5.2 row 3
/// non-workspace paths on that drive are read-only — so a log directory
/// on the workspace's drive is *unwritable by construction*, for every
/// process in the tree since the device map started reaching descendants
/// (`9d5735213`). The operator's mistake must cost diagnostics, never
/// correctness of the program under test.
///
/// Nothing is lost silently: the same failure is reported once per
/// process through the debugger channel by [`open_sink`].
fn write_line(line: &str) {
    if let Some(handle) = sink_handle() {
        // One `WriteFile` per line: see the module docs for why this is
        // what keeps concurrent lines from shredding.
        let mut bytes = String::with_capacity(line.len() + 2);
        bytes.push_str(line);
        bytes.push_str("\r\n");
        let buf = bytes.as_bytes();
        let mut written: u32 = 0;
        // SAFETY: `buf` is live for the duration of the call and its
        // length fits u32 (log lines are bounded by path lengths).
        unsafe {
            raw::WriteFile(
                handle,
                buf.as_ptr(),
                buf.len() as u32,
                &mut written,
                std::ptr::null_mut(),
            )
        };
        return;
    }
    if FILE_SINK_REQUESTED.load(Ordering::Relaxed) {
        write_debugger_line(line);
        return;
    }
    eprintln!("{line}");
}

/// Emit a free-form diagnostic line through the active sink, adding the
/// standard `[agentharborfs-interpose-shim] ts=… ft=… pid=… tid=…` preamble.
///
/// Used by shim components whose diagnostics are not per-hook (the ctor's
/// `dll-loaded` / `init` lines, daemon-connection failures, …) so that
/// *all* shim output for a process lands in that process's own file.
/// No-op when logging is disabled.
pub fn log_line(body: &str) {
    if !is_enabled() {
        return;
    }
    log_line_inner(body);
}

/// Like [`log_line`] but emitted even when the diagnostic gate is off.
///
/// Reserved for messages the shim has always printed unconditionally
/// (e.g. "failed to connect to daemon"): they still need to reach the
/// per-process file when one is configured, instead of being shredded on
/// the shared stderr pipe.
pub fn log_line_unconditional(body: &str) {
    log_line_inner(body);
}

#[cold]
fn log_line_inner(body: &str) {
    // Preserve the caller's thread-local last-error across the whole
    // logging path.  Every sink ultimately calls `WriteFile` (directly for
    // the file sink, via `eprintln!` for the stderr sink), and `WriteFile`
    // overwrites `GetLastError()` even when it succeeds.  Applications DO
    // read last-error right after a hooked API returns — MSYS2 git's
    // `opendir()` reports `ENOENT` only when last-error is
    // `ERROR_FILE_NOT_FOUND`, so a stray 0 left behind by the logger turns
    // "directory does not exist" into "Bad file descriptor" (see the
    // comment on `hooks::dir_iter_open`).  Saving and restoring here makes
    // the logging channel observationally transparent, so enabling
    // diagnostics can never change program behaviour.
    // SAFETY: plain kernel32 queries with no pointer arguments.
    let saved_error = unsafe { raw::GetLastError() };

    let (ticks, human) = timestamp();
    // SAFETY: plain kernel32 queries.
    let (pid, tid) = unsafe { (raw::GetCurrentProcessId(), raw::GetCurrentThreadId()) };
    write_line(&format!(
        "[agentharborfs-interpose-shim] ts={human} ft={ticks} pid={pid} tid={tid} {body}"
    ));

    // SAFETY: plain kernel32 call restoring the value we just read.
    unsafe { raw::SetLastError(saved_error) };
}

/// Outcome reported by a hook for the structured log.  Kept opaque so
/// the hooks can pass either a POSIX errno (from a daemon `Error`) or
/// an NTSTATUS (from an NT-API hook) without leaking the discriminant
/// into the log format.
pub enum Outcome {
    Ok,
    /// Win32 / NTSTATUS / posix-errno value.  Rendered as hex if the
    /// high bit is set (NTSTATUS), decimal otherwise (errno / Win32).
    Error(u32),
}

impl Outcome {
    /// Convert a successful daemon response into `Ok`.  Convenience
    /// constructor so hooks can write `Outcome::from_ok()`.
    pub fn from_ok() -> Self {
        Outcome::Ok
    }
}

/// Helper: convert a `&str` into a display-form suitable for the log.
/// Empty/None inputs collapse to `-` so grep patterns don't have to
/// special-case missing fields.
fn or_dash(s: Option<&OsStr>) -> std::borrow::Cow<'_, str> {
    match s {
        Some(os) if !os.is_empty() => os.to_string_lossy(),
        _ => std::borrow::Cow::Borrowed("-"),
    }
}

/// Format an outcome for the log line.
fn outcome_str(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Ok => "ok".to_string(),
        Outcome::Error(code) => {
            if *code >= 0x8000_0000 {
                // NTSTATUS-shape — print in hex with the leading 0x so
                // the reader can match it against ntstatus.h.
                format!("error:0x{:08X}", code)
            } else {
                format!("error:{}", code)
            }
        }
    }
}

/// Emit one structured log line for a hook invocation.
///
/// `api` — the API name (e.g. `"CreateFileW"`, `"NtCreateFile"`).
/// Passed as a `&'static str` because it's always a literal at the
/// call site (no allocation).
///
/// `raw` — the path as received from the caller, before any
/// canonicalisation.  `None` for hooks that don't take a path (or
/// took the path via a base-handle the shim can't resolve).
///
/// `resolved` — the canonicalised path forwarded to the daemon, or
/// `None` when the hook either short-circuited via the skip-list /
/// out-of-scope path, or never reached the canonicalisation step.
///
/// `request_kind` — short label for the daemon request shape
/// (`"FdOpen"`, `"Stat"`, `"Rename"`, …).  Pass `"none"` for hooks
/// that short-circuit without ever sending a daemon request (e.g.
/// skip-list pass-through).
///
/// `outcome` — what the hook returned.  See [`Outcome`].
///
/// The function does NOTHING if `AGENTHARBORFS_INTERPOSE_LOG` is unset / 0
/// (the silent-when-disabled invariant).
pub fn log_hook(
    api: &'static str,
    raw: Option<&OsStr>,
    resolved: Option<&OsStr>,
    request_kind: &'static str,
    outcome: Outcome,
) {
    // Fast path: a single relaxed load.  Constant-time return when
    // logging is off.  The `#[inline]` on `is_enabled` lets LLVM lower
    // this to a single load+test+branch in callers.
    if !is_enabled() {
        return;
    }
    log_hook_inner(api, raw, resolved, request_kind, outcome);
}

/// Out-of-line slow path so the fast-path branch in `log_hook` is
/// just a load + branch.  Marked `#[cold]` so the compiler keeps it
/// out of the hot icache.
#[cold]
fn log_hook_inner(
    api: &'static str,
    raw: Option<&OsStr>,
    resolved: Option<&OsStr>,
    request_kind: &'static str,
    outcome: Outcome,
) {
    let raw_s = or_dash(raw);
    let resolved_s = or_dash(resolved);
    let outcome_s = outcome_str(&outcome);
    // `resolved=` doubles as the routing decision: a concrete path means
    // the call was forwarded to the daemon under that name, `-` means the
    // hook short-circuited (skip-list / out-of-scope / pre-canonicalisation
    // failure).  `req=none` distinguishes "never sent a daemon request".
    log_line_inner(&format!(
        "hook={api} raw={raw_s} resolved={resolved_s} req={request_kind} outcome={outcome_s}"
    ));
}

/// Variant of `log_hook` that accepts `&str` raw/resolved arguments.
/// Most Win32/NT hooks have already decoded the UTF-16 path to a
/// `String` by the time they decide to log, so this avoids a redundant
/// OsStr round-trip.
pub fn log_hook_str(
    api: &'static str,
    raw: Option<&str>,
    resolved: Option<&str>,
    request_kind: &'static str,
    outcome: Outcome,
) {
    if !is_enabled() {
        return;
    }
    let raw_os = raw.map(OsStr::new);
    let resolved_os = resolved.map(OsStr::new);
    log_hook_inner(api, raw_os, resolved_os, request_kind, outcome);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcome_str_ok() {
        assert_eq!(outcome_str(&Outcome::Ok), "ok");
    }

    #[test]
    fn outcome_str_low_code_decimal() {
        // Posix errno / Win32 error code: decimal.
        assert_eq!(outcome_str(&Outcome::Error(5)), "error:5");
        assert_eq!(outcome_str(&Outcome::Error(32)), "error:32");
    }

    #[test]
    fn outcome_str_ntstatus_hex() {
        // STATUS_OBJECT_NAME_NOT_FOUND = 0xC0000034 — high bit set, hex form.
        assert_eq!(outcome_str(&Outcome::Error(0xC0000034)), "error:0xC0000034");
    }

    #[test]
    fn or_dash_replaces_empty_with_dash() {
        let empty = std::ffi::OsString::from("");
        assert_eq!(or_dash(Some(empty.as_os_str())), "-");
        assert_eq!(or_dash(None), "-");
    }

    #[test]
    fn or_dash_passes_through_non_empty() {
        let s = std::ffi::OsString::from("foo");
        assert_eq!(or_dash(Some(s.as_os_str())), "foo");
    }

    #[test]
    fn log_hook_silent_when_disabled() {
        // We can't easily capture stderr from inside the test process
        // without third-party dependencies, but we CAN verify the
        // fast-path branch returns without touching the formatter.
        // The relaxed load + branch is the only observable effect when
        // disabled.  This test pins the public API contract: the
        // function is callable with arbitrary arguments and returns
        // without panicking.
        LOG_ENABLED.store(false, Ordering::Release);
        log_hook(
            "test_api",
            Some(OsStr::new("foo")),
            Some(OsStr::new("bar")),
            "Stat",
            Outcome::Ok,
        );
        log_hook_str(
            "test_api",
            Some("foo"),
            Some("bar"),
            "Stat",
            Outcome::Error(5),
        );
    }

    #[test]
    fn init_reads_env() {
        // Save and restore the env var so the test doesn't leak into
        // siblings.  init() reads AGENTHARBORFS_INTERPOSE_LOG=1 ⇒ enabled.
        let prior = std::env::var_os("AGENTHARBORFS_INTERPOSE_LOG");
        // SAFETY: process-wide env mutation; this test is sensitive to
        // parallel execution but the result is observable only through
        // LOG_ENABLED which we restore at the end.
        unsafe {
            std::env::set_var("AGENTHARBORFS_INTERPOSE_LOG", "1");
        }
        init();
        assert!(is_enabled());
        unsafe {
            std::env::set_var("AGENTHARBORFS_INTERPOSE_LOG", "0");
        }
        init();
        assert!(!is_enabled());
        // Restore.
        unsafe {
            match prior {
                Some(v) => std::env::set_var("AGENTHARBORFS_INTERPOSE_LOG", v),
                None => std::env::remove_var("AGENTHARBORFS_INTERPOSE_LOG"),
            }
        }
        // Re-init so the rest of the test process observes the restored value.
        init();
    }

    /// Restore both log-sink env vars on drop so a panicking assertion
    /// cannot leak sink configuration into sibling tests in the same
    /// process.
    struct SinkEnvGuard {
        log: Option<std::ffi::OsString>,
        dir: Option<std::ffi::OsString>,
    }

    impl SinkEnvGuard {
        fn capture() -> Self {
            Self {
                log: std::env::var_os("AGENTHARBORFS_INTERPOSE_LOG"),
                dir: std::env::var_os(ENV_INTERPOSE_LOG_DIR),
            }
        }
    }

    impl Drop for SinkEnvGuard {
        fn drop(&mut self) {
            // SAFETY: process-wide env mutation, same contract as the
            // sibling `init_reads_env` test.
            unsafe {
                match self.log.take() {
                    Some(v) => std::env::set_var("AGENTHARBORFS_INTERPOSE_LOG", v),
                    None => std::env::remove_var("AGENTHARBORFS_INTERPOSE_LOG"),
                }
                match self.dir.take() {
                    Some(v) => std::env::set_var(ENV_INTERPOSE_LOG_DIR, v),
                    None => std::env::remove_var(ENV_INTERPOSE_LOG_DIR),
                }
            }
            init();
        }
    }

    /// **Regression gate for shim diagnostics landing on the sandboxed
    /// program's stderr.**
    ///
    /// When `AGENTHARBORFS_INTERPOSE_LOG_DIR` is set, the operator asked
    /// for per-process files. If the file cannot be opened (the normal
    /// case for a directory on the workspace's drive, which the sandbox
    /// redirects at the AgentHarborFS branch and exposes read-only per
    /// `specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md` §5.2 row
    /// 3), the lines must go to the debugger channel — NOT to stderr,
    /// where anything merging `2>&1` counts them as program output. That
    /// mix-up made `cmd /c dir /b listing 2>&1 | grep -c .` report 58
    /// lines for a 12-entry directory.
    #[test]
    fn a_configured_log_dir_suppresses_the_stderr_sink() {
        let _guard = SinkEnvGuard::capture();
        // SAFETY: see `SinkEnvGuard`.
        unsafe {
            std::env::set_var("AGENTHARBORFS_INTERPOSE_LOG", "1");
            std::env::set_var(ENV_INTERPOSE_LOG_DIR, "Z:\\definitely-not-a-real-dir");
        }
        init();
        assert!(is_enabled(), "a log directory implies logging is enabled");
        assert!(
            FILE_SINK_REQUESTED.load(Ordering::Acquire),
            "an explicitly configured AGENTHARBORFS_INTERPOSE_LOG_DIR must \
             disable the stderr fallback, so a failed file open drops the \
             line to the debugger channel instead of injecting it into the \
             sandboxed program's own stderr"
        );
        // The line must be emittable without panicking through the
        // fallback path (the directory above cannot be opened).
        log_line_unconditional("regression probe");
    }

    /// The complement: with no directory configured, the historical
    /// shared-stderr sink stays in force. Several CLI-level tests assert
    /// on `hook=…` lines appearing in the sandboxed child's stderr, and
    /// they must keep working.
    #[test]
    fn without_a_log_dir_the_stderr_sink_remains_the_default() {
        let _guard = SinkEnvGuard::capture();
        // SAFETY: see `SinkEnvGuard`.
        unsafe {
            std::env::set_var("AGENTHARBORFS_INTERPOSE_LOG", "1");
            std::env::remove_var(ENV_INTERPOSE_LOG_DIR);
        }
        init();
        assert!(is_enabled());
        assert!(
            !FILE_SINK_REQUESTED.load(Ordering::Acquire),
            "with no log directory the shim must keep writing to the stderr \
             it inherited — that is the documented default sink and the \
             channel the CLI-level hook-trace assertions read"
        );
    }

    /// An empty / whitespace-only directory value is "not configured", not
    /// "configured with a blank path" — otherwise setting the variable to
    /// `""` would silence diagnostics entirely.
    #[test]
    fn a_blank_log_dir_is_treated_as_unconfigured() {
        let _guard = SinkEnvGuard::capture();
        // SAFETY: see `SinkEnvGuard`.
        unsafe {
            std::env::set_var("AGENTHARBORFS_INTERPOSE_LOG", "1");
            std::env::set_var(ENV_INTERPOSE_LOG_DIR, "   ");
        }
        init();
        assert!(!FILE_SINK_REQUESTED.load(Ordering::Acquire));
    }
}

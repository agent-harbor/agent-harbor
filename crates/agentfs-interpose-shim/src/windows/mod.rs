// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows interpose shim for AgentFS.
//!
//! This module hooks Win32 filesystem APIs using Detours (via `stackable-hooks`)
//! and forwards operations to the AgentFS daemon over named pipes.
//!
//! The shim is compiled as a cdylib (DLL) and injected into child processes
//! via `DetourCreateProcessWithDllsW`.
//!
//! # Initialization
//!
//! The DLL initialization is split into two phases to respect the Windows
//! loader lock constraint (no blocking I/O during DllMain):
//!
//! 1. **DllMain phase** (`#[ctor::ctor]`): Only reads environment variables
//!    and stores configuration. No I/O, no pipe connections.
//! 2. **Lazy init phase** (first hook call): Connects to the daemon pipe,
//!    performs the handshake, and activates hooks.

pub mod connection;
pub mod error_map;
pub mod handle_hooks;
pub mod handle_map;
pub mod hooks;
pub mod log;
pub mod nt_hooks;
pub mod process_hooks;
pub mod skiplist;

use once_cell::sync::OnceCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use connection::DaemonConnection;

/// Global daemon connection, lazily initialized on first hook call.
static CONNECTION: OnceCell<Mutex<DaemonConnection>> = OnceCell::new();

/// Whether the DLL detected a valid configuration (env vars present).
static CONFIGURED: AtomicBool = AtomicBool::new(false);

/// Pipe name read from environment during DLL attach.
static PIPE_NAME: OnceCell<String> = OnceCell::new();

/// The working directory root (canonicalized). Hooks only interpose on paths
/// under this directory and convert them to relative paths for the daemon.
static WORKDIR_ROOT: OnceCell<String> = OnceCell::new();

/// Whether initialization has been attempted (to avoid retrying on failure).
static INIT_ATTEMPTED: AtomicBool = AtomicBool::new(false);

/// Initialize the interpose shim configuration.
///
/// Called from `#[ctor::ctor]` during DLL attach. Only reads environment
/// variables — no I/O or blocking calls (loader lock is held).
pub fn init() {
    // Detours child-process propagation requires this call BEFORE any
    // other Detours operation.  `DetourRestoreAfterWith()` restores the
    // import table that `DetourCreateProcessWithDllsW` temporarily
    // modified in the parent so the child's IAT works as expected for
    // subsequent in-process detours.  When the shim is loaded outside
    // a Detours-injected context (e.g. via LoadLibrary), this is a
    // no-op (returns FALSE).  Either way it MUST come first — calling
    // it after any other Detours API can corrupt the runtime state.
    //
    // This also pre-warms the cache of injected DLL paths (read from
    // the parent's helper payload) that `process_hooks::CreateProcess*`
    // uses to propagate injection to grandchildren.
    process_hooks::init_child_propagation();

    // Initialise the per-hook log gate from the environment.  This is a
    // single AtomicBool write; every subsequent hook invocation does a
    // relaxed load and short-circuits to no-op when disabled (see
    // `windows::log` module docs).  Reading the env var once here keeps
    // the hot path free of getenv() calls.
    log::init();

    // Diagnostic: emit a single line whenever the shim's ctor fires, gated on
    // AGENTFS_INTERPOSE_LOG=1 to keep production runs silent.  Helpful when
    // diagnosing "DLL didn't load" vs "DLL loaded but env was missing" — the
    // first shows nothing in the child stderr, the second shows this line
    // with `<unset>` for the missing var.
    if log::is_enabled() {
        let pid = std::process::id();
        let pipe = std::env::var("AGENTFS_INTERPOSE_PIPE").unwrap_or_else(|_| "<unset>".into());
        let workdir =
            std::env::var("AGENTFS_INTERPOSE_WORKDIR").unwrap_or_else(|_| "<unset>".into());
        eprintln!("[agentfs-interpose-shim] init pid={pid} pipe={pipe} workdir={workdir}");
    }

    let pipe_name = match std::env::var("AGENTFS_INTERPOSE_PIPE") {
        Ok(name) => name,
        Err(_) => {
            // No pipe configured — this process was not launched by InterposeMode.
            return;
        }
    };

    // Read the working directory root — hooks only interpose paths under this dir.
    if let Ok(workdir) = std::env::var("AGENTFS_INTERPOSE_WORKDIR") {
        // Canonicalize to resolve short names (8.3) to long names, then
        // normalize to lowercase with forward slashes for consistent matching.
        let canonical =
            std::fs::canonicalize(&workdir).unwrap_or_else(|_| std::path::PathBuf::from(&workdir));
        let canonical_str = canonical.to_string_lossy().to_string();
        // Strip \\?\ prefix added by canonicalize on Windows
        let stripped = canonical_str.strip_prefix(r"\\?\").unwrap_or(&canonical_str);
        let normalized = stripped.replace('\\', "/").to_lowercase();
        // Ensure it ends with / for prefix matching
        let with_slash = if normalized.ends_with('/') {
            normalized
        } else {
            format!("{}/", normalized)
        };
        let _ = WORKDIR_ROOT.set(with_slash);
    }

    let _ = PIPE_NAME.set(pipe_name);
    CONFIGURED.store(true, Ordering::Release);
}

/// Check if a path is under the interposed working directory.
/// Returns the path relative to the workdir root (using forward slashes), or None.
///
/// IMPORTANT: This function must NOT call any hooked Win32 APIs (CreateFileW, etc.)
/// to avoid infinite recursion. It uses GetLongPathNameW which is not hooked.
pub fn relativize_path(abs_path: &str) -> Option<String> {
    let root = WORKDIR_ROOT.get()?;

    // Resolve short path names (8.3) to long names using GetLongPathNameW.
    // This API doesn't open files so it won't trigger our hooks.
    let long_path = get_long_path_name(abs_path).unwrap_or_else(|| abs_path.to_string());

    let normalized = long_path.replace('\\', "/").to_lowercase();
    // Root already ends with '/'
    if normalized.starts_with(root.as_str()) {
        let rel_start = root.len(); // root ends with '/' so this skips the separator
        let rel = &long_path[rel_start..];
        let rel = rel.trim_start_matches(['/', '\\']);
        if rel.is_empty() {
            Some(".".to_string())
        } else {
            Some(rel.replace('\\', "/"))
        }
    } else {
        None
    }
}

/// Normalize an input path string (possibly with NT-namespace prefixes, MSYS-
/// style forward slashes, relative segments, etc.) into a host-absolute
/// Windows path suitable for the daemon's path-mediated handlers.
///
/// Strips the `\\?\` and `\??\` prefixes that NT-API and Win32 long-path
/// helpers attach. If the input is relative, resolves against the per-process
/// CWD (via `GetCurrentDirectoryW`, which is not hooked).
///
/// This function must NOT call any hooked Win32 APIs (CreateFileW, etc.) to
/// avoid infinite recursion.
///
/// # NT-namespace classification
///
/// The NT `\??\` prefix introduces the "DosDevices" namespace, which contains
/// BOTH drive-letter aliases (`\??\C:`, `\??\D:`) AND named-device aliases
/// (`\??\MountPointManager`, `\??\Nsi`, `\??\KsecDD`, `\??\NamedPipe\foo`, …).
/// Similarly, `\??\Device\…` and `\??\Volume{…}` reach the NT device tree
/// directly, not the filesystem. The shim mediates ONLY filesystem paths —
/// it must NOT treat a bare NT-device name as a workspace-relative file and
/// must NOT prepend the workspace dir to it (which would send a bogus
/// "<workspace>/MountPointManager" path to the daemon and earn 0xC00000E5).
///
/// Returns `None` for inputs that resolve to an NT device / named pipe /
/// non-filesystem object — the caller should pass through to the real API.
/// Returns `Some(absolute_path)` only for inputs that look like filesystem
/// paths (drive-letter form, UNC form, or relative paths that resolve against
/// the CWD).
pub fn canonicalize_for_daemon(input: &str) -> Option<String> {
    if input.is_empty() {
        return None;
    }

    // Strip NT and Win32 long-path namespace prefixes.  Remember whether we
    // stripped a namespace prefix — if so, a bare segment in the remainder
    // is an NT named-device alias, NOT a relative file path.
    let mut p = input;
    let mut stripped_nt_namespace = false;
    if let Some(rest) = p.strip_prefix(r"\??\") {
        p = rest;
        stripped_nt_namespace = true;
    } else if let Some(rest) = p.strip_prefix(r"\\?\") {
        p = rest;
        stripped_nt_namespace = true;
    }

    // After stripping the prefix, an empty remainder is meaningless — pass
    // through.  (This also defends against `\??\` and `\\?\` standalone.)
    if p.is_empty() {
        return None;
    }

    // Strip the "UNC\" sub-form (`\\?\UNC\server\share\…` → `\\server\share\…`).
    if let Some(rest) = p.strip_prefix("UNC\\") {
        // re-prefix with double-backslash to form a real UNC path
        let unc = format!(r"\\{}", rest);
        return Some(unc);
    }

    // If we stripped an NT-namespace prefix, the remainder must be a
    // recognizable filesystem-path form to be treated as a workspace
    // candidate.  Anything else (bare named device, `Device\…`,
    // `Volume{…}`, `pipe\…`, etc.) is an NT object → pass through.
    //
    // We check this BEFORE the CWD-prepend branch because that branch is
    // the source of the misclassification bug: a bare segment like
    // `MountPointManager` would otherwise be joined with the workspace CWD
    // and shipped to the daemon as a workspace file.
    if stripped_nt_namespace {
        // Drive-letter form (single ASCII letter followed by `:`) is the
        // only filesystem shape valid here.  Everything else under `\??\`
        // is an NT device alias.
        let bytes = p.as_bytes();
        let is_drive_letter = bytes.len() >= 2
            && (bytes[0].is_ascii_alphabetic())
            && bytes[1] == b':';
        if !is_drive_letter {
            // Bare segment, `Device\…`, `Volume{…}`, `pipe\…`, `mailslot\…`,
            // `MountPointManager`, `Nsi`, `KsecDD`, `SrpDevice`, etc.
            // All are NT-device-namespace objects → pass through.
            return None;
        }
    }

    // Try to resolve relative paths against the CWD.
    let abs = if std::path::Path::new(p).is_absolute()
        || (p.len() >= 2 && p.as_bytes().get(1) == Some(&b':'))
    {
        // Already absolute (drive-letter form like `C:\foo` is absolute).
        p.to_string()
    } else if let Some(cwd) = get_current_directory() {
        let mut joined = std::path::PathBuf::from(cwd);
        joined.push(p);
        joined.to_string_lossy().to_string()
    } else {
        // Best effort: return as-is.
        p.to_string()
    };

    // Try GetLongPathNameW to resolve 8.3 names.
    let resolved = get_long_path_name(&abs).unwrap_or(abs);
    Some(resolved)
}

/// If `abs_path` is inside the interposed workspace root, return the
/// canonicalized absolute path suitable for forwarding to the daemon's path-
/// mediated handlers; otherwise return None.
///
/// This is the variant that should be used by hooks which need to forward
/// the actual host path (FdOpen, NtCreateFile, etc.), as opposed to
/// `relativize_path` which is retained for legacy code paths that send
/// workdir-relative strings.
pub fn workspace_absolute(input: &str) -> Option<String> {
    let root = WORKDIR_ROOT.get()?;
    let canonical = canonicalize_for_daemon(input)?;
    let normalized = canonical.replace('\\', "/").to_lowercase();
    let normalized = if normalized.ends_with('/') {
        normalized
    } else {
        format!("{}/", normalized)
    };
    if normalized.starts_with(root.as_str())
        || normalized.trim_end_matches('/') == root.trim_end_matches('/')
    {
        Some(canonical)
    } else {
        None
    }
}

/// Best-effort wrapper around `GetCurrentDirectoryW`. Used by
/// `canonicalize_for_daemon` to resolve relative paths into absolute form
/// without invoking any hooked APIs.
fn get_current_directory() -> Option<String> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentDirectoryW(nBufferLength: u32, lpBuffer: *mut u16) -> u32;
    }
    let needed = unsafe { GetCurrentDirectoryW(0, std::ptr::null_mut()) };
    if needed == 0 {
        return None;
    }
    let mut buf = vec![0u16; needed as usize];
    let len = unsafe { GetCurrentDirectoryW(needed, buf.as_mut_ptr()) };
    if len == 0 || len >= needed {
        return None;
    }
    use std::os::windows::ffi::OsStringExt;
    let os_string = std::ffi::OsString::from_wide(&buf[..len as usize]);
    os_string.into_string().ok()
}

/// Use GetLongPathNameW to resolve 8.3 short path names.
/// Returns None if the path doesn't exist or can't be resolved.
fn get_long_path_name(path: &str) -> Option<String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLongPathNameW(
            lpszShortPath: *const u16,
            lpszLongPath: *mut u16,
            cchBuffer: u32,
        ) -> u32;
    }

    let wide: Vec<u16> = OsStr::new(path).encode_wide().chain(std::iter::once(0)).collect();

    // First call to get required buffer size
    let needed = unsafe { GetLongPathNameW(wide.as_ptr(), std::ptr::null_mut(), 0) };
    if needed == 0 {
        return None;
    }

    let mut buf = vec![0u16; needed as usize];
    let len = unsafe { GetLongPathNameW(wide.as_ptr(), buf.as_mut_ptr(), needed) };
    if len == 0 || len >= needed {
        return None;
    }

    use std::os::windows::ffi::OsStringExt;
    let os_string = std::ffi::OsString::from_wide(&buf[..len as usize]);
    os_string.into_string().ok()
}

/// Lazily connect to the daemon. Called on first hook invocation.
///
/// Returns `true` if the connection is ready.
#[allow(dead_code)]
pub fn ensure_connected() -> bool {
    if !CONFIGURED.load(Ordering::Acquire) {
        return false;
    }

    // Fast path: already connected
    if CONNECTION.get().is_some() {
        return true;
    }

    // Only attempt once
    if INIT_ATTEMPTED.swap(true, Ordering::AcqRel) {
        return CONNECTION.get().is_some();
    }

    let pipe_name = match PIPE_NAME.get() {
        Some(name) => name,
        None => return false,
    };

    let log_enabled = log::is_enabled();

    if log_enabled {
        eprintln!("[agentfs-interpose-shim] connecting to {}", pipe_name);
    }

    match DaemonConnection::connect(pipe_name) {
        Ok(conn) => {
            if log_enabled {
                eprintln!("[agentfs-interpose-shim] connected to daemon");
            }
            let _ = CONNECTION.set(Mutex::new(conn));
            true
        }
        Err(e) => {
            let fail_fast =
                std::env::var("AGENTFS_INTERPOSE_FAIL_FAST").map(|v| v == "1").unwrap_or(false);

            if fail_fast {
                eprintln!(
                    "[agentfs-interpose-shim] FATAL: failed to connect to daemon: {}",
                    e
                );
                std::process::exit(1);
            } else {
                eprintln!(
                    "[agentfs-interpose-shim] WARNING: failed to connect to daemon: {}",
                    e
                );
            }
            false
        }
    }
}

/// Get a reference to the global daemon connection.
#[allow(dead_code)]
pub fn connection() -> Option<&'static Mutex<DaemonConnection>> {
    CONNECTION.get()
}

/// Returns true if `AGENTFS_INTERPOSE_LOG=1` was set when `init()` ran.
///
/// Cheap (single relaxed atomic load) so hooks can call it on every
/// invocation.  The env var is read exactly once at shim init, not per
/// call — the on/off state is fixed for the lifetime of the process.
pub fn log_enabled() -> bool {
    log::is_enabled()
}

/// Log a free-form diagnostic message if logging is enabled.  Retained
/// for backward compatibility with existing call sites in `hooks.rs`
/// and `nt_hooks.rs` that emit ad-hoc messages.  New per-hook logging
/// should prefer `log::log_hook` / `log::log_hook_str`, which emit a
/// structured key=value line.
#[allow(dead_code)]
pub fn log(msg: &str) {
    if log::is_enabled() {
        eprintln!("[agentfs-interpose-shim] {}", msg);
    }
}

/// DLL entry point — called when the DLL is loaded into a process.
/// Only reads env vars; actual daemon connection is deferred.
#[ctor::ctor]
fn dll_init() {
    init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalize_strips_nt_namespace_prefix() {
        // `\??\` is the NT-namespace prefix that NtCreateFile receives in its
        // OBJECT_ATTRIBUTES.  The shim must strip it before forwarding to the
        // daemon's path-mediated handlers.
        let out = canonicalize_for_daemon(r"\??\C:\Windows\System32\notepad.exe")
            .expect("canonicalize should succeed");
        assert!(
            out.starts_with("C:\\") || out.starts_with("c:\\"),
            "expected drive-letter form, got: {out}"
        );
    }

    #[test]
    fn canonicalize_strips_win32_long_path_prefix() {
        // `\\?\` is the Win32 long-path namespace prefix.
        let out = canonicalize_for_daemon(r"\\?\C:\Windows\System32\notepad.exe")
            .expect("canonicalize should succeed");
        assert!(
            out.starts_with("C:\\") || out.starts_with("c:\\"),
            "expected drive-letter form, got: {out}"
        );
    }

    #[test]
    fn canonicalize_rebuilds_unc_form() {
        // `\\?\UNC\server\share\foo` is the canonical NT-namespace form of
        // a UNC path; the shim should re-attach the `\\` to make a real UNC
        // path the daemon's classify_path can understand.
        let out = canonicalize_for_daemon(r"\\?\UNC\server\share\foo")
            .expect("canonicalize should succeed");
        assert_eq!(out, r"\\server\share\foo");
    }

    #[test]
    fn canonicalize_empty_returns_none() {
        assert!(canonicalize_for_daemon("").is_none());
    }

    // ─────────────────────────────────────────────────────────────────────
    // NT-named-device classification tests
    //
    // Background: under the NT `\??\` (DosDevices) namespace, single-segment
    // paths like `\??\MountPointManager`, `\??\Nsi`, `\??\KsecDD` are aliases
    // for kernel-mode services / drivers, NOT filesystem paths.  Before the
    // 2026-05-27 classifier fix the shim treated these as relative paths and
    // prepended the workspace CWD, then forwarded the bogus path to the
    // daemon which returned 0xC00000E5 (STATUS_NOT_SUPPORTED).  The fix
    // gates the CWD-prepend branch on "we did NOT strip an NT-namespace
    // prefix" — if we DID strip `\??\` / `\\?\`, only drive-letter
    // remainders proceed; everything else returns None (pass through).
    // ─────────────────────────────────────────────────────────────────────

    #[test]
    #[allow(non_snake_case)]
    fn canonicalize_passes_through_nt_named_device_MountPointManager() {
        // Observed in the wild: bash's loader → ntdll opens
        // `\??\MountPointManager` while resolving drive aliases.  The shim
        // must NOT route this as `<workspace>/MountPointManager`.
        assert!(
            canonicalize_for_daemon(r"\??\MountPointManager").is_none(),
            "NT named device under \\??\\ must pass through to the kernel"
        );
    }

    #[test]
    #[allow(non_snake_case)]
    fn canonicalize_passes_through_nt_named_device_Nsi() {
        // Network Status Information service — also observed during bash
        // process startup on Windows.
        assert!(
            canonicalize_for_daemon(r"\??\Nsi").is_none(),
            "NT named device \\??\\Nsi must pass through to the kernel"
        );
    }

    #[test]
    fn canonicalize_passes_through_unknown_bare_segment_after_qq() {
        // The classifier rule is general: any bare segment after `\??\`
        // that isn't `<drive-letter>:` is an NT-namespace object.  This
        // pins the general policy, not just the names we've observed.
        assert!(
            canonicalize_for_daemon(r"\??\SomeUnknownDevice").is_none(),
            "bare segment after \\??\\ must pass through (NT-namespace object)"
        );
        // Same rule applies to the Win32 long-path prefix `\\?\`.
        assert!(
            canonicalize_for_daemon(r"\\?\SomeUnknownDevice").is_none(),
            "bare segment after \\\\?\\ must pass through (NT-namespace object)"
        );
    }

    #[test]
    fn canonicalize_passes_through_device_subtree() {
        // `\??\Device\…` reaches the NT device tree — also not a
        // filesystem path.  Even though `Device\HarddiskVolume3` could
        // textually look like a directory (`Device` + subpath), it is
        // never a workspace file.  Pass through.
        assert!(
            canonicalize_for_daemon(r"\??\Device\HarddiskVolume3").is_none(),
            "\\??\\Device\\… subtree must pass through to the kernel"
        );
        assert!(
            canonicalize_for_daemon(r"\??\Device\KsecDD").is_none(),
            "\\??\\Device\\KsecDD must pass through to the kernel"
        );
    }

    #[test]
    fn canonicalize_passes_through_volume_guid_namespace() {
        // `\??\Volume{GUID}\…` is the NT-form of a volume identifier —
        // the same class as Device-tree paths.
        assert!(
            canonicalize_for_daemon(r"\??\Volume{12345678-1234-1234-1234-123456789abc}\foo")
                .is_none(),
            "\\??\\Volume{{GUID}} must pass through to the kernel"
        );
    }

    #[test]
    fn canonicalize_still_handles_drive_letter_paths() {
        // The classifier change MUST NOT regress the drive-letter case:
        // `\??\<letter>:\…` and `\\?\<letter>:\…` are filesystem paths
        // that the daemon CAN service when in-workspace.  We assert
        // canonicalize_for_daemon returns Some(...) here; whether
        // workspace_absolute then maps it to the daemon is a separate
        // concern handled by the workspace prefix check.
        let nt_form = canonicalize_for_daemon(r"\??\D:\workspace\file.txt")
            .expect("\\??\\D:\\… must canonicalize to a drive-letter path");
        assert!(
            nt_form.starts_with("D:\\") || nt_form.starts_with("d:\\"),
            "expected drive-letter form, got: {nt_form}"
        );
        let w32_form = canonicalize_for_daemon(r"\\?\D:\workspace\file.txt")
            .expect("\\\\?\\D:\\… must canonicalize to a drive-letter path");
        assert!(
            w32_form.starts_with("D:\\") || w32_form.starts_with("d:\\"),
            "expected drive-letter form, got: {w32_form}"
        );
    }

    #[test]
    fn canonicalize_passes_through_empty_after_strip() {
        // `\??\` alone (no remainder) is meaningless — pass through.
        assert!(canonicalize_for_daemon(r"\??\").is_none());
        assert!(canonicalize_for_daemon(r"\\?\").is_none());
    }

    // ─────────────────────────────────────────────────────────────────────
    // workspace_absolute tests
    //
    // CONSTRAINT: `WORKDIR_ROOT` is a process-wide `OnceCell<String>` set
    // by `init()` (or `dll_init()`).  Once set it cannot be changed for the
    // lifetime of the test process, so we can't directly test the "unset"
    // branch from a unit test that also tests the "set" branches — whichever
    // test runs first wins the OnceCell.  Tests run multi-threaded by
    // default under `cargo test`, so we coordinate via `std::sync::Once` to
    // set the root to a single known value, then the in-/out-of-scope
    // assertions all share that root.
    //
    // The "unset" branch (WORKDIR_ROOT.get() == None → workspace_absolute
    // returns None unconditionally) is straightforward enough that the
    // reading of the source at line 169–170 is the primary verification —
    // `let root = WORKDIR_ROOT.get()?;` returns None when get() does.  The
    // unit-testable surface is the prefix-matching behavior, which is what
    // these tests pin.
    // ─────────────────────────────────────────────────────────────────────

    /// One-shot initializer that ensures WORKDIR_ROOT is set to a known
    /// value before the in-/out-of-scope assertions run.  Idempotent.
    fn ensure_workdir_root_set(root_abs: &str) {
        // Normalize the same way init() does: lowercase, forward slashes,
        // trailing '/'.
        let normalized = root_abs.replace('\\', "/").to_lowercase();
        let with_slash = if normalized.ends_with('/') {
            normalized
        } else {
            format!("{normalized}/")
        };
        // OK if set() fails — another test already set it.  As long as the
        // value matches what we'd set, the assertions below are still valid.
        let _ = WORKDIR_ROOT.set(with_slash);
    }

    #[test]
    fn workspace_absolute_in_scope_returns_path() {
        // Use C:\Windows\System32 as a deterministic always-existing
        // workspace root.  We're testing the in-scope predicate, not actual
        // filesystem semantics — the path doesn't need to be a tempdir.
        ensure_workdir_root_set(r"C:\Windows\System32");

        // The configured root is whatever WORKDIR_ROOT actually holds (a
        // racing test may have set it first).  Read it back so the
        // assertion targets the *real* root.
        let root = WORKDIR_ROOT.get().expect("set above").clone();
        // Strip trailing '/' for the test input path.
        let root_no_slash = root.trim_end_matches('/');
        // Construct a path strictly inside the root.  `notepad.exe` is a
        // host file we'd expect under any reasonable test root; if a future
        // test puts the root somewhere else this still works because we
        // only check the prefix-match logic, not file existence.
        let in_scope = format!("{root_no_slash}/some_file.txt");

        let result = workspace_absolute(&in_scope);
        assert!(
            result.is_some(),
            "workspace_absolute should return Some for an in-scope path: input={in_scope}, root={root}"
        );
    }

    #[test]
    fn workspace_absolute_out_of_scope_returns_none() {
        // Use C:\Windows\System32 so we share the same root with the
        // in-scope test.  If the other test set a different value first
        // (parallel execution race), we'll observe that value and still
        // make a meaningful out-of-scope assertion.
        ensure_workdir_root_set(r"C:\Windows\System32");

        // Pick a path that is definitely outside any reasonable workspace
        // root — a totally different drive root.  `Z:\` is well outside
        // anything under `C:\` regardless of what the actual root is.
        let out_of_scope = r"Z:\definitely\outside\workspace\file.txt";
        let result = workspace_absolute(out_of_scope);
        assert!(
            result.is_none(),
            "workspace_absolute should return None for a path on a different drive than the workspace root; got {result:?}"
        );
    }

    #[test]
    fn workspace_absolute_documents_unset_branch() {
        // This test documents (rather than exercises) the `WORKDIR_ROOT.get()
        // == None` branch.  Because the cell is process-wide and the other
        // workspace_absolute_* tests in this module set it, we can never
        // observe `None` here once the test binary's `dll_init()` ctor runs
        // or once a sibling test has set it.  The branch is verified by
        // inspection of `workspace_absolute` at the top of the function:
        //
        //     let root = WORKDIR_ROOT.get()?;   // returns None if get() == None
        //
        // If a future refactor makes the helper testable in isolation
        // (e.g. by factoring the prefix-match into a pure function that
        // takes the root as a parameter), this test should be replaced
        // with a direct invocation that passes `None` for the root.
        //
        // The runtime check below is purely informational and never fails:
        // if WORKDIR_ROOT happens to still be unset at this point (which it
        // won't be if any other test in this module has run), we assert
        // workspace_absolute returns None as documented.
        if WORKDIR_ROOT.get().is_none() {
            assert!(workspace_absolute(r"C:\Windows\System32\notepad.exe").is_none());
        }
    }
}

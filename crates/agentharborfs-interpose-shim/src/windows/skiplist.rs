// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Skip-list for paths that must never go through the AgentHarborFS daemon.
//!
//! The interpose shim mediates the *workspace*; certain paths must
//! pass through to the real OS API regardless of whether their textual
//! form resembles a workspace-rooted path. The shim's named-pipe
//! endpoint, the loader's standard DLL search paths (MSYS2 runtime
//! DLLs, the shim DLL itself), and NT named-object namespaces (named
//! pipes, mailslots) are all examples of paths whose semantics are NOT
//! "filesystem-on-the-workspace" — forwarding them to the daemon would
//! either deadlock (forwarding the shim's own pipe path back to the
//! shim) or mask the loader's view (returning ENOENT for a DLL the
//! loader is trying to map).
//!
//! The skip-list is consulted at the top of every hook BEFORE any
//! workspace-membership check.  A `true` result means "pass through to
//! `call_next!` immediately" — a different code path from the
//! out-of-scope-workspace branch which also pass-throughs but only
//! after going through `workspace_absolute`.  The distinction matters
//! for re-entrancy: paths in the skip-list must short-circuit *before*
//! `canonicalize_for_daemon`, which itself can issue Win32 calls that
//! might re-enter the shim.
//!
//! ## What the skip-list covers
//!
//! 1. **Named-pipe paths** — `\\.\pipe\…`, `\??\pipe\…`,
//!    `\Device\NamedPipe\…`.  The shim's own daemon connection is a
//!    named pipe; if a `CreateFileW` hook forwarded its own pipe path
//!    to the daemon, we'd deadlock on the very first hook invocation.
//!    More broadly, named pipes are not filesystem paths and the
//!    daemon's path-classification logic has no meaningful answer for
//!    them.
//!
//! 2. **Mailslot paths** — `\\.\mailslot\…`, `\Device\Mailslot\…`.
//!    Same rationale as named pipes: these are NT objects, not files.
//!
//! 3. **MSYS2 / Cygwin runtime DLLs** — `msys-2.0.dll`, `cygwin1.dll`.
//!    When the loader maps these into the process at startup, it
//!    issues `NtCreateFile` against the DLL's actual path on disk.
//!    If the workspace happens to overlap with the MSYS2 install dir
//!    (uncommon but possible) the shim would route the open through
//!    the daemon, which can't return a real Windows DLL handle.  The
//!    loader then fails with "error while loading shared libraries"
//!    and the sandboxed bash exits before printing its prompt.
//!
//! 4. **The shim DLL itself** — `agentharborfs_interpose_shim.dll` (or
//!    whatever `module_file_name` resolves to at runtime).  Same
//!    rationale: the Detours payload must always load from its real
//!    disk location.  We resolve the shim's own module path lazily
//!    (via `GetModuleFileNameW` on the cdylib's HMODULE) and cache it
//!    for the lifetime of the process.
//!
//! 5. **The shim's own diagnostic log directory** — whatever
//!    `AGENTHARBORFS_INTERPOSE_LOG_DIR` points at (see `windows::log`).  Also
//!    shim infrastructure rather than application I/O: without this the
//!    §5.2 classifier treats the directory like any other
//!    outside-workspace location and the M4 write-deny refuses the log
//!    file, so switching diagnostics on would silently fall back to the
//!    interleaved shared stderr pipe.
//!
//! ## What the skip-list does NOT cover
//!
//! The skip-list is for paths whose **identity** mandates pass-through.
//! Paths that simply lie outside the workspace root (e.g. `C:\Windows\
//! System32\notepad.exe` when the workspace is `D:\my-project`) are
//! handled by `workspace_absolute` returning `None` — they pass
//! through too, but only after going through path canonicalization.
//! The skip-list short-circuits *before* canonicalization, which is
//! the right thing for paths that we know must never be touched by
//! the daemon regardless of how they happen to look textually.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::OnceLock;

/// Static list of prefix patterns that must never go through the
/// daemon.  Matched case-insensitively against the path's canonicalized
/// form (forward-slashes, lowercase).  Listed lowercase here so the
/// runtime match compares already-lowercase strings.
const SKIP_PREFIXES: &[&str] = &[
    // ── Named-pipe namespaces ───────────────────────────────────────
    r"\\.\pipe\",
    r"\\?\pipe\",
    r"\??\pipe\",
    r"\device\namedpipe\",
    // ── Mailslot namespaces ─────────────────────────────────────────
    r"\\.\mailslot\",
    r"\??\mailslot\",
    r"\device\mailslot\",
    // ── NT device tree (general) ────────────────────────────────────
    // `\Device\HarddiskVolumeN`, `\Device\KsecDD`, `\Device\SrpDevice`,
    // `\Device\Tcp`, `\Device\Udp`, etc.  These are NT device objects
    // reached via the device tree, not filesystem paths.  The
    // canonicalization classifier (windows::mod::canonicalize_for_daemon)
    // already pass-throughs `\??\Device\…` because it's not a drive-letter
    // form, but we also list it here so that any code path that consults
    // the skip-list with the raw `\Device\…` form (e.g. `nt_should_skip_path`
    // sees the unstripped raw path) short-circuits before classification.
    r"\device\",
    r"\??\device\",
    // ── NT volume-GUID namespace ────────────────────────────────────
    // `\??\Volume{GUID}\…` is an NT alias for a volume's device path.
    // Defense-in-depth alongside the classifier check.
    r"\??\volume{",
    r"\\?\volume{",
    // ── NT named-device aliases under DosDevices ────────────────────
    // These are kernel-mode services and drivers reached via `\??\name`
    // (no path beyond the name itself).  The classifier's drive-letter
    // check in `canonicalize_for_daemon` already covers these as a class
    // (bare segments after `\??\` → pass through), but we list the
    // commonly-observed names explicitly so a `nt_should_skip_path`
    // call short-circuits even before canonicalization runs.  This
    // list is illustrative, not exhaustive — Windows ships hundreds of
    // such aliases and new ones appear with every release.  The
    // load-bearing safety belongs to the classifier; this list is
    // belt-and-suspenders for the most frequently observed names.
    r"\??\mountpointmanager",
    r"\??\nsi",
    r"\??\ksecdd",
    r"\??\srpdevice",
];

/// Substring patterns that mark a path as a loader DLL search target.
/// Matched against the **basename** (case-insensitively) after path
/// normalisation.  Listed lowercase for direct comparison.
///
/// These are the runtime DLLs MSYS2 / Cygwin bash needs to load before
/// `main()` runs; if the shim intercepts their loader-time
/// `NtCreateFile` and the daemon can't service it, bash exits with
/// "error while loading shared libraries: msys-2.0.dll: cannot open
/// shared object file" before reaching the sandbox's user-visible
/// command.
const SKIP_DLL_BASENAMES: &[&str] = &[
    "msys-2.0.dll",
    "cygwin1.dll",
    // Other MSYS2 / Cygwin runtime libraries the bash binary links
    // against.  Hardcoded list (rather than "any *.dll") because the
    // user's workspace may legitimately contain DLLs that they want to
    // mediate — restricting to known-runtime names avoids that risk.
    "msys-gcc_s-1.dll",
    "msys-gcc_s-seh-1.dll",
    "msys-stdc++-6.dll",
    "msys-iconv-2.dll",
    "msys-intl-8.dll",
    "msys-z.dll",
];

/// The shim DLL's own absolute path.  Set on first call via
/// `GetModuleFileNameW` on the shim's `HMODULE`.  We cache it for the
/// lifetime of the process; the shim DLL is never unloaded.
static SHIM_DLL_PATH_NORMALIZED: OnceLock<Option<String>> = OnceLock::new();

/// Normalised prefix of the shim's own diagnostic log directory
/// (`AGENTHARBORFS_INTERPOSE_LOG_DIR`), or empty when the file sink is not
/// configured.
///
/// This belongs on the skip-list for the same reason the shim's own DLL
/// and its own daemon pipe do: it is *shim infrastructure*, not
/// application I/O.  The path classifier would otherwise apply the normal
/// §5.2 policy to it — a directory outside the workspace is
/// `ReadOnlyPassthrough`, so the M4 write-deny refuses the log file's
/// `CreateFileW(FILE_APPEND_DATA)` and the diagnostic channel a developer
/// just switched on silently degrades back to the interleaved shared
/// stderr pipe.  Skipping the directory keeps the sink working wherever
/// the operator points it.
///
/// Stored as a lowercase, backslash-form prefix ending in `\` so a
/// sibling directory with a common name stem (`…\logs-old`) cannot match.
static LOG_DIR_PREFIX_NORMALIZED: OnceLock<String> = OnceLock::new();

/// Record the shim's diagnostic log directory so its own writes bypass
/// path classification.  Called once from `windows::log::init`.
///
/// Idempotent: the first non-empty value wins, which keeps the prefix
/// stable for the lifetime of the process even if `init()` is re-run (as
/// the unit tests do).
pub fn set_log_dir_prefix(dir: &str) {
    // Trim whitespace BEFORE separators.  A value of `"   "` would
    // otherwise survive as a non-empty "directory" and register the
    // prefix `"   \"`, and a value of `" \ "` would register `" \"` —
    // both nonsense, and the second is one edit away from the bare
    // separator that would match every path on the machine.
    let trimmed = dir.trim().trim_end_matches(['\\', '/']).trim();
    if trimmed.is_empty() {
        return;
    }
    let normalized = format!("{}\\", trimmed.replace('/', "\\").to_lowercase());
    let _ = LOG_DIR_PREFIX_NORMALIZED.set(normalized);
}

/// Normalise a path for skip-list comparison: lowercase, forward
/// slashes.  Returns the normalised form.
fn normalize_for_match(path: &OsStr) -> String {
    // Decode the OsStr into a UTF-16 sequence, then losslessly into a
    // String.  Skip-list matching is purely textual; we don't care
    // about byte-identity.
    let wide: Vec<u16> = path.encode_wide().collect();
    let s = String::from_utf16_lossy(&wide);
    s.replace('/', "\\").to_lowercase()
}

/// Returns `true` if the path matches a hard skip-list pattern.
///
/// This MUST be called BEFORE `canonicalize_for_daemon` because some of
/// the patterns (e.g. `\\.\pipe\…`) carry NT namespace prefixes that
/// `canonicalize_for_daemon` would strip — losing the signal that this
/// is a pipe, not a file.
pub fn is_path_skipped(path: &OsStr) -> bool {
    let normalized = normalize_for_match(path);
    is_path_skipped_normalized(&normalized)
}

/// Variant of `is_path_skipped` that takes an already-lowercased,
/// backslash-form string.  Exposed for callers that have already
/// normalised the path (e.g. NT-API hooks that consumed a
/// `UNICODE_STRING`).
pub fn is_path_skipped_normalized(normalized: &str) -> bool {
    // ── Prefix-based skips (named pipes, mailslots, NT devices) ─────
    for prefix in SKIP_PREFIXES {
        if normalized.starts_with(prefix) {
            return true;
        }
    }

    // ── Basename-based skips (loader-target DLLs) ───────────────────
    let basename = normalized.rsplit_once('\\').map(|(_, last)| last).unwrap_or(normalized);
    for dll in SKIP_DLL_BASENAMES {
        if basename == *dll {
            return true;
        }
    }

    // ── The shim DLL's own path ─────────────────────────────────────
    if let Some(shim) = shim_dll_path_normalized() {
        if !shim.is_empty() && normalized == shim {
            return true;
        }
    }

    // ── The shim's own diagnostic log directory ─────────────────────
    if let Some(log_dir) = LOG_DIR_PREFIX_NORMALIZED.get() {
        if normalized.starts_with(log_dir.as_str()) {
            return true;
        }
    }

    false
}

/// Resolve and cache the shim DLL's own absolute path, lowercased and
/// using backslashes.  Returns None if the runtime lookup fails (e.g.
/// the shim is statically linked into the test binary).
///
/// We anchor the lookup on the address of this very function via
/// `GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS)`, which
/// returns the HMODULE for whichever DLL contains that address.  In
/// the cdylib build that's the shim itself; in cargo-test builds it's
/// the test executable, which is harmless (the test executable isn't
/// a DLL the loader maps mid-process).
fn shim_dll_path_normalized() -> Option<&'static String> {
    SHIM_DLL_PATH_NORMALIZED
        .get_or_init(|| {
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn GetModuleHandleExW(
                    dwFlags: u32,
                    lpModuleName: *const u16,
                    phModule: *mut *mut core::ffi::c_void,
                ) -> i32;
                fn GetModuleFileNameW(
                    hModule: *mut core::ffi::c_void,
                    lpFilename: *mut u16,
                    nSize: u32,
                ) -> u32;
            }
            const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x0000_0004;
            const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 0x0000_0002;

            let mut hmodule: *mut core::ffi::c_void = std::ptr::null_mut();
            // SAFETY: passing a valid function pointer; kernel32 expected to
            // succeed on a normal Windows host.
            let ok = unsafe {
                GetModuleHandleExW(
                    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                        | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                    shim_dll_path_normalized as *const u16,
                    &mut hmodule as *mut _,
                )
            };
            if ok == 0 || hmodule.is_null() {
                return None;
            }
            let mut buf = vec![0u16; 1024];
            let len = unsafe { GetModuleFileNameW(hmodule, buf.as_mut_ptr(), buf.len() as u32) };
            if len == 0 {
                return None;
            }
            use std::os::windows::ffi::OsStringExt;
            let os = std::ffi::OsString::from_wide(&buf[..len as usize]);
            let s: String = os.to_string_lossy().to_string();
            Some(s.replace('/', "\\").to_lowercase())
        })
        .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(s: &str) -> std::ffi::OsString {
        std::ffi::OsString::from(s)
    }

    #[test]
    fn skips_pipe_paths_dotted_form() {
        assert!(is_path_skipped(
            os(r"\\.\pipe\agentharborfs-daemon-abc").as_os_str()
        ));
        assert!(is_path_skipped(
            os(r"\\.\PIPE\AgentHarborFS-foo").as_os_str()
        ));
    }

    #[test]
    fn skips_pipe_paths_nt_question_form() {
        assert!(is_path_skipped(os(r"\??\pipe\foo").as_os_str()));
    }

    #[test]
    fn skips_pipe_paths_device_form() {
        assert!(is_path_skipped(os(r"\Device\NamedPipe\foo").as_os_str()));
    }

    #[test]
    fn skips_mailslot_paths() {
        assert!(is_path_skipped(os(r"\\.\mailslot\Messenger").as_os_str()));
        assert!(is_path_skipped(os(r"\Device\Mailslot\foo").as_os_str()));
    }

    #[test]
    fn skips_msys_runtime_dll() {
        assert!(is_path_skipped(
            os(r"C:\msys64\usr\bin\msys-2.0.dll").as_os_str()
        ));
        assert!(is_path_skipped(
            os(r"C:\msys64\usr\bin\MSYS-2.0.dll").as_os_str()
        ));
    }

    #[test]
    fn skips_cygwin_runtime_dll() {
        assert!(is_path_skipped(
            os(r"C:\cygwin64\bin\cygwin1.dll").as_os_str()
        ));
    }

    #[test]
    fn does_not_skip_unrelated_workspace_dll() {
        // A DLL whose name isn't on the runtime allow-list must NOT
        // be skipped — the user may legitimately want to mediate a
        // build artefact that happens to be a DLL.
        assert!(!is_path_skipped(
            os(r"C:\workspace\my-build-output\widget.dll").as_os_str()
        ));
    }

    #[test]
    fn does_not_skip_regular_workspace_files() {
        assert!(!is_path_skipped(
            os(r"C:\workspace\src\main.rs").as_os_str()
        ));
        assert!(!is_path_skipped(os(r"C:\workspace\file.txt").as_os_str()));
        assert!(!is_path_skipped(
            os(r"D:\my-project\Cargo.toml").as_os_str()
        ));
    }

    #[test]
    fn forward_slash_paths_are_normalised() {
        // The shim sometimes sees paths in MSYS2 / git-bash form with
        // forward slashes.  Skip-list must match those identically.
        assert!(is_path_skipped(os(r"//./pipe/foo").as_os_str()));
    }

    #[test]
    fn empty_path_is_not_skipped() {
        assert!(!is_path_skipped(os("").as_os_str()));
    }

    // ── NT-named-device prefix tests (2026-05-27) ────────────────────
    // The classifier in `canonicalize_for_daemon` is the load-bearing
    // safety against NT-named-device misclassification.  These skip-list
    // entries are belt-and-suspenders: the skip-list runs BEFORE
    // canonicalization, so if any code path forwards a raw NT path
    // (e.g. `\??\MountPointManager` from `nt_should_skip_path`) the
    // skip-list short-circuits even before the classifier sees it.

    #[test]
    fn skips_nt_device_subtree() {
        assert!(is_path_skipped(os(r"\Device\HarddiskVolume3").as_os_str()));
        assert!(is_path_skipped(os(r"\Device\KsecDD").as_os_str()));
        assert!(is_path_skipped(os(r"\Device\SrpDevice").as_os_str()));
        assert!(is_path_skipped(
            os(r"\??\Device\HarddiskVolume3").as_os_str()
        ));
    }

    #[test]
    fn skips_nt_named_device_aliases() {
        assert!(is_path_skipped(os(r"\??\MountPointManager").as_os_str()));
        assert!(is_path_skipped(os(r"\??\Nsi").as_os_str()));
        assert!(is_path_skipped(os(r"\??\KsecDD").as_os_str()));
        assert!(is_path_skipped(os(r"\??\SrpDevice").as_os_str()));
        // Case-insensitive
        assert!(is_path_skipped(os(r"\??\MOUNTPOINTMANAGER").as_os_str()));
    }

    #[test]
    fn skips_nt_volume_guid_namespace() {
        assert!(is_path_skipped(
            os(r"\??\Volume{12345678-1234-1234-1234-123456789abc}\foo").as_os_str()
        ));
        assert!(is_path_skipped(
            os(r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\foo").as_os_str()
        ));
    }

    #[test]
    fn normalize_lowercases_and_uses_backslashes() {
        assert_eq!(
            normalize_for_match(os(r"C:/Foo/Bar.txt").as_os_str()),
            r"c:\foo\bar.txt"
        );
    }

    /// Directory used by the log-dir skip tests.  A `OnceLock` backs the
    /// registered prefix, so both tests below agree on one value; nextest
    /// additionally runs each test in its own process, so neither can
    /// observe the other's registration.
    const TEST_LOG_DIR: &str = r"D:\ah\dev\shimlogs";

    #[test]
    fn log_dir_prefix_is_skipped_once_registered() {
        // The shim's own diagnostic log directory must bypass path
        // classification, otherwise the M4 outside-workspace write-deny
        // refuses the log file the operator just asked for and the file
        // sink silently degrades back to the shared stderr pipe.
        set_log_dir_prefix(TEST_LOG_DIR);
        assert!(is_path_skipped(
            os(r"D:\ah\dev\shimlogs\agentharborfs-shim-gcc.exe-1234.log").as_os_str()
        ));
        // Case- and separator-insensitive, like every other skip rule.
        assert!(is_path_skipped(
            os(r"d:/AH/dev/ShimLogs/agentharborfs-shim-nim.exe-9.log").as_os_str()
        ));
        // A sibling directory sharing the name stem must NOT be skipped:
        // the registered prefix ends in a separator precisely so
        // `shimlogs-old` cannot alias `shimlogs`.
        assert!(!is_path_skipped(
            os(r"D:\ah\dev\shimlogs-old\secret.txt").as_os_str()
        ));
        // Unrelated workspace files are unaffected.
        assert!(!is_path_skipped(os(r"D:\ah\dev\ws\main.rs").as_os_str()));
    }

    #[test]
    fn blank_log_dir_prefix_is_ignored() {
        // A blank or separator-only value must never register a prefix: it
        // would normalise to a bare separator, which every normalised NT
        // path starts with, and the skip-list would then swallow the whole
        // machine — silently disabling all interposition.
        for blank in ["", "   ", r"\", "/", r" \ "] {
            set_log_dir_prefix(blank);
        }
        assert!(
            LOG_DIR_PREFIX_NORMALIZED.get().is_none(),
            "a blank AGENTHARBORFS_INTERPOSE_LOG_DIR registered the prefix {:?}; a
             prefix derived from a blank value matches every path and would
             disable interposition wholesale",
            LOG_DIR_PREFIX_NORMALIZED.get()
        );
        // A real value still registers afterwards.
        set_log_dir_prefix(TEST_LOG_DIR);
        assert_eq!(
            LOG_DIR_PREFIX_NORMALIZED.get().map(String::as_str),
            Some(r"d:\ah\dev\shimlogs\")
        );
    }
}

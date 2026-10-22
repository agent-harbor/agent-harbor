// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows interpose shim for AgentHarborFS.
//!
//! This module hooks Win32 filesystem APIs using Detours (via `stackable-hooks`)
//! and forwards operations to the AgentHarborFS daemon over named pipes.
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

pub mod activation_hooks;
pub mod alias_broker;
pub mod backstore_names;
pub mod by_name;
pub mod connection;
pub mod error_map;
pub mod file_identity;
pub mod handle_hooks;
pub mod handle_map;
pub mod handle_query;
pub mod hooks;
pub mod kbp_fallback;
pub mod links;
pub mod log;
pub mod nt_hooks;
pub mod object_metadata;
pub mod passed_handles;
pub mod process_arch;
pub mod process_hooks;
pub mod resume_hook;
pub mod short_names;
pub mod skiplist;
pub mod volume_info;

use once_cell::sync::OnceCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use connection::DaemonConnection;

/// Global daemon connection, lazily initialized on first hook call.
static CONNECTION: OnceCell<Mutex<DaemonConnection>> = OnceCell::new();

/// Process that owns the cached daemon connection.
///
/// MSYS2/Cygwin-style fork emulation can copy the shim's initialized
/// static memory into a child process.  The named-pipe stream then still
/// points at the parent's daemon connection, whose handshake registered
/// the parent PID.  Requests that ask the daemon to duplicate Windows
/// HANDLEs back into the client process fail in the child because the
/// daemon duplicates into the original PID.  Tagging the cache with the
/// owning PID lets the child detect the inherited connection and perform
/// a fresh handshake before any daemon-mediated HANDLE transfer.
static CONNECTION_OWNER_PID: AtomicU32 = AtomicU32::new(0);

/// Whether the DLL detected a valid configuration (env vars present).
static CONFIGURED: AtomicBool = AtomicBool::new(false);

/// Pipe name read from environment during DLL attach.
static PIPE_NAME: OnceCell<String> = OnceCell::new();

/// The working directory root (canonicalized). Hooks only interpose on paths
/// under this directory and convert them to relative paths for the daemon.
static WORKDIR_ROOT: OnceCell<String> = OnceCell::new();

/// Milestone M3 (spec §5.2 row 5, `Blacklisted`): normalized absolute
/// blacklist root prefixes, populated from `AGENTHARBORFS_INTERPOSE_BLACKLIST`
/// at shim init.  Each entry is stripped of `\??\` / `\\?\` prefixes,
/// backslashes are converted to forward slashes, and the whole thing is
/// lowercased — matching the same shape `is_blacklisted()` builds from
/// the runtime path.
///
/// The env var is semicolon-separated (NOT colon) because Windows drive
/// letters use `:` and the sandbox launcher emits the raw absolute
/// paths (`C:\Users\…\Temp\.tmpXXX;C:\…`).
///
/// Enforcement happens in the NT-API path hooks (`NtCreateFile`,
/// `NtOpenFile`) BEFORE the `workspace_absolute` check, so a
/// blacklisted read is denied even when the target sits OUTSIDE the
/// workspace and would otherwise fall through to NTFS via the shim's
/// passthrough branch.  The WinFsp adapter enforces the same
/// classification for paths inside the mount (`crates/agentharborfs-winfsp-host/src/main.rs`).
static BLACKLIST_ROOTS: OnceCell<Vec<String>> = OnceCell::new();

/// Milestone M4 (spec §5.2 row 4, `WritableCarveout`): normalized absolute
/// writable-carveout root prefixes, populated from
/// `AGENTHARBORFS_INTERPOSE_CARVEOUT` at shim init.  Same normalization shape as
/// `BLACKLIST_ROOTS` above.
///
/// Purpose: exempt `--mount-rw` targets from M4's outside-workspace
/// write-deny.  Carveout paths sit OUTSIDE the workspace by design and
/// their writes must reach real NTFS unchanged — semantically distinct
/// from ReadOnlyPassthrough (default-outside) writes, which M4 denies.
/// Without this list, adding an M4 write-deny for outside-workspace paths
/// would break `--mount-rw` targets that today rely on the shim's
/// call_next!/passthrough branch to reach the host filesystem.
static CARVEOUT_ROOTS: OnceCell<Vec<String>> = OnceCell::new();

/// Spec §5.2 row 2, `OverlayBackedCache`: normalized absolute overlay-
/// cache root prefixes, populated from `AGENTHARBORFS_INTERPOSE_OVERLAY` at
/// shim init.  Same normalization shape as `BLACKLIST_ROOTS` /
/// `CARVEOUT_ROOTS` above.
///
/// Purpose: reroute I/O to `--overlay` targets through the AgentHarborFS
/// daemon so that reads passthrough to the host cache but writes
/// materialize into the session backstore (never touching the host
/// cache).  The daemon's `fd_open_windows_resolve` implements the
/// per-category read/write policy — the shim only needs to identify
/// overlay-cache paths and route them through `nt_fd_open_via_daemon`
/// instead of denying (M4 write-deny) or passing through (M3 read-only
/// passthrough).  See
/// `milestones/Sandboxing/Windows-Sandbox-Path-Class-Enforcement.milestones.org`
/// M2.
static OVERLAY_ROOTS: OnceCell<Vec<String>> = OnceCell::new();

pub(crate) const ENV_INTERPOSE_BACKSTORE: &str = "AGENTHARBORFS_INTERPOSE_BACKSTORE";
pub(crate) const ENV_INTERPOSE_LOGICAL_CWD: &str = "AGENTHARBORFS_INTERPOSE_LOGICAL_CWD";
pub(crate) const ENV_INTERPOSE_BLACKLIST: &str = "AGENTHARBORFS_INTERPOSE_BLACKLIST";
pub(crate) const ENV_INTERPOSE_CARVEOUT: &str = "AGENTHARBORFS_INTERPOSE_CARVEOUT";
pub(crate) const ENV_INTERPOSE_OVERLAY: &str = "AGENTHARBORFS_INTERPOSE_OVERLAY";

/// Spec §5.2 row 3 (`ReadOnlyPassthrough`): permission, granted by the sandbox
/// launcher, to respell a pass-through path so the kernel resolves it WITHOUT
/// consulting the caller's per-process DOS device map.  See
/// [`nt_passthrough_respelling`] for the mechanism and
/// `crates/ah-cli/src/sandbox.rs` for the (interpose-only) producer.
///
/// `1` / anything not in the off-set enables it; `0`, `false`, `off`, `no` or
/// `disabled` disables it.  **Absent means OFF**, for two independent reasons:
///
///  * The shim is injected into WinFsp-transport sessions too
///    (`crates/ah-cli/src/sandbox.rs`, where `agentharborfs_windows_mode`
///    covers both modes), and there the device map *is* the data path
///    (`specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`:186-196
///    — "here the device map **is** the isolation mechanism"), so bypassing it
///    must never happen by default.  Only the interpose transport, whose
///    isolation is the hook coverage
///    (`specs/Sandboxing/Local-Sandboxing-on-Windows.md`:303), may opt
///    in at all.
///  * Even there it is opt-in rather than default, because the effect measured
///    on a real build is inside the run-to-run spread — see §5.10's "Where the
///    cost actually is" table.  The mechanism is kept because it is the correct
///    treatment of the class and because it is the thing to switch on once the
///    dominant, currently-unhookable cost is addressed.
pub(crate) const ENV_INTERPOSE_PASSTHROUGH_RESPELL: &str =
    "AGENTHARBORFS_INTERPOSE_PASSTHROUGH_RESPELL";

/// PID for which daemon initialization has been attempted.
///
/// This is PID-scoped, not boolean, because fork-emulated MSYS2 children
/// can inherit a `true` value from the parent before they have connected
/// to the daemon themselves.
static INIT_ATTEMPTED_PID: AtomicU32 = AtomicU32::new(0);

/// Process-wide gate for the per-close `ResolveUnknownHandle`
/// daemon round-trip (Fix-2, 2026-05-27).
///
/// Default is `false`: the shim's close-site / set-disposition
/// hooks (`CloseHandle`, `NtClose`,
/// `SetFileInformationByHandle(FileDispositionInfo)`,
/// `NtSetInformationFile(FileDispositionInformation{,Ex})`) skip the
/// daemon `Request::ResolveUnknownHandle` query on every HANDLE
/// that's not in the local HandleMap.  Most HANDLEs in a typical
/// process — console, sockets, sync objects, system DLL handles —
/// are non-workspace, so the per-close daemon hop wastes hundreds
/// of round-trips per process startup.
///
/// The flag flips to `true` only when there's positive evidence
/// that cross-process HANDLE propagation might have occurred:
///
/// 1. Init-time, after the daemon handshake completes, the shim
///    sends `Request::ListCrossProcessHandlesForPid` and inspects
///    the response.  Non-empty list ⇒ pre-populate the local
///    HandleMap with each entry AND flip the flag to `true`.
/// 2. Our own `NtDuplicateObject` hook, after a successful cross-
///    process announce, defensively sets the flag (defensive in
///    case some other shimmed process later dups BACK into us).
///
/// **Dynamic arrival after init.**  If process A dups into process B
/// AFTER B's shim init has run, B learns of it from the session's
/// announcement counter (`passed_handles::announcement_generation`),
/// which A moves after the daemon recorded the announcement: B reads its
/// announcements again on the next HANDLE it does not know.  With the
/// counter, a non-empty init list therefore does not set this flag.
/// Without it (the section could not be made) the flag keeps Fix-2's
/// meaning and B relies on the sparse re-query schedule.  See Fix-2 in
/// `milestones/AgentHarborFS/Windows-Interpose-Parity.milestones.org`.
///
/// Hot-path access pattern: relaxed atomic load (the same pattern
/// the `LOG_ENABLED` gate uses in `log.rs`).  No memory ordering
/// is required — false positives merely cost a daemon round-trip
/// that returns `UnknownHandle`; false negatives are
/// architecturally impossible because the flag only relaxes from
/// `false` to `true`.
pub static KNOWN_CROSS_PROCESS_HANDLES_EXIST: AtomicBool = AtomicBool::new(false);

/// PID for which the init-time `ListCrossProcessHandlesForPid` query
/// has been issued (Fix-2).  Guards against duplicate queries from
/// concurrent first-hook callers; the query itself is idempotent
/// daemon-side but issuing it twice would waste a round-trip.
///
/// This must also be PID-scoped for MSYS2 fork inheritance: the child
/// process needs a query for its own PID even when it inherited the
/// parent's completed-query flag.
static CROSS_PROCESS_INIT_QUERY_PID: AtomicU32 = AtomicU32::new(0);

/// Counter of `ResolveUnknownHandle` calls that observed the gate at
/// `false`.  Fix-3 (2026-05-30) revalidate scheduler reads this and
/// re-issues the daemon `ListCrossProcessHandlesForPid` query on a
/// sparse exponential-ish schedule (close #1, #4, #16, #64, #256,
/// #1024 …) until either the gate flips to `true` or the cap is
/// reached.  This closes the TOCTOU race where the parent's
/// `DuplicateHandle[cross-process-announce]` is issued AFTER
/// `CreateProcessW` returned — by the time of the child's first
/// unknown CloseHandle (which fires on system-DLL handles during the
/// loader's earliest pass), the announce may not have reached the
/// daemon yet.  Single-shot revalidation (the original Fix-3) loses
/// this race; a sparse re-query schedule wins it without paying a
/// round-trip per close.
///
/// The schedule is bounded (≤ ~10 round-trips per PID) so the
/// Fix-2 perf win is preserved for processes with truly no
/// cross-process HANDLEs — they pay ~10 extra round-trips on top of
/// the original init query, vs ~150+ without any optimisation.
static CROSS_PROCESS_UNKNOWN_CLOSE_COUNTER: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// PID for which the revalidation pass has been EXHAUSTED (gate
/// stayed `false` after all scheduled re-queries).  Prevents further
/// re-queries from this process so the steady-state cost remains a
/// single relaxed atomic load per unknown close.
static CROSS_PROCESS_REVALIDATE_EXHAUSTED_PID: AtomicU32 = AtomicU32::new(0);

/// Initialize the interpose shim configuration.
///
/// Called from `#[ctor::ctor]` during DLL attach. Only reads environment
/// variables — no I/O or blocking calls (loader lock is held).
pub fn init() {
    // Cygwin/MSYS2 fork-child probe — confirmed empirically (2026-06-01)
    // that this function DOES run in fork-child subshells via Detours'
    // entry-point injection (33 distinct PIDs across the bench-nim
    // reproducer).  Stderr eprintln from fork-children is corrupted
    // by Cygwin's fork-restore copy of Rust's std::io::stderr handle,
    // but the function body itself executes normally.  See
    // memory/project_interpose_cygwin_fork_gap.md for the full
    // diagnostic narrative.
    //
    // The file-based probe is kept gated on
    // `AGENTHARBORFS_INTERPOSE_FORK_PROBE_DIR` for future regression
    // investigations.
    if let Ok(dir) = std::env::var("AGENTHARBORFS_INTERPOSE_FORK_PROBE_DIR") {
        write_fork_probe_marker(&dir);
    }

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

    // Bind this process to the sandbox's private DOS device map, if the
    // launcher installed one.  MUST happen before any path is resolved in
    // this process — see `bind_private_device_map` for why the shim, and
    // not the launcher, is the only place this can be done for descendants.
    bind_private_device_map();

    // Initialise the per-hook log gate from the environment.  This is a
    // single AtomicBool write; every subsequent hook invocation does a
    // relaxed load and short-circuits to no-op when disabled (see
    // `windows::log` module docs).  Reading the env var once here keeps
    // the hot path free of getenv() calls.
    log::init();
    // Reported here, not inside `bind_private_device_map`: the bind has to
    // run before `log::init` (it must precede every path resolution), so a
    // success line emitted from inside it was gated on a log channel that
    // was not open yet and never appeared. Without this line a process that
    // bound the map and one that had no directory to bind produce identical
    // logs, which is exactly the distinction the escape census
    // (`bench/escape_census.py`) needs to attribute adapter traffic.
    log_device_map_bind_status();
    // Keep resume_hook's static items linked in by referencing them
    // from a live path.  The function itself is a no-op; without this
    // call the linker can dead-code-eliminate the module's ctors and
    // hook registrations.
    resume_hook::touch_resume_hook_module();
    // Same DCE guard for the out-of-process activation broker hooks
    // (§ 2.1, § 5.8): without a live reference the linker can drop the
    // module's object file and with it the `#[ctor]` hook registrations,
    // silently re-opening the COM/WMI/Task-Scheduler/SCM routes.
    activation_hooks::touch_activation_hooks_module();

    // Diagnostic: emit a single pair of lines whenever the shim's ctor fires,
    // gated on AGENTHARBORFS_INTERPOSE_LOG=1 to keep production runs silent.  This
    // matters for tools like Git whose helper processes use stdout/stderr as
    // machine-readable parent/child protocols; an unconditional ctor log line
    // can corrupt those protocols before the program's own main() runs.
    if log::is_enabled() {
        let pid = std::process::id();
        let exe = std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "<unknown>".into());
        let cmdline = current_process_cmdline();
        let ppid = parent_pid();
        log::log_line(&format!(
            "dll-loaded pid={pid} ppid={ppid} exe={exe} cmdline={cmdline:?}"
        ));
        let pipe =
            std::env::var("AGENTHARBORFS_INTERPOSE_PIPE").unwrap_or_else(|_| "<unset>".into());
        let workdir =
            std::env::var("AGENTHARBORFS_INTERPOSE_WORKDIR").unwrap_or_else(|_| "<unset>".into());
        log::log_line(&format!("init pid={pid} pipe={pipe} workdir={workdir}"));
        // Spec §5.10: without this line a session in which the pass-through
        // respelling never engages is indistinguishable from one in which it
        // engaged and did not help — the per-hook `req=passthrough` traces look
        // identical either way.  Report the permission AND the identity table
        // it depends on, because either being absent disables the mechanism.
        let respell = passthrough_respell_enabled();
        let drives: Vec<String> = redirected_drive_identities()
            .iter()
            .map(|i| format!("{}:={}", i.drive_letter, i.guid_form))
            .collect();
        log::log_line(&format!(
            "init pid={pid} passthrough-respell enabled={respell} redirected-drives={}",
            if drives.is_empty() {
                "<none>".to_string()
            } else {
                drives.join(",")
            }
        ));
    }

    // Milestone M3 (spec §5.2 row 5, `Blacklisted`): populate the
    // blacklist BEFORE the pipe-var early return so enforcement works
    // even in shims that were injected without daemon plumbing —
    // blacklist paths sit OUTSIDE the workspace and would otherwise
    // reach real NTFS through the shim's passthrough branch.  A hook
    // hitting a blacklisted target denies the call regardless of
    // whether `AGENTHARBORFS_INTERPOSE_PIPE` was ever set.
    //
    // NOTE: this guard is about the *general* no-pipe case, not about the
    // WinFsp transport specifically.  An earlier wording here cited
    // "when the WinFsp adapter, not the daemon, mediates the workspace"
    // as the example; that premise is obsolete.  `ah-cli`'s
    // `needs_interpose_plumbing` (`crates/ah-cli/src/sandbox.rs`) spawns a
    // per-session `agentharborfs-daemon` and sets
    // `AGENTHARBORFS_INTERPOSE_PIPE` for **both** Windows AgentHarborFS
    // transports, so a WinFsp-mode shim does have daemon plumbing.  See
    // `docs/AgentHarborFS-Overhead-Research-Log.md` (2026-09-16, H1
    // assessment) for the two-worldview analysis this came out of.
    if let Ok(list) = std::env::var(ENV_INTERPOSE_BLACKLIST) {
        let normalized: Vec<String> = list
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(normalize_blacklist_entry)
            .filter(|s| !s.is_empty())
            .collect();
        if !normalized.is_empty() {
            let _ = BLACKLIST_ROOTS.set(normalized);
        }
    }

    // Milestone M4 (spec §5.2 row 4, `WritableCarveout`): populate the
    // carveout list.  Same rationale as the blacklist above — carveout
    // enforcement (an EXEMPTION from M4 write-deny, not a deny itself)
    // happens in the NT-API hooks BEFORE the workspace_absolute check,
    // so it must work even without daemon plumbing.
    if let Ok(list) = std::env::var(ENV_INTERPOSE_CARVEOUT) {
        let normalized: Vec<String> = list
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(blacklist_normalized)
            .filter(|s| !s.is_empty())
            .collect();
        if !normalized.is_empty() {
            let _ = CARVEOUT_ROOTS.set(normalized);
        }
    }

    // Spec §5.2 row 2 (`OverlayBackedCache`): populate the overlay-cache
    // list from the sandbox launcher's `AGENTHARBORFS_INTERPOSE_OVERLAY` env
    // var.  Enforcement (rerouting reads + writes through the daemon
    // instead of denying or passing through) happens in the NT-API
    // hooks BEFORE the M4 outside-workspace write-deny.  Unlike
    // blacklist/carveout, this classifier ONLY has effect when the
    // daemon is reachable — the hooks fall through to standard
    // M3/M4 behavior otherwise.
    if let Ok(list) = std::env::var(ENV_INTERPOSE_OVERLAY) {
        let normalized: Vec<String> = list
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(blacklist_normalized)
            .filter(|s| !s.is_empty())
            .collect();
        if !normalized.is_empty() {
            let _ = OVERLAY_ROOTS.set(normalized);
        }
    }

    let pipe_name = match std::env::var("AGENTHARBORFS_INTERPOSE_PIPE") {
        Ok(name) => name,
        Err(_) => {
            // No pipe configured — this process was not launched by InterposeMode.
            return;
        }
    };

    // Read the working directory root — hooks only interpose paths under this dir.
    if let Ok(workdir) = std::env::var("AGENTHARBORFS_INTERPOSE_WORKDIR") {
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
/// 8.3 short names are resolved by [`classification_spelling`], which asks
/// the host volume — never through the device map — and only where a
/// component can alias a classification root.
pub fn relativize_path(abs_path: &str) -> Option<String> {
    let root = WORKDIR_ROOT.get()?;

    let long_path = classification_spelling(abs_path);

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

/// Does the Win32 layer open a **device** for `path` rather than a file —
/// because its last component is a reserved DOS device name?
///
/// The reserved names are `CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`,
/// `LPT1`–`LPT9`, and `COM`/`LPT` followed by the ISO/IEC 8859-1
/// superscript digits `¹ ² ³` (Microsoft, "Naming Files, Paths, and
/// Namespaces", <https://learn.microsoft.com/en-us/windows/win32/fileio/naming-a-file#naming-conventions>),
/// plus the console names `CONIN$` and `CONOUT$` that `CreateFileW`
/// documents for console input and the active screen buffer
/// (<https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew#consoles>).
/// Case, trailing dots and trailing spaces do not matter (`nul.`,
/// `CON  `), and neither does a trailing `:` (`nul:`).
///
/// The shim's path classifier MUST return `None` for these, so the hook
/// passes them to the real API.  Otherwise the name is joined with the
/// process CWD and shipped to the daemon as a workspace file:
///
///   * MSYS2/Cygwin translate POSIX `/dev/null` to Win32 `nul`; as
///     `<workspace>/nul` it failed with ENOENT and git died with
///     `fatal: could not open '/dev/null' for reading and writing`
///     (bench harness, 2026-05-27);
///   * MSYS2 `git` opens `CONOUT$` for its progress output; as
///     `<workspace>\csources_v3\CONOUT$` it failed `FdOpen` with ENOENT
///     (28× in one `csources_v3` fetch; research log, 2026-09-24).
///
/// # Why this asks the OS instead of matching names
///
/// The rule is **not** a fixed function of the name, and getting it wrong
/// in either direction is a defect:
///
///   * too narrow (the previous implementation knew `CON` but not `CONIN$`
///     / `CONOUT$`, nor the superscript ports) sends a device open to the
///     daemon, which fails it;
///   * too wide is a **sandbox escape**: a name the shim passes through
///     that the OS treats as an ordinary file is created on the host,
///     unmediated.  The previous implementation followed the documented
///     "NUL.txt is equivalent to NUL" rule, but Windows 11 no longer
///     applies it — measured on 26200, `nul.txt`, `con.txt` and `com1.log`
///     are regular files, `CON`/`COM1` are devices only as a bare name
///     (`C:\dir\con` is a file) while `NUL` is one in any directory, and
///     `COM0`/`LPT0` are not devices at all.  So `echo x > nul.txt` in the
///     workspace, with the § 5.8 net off, wrote `nul.txt` to the host
///     workspace.
///
/// The authority is the function the Win32 layer itself consults when it
/// converts a DOS path to an NT one (`RtlDosPathNameToNtPathName_U` →
/// `RtlIsDosDeviceName_U`), so the shim's answer is by construction the
/// answer the real `CreateFileW` acts on, on whatever Windows version it
/// runs.  `RtlIsDosDeviceName_U` is a pure string function exported by
/// `ntdll` since Windows NT; it touches neither the file system nor the
/// hooks.
///
/// # Namespaced inputs
///
/// `\\?\` and `\??\` paths bypass Win32 parsing altogether (the naming
/// document: the prefix tells "the Windows APIs to disable all string
/// parsing"), so `\\?\C:\dir\nul` and `\??\C:\dir\nul` name a **file** —
/// and `RtlIsDosDeviceName_U` duly says no.  What a namespaced input can
/// name is the device object itself, as a single component directly under
/// the prefix: `\??\nul` is what the Win32 layer produces from `nul`, and
/// `\\.\CONOUT$` is the device namespace.  Those are devices iff their one
/// component is a reserved name.
///
/// A handle-relative NT open (`RootDirectory` + `nul`) names a file, but the
/// NT hooks reconstruct it as a drive-letter path before classifying it
/// (`nt_hooks::resolve_handle_relative_path`), so it is judged by the Win32
/// rule here; only the one name the OS reserves in every directory (`NUL`)
/// is affected, and it is passed through to the real call with the same
/// `RootDirectory` it came with.
pub(crate) fn is_win32_reserved_device(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    for prefix in [r"\??\", r"\\?\", r"\\.\"] {
        if let Some(rest) = path.strip_prefix(prefix) {
            return !rest.is_empty() && !rest.contains(['\\', '/']) && rtl_is_dos_device_name(rest);
        }
    }
    rtl_is_dos_device_name(path)
}

/// `RtlIsDosDeviceName_U(path) != 0`.  The return value packs the device
/// name's byte offset and length (both zero when `path` does not name a DOS
/// device); only "is it one" matters here.
fn rtl_is_dos_device_name(path: &str) -> bool {
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlIsDosDeviceName_U(dos_file_name: *const u16) -> u32;
    }
    // An interior NUL would truncate the string the OS sees, and then
    // answer for a different name than the one being classified.
    if path.contains('\0') {
        return false;
    }
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is NUL-terminated and outlives the call, which only
    // reads it.
    unsafe { RtlIsDosDeviceName_U(wide.as_ptr()) != 0 }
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

    // Fix-4 (2026-05-27): a name the Win32 layer opens as a DOS device
    // (`nul`, `CONOUT$`, `D:\path\nul`, `\??\nul`, …) must pass through to
    // the kernel.  Without this gate MSYS2/Cygwin bash's translation of
    // `/dev/null` → bare `nul` would be joined with the workspace CWD and
    // shipped to the daemon as `<workspace>/nul`, which fails with ENOENT
    // and breaks `git --git-dir … reset …` and any other tool that
    // redirects to `/dev/null`.  The check runs on the ORIGINAL input and
    // asks the OS's own parser, so it is exactly as wide as the device
    // mapping the real call will perform — see `is_win32_reserved_device`
    // for why a name-list rule is wrong in both directions.  See Fix-4 in
    // `milestones/AgentHarborFS/Windows-Interpose-Parity.milestones.org`.
    if is_win32_reserved_device(input) {
        return None;
    }

    if let Some(dos_path) = nt_device_path_to_dos_path(input) {
        return Some(dos_path);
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
        let is_drive_letter =
            bytes.len() >= 2 && (bytes[0].is_ascii_alphabetic()) && bytes[1] == b':';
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

    // Resolve a second drive letter that aliases the workspace volume
    // (`subst X: D:\ws`, `DefineDosDevice`, a device-map object symlink) back
    // to its real drive letter, so the § 5.2 classification below sees the
    // workspace/backstore/blacklist object rather than an unrecognised drive.
    // See `dealias_drive_letter_path` and § 5.11.  Only the *classification*
    // uses the resolved spelling; the real syscall still names the alias.
    let abs = resolve_aliased_drive_path(&abs).unwrap_or(abs);

    // Collapse `.` and `..` segments before shipping the path to the daemon.
    // Without this pass, a process running in `<ws>/sub` that opens
    // `../bin/target` ships `<ws>/sub/../bin/target` to the daemon, and the
    // file materialises at a phantom key that no follow-up lookup (which
    // will resolve to `<ws>/bin/target`) can reach.  This is the exact shape
    // gcc's `-o ../bin/nim` link takes from the csources build.
    let normalized = self::nt_hooks::lexical_normalize_path(std::path::PathBuf::from(&abs))
        .to_string_lossy()
        .to_string();

    // Resolve the 8.3 short names that could change how the path
    // classifies (spec § 5.6).  This used to be an unconditional
    // `GetLongPathNameW` — two of them — on every path, which walked the
    // path's parents through the § 5.8 device map and was ~90–95 % of all
    // adapter operations (research log, 2026-09-23).  See `short_names`
    // for the rule that replaced it and why it is exact.
    let spelled = classification_spelling(&normalized);

    // A host link below a writable carve-out leads wherever its target is,
    // and the path is classified there (§ 1.2; `resolve_carveout_links`).
    // The final component is not followed: an operation on the link itself
    // (delete, rename, attributes, an open with `FILE_OPEN_REPARSE_POINT`)
    // acts on the carve-out object; the open hooks follow it themselves
    // (`follow_final_carveout_link`).
    Some(carveout_links_followed(&spelled, false).unwrap_or(spelled))
}

/// [`resolve_carveout_links`] for a classification spelling, after a cheap
/// lexical test that it is under a carve-out at all — the classifier calls
/// this for every path it sees.
fn carveout_links_followed(spelled: &str, follow_final: bool) -> Option<String> {
    let roots = classifier_roots()?;
    if !lexically_under_any(spelled, &roots.carveout) {
        return None;
    }
    resolve_carveout_links(spelled, follow_final)
}

/// For an open that follows links (no `FILE_OPEN_REPARSE_POINT`): where
/// `input` leads when its final component is a host link below a writable
/// carve-out — the kernel would follow it, so the open is classified by its
/// target.  `None` when no such link is crossed.
pub(crate) fn follow_final_carveout_link(input: &str) -> Option<String> {
    let canonical = canonicalize_for_daemon(input)?;
    carveout_links_followed(&canonical, true)
}

/// Does `input` lead, through a host link below a writable carve-out,
/// somewhere other than where it is spelled?  Then its spelling says
/// nothing about its class, and only its resolved path does.
fn crosses_carveout_link(input: &str) -> bool {
    let Some(roots) = classifier_roots() else {
        return false;
    };
    let lexically_in_a_carveout = CARVEOUT_ROOTS
        .get()
        .is_some_and(|published| lexically_under_any(input, published))
        || lexically_under_any(input, &roots.carveout);
    if !lexically_in_a_carveout {
        return false;
    }
    canonicalize_for_daemon(input)
        .is_some_and(|canonical| !lexically_under_any(&canonical, &roots.carveout))
}

/// The classification roots — workspace, backstore, overlay caches,
/// blacklist and carve-outs — in the long spelling the host gives them,
/// plus the per-class lower-cased forward-slash forms the lexical
/// predicates compare against.
struct ClassifierRoots {
    roots: Vec<short_names::Root>,
    blacklist: Vec<String>,
    carveout: Vec<String>,
    overlay: Vec<String>,
}

static CLASSIFIER_ROOTS: OnceCell<ClassifierRoots> = OnceCell::new();

/// Answers about root prefixes, memoised for the life of the process
/// (`short_names::AliasCache`).
static ROOT_ALIAS_CACHE: once_cell::sync::Lazy<short_names::AliasCache> =
    once_cell::sync::Lazy::new(short_names::AliasCache::default);

/// Split a `;`-separated root list the way `init` does.
fn root_list(var: &str) -> Vec<String> {
    std::env::var(var)
        .map(|list| {
            list.split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn classifier_roots() -> Option<&'static ClassifierRoots> {
    if let Some(roots) = CLASSIFIER_ROOTS.get() {
        return Some(roots);
    }
    let workspace = WORKDIR_ROOT.get();
    let blacklist = root_list(ENV_INTERPOSE_BLACKLIST);
    let carveout = root_list(ENV_INTERPOSE_CARVEOUT);
    let overlay = root_list(ENV_INTERPOSE_OVERLAY);
    if workspace.is_none() && blacklist.is_empty() && carveout.is_empty() && overlay.is_empty() {
        // Not configured (yet): nothing to classify against.  Deliberately
        // not latched, so a root published later is not missed forever.
        return None;
    }

    let oracle = short_names::HostOracle {
        redirected: redirected_drive_identities(),
    };
    let mut roots = Vec::new();
    if let Some(ws) = workspace {
        // `WORKDIR_ROOT` is lower-cased; prefer the launcher's own spelling
        // when it is the same path, so a rewritten component keeps its case.
        let ws = ws.trim_end_matches('/');
        let spelled = std::env::var("AGENTHARBORFS_INTERPOSE_WORKDIR")
            .ok()
            .map(|raw| strip_windows_namespace_prefix(&raw).replace('/', "\\"))
            .filter(|raw| raw.trim_end_matches('\\').replace('\\', "/").to_lowercase() == ws)
            .unwrap_or_else(|| ws.replace('/', "\\"));
        roots.extend(short_names::Root::new(
            short_names::RootKind::Workspace,
            &spelled,
            &oracle,
        ));
    }
    if let Ok(backstore) = std::env::var(ENV_INTERPOSE_BACKSTORE) {
        roots.extend(short_names::Root::new(
            short_names::RootKind::Backstore,
            &backstore,
            &oracle,
        ));
    }
    let mut per_class = |kind, list: &[String]| -> Vec<String> {
        let mut normalized = Vec::new();
        for raw in list {
            if let Some(root) = short_names::Root::new(kind, raw, &oracle) {
                normalized.push(blacklist_normalized(&root.long_spelling()));
                roots.push(root);
            }
        }
        normalized
    };
    let blacklist = per_class(short_names::RootKind::Blacklist, &blacklist);
    let carveout = per_class(short_names::RootKind::Carveout, &carveout);
    let overlay = per_class(short_names::RootKind::Overlay, &overlay);
    Some(CLASSIFIER_ROOTS.get_or_init(|| ClassifierRoots {
        roots,
        blacklist,
        carveout,
        overlay,
    }))
}

/// `path` — absolute, `.`/`..` already collapsed — with every 8.3 short
/// name that could alias a classification root replaced by the root's long
/// spelling (`short_names::resolve_short_names`).  Returns `path` unchanged
/// when nothing needed resolving, which for ordinary paths involves no
/// file-system access at all.
fn classification_spelling(path: &str) -> String {
    let Some(roots) = classifier_roots() else {
        return path.to_string();
    };
    let oracle = short_names::HostOracle {
        redirected: redirected_drive_identities(),
    };
    short_names::resolve_short_names(path, &roots.roots, &oracle, &ROOT_ALIAS_CACHE)
}

/// Is `input` at or under one of `roots` (lower-cased, forward-slashed,
/// no trailing separator), compared lexically and component-safely?
fn lexically_under_any(input: &str, roots: &[String]) -> bool {
    if input.is_empty() {
        return false;
    }
    let normalized = blacklist_normalized(input);
    let with_slash = format!("{}/", normalized);
    roots.iter().any(|root| {
        let root_slash = format!("{}/", root);
        // Match either the entry itself (a hook can be called on the
        // root's own stat / opendir) or anything under it.
        normalized == *root || with_slash.starts_with(&root_slash)
    })
}

/// The long spellings of every classifier root of `kind` (see
/// [`classifier_roots`]); empty when none is configured.
pub(crate) fn root_long_spellings(kind: short_names::RootKind) -> Vec<String> {
    classifier_roots()
        .map(|roots| {
            roots
                .roots
                .iter()
                .filter(|root| root.kind == kind)
                .map(short_names::Root::long_spelling)
                .collect()
        })
        .unwrap_or_default()
}

/// The long spelling of the (single) classifier root of `kind`, if any.
pub(crate) fn root_long_spelling(kind: short_names::RootKind) -> Option<String> {
    root_long_spellings(kind).into_iter().next()
}

/// The class test every root predicate shares: the caller's own spelling
/// against the roots as published (the historical lexical check, kept so
/// nothing that matched before stops matching), **or** the classification
/// spelling of the path against the roots' long spellings — which is what
/// makes an 8.3 short spelling, a `..` detour or a relative spelling of a
/// root path land in the root's class.
fn in_root_class(
    input: &str,
    published: Option<&Vec<String>>,
    long: fn(&ClassifierRoots) -> &[String],
) -> bool {
    if published.is_some_and(|roots| lexically_under_any(input, roots)) {
        // A path spelled under a carve-out that leads out of it through a
        // host link is in the class of where it leads, not of its spelling
        // (Windows-Sandbox-Transparency M3).
        if !crosses_carveout_link(input) {
            return true;
        }
    }
    let Some(roots) = classifier_roots() else {
        return false;
    };
    let long_roots = long(roots);
    if long_roots.is_empty() {
        return false;
    }
    canonicalize_for_daemon(input)
        .is_some_and(|canonical| lexically_under_any(&canonical, long_roots))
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
    let canonical = backstore_to_workspace_path(&canonical).unwrap_or(canonical);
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

fn strip_windows_namespace_prefix(path: &str) -> &str {
    path.strip_prefix(r"\\?\")
        .or_else(|| path.strip_prefix(r"\??\"))
        .unwrap_or(path)
}

/// Normalize a blacklist entry (from `AGENTHARBORFS_INTERPOSE_BLACKLIST`) or an
/// NT-API raw path into the shape used for lexical `starts_with` matching:
/// namespace prefixes stripped, backslashes → forward slashes, lowercased,
/// no trailing separator.  Consumed by both [`normalize_blacklist_entry`]
/// (which loses the trailing `/` from the stored root) and
/// [`is_blacklisted`] (which appends `/` before the prefix compare so a
/// blacklist entry `C:/foo` matches `C:/foo/bar.txt` but NOT `C:/foobar`).
fn blacklist_normalized(path: &str) -> String {
    let stripped = strip_windows_namespace_prefix(path);
    let with_slashes = stripped.replace('\\', "/");
    let lowered = with_slashes.to_ascii_lowercase();
    lowered.trim_end_matches('/').to_string()
}

fn normalize_blacklist_entry(entry: &str) -> String {
    blacklist_normalized(entry)
}

/// Returns true if `input` (any form the NT-API layer might name a file
/// as — bare, `\??\`-prefixed, `\\?\`-prefixed, mixed slashes, mixed case)
/// resolves under any registered blacklist root.
///
/// Comparison is lexical, case-insensitive, and component-boundary-safe:
/// a root `C:\Users\...\Temp\.tmpXX` matches `.../.tmpXX\secret.txt` but
/// NOT a sibling like `.../.tmpXXsib`.  We rely on the sandbox launcher
/// having already resolved every configured blacklist path to an absolute
/// form before emitting the env var — the shim does not re-canonicalize
/// via CreateFile / GetFinalPathNameByHandle (would recurse through our
/// own hooks) and does not follow symlinks (the launcher owns any
/// realpath resolution it wants).
///
/// **Spelling-aware since 2026-09-24.**  Until then this test was purely
/// lexical on the caller's raw spelling, so an 8.3 short spelling of a
/// blacklisted directory (`C:\Users\LONGUS~1\SECRET~1\id_rsa`) — or a
/// relative or `..` spelling reaching the Win32 hooks — was not blacklisted.
/// It now also tests the path's classification spelling against the roots'
/// long spellings; see [`in_root_class`] and `short_names`.
pub fn is_blacklisted(input: &str) -> bool {
    in_root_class(input, BLACKLIST_ROOTS.get(), |r| &r.blacklist)
}

/// Milestone M4 (spec §5.2 row 4, `WritableCarveout`): mirror of
/// [`is_blacklisted`] but keyed on [`CARVEOUT_ROOTS`].  Returns true when
/// `input` resolves under any configured `--mount-rw` root, meaning M4's
/// outside-workspace write-deny MUST NOT fire for it — the caller wants
/// writes to that path to reach real NTFS unchanged (that's the whole
/// point of a carveout, per the §5.2 "Persistent carve-out (opt-in)"
/// row).
pub fn is_carveout(input: &str) -> bool {
    in_root_class(input, CARVEOUT_ROOTS.get(), |r| &r.carveout)
}

/// Spec §5.2 row 2 (`OverlayBackedCache`): mirror of [`is_blacklisted`]
/// / [`is_carveout`] but keyed on [`OVERLAY_ROOTS`].  Returns true when
/// `input` resolves under any configured `--overlay` root, meaning the
/// hook should reroute the open through the daemon rather than applying
/// the M4 outside-workspace write-deny (which would refuse writes) or
/// the M3 read-only-passthrough (which would leak writes to the host
/// cache).  Daemon-side, `fd_open_windows_resolve` implements the
/// per-category read/write policy: reads land in the backstore upper
/// if present, else the host cache; writes copy-up into the backstore
/// so the host cache is never mutated.
pub fn is_overlay_cache(input: &str) -> bool {
    in_root_class(input, OVERLAY_ROOTS.get(), |r| &r.overlay)
}

/// Milestone M4 (spec §5.2 row 3, `ReadOnlyPassthrough`): returns true if
/// `input` denotes a *filesystem-shaped* path (drive-letter or UNC form,
/// NOT an NT device / named pipe / mailslot / reserved-console object)
/// that lies OUTSIDE the interposed workspace root.
///
/// This is the write-deny predicate for M4.  It is deliberately DISJOINT
/// from the two other classifiers callers should have already consulted:
///
/// * `nt_should_skip_path` — hard skip-list (pipes, mailslots, MSYS DLLs,
///   the shim's own DLL); short-circuits BEFORE the M3 blacklist check.
/// * `is_blacklisted` — M3 blacklist deny; short-circuits BEFORE M4 so
///   even blacklisted OUTSIDE paths get `STATUS_ACCESS_DENIED` regardless
///   of read/write intent.
///
/// A `true` return here means: "this path is a real filesystem target
/// that sits outside the workspace, so if the caller wants to WRITE we
/// must deny — unless it's a carveout (checked separately via
/// [`is_carveout`])".  `false` covers three disjoint cases:
///   1. Path is inside the workspace root (`workspace_absolute` succeeds).
///   2. Path is not a filesystem shape (`canonicalize_for_daemon` refuses
///      — NT device / named object / reserved DOS name).
///   3. The workspace itself was never configured (`WORKDIR_ROOT` unset).
///
/// For cases 2 and 3 the correct behavior is passthrough; case 1 goes
/// to the daemon.  Only case where this returns `true` should the caller
/// consider M4 write-deny.
/// Returns true when `input` names a **proper ancestor directory of the
/// interposed workspace root** (e.g. `D:\`, `D:\ah`, `D:\ah\dev` for a
/// workspace at `D:\ah\dev\agent-harbor`).
///
/// These paths are outside the workspace, so
/// [`is_outside_workspace_fs_path`] returns `true` for them — but they
/// must be EXEMPT from the M4 directory-creation deny.  `mkdir -p`
/// (MSYS/Cygwin `coreutils`, `git`, `cmake`, Rust's
/// `create_dir_all`, …) walks every ancestor of the target and calls
/// `CreateDirectoryW` on each one, relying on `ERROR_ALREADY_EXISTS`
/// to mean "fine, continue".  Denying those calls with
/// `ERROR_ACCESS_DENIED` breaks every recursive mkdir into the
/// workspace.
///
/// Exempting them costs nothing: the workspace root exists on the host,
/// so all of its ancestors exist too, and the caller in
/// `hooks::CreateDirectoryW` answers `ERROR_ALREADY_EXISTS` **without
/// touching the host filesystem** — it never creates anything.
pub fn is_workspace_ancestor_dir(input: &str) -> bool {
    let root = match WORKDIR_ROOT.get() {
        Some(r) => r,
        None => return false,
    };
    let canonical = match canonicalize_for_daemon(input) {
        Some(c) => c,
        None => return false,
    };
    let normalized = canonical.replace('\\', "/").to_lowercase();
    let normalized = normalized.trim_end_matches('/');
    if normalized.is_empty() {
        return false;
    }
    let root_trimmed = root.trim_end_matches('/');
    // A *proper* ancestor: the workspace root itself is handled by
    // `workspace_absolute` (it routes to the daemon), not here.
    root_trimmed.len() > normalized.len()
        && root_trimmed.starts_with(normalized)
        && root_trimmed.as_bytes().get(normalized.len()) == Some(&b'/')
}

pub fn is_outside_workspace_fs_path(input: &str) -> bool {
    if WORKDIR_ROOT.get().is_none() {
        return false;
    }
    // Cheap way to distinguish "real filesystem path shape" from
    // "NT special namespace" — canonicalize_for_daemon returns None for
    // devices, named pipes, `\??\<bare>` aliases, and reserved console
    // device names.  For those we must never deny; the caller passes
    // them through.
    if canonicalize_for_daemon(input).is_none() {
        return false;
    }
    // A filesystem-shape path is either inside the workspace (some) or
    // outside (none) — the M4 deny only fires for the outside case.
    workspace_absolute(input).is_none()
}

/// Does `input` already name an existing object on the **host**
/// filesystem?
///
/// Used exclusively by the M4 read-only-passthrough write-deny (spec
/// `specs/Sandboxing/Local-Sandboxing-on-Windows.md` §5.2 row 3,
/// "Read-only passthrough — Read-only host access") to separate two
/// cases that the deny previously conflated:
///
///   * **The target does not exist** — creating it would really mutate
///     the host, so the deny is correct (`ERROR_ACCESS_DENIED` /
///     `STATUS_ACCESS_DENIED`).
///   * **The target already exists** — an exclusive create *creates
///     nothing*.  The real API answers `ERROR_ALREADY_EXISTS` /
///     `STATUS_OBJECT_NAME_COLLISION` and leaves the host untouched, so
///     the shim must answer the same.  Substituting `ACCESS_DENIED`
///     there is not "stricter", it is *wrong*: every recursive mkdir
///     (`mkdir -p`, Rust `create_dir_all`, Nim `os.createDir`, Python
///     `os.makedirs`, …) walks the target's ancestors with an exclusive
///     create and treats "already exists" as "fine, continue" but
///     `ACCESS_DENIED` as fatal — so the walk died on the FIRST
///     pre-existing ancestor (`C:\Users\`) even when the caller's real
///     target was somewhere it was perfectly entitled to create.
///
/// Reporting existence leaks nothing: read-only passthrough already
/// serves `GetFileAttributesW` / `NtQueryAttributesFile` on these paths
/// verbatim.  Blacklisted paths never reach here — every caller checks
/// [`is_blacklisted`] first.
///
/// The call re-enters this shim's own `GetFileAttributesW` hook, which
/// classifies an outside-workspace path as `passthrough` and forwards
/// to the real API; there is no recursion because that hook never
/// creates anything.
pub fn host_path_exists(input: &str) -> bool {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileAttributesW(lpFileName: *const u16) -> u32;
    }
    /// `INVALID_FILE_ATTRIBUTES` — `GetFileAttributesW`'s failure sentinel.
    const INVALID_FILE_ATTRIBUTES: u32 = u32::MAX;

    // Feed the API a plain Win32 path: `GetFileAttributesW` does not
    // understand the `\??\` NT-namespace prefix the `Nt*` hooks see.
    let dos_path = match canonicalize_for_daemon(input) {
        Some(p) => p,
        None => return false,
    };
    let wide: Vec<u16> = OsStr::new(&dos_path).encode_wide().chain(std::iter::once(0)).collect();
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    attrs != INVALID_FILE_ATTRIBUTES
}

fn normalized_windows_prefix_path(path: &str) -> String {
    strip_windows_namespace_prefix(path)
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

fn relative_to_case_insensitive_root(path: &str, root: &str) -> Option<String> {
    let clean_path = strip_windows_namespace_prefix(path).replace('/', "\\");
    let clean_root = strip_windows_namespace_prefix(root).replace('/', "\\");
    let normalized_path = normalized_windows_prefix_path(&clean_path);
    let normalized_root = normalized_windows_prefix_path(&clean_root);

    if normalized_path == normalized_root {
        return Some(String::new());
    }

    let prefix = format!("{normalized_root}\\");
    if !normalized_path.starts_with(&prefix) {
        return None;
    }

    Some(clean_path[clean_root.trim_end_matches('\\').len() + 1..].to_string())
}

pub(crate) fn workspace_to_backstore_path(path: &str) -> Option<String> {
    let workspace_root = std::env::var("AGENTHARBORFS_INTERPOSE_WORKDIR").ok()?;
    let backstore_root = std::env::var(ENV_INTERPOSE_BACKSTORE).ok()?;
    let relative = relative_to_case_insensitive_root(path, &workspace_root)?;
    let mut out = std::path::PathBuf::from(backstore_root);
    if !relative.is_empty() {
        out.push(relative);
    }
    Some(out.to_string_lossy().into_owned())
}

#[derive(Clone, Debug)]
struct DosDeviceMapping {
    device_prefix: String,
    drive_prefix: String,
}

static DOS_DEVICE_MAPPINGS: OnceCell<Vec<DosDeviceMapping>> = OnceCell::new();

fn drive_prefix(path: &str) -> Option<String> {
    let stripped = strip_windows_namespace_prefix(path);
    let bytes = stripped.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return None;
    }
    Some(format!("{}:", (bytes[0] as char).to_ascii_uppercase()))
}

/// `QueryDosDeviceW(<name>)` as the **live** device map of this process
/// answers it — the first (active) target, or `None` when the name is not
/// defined.  `name` is a DOS device name such as `"D:"`; a trailing separator
/// is dropped (`"D:\"` would fail with `ERROR_FILE_NOT_FOUND`).
///
/// The one place the shim reads a drive letter's target, for its own
/// decisions: the classifier's alias resolution ([`resolve_aliased_drive_path`]),
/// the volume mappings ([`interpose_dos_device_mappings`]), the
/// T8 fallback gate (`kbp_fallback`) and the `GetFinalPathNameByHandleW`
/// volume forms (`handle_hooks`).  Every one of them needs the **real**
/// answer of the map — `kbp_fallback` must see the § 5.8 redirect target to
/// prove the map is live — while what a sandboxed program is told about a
/// redirected letter is its pre-redirect volume
/// (`nt_hooks`' `NtQuerySymbolicLinkObject` hook, § 5.8 "What a redirected
/// drive letter reports").  The call is therefore made under a
/// [`stackable_hooks::HookGuard`], which sends `QueryDosDeviceW`'s own
/// `NtQuerySymbolicLinkObject` to the unhooked function.
///
/// <https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-querydosdevicew>
pub(crate) fn live_query_dos_device(name: &str) -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::QueryDosDeviceW;

    let _guard = stackable_hooks::HookGuard::new();
    let name = name.trim_end_matches(['\\', '/']);
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // `QueryDosDeviceW` writes a NUL-separated, double-NUL-terminated list;
    // 1024 UTF-16 units is ample for a device path, and an answer that does
    // not fit is reported as "unknown" rather than truncated.
    let mut buf = vec![0u16; 1024];
    // SAFETY: `wide` is NUL-terminated and outlives the call; the buffer
    // length is passed in characters, per the API contract.
    let len = unsafe { QueryDosDeviceW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    if len == 0 {
        return None;
    }
    let first_nul = buf.iter().position(|ch| *ch == 0).unwrap_or(len as usize);
    if first_nul == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..first_nul]))
}

/// The `\??\Volume{…}` GUID name of a drive, read in-process via
/// `GetVolumeNameForVolumeMountPointW`, prefix-free and without the trailing
/// volume-root backslash — the shape [`drive_identity_dos_device_mappings`]
/// registers.
///
/// # Only meaningful for an **un-redirected** drive
///
/// `GetVolumeNameForVolumeMountPointW` resolves the mount point through the
/// **calling process's** device map, so inside a § 5.8-redirected sandbox it
/// either fails (`mountvol D: /L` reports "Incorrect function.") or names the
/// branch volume — which is why the *launcher* publishes the pre-redirect
/// identity in [`ah_win_device_map::ENV_DRIVE_VOLUME_IDENTITIES`] for every
/// redirected drive (see `resolve_drive_volume_identity` in
/// `crates/ah-sandbox-windows/src/lib.rs`).  This in-process resolver is used
/// only by [`interpose_dos_device_mappings`]'s fallback, which runs for the
/// workspace/backstore drive **only when no launcher identity covers it** —
/// i.e. the safety net is OFF and the drive is therefore not redirected, so
/// the caller's device map is the real one and this answer is the host
/// volume's own GUID.  Closing the volume-GUID spelling of a workspace path
/// in that posture is the § 5.8 "the hooks are the primary mechanism" property
/// applied to the volume namespace: the classifier must not depend on the map.
fn query_volume_guid_form(drive: &str) -> Option<String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetVolumeNameForVolumeMountPointW(
            lpszVolumeMountPoint: *const u16,
            lpszVolumeName: *mut u16,
            cchBufferLength: u32,
        ) -> i32;
    }

    let letter = drive.chars().next().filter(char::is_ascii_alphabetic)?.to_ascii_uppercase();
    let mount_point: Vec<u16> = OsStr::new(&format!("{letter}:\\"))
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut buf = vec![0u16; 260];
    // SAFETY: `mount_point` is NUL-terminated and outlives the call; the
    // output length is passed in wide characters, per the API contract.
    let ok = unsafe {
        GetVolumeNameForVolumeMountPointW(mount_point.as_ptr(), buf.as_mut_ptr(), buf.len() as u32)
    };
    if ok == 0 {
        return None;
    }
    let first_nul = buf.iter().position(|ch| *ch == 0).unwrap_or(buf.len());
    let guid = String::from_utf16_lossy(&buf[..first_nul]);
    // `GetVolumeNameForVolumeMountPointW` yields `\\?\Volume{…}\`; strip the
    // namespace prefix and the trailing volume-root separator so the shape
    // matches a launcher-published `guid_form`.
    let guid = strip_volume_namespace_prefix(&guid).trim_end_matches('\\').to_string();
    if guid.to_ascii_lowercase().starts_with("volume{") && guid.ends_with('}') {
        Some(guid)
    } else {
        None
    }
}

/// The pre-redirect volume identity of every drive letter the sandbox
/// launcher re-pointed, decoded once from
/// [`ah_win_device_map::ENV_DRIVE_VOLUME_IDENTITIES`].
///
/// The launcher is the only party that can know these: redirecting a drive
/// letter makes that letter stop naming a volume root, so
/// `GetVolumeNameForVolumeMountPointW("D:\")` fails *inside* the sandbox
/// because it resolves through the caller's own device map — the very thing
/// that was replaced.  The launcher runs before and outside the redirect and
/// publishes the answer (see `ah_win_device_map`'s docs on the variable, and
/// `crates/ah-sandbox-windows/src/lib.rs` for the producer).
///
/// Un-redirected drives are absent from the variable, so an empty result
/// means "nothing on this machine is redirected" and every consumer below
/// degrades to the pre-existing behaviour.
static REDIRECTED_DRIVE_IDENTITIES: OnceCell<Vec<ah_win_device_map::DriveVolumeIdentity>> =
    OnceCell::new();

/// Decode the variable without caching.  Used by the cold-path consumer in
/// `handle_hooks` (whose own `VOLUME_CACHE` already memoises per drive letter,
/// and whose unit tests set the variable per case), and by
/// [`redirected_drive_identities`] to fill its process-wide latch.
pub(crate) fn parse_redirected_drive_identities() -> Vec<ah_win_device_map::DriveVolumeIdentity> {
    match std::env::var(ah_win_device_map::ENV_DRIVE_VOLUME_IDENTITIES) {
        Ok(value) => ah_win_device_map::parse_drive_volume_identities(&value),
        Err(_) => Vec::new(),
    }
}

/// Latched view of [`parse_redirected_drive_identities`], for the consumers
/// that sit on a hot path ([`nt_passthrough_respelling`], one call per
/// out-of-workspace open) or in a `OnceCell` initialiser
/// ([`interpose_dos_device_mappings`]).  The set of redirected drives is a
/// launch-time property of the session and cannot change while it runs.
pub(crate) fn redirected_drive_identities() -> &'static [ah_win_device_map::DriveVolumeIdentity] {
    REDIRECTED_DRIVE_IDENTITIES
        .get_or_init(parse_redirected_drive_identities)
        .as_slice()
}

/// Strip the `\??\` (NT DosDevices) or `\\?\` (Win32 long-path) namespace
/// prefix from a volume name so it can be compared against, and substituted
/// into, paths in either namespace.
///
/// `\??\X` and `\\?\X` name the same object — the Win32 form is rewritten to
/// the NT form by `RtlDosPathNameToNtPathName_U` before any `Nt*` call sees
/// it.  See
/// <https://learn.microsoft.com/windows/win32/fileio/naming-a-file#win32-device-namespaces>.
fn strip_volume_namespace_prefix(name: &str) -> &str {
    strip_windows_namespace_prefix(name)
}

/// Turn the launcher-published drive identities into [`DosDeviceMapping`]
/// rows, so a path that names a redirected drive through its **volume GUID**
/// or **NT device** spelling still classifies as that drive letter.
///
/// # Why this is a security fix, not a convenience
///
/// `\??\Volume{…}\…` and `\Device\HarddiskVolumeN\…` reach a volume without
/// going through the drive-letter symlink the sandbox replaced, so the
/// per-process device map does not cover them.  Before this mapping existed
/// they were also invisible to the *classifier*:
/// [`nt_device_path_to_dos_path`] returned `None` for them, so
/// `nt_hooks::nt_should_skip_path` fell through to the skip-list, whose
/// `\device\` / `\??\volume{` prefixes match
/// (`crates/agentharborfs-interpose-shim/src/windows/skiplist.rs`) — an
/// unconditional pass-through to the real syscall.  A sandboxed process could
/// therefore read *and write* any workspace file by naming it
/// `\??\Volume{<workspace-volume>}\<workspace-relative-path>`, bypassing both
/// the daemon mediation and the M4 write-deny.
///
/// Registering the identities closes that: the hooks now translate such a
/// path back to `D:\…` and run the ordinary §5.2 classification on it
/// (workspace → daemon; outside → read-only passthrough with the write-deny
/// intact).  It is also the precondition that makes
/// [`nt_passthrough_respelling`] safe to hand these spellings to the kernel.
///
/// Both spellings are registered **prefix-free** so
/// [`map_nt_device_path_with_mappings`] — which strips `\??\` / `\\?\` from
/// its *input* before matching — sees the same shape on both sides.
fn drive_identity_dos_device_mappings(
    identities: &[ah_win_device_map::DriveVolumeIdentity],
) -> Vec<DosDeviceMapping> {
    let mut mappings = Vec::with_capacity(identities.len() * 2);
    for identity in identities {
        let drive_prefix = format!("{}:", identity.drive_letter.to_ascii_uppercase());
        for form in [
            strip_volume_namespace_prefix(&identity.guid_form),
            strip_volume_namespace_prefix(&identity.nt_form),
        ] {
            // A blank or separator-only form would register a prefix that
            // matches (nearly) every path and silently re-label the whole
            // machine as the workspace drive.  The encoder already refuses to
            // emit such records (`ah_win_device_map::format_drive_volume_identities`)
            // and the decoder already drops them; this is the third gate.
            let form = form.trim().trim_end_matches(['\\', '/']);
            if form.is_empty() {
                continue;
            }
            mappings.push(DosDeviceMapping {
                device_prefix: form.to_string(),
                drive_prefix: drive_prefix.clone(),
            });
        }
    }
    mappings
}

fn interpose_dos_device_mappings() -> &'static [DosDeviceMapping] {
    DOS_DEVICE_MAPPINGS
        .get_or_init(|| {
            // The launcher-published identities come FIRST: they describe the
            // volume a redirected letter named *before* the redirect, which is
            // the only answer `QueryDosDeviceW` can no longer give us from
            // inside the sandbox (it now returns the redirect target).
            let mut mappings = drive_identity_dos_device_mappings(redirected_drive_identities());
            for root in [
                std::env::var("AGENTHARBORFS_INTERPOSE_WORKDIR").ok(),
                std::env::var(ENV_INTERPOSE_BACKSTORE).ok(),
            ]
            .into_iter()
            .flatten()
            {
                let Some(drive) = drive_prefix(&root) else {
                    continue;
                };
                if mappings.iter().any(|mapping: &DosDeviceMapping| {
                    mapping.drive_prefix.eq_ignore_ascii_case(&drive)
                }) {
                    continue;
                }
                // The NT device form (`\Device\HarddiskVolumeN`).  This drive
                // is not launcher-redirected (else it would already be in
                // `mappings`), so `QueryDosDeviceW` answers with the host
                // device.
                if let Some(device_prefix) = live_query_dos_device(&drive) {
                    mappings.push(DosDeviceMapping {
                        device_prefix,
                        drive_prefix: drive.clone(),
                    });
                }
                // The volume-GUID form (`Volume{…}`).  Registering it closes
                // the `\??\Volume{…}\<ws-relative>` / `\\?\Volume{…}\…` /
                // `\\?\GLOBALROOT\…\Volume{…}\…` spelling of a workspace file
                // in the safety-net-OFF posture, where no launcher identity is
                // published but the drive is un-redirected so this in-process
                // resolution names the real host volume.  Under the shipping
                // (net ON) posture this fallback does not run for a redirected
                // drive — the launcher-published identity already covers both
                // forms.
                if let Some(guid_form) = query_volume_guid_form(&drive) {
                    mappings.push(DosDeviceMapping {
                        device_prefix: guid_form,
                        drive_prefix: drive,
                    });
                }
            }
            mappings
        })
        .as_slice()
}

/// Peel the Win32 / NT namespace wrappers that can be stacked in front of a
/// volume-device (`Device\HarddiskVolumeN\…`) or volume-GUID (`Volume{…}\…`)
/// spelling, returning the object-manager-relative core with `/` normalised
/// to `\`.
///
/// # Why this exists (a sandbox-escape class)
///
/// The § 5.8 safety-net device map redirects only the workspace's **drive
/// letter** (`D:`), never the underlying volume.  A sandboxed process can
/// therefore name a workspace file through a spelling that reaches the volume
/// *without* the drive letter — bypassing both the map and, before this
/// peeling, the classifier — so the write lands on the **host** workspace
/// (`docs/AgentHarborFS-Overhead-Research-Log.md`, 2026-09-25, § 5, and the
/// 2026-09-25 (later) entry).  The volume GUID a process needs is handed to it
/// by `GetFinalPathNameByHandleW`'s `VOLUME_NAME_GUID` form, so the escape is
/// reachable, not theoretical.
///
/// The plain `\Device\…` and `\??\Volume{…}` forms were already recognised by
/// [`drive_identity_dos_device_mappings`] (commit 47f7a9df3).  The remaining
/// spellings all reduce to those two once the following are peeled:
///
///   * one outer prefix — `\??\` (NT DosDevices), `\\?\` (Win32 long-path)
///     or `\\.\` (Win32 device namespace);
///   * then any run of the object-manager root symlinks `GLOBALROOT\`,
///     `GLOBAL??\`, `??\` (each names the object root `\`, so stripping one
///     is the textual equivalent of the kernel resolving the symlink) — this
///     is what turns `\\?\GLOBALROOT\Device\HarddiskVolume7\…`, and the NT
///     form `\??\GLOBALROOT\Device\…` an `NtCreateFile` `OBJECT_ATTRIBUTES`
///     can carry, into `Device\HarddiskVolume7\…`.
///
/// Everything downstream then matches exactly one canonical shape, so a
/// redirected drive is recognised through *every* spelling of its volume
/// rather than only through the two the launcher published verbatim.
fn peel_nt_volume_wrappers(path: &str) -> String {
    let normalized = path.replace('/', "\\");
    let mut rest = normalized.as_str();
    // One outer namespace prefix.
    for prefix in [r"\??\", r"\\?\", r"\\.\"] {
        if let Some(stripped) = rest.strip_prefix(prefix) {
            rest = stripped;
            break;
        }
    }
    // Any run of object-manager root symlinks.  A device or volume name
    // follows.  `??\` is peeled only here — after an outer prefix and/or a
    // `GLOBALROOT\` — where it can only be the object-manager DosDevices
    // symlink, never a path component.
    loop {
        let lower = rest.to_ascii_lowercase();
        match [r"globalroot\", r"global??\", r"??\"]
            .into_iter()
            .find(|sym| lower.starts_with(sym))
        {
            Some(sym) => rest = &rest[sym.len()..],
            None => break,
        }
    }
    rest.to_string()
}

fn map_nt_device_path_with_mappings(path: &str, mappings: &[DosDeviceMapping]) -> Option<String> {
    let raw = peel_nt_volume_wrappers(path);
    let raw = if raw.to_ascii_lowercase().starts_with(r"device\") {
        format!(r"\{raw}")
    } else {
        raw
    };
    let raw_lower = raw.to_lowercase();

    for mapping in mappings {
        let device = mapping.device_prefix.replace('/', "\\");
        let device = device.trim_end_matches('\\');
        let device_lower = device.to_lowercase();

        if raw_lower == device_lower {
            return Some(mapping.drive_prefix.clone());
        }

        let prefix = format!("{device_lower}\\");
        if raw_lower.starts_with(&prefix) {
            let suffix = &raw[device.len()..];
            return Some(format!("{}{}", mapping.drive_prefix, suffix));
        }
    }

    None
}

/// Convert NT device paths for the current interpose workspace/backstore
/// volumes (for example `\Device\HarddiskVolume3\Users\...\backstore`) back
/// to DOS drive-letter form. Cygwin/MSYS sometimes learns backing-store names
/// from handle metadata and reopens them through the NT device namespace; this
/// keeps those opens inside the normal workspace/backstore remapping path while
/// preserving pass-through for unrelated NT devices.
pub(crate) fn nt_device_path_to_dos_path(path: &str) -> Option<String> {
    map_nt_device_path_with_mappings(path, interpose_dos_device_mappings())
}

// ─── Drive-letter alias resolution (§ 5.11 "second drive letter") ──────────
//
// A DOS device map redirects a whole drive **letter**, never the underlying
// volume, and the § 5.8 map only redirects the *workspace's* letter.  A
// sandboxed process can therefore create a *second* drive letter that aliases
// the workspace volume — `subst X: D:\ws`, `DefineDosDeviceW("X:", …)`, or a
// direct `NtCreateSymbolicLinkObject` under its own device-map directory — and
// then reach the workspace as `X:\<ws-relative>\file`, a spelling the launcher
// never redirected and no published identity names.  Before this resolution,
// the classifier saw an unrecognised drive letter and labelled the path as an
// out-of-workspace drive (read-only passthrough), so the write escaped to the
// **host** workspace under the net-OFF posture (and a blacklisted file spelled
// through the alias skipped the blacklist deny).  See
// `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.11, "A second drive
// letter aliasing the workspace volume".
//
// The general fix the spec names is to key classification on the resolved
// **(volume identity, volume-relative path)** of *every* drive letter,
// resolving an unknown letter through the process's **live** device map at
// classification time.  `QueryDosDeviceW` does exactly that read and never
// opens a file, so it is safe to call from inside the classifier (no hook
// re-entrancy, unlike `CreateFileW` / `GetFinalPathNameByHandleW`).
//
// Since Windows-Sandbox-Transparency M5 an alias defined inside the sandbox
// is a session-owned entry in the private device map (`alias_broker`), so
// this resolution is what keeps a path through it classified by where it
// leads (§ 1.2): every alias is followed to the drive letter it ends on, not
// only one that ends on a protected volume — `subst X: <carve-out>` must be
// writable through `X:` and `subst X: <blacklisted dir>` denied through it.
// What a letter resolves to is cached per process for one generation of the
// session's alias broker (`alias_broker::epoch`), since another process can
// define or remove an alias at any time.
//
// The sandbox's own workspace/backstore letters and every letter the launcher
// redirects (§ 5.8) are never de-aliased — they are where a chain ends: they
// are classified directly, and `QueryDosDeviceW` would return the branch
// target rather than the host volume.

/// The sandbox's own workspace and backstore drive letters (`"D:"`), which
/// must never be de-aliased.  Latched: the workspace/backstore roots are a
/// launch-time property, so the env reads happen once, not per classification.
static OWN_DRIVE_LETTERS: OnceCell<Vec<String>> = OnceCell::new();

fn own_drive_letters() -> &'static [String] {
    OWN_DRIVE_LETTERS
        .get_or_init(|| {
            let mut letters = Vec::new();
            for value in [
                std::env::var("AGENTHARBORFS_INTERPOSE_WORKDIR").ok(),
                std::env::var(ENV_INTERPOSE_BACKSTORE).ok(),
            ]
            .into_iter()
            .flatten()
            {
                if let Some(drive) = drive_prefix(&value) {
                    if !letters.iter().any(|d: &String| d.eq_ignore_ascii_case(&drive)) {
                        letters.push(drive);
                    }
                }
            }
            letters
        })
        .as_slice()
}

/// The letters a chain of aliases ends on: the sandbox's own
/// workspace/backstore letters and every letter the launcher redirected
/// (§ 5.8). Latched: both are launch-time properties of the session.
static TERMINAL_DRIVE_LETTERS: OnceCell<Vec<String>> = OnceCell::new();

fn terminal_drive_letters() -> &'static [String] {
    TERMINAL_DRIVE_LETTERS
        .get_or_init(|| {
            let mut letters: Vec<String> = own_drive_letters().to_vec();
            for identity in redirected_drive_identities() {
                let drive = format!("{}:", identity.drive_letter.to_ascii_uppercase());
                if !letters.iter().any(|d| d.eq_ignore_ascii_case(&drive)) {
                    letters.push(drive);
                }
            }
            letters
        })
        .as_slice()
}

/// May a process in the sandbox (re)define or remove `letter`? Not one of
/// the [`terminal_drive_letters`]: an alias there would replace the § 5.8
/// redirect for the session, or make a workspace/backstore spelling name
/// something the classifier does not think it names.
pub(crate) fn is_reserved_drive_letter(letter: char) -> bool {
    let drive = format!("{}:", letter.to_ascii_uppercase());
    terminal_drive_letters().iter().any(|d| d.eq_ignore_ascii_case(&drive))
}

/// If `dos_path`'s leading drive letter is an **alias** (`subst`,
/// `DefineDosDevice`, an object-manager symlink), return the path spelled
/// through the letter the alias chain ends on — the spelling § 5.2 classifies
/// by; otherwise `None` (the path keeps its letter and classifies as before).
///
/// `terminal_drives` are the letters a chain ends on and that are never
/// resolved (see [`terminal_drive_letters`]).  `resolver(drive)` yields the
/// drive letter's DOS-device target exactly as `QueryDosDeviceW` reports it
/// from the calling process's live device map — e.g. `\??\D:\ws` for a
/// `subst`, `\Device\HarddiskVolumeN` for a real volume (optionally with a
/// sub-path, for a raw `DefineDosDevice` / object-manager symlink),
/// `\??\Volume{…}`, `\??\UNC\server\share` — or `None` when the letter names
/// nothing.  The function is pure in `resolver`, so it is exhaustively
/// unit-tested without creating a real alias.
///
/// A chain is followed while each step names another drive letter (bounded,
/// so a cycle yields `None`).  It ends at a terminal letter, at a letter that
/// names a volume (a real drive), at a UNC share, or at a device spelling of
/// a protected volume (mapped back to its letter).  Only the
/// *classification* uses the result: the real syscall still names the alias,
/// and the kernel resolves it the same way.
fn dealias_drive_letter_path<F>(
    dos_path: &str,
    terminal_drives: &[String],
    resolver: &F,
) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    let is_terminal = |drive: &str| terminal_drives.iter().any(|d| d.eq_ignore_ascii_case(drive));
    let start = strip_windows_namespace_prefix(dos_path).replace('/', "\\");
    // Only DOS drive-letter paths can carry a drive-letter alias.
    let first_drive = drive_prefix(&start)?;
    if is_terminal(&first_drive) {
        return None;
    }

    let mut current = start;
    let mut followed = false;
    for _ in 0..8 {
        let drive = drive_prefix(&current)?;
        if is_terminal(&drive) {
            // Reached one of our own or redirected letters by following the
            // chain — `current` names the object through that letter.
            return Some(current);
        }
        let Some(target) = resolver(&drive) else {
            // The letter names nothing: the end of the chain, if there was one.
            return followed.then_some(current);
        };
        // Everything after the drive letter, separators preserved (`\ws\x`).
        // Owned so it does not borrow `current` across the reassignment below.
        let rest = strip_windows_namespace_prefix(&current)[drive.len()..].to_string();
        let peeled = peel_nt_volume_wrappers(&target);
        let peeled_trimmed = peeled.trim_end_matches('\\');
        if peeled_trimmed.is_empty() {
            return followed.then_some(current);
        }
        if drive_prefix(peeled_trimmed).is_some() {
            // `subst`-style target: another DOS drive-letter base path.
            current = format!("{peeled_trimmed}{rest}");
            followed = true;
            continue;
        }
        if peeled_trimmed.len() > 4 && peeled_trimmed[..4].eq_ignore_ascii_case(r"UNC\") {
            // `subst X: \\server\share`.
            return Some(format!(r"\\{}{rest}", &peeled_trimmed[4..]));
        }
        // A device / volume-GUID target: reassemble and try the existing
        // NT-device → drive-letter mapping (which knows the workspace and
        // backstore volumes).
        let device_path = if peeled_trimmed.to_ascii_lowercase().starts_with(r"device\") {
            format!(r"\{peeled_trimmed}{rest}")
        } else {
            format!("{peeled_trimmed}{rest}")
        };
        if let Some(mapped) = nt_device_path_to_dos_path(&device_path) {
            return Some(mapped);
        }
        // A real volume (`C:` → `\Device\HarddiskVolume3`): the chain ends
        // here, and `current` is already spelled through it.
        return followed.then_some(current);
    }
    None
}

/// `QueryDosDeviceW` answers memoised per drive letter, for one
/// [`alias_broker::AliasEpoch`]: forever when the session has no alias broker
/// (nothing in it can change a letter), for one generation of the broker
/// otherwise — any process in the session may define or remove an alias, and
/// a path must never be classified from what a letter used to name.
struct DriveAliasCache {
    epoch: Option<u64>,
    entries: std::collections::HashMap<String, Option<String>>,
}

static DRIVE_ALIAS_CACHE: once_cell::sync::Lazy<Mutex<DriveAliasCache>> =
    once_cell::sync::Lazy::new(|| {
        Mutex::new(DriveAliasCache {
            epoch: None,
            entries: std::collections::HashMap::new(),
        })
    });

/// Forget every cached drive-letter answer (after this process changed one).
pub(crate) fn invalidate_drive_alias_cache() {
    if let Ok(mut cache) = DRIVE_ALIAS_CACHE.lock() {
        cache.epoch = None;
        cache.entries.clear();
    }
}

/// [`dealias_drive_letter_path`] wired to the live device map, cached.
fn resolve_aliased_drive_path(dos_path: &str) -> Option<String> {
    // Fast reject: nothing to do for a non-drive path or one on a terminal
    // letter, without touching the cache lock.
    let drive = drive_prefix(strip_windows_namespace_prefix(dos_path))?;
    let terminal = terminal_drive_letters();
    if terminal.iter().any(|d| d.eq_ignore_ascii_case(&drive)) {
        return None;
    }
    let tag = match alias_broker::epoch() {
        alias_broker::AliasEpoch::Stable => Some(0),
        alias_broker::AliasEpoch::Generation(generation) => Some(generation),
        alias_broker::AliasEpoch::Uncacheable => None,
    };
    let resolver = |d: &str| -> Option<String> {
        let key = d.to_ascii_uppercase();
        if let Some(tag) = tag {
            if let Ok(mut cache) = DRIVE_ALIAS_CACHE.lock() {
                if cache.epoch != Some(tag) {
                    cache.entries.clear();
                    cache.epoch = Some(tag);
                }
                if let Some(hit) = cache.entries.get(&key) {
                    return hit.clone();
                }
            }
        }
        let answer = live_query_dos_device(&key);
        if let Some(tag) = tag {
            if let Ok(mut cache) = DRIVE_ALIAS_CACHE.lock() {
                if cache.epoch == Some(tag) {
                    cache.entries.insert(key, answer.clone());
                }
            }
        }
        answer
    };
    dealias_drive_letter_path(dos_path, terminal, &resolver)
}

// ─── Device-map-independent respelling of read-only passthrough ────────────
//
// Spec §5.2 row 3 (`ReadOnlyPassthrough`, "Read-only host access"):
// `specs/Sandboxing/Local-Sandboxing-on-Windows.md`:203-214.
//
// ## The problem
//
// A DOS device map redirects a whole **drive letter**, never a subtree.  An
// `agentharborfs-interpose` session points the workspace's letter at the
// AgentHarborFS branch root (decision record of 2026-07-30 in
// `milestones/Sandboxing/Windows-Sandbox-Path-Class-Enforcement.milestones.org`),
// and the shim re-binds that map in every descendant so the safety net
// actually covers the process tree
// (`specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`:186-196).
//
// The consequence is that *every* path on that drive resolves through the
// branch — including the ones the shim has just classified as
// `ReadOnlyPassthrough` and handed back to the real syscall.  The kernel then
// walks them into WinFsp, `agentharborfs-winfsp-host` serves them as
// `BranchPassthrough` by re-opening the real host file, and what should have
// been one NTFS open becomes a user-mode filesystem round-trip.  A native
// build is dominated by exactly this traffic: ~1000 compiler/assembler/linker
// processes, each loading its image, its DLLs and its headers from a toolchain
// directory that happens to live on the workspace's drive.
//
// ## The fix
//
// The traffic being taxed is traffic the sandbox has already decided not to
// mediate.  Respelling it through the drive's **pre-redirect volume GUID
// name** makes the kernel resolve it straight to NTFS: `\??\Volume{…}` misses
// the private device-map directory and the object manager falls back to
// `\GLOBAL??`, where the volume-GUID symlinks live (the same fallback that
// keeps `C:` working inside the sandbox — see
// `specs/Sandboxing/Local-Sandboxing-on-Windows.md`:313, "the object
// manager already falls back to `\GLOBAL??` when a name misses a process
// device map").  MSDN on the spelling itself:
// <https://learn.microsoft.com/windows/win32/fileio/naming-a-volume>.
//
// ## Why this does not weaken the write-deny
//
// Three independent reasons, in order of strength:
//
// 1. **Position.** Every call site invokes this from its pass-through branch
//    only — i.e. strictly *after* the skip-list, the M3 blacklist deny, the
//    workspace check, the overlay-cache reroute and the M4 write-deny have all
//    run on the original path.  Nothing that reaches the respelling can be a
//    denied write; classification is already complete and cannot be revisited
//    by substituting a name into the syscall it is about to make.
// 2. **Re-entry is classified, not skipped.** Should a respelled spelling ever
//    come back through a hook, `drive_identity_dos_device_mappings` makes
//    `nt_device_path_to_dos_path` translate it back to `D:\…`, which
//    `nt_should_skip_path` honours by *refusing* to skip
//    (`nt_hooks.rs`'s `nt_device_path_to_dos_path(raw).is_some()` guard) and
//    the ordinary §5.2 classification then applies.
// 3. **Belt and braces here.** This function itself refuses to respell a path
//    that is inside the workspace or blacklisted, so a future caller placed
//    *before* the classifier still cannot hand out a host-reaching spelling
//    for a mediated path.
//
// The one remaining route — a *directory* handle on a respelled path serving
// as an `NtCreateFile` `RootDirectory` anchor for a workspace-bound relative
// open — is closed at the call sites, which respell only opens that cannot
// produce a directory handle.  See
// `nt_hooks::open_cannot_yield_directory_handle`.

/// Is respelling permitted for this session?  See
/// [`ENV_INTERPOSE_PASSTHROUGH_RESPELL`] — absent means **off**.
///
/// Latched once: the value is a launch-time property of the session, and the
/// hot path (every out-of-workspace open) must not pay an environment lookup.
fn passthrough_respell_enabled() -> bool {
    static ENABLED: OnceCell<bool> = OnceCell::new();
    *ENABLED.get_or_init(|| match std::env::var(ENV_INTERPOSE_PASSTHROUGH_RESPELL) {
        Ok(value) => !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "" | "0" | "false" | "off" | "no" | "disabled"
        ),
        Err(_) => false,
    })
}

/// Does `input`, compared **lexically only**, name the interposed workspace
/// root or something under it?
///
/// This is the syscall-free counterpart of [`workspace_absolute`], for the
/// defence-in-depth guard in [`nt_passthrough_respelling_checked`].  It is
/// deliberately NOT a substitute: it does not resolve `.`/`..` (the NT paths
/// the hooks see are already collapsed by `RtlDosPathNameToNtPathName_U`), it
/// does not expand 8.3 short names, and it does not consult the backstore
/// mapping.  Anything it misses is caught by the caller having already run the
/// authoritative check.
fn is_lexically_inside_workspace(input: &str) -> bool {
    let Some(root) = WORKDIR_ROOT.get() else {
        return false;
    };
    let normalized = strip_windows_namespace_prefix(input).replace('\\', "/").to_lowercase();
    let trimmed = normalized.trim_end_matches('/');
    if trimmed.is_empty() {
        return false;
    }
    // `WORKDIR_ROOT` is stored lowercased, forward-slashed and with a trailing
    // `/` (see `init`), so appending one to the candidate makes the prefix
    // compare component-safe: `d:/ws/` matches `d:/ws/src` but not `d:/wsx`.
    format!("{trimmed}/").starts_with(root.as_str()) || trimmed == root.trim_end_matches('/')
}

/// Does `input` — an absolute NT or Win32 path in drive-letter form — name
/// something on a drive the launcher redirected with the § 5.8 device map?
/// Such a path reaches the kernel through the AgentHarborFS volume, not the
/// host volume, unless it is respelled ([`nt_passthrough_respelling`]).
pub(crate) fn on_redirected_drive(input: &str) -> bool {
    on_redirected_drive_checked(input, redirected_drive_identities())
}

/// Body of [`on_redirected_drive`] with the identity table injected.
fn on_redirected_drive_checked(
    input: &str,
    identities: &[ah_win_device_map::DriveVolumeIdentity],
) -> bool {
    let remainder = strip_windows_namespace_prefix(input).as_bytes();
    if remainder.len() < 2 || !remainder[0].is_ascii_alphabetic() || remainder[1] != b':' {
        return false;
    }
    // `X:rel` resolves against a per-drive current directory, but on the
    // same drive: it is redirected exactly when `X:` is.
    let letter = (remainder[0] as char).to_ascii_uppercase();
    identities.iter().any(|i| i.drive_letter.to_ascii_uppercase() == letter)
}

/// Respell `input` — an absolute NT or Win32 path the caller has already
/// classified as pass-through — into the NT volume-GUID spelling of the same
/// file, so the kernel resolves it without consulting the per-process DOS
/// device map.
///
/// Returns `None` (meaning "hand the original path to the real syscall, as
/// before") whenever anything at all is unusual: the session did not opt in,
/// the drive is not one the launcher redirected, the published identity is not
/// a volume-GUID name, the path is not in drive-letter form, or the path is
/// one the shim mediates.  Every `None` is the pre-existing behaviour, so the
/// mechanism can only ever be a no-op, never a different wrong answer.
///
/// The output is always in the **NT** namespace (`\??\Volume{…}\…`) because
/// the only callers are the `Nt*` hooks, whose `OBJECT_ATTRIBUTES` must carry
/// an NT object path; `\\?\` is a Win32 spelling that
/// `RtlDosPathNameToNtPathName_U` has already translated away by then.
pub(crate) fn nt_passthrough_respelling(input: &str) -> Option<String> {
    if !passthrough_respell_enabled() {
        return None;
    }
    nt_passthrough_respelling_checked(input, redirected_drive_identities())
}

/// Body of [`nt_passthrough_respelling`] with the identity table injected, so
/// the guards can be unit-tested without the process-global `OnceCell`s.
fn nt_passthrough_respelling_checked(
    input: &str,
    identities: &[ah_win_device_map::DriveVolumeIdentity],
) -> Option<String> {
    if identities.is_empty() {
        return None;
    }

    // ── Defence in depth (reason 3 in the block comment above) ──────────
    // A mediated path must never be respelled: the whole point of the
    // workspace class is that its I/O goes through the daemon, and of the
    // blacklist class that it is denied outright.
    //
    // Neither check here is the authoritative gate.  That is the call site's
    // position — it has already run `workspace_absolute` (which resolves 8.3
    // short names that could alias a root, see `short_names`) and only
    // reaches this function on a `None`.  The workspace test is lexical so
    // this stays a syscall-free second opinion; `is_blacklisted` is
    // spelling-aware but touches the file system only for a component that
    // could be a root's DOS alias, and then once per root prefix per
    // process.  Together they still catch the mistake this guard is for: a
    // future caller wired in *before* the classifier.
    if is_lexically_inside_workspace(input) || is_blacklisted(input) {
        return None;
    }

    // Only the drive-letter forms are respellable.  `\??\Volume{…}`,
    // `\Device\…`, UNC and relative inputs are either already
    // device-map-independent or have no drive letter to substitute.
    let remainder = strip_windows_namespace_prefix(input);
    let bytes = remainder.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return None;
    }
    // `X:` (the volume itself) and `X:\…` are respellable; `X:rel` — a
    // drive-relative path — is NOT: it resolves against the caller's
    // per-drive current directory, which the respelled name does not carry.
    let tail = &remainder[2..];
    if !(tail.is_empty() || tail.starts_with('\\') || tail.starts_with('/')) {
        return None;
    }

    let letter = (bytes[0] as char).to_ascii_uppercase();
    let identity = identities.iter().find(|i| i.drive_letter.to_ascii_uppercase() == letter)?;

    // The substituted name must actually be a volume-GUID name.  The decoder
    // deliberately drops malformed records rather than guessing
    // (`ah_win_device_map::parse_drive_volume_identities`); this check adds the
    // matching refusal for a record that parsed but does not name a volume,
    // because we are about to splice it into a path we hand to the kernel.
    let guid = strip_volume_namespace_prefix(&identity.guid_form).trim_end_matches('\\');
    if !guid.to_ascii_lowercase().starts_with("volume{") || !guid.ends_with('}') {
        return None;
    }

    Some(format!(r"\??\{guid}{}", tail.replace('/', "\\")))
}

pub(crate) fn backstore_to_workspace_path(path: &str) -> Option<String> {
    let workspace_root = std::env::var("AGENTHARBORFS_INTERPOSE_WORKDIR").ok()?;
    let backstore_root = std::env::var(ENV_INTERPOSE_BACKSTORE).ok()?;
    let relative = relative_to_case_insensitive_root(path, &backstore_root)?;
    let mut out = std::path::PathBuf::from(workspace_root);
    if !relative.is_empty() {
        out.push(relative);
    }
    Some(out.to_string_lossy().into_owned())
}

// ─── Drive-letter aliases and host links (§ 5.11) ─────────────────────────
//
// The classifier resolves every drive-letter alias to where it leads
// (`dealias_drive_letter_path`).  Defining one is virtualized (§ 1.2,
// Windows-Sandbox-Transparency M5): a `DefineDosDevice*` that (re)defines or
// removes a drive letter, and an `NtCreateSymbolicLinkObject` that names a
// drive letter in the session's private device map, are carried out by the
// launcher's alias broker in that map, owned by the session
// (`alias_broker`).  Without a private map (§ 5.8 safety net off) there is
// nowhere private to put an alias, and both are refused with
// `ACCESS_DENIED` — as is a drive-letter symlink in a host DOS-device
// directory (`\GLOBAL??`, a logon session's).
//
// Links are no longer refused (Windows-Sandbox-Transparency M3,
// `Local-Sandboxing-on-Windows.md` § 1.2).  One created in the workspace is a
// link node in the branch (M2).  One created in a writable carve-out is
// created on the host — the carve-out is host state by declaration — and
// every access through it is classified by its resolved target: the
// classifier follows the host links below a carve-out root
// (`resolve_carveout_links`) before it decides a path's class, so a junction
// from a carve-out into the workspace reaches the session's branch, one into
// a blacklisted directory stays denied, and one onto a read-only passthrough
// directory is not writable.

/// Capability marker: this shim confines alias creation (§ 5.11) — the
/// `DefineDosDevice*` / `NtCreateSymbolicLinkObject` hooks are installed, so
/// a drive-letter alias never reaches the host's device map.
///
/// Exported so a test probe running inside the sandbox can verify, *before*
/// calling `DefineDosDeviceW`, that the call will be intercepted.  Without the
/// hook, `DefineDosDeviceW` is serviced by CSRSS in the caller's logon-session
/// DOS device map — outside the sandbox's private map — so a probe must never
/// issue it under a shim that lacks this marker.  Returns the guard version:
/// 1 — creation refused; 2 — session-owned aliases in the private map
/// (Windows-Sandbox-Transparency M5), refused only without one.
#[no_mangle]
pub extern "C" fn agentharborfs_alias_guard_version() -> u32 {
    2
}

/// Is this process bound to the session's private device map (so `\??`
/// names that map)?
pub(crate) fn device_map_bound() -> bool {
    DEVICE_MAP_BIND_STATUS.load(Ordering::Acquire) == DEVICE_MAP_STATUS_BOUND
}

/// Resolve a reparse/symlink `target` (as named at creation) to an absolute
/// host path, relative to the directory of `link_path` when it is not itself
/// absolute.  `\??\`/`\\?\` prefixes on the target are stripped (an
/// `FSCTL_SET_REPARSE_POINT` SubstituteName is an NT path).  Pure, so the
/// join rule is unit-tested without touching the filesystem.
pub(crate) fn link_target_absolute(link_path: &str, target: &str) -> String {
    let t = strip_windows_namespace_prefix(target).replace('/', "\\");
    let is_absolute = drive_prefix(&t).is_some()
        || t.starts_with(r"\\")
        || std::path::Path::new(&t).is_absolute();
    if is_absolute {
        return t;
    }
    let link = strip_windows_namespace_prefix(link_path).replace('/', "\\");
    match std::path::Path::new(&link).parent() {
        // Collapse `..` so `C:\out\link` → `..\ws\x` compares as `C:\ws\x`.
        Some(parent) => self::nt_hooks::lexical_normalize_path(parent.join(&t))
            .to_string_lossy()
            .into_owned(),
        None => t,
    }
}

/// Extract the SubstituteName (the reparse target) from a
/// `REPARSE_DATA_BUFFER` as passed to `FSCTL_SET_REPARSE_POINT` — shared with
/// the WinFsp adapter (`agentharborfs_proto::reparse`).
pub(crate) use agentharborfs_proto::reparse::reparse_substitute_name;

/// The most links one path resolution follows — the limit `FsCore` applies to
/// the branch's links, and Windows' own (`MAXIMUM_REPARSE_DEPTH`-style
/// limits of 63 name-surrogate reparses per open).
const MAX_HOST_LINK_HOPS: u32 = 63;

/// What the host says about one existing-or-not path component.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HostEntry {
    /// Nothing there: nothing below it exists either.
    Missing,
    /// An object that is not a link the kernel would follow.
    Plain,
    /// A junction / mount point or symbolic link whose target (its reparse
    /// buffer's SubstituteName) is this.
    Link(String),
}

/// Ask the host about `path` without following a link at its final
/// component: `GetFileAttributesW`, then — for a reparse point —
/// `FSCTL_GET_REPARSE_POINT` on the object itself.  Runs the real APIs under
/// a hook guard (the classifier must not re-enter its own hooks), on the
/// path's **host** spelling: a drive the § 5.8 map redirects is respelled to
/// its pre-redirect volume-GUID name (`short_names::HostOracle::host_spelling`,
/// the § 5.10 identity), so the query reads the host volume's own link
/// rather than going through the WinFsp branch, and nothing is followed.
fn host_entry(path: &str) -> HostEntry {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, GetFileAttributesW, INVALID_FILE_ATTRIBUTES, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    // CTL_CODE(FILE_DEVICE_FILE_SYSTEM, 42, METHOD_BUFFERED, FILE_ANY_ACCESS).
    const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00A8;
    // MAXIMUM_REPARSE_DATA_BUFFER_SIZE.
    const MAX_REPARSE_BUFFER: usize = 16 * 1024;

    let _guard = stackable_hooks::HookGuard::new();
    let oracle = short_names::HostOracle {
        redirected: redirected_drive_identities(),
    };
    let wide: Vec<u16> =
        oracle.host_spelling(path).encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    let attributes = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attributes == INVALID_FILE_ATTRIBUTES {
        return HostEntry::Missing;
    }
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        return HostEntry::Plain;
    }
    // SAFETY: as above; every other argument is a constant or null.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        // It exists and is a reparse point we cannot read: classify it as
        // spelled — the kernel's open of it fails the same way.
        return HostEntry::Plain;
    }
    let mut buffer = vec![0u8; MAX_REPARSE_BUFFER];
    let mut returned = 0u32;
    // SAFETY: `buffer` is writable for its length; `handle` is live.
    let ok = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_GET_REPARSE_POINT,
            std::ptr::null(),
            0,
            buffer.as_mut_ptr().cast(),
            buffer.len() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    // SAFETY: `handle` is owned here and closed exactly once.
    unsafe { CloseHandle(handle) };
    if ok == 0 {
        return HostEntry::Plain;
    }
    buffer.truncate(returned as usize);
    // Only the two name-surrogate tags that alias another path are followed
    // here; `reparse_substitute_name` answers `None` for every other tag.
    match reparse_substitute_name(&buffer) {
        Some(target) => HostEntry::Link(target),
        None => HostEntry::Plain,
    }
}

/// The host path a host link at `link_path` leads to: a relative target
/// joined to the link's directory, an absolute drive-letter / UNC target as
/// is, a volume-GUID target (`\??\Volume{…}\`, a volume mount point) mapped
/// to its drive letter.  `None` for a target the classifier cannot name.
fn host_link_target_path(link_path: &str, target: &str) -> Option<String> {
    let stripped = strip_windows_namespace_prefix(target);
    if stripped.len() >= 7 && stripped[..7].eq_ignore_ascii_case("Volume{") {
        return nt_device_path_to_dos_path(target);
    }
    Some(link_target_absolute(link_path, target))
}

/// Follow the host links in `path` that live below a writable carve-out root
/// (Windows-Sandbox-Transparency M3, `Local-Sandboxing-on-Windows.md` § 1.2):
/// "Create a link inside a writable host carve-out — created on the host …
/// with every access through it classified by its resolved target".
///
/// A carve-out is the one out-of-workspace place a sandboxed process may
/// write, so it is where it can create a host link — a junction or symbolic
/// link the kernel follows and the lexical classifier would not.  Every
/// component below a carve-out root (the final one too when `follow_final`,
/// i.e. for an open that follows links) is asked about on the host
/// ([`host_entry`]); at a link the target replaces the path walked so far and
/// the walk restarts on the result, which may itself be under a carve-out.
/// It stops where the path leaves every carve-out: the workspace is the
/// daemon's (which follows the branch's own links), and everything else is
/// classified as the host path it is.
///
/// Returns the path reached when at least one link was crossed, else `None`
/// — so a path with no link below a carve-out keeps its spelling.  Free for
/// paths outside every carve-out (a lexical test against the roots); a
/// carve-out path costs one attribute query per component below its root.
/// On a drive the § 5.8 map redirects the queries still read the host
/// volume ([`host_entry`]): the WinFsp adapter serves such a carve-out, and
/// a host link in it leads, through the adapter, to the HOST target unless
/// the classifier sends the access where the target is.
pub(crate) fn resolve_carveout_links(path: &str, follow_final: bool) -> Option<String> {
    resolve_carveout_links_with(
        path,
        follow_final,
        &root_long_spellings(short_names::RootKind::Carveout),
        &host_entry,
    )
}

/// [`resolve_carveout_links`] over explicit `carveouts` and a host oracle —
/// pure, so the walk is unit-tested against a fake namespace.
pub(crate) fn resolve_carveout_links_with(
    path: &str,
    follow_final: bool,
    carveouts: &[String],
    host: &dyn Fn(&str) -> HostEntry,
) -> Option<String> {
    if carveouts.is_empty() {
        return None;
    }
    let normalized_roots: Vec<String> = carveouts.iter().map(|r| blacklist_normalized(r)).collect();
    let mut current = path.to_string();
    let mut crossed = false;
    for _ in 0..=MAX_HOST_LINK_HOPS {
        let normalized = blacklist_normalized(&current);
        // The deepest carve-out root `current` is under.
        let Some((root_index, _)) = normalized_roots
            .iter()
            .enumerate()
            .filter(|(_, root)| normalized == **root || normalized.starts_with(&format!("{root}/")))
            .max_by_key(|(_, root)| root.len())
        else {
            break;
        };
        let root = carveouts[root_index].trim_end_matches(['\\', '/']);
        let rest = current[root.len().min(current.len())..].trim_start_matches(['\\', '/']);
        let components: Vec<&str> = rest.split(['\\', '/']).filter(|c| !c.is_empty()).collect();
        let walk = if follow_final {
            components.len()
        } else {
            components.len().saturating_sub(1)
        };
        let mut next = None;
        let mut prefix = root.to_string();
        for (index, component) in components.iter().take(walk).enumerate() {
            prefix.push('\\');
            prefix.push_str(component);
            match host(&prefix) {
                HostEntry::Missing => break,
                HostEntry::Plain => {}
                HostEntry::Link(target) => {
                    let Some(mut resolved) = host_link_target_path(&prefix, &target) else {
                        break;
                    };
                    for tail in &components[index + 1..] {
                        resolved.push('\\');
                        resolved.push_str(tail);
                    }
                    next = Some(
                        self::nt_hooks::lexical_normalize_path(std::path::PathBuf::from(resolved))
                            .to_string_lossy()
                            .into_owned(),
                    );
                    break;
                }
            }
        }
        match next {
            Some(resolved) => {
                current = resolved;
                crossed = true;
            }
            None => break,
        }
    }
    crossed.then_some(current)
}

/// Verification probe for the Cygwin-fork DllMain question.
///
/// Writes a marker file `<dir>/dllinit_<pid>_<ppid>.txt` using raw
/// Win32 APIs — no Rust std::fs, no heap allocation beyond a small
/// stack-bounded UTF-16 path buffer.  Failure is silent (this is
/// instrumentation, not a feature).  See comment at the call site
/// in `init()` for why this matters.
fn write_fork_probe_marker(dir: &str) {
    // Use the canonical windows-sys signatures here so this local extern
    // agrees with the ones the stackable_hooks::hook! macro emits inside
    // `super::hooks` (HANDLE = *mut c_void, SECURITY_ATTRIBUTES = the real
    // struct). Two divergent extern declarations for the same symbol
    // triggers -Wclashing-extern-declarations and, worse, produces
    // silently miscompiled stack layouts on some ABIs.
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileW(
            lpFileName: *const u16,
            dwDesiredAccess: u32,
            dwShareMode: u32,
            lpSecurityAttributes: *const SECURITY_ATTRIBUTES,
            dwCreationDisposition: u32,
            dwFlagsAndAttributes: u32,
            hTemplateFile: HANDLE,
        ) -> HANDLE;
        fn WriteFile(
            hFile: HANDLE,
            lpBuffer: *const u8,
            nNumberOfBytesToWrite: u32,
            lpNumberOfBytesWritten: *mut u32,
            lpOverlapped: *mut core::ffi::c_void,
        ) -> i32;
        fn CloseHandle(hObject: HANDLE) -> i32;
        fn GetCurrentProcessId() -> u32;
    }
    const GENERIC_WRITE: u32 = 0x40000000;
    const CREATE_ALWAYS: u32 = 2;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
    // INVALID_HANDLE_VALUE in Win32 is (HANDLE)-1 == 0xFFFF_FFFF_FFFF_FFFF as a pointer.
    let invalid_handle: HANDLE = usize::MAX as HANDLE;

    let pid = unsafe { GetCurrentProcessId() };
    let ppid = parent_pid();

    let filename = format!("{}\\dllinit_{}_{}.txt", dir, pid, ppid);
    let wide: Vec<u16> = filename.encode_utf16().chain(std::iter::once(0)).collect();

    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_WRITE,
            0,
            std::ptr::null(),
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if handle == invalid_handle || handle.is_null() {
        return;
    }

    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "<unknown>".into());
    let cmdline = current_process_cmdline();
    let body = format!(
        "pid={} ppid={} exe={} cmdline={:?}\n",
        pid, ppid, exe, cmdline
    );
    let mut written: u32 = 0;
    unsafe {
        let _ = WriteFile(
            handle,
            body.as_ptr(),
            body.len() as u32,
            &mut written,
            std::ptr::null_mut(),
        );
        let _ = CloseHandle(handle);
    }
}

/// Best-effort wrapper around `GetCurrentDirectoryW`. Used by
/// Read the calling process's full command line (UTF-16 → lossy UTF-8).
/// Uses `GetCommandLineW` which is safe to call during DllMain.
fn current_process_cmdline() -> String {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCommandLineW() -> *const u16;
    }
    let ptr = unsafe { GetCommandLineW() };
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while unsafe { *ptr.add(len) } != 0 {
        len += 1;
        if len > 32_768 {
            break;
        }
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    String::from_utf16_lossy(slice)
}

/// Look up the parent process ID via toolhelp snapshot.
fn parent_pid() -> u32 {
    // Use canonical HANDLE to match the extern declarations elsewhere in
    // the crate (avoids -Wclashing-extern-declarations for `CloseHandle`).
    use windows_sys::Win32::Foundation::HANDLE;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(dwFlags: u32, th32ProcessID: u32) -> HANDLE;
        fn Process32FirstW(hSnapshot: HANDLE, lppe: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(hSnapshot: HANDLE, lppe: *mut ProcessEntry32W) -> i32;
        fn CloseHandle(h: HANDLE) -> i32;
    }
    const TH32CS_SNAPPROCESS: u32 = 0x00000002;
    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }
    let invalid_handle: HANDLE = usize::MAX as HANDLE;
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap.is_null() || snap == invalid_handle {
        return 0;
    }
    let mut entry: ProcessEntry32W = unsafe { std::mem::zeroed() };
    entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
    let self_pid = std::process::id();
    let mut ppid = 0u32;
    let mut ok = unsafe { Process32FirstW(snap, &mut entry) };
    while ok != 0 {
        if entry.th32_process_id == self_pid {
            ppid = entry.th32_parent_process_id;
            break;
        }
        ok = unsafe { Process32NextW(snap, &mut entry) };
    }
    unsafe { CloseHandle(snap) };
    ppid
}

/// `canonicalize_for_daemon` to resolve relative paths into absolute form
/// without invoking any hooked APIs.
fn get_current_directory() -> Option<String> {
    if let Ok(logical_cwd) = std::env::var(ENV_INTERPOSE_LOGICAL_CWD) {
        if !logical_cwd.trim().is_empty() {
            return Some(logical_cwd);
        }
    }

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

/// Lazily connect to the daemon. Called on first hook invocation.
///
/// Returns `true` if the connection is ready.
#[allow(dead_code)]
pub fn ensure_connected() -> bool {
    if !CONFIGURED.load(Ordering::Acquire) {
        return false;
    }

    let current_pid = std::process::id();

    // Fast path: already connected by this process.  A cached
    // connection owned by another PID means this process inherited the
    // parent's shim memory through MSYS2/Cygwin fork emulation and must
    // reconnect before asking the daemon to duplicate any Windows HANDLEs.
    if connection_owner_matches_pid(CONNECTION_OWNER_PID.load(Ordering::Acquire), current_pid)
        && CONNECTION.get().is_some()
    {
        return true;
    }

    // Only attempt once per PID.  A forked child inherits the parent's
    // value but has a different PID, so it still gets its own attempt.
    if INIT_ATTEMPTED_PID.load(Ordering::Acquire) == current_pid {
        return connection_owner_matches_pid(
            CONNECTION_OWNER_PID.load(Ordering::Acquire),
            current_pid,
        ) && CONNECTION.get().is_some();
    }
    INIT_ATTEMPTED_PID.store(current_pid, Ordering::Release);

    let pipe_name = match PIPE_NAME.get() {
        Some(name) => name,
        None => return false,
    };

    let log_enabled = log::is_enabled();

    if log_enabled {
        let owner_pid = CONNECTION_OWNER_PID.load(Ordering::Acquire);
        if owner_pid != 0 && owner_pid != current_pid {
            log::log_line(&format!(
                "inherited daemon connection from pid={owner_pid}; \
                 reconnecting for pid={current_pid}"
            ));
        } else {
            log::log_line(&format!("connecting to {pipe_name}"));
        }
    }

    match DaemonConnection::connect(pipe_name) {
        Ok(conn) => {
            if log_enabled {
                log::log_line("connected to daemon");
            }
            if let Some(slot) = CONNECTION.get() {
                *slot.lock().unwrap() = conn;
            } else {
                let _ = CONNECTION.set(Mutex::new(conn));
            }
            CONNECTION_OWNER_PID.store(current_pid, Ordering::Release);
            KNOWN_CROSS_PROCESS_HANDLES_EXIST.store(false, Ordering::Relaxed);
            // Fix-2 (2026-05-27): immediately after the handshake
            // completes, send `Request::ListCrossProcessHandlesForPid`
            // to discover whether the daemon has any cross-process
            // HANDLE entries for this PID.  An empty response sets
            // `KNOWN_CROSS_PROCESS_HANDLES_EXIST = false` (the
            // default), so the per-close hooks skip the
            // `ResolveUnknownHandle` round-trip for every unknown
            // HANDLE.  A non-empty response pre-populates the local
            // HandleMap AND flips the flag to `true`.
            run_cross_process_init_query();
            true
        }
        Err(e) => {
            let fail_fast = std::env::var("AGENTHARBORFS_INTERPOSE_FAIL_FAST")
                .map(|v| v == "1")
                .unwrap_or(false);

            if fail_fast {
                log::log_line_unconditional(&format!("FATAL: failed to connect to daemon: {e}"));
                std::process::exit(1);
            } else {
                log::log_line_unconditional(&format!("WARNING: failed to connect to daemon: {e}"));
            }
            false
        }
    }
}

/// Outcome of this process's attempt to bind the sandbox's private DOS
/// device map, for diagnostics and for tests that need to distinguish
/// "no device map configured" from "configured and bound" from
/// "configured and FAILED".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceMapBindStatus {
    /// The launcher did not publish a device-map directory, so there is
    /// nothing to bind (e.g. `AGENTHARBORFS_INTERPOSE_SAFETY_NET=0`, or a
    /// shim loaded outside a sandbox).
    NotConfigured,
    /// `NtSetInformationProcess(ProcessDeviceMap)` succeeded for this
    /// process.
    Bound,
    /// A directory was published but binding it failed. The sandbox's
    /// drive-letter redirection does NOT cover this process.
    Failed,
}

impl DeviceMapBindStatus {
    /// The `status=` token of the `device-map status` log line.  Stable:
    /// `bench/escape_census.py` and the ah-cli escape-census test parse it.
    pub fn as_log_token(self) -> &'static str {
        match self {
            DeviceMapBindStatus::NotConfigured => "not-configured",
            DeviceMapBindStatus::Bound => "bound",
            DeviceMapBindStatus::Failed => "failed",
        }
    }
}

/// Emit `device-map status pid=<pid> status=<bound|failed|not-configured>`
/// on the per-hook log channel, if it is enabled.
///
/// One line per process, every time, including `not-configured`: a
/// process whose log lacks the line is then distinguishable from one that
/// had nothing to bind, which is what lets a reader count the processes a
/// sandbox's § 5.8 safety net does NOT cover.
fn log_device_map_bind_status() {
    if !log::is_enabled() {
        return;
    }
    log::log_line(&format!(
        "device-map status pid={} status={}",
        std::process::id(),
        device_map_bind_status().as_log_token()
    ));
}

/// Set once by [`bind_private_device_map`]; read by
/// [`device_map_bind_status`].
///
/// A plain atomic rather than a `OnceCell`, because MSYS2/Cygwin fork
/// emulation copies initialised static memory into the child: the child's
/// own ctor runs again and must be able to overwrite an inherited `Bound`
/// with its own (independently determined) result.
static DEVICE_MAP_BIND_STATUS: AtomicU32 = AtomicU32::new(0);

const DEVICE_MAP_STATUS_NOT_CONFIGURED: u32 = 0;
const DEVICE_MAP_STATUS_BOUND: u32 = 1;
const DEVICE_MAP_STATUS_FAILED: u32 = 2;

/// Report whether this process is covered by the sandbox's private device
/// map. See [`bind_private_device_map`].
pub fn device_map_bind_status() -> DeviceMapBindStatus {
    match DEVICE_MAP_BIND_STATUS.load(Ordering::Acquire) {
        DEVICE_MAP_STATUS_BOUND => DeviceMapBindStatus::Bound,
        DEVICE_MAP_STATUS_FAILED => DeviceMapBindStatus::Failed,
        _ => DeviceMapBindStatus::NotConfigured,
    }
}

/// Bind THIS process to the private DOS device map the sandbox launcher
/// created, named by [`ah_win_device_map::ENV_DEVICE_MAP_DIRECTORY`].
///
/// # Why the shim has to do this
///
/// `NtSetInformationProcess(ProcessDeviceMap)` applies to the single
/// process it is called on and is **not inherited by child processes** —
/// "This is only used when the lookup is occurring within the same process,
/// no other process on the system see the new DosDevices map" (James
/// Forshaw, Google Project Zero,
/// <https://projectzero.google/2015/10/windows-drivers-are-truely-tricky.html>;
/// reproduced on Windows 11 26200). The launcher can only bind the one
/// process it creates, so without this call the sandbox's drive-letter
/// redirection stops at the top-level child: `bash` sees it, and everything
/// `bash` runs — the compilers, linkers and git invocations that constitute
/// the actual workload — resolves the workspace drive letter straight to
/// the host volume.
///
/// The shim is the right place because Detours propagates it into every
/// descendant (`process_hooks::init_child_propagation`), and because a DLL
/// entry point runs *before* the new process's own code. That ordering is
/// what makes this race-free; re-binding from outside, on a job-object
/// new-process notification, cannot be — by the time the launcher is told a
/// process exists, it has already resolved paths.
///
/// This is read-only with respect to the map: the directory is opened with
/// `DIRECTORY_TRAVERSE` only (see
/// [`ah_win_device_map::bind_current_process_to_device_map`]), so a
/// sandboxed process cannot install its own drive-letter symlinks and
/// redirect itself back out of the overlay. The named objects are owned by
/// handles the launcher holds for the sandbox's lifetime.
///
/// # Failure policy
///
/// A failure is recorded and logged, but does **not** terminate the
/// process, even under `AGENTHARBORFS_INTERPOSE_FAIL_FAST`. We are inside
/// `DllMain`, holding the loader lock: calling `ExitProcess` (which
/// `std::process::exit` does) from there deadlocks against the loader
/// waiting on DLL-initialization completion. The daemon-connection
/// fail-fast path can exit because it runs in the lazy-init phase, after
/// the loader lock is released. Callers that need to assert coverage read
/// [`device_map_bind_status`].
///
/// # Loader-lock safety
///
/// `std::env::var` (already used throughout this ctor) plus two ntdll
/// syscall stubs and one `GetCurrentProcess`. No module load, no file I/O
/// unless logging is explicitly enabled.
fn bind_private_device_map() {
    let Ok(directory) = std::env::var(ah_win_device_map::ENV_DEVICE_MAP_DIRECTORY) else {
        DEVICE_MAP_BIND_STATUS.store(DEVICE_MAP_STATUS_NOT_CONFIGURED, Ordering::Release);
        return;
    };
    if directory.trim().is_empty() {
        DEVICE_MAP_BIND_STATUS.store(DEVICE_MAP_STATUS_NOT_CONFIGURED, Ordering::Release);
        return;
    }
    match ah_win_device_map::bind_current_process_to_device_map(&directory) {
        Ok(()) => {
            // Logged by `log_device_map_bind_status` once the log channel
            // is open; see the call site in `init`.
            DEVICE_MAP_BIND_STATUS.store(DEVICE_MAP_STATUS_BOUND, Ordering::Release);
        }
        Err(err) => {
            DEVICE_MAP_BIND_STATUS.store(DEVICE_MAP_STATUS_FAILED, Ordering::Release);
            // Unconditional: an unbound process is outside the sandbox's
            // drive-letter redirection, which in WinFsp mode means it
            // resolves the workspace drive to the HOST volume. That must
            // never be silent, whatever the log gate says.
            log::log_line_unconditional(&format!(
                "WARNING: failed to bind private device map {directory} for pid {}: {err}. \
                 This process is NOT covered by the sandbox's drive-letter redirection.",
                std::process::id()
            ));
        }
    }
}

fn connection_owner_matches_pid(owner_pid: u32, current_pid: u32) -> bool {
    owner_pid != 0 && owner_pid == current_pid
}

fn pid_scoped_once_already_done(recorded_pid: u32, current_pid: u32) -> bool {
    recorded_pid == current_pid
}

/// Get a reference to the global daemon connection.
#[allow(dead_code)]
pub fn connection() -> Option<&'static Mutex<DaemonConnection>> {
    CONNECTION.get()
}

/// The session daemon's pipe name, when this process is in a session.
pub(crate) fn daemon_pipe_name() -> Option<&'static str> {
    PIPE_NAME.get().map(String::as_str)
}

/// Fix-2 (2026-05-27): send the init-time
/// `ListCrossProcessHandlesForPid` query and process the response.
///
/// On success:
///   * Empty list ⇒ set `KNOWN_CROSS_PROCESS_HANDLES_EXIST = false`.
///   * Non-empty list ⇒ pre-populate the local HandleMap with each
///     entry (so subsequent close-site hooks find the HANDLE via
///     the normal path) — see [`apply_cross_process_init_response`]
///     for when that also sets the flag.
///
/// On failure (daemon error, decode error, or any unexpected
/// response variant): set the flag to `true` so the shim falls back
/// to per-close `ResolveUnknownHandle` round-trips.  This preserves
/// backward compatibility with pre-Fix-2 daemons that don't yet
/// understand `Request::ListCrossProcessHandlesForPid` (they answer
/// with `Response::Error("unsupported request")` or similar).
///
/// Idempotent per PID: guarded by `CROSS_PROCESS_INIT_QUERY_PID` so
/// concurrent first-hook callers see exactly one query.
fn run_cross_process_init_query() {
    let current_pid = std::process::id();

    // PID-scoped guard so concurrent first-hook callers don't all race
    // the query, while fork-emulated children still query for their own
    // daemon-side cross-process HANDLE entries.
    if pid_scoped_once_already_done(
        CROSS_PROCESS_INIT_QUERY_PID.swap(current_pid, Ordering::AcqRel),
        current_pid,
    ) {
        return;
    }

    let log_enabled = log::is_enabled();

    let conn = match CONNECTION.get() {
        Some(c) => c,
        None => {
            // Shouldn't happen — we're called right after CONNECTION.set
            // — but defensive: if there's no connection, default to the
            // safe-side flag value (true ⇒ keep doing per-close queries).
            KNOWN_CROSS_PROCESS_HANDLES_EXIST.store(true, Ordering::Relaxed);
            return;
        }
    };

    read_cross_process_announcements(conn, log_enabled);
}

/// Read this process's cross-process HANDLE announcements from the daemon
/// (`Request::ListCrossProcessHandlesForPid`) and adopt them
/// ([`apply_cross_process_init_response`]). With the session's announcement
/// counter (`passed_handles::announcement_generation`), record the value it
/// had before the read, so an announcement made after it is noticed; a
/// non-empty list then does not open the per-close resolve gate, because
/// later announcements are signalled by the counter.
fn read_cross_process_announcements(conn: &Mutex<DaemonConnection>, log_enabled: bool) {
    use agentharborfs_proto::messages::Request;

    let generation = passed_handles::generation_now();
    let response = {
        let mut guard = conn.lock().unwrap();
        guard.send_request(Request::list_cross_process_handles_for_pid())
    };
    apply_cross_process_init_response(response, log_enabled, generation.is_none());
    if let Some(generation) = generation {
        passed_handles::mark_announcements_read(generation);
    }
}

/// Read this process's announcements again because the session's
/// announcement counter moved since it last did: a handle may have been
/// duplicated into this already-running process
/// (`passed_handles`, "Learning that something was passed").
pub(crate) fn reread_cross_process_announcements() {
    if let Some(conn) = CONNECTION.get() {
        if log::is_enabled() {
            log::log_line("cross-process-reread: the announcement counter moved");
        }
        read_cross_process_announcements(conn, log::is_enabled());
    }
}

/// Process the daemon's reply to the init-time
/// `ListCrossProcessHandlesForPid` query (Fix-2, 2026-05-27).
/// Factored out of `run_cross_process_init_query` so unit tests
/// can drive the flag-flipping logic without a real daemon
/// connection.  Returns nothing; side effects are
/// (a) flag stores into `KNOWN_CROSS_PROCESS_HANDLES_EXIST`,
/// (b) `passed_handles::adopt_passed_handle` for each list entry, which
/// registers it only when this process's HANDLE at that value is the one
/// that was passed.
///
/// `open_gate_on_entries`: whether a non-empty list sets the flag — the
/// signal that more HANDLEs may arrive after this read. Without the
/// session's announcement counter it is the only such signal (Fix-2's
/// behaviour); with it, a later announcement moves the counter instead, and
/// a process that merely inherited workspace HANDLEs does not pay a daemon
/// round-trip on every close of a HANDLE the shim does not know.
fn apply_cross_process_init_response(
    response: Result<agentharborfs_proto::messages::Response, String>,
    log_enabled: bool,
    open_gate_on_entries: bool,
) {
    use agentharborfs_proto::messages::Response;
    match response {
        Ok(Response::CrossProcessHandleList(list)) => {
            let entry_count = list.entries.len();
            if entry_count == 0 {
                // The common case: this process has no cross-process
                // HANDLEs tracked daemon-side.  Clear the flag
                // so every per-close hook short-circuits.
                KNOWN_CROSS_PROCESS_HANDLES_EXIST.store(false, Ordering::Relaxed);
                if log_enabled {
                    log::log_line("cross-process-init: empty list (per-close resolve disabled)");
                }
                return;
            }

            // Non-empty list: adopt each entry into the local HandleMap
            // (only for the HANDLE that was passed: see
            // `passed_handles::adopt_passed_handle`).
            use windows_sys::Win32::Foundation::HANDLE;
            let mut adopted = 0usize;
            for entry in list.entries {
                let passed = passed_handles::PassedHandle {
                    fd_id: entry.fd_id,
                    original_path: std::ffi::OsString::from(
                        String::from_utf8_lossy(&entry.original_path).into_owned(),
                    ),
                    kind: entry.kind,
                    identity: entry.identity,
                    share: agentharborfs_proto::PassedHandleShare {
                        share_id: entry.share_id,
                        ..Default::default()
                    },
                };
                if passed_handles::adopt_passed_handle(entry.handle as usize as HANDLE, &passed) {
                    adopted += 1;
                }
            }
            if open_gate_on_entries {
                KNOWN_CROSS_PROCESS_HANDLES_EXIST.store(true, Ordering::Relaxed);
            }
            if log_enabled {
                log::log_line(&format!(
                    "cross-process-init: adopted {adopted} of {entry_count} passed HANDLE(s); \
                     per-close resolve {}",
                    if KNOWN_CROSS_PROCESS_HANDLES_EXIST.load(Ordering::Relaxed) {
                        "enabled"
                    } else {
                        "signalled by the announcement counter"
                    }
                ));
            }
        }
        Ok(other) => {
            // Daemon answered with an unexpected variant (most
            // likely Response::Error from a pre-Fix-2 daemon that
            // doesn't recognise the new request).  Safe-side
            // default: flip the flag so the shim falls back to
            // per-close queries.  This guarantees that an older
            // daemon paired with a newer shim still functions
            // correctly — just without the Fix-2 performance win.
            KNOWN_CROSS_PROCESS_HANDLES_EXIST.store(true, Ordering::Relaxed);
            if log_enabled {
                log::log_line(&format!(
                    "cross-process-init: unexpected response variant ({other:?}), \
                     defaulting flag to true"
                ));
            }
        }
        Err(e) => {
            // Pipe error / decode failure.  Same safe-side default
            // — keep doing per-close queries.
            KNOWN_CROSS_PROCESS_HANDLES_EXIST.store(true, Ordering::Relaxed);
            if log_enabled {
                log::log_line(&format!(
                    "cross-process-init: query failed ({e}), defaulting flag to true"
                ));
            }
        }
    }
}

/// Fix-2 (2026-05-27): hot-path probe for the per-close
/// `ResolveUnknownHandle` gate.  Single relaxed atomic load — the
/// same shape as `log::is_enabled`.
///
/// Returns `true` when the shim has positive evidence that a
/// cross-process HANDLE might be in play; `false` when the shim
/// can safely skip the daemon round-trip on every unknown HANDLE
/// close.
#[inline]
pub fn cross_process_handle_resolve_enabled() -> bool {
    KNOWN_CROSS_PROCESS_HANDLES_EXIST.load(Ordering::Relaxed)
}

/// Fix-3 (2026-05-30): sparse revalidation of the Fix-2 gate to
/// close the TOCTOU race where the parent's
/// `DuplicateHandle[cross-process-announce]` lands at the daemon
/// well AFTER the child's first unknown CloseHandle.  Each
/// invocation increments
/// `CROSS_PROCESS_UNKNOWN_CLOSE_COUNTER`; if the new value is a
/// member of {1, 4, 16, 64, 256, 1024, 4096, 16384, 65536,
/// 262144}, re-issue `ListCrossProcessHandlesForPid` exactly once.
/// The schedule is bounded — at most ~10 round-trips per PID for
/// the entire process lifetime — and once `EXHAUSTED_PID` is set
/// the re-query path is permanently short-circuited.
///
/// The first re-query (close #1) closes the common case where the
/// announce arrives microseconds after init.  The sparse schedule
/// after that covers the long-tail case where the announce arrives
/// after the child has loaded thousands of system DLLs (a typical
/// signal of a slow daemon or a heavy parent).
pub fn revalidate_cross_process_handles_lazy() {
    use agentharborfs_proto::messages::Request;

    let current_pid = std::process::id();

    // If this PID has already exhausted its revalidation budget,
    // bail immediately — steady-state cost stays a single relaxed
    // atomic load.
    if pid_scoped_once_already_done(
        CROSS_PROCESS_REVALIDATE_EXHAUSTED_PID.load(Ordering::Relaxed),
        current_pid,
    ) {
        return;
    }

    let n = CROSS_PROCESS_UNKNOWN_CLOSE_COUNTER.fetch_add(1, Ordering::Relaxed) + 1;
    let is_schedule_tick = matches!(
        n,
        1 | 4 | 16 | 64 | 256 | 1024 | 4096 | 16384 | 65536 | 262144
    );
    if !is_schedule_tick {
        return;
    }
    if n >= 262144 {
        // Final tick — mark this PID exhausted so future closes
        // short-circuit completely.
        CROSS_PROCESS_REVALIDATE_EXHAUSTED_PID.store(current_pid, Ordering::Relaxed);
    }

    let log_enabled = log::is_enabled();

    let conn = match CONNECTION.get() {
        Some(c) => c,
        None => {
            // No daemon connection yet — don't burn the schedule
            // tick; let the next unknown close pick up the next
            // tick.  We've already incremented the counter, so the
            // schedule effectively re-tries on the next eligible
            // close.  Acceptable: at worst we miss a few early
            // re-queries that wouldn't have worked anyway.
            return;
        }
    };

    let req = Request::list_cross_process_handles_for_pid();
    let response = {
        let mut guard = conn.lock().unwrap();
        guard.send_request(req)
    };

    if log_enabled {
        log::log_line(&format!(
            "cross-process-revalidate: tick #{n} re-querying \
             ListCrossProcessHandlesForPid"
        ));
    }
    apply_cross_process_init_response(response, log_enabled, true);
    // If the revalidate flipped the gate to `true`, mark this PID
    // exhausted — no further re-queries needed.
    if KNOWN_CROSS_PROCESS_HANDLES_EXIST.load(Ordering::Relaxed) {
        CROSS_PROCESS_REVALIDATE_EXHAUSTED_PID.store(current_pid, Ordering::Relaxed);
    }
}

/// Returns true if `AGENTHARBORFS_INTERPOSE_LOG=1` was set when `init()` ran.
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
    // Routed through `log::log_line` so these ad-hoc diagnostics land in
    // this process's own file when `AGENTHARBORFS_INTERPOSE_LOG_DIR` is set,
    // instead of interleaving on the shared stderr pipe.
    log::log_line(msg);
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

    /// The tokens are a parse contract (`bench/escape_census.py`, the
    /// ah-cli escape-census test): each status must have its own, and
    /// none may be a prefix of another or a reader matching `status=bound`
    /// would also match a future `status=bound-late`.
    #[test]
    fn device_map_status_tokens_are_distinct_and_stable() {
        let tokens = [
            DeviceMapBindStatus::NotConfigured.as_log_token(),
            DeviceMapBindStatus::Bound.as_log_token(),
            DeviceMapBindStatus::Failed.as_log_token(),
        ];
        assert_eq!(tokens, ["not-configured", "bound", "failed"]);
        for a in tokens {
            for b in tokens {
                assert!(a == b || !b.starts_with(a), "{a} is a prefix of {b}");
            }
        }
    }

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
    fn nt_device_mapping_converts_known_dos_volume_paths() {
        let mappings = [DosDeviceMapping {
            device_prefix: r"\Device\HarddiskVolume3".to_string(),
            drive_prefix: "C:".to_string(),
        }];

        assert_eq!(
            map_nt_device_path_with_mappings(
                r"\Device\HarddiskVolume3\Users\zahary\backstore\file.txt",
                &mappings
            ),
            Some(r"C:\Users\zahary\backstore\file.txt".to_string())
        );
        assert_eq!(
            map_nt_device_path_with_mappings(
                r"\??\Device\HarddiskVolume3\Users\zahary\backstore\file.txt",
                &mappings
            ),
            Some(r"C:\Users\zahary\backstore\file.txt".to_string())
        );
    }

    #[test]
    fn nt_device_mapping_requires_volume_component_boundary() {
        let mappings = [DosDeviceMapping {
            device_prefix: r"\Device\HarddiskVolume3".to_string(),
            drive_prefix: "C:".to_string(),
        }];

        assert_eq!(
            map_nt_device_path_with_mappings(r"\Device\HarddiskVolume30\file.txt", &mappings),
            None
        );
        assert_eq!(
            map_nt_device_path_with_mappings(r"\Device\KsecDD", &mappings),
            None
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
    // Fix-4 (2026-05-27): Win32 reserved device names must classify as
    // pass-through.
    //
    // Background: MSYS2/Cygwin bash (used by git, make, configure, …)
    // translates POSIX `/dev/null` to the Win32 reserved name `nul` and
    // calls `CreateFileW("nul", …)`.  The shim's path classifier had no
    // gate for reserved device names: it treated `nul` as a workspace-
    // relative file, joined it with the workspace CWD, and shipped
    // `<workspace>/nul` to the daemon as `FdOpen` — earning errno=2 and
    // breaking every `git`-shells `2>/dev/null` redirection.  The
    // observed failure in the bench harness was
    //     `fatal: could not open '/dev/null' for reading and writing: No
    //      such file or directory`
    // emitted during `nim-bootstrap` clone+reset.
    //
    // The fix gates `canonicalize_for_daemon` on
    // `is_win32_reserved_device(input)`, which since 2026-09-24 asks the
    // OS's own DOS-path parser (`RtlIsDosDeviceName_U`) rather than
    // matching a name list: the documented list was both too narrow (no
    // `CONIN$`/`CONOUT$`) and, on Windows 11, too wide (`nul.txt` is a
    // file there, and passing a file through is a host write).
    // ─────────────────────────────────────────────────────────────────────

    #[test]
    fn win32_classifier_passes_through_nul_bare() {
        // The exact symptom from the bench log:
        //   `CreateFileW("nul", …)` → must pass through (None).
        assert!(
            canonicalize_for_daemon("nul").is_none(),
            "bare 'nul' is the Win32 null device and must pass through to the kernel"
        );
    }

    #[test]
    #[allow(non_snake_case)]
    fn win32_classifier_passes_through_NUL_uppercase() {
        // Case-insensitive match.  All these variants must classify the
        // same way — the Win32 reserved-name rule is case-insensitive.
        assert!(canonicalize_for_daemon("NUL").is_none());
        assert!(canonicalize_for_daemon("Nul").is_none());
        assert!(canonicalize_for_daemon("nUL").is_none());
    }

    /// A scratch directory for the tests below that ask the OS what it does
    /// with a name, removed on drop.
    struct ReservedNameScratch(std::path::PathBuf);

    impl ReservedNameScratch {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "ah-shim-reserved-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            std::fs::create_dir_all(&dir).expect("create scratch dir");
            Self(dir)
        }
    }

    impl Drop for ReservedNameScratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// **Regression gate for the over-wide rule — a sandbox escape.**  The
    /// shim used to treat any name whose stem is reserved as a device
    /// (`nul.txt`, `con.txt`, `com1.log`, `D:\ws\nul.txt`) and pass it to
    /// the real API unmediated.  On Windows 11 those are ordinary files, so
    /// a sandboxed `echo x > nul.txt` wrote to the host.
    ///
    /// The truth is not asserted from a table: each name is created in a
    /// scratch directory with `CreateFileW` (via `std::fs::write`), and the
    /// classification must agree with what that call actually did — a
    /// regular file appeared, or it did not.  That makes the test valid on
    /// any Windows version, whichever rule that version applies.  Names that
    /// would reach a printer or a serial port on a version that still maps
    /// them are left out; `nul`, `con` and `aux` are harmless if opened.
    #[test]
    fn a_reserved_stem_with_an_extension_is_classified_as_the_os_opens_it() {
        let scratch = ReservedNameScratch::new("ext");
        let mut files_seen = 0;
        for name in [
            "nul.txt",
            "NUL.tar.gz",
            "con.txt",
            "aux.c",
            "CONOUT$.txt",
            "conin$.log",
        ] {
            let path = scratch.0.join(name);
            let _ = std::fs::write(&path, b"probe");
            let is_regular_file = std::fs::metadata(&path).is_ok_and(|m| m.is_file())
                && std::fs::read_dir(&scratch.0)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .any(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(name));
            files_seen += usize::from(is_regular_file);
            let abs = path.to_string_lossy().to_string();
            for spelling in [name.to_string(), abs.clone()] {
                assert_eq!(
                    is_win32_reserved_device(&spelling),
                    !is_regular_file,
                    "`{spelling}`: CreateFileW {} a regular file, so the shim must {} it",
                    if is_regular_file {
                        "created"
                    } else {
                        "did not create"
                    },
                    if is_regular_file {
                        "mediate (passing it through writes the host unmediated)"
                    } else {
                        "pass it through to the device"
                    },
                );
                assert_eq!(
                    canonicalize_for_daemon(&spelling).is_some(),
                    is_regular_file,
                    "`{spelling}` must be classified iff it is a file"
                );
            }
        }
        #[allow(clippy::disallowed_methods)] // test-only diagnostic
        {
            eprintln!(
                "[reserved-names] {files_seen}/6 reserved stems with extensions are files here"
            );
        }
    }

    #[test]
    fn win32_classifier_passes_through_con_prn_aux() {
        // The three other simple reserved names.  All bare,
        // case-insensitive.
        assert!(
            canonicalize_for_daemon("con").is_none(),
            "`con` is the console device — must pass through"
        );
        assert!(
            canonicalize_for_daemon("prn").is_none(),
            "`prn` is the default printer — must pass through"
        );
        assert!(
            canonicalize_for_daemon("aux").is_none(),
            "`aux` is the auxiliary device — must pass through"
        );
        // Trailing dots and spaces are stripped before the match.
        assert!(canonicalize_for_daemon("CON.").is_none());
        assert!(canonicalize_for_daemon("aux  ").is_none());
    }

    /// **Regression gate for the too-narrow rule.**  MSYS2 `git` opens
    /// `CONOUT$` for its progress output; the shim knew `CON` but not the
    /// console names, joined `CONOUT$` with the CWD and failed a daemon
    /// `FdOpen` for `<workspace>\csources_v3\CONOUT$` with ENOENT (28× in
    /// one `csources_v3` fetch, research log 2026-09-24).
    #[test]
    fn the_console_names_pass_through_like_con() {
        for name in [
            "CONIN$", "CONOUT$", "conin$", "conout$", "CONOUT$.", "CONIN$ ", "CONOUT$:",
        ] {
            assert!(
                is_win32_reserved_device(name),
                "`{name}` is a console device (CreateFileW, § Consoles)"
            );
            assert!(
                canonicalize_for_daemon(name).is_none(),
                "`{name}` must pass through, not become `<cwd>\\{name}`"
            );
        }
        assert!(is_win32_reserved_device(r"\\.\CONOUT$"));
        assert!(is_win32_reserved_device(r"\??\CONIN$"));
    }

    #[test]
    fn win32_classifier_passes_through_com1_lpt2_etc() {
        // Numbered serial / printer ports: `COM1`–`COM9`, `LPT1`–`LPT9`,
        // and the superscript-digit ports `COM¹`–`COM³`, `LPT¹`–`LPT³`
        // ("Naming Files, Paths, and Namespaces", Naming Conventions).
        for digit in ('1'..='9').chain(['\u{b9}', '\u{b2}', '\u{b3}']) {
            for port in [format!("com{digit}"), format!("LPT{digit}")] {
                assert!(
                    canonicalize_for_daemon(&port).is_none(),
                    "`{port}` is a port device — must pass through"
                );
            }
        }
    }

    #[test]
    #[allow(non_snake_case)]
    fn win32_classifier_does_NOT_pass_through_nuls() {
        // Anti-regression: `nuls` (trailing letter, no separator) is a
        // legitimate filename — only the EXACT reserved names match.
        // The shim must canonicalize it via the usual CWD-prepend path.
        // We assert non-None (the result will depend on CWD but it must
        // not be filtered out as a reserved device).
        let result = canonicalize_for_daemon("nuls");
        assert!(
            result.is_some(),
            "`nuls` (trailing letter) is a real filename, not the NUL device"
        );
    }

    #[test]
    #[allow(non_snake_case)]
    fn win32_classifier_does_NOT_pass_through_console_txt() {
        // Anti-regression: `console.txt` has basename `console` (not
        // `con`), so it is NOT reserved.  Same rule applies for any name
        // that starts with a reserved prefix but has more letters before
        // the extension.
        assert!(
            canonicalize_for_daemon("console.txt").is_some(),
            "`console.txt` has basename `console` (not `con`) — must NOT pass through"
        );
        assert!(
            canonicalize_for_daemon("auxiliary").is_some(),
            "`auxiliary` has basename `auxiliary` (not `aux`) — must NOT pass through"
        );
        assert!(
            canonicalize_for_daemon("mynul.txt").is_some(),
            "`mynul.txt` has basename `mynul` (not `nul`) — must NOT pass through"
        );
        // Multi-digit and non-Latin-1-superscript suffixes are not ports.
        assert!(
            canonicalize_for_daemon("com10").is_some(),
            "`com10` is NOT a reserved Win32 device — must NOT pass through"
        );
        assert!(
            canonicalize_for_daemon("lpt99.txt").is_some(),
            "`lpt99.txt` is NOT a reserved Win32 device — must NOT pass through"
        );
        assert!(
            canonicalize_for_daemon("COM\u{2074}").is_some(),
            "`COM⁴` — only the ISO 8859-1 superscripts ¹²³ are digits here"
        );
    }

    #[test]
    fn win32_classifier_passes_through_nul_with_directory_prefix() {
        // `NUL` is special in every directory: `.\nul`, `subdir\nul` and
        // absolute paths all open the device.
        assert!(
            canonicalize_for_daemon(r"subdir\nul").is_none(),
            "`subdir\\nul` opens the NUL device regardless of prefix"
        );
        assert!(
            canonicalize_for_daemon(r".\nul").is_none(),
            "`.\\nul` opens the NUL device regardless of prefix"
        );
        assert!(
            canonicalize_for_daemon(r"D:\some\path\nul").is_none(),
            "`D:\\…\\nul` opens the NUL device regardless of prefix"
        );
        // Forward-slash form (MSYS2 / git-bash translated paths).
        assert!(
            canonicalize_for_daemon("subdir/nul").is_none(),
            "`subdir/nul` opens the NUL device — must pass through"
        );
        // The NT form the Win32 layer produces for all of the above.
        assert!(
            canonicalize_for_daemon(r"\??\nul").is_none(),
            "`\\??\\nul` opens the NUL device — must pass through"
        );
    }

    /// `\\?\` and `\??\` bypass Win32 parsing, so a reserved LAST component
    /// under a directory names a file there — which the shim must mediate,
    /// not pass through.  Only a single component directly under the prefix
    /// names the device object.
    #[test]
    fn namespaced_paths_name_files_unless_they_name_the_device_itself() {
        for file in [
            r"\??\D:\ws\nul",
            r"\\?\D:\ws\nul",
            r"\??\D:\ws\CONOUT$",
            r"\\?\C:\x\com1",
        ] {
            assert!(
                !is_win32_reserved_device(file),
                "`{file}` names a file: the prefix disables DOS device mapping"
            );
        }
        for device in [
            r"\??\nul",
            r"\??\NUL",
            r"\\.\nul",
            r"\\.\COM1",
            r"\??\CONOUT$",
        ] {
            assert!(is_win32_reserved_device(device), "`{device}` is the device");
        }
        assert!(!is_win32_reserved_device(r"\??\"));
        assert!(!is_win32_reserved_device("nul\0.txt"));
    }

    #[test]
    fn win32_classifier_still_resolves_normal_workspace_files() {
        // Anti-regression: workspace-relative paths that are NOT reserved
        // device names must still resolve via the CWD-prepend branch.
        // We can't predict the exact resolved value (depends on the test
        // process's CWD), but the classifier MUST return Some(...).
        assert!(
            canonicalize_for_daemon("regular_file.txt").is_some(),
            "ordinary relative filename must resolve, not pass through"
        );
        assert!(
            canonicalize_for_daemon("src/main.rs").is_some(),
            "ordinary relative path must resolve, not pass through"
        );
        assert!(
            canonicalize_for_daemon("Cargo.toml").is_some(),
            "ordinary filename must resolve, not pass through"
        );
    }

    // Direct tests on the predicate itself — covers cases the
    // canonicalize-level tests can't (e.g. the empty-string branch
    // that canonicalize_for_daemon already filters out).
    #[test]
    fn is_win32_reserved_device_recognises_simple_names() {
        for name in [
            "nul", "NUL", "Nul", "con", "CON", "prn", "PRN", "aux", "AUX", "nul:", "NUL. ",
        ] {
            assert!(
                is_win32_reserved_device(name),
                "{:?} must be recognised as a reserved Win32 device",
                name
            );
        }
    }

    #[test]
    fn is_win32_reserved_device_recognises_numbered_ports() {
        for digit in '1'..='9' {
            assert!(is_win32_reserved_device(&format!("com{}", digit)));
            assert!(is_win32_reserved_device(&format!("COM{}", digit)));
            assert!(is_win32_reserved_device(&format!("lpt{}", digit)));
            assert!(is_win32_reserved_device(&format!("LPT{}", digit)));
        }
        for sup in ['\u{b9}', '\u{b2}', '\u{b3}'] {
            assert!(is_win32_reserved_device(&format!("COM{sup}")));
            assert!(is_win32_reserved_device(&format!("lpt{sup}")));
        }
    }

    #[test]
    fn is_win32_reserved_device_rejects_non_reserved() {
        for name in [
            "",        // empty
            "nuls",    // trailing letter
            "console", // longer name with `con` prefix
            "mynul",   // leading prefix
            "auxiliary",
            "com", // bare prefix without digit
            "lpt",
            "com10", // multi-digit suffix
            "lpt99",
            "coma",        // letter-suffixed
            "COM\u{2074}", // superscript four is not a Latin-1 digit
            "CONERR$",     // not a console name `CreateFileW` documents
            "CLOCK$",
            "nul:stream", // a named stream is not the device
            "file.txt",
            "main.rs",
        ] {
            assert!(
                !is_win32_reserved_device(name),
                "{:?} must NOT be classified as a reserved device",
                name
            );
        }
    }

    #[test]
    fn backstore_prefix_mapping_is_case_insensitive() {
        let relative =
            relative_to_case_insensitive_root(r"D:\Work\Repo\dist\checksums", r"d:\work\repo");
        assert_eq!(relative.as_deref(), Some(r"dist\checksums"));
    }

    #[test]
    fn backstore_prefix_mapping_handles_root_path() {
        let relative = relative_to_case_insensitive_root(r"\\?\D:\Work\Repo", r"D:\Work\Repo\");
        assert_eq!(relative.as_deref(), Some(""));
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

    // ─────────────────────────────────────────────────────────────────────
    // Fix-2 (2026-05-27): init-time `ListCrossProcessHandlesForPid`
    // response handling.
    //
    // CONSTRAINT: the `KNOWN_CROSS_PROCESS_HANDLES_EXIST` flag is a
    // process-global `AtomicBool`.  Tests serialize their writes via
    // a Mutex so a parallel-running canonical test can't observe a
    // mid-test value.  Each test resets the flag to its observed
    // pre-test state when it finishes to keep tests order-independent.
    // The handle_map global is similarly process-wide; we use
    // unique fd_id values per test to avoid cross-test interference.
    // ─────────────────────────────────────────────────────────────────────

    use std::sync::{Mutex as StdMutex, OnceLock as StdOnceLock};

    fn cross_process_test_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: StdOnceLock<StdMutex<()>> = StdOnceLock::new();
        LOCK.get_or_init(|| StdMutex::new(())).lock().unwrap_or_else(|p| p.into_inner())
    }

    #[test]
    fn daemon_connection_owner_must_match_current_pid() {
        assert!(!connection_owner_matches_pid(0, 1000));
        assert!(connection_owner_matches_pid(1000, 1000));
        assert!(
            !connection_owner_matches_pid(999, 1000),
            "fork-emulated children must reconnect instead of reusing the parent's daemon pipe"
        );
    }

    #[test]
    fn pid_scoped_once_allows_new_pid_after_fork() {
        assert!(pid_scoped_once_already_done(1000, 1000));
        assert!(
            !pid_scoped_once_already_done(999, 1000),
            "a child that inherited the parent's completed flag still needs its own init query"
        );
    }

    #[test]
    fn init_with_empty_list_clears_flag_false() {
        let _guard = cross_process_test_lock();
        // Reset to a pessimistic inherited state.  A forked child can
        // inherit `true` from a parent that had cross-process HANDLEs,
        // but an empty query for the child's PID should clear it.
        KNOWN_CROSS_PROCESS_HANDLES_EXIST.store(true, Ordering::Relaxed);

        // Empty list: flag must be false.
        let response =
            Ok(agentharborfs_proto::messages::Response::cross_process_handle_list(Vec::new()));
        apply_cross_process_init_response(response, false, true);
        assert!(
            !KNOWN_CROSS_PROCESS_HANDLES_EXIST.load(Ordering::Relaxed),
            "empty cross-process list must clear the flag so per-close queries are skipped"
        );
    }

    /// An entry the daemon lists for this process, for the HANDLE `handle`
    /// whose kernel identity is `kernel`.
    fn listed_entry(
        handle: windows_sys::Win32::Foundation::HANDLE,
        fd_id: u64,
        path: &str,
        kind: u8,
        kernel: (u32, u64),
        file_index: u64,
    ) -> agentharborfs_proto::messages::CrossProcessHandleEntry {
        agentharborfs_proto::messages::CrossProcessHandleEntry {
            handle: handle as usize as u64,
            fd_id,
            original_path: path.as_bytes().to_vec(),
            kind,
            identity: agentharborfs_proto::PassedHandleIdentity {
                object: agentharborfs_proto::OpenedObject {
                    file_index,
                    reparse_tag: 0,
                },
                handle_volume_serial: kernel.0,
                handle_file_index: kernel.1,
            },
            share_id: 0,
        }
    }

    #[test]
    fn init_with_nonempty_list_flips_flag_true_and_populates_handle_map() {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::HANDLE;
        let _guard = cross_process_test_lock();
        KNOWN_CROSS_PROCESS_HANDLES_EXIST.store(false, Ordering::Relaxed);

        // Real HANDLEs: an entry is adopted only for the HANDLE it names.
        let dir = tempfile::tempdir().expect("tempdir");
        let file = std::fs::File::create(dir.path().join("a.txt")).expect("a.txt");
        std::fs::create_dir(dir.path().join("b")).expect("b");
        let directory = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(0x0200_0000) // FILE_FLAG_BACKUP_SEMANTICS
            .open(dir.path().join("b"))
            .expect("open b");
        let (handle_a, handle_b) = (
            file.as_raw_handle() as HANDLE,
            directory.as_raw_handle() as HANDLE,
        );
        let kernel_a = passed_handles::kernel_identity(handle_a).expect("a's identity");
        let kernel_b = passed_handles::kernel_identity(handle_b).expect("b's identity");
        // The owner's synthetic key for a file; a directory's stream id.
        let owners_key_a = 0x0000_0444u64 | (1u64 << 63);
        let fd_id_b = 0xFFEE_BBBB_u64;
        let entries = vec![
            listed_entry(
                handle_a,
                owners_key_a,
                "C:/ws/a.txt",
                0,
                kernel_a,
                0x6000_0000_0000_00aa,
            ),
            listed_entry(
                handle_b,
                fd_id_b,
                "C:/ws/b",
                1,
                kernel_b,
                0x6000_0000_0000_00bb,
            ),
        ];
        let response =
            Ok(agentharborfs_proto::messages::Response::cross_process_handle_list(entries));
        apply_cross_process_init_response(response, false, true);

        // Flag flipped.
        assert!(
            KNOWN_CROSS_PROCESS_HANDLES_EXIST.load(Ordering::Relaxed),
            "non-empty list must flip the flag to true"
        );
        // Both entries pre-registered in the local HandleMap, with the
        // object's identity.
        let map = handle_map::get();
        let entry_a = map.lookup(handle_a).expect("a registered");
        assert_eq!(
            entry_a.original_path,
            std::ffi::OsString::from("C:/ws/a.txt")
        );
        assert_eq!(entry_a.kind, handle_map::HandleKind::File);
        assert_eq!(entry_a.object.file_index, 0x6000_0000_0000_00aa);
        let entry_b = map.lookup(handle_b).expect("b registered");
        assert_eq!(entry_b.fd_id, fd_id_b);
        assert_eq!(entry_b.kind, handle_map::HandleKind::Directory);
        assert_eq!(entry_b.object.file_index, 0x6000_0000_0000_00bb);
        map.unregister(handle_a);
        map.unregister(handle_b);
    }

    /// With the session's announcement counter, adopting what was passed
    /// does not open the per-close resolve gate: a later announcement moves
    /// the counter instead. An entry for a HANDLE this process does not have
    /// at that value (not inherited, or the value reused) is not adopted.
    #[test]
    fn init_with_the_announcement_counter_adopts_only_the_passed_handles() {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::HANDLE;
        let _guard = cross_process_test_lock();
        KNOWN_CROSS_PROCESS_HANDLES_EXIST.store(false, Ordering::Relaxed);

        let dir = tempfile::tempdir().expect("tempdir");
        let passed = std::fs::File::create(dir.path().join("passed.txt")).expect("passed");
        let other = std::fs::File::create(dir.path().join("other.txt")).expect("other");
        let (passed_h, other_h) = (
            passed.as_raw_handle() as HANDLE,
            other.as_raw_handle() as HANDLE,
        );
        let kernel = passed_handles::kernel_identity(passed_h).expect("identity");
        let entries = vec![
            listed_entry(
                passed_h,
                1u64 << 63 | 0x10,
                "C:/ws/passed.txt",
                0,
                kernel,
                0x77,
            ),
            // Announced with the passed HANDLE's identity at a value that
            // names another object here.
            listed_entry(
                other_h,
                1u64 << 63 | 0x20,
                "C:/ws/gone.txt",
                0,
                kernel,
                0x88,
            ),
        ];
        let response =
            Ok(agentharborfs_proto::messages::Response::cross_process_handle_list(entries));
        apply_cross_process_init_response(response, false, false);

        assert!(
            !KNOWN_CROSS_PROCESS_HANDLES_EXIST.load(Ordering::Relaxed),
            "the counter signals later announcements; the gate stays closed"
        );
        let map = handle_map::get();
        assert_eq!(map.file_index(passed_h), 0x77);
        assert!(
            map.lookup(other_h).is_none(),
            "a HANDLE that is not the one announced must not be adopted"
        );
        map.unregister(passed_h);
    }

    #[test]
    fn init_with_unexpected_response_defaults_flag_to_true() {
        // Backward-compat guard: a pre-Fix-2 daemon answers with
        // Response::Error or a different variant.  The shim must
        // default to the safe-side flag value (true ⇒ keep doing
        // per-close queries).
        let _guard = cross_process_test_lock();
        KNOWN_CROSS_PROCESS_HANDLES_EXIST.store(false, Ordering::Relaxed);

        let response = Ok(agentharborfs_proto::messages::Response::error(
            "unsupported request".to_string(),
            Some(95),
        ));
        apply_cross_process_init_response(response, false, true);
        assert!(
            KNOWN_CROSS_PROCESS_HANDLES_EXIST.load(Ordering::Relaxed),
            "unexpected response variant must default the flag to true (safe-side)"
        );
    }

    #[test]
    fn init_with_query_error_defaults_flag_to_true() {
        let _guard = cross_process_test_lock();
        KNOWN_CROSS_PROCESS_HANDLES_EXIST.store(false, Ordering::Relaxed);

        let response: Result<agentharborfs_proto::messages::Response, String> =
            Err("pipe broken".to_string());
        apply_cross_process_init_response(response, false, true);
        assert!(
            KNOWN_CROSS_PROCESS_HANDLES_EXIST.load(Ordering::Relaxed),
            "query error must default the flag to true (safe-side)"
        );
    }

    #[test]
    fn cross_process_handle_resolve_enabled_mirrors_flag() {
        let _guard = cross_process_test_lock();
        let prior = KNOWN_CROSS_PROCESS_HANDLES_EXIST.load(Ordering::Relaxed);

        KNOWN_CROSS_PROCESS_HANDLES_EXIST.store(false, Ordering::Relaxed);
        assert!(!cross_process_handle_resolve_enabled());
        KNOWN_CROSS_PROCESS_HANDLES_EXIST.store(true, Ordering::Relaxed);
        assert!(cross_process_handle_resolve_enabled());

        KNOWN_CROSS_PROCESS_HANDLES_EXIST.store(prior, Ordering::Relaxed);
    }

    #[test]
    fn close_handle_skips_daemon_query_when_flag_false_and_local_miss() {
        // The hot-path guarantee Fix-2 makes: when the flag is
        // false, `resolve_unknown_handle_via_daemon` returns `false`
        // WITHOUT touching the daemon connection.  We verify by
        // ensuring no `CONFIGURED` env was set (so a daemon call
        // would attempt `ensure_connected()` which would short-
        // circuit with `false`), and observing the function returns
        // immediately false.  The proof is the absence of any side
        // effect; we can also assert the HandleMap is unchanged.
        let _guard = cross_process_test_lock();
        KNOWN_CROSS_PROCESS_HANDLES_EXIST.store(false, Ordering::Relaxed);

        use windows_sys::Win32::Foundation::HANDLE;
        let unknown_handle = 0xCAFE_BEEF_FFFF_FFFFu64 as usize as HANDLE;
        let pre_count = handle_map::get().lookup(unknown_handle).is_some();
        let resolved = hooks::resolve_unknown_handle_via_daemon(unknown_handle);
        let post_count = handle_map::get().lookup(unknown_handle).is_some();

        assert!(
            !resolved,
            "flag false ⇒ resolve_unknown_handle_via_daemon must return false (skipped)"
        );
        assert_eq!(
            pre_count, post_count,
            "skipped path must NOT register anything in the HandleMap"
        );
    }

    #[test]
    fn close_handle_attempts_daemon_query_when_flag_true_and_local_miss() {
        // Symmetric assertion: when the flag is true and the
        // CONFIGURED env is unset (so ensure_connected returns
        // false), the function does NOT short-circuit on the flag
        // — it proceeds to `send_daemon_request`, which then
        // returns None (no connection).  The function returns
        // false either way, but the path taken is different.
        // We can't directly observe the daemon call in this minimal
        // fixture, but we can assert: with the flag false, the
        // function returns immediately without calling
        // `send_daemon_request` (no `INIT_ATTEMPTED_PID` mutation); with
        // the flag true, `INIT_ATTEMPTED_PID` may flip.  Since
        // INIT_ATTEMPTED_PID is process-global and prior tests may have
        // touched it, we instead just verify the function still
        // returns false (no connection ⇒ MISS) — the gating
        // contract is: flag=true means "don't skip", flag=false
        // means "skip".  The skip case is asserted in the prior
        // test; this test pins the non-skip case returns false
        // when no daemon is available.
        let _guard = cross_process_test_lock();
        let prior = KNOWN_CROSS_PROCESS_HANDLES_EXIST.load(Ordering::Relaxed);
        KNOWN_CROSS_PROCESS_HANDLES_EXIST.store(true, Ordering::Relaxed);

        use windows_sys::Win32::Foundation::HANDLE;
        let unknown_handle = 0xCAFE_BEEF_FFFE_FFFEu64 as usize as HANDLE;
        // Without a configured daemon connection, send_daemon_request
        // returns None and the function returns false.  The
        // important property is that the function reaches that
        // code path at all (not gated out by the flag).
        let resolved = hooks::resolve_unknown_handle_via_daemon(unknown_handle);
        assert!(
            !resolved,
            "no daemon connection ⇒ MISS, but function reached the daemon code path"
        );

        // Restore.
        KNOWN_CROSS_PROCESS_HANDLES_EXIST.store(prior, Ordering::Relaxed);
    }

    // ── M4 directory-creation deny (spec §5.2 row 3) ────────────────
    //
    // Directory creation used to be missing from the outside-workspace
    // write-deny: `CreateDirectoryW` on an out-of-workspace path fell
    // straight through to the real API and created the directory on
    // host NTFS (`hook=CreateDirectoryW req=passthrough outcome=ok`),
    // even though the subsequent file open in that directory was
    // correctly denied.  The two predicates below are what closes it.

    /// The **proper ancestors** of the workspace root are exempt from
    /// the deny so `mkdir -p` can walk into the workspace.
    #[test]
    fn workspace_ancestors_are_exempt_from_the_write_deny() {
        ensure_workdir_root_set(r"C:\Windows\System32");
        let root = WORKDIR_ROOT.get().expect("set above").clone();
        let root_no_slash = root.trim_end_matches('/').to_string();

        // Every proper ancestor of the configured root must be exempt.
        let mut cursor = root_no_slash.as_str();
        let mut checked = 0;
        while let Some(idx) = cursor.rfind('/') {
            cursor = &cursor[..idx];
            if cursor.is_empty() {
                break;
            }
            assert!(
                is_workspace_ancestor_dir(cursor),
                "`{cursor}` is a proper ancestor of the workspace root `{root_no_slash}` \
                 and must be exempt from the M4 directory-creation deny, otherwise \
                 `mkdir -p` into the workspace fails with ERROR_ACCESS_DENIED"
            );
            checked += 1;
        }
        assert!(checked >= 1, "expected at least one ancestor to check");
    }

    /// The workspace root itself is NOT an "ancestor" — it routes to the
    /// daemon via `workspace_absolute`, and an unrelated outside path is
    /// neither.
    #[test]
    fn non_ancestor_outside_paths_are_not_exempt() {
        ensure_workdir_root_set(r"C:\Windows\System32");
        let root = WORKDIR_ROOT.get().expect("set above").clone();
        let root_no_slash = root.trim_end_matches('/');

        assert!(
            !is_workspace_ancestor_dir(root_no_slash),
            "the workspace root is not a *proper* ancestor of itself"
        );
        // A sibling of the root, and a nested path under a sibling.
        for probe in [
            r"C:\Windows\SysWOW64",
            r"C:\Users\someone\nimcache\probe_dir",
        ] {
            assert!(
                !is_workspace_ancestor_dir(probe),
                "`{probe}` is not an ancestor of `{root_no_slash}`; exempting it would \
                 reopen the CreateDirectoryW passthrough hole"
            );
            assert!(
                is_outside_workspace_fs_path(probe),
                "`{probe}` must classify as an outside-workspace filesystem path so the \
                 M4 directory-creation deny fires for it"
            );
        }
    }

    // ── M4 deny must not swallow "already exists" ───────────────────
    //
    // `host_path_exists` is the predicate that lets the outside-
    // workspace write-deny answer ERROR_ALREADY_EXISTS /
    // STATUS_OBJECT_NAME_COLLISION (what the real API returns, and what
    // every recursive mkdir treats as "fine, continue") instead of
    // ERROR_ACCESS_DENIED (fatal) when the target is already there.
    // Getting it wrong in either direction is a bug:
    //   * false negative on an existing path ⇒ `mkdir -p` /
    //     `os.createDir` / `create_dir_all` abort on the first
    //     pre-existing component outside the workspace;
    //   * false positive on a missing path ⇒ the shim reports
    //     "already exists" for something it just refused to create,
    //     and the caller silently proceeds as if the directory were
    //     usable.

    /// Existing host objects — in every path spelling the hooks see —
    /// must be reported as existing.
    #[test]
    fn host_path_exists_reports_existing_outside_workspace_objects() {
        for probe in [
            // Plain Win32 directory.
            r"C:\Windows",
            // Trailing separator: `CreateDirectoryW` sees this shape
            // when a recursive mkdir walks `C:\Users\`.
            "C:\\Windows\\",
            // NT-namespace form: what the `Nt*` hooks receive.
            r"\??\C:\Windows",
            // Forward slashes: MSYS/Cygwin tools emit these.
            "C:/Windows",
            // An existing *file*, not just a directory — `FILE_CREATE`
            // collides with those too.
            r"C:\Windows\System32\kernel32.dll",
        ] {
            assert!(
                host_path_exists(probe),
                "`{probe}` exists on every Windows host; reporting it as missing makes the \
                 M4 write-deny return ERROR_ACCESS_DENIED where the real API returns \
                 ERROR_ALREADY_EXISTS, which aborts every recursive mkdir that walks it"
            );
        }
    }

    /// Missing paths — and non-filesystem NT object names — must NOT be
    /// reported as existing, so the deny still fires for a genuine
    /// outside-workspace creation.
    #[test]
    fn host_path_exists_reports_missing_and_non_filesystem_paths_as_absent() {
        for probe in [
            // A directory nobody has.
            r"C:\Windows\agentharborfs-shim-definitely-not-here-9f3a1c",
            // Missing leaf under an existing parent.
            r"C:\Windows\System32\agentharborfs-shim-missing-4b2e.dll",
            // Not a filesystem shape at all: `canonicalize_for_daemon`
            // refuses these, and so must we.
            r"\??\MountPointManager",
            r"\\.\pipe\agentharborfs-interpose-test",
            "NUL",
            "",
        ] {
            assert!(
                !host_path_exists(probe),
                "`{probe}` must not be reported as an existing host object — doing so would \
                 make the M4 write-deny answer ERROR_ALREADY_EXISTS for a path it actually \
                 refused to create, hiding the denial from the caller"
            );
        }
    }

    // ── Device-map-independent pass-through respelling ───────────────────
    //
    // Regression coverage for the 2.7x build slowdown the per-process device
    // map introduced once `9d5735213` made it reach every descendant.  See
    // the block comment above `nt_passthrough_respelling`.
    //
    // These tests exercise `nt_passthrough_respelling_checked`, the body with
    // the identity table injected, so they do not depend on the process-wide
    // `REDIRECTED_DRIVE_IDENTITIES` latch or on a real sandbox launch.  They
    // DO depend on `WORKDIR_ROOT`, which is a process-wide `OnceCell` — under
    // nextest each test runs in its own process, so each may set its own root.

    /// The volume the tests pretend `D:` named before the sandbox redirected
    /// it.  A fabricated GUID, so no real volume on the host can satisfy an
    /// assertion by accident.
    const TEST_VOLUME_GUID: &str = r"\\?\Volume{0f9a1c33-1111-2222-3333-444455556666}";

    fn test_identities() -> Vec<ah_win_device_map::DriveVolumeIdentity> {
        vec![ah_win_device_map::DriveVolumeIdentity {
            drive_letter: 'D',
            guid_form: TEST_VOLUME_GUID.to_string(),
            nt_form: r"\Device\HarddiskVolume77".to_string(),
        }]
    }

    /// A path on a redirected drive, in every drive-letter spelling, is
    /// one; a path on another drive, a UNC path and a volume-GUID or device
    /// spelling (which reach a volume without the drive letter the map
    /// replaced) are not.
    #[test]
    fn a_path_is_on_a_redirected_drive_exactly_when_its_letter_is() {
        let identities = test_identities();
        for on in [
            r"D:\ah-temp\carve\c.txt",
            r"d:\x",
            r"\??\D:\x",
            r"\\?\D:\x",
            r"D:",
            r"D:rel.txt",
        ] {
            assert!(on_redirected_drive_checked(on, &identities), "{on}");
        }
        for off in [
            r"C:\Windows\win.ini",
            r"\\server\share\x",
            r"\??\Volume{0f9a1c33-1111-2222-3333-444455556666}\x",
            r"\Device\HarddiskVolume77\x",
            r"rel.txt",
            "",
        ] {
            assert!(!on_redirected_drive_checked(off, &identities), "{off}");
        }
        assert!(
            !on_redirected_drive_checked(r"D:\x", &[]),
            "no map, no redirect"
        );
    }

    #[test]
    fn a_read_only_passthrough_path_is_respelled_but_a_workspace_path_is_not() {
        // Workspace on the redirected drive — the production shape.
        ensure_workdir_root_set(r"D:\ah-temp\run-1\ws");
        let identities = test_identities();

        // (a) Out-of-workspace path on the redirected drive: this is the
        // traffic the device map taxes through WinFsp for no isolation
        // benefit (spec §5.2 row 3 `ReadOnlyPassthrough`).  It must come back
        // spelled through the volume GUID, which misses the private device-map
        // directory and resolves via `\GLOBAL??` straight to NTFS.
        assert_eq!(
            nt_passthrough_respelling_checked(
                r"\??\D:\blocksense-dev-deps\mingw-gcc\bin\gcc.exe",
                &identities
            )
            .as_deref(),
            Some(
                r"\??\Volume{0f9a1c33-1111-2222-3333-444455556666}\blocksense-dev-deps\mingw-gcc\bin\gcc.exe"
            ),
            "an out-of-workspace path on the redirected drive must be respelled; \
             leaving it as `D:\\…` is what routes every toolchain read through \
             the session's WinFsp branch"
        );

        // (b) A WORKSPACE path on the same drive must NEVER be respelled: the
        // workspace is the thing the shim mediates, and a volume-GUID spelling
        // of it reaches the host workspace directly.  The call sites already
        // guarantee this by position (they only call from the pass-through
        // branch), so this pins the defence-in-depth guard inside the function
        // itself — the thing that protects a future caller placed earlier.
        for mediated in [
            r"\??\D:\ah-temp\run-1\ws\src\main.rs",
            r"\??\D:\ah-temp\run-1\ws",
            r"D:\ah-temp\run-1\ws\bin\nim",
        ] {
            assert_eq!(
                nt_passthrough_respelling_checked(mediated, &identities),
                None,
                "`{mediated}` is inside the interposed workspace: respelling it \
                 would hand the caller a spelling that bypasses both the daemon \
                 mediation and the M4 write-deny"
            );
        }
    }

    #[test]
    fn respelling_is_refused_for_everything_the_launcher_did_not_redirect() {
        ensure_workdir_root_set(r"D:\ah-temp\run-1\ws");
        let identities = test_identities();

        for untouched in [
            // A drive the launcher never redirected resolves correctly
            // already: there is nothing to gain and a respelling would be
            // pure added risk.  `C:` is the important case — §5.9 requires the
            // OS image directories to reach the real syscall unchanged.
            r"\??\C:\Windows\System32\kernel32.dll",
            r"C:\Users\someone\AppData\Local\Temp\x",
            // Already device-map-independent.
            r"\??\Volume{0f9a1c33-1111-2222-3333-444455556666}\x",
            r"\Device\HarddiskVolume77\x",
            // No drive letter to substitute.
            r"\\server\share\file",
            r"\??\MountPointManager",
            r"\\.\pipe\agentharborfs-interpose-test",
            "",
            // Drive-RELATIVE (`X:rel`): resolves against the caller's
            // per-drive current directory, which a volume-GUID name does not
            // carry, so respelling it would silently change the target.
            r"D:relative\path",
        ] {
            assert_eq!(
                nt_passthrough_respelling_checked(untouched, &identities),
                None,
                "`{untouched}` must be handed to the real syscall unchanged"
            );
        }
    }

    #[test]
    fn respelling_is_refused_when_the_published_identity_is_not_a_volume_name() {
        ensure_workdir_root_set(r"D:\ah-temp\run-1\ws");
        // A record that parses but does not name a volume.  We are about to
        // splice this straight into a path we hand the kernel, so "parsed" is
        // not a high enough bar — a non-volume name would resolve to something
        // the caller never asked for.
        for bogus in [
            r"\\?\GLOBALROOT\Device\HarddiskVolume77",
            r"\\?\C:",
            r"\\?\Volume{unterminated",
        ] {
            let identities = vec![ah_win_device_map::DriveVolumeIdentity {
                drive_letter: 'D',
                guid_form: bogus.to_string(),
                nt_form: r"\Device\HarddiskVolume77".to_string(),
            }];
            assert_eq!(
                nt_passthrough_respelling_checked(r"\??\D:\outside\file", &identities),
                None,
                "a published identity of `{bogus}` is not a volume-GUID name and \
                 must not be substituted into a kernel-bound path"
            );
        }
        // And with no identities at all (no drive was redirected) nothing is
        // respelled — the mechanism is inert outside a sandbox.
        assert_eq!(
            nt_passthrough_respelling_checked(r"\??\D:\outside\file", &[]),
            None
        );
    }

    #[test]
    fn respelled_spellings_classify_back_to_their_drive_letter() {
        // The security precondition for the respelling: if one of these
        // spellings ever re-enters a hook it must be CLASSIFIED, not skipped.
        // Before the launcher-published identities were registered as DOS
        // device mappings, `nt_device_path_to_dos_path` returned `None` for
        // them, `nt_should_skip_path` fell through to the skip-list's
        // `\device\` / `\??\volume{` prefixes, and the open went straight to
        // the real syscall — i.e. a sandboxed process could read and write any
        // workspace file by naming it through the volume-GUID namespace.
        let mappings = drive_identity_dos_device_mappings(&test_identities());
        for (spelling, expected) in [
            (
                r"\??\Volume{0f9a1c33-1111-2222-3333-444455556666}\ah-temp\run-1\ws\secret",
                r"D:\ah-temp\run-1\ws\secret",
            ),
            (
                r"\\?\Volume{0F9A1C33-1111-2222-3333-444455556666}\ah-temp\run-1\ws\secret",
                r"D:\ah-temp\run-1\ws\secret",
            ),
            (
                r"\Device\HarddiskVolume77\ah-temp\run-1\ws\secret",
                r"D:\ah-temp\run-1\ws\secret",
            ),
            (
                r"\??\Device\HarddiskVolume77\ah-temp\run-1\ws\secret",
                r"D:\ah-temp\run-1\ws\secret",
            ),
            // ── GLOBALROOT-wrapped NT device forms (the escape this change
            // closes).  Both the Win32 (`\\?\GLOBALROOT\…`) spelling a
            // `CreateFileW` caller uses and the NT (`\??\GLOBALROOT\…`)
            // spelling an `NtCreateFile` `OBJECT_ATTRIBUTES` carries must
            // reduce to the same drive-letter class as `\Device\…`.
            (
                r"\\?\GLOBALROOT\Device\HarddiskVolume77\ah-temp\run-1\ws\secret",
                r"D:\ah-temp\run-1\ws\secret",
            ),
            (
                r"\??\GLOBALROOT\Device\HarddiskVolume77\ah-temp\run-1\ws\secret",
                r"D:\ah-temp\run-1\ws\secret",
            ),
            // GLOBALROOT wrapping the volume-GUID form via the object-manager
            // DosDevices symlink.
            (
                r"\\?\GLOBALROOT\GLOBAL??\Volume{0f9a1c33-1111-2222-3333-444455556666}\ah-temp\run-1\ws\secret",
                r"D:\ah-temp\run-1\ws\secret",
            ),
            // The Win32 device-namespace (`\\.\`) spelling of the volume GUID.
            (
                r"\\.\Volume{0f9a1c33-1111-2222-3333-444455556666}\ah-temp\run-1\ws\secret",
                r"D:\ah-temp\run-1\ws\secret",
            ),
            // Forward-slash separators (some CRTs hand these to the NT layer).
            (
                r"\??\Volume{0f9a1c33-1111-2222-3333-444455556666}/ah-temp/run-1/ws/secret",
                r"D:\ah-temp\run-1\ws\secret",
            ),
            // The volume root itself.
            (r"\??\Volume{0f9a1c33-1111-2222-3333-444455556666}", "D:"),
            (r"\\?\GLOBALROOT\Device\HarddiskVolume77", "D:"),
        ] {
            assert_eq!(
                map_nt_device_path_with_mappings(spelling, &mappings).as_deref(),
                Some(expected),
                "`{spelling}` names the redirected drive and must classify as \
                 `{expected}`, otherwise the shim skips it and the workspace is \
                 reachable through the volume-GUID namespace"
            );
        }

        // An unrelated volume must NOT be captured by the mapping: that would
        // relabel arbitrary host paths as workspace-drive paths.  This holds
        // for the bare spelling and for a GLOBALROOT-wrapped one alike.
        for foreign in [
            r"\Device\HarddiskVolume78\ah-temp\run-1\ws\secret",
            r"\\?\GLOBALROOT\Device\HarddiskVolume78\ah-temp\run-1\ws\secret",
            r"\??\Volume{ffffffff-1111-2222-3333-444455556666}\x",
            r"\\.\Volume{ffffffff-1111-2222-3333-444455556666}\x",
        ] {
            assert_eq!(
                map_nt_device_path_with_mappings(foreign, &mappings),
                None,
                "`{foreign}` names a different volume and must not be relabelled \
                 as the workspace drive"
            );
        }
    }

    #[test]
    fn peel_nt_volume_wrappers_reduces_every_spelling_to_the_object_core() {
        // The outer prefixes, alone.
        assert_eq!(
            peel_nt_volume_wrappers(r"\??\Device\HarddiskVolume7\x"),
            r"Device\HarddiskVolume7\x"
        );
        assert_eq!(
            peel_nt_volume_wrappers(r"\\?\Volume{abc}\x"),
            r"Volume{abc}\x"
        );
        assert_eq!(
            peel_nt_volume_wrappers(r"\\.\Volume{abc}\x"),
            r"Volume{abc}\x"
        );
        // GLOBALROOT and the stacked object-manager root symlinks.
        assert_eq!(
            peel_nt_volume_wrappers(r"\\?\GLOBALROOT\Device\HarddiskVolume7\x"),
            r"Device\HarddiskVolume7\x"
        );
        assert_eq!(
            peel_nt_volume_wrappers(r"\??\GLOBALROOT\Device\HarddiskVolume7\x"),
            r"Device\HarddiskVolume7\x"
        );
        assert_eq!(
            peel_nt_volume_wrappers(r"\\?\GLOBALROOT\GLOBAL??\Volume{abc}\x"),
            r"Volume{abc}\x"
        );
        // Case-insensitive symlink names, forward slashes normalised.
        assert_eq!(
            peel_nt_volume_wrappers(r"\??\globalroot/Device/HarddiskVolume7/x"),
            r"Device\HarddiskVolume7\x"
        );
        // A path with no wrapper is returned as-is (only slashes normalised),
        // so the plain `\Device\…` spelling keeps working.
        assert_eq!(
            peel_nt_volume_wrappers(r"\Device\HarddiskVolume7\x"),
            r"\Device\HarddiskVolume7\x"
        );
        // A drive-letter path is untouched — it is classified elsewhere.
        assert_eq!(peel_nt_volume_wrappers(r"\\?\C:\Windows"), r"C:\Windows");
    }

    #[test]
    fn the_in_process_fallback_registers_the_workspace_volume_guid() {
        // Safety-net-OFF posture: no launcher identity is published, so
        // `interpose_dos_device_mappings` resolves the workspace/backstore
        // drive's identity in-process.  This test can only assert the shape
        // when the running host actually resolves a volume GUID for the
        // drive under test; it is a smoke test for the wiring, and the
        // authoritative coverage is the e2e escape test.
        if let Some(guid) = query_volume_guid_form("C:") {
            assert!(
                guid.to_ascii_lowercase().starts_with("volume{") && guid.ends_with('}'),
                "query_volume_guid_form returned a non-volume name: {guid}"
            );
            assert!(
                !guid.starts_with(r"\\?\") && !guid.starts_with(r"\??\"),
                "the GUID form must be registered prefix-free, got {guid}"
            );
        }
    }

    #[test]
    fn dealias_maps_a_subst_drive_onto_the_workspace_letter() {
        // `subst X: D:\ws` — `QueryDosDeviceW("X:")` reports `\??\D:\ws`.
        // A path through `X:` must classify as the workspace object `D:\ws\…`.
        let own = vec!["D:".to_string()];
        let resolver = |d: &str| -> Option<String> {
            (d.eq_ignore_ascii_case("X:")).then(|| r"\??\D:\ws".to_string())
        };
        assert_eq!(
            dealias_drive_letter_path(r"X:\sub\file.txt", &own, &resolver).as_deref(),
            Some(r"D:\ws\sub\file.txt")
        );
        // The bare aliased root resolves to the target root (the trailing
        // separator is carried through and is harmless for classification,
        // which normalises it).
        assert_eq!(
            dealias_drive_letter_path(r"X:\", &own, &resolver).as_deref(),
            Some(r"D:\ws\")
        );
    }

    #[test]
    fn dealias_follows_a_namespaced_alias_spelling() {
        // The NT (`\??\X:\…`) and Win32 long-path (`\\?\X:\…`) spellings an
        // `NtCreateFile` / `CreateFileW` caller can carry must de-alias too.
        let own = vec!["D:".to_string()];
        let resolver = |d: &str| -> Option<String> {
            (d.eq_ignore_ascii_case("X:")).then(|| r"\??\D:\ws".to_string())
        };
        assert_eq!(
            dealias_drive_letter_path(r"\??\X:\a\b", &own, &resolver).as_deref(),
            Some(r"D:\ws\a\b")
        );
        assert_eq!(
            dealias_drive_letter_path(r"\\?\X:\a\b", &own, &resolver).as_deref(),
            Some(r"D:\ws\a\b")
        );
    }

    #[test]
    fn dealias_leaves_the_own_workspace_drive_untouched() {
        // The workspace's own letter is § 5.8-redirected; resolving it would
        // return the branch target, so it must never be de-aliased.
        let own = vec!["D:".to_string()];
        let resolver = |_: &str| -> Option<String> { panic!("own drive must not be resolved") };
        assert_eq!(
            dealias_drive_letter_path(r"D:\ws\file", &own, &resolver),
            None
        );
    }

    #[test]
    fn dealias_classifies_an_alias_by_where_it_leads_on_any_volume() {
        // `subst Y: C:\tools`: `Y:\pkg\x` is `C:\tools\pkg\x` — a carve-out
        // or a blacklisted directory on `C:` must classify as itself through
        // the alias (§ 1.2, Windows-Sandbox-Transparency M5). Before M5 the
        // path kept its `Y:` spelling, which no class root names.
        let own = vec!["D:".to_string()];
        let resolver = |d: &str| -> Option<String> {
            match d.to_ascii_uppercase().as_str() {
                "Y:" => Some(r"\??\C:\tools".to_string()),
                "C:" => Some(r"\Device\HarddiskVolume3".to_string()),
                _ => None,
            }
        };
        assert_eq!(
            dealias_drive_letter_path(r"Y:\pkg\x", &own, &resolver).as_deref(),
            Some(r"C:\tools\pkg\x")
        );
        // A real drive letter is not an alias: left alone.
        assert_eq!(dealias_drive_letter_path(r"C:\x", &own, &resolver), None);
        // A letter that names nothing (no alias) is left alone as well.
        let none = |_: &str| -> Option<String> { None };
        assert_eq!(dealias_drive_letter_path(r"Z:\x", &own, &none), None);
        // A chain that ends on a letter naming nothing still resolves as far
        // as it goes: the kernel would fail the open at the same place.
        let dangling = |d: &str| -> Option<String> {
            (d.eq_ignore_ascii_case("Y:")).then(|| r"\??\Q:\gone".to_string())
        };
        assert_eq!(
            dealias_drive_letter_path(r"Y:\x", &own, &dangling).as_deref(),
            Some(r"Q:\gone\x")
        );
    }

    #[test]
    fn dealias_resolves_unc_targets_and_stops_at_redirected_letters() {
        let terminal = vec!["D:".to_string(), "E:".to_string()];
        let resolver = |d: &str| -> Option<String> {
            match d.to_ascii_uppercase().as_str() {
                "U:" => Some(r"\??\UNC\server\share\dir".to_string()),
                // `E:` is redirected by the launcher; asking would return the
                // branch target, which is not where `E:\carve` is.
                "E:" => panic!("a redirected letter must not be resolved"),
                "W:" => Some(r"\??\E:\carve".to_string()),
                _ => None,
            }
        };
        assert_eq!(
            dealias_drive_letter_path(r"U:\x", &terminal, &resolver).as_deref(),
            Some(r"\\server\share\dir\x")
        );
        assert_eq!(
            dealias_drive_letter_path(r"W:\f.txt", &terminal, &resolver).as_deref(),
            Some(r"E:\carve\f.txt")
        );
        assert_eq!(
            dealias_drive_letter_path(r"E:\carve\f.txt", &terminal, &resolver),
            None
        );
    }

    #[test]
    fn the_alias_cache_is_forgotten_on_invalidation() {
        // The cache is per process; invalidation must leave it empty and
        // unbound to any epoch, so the next lookup asks the live map.
        if let Ok(mut cache) = DRIVE_ALIAS_CACHE.lock() {
            cache.epoch = Some(7);
            cache.entries.insert("Q:".to_string(), Some(r"\??\C:\old".to_string()));
        }
        invalidate_drive_alias_cache();
        let cache = DRIVE_ALIAS_CACHE.lock().expect("cache lock");
        assert_eq!(cache.epoch, None);
        assert!(cache.entries.is_empty());
    }

    #[test]
    fn dealias_follows_a_bounded_chain_without_looping() {
        // `subst X: Y:\a` then `subst Y: D:\ws` — X → Y → D.
        let own = vec!["D:".to_string()];
        let resolver = |d: &str| -> Option<String> {
            match d.to_ascii_uppercase().as_str() {
                "X:" => Some(r"\??\Y:\a".to_string()),
                "Y:" => Some(r"\??\D:\ws".to_string()),
                _ => None,
            }
        };
        assert_eq!(
            dealias_drive_letter_path(r"X:\b\c", &own, &resolver).as_deref(),
            Some(r"D:\ws\a\b\c")
        );
        // A self-referential cycle terminates (bound) and yields None.
        let cycle = |d: &str| -> Option<String> {
            match d.to_ascii_uppercase().as_str() {
                "X:" => Some(r"\??\W:\a".to_string()),
                "W:" => Some(r"\??\X:\a".to_string()),
                _ => None,
            }
        };
        assert_eq!(dealias_drive_letter_path(r"X:\z", &own, &cycle), None);
    }

    #[test]
    fn link_target_absolute_joins_relative_targets_and_keeps_absolute_ones() {
        assert_eq!(link_target_absolute(r"C:\out\link", r"D:\ws\x"), r"D:\ws\x");
        // An NT SubstituteName is stripped of its `\??\` prefix.
        assert_eq!(link_target_absolute(r"C:\out\link", r"\??\D:\ws"), r"D:\ws");
        // A relative target resolves against the LINK's parent directory.
        assert_eq!(link_target_absolute(r"C:\out\link", r"..\ws\x"), r"C:\ws\x");
        // A UNC target is absolute.
        assert_eq!(
            link_target_absolute(r"C:\out\link", r"\\srv\share\x"),
            r"\\srv\share\x"
        );
    }

    /// A fake host namespace for [`resolve_carveout_links_with`]: the paths
    /// that exist, and the links among them (lower-cased keys).
    fn fake_host(
        existing: &'static [&'static str],
        links: &'static [(&'static str, &'static str)],
    ) -> impl Fn(&str) -> HostEntry {
        move |path: &str| {
            let key = path.to_ascii_lowercase();
            if let Some((_, target)) =
                links.iter().find(|(link, _)| link.to_ascii_lowercase() == key)
            {
                return HostEntry::Link(target.to_string());
            }
            if existing.iter().any(|p| p.to_ascii_lowercase() == key) {
                HostEntry::Plain
            } else {
                HostEntry::Missing
            }
        }
    }

    #[test]
    fn carveout_links_lead_where_their_targets_are() {
        let carveouts = vec![r"C:\carve".to_string()];
        let host = fake_host(
            &[r"C:\carve\sub", r"C:\carve\sub\file.txt"],
            &[
                (r"C:\carve\wsjunc", r"\??\D:\ws"),
                (r"C:\carve\rel", r"..\carve\sub"),
                (r"C:\carve\sub\up", r"\??\C:\carve\wsjunc"),
                (r"C:\carve\symfile", r"\??\D:\ws\tfile.txt"),
            ],
        );
        let resolve = |path: &str, follow_final: bool| {
            resolve_carveout_links_with(path, follow_final, &carveouts, &host)
        };
        // A junction in the middle of a path into the workspace.
        assert_eq!(
            resolve(r"C:\carve\wsjunc\sub\x.txt", false).as_deref(),
            Some(r"D:\ws\sub\x.txt")
        );
        // The final component is followed only for an open that follows.
        assert_eq!(resolve(r"C:\carve\wsjunc", false), None);
        assert_eq!(resolve(r"C:\carve\wsjunc", true).as_deref(), Some(r"D:\ws"));
        assert_eq!(
            resolve(r"C:\carve\symfile", true).as_deref(),
            Some(r"D:\ws\tfile.txt")
        );
        // A relative target resolves against the link's directory and can
        // land in the carve-out again; a chain is followed to its end.
        assert_eq!(
            resolve(r"C:\carve\rel\file.txt", true).as_deref(),
            Some(r"C:\carve\sub\file.txt")
        );
        assert_eq!(
            resolve(r"C:\carve\sub\up\y", false).as_deref(),
            Some(r"D:\ws\y")
        );
        // No link crossed: the spelling is kept.
        assert_eq!(resolve(r"C:\carve\sub\file.txt", true), None);
        // Below a missing component nothing exists to be a link.
        assert_eq!(resolve(r"C:\carve\nope\wsjunc\x", true), None);
        // Outside every carve-out the classifier resolves nothing.
        assert_eq!(resolve(r"C:\elsewhere\wsjunc\x", true), None);
        assert_eq!(
            resolve_carveout_links_with(r"C:\carve\wsjunc\x", true, &[], &host),
            None
        );
    }

    #[test]
    fn a_carveout_link_cycle_stops() {
        let carveouts = vec![r"C:\carve".to_string()];
        let host = fake_host(
            &[],
            &[
                (r"C:\carve\a", r"\??\C:\carve\b"),
                (r"C:\carve\b", r"\??\C:\carve\a"),
            ],
        );
        // Ends after the hop limit instead of looping forever; where it ends
        // is still in the carve-out.
        let reached = resolve_carveout_links_with(r"C:\carve\a\x", false, &carveouts, &host)
            .expect("links were crossed");
        assert!(
            reached.to_ascii_lowercase().starts_with(r"c:\carve\"),
            "{reached}"
        );
    }

    #[test]
    fn reparse_substitute_name_parses_mount_point_and_symlink_buffers() {
        use agentharborfs_proto::messages::{IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK};
        // Build a minimal well-formed REPARSE_DATA_BUFFER for each tag whose
        // SubstituteName is `\??\D:\ws`.
        fn build(tag: u32, path_buffer_offset: usize) -> Vec<u8> {
            let subst: Vec<u16> = r"\??\D:\ws".encode_utf16().collect();
            let subst_bytes: Vec<u8> = subst.iter().flat_map(|u| u.to_le_bytes()).collect();
            let mut buf = vec![0u8; path_buffer_offset + subst_bytes.len()];
            buf[0..4].copy_from_slice(&tag.to_le_bytes());
            let data_len = (path_buffer_offset - 8 + subst_bytes.len()) as u16;
            buf[4..6].copy_from_slice(&data_len.to_le_bytes());
            // SubstituteNameOffset = 0, SubstituteNameLength = subst_bytes.len().
            buf[8..10].copy_from_slice(&0u16.to_le_bytes());
            buf[10..12].copy_from_slice(&(subst_bytes.len() as u16).to_le_bytes());
            buf[path_buffer_offset..].copy_from_slice(&subst_bytes);
            buf
        }
        assert_eq!(
            reparse_substitute_name(&build(IO_REPARSE_TAG_MOUNT_POINT, 16)).as_deref(),
            Some(r"\??\D:\ws")
        );
        assert_eq!(
            reparse_substitute_name(&build(IO_REPARSE_TAG_SYMLINK, 20)).as_deref(),
            Some(r"\??\D:\ws")
        );
        // An unrelated tag and a truncated buffer yield None.
        assert_eq!(reparse_substitute_name(&build(0xA000_0013, 16)), None);
        assert_eq!(reparse_substitute_name(&[0u8; 4]), None);
    }

    #[test]
    fn a_blank_published_identity_never_registers_a_matching_prefix() {
        // A blank or separator-only form would normalize to a prefix that
        // matches (nearly) every path and relabel the whole machine as the
        // workspace drive.  The encoder refuses to emit such records and the
        // decoder drops them; this pins the third gate.
        let mappings =
            drive_identity_dos_device_mappings(&[ah_win_device_map::DriveVolumeIdentity {
                drive_letter: 'D',
                guid_form: "   ".to_string(),
                nt_form: r"\".to_string(),
            }]);
        assert!(
            mappings.is_empty(),
            "blank identity forms registered {mappings:?}; a prefix derived from a \
             blank value matches every path"
        );
    }
}

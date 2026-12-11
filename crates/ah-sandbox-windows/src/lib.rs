// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows sandbox provider for Agent Harbor.
//!
//! Provides sandbox isolation on Windows using:
//! - **Job Objects**: Process containment with atomic cleanup (`KILL_ON_JOB_CLOSE`)
//! - **Drive substitution**: Virtual drive letter mapping via `DefineDosDevice`
//! - **Detours DLL injection**: Interpose DLL for FS/network/process isolation
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────┐
//! │         Windows Sandbox Session             │
//! ├────────────┬──────────┬─────────────────────┤
//! │ AgentHarborFS    │  Drive   │  Sandbox Interpose  │
//! │ WinFSP     │  Subst   │  DLL (Detours)      │
//! │ Host       │          │                     │
//! │  Z:\       │  S: →    │  • FS path rewrite  │
//! │  branches\ │  Z:\br\  │  • Network isolation│
//! │  overlay   │  default │  • Process isolation│
//! ├────────────┴──────────┴─────────────────────┤
//! │        Job Object Container                 │
//! │   (KILL_ON_JOB_CLOSE, resource limits)      │
//! └─────────────────────────────────────────────┘
//! ```

#![deny(clippy::unwrap_used, clippy::expect_used)]

#[cfg(windows)]
pub mod appcontainer;
pub mod cache_paths;
#[cfg(windows)]
pub mod child_arch;
#[cfg(windows)]
pub mod conpty;
pub mod device_map_per_process;
#[cfg(windows)]
pub mod drive_alias_broker;
#[cfg(windows)]
pub mod drive_subst;
pub mod env_policy;
#[cfg(windows)]
pub mod job_object;
/// Launcher-stub resolution, shared with the interpose shim.
///
/// Re-exported from `ah-win-image` so the launcher and the shim can never
/// disagree about which programs are hookable.
pub use ah_win_image::launcher_stub;
#[cfg(windows)]
pub mod launcher;
#[cfg(windows)]
pub mod orphan_cleanup;
pub mod path_classifier;
/// PE-image architecture detection, shared with the interpose shim.
pub use ah_win_image::pe_arch;
pub mod policy;
#[cfg(windows)]
pub mod process_security;
#[cfg(windows)]
pub mod session_registry;
pub mod state_hiding;
#[cfg(windows)]
pub mod supervisor;
#[cfg(windows)]
pub mod token;
pub mod virtualization;
pub mod wfp;

use ah_sandbox::{SandboxExecRequest, SandboxProvider, SandboxResult};
use async_trait::async_trait;

/// Windows sandbox provider using Job Objects, drive substitution, and DLL injection.
#[cfg_attr(not(windows), allow(dead_code))]
pub struct WindowsSandboxProvider {
    /// Path to the interpose DLL.
    interpose_dll_path: Option<std::path::PathBuf>,
}

impl WindowsSandboxProvider {
    /// Create a new Windows sandbox provider.
    pub fn new() -> Self {
        Self {
            interpose_dll_path: None,
        }
    }

    /// Create a provider with a specific interpose DLL path.
    pub fn with_dll(dll_path: std::path::PathBuf) -> Self {
        Self {
            interpose_dll_path: Some(dll_path),
        }
    }

    /// Find the interpose DLL next to the current executable.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn find_interpose_dll(&self) -> Option<std::path::PathBuf> {
        if let Some(ref path) = self.interpose_dll_path {
            if path.exists() {
                return Some(path.clone());
            }
        }

        // Look next to the current executable
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let dll = dir.join("ah_sandbox_interpose_shim.dll");
                if dll.exists() {
                    return Some(dll);
                }
            }
        }

        None
    }
}

impl Default for WindowsSandboxProvider {
    fn default() -> Self {
        Self::new()
    }
}

/// Belt-and-suspenders safety-net plan for `agentharborfs-interpose` sandbox
/// launches on Windows.
///
/// In interpose mode the shim's hook coverage IS the primary isolation
/// mechanism (writes are intercepted in the child and forwarded to the
/// daemon).  If subst were the primary mechanism we'd be in WinFsp mode
/// (`--fs-snapshots agentharborfs` on Windows), where the kernel routes all
/// FS calls through the WinFsp adapter on a substed drive letter.
///
/// This safety net exists *only* as defense in depth: a per-process
/// device map redirects the workspace's drive letter to a non-existent
/// NT directory so that, if a future hook-coverage regression lets an
/// unhooked syscall through, that syscall resolves to nothing instead
/// of the host workspace.  Tests in
/// `crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs` cover
/// both the "safety net catches a deliberate gap" property and the
/// "safety net OFF, hook coverage alone isolates" property — see
/// `Windows-Interpose-Parity.milestones.org` M4.
///
/// The plan is per-process; the device map is installed before
/// `ResumeThread` and lives only as long as the child process.  It
/// requires no explicit teardown.
#[derive(Debug, Clone)]
pub struct InterposeSafetyNet {
    /// DOS drive letter to redirect, e.g. `"D:"`.  Must be two ASCII
    /// chars where the first is alphabetic and the second is `:`.
    pub drive: String,
    /// Unreachable NT object path to point the drive letter at.
    /// Conventionally `\Device\AgentHarborFsSafetyNet_<token>` — `\Device\`
    /// is a real NT directory but the named child doesn't exist, so
    /// every resolution through the substed drive returns
    /// `STATUS_OBJECT_NAME_NOT_FOUND` / `STATUS_OBJECT_PATH_NOT_FOUND`.
    pub unreachable_target: String,
    /// Session identifier used to name the private device-map directory.
    pub session_id: String,
}

/// Construct the conventional unreachable NT target for an interpose-mode
/// safety-net device map.  Uses `\Device\AgentHarborFsSafetyNet_<token>` —
/// `\Device\` is a real NT directory (so the symbolic-link target
/// itself is well-formed and `NtCreateSymbolicLinkObject` accepts it),
/// but no `AgentHarborFsSafetyNet_<token>` device exists, so any path lookup
/// through the substed drive letter resolves to nothing.  `<token>` is
/// the caller-supplied session id, which keeps concurrent sandboxes
/// from accidentally sharing or colliding on the same name.
pub fn safety_net_unreachable_target(session_id: &str) -> String {
    let cleaned: String = session_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!(r"\Device\AgentHarborFsSafetyNet_{cleaned}")
}

/// Per-process device-map plan for AgentHarborFS WinFsp sandbox launches.
///
/// In WinFsp mode the AgentHarborFS host exposes the workspace at its drive-
/// shaped path inside each branch (see `FsConfig::workspace_prefix`):
/// for a workspace at `D:\ah\dev\agent-harbor` and a mount root at
/// `C:\Users\u\AppData\Local\AgentHarbor\agentharborfs`, the workspace files
/// live at `<mount>\branches\<id>\ah\dev\agent-harbor\...`.
///
/// This plan installs a per-process device map on the launched child
/// that redirects one or more drive letters into the AgentHarborFS mount
/// in NT-object form, so the child sees its CWD at the original host path
/// and every drive in scope of the spec §5.2 path-policy classes routes
/// through the AgentHarborFS adapter.  The per-drive policy enforcement
/// (workspace CoW / overlay-cache / RO passthrough / blacklisted /
/// persistent carve-out) is consulted at the AgentHarborFS layer; the
/// device map just makes the right drive letters point at it.
///
/// `drives` MUST contain at least the workspace's drive letter, pointed at
/// the branch root (`<mount>\branches\<id>`), which is shaped like that
/// drive.  For multi-drive scope (paths under `--mount-rw`, `--overlay`,
/// or `--blacklist` that live on other drives) the sandbox adds those
/// drives too, each pointed at the branch's view of **that** drive,
/// `<mount>\branches\<id>@<L>`, whose paths pass through to `<L>:` itself.
/// Pointing a second drive at the branch root instead sends its paths to
/// the workspace's drive, and no process can start
/// (`Local-Sandboxing-on-Windows.md` § 5.8, "Every redirected drive is
/// served as itself"; `build_winfsp_overlay_device_map` in `ah-cli`).
///
/// The plan is per-process; the device map is installed before
/// `ResumeThread` and lives only as long as the child process.  It
/// requires no explicit teardown.
#[derive(Debug, Clone)]
pub struct WinFspOverlayDeviceMap {
    /// One drive-letter → NT-target pair per drive in scope.  The first
    /// entry is conventionally the workspace's drive (so test logs read
    /// cleanly), but order is not semantic.
    pub drives: Vec<WinFspOverlayDriveRedirect>,
    /// Session identifier used to name the private device-map directory
    /// (`\??\ah-sandbox-<session-id>`).
    pub session_id: String,
}

/// One drive-letter symlink that gets installed in the per-process
/// device-map directory.  See [`WinFspOverlayDeviceMap`].
#[derive(Debug, Clone)]
pub struct WinFspOverlayDriveRedirect {
    /// DOS drive letter, e.g. `"D:"`.  Two ASCII chars: alphabetic +
    /// `:`.  Validated by `device_map_per_process::validate_drive`.
    pub drive: String,
    /// NT object path the drive redirects to, in the form
    /// `\??\<absolute Windows path>` — the branch root for the workspace's
    /// drive, the branch's view of the drive (`<id>@<L>`) for any other.
    /// Use [`nt_symbolic_link_target_for_win32_path`] to construct.
    pub overlay_target: String,
}

/// Fold Win32 forward slashes to the single separator the NT object
/// manager understands.
///
/// Win32 accepts `/` and `\` interchangeably in every non-verbatim path
/// — `CreateFileW("C:/Users/u/foo")` opens the same file as
/// `CreateFileW(r"C:\Users\u\foo")`, because the Win32 layer normalizes
/// before it hands the name to the kernel.  The **NT object namespace
/// below it does not**: `\` is the only component separator there, and
/// `/` is an ordinary character that is legal inside an object *name*.
///
/// So an NT path composed by pasting an un-normalized Win32 tail onto a
/// device prefix — `\Device\HarddiskVolume5` + `/Users/u/branches/7` —
/// is not "the branch root with odd slashes".  It names a single
/// non-existent object literally called `/Users/u/branches/7` directly
/// under the volume device.  Nothing resolves through it.
///
/// This is exactly how a forward-slash `AGENTHARBORFS_CONTROL_PATH` used to
/// take down a sandboxed launch: the mount root, the exec path, and
/// hence the branch root all inherited `/`, the drive-letter symbolic
/// link in the child's private device map was created pointing at that
/// unresolvable name, and the failure only surfaced three layers away
/// as `STATUS_DLL_NOT_FOUND` (0xC0000135) when the loader could not
/// read the child's own imports off the redirected drive.
///
/// Normalizing (rather than rejecting) is the right call *here*
/// specifically because this function is the Win32 → NT boundary: the
/// input is a legitimate Win32 path in a form Windows itself accepts
/// and that shell/CI tooling produces naturally, and the separator
/// meaning changes precisely at this call. Callers that hand an
/// already-NT string straight to the device map get no second chance,
/// which is why `device_map_per_process::validate_common` additionally
/// *rejects* a `/` in an NT target outright — see that function.
fn nt_separators(s: &str) -> std::borrow::Cow<'_, str> {
    if s.contains('/') {
        std::borrow::Cow::Owned(s.replace('/', "\\"))
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

/// Convert a Win32 absolute path (e.g. `C:\Users\u\foo`) into the NT
/// object-manager form (`\??\C:\Users\u\foo`) used as a symbolic-link
/// target in per-process device maps.
///
/// Handles `\\?\` verbatim prefixes (preserved as the equivalent
/// `\??\` form) and pre-stripped paths.  Returns the input unchanged
/// if it already starts with `\??\`.
///
/// Forward slashes are folded to `\` — see [`nt_separators`] for why
/// that is mandatory rather than cosmetic.
pub fn nt_symbolic_link_target_for_win32_path(path: &std::path::Path) -> String {
    let s = path.to_string_lossy();
    let s = nt_separators(&s);
    if s.starts_with(r"\??\") {
        return s.into_owned();
    }
    let trimmed = s.strip_prefix(r"\\?\").unwrap_or(&s);
    format!(r"\??\{trimmed}")
}

/// Like [`nt_symbolic_link_target_for_win32_path`], but resolves the
/// leading DOS drive letter to its **NT device name** (e.g.
/// `C:\Users\u\branches\7` → `\Device\HarddiskVolume3\Users\u\branches\7`).
///
/// # Why the `\??\` form is not safe as a device-map target
///
/// `\??\` is not a fixed directory: the object manager resolves it
/// against the **calling process's device map**.  Inside the sandboxed
/// child that map is the private directory we just installed, so a
/// target of `\??\C:\…` is re-resolved through our own redirects.  When
/// the workspace drive and the drive hosting the AgentHarborFS mount are the
/// same letter (very common — a workspace under `%TEMP%` on `C:` with
/// the mount under `%LOCALAPPDATA%`, also on `C:`), `C:` → `\??\C:\…`
/// is a self-referential loop and every open through the redirected
/// drive fails (`STATUS_OBJECT_NAME_INVALID` / name-resolution
/// recursion) instead of reaching the overlay.
///
/// Resolving the drive letter **in the launcher**, where `\??\` still
/// means the global/session DOS namespace, pins the target to a
/// device-absolute path that no per-process map can reinterpret.
///
/// Falls back to the `\??\` form when the drive cannot be resolved
/// (`QueryDosDeviceW` failure, UNC path, or a non-Windows build), which
/// preserves the previous behavior rather than failing the launch.
///
/// Forward slashes in `path` are folded to `\` before the device prefix
/// is pasted on — see [`nt_separators`].
pub fn nt_device_target_for_win32_path(path: &std::path::Path) -> String {
    nt_device_target_with_resolver(path, query_dos_device)
}

/// Pure composition core of [`nt_device_target_for_win32_path`], with the
/// `QueryDosDeviceW` lookup injected so the string algebra can be tested
/// on every platform (and without depending on which volume the test
/// host happens to mount where).
fn nt_device_target_with_resolver(
    path: &std::path::Path,
    resolve: impl Fn(&str) -> Option<String>,
) -> String {
    let raw = path.to_string_lossy();
    // Normalize BEFORE any prefix stripping: `//?/C:/x` is a valid Win32
    // spelling of the verbatim prefix, and would otherwise slip past the
    // `\\?\` strip and be treated as a UNC-ish path with no drive letter.
    let s = nt_separators(&raw);
    let trimmed = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let trimmed = trimmed.strip_prefix(r"\??\").unwrap_or(trimmed);
    let bytes = trimmed.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return nt_symbolic_link_target_for_win32_path(path);
    }
    let drive = format!("{}:", (bytes[0] as char).to_ascii_uppercase());
    let rest = &trimmed[2..];
    match resolve(&drive) {
        Some(device) => {
            let device = device.trim_end_matches('\\');
            format!("{device}{rest}")
        }
        None => nt_symbolic_link_target_for_win32_path(path),
    }
}

/// Resolve a DOS drive letter (`"C:"`) to its NT device name
/// (`"\Device\HarddiskVolume3"`) using `QueryDosDeviceW`.
#[cfg(windows)]
fn query_dos_device(drive: &str) -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::QueryDosDeviceW;
    let name: Vec<u16> = drive.encode_utf16().chain(std::iter::once(0)).collect();
    let mut buf: Vec<u16> = vec![0; 1024];
    let len = unsafe { QueryDosDeviceW(name.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    if len == 0 {
        return None;
    }
    // The buffer is a NUL-separated, double-NUL-terminated list; the
    // first entry is the current target.
    let end = buf.iter().position(|&c| c == 0).unwrap_or(0);
    if end == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..end]))
}

#[cfg(not(windows))]
fn query_dos_device(_drive: &str) -> Option<String> {
    None
}

/// Internal: a generic per-process device-map plan applied right before
/// the suspended child is resumed.  Both [`InterposeSafetyNet`] and
/// [`WinFspOverlayDeviceMap`] convert to this for the inner runner.
#[cfg(windows)]
#[derive(Debug)]
struct ResolvedDeviceMap<'a> {
    drive: &'a str,
    target: &'a str,
    session_id: &'a str,
    diag_label: &'static str,
}

#[cfg(windows)]
impl<'a> ResolvedDeviceMap<'a> {
    fn from_safety_net(plan: &'a InterposeSafetyNet) -> Self {
        Self {
            drive: &plan.drive,
            target: &plan.unreachable_target,
            session_id: &plan.session_id,
            diag_label: "AgentHarborFS interpose safety-net",
        }
    }
}

/// Read a drive letter's volume identity — the GUID form and the NT device
/// path — from the **launcher's** namespace, i.e. before any redirect.
///
/// `drive` is the `"D:"` spelling the device-map plans carry. Returns `None`
/// when either query fails; the caller degrades rather than publishing a
/// half-known identity (see [`ah_win_device_map::format_drive_volume_identities`]).
///
/// * `GetVolumeNameForVolumeMountPointW` wants the mount point WITH a
///   trailing backslash (`D:\`) and yields `\\?\Volume{…}\`; the trailing
///   backslash is the volume root, so it is stripped here and the consumer
///   re-attaches the remainder of the path.
///   <https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-getvolumenameforvolumemountpointw>
/// * `QueryDosDeviceW` wants the drive WITHOUT one (`D:`) and yields a
///   sequence of NUL-terminated names whose first entry is canonical.
///   <https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-querydosdevicew>
#[cfg(windows)]
fn resolve_drive_volume_identity(drive: &str) -> Option<ah_win_device_map::DriveVolumeIdentity> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::{
        GetVolumeNameForVolumeMountPointW, QueryDosDeviceW,
    };

    let letter = drive.chars().next().filter(|c| c.is_ascii_alphabetic())?.to_ascii_uppercase();

    let wide = |s: String| -> Vec<u16> {
        std::ffi::OsStr::new(&s).encode_wide().chain(std::iter::once(0)).collect()
    };

    let mount_point = wide(format!("{letter}:\\"));
    let mut guid_buf = vec![0u16; 260];
    // SAFETY: `mount_point` is NUL-terminated and outlives the call; the
    // output buffer length is passed in wide characters as documented.
    let ok = unsafe {
        GetVolumeNameForVolumeMountPointW(
            mount_point.as_ptr(),
            guid_buf.as_mut_ptr(),
            guid_buf.len() as u32,
        )
    };
    if ok == 0 {
        return None;
    }
    let nul = guid_buf.iter().position(|&c| c == 0).unwrap_or(guid_buf.len());
    let guid_form = std::ffi::OsString::from_wide(&guid_buf[..nul])
        .to_string_lossy()
        .trim_end_matches('\\')
        .to_string();

    let dos_name = wide(format!("{letter}:"));
    let mut nt_buf = vec![0u16; 1024];
    // SAFETY: as above.
    let written =
        unsafe { QueryDosDeviceW(dos_name.as_ptr(), nt_buf.as_mut_ptr(), nt_buf.len() as u32) };
    if written == 0 {
        return None;
    }
    let first_nul = nt_buf.iter().position(|&c| c == 0).unwrap_or(nt_buf.len());
    let nt_form = std::ffi::OsString::from_wide(&nt_buf[..first_nul])
        .to_string_lossy()
        .into_owned();

    if guid_form.is_empty() || nt_form.is_empty() {
        return None;
    }
    Some(ah_win_device_map::DriveVolumeIdentity {
        drive_letter: letter,
        guid_form,
        nt_form,
    })
}

/// Run a command inside a Job Object container and return its exit code.
///
/// Convenience wrapper for the no-DLL-injection case. Equivalent to
/// `run_in_job_object_with_dlls(command, working_dir, env_vars, &[])`.
///
/// Originally this function spawned management processes
/// (`ah tui acp-client`) which deliberately ran without API hooks so
/// the supervisor's named-pipe IPC and process orchestration aren't
/// intercepted. Workloads that DO want interpose hooks (AgentHarborFS
/// CoW overlay, command tracing, etc.) must use
/// `run_in_job_object_with_dlls` and pass the relevant DLL paths.
pub fn run_in_job_object(
    command: &[String],
    working_dir: &std::path::Path,
    env_vars: &[(String, String)],
) -> Result<i32, String> {
    run_in_job_object_with_dlls_and_safety_net(command, working_dir, env_vars, &[], None)
}

/// Run a command inside a Job Object container with optional DLL injection.
///
/// Steps:
/// 1. Create a Job Object with `KILL_ON_JOB_CLOSE`.
/// 2. Spawn the process suspended — via `DetourCreateProcessWithDllsW`
///    when `inject_dlls` is non-empty, falling back to plain
///    `CreateProcessW` when no DLLs are requested.
/// 3. Assign the process to the Job Object.
/// 4. Resume and wait for completion.
///
/// Each path in `inject_dlls` must point to a real `.dll` on disk; the
/// path is converted to a C string and passed to Detours, which loads
/// the DLL into the child during process initialization and runs its
/// `DllMain`. Failure to load any DLL aborts the spawn with the OS
/// error from `DetourCreateProcessWithDllsW`.
///
/// On non-Windows platforms, returns an error.
pub fn run_in_job_object_with_dlls(
    command: &[String],
    working_dir: &std::path::Path,
    env_vars: &[(String, String)],
    inject_dlls: &[&std::path::Path],
) -> Result<i32, String> {
    run_in_job_object_with_dlls_and_safety_net(command, working_dir, env_vars, inject_dlls, None)
}

/// Like [`run_in_job_object_with_dlls`], with the workload created under the
/// restricted token of `hiding` ([`state_hiding::prepare`]), so the kernel
/// denies it Agent Harbor's sensitive state
/// (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.3.1). Every process
/// the workload creates inherits the token.
pub fn run_in_job_object_with_dlls_hiding_state(
    command: &[String],
    working_dir: &std::path::Path,
    env_vars: &[(String, String)],
    inject_dlls: &[&std::path::Path],
    hiding: &state_hiding::PreparedHiding,
) -> Result<i32, String> {
    #[cfg(windows)]
    let device_maps: Vec<ResolvedDeviceMap<'_>> = Vec::new();
    #[cfg(not(windows))]
    let device_maps: Vec<()> = Vec::new();
    run_in_job_object_with_dlls_and_device_map(
        command,
        working_dir,
        env_vars,
        inject_dlls,
        &device_maps,
        Some(hiding),
    )
}

/// Like [`run_in_job_object_with_dlls`] but additionally installs a
/// per-process device map on the suspended child (before
/// `ResumeThread`) that redirects `safety_net.drive` to
/// `safety_net.unreachable_target`.
///
/// This is the **belt-and-suspenders safety net** for
/// `agentharborfs-interpose` mode (M4 of `Windows-Interpose-Parity`):
/// subst is NOT the primary isolation mechanism — the shim's hook
/// coverage is.  If subst were primary we'd be in WinFsp mode.  See
/// [`InterposeSafetyNet`] for the rationale.
///
/// When `safety_net` is `None`, behaves identically to
/// `run_in_job_object_with_dlls`.
pub fn run_in_job_object_with_dlls_and_safety_net(
    command: &[String],
    working_dir: &std::path::Path,
    env_vars: &[(String, String)],
    inject_dlls: &[&std::path::Path],
    safety_net: Option<&InterposeSafetyNet>,
) -> Result<i32, String> {
    #[cfg(windows)]
    let device_maps: Vec<ResolvedDeviceMap<'_>> = safety_net
        .map(|plan| vec![ResolvedDeviceMap::from_safety_net(plan)])
        .unwrap_or_default();
    #[cfg(not(windows))]
    let device_maps: Vec<()> = {
        let _ = safety_net;
        Vec::new()
    };
    run_in_job_object_with_dlls_and_device_map(
        command,
        working_dir,
        env_vars,
        inject_dlls,
        &device_maps,
        None,
    )
}

/// Like [`run_in_job_object_with_dlls`] but additionally installs a
/// per-process device map on the suspended child (before
/// `ResumeThread`) that redirects `overlay.drive` to
/// `overlay.overlay_target` — the NT-object form of the AgentHarborFS branch
/// root inside the WinFsp mount.  The child then sees its workspace at
/// the original host path (e.g. `D:\ah\dev\agent-harbor`) and every
/// I/O routes through the WinFsp overlay.  See
/// `specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md` and
/// [`WinFspOverlayDeviceMap`].
///
/// When `overlay` is `None`, behaves identically to
/// `run_in_job_object_with_dlls`.
pub fn run_in_job_object_with_dlls_and_winfsp_overlay(
    command: &[String],
    working_dir: &std::path::Path,
    env_vars: &[(String, String)],
    inject_dlls: &[&std::path::Path],
    overlay: Option<&WinFspOverlayDeviceMap>,
) -> Result<i32, String> {
    #[cfg(windows)]
    let device_maps: Vec<ResolvedDeviceMap<'_>> = match overlay {
        Some(plan) => plan
            .drives
            .iter()
            .map(|d| ResolvedDeviceMap {
                drive: &d.drive,
                target: &d.overlay_target,
                session_id: &plan.session_id,
                diag_label: "AgentHarborFS WinFsp overlay",
            })
            .collect(),
        None => Vec::new(),
    };
    #[cfg(not(windows))]
    let device_maps: Vec<()> = {
        let _ = overlay;
        Vec::new()
    };
    run_in_job_object_with_dlls_and_device_map(
        command,
        working_dir,
        env_vars,
        inject_dlls,
        &device_maps,
        None,
    )
}

/// Inner runner shared by [`run_in_job_object_with_dlls_and_safety_net`]
/// and [`run_in_job_object_with_dlls_and_winfsp_overlay`].
///
/// On Windows the `device_map` is a [`ResolvedDeviceMap`] that is
/// installed on the child between `CreateProcessW (CREATE_SUSPENDED)`
/// and `ResumeThread`.  On other platforms the parameter is bound to
/// `Option<()>` so this function compiles to the same error path as
/// the legacy job-object stub.
#[cfg(windows)]
fn run_in_job_object_with_dlls_and_device_map(
    command: &[String],
    working_dir: &std::path::Path,
    env_vars: &[(String, String)],
    inject_dlls: &[&std::path::Path],
    device_maps: &[ResolvedDeviceMap<'_>],
    hiding: Option<&state_hiding::PreparedHiding>,
) -> Result<i32, String> {
    if command.is_empty() {
        return Err("No command specified".to_string());
    }

    {
        use std::ffi::{CString, c_void};
        use windows_sys::Win32::Foundation::{
            CloseHandle, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
        };
        use windows_sys::Win32::System::Console::{
            GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
        };
        use windows_sys::Win32::System::Threading::{
            CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, GetExitCodeProcess,
            PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOW,
            TerminateProcess, WaitForSingleObject,
        };

        // Create Job Object
        let job_config = job_object::JobObjectConfig::default();
        let job_name = format!("ah-sandbox-run-{}", std::process::id());
        let job = job_object::JobObjectContainer::create(&job_name, &job_config)
            .map_err(|e| format!("Failed to create Job Object: {e}"))?;

        // Build command line string
        let mut cmd_line = String::new();
        for (i, arg) in command.iter().enumerate() {
            if i > 0 {
                cmd_line.push(' ');
            }
            if arg.contains(' ') || arg.contains('"') {
                cmd_line.push('"');
                cmd_line.push_str(&arg.replace('"', "\\\""));
                cmd_line.push('"');
            } else {
                cmd_line.push_str(arg);
            }
        }
        let mut cmd_wide: Vec<u16> = cmd_line.encode_utf16().chain(std::iter::once(0)).collect();

        let cwd_wide: Vec<u16> =
            working_dir.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();

        // Build environment block from provided env_vars.
        let mut sorted_env: Vec<(String, String)> = env_vars.to_vec();

        // Hand the private device-map directory's NT object path to the
        // sandbox so every process inside it can bind the map to ITSELF.
        //
        // This is not a convenience: `NtSetInformationProcess(
        // ProcessDeviceMap)` applies to exactly one process and is NOT
        // inherited by its children (see `ah_win_device_map`'s module docs
        // for the citation and the measurement). Binding only the child we
        // launch therefore covers the shell and nothing the shell runs —
        // which is the entire workload. The AgentHarborFS interpose shim,
        // which Detours propagates into every descendant, re-binds the map
        // from its DLL entry point, i.e. before any of the new process's own
        // code executes. Re-binding from the outside instead (on a
        // job-object new-process notification) cannot be race-free: by the
        // time an external watcher learns a process exists, it has run.
        //
        // The variable is REPLACED, never merged: `env_vars` is often
        // `std::env::vars()` from a parent that may itself be inside a
        // sandbox, and inheriting a stale directory name would bind the
        // child to the wrong session's map. When there is no device map we
        // strip the variable for the same reason.
        sorted_env.retain(|(key, _)| {
            !key.eq_ignore_ascii_case(device_map_per_process::ENV_DEVICE_MAP_DIRECTORY)
        });
        // The published name is the ABSOLUTE object-namespace path, not the
        // `\??\…` form the launcher creates the directory under. `\??` is
        // rewritten per-process by the object manager — to the reader's own
        // device map if it has one — so a `\??\…` name means something
        // different in a process that has already bound the map (the
        // top-level child, which we bind below) than in one that has not.
        // See `ah_win_device_map::absolute_device_map_directory`.
        //
        // All plans in `device_maps` share one session id and therefore one
        // private directory (see the loop below), so the first is
        // representative.
        if let Some(plan) = device_maps.first() {
            let directory = device_map_per_process::sandbox_device_map_directory(plan.session_id)
                .map_err(|e| {
                format!(
                    "{label} directory name invalid: {e}",
                    label = plan.diag_label
                )
            })?;
            let published =
                ah_win_device_map::absolute_device_map_directory(&directory).map_err(|e| {
                    format!(
                        "{label}: cannot resolve {directory} to an absolute NT \
                         object path: {e}",
                        label = plan.diag_label
                    )
                })?;
            sorted_env.push((
                device_map_per_process::ENV_DEVICE_MAP_DIRECTORY.to_string(),
                published,
            ));
        }

        // Session-owned drive-letter aliases (`Local-Sandboxing-on-Windows.md`
        // § 1.2 / § 5.8, Windows-Sandbox-Transparency M5). A `subst` or
        // `DefineDosDevice` inside the sandbox becomes an entry in the private
        // directory above, owned by the SESSION — this broker holds it, the
        // same way `_device_map_guards` below holds the launcher's own
        // entries, until the job has drained and this scope ends. The shim
        // reaches the broker through the published pipe name; the letters
        // redirected here are reserved. Without a private map (net OFF) there
        // is no broker and the shim refuses aliases (§ 2.1).
        //
        // Not fatal: if the broker cannot start, the session runs with
        // aliases refused, which is the fail-closed outcome.
        //
        // REPLACED, never merged, like the directory: an inherited pipe
        // would hand this session's aliases to another session's broker.
        sorted_env.retain(|(key, _)| {
            !key.eq_ignore_ascii_case(ah_win_device_map::alias::ENV_ALIAS_BROKER_PIPE)
                && !key.eq_ignore_ascii_case(ah_win_device_map::alias::ENV_ALIAS_GENERATION)
        });
        let _alias_broker = match device_maps.first() {
            Some(plan) => {
                let reserved: Vec<&str> = device_maps.iter().map(|p| p.drive).collect();
                let started = device_map_per_process::sandbox_device_map_directory(plan.session_id)
                    .map_err(|e| e.to_string())
                    .and_then(|directory| {
                        // SAFETY: `job` is the live job object created above,
                        // which outlives this call.
                        unsafe {
                            drive_alias_broker::DriveAliasBroker::start(
                                &directory,
                                &reserved,
                                job.handle(),
                            )
                        }
                    });
                match started {
                    Ok(broker) => {
                        sorted_env.push((
                            ah_win_device_map::alias::ENV_ALIAS_BROKER_PIPE.to_string(),
                            broker.pipe_name().to_string(),
                        ));
                        sorted_env.push((
                            ah_win_device_map::alias::ENV_ALIAS_GENERATION.to_string(),
                            broker.generation_name().to_string(),
                        ));
                        Some(broker)
                    }
                    Err(e) => {
                        tracing::warn!(
                            target: "ah::sandbox::windows",
                            error = %e,
                            "drive-letter aliases (subst / DefineDosDevice) will be refused \
                             in this session: the alias broker did not start"
                        );
                        None
                    }
                }
            }
            None => None,
        };

        // Publish each redirected drive's PRE-redirect volume identity.
        //
        // Redirecting a drive letter makes that letter stop naming a volume
        // root, so nothing inside the sandbox can answer "which volume is
        // `D:`?" any more: `GetVolumeNameForVolumeMountPointW("D:\")`
        // resolves through the caller's own device map, which is exactly the
        // thing we replaced. Measured inside a sandbox — `mountvol D: /L`
        // reports "Incorrect function." while `mountvol C: /L` on the
        // un-redirected drive returns its `\\?\Volume{…}\` name.
        //
        // This launcher runs before and outside the redirect, so it is the
        // only place the real identity can be read. The consumer is the
        // AgentHarborFS interpose shim's `GetFinalPathNameByHandleW` hook,
        // which must report the `VOLUME_NAME_GUID` / `VOLUME_NAME_NT` forms
        // of a workspace path in the workspace-side spelling — the same
        // reason it reports the DOS form as `\\?\D:\…` instead of the
        // branch's backing path. Without this the hook fails those two
        // forms with `ERROR_GEN_FAILURE`, which is what
        // `e2e_windows_sandbox_interpose_get_final_path_honors_all_flag_variants`
        // observed once the device map started covering descendants
        // (`9d5735213`): the probe is a grandchild of the launcher, and
        // before that commit it resolved `D:` to the host volume itself.
        //
        // REPLACED, never merged, for the same reason as the directory
        // above: an inherited value from an enclosing sandbox would describe
        // the wrong drives.
        sorted_env.retain(|(key, _)| {
            !key.eq_ignore_ascii_case(ah_win_device_map::ENV_DRIVE_VOLUME_IDENTITIES)
        });
        if !device_maps.is_empty() {
            let identities: Vec<ah_win_device_map::DriveVolumeIdentity> = device_maps
                .iter()
                .filter_map(|plan| resolve_drive_volume_identity(plan.drive))
                .collect();
            let encoded = ah_win_device_map::format_drive_volume_identities(&identities);
            if encoded.is_empty() {
                // Not fatal: only the two non-DOS `GetFinalPathNameByHandleW`
                // forms depend on it, and the shim reports a clean
                // ERROR_GEN_FAILURE for those rather than inventing a path.
                tracing::warn!(
                    target: "ah::sandbox::windows",
                    drives = ?device_maps.iter().map(|p| p.drive).collect::<Vec<_>>(),
                    "could not resolve the volume identity of any redirected \
                     drive; GetFinalPathNameByHandleW's VOLUME_NAME_GUID / \
                     VOLUME_NAME_NT forms will fail inside the sandbox"
                );
            } else {
                sorted_env.push((
                    ah_win_device_map::ENV_DRIVE_VOLUME_IDENTITIES.to_string(),
                    encoded,
                ));
            }
        }

        sorted_env.sort_by(|(a, _), (b, _)| a.to_ascii_uppercase().cmp(&b.to_ascii_uppercase()));

        let mut env_block: Vec<u16> = Vec::new();
        for (key, value) in &sorted_env {
            let entry = format!("{key}={value}");
            env_block.extend(entry.encode_utf16());
            env_block.push(0);
        }
        env_block.push(0);

        // Get parent standard handles for inheritance
        let h_stdin = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        let h_stdout = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
        let h_stderr = unsafe { GetStdHandle(STD_ERROR_HANDLE) };

        for &h in &[h_stdin, h_stdout, h_stderr] {
            if !h.is_null() && h != INVALID_HANDLE_VALUE {
                unsafe {
                    SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
                }
            }
        }

        let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        si.dwFlags = STARTF_USESTDHANDLES;
        si.hStdInput = h_stdin;
        si.hStdOutput = h_stdout;
        si.hStdError = h_stderr;
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

        let create_flags = CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT;

        // Materialize each DLL path as a UTF-8 C string. CStrings own the
        // backing buffer; we hand Detours raw `*const i8` pointers into
        // those buffers, so the CStrings must outlive the
        // `DetourCreateProcessWithDllsW` call (held in `_dll_cstrings`).
        let mut _dll_cstrings: Vec<CString> = Vec::with_capacity(inject_dlls.len());
        let mut dll_ptrs: Vec<*const i8> = Vec::with_capacity(inject_dlls.len());
        for dll in inject_dlls {
            let bytes = dll.to_string_lossy().into_owned();
            let cstr = CString::new(bytes)
                .map_err(|e| format!("Invalid DLL path {}: {e}", dll.display()))?;
            dll_ptrs.push(cstr.as_ptr());
            _dll_cstrings.push(cstr);
        }

        // The workload's token: the restricted token of the state hiding
        // (`state_hiding`, `Local-Sandboxing-on-Windows.md` § 5.3.1) when
        // the launch carries one, else the launcher's own.
        let primary_token = hiding.map(|h| h.primary_token());

        let api_name;
        let result = if dll_ptrs.is_empty() && primary_token.is_some() {
            api_name = "CreateProcessAsUserW";
            // SAFETY: as for `CreateProcessW` below; the token is a
            // restricted copy of this process's primary token, which
            // `CreateProcessAsUserW` accepts without
            // `SeAssignPrimaryTokenPrivilege`.
            unsafe {
                windows_sys::Win32::System::Threading::CreateProcessAsUserW(
                    primary_token.unwrap_or(std::ptr::null_mut()),
                    std::ptr::null(),
                    cmd_wide.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1, // bInheritHandles = TRUE
                    create_flags,
                    env_block.as_ptr() as *const c_void,
                    cwd_wide.as_ptr(),
                    &si,
                    &mut pi,
                )
            }
        } else if dll_ptrs.is_empty() {
            api_name = "CreateProcessW";
            unsafe {
                CreateProcessW(
                    std::ptr::null(),
                    cmd_wide.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1, // bInheritHandles = TRUE
                    create_flags,
                    env_block.as_ptr() as *const c_void,
                    cwd_wide.as_ptr(),
                    &si,
                    &mut pi,
                )
            }
        } else {
            api_name = "DetourCreateProcessWithDllsW";
            // Link to Detours statically (the agentharborfs-winfsp-host build
            // also pulls Detours; vendored via third_party/detours).
            #[link(name = "detours", kind = "static")]
            unsafe extern "system" {
                fn DetourCreateProcessWithDllsW(
                    lpApplicationName: *const u16,
                    lpCommandLine: *mut u16,
                    lpProcessAttributes: *const c_void,
                    lpThreadAttributes: *const c_void,
                    bInheritHandles: i32,
                    dwCreationFlags: u32,
                    lpEnvironment: *const c_void,
                    lpCurrentDirectory: *const u16,
                    lpStartupInfo: *const STARTUPINFOW,
                    lpProcessInformation: *mut PROCESS_INFORMATION,
                    nDlls: u32,
                    rlpDlls: *mut *const i8,
                    pfCreateProcessW: *const c_void,
                ) -> i32;
            }
            unsafe {
                DetourCreateProcessWithDllsW(
                    std::ptr::null(),
                    cmd_wide.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1, // bInheritHandles = TRUE
                    create_flags,
                    env_block.as_ptr() as *const c_void,
                    cwd_wide.as_ptr(),
                    &si,
                    &mut pi,
                    dll_ptrs.len() as u32,
                    dll_ptrs.as_mut_ptr(),
                    match primary_token {
                        // Detours creates the process through this routine,
                        // which reads the token set just above on this thread.
                        Some(token) => {
                            restricted_spawn::set_token(token);
                            restricted_spawn::create_process_as_user as *const c_void
                        }
                        None => std::ptr::null(),
                    },
                )
            }
        };
        restricted_spawn::set_token(std::ptr::null_mut());

        if result == 0 {
            return Err(format!(
                "{api_name} failed: {}",
                std::io::Error::last_os_error()
            ));
        }

        // Assign to Job Object before resuming
        if let Err(e) = unsafe { job.assign_process(pi.hProcess) } {
            unsafe {
                TerminateProcess(pi.hProcess, 1);
                CloseHandle(pi.hProcess);
                CloseHandle(pi.hThread);
            }
            return Err(format!("Failed to assign to Job Object: {e}"));
        }

        // Optional per-process device map applied to the suspended child
        // before ResumeThread.  Two modes share this code path:
        //
        // - **Interpose safety-net** (`agentharborfs-interpose` mode): redirects
        //   the workspace's drive letter to an unreachable NT target so
        //   any syscall that escapes the shim's hook coverage fails
        //   closed.  Subst is NOT the primary isolation mechanism —
        //   the shim's coverage is.
        //
        // - **WinFsp overlay redirect** (`agentharborfs` / WinFsp mode):
        //   redirects the workspace's drive letter to the AgentHarborFS branch
        //   root in NT-object form.  Subst IS the primary mechanism here:
        //   the child sees its CWD at the original host path and the
        //   kernel routes every I/O through the WinFsp overlay.  See
        //   `specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`.
        // Install every drive-letter symlink in the shared private
        // device-map directory.  All entries share the same session_id
        // (and therefore the same directory) — the directory creation
        // is idempotent (OBJ_OPENIF), and `replace_drive_symlink` only
        // touches the named drive, so multiple iterations accumulate
        // distinct drive symlinks in one directory.  The final
        // `apply_device_map_to_pid` call (inside `apply_launch_device_map`)
        // is idempotent too; the last one is the one that sticks.
        //
        // LIFETIME (this is load-bearing, see
        // `device_map_per_process::DeviceMapHandles`): the private
        // directory and every drive symlink are *temporary* NT objects.
        // The object manager unlinks a temporary object's name as soon
        // as its last handle closes, so the guards returned below must
        // stay alive until the child has exited — otherwise the map is
        // empty by the time the child resumes and every drive letter
        // falls through the shadow directory to the real host volume.
        // `_device_map_guards` is dropped at the end of this block,
        // i.e. after `WaitForSingleObject`, which both keeps the map
        // live for exactly the child's lifetime and guarantees the
        // objects are reclaimed afterwards (no leak, even on panic).
        let mut _device_map_guards: Vec<device_map_per_process::DeviceMapHandles> =
            Vec::with_capacity(device_maps.len());
        for plan in device_maps.iter() {
            let directory =
                match device_map_per_process::sandbox_device_map_directory(plan.session_id) {
                    Ok(d) => d,
                    Err(e) => {
                        unsafe {
                            TerminateProcess(pi.hProcess, 1);
                            CloseHandle(pi.hProcess);
                            CloseHandle(pi.hThread);
                        }
                        return Err(format!(
                            "{label} directory name invalid: {e}",
                            label = plan.diag_label
                        ));
                    }
                };
            let apply_plan = device_map_per_process::DeviceMapLaunchPlan {
                editor_pid: pi.dwProcessId,
                directory,
                drive: plan.drive.to_string(),
                target: plan.target.to_string(),
            };
            match device_map_per_process::apply_launch_device_map(&apply_plan) {
                Ok((_report, guard)) => _device_map_guards.push(guard),
                Err(e) => {
                    unsafe {
                        TerminateProcess(pi.hProcess, 1);
                        CloseHandle(pi.hProcess);
                        CloseHandle(pi.hThread);
                    }
                    return Err(format!(
                        "Failed to install {label} device map \
                         (drive={drive}, target={target}): {e}",
                        label = plan.diag_label,
                        drive = plan.drive,
                        target = plan.target,
                    ));
                }
            }
        }

        // § 5.8 fail-closed architecture gate: the child was created
        // suspended, so verify — before it runs — that it executes as a
        // machine the shim can be injected into. A foreign-architecture
        // child (WOW64 x86, ARM64/ARM64EC) can be confined by neither the
        // hooks nor the device map, so refuse to run it rather than let it
        // reach the host workspace. `_device_map_guards` is dropped on the
        // early return, reclaiming the map objects.
        if let Err(reason) = unsafe { crate::child_arch::confirm_child_is_confinable(pi.hProcess) }
        {
            unsafe {
                TerminateProcess(pi.hProcess, 1);
                CloseHandle(pi.hThread);
                CloseHandle(pi.hProcess);
            }
            return Err(format!(
                "refusing to launch an unconfinable process: {reason}\n\
                 Run the real (native) executable directly instead of a \
                 cross-architecture one."
            ));
        }

        unsafe {
            ResumeThread(pi.hThread);
            CloseHandle(pi.hThread);
        }

        // Wait for process to complete
        let wait_result = unsafe { WaitForSingleObject(pi.hProcess, u32::MAX) };

        let exit_code = if wait_result == 0 {
            // WAIT_OBJECT_0
            let mut code: u32 = 0;
            unsafe {
                GetExitCodeProcess(pi.hProcess, &mut code);
            }
            code as i32
        } else {
            -1
        };

        unsafe {
            CloseHandle(pi.hProcess);
        }

        // The command is done; reap the rest of its tree NOW rather than
        // when `job` is dropped. Dropping the kill-on-close job only starts
        // termination, and callers clean up right after this returns — the
        // AgentHarborFS interpose teardown removes the session backstore, and
        // a background process of the tree still holding a file in it open
        // without FILE_SHARE_DELETE made that removal fail (silently, under
        // the old `TempDir`), leaking the whole backstore.
        match job.terminate_and_wait_empty(JOB_DRAIN_TIMEOUT) {
            Ok(true) => {}
            Ok(false) => tracing::warn!(
                timeout_ms = JOB_DRAIN_TIMEOUT.as_millis() as u64,
                "sandbox job still has live processes after TerminateJobObject;                  cleanup that follows may find their files still open"
            ),
            Err(e) => tracing::warn!(error = %e, "could not drain the sandbox job"),
        }

        Ok(exit_code)
    }
}

/// How long [`run_in_job_object_with_dlls_and_device_map`] waits for the
/// sandbox job to drain after the command exits.
#[cfg(windows)]
const JOB_DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// The `pfCreateProcessW` routine `DetourCreateProcessWithDllsW` creates a
/// hidden-state workload with: `CreateProcessAsUserW` under the token the
/// launching thread set. Detours calls it synchronously on that thread.
#[cfg(windows)]
mod restricted_spawn {
    use std::cell::Cell;
    use std::ffi::c_void;

    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::System::Threading::{
        CreateProcessAsUserW, PROCESS_INFORMATION, STARTUPINFOW,
    };
    use windows_sys::core::{BOOL, PCWSTR, PWSTR};

    thread_local! {
        static TOKEN: Cell<HANDLE> = const { Cell::new(std::ptr::null_mut()) };
    }

    /// Set (or, with null, clear) the token of this thread's next creation.
    pub(super) fn set_token(token: HANDLE) {
        TOKEN.with(|cell| cell.set(token));
    }

    /// `CreateProcessW`'s signature, creating under this thread's token.
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe extern "system" fn create_process_as_user(
        application: PCWSTR,
        command_line: PWSTR,
        process_attributes: *const SECURITY_ATTRIBUTES,
        thread_attributes: *const SECURITY_ATTRIBUTES,
        inherit_handles: BOOL,
        creation_flags: u32,
        environment: *const c_void,
        current_directory: PCWSTR,
        startup_info: *const STARTUPINFOW,
        process_information: *mut PROCESS_INFORMATION,
    ) -> BOOL {
        let token = TOKEN.with(Cell::get);
        if token.is_null() {
            // Never fall back to the launcher's own token; say why the
            // creation failed.
            // SAFETY: sets this thread's last-error value only.
            unsafe {
                windows_sys::Win32::Foundation::SetLastError(
                    windows_sys::Win32::Foundation::ERROR_INVALID_HANDLE,
                )
            };
            return 0;
        }
        // SAFETY: the arguments are Detours' pass-through of the caller's
        // `DetourCreateProcessWithDllsW` arguments; `token` is the restricted
        // primary token the caller holds for the duration of the call.
        unsafe {
            CreateProcessAsUserW(
                token,
                application,
                command_line,
                process_attributes,
                thread_attributes,
                inherit_handles,
                creation_flags,
                environment,
                current_directory,
                startup_info,
                process_information,
            )
        }
    }
}

/// Non-Windows stub: matches the safety-net runner's prior behavior so
/// the public callers compile on Linux/macOS while remaining a clear
/// error.
#[cfg(not(windows))]
fn run_in_job_object_with_dlls_and_device_map(
    _command: &[String],
    working_dir: &std::path::Path,
    env_vars: &[(String, String)],
    inject_dlls: &[&std::path::Path],
    _device_maps: &[()],
    hiding: Option<&state_hiding::PreparedHiding>,
) -> Result<i32, String> {
    let _ = (working_dir, env_vars, inject_dlls, hiding);
    Err("Job Objects are only available on Windows".to_string())
}

#[async_trait]
impl SandboxProvider for WindowsSandboxProvider {
    async fn execute(&self, config: &SandboxExecRequest) -> ah_sandbox::Result<SandboxResult> {
        if config.command.is_empty() {
            return Err(ah_sandbox::Error::execution("No command specified"));
        }

        let session_id = format!("provider-{}", std::process::id());
        let job_name = format!("ah-sandbox-{}", session_id);

        #[cfg(windows)]
        {
            use std::ffi::{CString, c_void};
            use windows_sys::Win32::Foundation::{
                CloseHandle, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
            };
            use windows_sys::Win32::System::Console::{
                GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
            };
            use windows_sys::Win32::System::Threading::{
                CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, GetExitCodeProcess,
                PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOW,
                WaitForSingleObject,
            };

            let interpose_dll = self.find_interpose_dll();

            let job_config = job_object::JobObjectConfig::default();
            let job =
                job_object::JobObjectContainer::create(&job_name, &job_config).map_err(|e| {
                    ah_sandbox::Error::setup(format!("Failed to create Job Object: {e}"))
                })?;

            // Build command line string
            let mut cmd_line = String::new();
            for (i, arg) in config.command.iter().enumerate() {
                if i > 0 {
                    cmd_line.push(' ');
                }
                if arg.contains(' ') || arg.contains('"') {
                    cmd_line.push('"');
                    cmd_line.push_str(&arg.replace('"', "\\\""));
                    cmd_line.push('"');
                } else {
                    cmd_line.push_str(arg);
                }
            }

            let mut cmd_wide: Vec<u16> =
                cmd_line.encode_utf16().chain(std::iter::once(0)).collect();

            let cwd = config.working_dir.as_deref().unwrap_or_else(|| std::path::Path::new("."));
            let cwd_wide: Vec<u16> =
                cwd.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();

            // Build the child environment from an explicit allowlist
            // (NOT the full parent env). SECURITY: this mirrors the Linux
            // `--clearenv` path so supervisor secrets never reach the
            // untrusted agent. We assemble the caller's `config.env` plus
            // the interpose control vars, then hand them to
            // `env_policy::build_child_env` as the "extra vars" (which win
            // over the allowlisted essentials).
            let mut extra_vars: Vec<(String, String)> = config.env.clone();
            if interpose_dll.is_some() {
                extra_vars.retain(|(k, _)| !k.eq_ignore_ascii_case("AH_SANDBOX_SESSION_ID"));
                extra_vars.push(("AH_SANDBOX_SESSION_ID".to_string(), session_id.clone()));

                if !extra_vars.iter().any(|(k, _)| k.eq_ignore_ascii_case("AH_SANDBOX_NET_POLICY"))
                {
                    extra_vars.push((
                        "AH_SANDBOX_NET_POLICY".to_string(),
                        "loopback_only".to_string(),
                    ));
                }

                if !extra_vars
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("AH_SANDBOX_OVERLAY_DRIVE"))
                {
                    extra_vars.push(("AH_SANDBOX_OVERLAY_DRIVE".to_string(), String::new()));
                }
            }
            let env_vars = crate::env_policy::build_child_env_from_current(&extra_vars);

            let mut env_block: Vec<u16> = Vec::new();
            for (key, value) in &env_vars {
                let entry = format!("{key}={value}");
                env_block.extend(entry.encode_utf16());
                env_block.push(0);
            }
            env_block.push(0);

            // Get current standard handles to pass to the child process.
            let h_stdin = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
            let h_stdout = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
            let h_stderr = unsafe { GetStdHandle(STD_ERROR_HANDLE) };

            for &h in &[h_stdin, h_stdout, h_stderr] {
                if !h.is_null() && h != INVALID_HANDLE_VALUE {
                    unsafe {
                        SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
                    }
                }
            }

            let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
            si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
            si.dwFlags = STARTF_USESTDHANDLES;
            si.hStdInput = h_stdin;
            si.hStdOutput = h_stdout;
            si.hStdError = h_stderr;
            let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

            let create_flags = CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT;

            let result = if let Some(ref dll_path) = interpose_dll {
                #[link(name = "detours", kind = "static")]
                unsafe extern "system" {
                    fn DetourCreateProcessWithDllsW(
                        lpApplicationName: *const u16,
                        lpCommandLine: *mut u16,
                        lpProcessAttributes: *const c_void,
                        lpThreadAttributes: *const c_void,
                        bInheritHandles: i32,
                        dwCreationFlags: u32,
                        lpEnvironment: *const c_void,
                        lpCurrentDirectory: *const u16,
                        lpStartupInfo: *const STARTUPINFOW,
                        lpProcessInformation: *mut PROCESS_INFORMATION,
                        nDlls: u32,
                        rlpDlls: *mut *const i8,
                        pfCreateProcessW: *const c_void,
                    ) -> i32;
                }

                let dll_path_str = dll_path.to_string_lossy();
                let dll_cstring = CString::new(dll_path_str.as_bytes())
                    .map_err(|e| ah_sandbox::Error::execution(format!("Invalid DLL path: {e}")))?;
                let mut dll_ptrs: Vec<*const i8> = vec![dll_cstring.as_ptr()];

                unsafe {
                    DetourCreateProcessWithDllsW(
                        std::ptr::null(),
                        cmd_wide.as_mut_ptr(),
                        std::ptr::null(),
                        std::ptr::null(),
                        1, // bInheritHandles = TRUE
                        create_flags,
                        env_block.as_ptr() as *const c_void,
                        cwd_wide.as_ptr(),
                        &si,
                        &mut pi,
                        dll_ptrs.len() as u32,
                        dll_ptrs.as_mut_ptr(),
                        std::ptr::null(),
                    )
                }
            } else {
                unsafe {
                    CreateProcessW(
                        std::ptr::null(),
                        cmd_wide.as_mut_ptr(),
                        std::ptr::null(),
                        std::ptr::null(),
                        1, // bInheritHandles = TRUE
                        create_flags,
                        env_block.as_ptr() as *const c_void,
                        cwd_wide.as_ptr(),
                        &si,
                        &mut pi,
                    )
                }
            };

            if result == 0 {
                let api_name = if interpose_dll.is_some() {
                    "DetourCreateProcessWithDllsW"
                } else {
                    "CreateProcessW"
                };
                return Err(ah_sandbox::Error::execution(format!(
                    "{api_name} failed: {}",
                    std::io::Error::last_os_error()
                )));
            }

            // Assign to Job Object before resuming
            if let Err(e) = unsafe { job.assign_process(pi.hProcess) } {
                unsafe {
                    windows_sys::Win32::System::Threading::TerminateProcess(pi.hProcess, 1);
                    CloseHandle(pi.hProcess);
                    CloseHandle(pi.hThread);
                }
                return Err(ah_sandbox::Error::setup(format!(
                    "Failed to assign to Job Object: {e}"
                )));
            }

            unsafe {
                ResumeThread(pi.hThread);
                CloseHandle(pi.hThread);
            }

            // Wait for process to complete
            let wait_result = unsafe { WaitForSingleObject(pi.hProcess, u32::MAX) };

            let exit_code = if wait_result == 0 {
                // WAIT_OBJECT_0
                let mut code: u32 = 0;
                unsafe {
                    GetExitCodeProcess(pi.hProcess, &mut code);
                }
                code as i32
            } else {
                -1
            };

            unsafe {
                CloseHandle(pi.hProcess);
            }

            Ok(SandboxResult {
                exit_code,
                success: exit_code == 0,
            })
        }

        #[cfg(not(windows))]
        {
            let _ = (job_name, session_id);
            Err(ah_sandbox::Error::UnsupportedPlatform {
                platform: "non-windows".to_string(),
            })
        }
    }

    fn is_available() -> bool
    where
        Self: Sized,
    {
        cfg!(target_os = "windows")
    }
}

/// The launcher's side of the drive-volume-identity contract.
///
/// The defect these guard: once the per-process device map reached every
/// descendant (`9d5735213`), nothing inside a sandbox could resolve the
/// redirected drive letter's volume any more — a redirected letter stops
/// naming a volume root, so `GetVolumeNameForVolumeMountPointW` fails
/// (`mountvol D: /L` inside a sandbox reports "Incorrect function.").
/// The AgentHarborFS interpose shim's `GetFinalPathNameByHandleW` hook
/// consequently failed its `VOLUME_NAME_GUID` / `VOLUME_NAME_NT` forms
/// with `ERROR_GEN_FAILURE`. The launcher runs outside the redirect and
/// is the only place the real identity can be read.
#[cfg(all(test, windows))]
mod drive_volume_identity_tests {
    use super::resolve_drive_volume_identity;

    /// The system drive is never redirected by a sandbox launch, so it is
    /// always resolvable and makes a stable fixture for the resolver
    /// itself.
    fn system_drive() -> String {
        std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string())
    }

    #[test]
    fn resolves_a_real_drive_to_both_volume_forms() {
        let drive = system_drive();
        let identity = resolve_drive_volume_identity(&drive).unwrap_or_else(|| {
            panic!(
                "{drive} must resolve to a volume identity in the launcher's \
                 own namespace; if this fails the publication is silently \
                 empty and the sandbox loses GetFinalPathNameByHandleW's \
                 GUID / NT forms"
            )
        });
        let expected_letter = drive.chars().next().map(|c| c.to_ascii_uppercase()).unwrap_or('C');
        assert_eq!(identity.drive_letter, expected_letter);
        assert!(
            identity.guid_form.starts_with(r"\\?\Volume{"),
            "the GUID form must be the spelling the shim substitutes into a \
             path, got {}",
            identity.guid_form
        );
        assert!(
            !identity.guid_form.ends_with('\\'),
            "the trailing backslash IS the volume root and must be stripped so \
             the consumer can re-attach the rest of the path, got {}",
            identity.guid_form
        );
        assert!(
            identity.nt_form.starts_with(r"\Device\"),
            "the NT form must be an NT device path, got {}",
            identity.nt_form
        );
    }

    /// A letter with no volume behind it must report nothing rather than a
    /// half-known identity — the publisher drops such records, and the
    /// shim then falls back to its own query and fails cleanly.
    #[test]
    fn an_unassigned_drive_letter_resolves_to_nothing() {
        // Find a letter that is genuinely unused on this machine.
        let unused =
            ('D'..='Z').find(|letter| !std::path::Path::new(&format!("{letter}:\\")).exists());
        let Some(letter) = unused else {
            // Every letter is in use; the property is untestable here, and
            // returning is better than asserting something vacuous.
            return;
        };
        assert!(
            resolve_drive_volume_identity(&format!("{letter}:")).is_none(),
            "{letter}: has no volume, so no identity may be reported"
        );
    }

    /// Junk input is refused rather than probed.
    #[test]
    fn a_non_drive_spelling_is_refused() {
        for hostile in ["", ":", r"\\server\share", "1:"] {
            assert!(
                resolve_drive_volume_identity(hostile).is_none(),
                "{hostile:?} is not a drive letter"
            );
        }
    }
}

#[cfg(test)]
mod nt_target_tests {
    use super::nt_symbolic_link_target_for_win32_path;
    use std::path::Path;

    #[test]
    fn win32_path_gets_nt_prefix() {
        let s = nt_symbolic_link_target_for_win32_path(Path::new(r"C:\Users\u\foo"));
        assert_eq!(s, r"\??\C:\Users\u\foo");
    }

    #[test]
    fn verbatim_prefix_is_unwrapped() {
        let s = nt_symbolic_link_target_for_win32_path(Path::new(r"\\?\C:\Users\u\foo"));
        assert_eq!(s, r"\??\C:\Users\u\foo");
    }

    #[test]
    fn already_nt_form_is_idempotent() {
        let s = nt_symbolic_link_target_for_win32_path(Path::new(r"\??\C:\Users\u\foo"));
        assert_eq!(s, r"\??\C:\Users\u\foo");
    }

    // ── Forward-slash normalization at the Win32 → NT boundary ──────
    //
    // Regression for the malformed device-map target that a forward-slash
    // `AGENTHARBORFS_CONTROL_PATH` used to produce.  The `/` propagated from the
    // control path through the mount root and exec path into the branch
    // root, and the composed target came out as
    // `\Device\HarddiskVolume5/Users/...`.  `/` is not a separator in the
    // NT object namespace, so that string names a single non-existent
    // object under the volume device; the drive redirect resolved to
    // nothing and the sandboxed child died at image load with
    // `STATUS_DLL_NOT_FOUND` (0xC0000135).
    //
    // These use a stubbed drive resolver so the exact composed string is
    // asserted on every platform, rather than only where `QueryDosDeviceW`
    // happens to return a particular volume.

    use super::nt_device_target_with_resolver;

    fn stub_volume(_drive: &str) -> Option<String> {
        Some(r"\Device\HarddiskVolume5".to_string())
    }

    #[test]
    fn device_target_folds_forward_slashes_to_nt_separators() {
        let s = nt_device_target_with_resolver(Path::new("C:/Users/u/branches/7"), stub_volume);
        assert_eq!(s, r"\Device\HarddiskVolume5\Users\u\branches\7");
    }

    #[test]
    fn device_target_folds_mixed_separators() {
        let s = nt_device_target_with_resolver(Path::new(r"C:\Users/u\branches/7"), stub_volume);
        assert_eq!(s, r"\Device\HarddiskVolume5\Users\u\branches\7");
    }

    #[test]
    fn device_target_backslash_form_is_unchanged() {
        let s = nt_device_target_with_resolver(Path::new(r"C:\Users\u\branches\7"), stub_volume);
        assert_eq!(s, r"\Device\HarddiskVolume5\Users\u\branches\7");
    }

    /// `//?/C:/x` is a legal Win32 spelling of the verbatim prefix.  It has
    /// to be normalized *before* the `\\?\` strip, or the drive letter is
    /// never recognised and the whole path silently degrades to the
    /// self-referential `\??\` fallback form.
    #[test]
    fn device_target_normalizes_forward_slash_verbatim_prefix() {
        let s = nt_device_target_with_resolver(Path::new("//?/C:/Users/u/branches/7"), stub_volume);
        assert_eq!(s, r"\Device\HarddiskVolume5\Users\u\branches\7");
    }

    #[test]
    fn device_target_fallback_form_also_folds_separators() {
        // No drive resolution available → `\??\` fallback, which must be
        // just as free of `/` as the device-absolute form.
        let s = nt_device_target_with_resolver(Path::new("C:/Users/u/branches/7"), |_| None);
        assert_eq!(s, r"\??\C:\Users\u\branches\7");
    }

    #[test]
    fn symbolic_link_target_folds_forward_slashes() {
        let s = nt_symbolic_link_target_for_win32_path(Path::new("C:/Users/u/foo"));
        assert_eq!(s, r"\??\C:\Users\u\foo");
    }

    /// The two composition helpers are the only sanctioned way to build a
    /// device-map target, and `device_map_per_process::validate_common`
    /// rejects any target containing `/`.  Pin the contract between them
    /// so the pair cannot drift apart.
    #[test]
    fn composed_targets_pass_device_map_validation() {
        for raw in [
            "C:/Users/u/branches/7",
            r"C:\Users/u\branches/7",
            "//?/C:/Users/u/branches/7",
            r"\\?\C:\Users\u\branches\7",
        ] {
            for target in [
                nt_device_target_with_resolver(Path::new(raw), stub_volume),
                nt_symbolic_link_target_for_win32_path(Path::new(raw)),
            ] {
                assert!(
                    !target.contains('/'),
                    "composed NT target {target:?} (from {raw:?}) still contains a \
                     forward slash; the object manager would treat it as part of an \
                     object name rather than a separator"
                );
            }
        }
    }
}

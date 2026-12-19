// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Kernel-enforced hiding of Agent Harbor's sensitive state from a Windows
//! sandbox (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.3.1, audit
//! SEC-699).
//!
//! What is hidden is decided once for every platform
//! ([`ah_domain_types::windows_state_hiding::WindowsHidePlan`]); this module
//! enforces it with Windows access control, which the kernel applies to every
//! file the workload opens, whatever API it calls and whether or not the
//! interpose shim is loaded into it:
//!
//! - The workload runs with a **restricted token** without privileges
//!   (`DISABLE_MAX_PRIVILEGE`). Its restricting SIDs are the launcher's own
//!   enabled SIDs (so the workload reaches what the user reaches), plus the
//!   **sandbox SID** ([`hidden_sid`]), a **session SID** of its own, and one
//!   **carve-out SID** per path the plan re-allows ([`carve_out_sid`]). Its
//!   default DACL keeps other sandboxed sessions out of the processes it
//!   creates. Every process it creates carries the token.
//! - Each hidden path carries an explicit **deny** for the sandbox SID,
//!   inherited by everything below it, so a file Agent Harbor creates there
//!   later is hidden too, and an explicit `OWNER RIGHTS` allow that replaces
//!   the owner's implicit right to rewrite the permissions (the workload runs
//!   as the owner). The directories above it deny the sandbox moving or
//!   deleting it ([`WindowsHidePlan::guarded_ancestors`]).
//! - Each carve-out carries an explicit **allow** for its own SID, which a
//!   Windows access check reads before the inherited deny; only a launch
//!   that was handed the path holds that SID.
//! - The launcher and the daemon deny the sandbox SID every dangerous access
//!   to their process object and to the threads running when they protect
//!   themselves ([`protect_current_process`]), and make their own token's
//!   default DACL deny it first, so the threads and helper processes they
//!   create afterwards are denied to the workload from their creation.
//!   Every such deny comes with an `OWNER RIGHTS` entry, since the workload
//!   runs as the owner and would otherwise keep the right to rewrite the
//!   object's permissions.
//!
//! The entries are durable: they name SIDs no unsandboxed process holds, and
//! a launch adds only those still missing. Before the workload starts, the
//! launcher checks the plan against the real token with `AccessCheck` and
//! refuses the launch if any of Agent Harbor's hidden paths is still
//! reachable.

use std::path::Path;

use sha2::{Digest, Sha256};

use ah_domain_types::windows_state_hiding::path_key;

/// The identifier authority of the derived SIDs:
/// `SECURITY_RESOURCE_MANAGER_AUTHORITY` (5-9), whose SIDs belong to no
/// account and to no well-known group.
const DERIVED_SID_AUTHORITY: [u8; 6] = [0, 0, 0, 0, 0, 9];

/// A domain separator, so these SIDs never coincide with another derivation.
const DERIVED_SID_CONTEXT: &[u8] = b"agent-harbor/windows-sandbox-sid/v1\0";

/// The binary SID derived from `label`: `S-1-9-a-b-c-d`, the four
/// sub-authorities the first 16 bytes of SHA-256 over the label.
pub fn derived_sid(label: &str) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(DERIVED_SID_CONTEXT);
    hasher.update(label.as_bytes());
    let digest = hasher.finalize();
    let mut sid = Vec::with_capacity(8 + 16);
    sid.push(1); // revision
    sid.push(4); // sub-authority count
    sid.extend_from_slice(&DERIVED_SID_AUTHORITY);
    sid.extend_from_slice(&digest[..16]);
    sid
}

/// The SID every Windows sandbox token restricts to and every hidden path
/// denies.
pub fn hidden_sid() -> Vec<u8> {
    derived_sid("hidden")
}

/// The SID of the carve-out `path`, read-write or read-only: held by the
/// tokens of the launches handed that path with that access, allowed on it.
pub fn carve_out_sid(path: &Path, read_write: bool) -> Vec<u8> {
    let access = if read_write { "rw" } else { "ro" };
    derived_sid(&format!("carve-out:{access}:{}", path_key(path)))
}

/// `sid` in the `S-1-…` string form, for messages.
pub fn sid_string(sid: &[u8]) -> String {
    if sid.len() < 8 {
        return "S-?".to_string();
    }
    let authority = sid[2..8].iter().fold(0u64, |acc, b| (acc << 8) | u64::from(*b));
    let mut out = format!("S-{}-{authority}", sid[0]);
    for chunk in sid[8..].chunks_exact(4) {
        let value = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        out.push_str(&format!("-{value}"));
    }
    out
}

/// The hiding plan of a launch from this process, whose environment names
/// the directories Agent Harbor uses: the shared hide set on Windows
/// (`agent_harbor_sensitive_paths_on_host`), each state root whole, with
/// `read_write_grants` (the paths the launch hands its workload) re-allowed
/// where they lie inside a hidden path. `workload_home` is the `HOME` the
/// workload runs with.
pub fn host_plan(
    read_write_grants: &[std::path::PathBuf],
    workload_home: Option<&Path>,
) -> ah_domain_types::windows_state_hiding::WindowsHidePlan {
    use ah_domain_types::agent_harbor_state::{
        StatePlatform, agent_harbor_sensitive_paths_on_host,
    };
    use ah_domain_types::windows_state_hiding::{WindowsHideLaunch, windows_hide_plan};
    let env = |key: &str| std::env::var_os(key);
    let sensitive = agent_harbor_sensitive_paths_on_host(StatePlatform::Windows, &env);
    let third_party: Vec<std::path::PathBuf> =
        ah_domain_types::client_stores::communication_client_stores(StatePlatform::Windows, &env)
            .into_iter()
            .chain(ah_domain_types::browser_stores::browser_profile_stores(
                StatePlatform::Windows,
                &env,
            ))
            .collect();
    windows_hide_plan(
        &env,
        WindowsHideLaunch {
            sensitive_paths: &sensitive,
            third_party_stores: &third_party,
            read_write_grants,
            workload_home,
        },
    )
}

/// Why the hiding could not be put in place; the launch must not start.
#[derive(Debug, thiserror::Error)]
pub enum HidingError {
    /// A Windows call failed.
    #[error("{call} failed for {path}: {error}")]
    Os {
        /// The call.
        call: &'static str,
        /// The path or object it was made for.
        path: String,
        /// The error it returned.
        error: std::io::Error,
    },
    /// The check against the real token found a hidden path still
    /// reachable, or a carve-out unreachable.
    #[error("the sandbox token {verdict} {right} on {path}")]
    Unenforced {
        /// The path.
        path: String,
        /// The right checked.
        right: &'static str,
        /// What the token was found to have.
        verdict: &'static str,
    },
    /// A hidden path is on a network volume, where the file server checks
    /// access with the user's own identity and the sandbox's deny does not
    /// apply.
    #[error(
        "{path} is on a network volume, where the sandbox cannot hide it (the file server does \
         not see the sandbox's restricted token)"
    )]
    RemoteVolume {
        /// The path.
        path: String,
    },
    /// Not available on this platform.
    #[error("the Windows sandbox's state hiding is available on Windows only")]
    Unsupported,
}

#[cfg(windows)]
pub use windows_impl::{PreparedHiding, prepare, protect_current_process};

/// Off Windows there is no prepared hiding: [`prepare`] always fails.
#[cfg(not(windows))]
pub type PreparedHiding = std::convert::Infallible;

/// Put `plan` in place and return the restricted token to launch with.
#[cfg(not(windows))]
pub fn prepare(
    _plan: &ah_domain_types::windows_state_hiding::WindowsHidePlan,
) -> Result<PreparedHiding, HidingError> {
    Err(HidingError::Unsupported)
}

/// Keep sandboxed workloads out of this process; nothing to do off Windows.
#[cfg(not(windows))]
pub fn protect_current_process() -> Result<(), HidingError> {
    Ok(())
}

#[cfg(windows)]
mod windows_impl {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use windows_sys::Win32::Foundation::{ERROR_SUCCESS, HANDLE, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        DENY_ACCESS, EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW, GetSecurityInfo,
        NO_MULTIPLE_TRUSTEE, SE_FILE_OBJECT, SE_KERNEL_OBJECT, SE_OBJECT_TYPE, SetEntriesInAclW,
        SetNamedSecurityInfoW, SetSecurityInfo, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
    };
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AccessCheck, AclSizeInformation,
        AddAccessAllowedAce, AddAccessDeniedAce, CreateRestrictedToken, DACL_SECURITY_INFORMATION,
        DISABLE_MAX_PRIVILEGE, DuplicateTokenEx, GENERIC_MAPPING, GROUP_SECURITY_INFORMATION,
        GetAce, GetAclInformation, GetLengthSid, GetSecurityDescriptorControl, GetTokenInformation,
        InitializeAcl, InitializeSecurityDescriptor, OWNER_SECURITY_INFORMATION, PRIVILEGE_SET,
        PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SID_AND_ATTRIBUTES,
        SecurityImpersonation, SetFileSecurityW, SetKernelObjectSecurity,
        SetSecurityDescriptorControl, SetSecurityDescriptorDacl, SetTokenInformation,
        TOKEN_DEFAULT_DACL, TOKEN_GROUPS, TOKEN_USER, TokenDefaultDacl, TokenGroups,
        TokenImpersonation, TokenUser,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateDirectoryW, CreateFileW, DELETE, FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY,
        FILE_ALL_ACCESS, FILE_APPEND_DATA, FILE_DELETE_CHILD, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
        FILE_ID_128, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA,
        FILE_WRITE_EA, FileIdInfo, GetDriveTypeW, GetFileInformationByHandleEx, GetVolumePathNameW,
        OPEN_EXISTING, READ_CONTROL, SYNCHRONIZE, WRITE_DAC, WRITE_OWNER,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::{
        CreateMutexW, GetCurrentProcess, GetCurrentProcessId, OpenProcessToken, OpenThread,
        ReleaseMutex, WaitForSingleObject,
    };

    use ah_domain_types::windows_state_hiding::{WindowsHidePlan, same_path, strictly_inside};

    use super::{HidingError, carve_out_sid, derived_sid, hidden_sid, sid_string};
    use crate::token::OwnedHandle;

    const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
    const ACCESS_DENIED_ACE_TYPE: u8 = 1;
    const ACL_REVISION: u32 = 2;
    const SE_GROUP_ENABLED: u32 = 0x4;
    const SE_GROUP_USE_FOR_DENY_ONLY: u32 = 0x10;
    const SE_GROUP_INTEGRITY: u32 = 0x20;
    const TOKEN_ASSIGN_PRIMARY: u32 = 0x0001;
    const TOKEN_DUPLICATE: u32 = 0x0002;
    const TOKEN_IMPERSONATE: u32 = 0x0004;
    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_ADJUST_DEFAULT: u32 = 0x0080;
    const TOKEN_ADJUST_SESSIONID: u32 = 0x0100;
    const GENERIC_ALL: u32 = 0x1000_0000;
    /// What a sandboxed workload is denied on Agent Harbor's own processes:
    /// terminating, creating threads or processes for it, its memory
    /// (`PROCESS_VM_*`), duplicating its handles, changing its settings or
    /// quotas, suspending it, querying it (`PROCESS_QUERY_INFORMATION` and
    /// `PROCESS_QUERY_LIMITED_INFORMATION`: the latter alone opens the
    /// process's token), setting its limited information, and changing its
    /// permissions or owner or deleting it. Waiting on it and reading its
    /// permissions stay allowed.
    const PROCESS_DENY: u32 = 0x0001
        | 0x0002
        | 0x0008
        | 0x0010
        | 0x0020
        | 0x0040
        | 0x0080
        | 0x0100
        | 0x0200
        | 0x0400
        | 0x0800
        | 0x1000
        | 0x2000
        | DELETE
        | WRITE_DAC
        | WRITE_OWNER;
    /// What a sandboxed workload is denied on Agent Harbor's own threads:
    /// terminating, suspending, its context (get and set), its settings,
    /// querying it (`THREAD_QUERY_INFORMATION` and
    /// `THREAD_QUERY_LIMITED_INFORMATION`, which open its token), its token and
    /// impersonation, and changing its permissions or owner or deleting it.
    /// Waiting on it stays allowed.
    const THREAD_DENY: u32 = 0x0001
        | 0x0002
        | 0x0008
        | 0x0010
        | 0x0020
        | 0x0040
        | 0x0080
        | 0x0100
        | 0x0200
        | 0x0400
        | 0x0800
        | DELETE
        | WRITE_DAC
        | WRITE_OWNER;
    /// `TOKEN_ALL_ACCESS`: what a sandboxed workload is denied on the token
    /// of Agent Harbor's own processes.
    const TOKEN_DENY: u32 = 0x000F_01FF;
    /// How long a preparation waits for another one on this machine before
    /// refusing the launch.
    const PREPARE_WAIT_MS: u32 = 10 * 60 * 1000;
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_ABANDONED: u32 = 0x80;
    const DRIVE_REMOTE: u32 = 4;
    const SE_DACL_AUTO_INHERITED: u16 = 0x0400;
    const SE_DACL_PROTECTED: u16 = 0x1000;

    /// Inheritance flags of an ACE (`ACE_HEADER::AceFlags` and
    /// `EXPLICIT_ACCESS_W::grfInheritance` share the low bits).
    const OBJECT_INHERIT: u32 = 0x1;
    const CONTAINER_INHERIT: u32 = 0x2;
    const INHERIT_ONLY: u32 = 0x8;
    const NO_INHERITANCE: u32 = 0;
    const INHERITED: u8 = 0x10;

    /// `OWNER RIGHTS` (S-1-3-4): an ACE for it replaces the rights the
    /// owner of an object holds implicitly (`READ_CONTROL`, `WRITE_DAC`).
    static OWNER_RIGHTS_SID: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 3, 4, 0, 0, 0];
    /// `RESTRICTED` (S-1-5-12), which system objects grant restricted
    /// tokens.
    static RESTRICTED_SID: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 5, 12, 0, 0, 0];
    /// `LocalSystem` (S-1-5-18).
    static SYSTEM_SID: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0];

    /// What a hidden directory, and every directory below it, denies the
    /// sandbox on itself: everything but reading its attributes and passing
    /// through it, so a carve-out below it stays reachable by its path.
    const HIDDEN_DIR_DENY: u32 =
        FILE_ALL_ACCESS & !(FILE_READ_ATTRIBUTES | FILE_TRAVERSE | SYNCHRONIZE);
    /// What every file in a hidden directory, and a hidden file, denies the
    /// sandbox.
    const HIDDEN_FILE_DENY: u32 = FILE_ALL_ACCESS;
    /// The owner's rights, held through an `OWNER RIGHTS` ACE instead of
    /// implicitly, so the sandbox deny before it applies to them.
    const OWNER_RIGHTS_ALLOW: u32 = READ_CONTROL | WRITE_DAC;
    /// What a read-write carve-out allows its launch: everything but taking
    /// ownership.
    const READ_WRITE_ALLOW: u32 = FILE_ALL_ACCESS & !WRITE_OWNER;
    /// What a read-only carve-out allows its launch.
    const READ_ONLY_ALLOW: u32 = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
    /// What a directory above a hidden path denies the sandbox: deleting or
    /// renaming itself, deleting or renaming a child through it, and
    /// changing its permissions or owner (which would undo the rest).
    const GUARD_DENY: u32 = DELETE | FILE_DELETE_CHILD | WRITE_DAC | WRITE_OWNER;
    /// What the workload is denied on a hidden entry that is a link (a
    /// junction or a symbolic link), on the link itself: deleting or renaming
    /// it, rewriting it (its reparse data needs write access) and changing its
    /// permissions or owner, so it keeps naming the target that is hidden.
    const LINK_DENY: u32 = DELETE
        | WRITE_DAC
        | WRITE_OWNER
        | FILE_WRITE_DATA
        | FILE_APPEND_DATA
        | FILE_WRITE_EA
        | FILE_WRITE_ATTRIBUTES;
    /// What the parent of a missing hidden entry also denies the sandbox:
    /// creating the entry first.
    const GUARD_CREATE_DENY: u32 = FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY;

    const FILE_MAPPING: GENERIC_MAPPING = GENERIC_MAPPING {
        GenericRead: FILE_GENERIC_READ,
        GenericWrite: FILE_GENERIC_WRITE,
        GenericExecute: FILE_GENERIC_EXECUTE,
        GenericAll: FILE_ALL_ACCESS,
    };

    /// The rights the check requires the token NOT to have on a hidden path:
    /// reading or listing it, writing or adding to it, deleting it, and
    /// changing its permissions or owner.
    const DENIED_RIGHTS: &[(u32, &str)] = &[
        (FILE_READ_DATA, "read/list"),
        (FILE_WRITE_DATA, "write/add-file"),
        (DELETE, "delete"),
        (WRITE_DAC, "change permissions"),
        (WRITE_OWNER, "take ownership"),
    ];

    /// The name of the mutex that serializes preparations on this machine:
    /// each one reads, changes and writes permissions, and two at once could
    /// lose each other's entries.
    const PREPARE_MUTEX: &str = "Local\\AgentHarbor.WindowsStateHiding";

    /// The hiding of one launch, ready: the restricted token its workload
    /// runs with. The access-control entries it relies on stay in place
    /// after the launch (see the module documentation).
    pub struct PreparedHiding {
        token: OwnedHandle,
        /// The plan it enforces.
        pub plan: WindowsHidePlan,
        /// How many paths this preparation had to change (0 when every
        /// entry was already in place, as on any launch after the first
        /// with the same plan).
        pub changed_paths: usize,
        /// Other programs' stores the preparation could not hide, with why
        /// (warned about; the launch goes ahead).
        pub unenforced_third_party: Vec<(PathBuf, String)>,
    }

    impl PreparedHiding {
        /// The restricted primary token to create the workload with.
        pub fn primary_token(&self) -> HANDLE {
            self.token.raw()
        }
    }

    /// One access-control entry to have on a path.
    #[derive(Clone, Copy)]
    struct Ace<'a> {
        allow: bool,
        sid: &'a [u8],
        mask: u32,
        inheritance: u32,
    }

    /// The marker of a directory whose inheritable entries reached
    /// everything below it: a deny for a SID nobody holds, added without
    /// propagation only after a propagation succeeded. A directory without
    /// it is propagated again, so an interrupted first launch is finished by
    /// the next one.
    fn propagated_marker() -> Vec<u8> {
        derived_sid("propagated-v1")
    }

    /// Put `plan` in place, build the restricted token, and check the plan
    /// against it.
    ///
    /// # Errors
    ///
    /// Any failure to create a state root or one of Agent Harbor's own
    /// entry directories, to change the permissions of one of Agent Harbor's
    /// paths or of a guarded parent, a hidden path on a network volume, a
    /// failure to build the token, or a check that finds the plan
    /// unenforced: the launch must not start. A failure on another program's
    /// store is recorded in [`PreparedHiding::unenforced_third_party`] and
    /// warned about instead.
    pub fn prepare(plan: &WindowsHidePlan) -> Result<PreparedHiding, HidingError> {
        let _serial = PrepareLock::acquire()?;
        let hidden = hidden_sid();
        let started = std::time::Instant::now();
        let mut changed_paths = 0usize;
        let mut unenforced_third_party: Vec<(PathBuf, String)> = Vec::new();

        // Fail closed: a launcher the workload could open would give it this
        // process's token and memory, past every hidden path.
        protect_current_process()?;

        for dir in plan.hidden_roots.iter().chain(&plan.dirs_to_create).chain(&plan.read_write) {
            if std::fs::symlink_metadata(dir).is_err() {
                std::fs::create_dir_all(dir).map_err(|error| HidingError::Os {
                    call: "create_dir_all",
                    path: dir.display().to_string(),
                    error,
                })?;
            }
        }

        // Override places (the directory of an override file). A missing one
        // is created with its protection in the create call, every missing
        // level above it guarded, and hidden whole, so what Agent Harbor
        // writes there later is hidden from its creation; each directory it
        // creates is recorded by file ID where no workload reaches. One that
        // exists is Agent Harbor's only when that record names it with the
        // identity it has now; it is then hidden whole again. Any other one
        // (whatever it is called or carries) is left as it is and named in a
        // warning on every launch; the entries the plan hides in it stay
        // hidden.
        let mut record = PlaceRecord::load(plan.place_record.as_deref());
        for dir in &plan.override_dirs {
            match std::fs::symlink_metadata(dir) {
                Err(_) => {
                    let created = create_override_place(dir, &hidden)?;
                    for level in &created {
                        record.add(level)?;
                    }
                    changed_paths += created.len();
                }
                Ok(meta) if is_plain_dir(&meta) => {
                    if !record.holds(dir)? {
                        tracing::warn!(
                            target: "ah::sandbox::windows",
                            dir = %dir.display(),
                            "Windows sandbox: an override's directory already exists and was \
                             not created by Agent Harbor, so it is left as it is: an entry \
                             missing there is not protected until Agent Harbor creates it"
                        );
                        continue;
                    }
                }
                Ok(_) => {
                    tracing::warn!(
                        target: "ah::sandbox::windows",
                        dir = %dir.display(),
                        "Windows sandbox: an override's directory is a file or a link, not a \
                         directory Agent Harbor can protect; it is left as it is"
                    );
                    continue;
                }
            }
            changed_paths += usize::from(hide_path(dir, &hidden)?);
            // And the directory holding the outermost level a launch created
            // for it (its parent when nothing above it was created), as a
            // hidden entry's parent is, so neither the place nor a created
            // level above it can be moved away and replaced.
            let top = record.outermost(dir)?;
            if let Some(parent) = top.parent().filter(|p| p.parent().is_some()) {
                let parent_aces = [
                    Ace {
                        allow: false,
                        sid: &hidden,
                        mask: GUARD_DENY,
                        inheritance: NO_INHERITANCE,
                    },
                    Ace {
                        allow: true,
                        sid: &OWNER_RIGHTS_SID,
                        mask: OWNER_RIGHTS_ALLOW,
                        inheritance: NO_INHERITANCE,
                    },
                ];
                changed_paths += usize::from(ensure_aces_here(parent, &parent_aces)?);
            }
        }
        record.save(plan.place_record.as_deref())?;

        // Shallow paths first, so a parent's inherited entries reach a
        // child before the child's own are added.
        let mut hidden_paths: Vec<&PathBuf> = plan.hidden.iter().collect();
        hidden_paths.sort_by_key(|p| p.components().count());
        for path in hidden_paths {
            if std::fs::symlink_metadata(path).is_err() {
                continue; // an entry that does not exist (its parent is guarded)
            }
            if std::fs::metadata(path).is_err() && !plan.is_third_party(path) {
                return Err(HidingError::Os {
                    call: "metadata",
                    path: path.display().to_string(),
                    error: std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "this hidden entry cannot be resolved (a link whose target does not \
                         exist, or a path that cannot be read); fix or remove it so it can be \
                         hidden",
                    ),
                });
            }
            let result = check_local(path)
                .and_then(|()| hide_path(path, &hidden))
                .and_then(|changed| Ok(changed | guard_link(path, &hidden)?));
            match result {
                Ok(changed) => changed_paths += usize::from(changed),
                Err(e) if plan.is_third_party(path) => {
                    tracing::warn!(
                        target: "ah::sandbox::windows",
                        path = %path.display(),
                        error = %e,
                        "Windows sandbox: could not hide another program's store from the workload"
                    );
                    unenforced_third_party.push((path.clone(), e.to_string()));
                }
                Err(e) => return Err(e),
            }
        }

        for dir in &plan.guarded_ancestors {
            if std::fs::metadata(dir).is_err() {
                continue;
            }
            let refuses_new_entries = plan.create_guarded.iter().any(|g| same_path(g, dir));
            let mask = if refuses_new_entries {
                GUARD_DENY | GUARD_CREATE_DENY
            } else {
                GUARD_DENY
            };
            let aces = [
                Ace {
                    allow: false,
                    sid: &hidden,
                    mask,
                    inheritance: NO_INHERITANCE,
                },
                Ace {
                    allow: true,
                    sid: &OWNER_RIGHTS_SID,
                    mask: OWNER_RIGHTS_ALLOW,
                    inheritance: NO_INHERITANCE,
                },
            ];
            let immediate_parent = plan
                .hidden
                .iter()
                .any(|h| !plan.is_third_party(h) && h.parent().is_some_and(|p| same_path(p, dir)));
            match ensure_aces_here(dir, &aces) {
                Ok(changed) => changed_paths += usize::from(changed),
                // The parent of one of Agent Harbor's paths must be guarded;
                // a directory further up is guarded where the user may.
                Err(e) if immediate_parent => return Err(e),
                Err(e) => tracing::warn!(
                    target: "ah::sandbox::windows",
                    path = %dir.display(),
                    error = %e,
                    "Windows sandbox: could not guard a directory above a hidden path"
                ),
            }
        }

        let mut carve_sids: Vec<Vec<u8>> = Vec::new();
        for (path, read_write) in plan.carve_outs() {
            let sid = carve_out_sid(path, read_write);
            if let Ok(meta) = std::fs::metadata(path) {
                let mask = if read_write {
                    READ_WRITE_ALLOW
                } else {
                    READ_ONLY_ALLOW
                };
                if meta.is_dir() {
                    let aces = [Ace {
                        allow: true,
                        sid: &sid,
                        mask,
                        inheritance: OBJECT_INHERIT | CONTAINER_INHERIT,
                    }];
                    changed_paths += usize::from(ensure_aces_propagated(path, &aces)?);
                } else {
                    let aces = [Ace {
                        allow: true,
                        sid: &sid,
                        mask,
                        inheritance: NO_INHERITANCE,
                    }];
                    changed_paths += usize::from(ensure_aces_here(path, &aces)?);
                }
            }
            carve_sids.push(sid);
        }

        let session = session_sid();
        let token = restricted_token(&hidden, &session, &carve_sids)?;
        let prepared = PreparedHiding {
            token,
            plan: plan.clone(),
            changed_paths,
            unenforced_third_party,
        };
        verify(&prepared, &hidden)?;
        tracing::info!(
            target: "ah::sandbox::windows",
            hidden = plan.hidden.len(),
            hidden_roots = plan.hidden_roots.len(),
            carve_outs = plan.read_only.len() + plan.read_write.len(),
            guarded = plan.guarded_ancestors.len(),
            changed_paths = prepared.changed_paths,
            unenforced_third_party = prepared.unenforced_third_party.len(),
            elapsed_ms = started.elapsed().as_millis() as u64,
            sandbox_sid = %sid_string(&hidden),
            "Windows sandbox: Agent Harbor state hidden from the workload"
        );
        Ok(prepared)
    }

    /// For a hidden entry that is a link (a junction or a symbolic link),
    /// keep the link itself in place ([`LINK_DENY`] on the link, opened
    /// without following it, set without propagating anything below it) and
    /// guard the directories above its target as a hidden entry's are
    /// ([`GUARD_DENY`]: its parent always, and up to the user's profile for a
    /// target inside it): the denies [`hide_path`] puts on the target do not
    /// stop the link being deleted or rewritten, or the target being moved
    /// away with a directory above it. Returns whether anything changed;
    /// `false` for an entry that is not a link.
    fn guard_link(path: &Path, hidden: &[u8]) -> Result<bool, HidingError> {
        let is_link = std::fs::symlink_metadata(path)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
        if !is_link {
            return Ok(false);
        }
        let wide = wide(path);
        // SAFETY: `wide` is NUL-terminated; the handle is closed by `OwnedHandle`.
        let link = unsafe {
            CreateFileW(
                wide.as_ptr(),
                READ_CONTROL | WRITE_DAC,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        if link == INVALID_HANDLE_VALUE {
            return Err(HidingError::Os {
                call: "CreateFileW",
                path: path.display().to_string(),
                error: std::io::Error::last_os_error(),
            });
        }
        let link = OwnedHandle::new(link);
        let owner_rights = Ace {
            allow: true,
            sid: &OWNER_RIGHTS_SID,
            mask: OWNER_RIGHTS_ALLOW,
            inheritance: NO_INHERITANCE,
        };
        let link_aces = [
            Ace {
                allow: false,
                sid: hidden,
                mask: LINK_DENY,
                inheritance: NO_INHERITANCE,
            },
            owner_rights,
        ];
        let mut changed = ensure_link_aces(link.raw(), path, &link_aces)?;
        let target = std::fs::canonicalize(path).map_err(|error| HidingError::Os {
            call: "canonicalize",
            path: path.display().to_string(),
            error,
        })?;
        let dir_aces = [
            Ace {
                allow: false,
                sid: hidden,
                mask: GUARD_DENY,
                inheritance: NO_INHERITANCE,
            },
            owner_rights,
        ];
        let profile = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .and_then(|p| std::fs::canonicalize(p).ok());
        for (index, dir) in target.ancestors().skip(1).enumerate() {
            if dir.parent().is_none() {
                break; // a drive or share root
            }
            let within_profile = profile.as_deref().is_some_and(|home| dir.starts_with(home));
            if index > 0 && !within_profile {
                break;
            }
            changed |= ensure_aces_here(dir, &dir_aces)?;
        }
        Ok(changed)
    }

    /// Add `aces` to the DACL of the link `link` (opened without following
    /// it) when missing, written with `SetKernelObjectSecurity`, which sets
    /// the link's own DACL and propagates nothing to what the link names.
    fn ensure_link_aces(link: HANDLE, path: &Path, aces: &[Ace<'_>]) -> Result<bool, HidingError> {
        let what = path.display().to_string();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `link` is valid with READ_CONTROL; the descriptor is freed
        // by `LocalBox`.
        let rc = unsafe {
            GetSecurityInfo(
                link,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut dacl,
                std::ptr::null_mut(),
                &mut sd,
            )
        };
        let sd = LocalBox(sd);
        if rc != ERROR_SUCCESS {
            return Err(HidingError::Os {
                call: "GetSecurityInfo",
                path: what,
                error: std::io::Error::from_raw_os_error(rc as i32),
            });
        }
        refuse_null_dacl(path, dacl)?;
        let missing: Vec<&Ace<'_>> = aces.iter().filter(|a| !has_explicit_ace(dacl, a)).collect();
        if missing.is_empty() {
            return Ok(false);
        }
        let new_acl = merged_acl(&what, dacl, &missing)?;
        let mut control: u16 = 0;
        let mut revision: u32 = 0;
        // SAFETY: `sd` is the descriptor `GetSecurityInfo` returned.
        unsafe { GetSecurityDescriptorControl(sd.0, &mut control, &mut revision) };
        let mut absolute: SECURITY_DESCRIPTOR = unsafe { std::mem::zeroed() };
        let absolute_ptr = (&mut absolute as *mut SECURITY_DESCRIPTOR).cast::<c_void>();
        // SAFETY: `absolute` is a zeroed descriptor of the right size; the
        // ACL outlives the call below.
        let ok = unsafe {
            InitializeSecurityDescriptor(absolute_ptr, 1) != 0
                && SetSecurityDescriptorDacl(absolute_ptr, 1, new_acl.0 as *const ACL, 0) != 0
                && SetSecurityDescriptorControl(
                    absolute_ptr,
                    SE_DACL_AUTO_INHERITED | SE_DACL_PROTECTED,
                    control & (SE_DACL_AUTO_INHERITED | SE_DACL_PROTECTED),
                ) != 0
        };
        if !ok {
            return Err(HidingError::Os {
                call: "InitializeSecurityDescriptor",
                path: what,
                error: std::io::Error::last_os_error(),
            });
        }
        // SAFETY: `link` is valid with WRITE_DAC; `absolute` is a valid descriptor.
        if unsafe { SetKernelObjectSecurity(link, DACL_SECURITY_INFORMATION, absolute_ptr) } == 0 {
            return Err(HidingError::Os {
                call: "SetKernelObjectSecurity",
                path: what,
                error: std::io::Error::last_os_error(),
            });
        }
        Ok(true)
    }

    /// Hide `path`: on a directory (a junction or link to one included, whose
    /// target the entries land on), a deny of everything but attributes and
    /// traversal on itself and on every directory below it, a deny of
    /// everything on every file below it, and the `OWNER RIGHTS` entry, all
    /// carried to what exists below it; on a file, a deny of everything and
    /// the `OWNER RIGHTS` entry. Returns whether anything changed.
    fn hide_path(path: &Path, hidden: &[u8]) -> Result<bool, HidingError> {
        let is_dir = std::fs::metadata(path)
            .map_err(|error| HidingError::Os {
                call: "metadata",
                path: path.display().to_string(),
                error,
            })?
            .is_dir();
        if is_dir {
            ensure_aces_propagated(path, &hidden_dir_aces(hidden))
        } else {
            let aces = [
                Ace {
                    allow: false,
                    sid: hidden,
                    mask: HIDDEN_FILE_DENY,
                    inheritance: NO_INHERITANCE,
                },
                Ace {
                    allow: true,
                    sid: &OWNER_RIGHTS_SID,
                    mask: OWNER_RIGHTS_ALLOW,
                    inheritance: NO_INHERITANCE,
                },
            ];
            ensure_aces_here(path, &aces)
        }
    }

    /// The entries that hide a directory whole: a deny of everything but
    /// attributes and traversal on itself and on every directory below it, a
    /// deny of everything on every file below it, and the `OWNER RIGHTS`
    /// entry, all inheritable, so whatever is created in it later is hidden
    /// from its creation.
    fn hidden_dir_aces(hidden: &[u8]) -> [Ace<'_>; 4] {
        [
            Ace {
                allow: false,
                sid: hidden,
                mask: HIDDEN_DIR_DENY,
                inheritance: NO_INHERITANCE,
            },
            Ace {
                allow: false,
                sid: hidden,
                mask: HIDDEN_DIR_DENY,
                inheritance: CONTAINER_INHERIT | INHERIT_ONLY,
            },
            Ace {
                allow: false,
                sid: hidden,
                mask: HIDDEN_FILE_DENY,
                inheritance: OBJECT_INHERIT | INHERIT_ONLY,
            },
            Ace {
                allow: true,
                sid: &OWNER_RIGHTS_SID,
                mask: OWNER_RIGHTS_ALLOW,
                inheritance: OBJECT_INHERIT | CONTAINER_INHERIT,
            },
        ]
    }

    /// The identity of the directory at `path`: its volume's serial number
    /// and its 128-bit file ID, read from a handle that does not follow a
    /// reparse point, as `<serial>:<file id>` in hexadecimal. A directory
    /// moved away and replaced by another under the same name has another
    /// identity.
    fn dir_identity(path: &Path) -> Result<String, HidingError> {
        let wide = wide(path);
        // SAFETY: `wide` is NUL-terminated; the handle is closed by `OwnedHandle`.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(HidingError::Os {
                call: "CreateFileW",
                path: path.display().to_string(),
                error: std::io::Error::last_os_error(),
            });
        }
        let handle = OwnedHandle::new(handle);
        let mut info = FILE_ID_INFO {
            VolumeSerialNumber: 0,
            FileId: FILE_ID_128 {
                Identifier: [0; 16],
            },
        };
        // SAFETY: `info` is a FILE_ID_INFO of the size passed; the handle is open.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                handle.raw(),
                FileIdInfo,
                (&mut info as *mut FILE_ID_INFO).cast(),
                std::mem::size_of::<FILE_ID_INFO>() as u32,
            )
        };
        if ok == 0 {
            return Err(HidingError::Os {
                call: "GetFileInformationByHandleEx",
                path: path.display().to_string(),
                error: std::io::Error::last_os_error(),
            });
        }
        let id: String = info.FileId.Identifier.iter().map(|b| format!("{b:02x}")).collect();
        Ok(format!("{:016x}:{id}", info.VolumeSerialNumber))
    }

    /// The override-place record: each directory a launch created for an
    /// override place (the place and every level above it it created), with
    /// its [`dir_identity`]. It is kept in a state root hidden whole
    /// ([`WindowsHidePlan::place_record`]), out of every workload's reach, so
    /// it is the only thing that makes an existing directory Agent Harbor's:
    /// nothing a workload can put on a directory it made does.
    #[derive(Default)]
    struct PlaceRecord {
        entries: Vec<(PathBuf, String)>,
        changed: bool,
    }

    impl PlaceRecord {
        /// One line per directory: `<identity>\t<path>`.
        fn load(record: Option<&Path>) -> Self {
            let Some(record) = record else {
                return Self::default();
            };
            let text = match std::fs::read_to_string(record) {
                Ok(text) => text,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(error) => {
                    // Unreadable: no existing place is recognised, so each is
                    // left as it is and warned about (never trusted).
                    tracing::warn!(
                        target: "ah::sandbox::windows",
                        record = %record.display(),
                        error = %error,
                        "Windows sandbox: the record of created override places cannot be read"
                    );
                    String::new()
                }
            };
            let entries = text
                .lines()
                .filter_map(|line| line.split_once('\t'))
                .map(|(identity, path)| (PathBuf::from(path), identity.to_string()))
                .collect();
            Self {
                entries,
                changed: false,
            }
        }

        /// Whether the directory at `path` is one a launch created: the
        /// record names it with the identity it has now.
        fn holds(&self, path: &Path) -> Result<bool, HidingError> {
            let Some((_, identity)) = self.entries.iter().find(|(p, _)| same_path(p, path)) else {
                return Ok(false);
            };
            match std::fs::symlink_metadata(path) {
                Ok(meta) if is_plain_dir(&meta) => Ok(dir_identity(path)? == *identity),
                _ => Ok(false),
            }
        }

        /// Record the directory at `path`, which this launch just created.
        fn add(&mut self, path: &Path) -> Result<(), HidingError> {
            let identity = dir_identity(path)?;
            self.entries.retain(|(p, _)| !same_path(p, path));
            self.entries.push((path.to_path_buf(), identity));
            self.changed = true;
            Ok(())
        }

        /// The outermost directory a launch created for the override place
        /// `dir`: `dir` itself, or the highest of the consecutive recorded
        /// levels above it. The directory holding it must refuse the sandbox
        /// deleting a child, or the whole chain could be moved away and
        /// replaced.
        fn outermost(&self, dir: &Path) -> Result<PathBuf, HidingError> {
            let mut top = dir.to_path_buf();
            for level in dir.ancestors().skip(1) {
                if level.parent().is_none() || !self.holds(level)? {
                    break;
                }
                top = level.to_path_buf();
            }
            Ok(top)
        }

        /// Write the record back when this launch added to it, as a whole new
        /// file renamed over the old one. With no place for it, the created
        /// places are not recognised by a later launch (which then leaves
        /// them as they are and names them in a warning).
        fn save(&self, record: Option<&Path>) -> Result<(), HidingError> {
            if !self.changed {
                return Ok(());
            }
            let Some(record) = record else {
                tracing::warn!(
                    target: "ah::sandbox::windows",
                    "Windows sandbox: no hidden state root can keep the record of created \
                     override places, so a later launch will not recognise them"
                );
                return Ok(());
            };
            let mut text = String::new();
            for (path, identity) in &self.entries {
                text.push_str(identity);
                text.push('\t');
                text.push_str(&path.to_string_lossy());
                text.push('\n');
            }
            let staged = record.with_extension("tmp");
            let os = |call: &'static str, error: std::io::Error| HidingError::Os {
                call,
                path: record.display().to_string(),
                error,
            };
            std::fs::write(&staged, text).map_err(|e| os("write", e))?;
            std::fs::rename(&staged, record).map_err(|e| os("rename", e))
        }
    }

    /// Create the override place `dir` and every missing directory above it,
    /// each with its protection in the create call itself, so no moment
    /// passes without it: a missing level above `dir` refuses the sandbox new
    /// entries and denies it deleting itself or a child and changing its
    /// permissions ([`GUARD_DENY`], [`GUARD_CREATE_DENY`]); `dir` is hidden
    /// whole ([`hidden_dir_aces`]).
    /// Each level also grants the user and SYSTEM everything, so the place
    /// stays usable to Agent Harbor whether or not Windows merges the
    /// parent's inheritable entries into an explicit descriptor. Returns the
    /// directories it created, outermost first.
    fn create_override_place(dir: &Path, hidden: &[u8]) -> Result<Vec<PathBuf>, HidingError> {
        let user = current_user_sid()?;
        let missing: Vec<&Path> = dir
            .ancestors()
            .take_while(|level| std::fs::symlink_metadata(level).is_err())
            .collect();
        for level in missing.iter().rev() {
            let usable = [
                Ace {
                    allow: true,
                    sid: &user,
                    mask: FILE_ALL_ACCESS,
                    inheritance: OBJECT_INHERIT | CONTAINER_INHERIT,
                },
                Ace {
                    allow: true,
                    sid: &SYSTEM_SID,
                    mask: FILE_ALL_ACCESS,
                    inheritance: OBJECT_INHERIT | CONTAINER_INHERIT,
                },
            ];
            let mut aces: Vec<Ace<'_>> = usable.to_vec();
            if same_path(level, dir) {
                aces.extend(hidden_dir_aces(hidden));
            } else {
                aces.push(Ace {
                    allow: false,
                    sid: hidden,
                    mask: GUARD_DENY | GUARD_CREATE_DENY,
                    inheritance: NO_INHERITANCE,
                });
                aces.push(Ace {
                    allow: true,
                    sid: &OWNER_RIGHTS_SID,
                    mask: OWNER_RIGHTS_ALLOW,
                    inheritance: NO_INHERITANCE,
                });
            }
            create_dir_with_aces(level, &aces)?;
        }
        Ok(missing.iter().rev().map(|level| level.to_path_buf()).collect())
    }

    /// Create the directory `path` whose DACL holds `aces` from the moment it
    /// exists (a descriptor passed to `CreateDirectoryW`). A directory that
    /// appeared since it was found missing is refused: it was not created
    /// with the protection.
    fn create_dir_with_aces(path: &Path, aces: &[Ace<'_>]) -> Result<(), HidingError> {
        let entries: Vec<&Ace<'_>> = aces.iter().collect();
        let acl = merged_acl(&path.display().to_string(), std::ptr::null(), &entries)?;
        let mut absolute: SECURITY_DESCRIPTOR = unsafe { std::mem::zeroed() };
        let absolute_ptr = (&mut absolute as *mut SECURITY_DESCRIPTOR).cast::<c_void>();
        // SAFETY: `absolute` is a zeroed descriptor of the right size; the
        // ACL outlives the `CreateDirectoryW` call below.
        let ok = unsafe {
            InitializeSecurityDescriptor(absolute_ptr, 1) != 0
                && SetSecurityDescriptorDacl(absolute_ptr, 1, acl.0 as *const ACL, 0) != 0
        };
        if !ok {
            return Err(HidingError::Os {
                call: "InitializeSecurityDescriptor",
                path: path.display().to_string(),
                error: std::io::Error::last_os_error(),
            });
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: absolute_ptr,
            bInheritHandle: 0,
        };
        let name = wide(path);
        // SAFETY: `name` is NUL-terminated; `attributes` points at a valid
        // descriptor for the duration of the call.
        if unsafe { CreateDirectoryW(name.as_ptr(), &attributes) } == 0 {
            return Err(HidingError::Os {
                call: "CreateDirectoryW",
                path: path.display().to_string(),
                error: std::io::Error::last_os_error(),
            });
        }
        Ok(())
    }

    /// Whether `meta` is a plain directory's: not a file, and not a reparse
    /// point (a junction or a symbolic link) whose target could be swapped.
    fn is_plain_dir(meta: &std::fs::Metadata) -> bool {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
    }

    /// Refuse `path` when it lies on a network volume: the file server checks
    /// access with the user's network identity, never with the sandbox's
    /// restricted token, so a deny for the sandbox SID would not apply there
    /// while the local check reported it in place.
    fn check_local(path: &Path) -> Result<(), HidingError> {
        let text = path.to_string_lossy();
        if text.starts_with(r"\\") && !text.starts_with(r"\\?\") && !text.starts_with(r"\\.\") {
            return Err(HidingError::RemoteVolume {
                path: path.display().to_string(),
            });
        }
        let name = wide(path);
        let mut volume = vec![0u16; 1024];
        // SAFETY: `name` is NUL-terminated; `volume` holds its stated length.
        let ok =
            unsafe { GetVolumePathNameW(name.as_ptr(), volume.as_mut_ptr(), volume.len() as u32) };
        if ok == 0 {
            return Err(HidingError::Os {
                call: "GetVolumePathNameW",
                path: path.display().to_string(),
                error: std::io::Error::last_os_error(),
            });
        }
        let volume_text =
            String::from_utf16_lossy(&volume[..volume.iter().position(|&c| c == 0).unwrap_or(0)]);
        // SAFETY: `volume` is the NUL-terminated volume path just returned.
        let kind = unsafe { GetDriveTypeW(volume.as_ptr()) };
        if kind == DRIVE_REMOTE
            || (volume_text.starts_with(r"\\") && !volume_text.starts_with(r"\\?\"))
        {
            return Err(HidingError::RemoteVolume {
                path: path.display().to_string(),
            });
        }
        Ok(())
    }

    /// Check `prepared`'s plan against its token: every existing hidden path
    /// of Agent Harbor's, and every existing direct child of such a hidden
    /// directory, denies the token each of [`DENIED_RIGHTS`] (a carve-out and
    /// what is inside one excepted); a child found reachable (a file moved in
    /// with permissions of its own) is hidden on the spot and checked again.
    /// Every guarded directory denies deleting a child through it. Each
    /// read-write carve-out grants reading and writing, each read-only one
    /// reading and not writing.
    fn verify(prepared: &PreparedHiding, hidden: &[u8]) -> Result<(), HidingError> {
        let plan = &prepared.plan;
        let impersonation = impersonation_token(prepared.primary_token())?;
        let in_carve_out = |path: &Path| {
            plan.carve_outs().any(|(c, _)| same_path(c, path) || strictly_inside(path, c))
        };
        let skipped = |path: &Path| {
            prepared
                .unenforced_third_party
                .iter()
                .any(|(p, _)| same_path(p, path) || strictly_inside(path, p))
        };

        for path in &plan.hidden {
            if std::fs::symlink_metadata(path).is_err() || in_carve_out(path) || skipped(path) {
                continue;
            }
            let result = check_hidden_dir(&impersonation, plan, path, hidden, &in_carve_out);
            match result {
                Ok(()) => {}
                // Another program's store: warned about, the launch goes on.
                Err(e) if plan.is_third_party(path) => tracing::warn!(
                    target: "ah::sandbox::windows",
                    path = %path.display(),
                    error = %e,
                    "Windows sandbox: another program's store is not fully hidden from the workload"
                ),
                Err(e) => return Err(e),
            }
        }
        // Every override place that is Agent Harbor's (the record names it)
        // is hidden whole: it and each direct child deny the token every right.
        let record = PlaceRecord::load(plan.place_record.as_deref());
        for dir in &plan.override_dirs {
            if record.holds(dir)? {
                check_hidden_dir(&impersonation, plan, dir, hidden, &in_carve_out)?;
                // Nor can the outermost level a launch created for it be moved
                // away and replaced.
                let top = record.outermost(dir)?;
                if let Some(parent) = top.parent().filter(|p| p.parent().is_some()) {
                    if access_granted(&impersonation, parent, FILE_DELETE_CHILD)? {
                        return Err(HidingError::Unenforced {
                            path: parent.display().to_string(),
                            right: "delete a child",
                            verdict: "still has",
                        });
                    }
                }
            }
        }
        for dir in &plan.guarded_ancestors {
            let required = plan
                .hidden
                .iter()
                .any(|h| !plan.is_third_party(h) && h.parent().is_some_and(|p| same_path(p, dir)));
            if required
                && std::fs::metadata(dir).is_ok()
                && access_granted(&impersonation, dir, FILE_DELETE_CHILD)?
            {
                return Err(HidingError::Unenforced {
                    path: dir.display().to_string(),
                    right: "delete a child",
                    verdict: "still has",
                });
            }
        }
        for (path, read_write) in plan.carve_outs() {
            if std::fs::symlink_metadata(path).is_err() {
                continue;
            }
            if !access_granted(&impersonation, path, FILE_READ_DATA)? {
                return Err(HidingError::Unenforced {
                    path: path.display().to_string(),
                    right: "read/list",
                    verdict: "lacks",
                });
            }
            let writes = access_granted(&impersonation, path, FILE_WRITE_DATA)?;
            if writes != read_write {
                return Err(HidingError::Unenforced {
                    path: path.display().to_string(),
                    right: "write/add-file",
                    verdict: if writes { "still has" } else { "lacks" },
                });
            }
        }
        Ok(())
    }

    /// Check that `path` and, for a directory, each direct child (outside the
    /// carve-outs) denies `token` every right; hide a reachable child on the
    /// spot (a file moved in with permissions of its own) and check again.
    fn check_hidden_dir(
        token: &OwnedHandle,
        plan: &WindowsHidePlan,
        path: &Path,
        hidden: &[u8],
        in_carve_out: &dyn Fn(&Path) -> bool,
    ) -> Result<(), HidingError> {
        check_denied(token, path)?;
        if !std::fs::metadata(path).is_ok_and(|m| m.is_dir()) {
            return Ok(());
        }
        let Ok(children) = std::fs::read_dir(path) else {
            return Ok(());
        };
        for child in children.flatten().map(|c| c.path()) {
            if in_carve_out(&child) || plan.carve_outs().any(|(c, _)| strictly_inside(c, &child)) {
                continue;
            }
            if check_denied(token, &child).is_err() {
                hide_path(&child, hidden)?;
                check_denied(token, &child)?;
            }
        }
        Ok(())
    }

    /// `Ok` when `token` has none of [`DENIED_RIGHTS`] on `path`.
    fn check_denied(token: &OwnedHandle, path: &Path) -> Result<(), HidingError> {
        for (right, name) in DENIED_RIGHTS {
            if access_granted(token, path, *right)? {
                return Err(HidingError::Unenforced {
                    path: path.display().to_string(),
                    right: name,
                    verdict: "still has",
                });
            }
        }
        Ok(())
    }

    /// Keep sandboxed workloads out of this process: deny the sandbox SID
    /// the dangerous rights ([`PROCESS_DENY`], [`THREAD_DENY`]) on this
    /// process object, on its token, and on each of its threads running now,
    /// each with an
    /// `OWNER RIGHTS` entry so the workload, which runs as the owner, cannot
    /// rewrite the permissions instead. The launcher calls it before it starts
    /// a workload, the daemon at start-up. It also makes the process token's
    /// default DACL deny the sandbox SID first, so the threads and the helper
    /// processes this process creates afterwards are denied to the workload.
    ///
    /// # Errors
    ///
    /// When the process's own permissions cannot be read or changed; each
    /// thread is best effort.
    pub fn protect_current_process() -> Result<(), HidingError> {
        let hidden = hidden_sid();
        let deny_process = [
            Ace {
                allow: false,
                sid: &hidden,
                mask: PROCESS_DENY,
                inheritance: NO_INHERITANCE,
            },
            Ace {
                allow: true,
                sid: &OWNER_RIGHTS_SID,
                mask: READ_CONTROL,
                inheritance: NO_INHERITANCE,
            },
        ];
        // SAFETY: the pseudo-handle of this process is always valid.
        ensure_object_aces(
            unsafe { GetCurrentProcess() },
            SE_KERNEL_OBJECT,
            "this process",
            &deny_process,
        )?;

        // And this process's token, which a workload that could open it
        // could duplicate or adjust.
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: this process's own token, opened to change its permissions.
        if unsafe { OpenProcessToken(GetCurrentProcess(), READ_CONTROL | WRITE_DAC, &mut token) }
            == 0
        {
            return Err(HidingError::Os {
                call: "OpenProcessToken",
                path: "this process".to_string(),
                error: std::io::Error::last_os_error(),
            });
        }
        let token = OwnedHandle::new(token);
        let deny_token = [
            Ace {
                allow: false,
                sid: &hidden,
                mask: TOKEN_DENY,
                inheritance: NO_INHERITANCE,
            },
            Ace {
                allow: true,
                sid: &OWNER_RIGHTS_SID,
                mask: READ_CONTROL,
                inheritance: NO_INHERITANCE,
            },
        ];
        ensure_object_aces(
            token.raw(),
            SE_KERNEL_OBJECT,
            "this process's token",
            &deny_token,
        )?;

        // And what this process creates from now on: its token's default
        // DACL denies the sandbox SID everything first, so a thread or a
        // helper process it creates later (with no descriptor of its own) is
        // denied to a workload from the moment it exists, and the
        // `OWNER RIGHTS` entry (the workload runs as the owner), in front of
        // the entries the default DACL already has. Objects a workload must
        // open (the named pipes it talks to) carry explicit descriptors.
        let mut adjust: HANDLE = std::ptr::null_mut();
        // SAFETY: this process's own token, opened to set its default DACL.
        if unsafe {
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_ADJUST_DEFAULT | TOKEN_QUERY,
                &mut adjust,
            )
        } == 0
        {
            return Err(HidingError::Os {
                call: "OpenProcessToken",
                path: "this process".to_string(),
                error: std::io::Error::last_os_error(),
            });
        }
        let adjust = OwnedHandle::new(adjust);
        // Extend the default DACL the process has (it may hold Administrators
        // when elevated, or the logon session), not replace it.
        let existing = token_information(adjust.raw(), TokenDefaultDacl)?;
        // SAFETY: the buffer holds a `TOKEN_DEFAULT_DACL` as returned above.
        let existing_dacl =
            unsafe { (*existing.as_ptr().cast::<TOKEN_DEFAULT_DACL>()).DefaultDacl };
        let deny_all = Ace {
            allow: false,
            sid: &hidden,
            mask: GENERIC_ALL,
            inheritance: NO_INHERITANCE,
        };
        let owner_read = Ace {
            allow: true,
            sid: &OWNER_RIGHTS_SID,
            mask: READ_CONTROL,
            inheritance: NO_INHERITANCE,
        };
        let user_sid = current_user_sid()?;
        // A null default DACL (objects get no DACL at all) becomes the user
        // and SYSTEM, so the deny has something to stand in front of.
        let base = if existing_dacl.is_null() {
            Some(build_acl(&[
                (true, GENERIC_ALL, user_sid.as_ptr()),
                (true, GENERIC_ALL, SYSTEM_SID.as_ptr()),
            ])?)
        } else {
            None
        };
        let base_dacl = base
            .as_ref()
            .map_or(existing_dacl.cast_const(), |acl| acl.as_ptr().cast::<ACL>());
        let merged = merged_acl(
            "this process's default DACL",
            base_dacl,
            &[&deny_all, &owner_read],
        )?;
        let default_dacl = TOKEN_DEFAULT_DACL {
            DefaultDacl: merged.0.cast::<ACL>(),
        };
        // SAFETY: `default_dacl` points at `merged`, which outlives the call.
        if unsafe {
            SetTokenInformation(
                adjust.raw(),
                TokenDefaultDacl,
                (&default_dacl as *const TOKEN_DEFAULT_DACL).cast(),
                std::mem::size_of::<TOKEN_DEFAULT_DACL>() as u32,
            )
        } == 0
        {
            return Err(HidingError::Os {
                call: "SetTokenInformation(TokenDefaultDacl)",
                path: "this process".to_string(),
                error: std::io::Error::last_os_error(),
            });
        }

        // SAFETY: a snapshot of every thread; closed below.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return Ok(());
        }
        let snapshot = OwnedHandle::new(snapshot);
        // SAFETY: no preconditions.
        let me = unsafe { GetCurrentProcessId() };
        let deny_thread = [
            Ace {
                allow: false,
                sid: &hidden,
                mask: THREAD_DENY,
                inheritance: NO_INHERITANCE,
            },
            Ace {
                allow: true,
                sid: &OWNER_RIGHTS_SID,
                mask: READ_CONTROL,
                inheritance: NO_INHERITANCE,
            },
        ];
        let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        // SAFETY: `entry.dwSize` is set as the API requires.
        let mut more = unsafe { Thread32First(snapshot.raw(), &mut entry) } != 0;
        while more {
            if entry.th32OwnerProcessID == me {
                // SAFETY: opening a thread of this process by id.
                let thread = unsafe { OpenThread(READ_CONTROL | WRITE_DAC, 0, entry.th32ThreadID) };
                if !thread.is_null() {
                    let thread = OwnedHandle::new(thread);
                    let _ = ensure_object_aces(
                        thread.raw(),
                        SE_KERNEL_OBJECT,
                        "a thread of this process",
                        &deny_thread,
                    );
                }
            }
            // SAFETY: as above.
            more = unsafe { Thread32Next(snapshot.raw(), &mut entry) } != 0;
        }
        Ok(())
    }

    /// The machine-wide lock of [`prepare`], released on drop.
    struct PrepareLock(OwnedHandle);

    impl PrepareLock {
        fn acquire() -> Result<Self, HidingError> {
            let name: Vec<u16> = PREPARE_MUTEX.encode_utf16().chain(std::iter::once(0)).collect();
            // The mutex keeps sandboxed workloads out (they run as the same
            // user): a deny of the sandbox SID, with `OWNER RIGHTS` so the
            // owner's implicit right to rewrite the permissions goes too.
            let hidden = hidden_sid();
            let user = current_user_sid()?;
            let acl_buf = build_acl(&[
                (false, GENERIC_ALL, hidden.as_ptr()),
                (true, READ_CONTROL, OWNER_RIGHTS_SID.as_ptr()),
                (true, GENERIC_ALL, user.as_ptr()),
                (true, GENERIC_ALL, SYSTEM_SID.as_ptr()),
            ])?;
            let mut sd: SECURITY_DESCRIPTOR = unsafe { std::mem::zeroed() };
            let sd_ptr = (&mut sd as *mut SECURITY_DESCRIPTOR).cast::<c_void>();
            // SAFETY: `sd` is a zeroed descriptor of the right size and the
            // ACL in `acl_buf` outlives the `CreateMutexW` call.
            let ok = unsafe {
                InitializeSecurityDescriptor(sd_ptr, 1) != 0
                    && SetSecurityDescriptorDacl(sd_ptr, 1, acl_buf.as_ptr().cast::<ACL>(), 0) != 0
            };
            if !ok {
                return Err(HidingError::Os {
                    call: "InitializeSecurityDescriptor",
                    path: PREPARE_MUTEX.to_string(),
                    error: std::io::Error::last_os_error(),
                });
            }
            let attributes = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd_ptr,
                bInheritHandle: 0,
            };
            // SAFETY: `name` is NUL-terminated; the handle is closed on drop.
            let handle = unsafe { CreateMutexW(&attributes, 0, name.as_ptr()) };
            if handle.is_null() {
                return Err(HidingError::Os {
                    call: "CreateMutexW",
                    path: PREPARE_MUTEX.to_string(),
                    error: std::io::Error::last_os_error(),
                });
            }
            let handle = OwnedHandle::new(handle);
            // SAFETY: a mutex handle this function owns. An abandoned mutex
            // (WAIT_ABANDONED) is owned as well: its previous holder exited,
            // and every entry is checked again by this preparation. The wait
            // is bounded, so a holder that never lets go refuses the launch
            // instead of hanging it.
            match unsafe { WaitForSingleObject(handle.raw(), PREPARE_WAIT_MS) } {
                WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Self(handle)),
                code => Err(HidingError::Os {
                    call: "WaitForSingleObject",
                    path: PREPARE_MUTEX.to_string(),
                    error: if code == 0x102 {
                        std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "another launch held the state-hiding lock for 10 minutes",
                        )
                    } else {
                        std::io::Error::last_os_error()
                    },
                }),
            }
        }
    }

    impl Drop for PrepareLock {
        fn drop(&mut self) {
            // SAFETY: this thread owns the mutex (acquired above).
            unsafe { ReleaseMutex(self.0.raw()) };
        }
    }

    /// A fresh session SID for one launch: a derived SID no other launch
    /// holds, which the workload's default DACL lets in before it keeps
    /// every other sandbox out.
    fn session_sid() -> Vec<u8> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        // SAFETY: no preconditions.
        let pid = unsafe { GetCurrentProcessId() };
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        derived_sid(&format!("session:{pid}:{now}:{n}"))
    }

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }

    fn os_error(call: &'static str, path: &Path, code: u32) -> HidingError {
        HidingError::Os {
            call,
            path: path.display().to_string(),
            error: std::io::Error::from_raw_os_error(code as i32),
        }
    }

    /// A buffer `LocalAlloc`ed by a security call, freed on drop.
    struct LocalBox(*mut c_void);

    impl Drop for LocalBox {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: the pointer came from a call documented to
                // allocate it with `LocalAlloc`, and is freed once.
                unsafe { LocalFree(self.0) };
            }
        }
    }

    /// The security descriptor of `path` with the parts `info` names, and
    /// a pointer to its DACL inside it.
    fn security_of(path: &Path, info: u32) -> Result<(LocalBox, *mut ACL), HidingError> {
        let name = wide(path);
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `name` is NUL-terminated; the out-pointers are valid; the
        // descriptor is freed by `LocalBox`.
        let rc = unsafe {
            GetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                info,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut dacl,
                std::ptr::null_mut(),
                &mut sd,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(os_error("GetNamedSecurityInfoW", path, rc));
        }
        Ok((LocalBox(sd), dacl))
    }

    /// Whether `dacl` holds an explicit (not inherited) ACE of `ace`'s kind,
    /// SID and inheritance granting or denying at least its mask.
    fn has_explicit_ace(dacl: *const ACL, ace: &Ace<'_>) -> bool {
        if dacl.is_null() {
            return false;
        }
        let mut info = ACL_SIZE_INFORMATION {
            AceCount: 0,
            AclBytesInUse: 0,
            AclBytesFree: 0,
        };
        // SAFETY: `dacl` is a valid ACL from a security call.
        let ok = unsafe {
            GetAclInformation(
                dacl,
                (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        };
        if ok == 0 {
            return false;
        }
        let want_type = if ace.allow {
            ACCESS_ALLOWED_ACE_TYPE
        } else {
            ACCESS_DENIED_ACE_TYPE
        };
        let flag_bits = (OBJECT_INHERIT | CONTAINER_INHERIT | INHERIT_ONLY) as u8;
        for index in 0..info.AceCount {
            let mut raw: *mut c_void = std::ptr::null_mut();
            // SAFETY: `index` is below the ACL's ACE count.
            if unsafe { GetAce(dacl, index, &mut raw) } == 0 || raw.is_null() {
                continue;
            }
            // SAFETY: every ACE starts with an `ACE_HEADER`.
            let header = unsafe { &*(raw as *const ACE_HEADER) };
            if header.AceType != want_type
                || header.AceFlags & INHERITED != 0
                || header.AceFlags & flag_bits != ace.inheritance as u8
            {
                continue;
            }
            // SAFETY: an allowed or denied ACE (checked above) has
            // `ACCESS_ALLOWED_ACE`'s layout.
            let body = unsafe { &*(raw as *const ACCESS_ALLOWED_ACE) };
            if body.Mask & ace.mask != ace.mask {
                continue;
            }
            let sid_ptr = std::ptr::addr_of!(body.SidStart) as PSID;
            // SAFETY: the SID of an allowed/denied ACE starts at `SidStart`
            // and lies within the ACE; `GetLengthSid` reads its header.
            let len = unsafe { GetLengthSid(sid_ptr) } as usize;
            // SAFETY: `len` bytes from `sid_ptr` are the SID, inside the ACL.
            let sid = unsafe { std::slice::from_raw_parts(sid_ptr as *const u8, len) };
            if sid == ace.sid {
                return true;
            }
        }
        false
    }

    /// `dacl` with each of `missing` added (canonical order), as a
    /// `LocalAlloc`ed ACL.
    fn merged_acl(
        path: &str,
        dacl: *const ACL,
        missing: &[&Ace<'_>],
    ) -> Result<LocalBox, HidingError> {
        let entries: Vec<EXPLICIT_ACCESS_W> = missing
            .iter()
            .map(|ace| EXPLICIT_ACCESS_W {
                grfAccessPermissions: ace.mask,
                grfAccessMode: if ace.allow { GRANT_ACCESS } else { DENY_ACCESS },
                grfInheritance: ace.inheritance,
                Trustee: TRUSTEE_W {
                    pMultipleTrustee: std::ptr::null_mut(),
                    MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
                    TrusteeForm: TRUSTEE_IS_SID,
                    TrusteeType: TRUSTEE_IS_UNKNOWN,
                    ptstrName: ace.sid.as_ptr() as *mut u16,
                },
            })
            .collect();
        let mut new_acl: *mut ACL = std::ptr::null_mut();
        // SAFETY: `entries` point at SIDs alive for this call; `dacl` is the
        // current DACL (or null); the new ACL is freed by `LocalBox`.
        let rc =
            unsafe { SetEntriesInAclW(entries.len() as u32, entries.as_ptr(), dacl, &mut new_acl) };
        if rc != ERROR_SUCCESS {
            return Err(HidingError::Os {
                call: "SetEntriesInAclW",
                path: path.to_string(),
                error: std::io::Error::from_raw_os_error(rc as i32),
            });
        }
        Ok(LocalBox(new_acl.cast()))
    }

    /// Add to `path`'s DACL each of `aces` (inheritable ones among them) it
    /// does not hold yet, and carry them to everything below `path`. A
    /// directory whose entries are all there but whose last propagation never
    /// finished (no [`propagated_marker`]) is propagated again. Returns
    /// whether anything changed.
    fn ensure_aces_propagated(path: &Path, aces: &[Ace<'_>]) -> Result<bool, HidingError> {
        let marker = propagated_marker();
        let marker_ace = Ace {
            allow: false,
            sid: &marker,
            mask: FILE_READ_DATA,
            inheritance: NO_INHERITANCE,
        };
        let (_sd, dacl) = security_of(path, DACL_SECURITY_INFORMATION)?;
        refuse_null_dacl(path, dacl)?;
        let missing: Vec<&Ace<'_>> = aces.iter().filter(|a| !has_explicit_ace(dacl, a)).collect();
        if missing.is_empty() && has_explicit_ace(dacl, &marker_ace) {
            return Ok(false);
        }
        let new_acl = merged_acl(&path.display().to_string(), dacl, &missing)?;
        let name = wide(path);
        // SAFETY: `name` is NUL-terminated and the ACL valid. Windows carries
        // the inheritable entries to every existing child (and records
        // nothing if it stops part way, which the marker below detects).
        let rc = unsafe {
            SetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                new_acl.0 as *const ACL,
                std::ptr::null(),
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(os_error("SetNamedSecurityInfoW", path, rc));
        }
        ensure_aces_here(path, &[marker_ace])?;
        Ok(true)
    }

    /// Add to `path`'s own DACL each of `aces` (none inheritable) it does
    /// not hold yet, without touching anything below it (`SetFileSecurityW`
    /// does not propagate). Returns whether anything changed.
    fn ensure_aces_here(path: &Path, aces: &[Ace<'_>]) -> Result<bool, HidingError> {
        let (sd, dacl) = security_of(path, DACL_SECURITY_INFORMATION)?;
        refuse_null_dacl(path, dacl)?;
        let missing: Vec<&Ace<'_>> = aces.iter().filter(|a| !has_explicit_ace(dacl, a)).collect();
        if missing.is_empty() {
            return Ok(false);
        }
        let new_acl = merged_acl(&path.display().to_string(), dacl, &missing)?;
        let mut control: u16 = 0;
        let mut revision: u32 = 0;
        // SAFETY: `sd` is the descriptor `security_of` returned.
        unsafe { GetSecurityDescriptorControl(sd.0, &mut control, &mut revision) };
        let mut absolute: SECURITY_DESCRIPTOR = unsafe { std::mem::zeroed() };
        let absolute_ptr = (&mut absolute as *mut SECURITY_DESCRIPTOR).cast::<c_void>();
        // SAFETY: `absolute` is a zeroed descriptor of the right size; the
        // ACL outlives the call below.
        let ok = unsafe {
            InitializeSecurityDescriptor(absolute_ptr, 1) != 0
                && SetSecurityDescriptorDacl(absolute_ptr, 1, new_acl.0 as *const ACL, 0) != 0
                && SetSecurityDescriptorControl(
                    absolute_ptr,
                    SE_DACL_AUTO_INHERITED | SE_DACL_PROTECTED,
                    control & (SE_DACL_AUTO_INHERITED | SE_DACL_PROTECTED),
                ) != 0
        };
        if !ok {
            return Err(HidingError::Os {
                call: "InitializeSecurityDescriptor",
                path: path.display().to_string(),
                error: std::io::Error::last_os_error(),
            });
        }
        let name = wide(path);
        // SAFETY: `name` is NUL-terminated and `absolute` a valid descriptor.
        if unsafe { SetFileSecurityW(name.as_ptr(), DACL_SECURITY_INFORMATION, absolute_ptr) } == 0
        {
            return Err(HidingError::Os {
                call: "SetFileSecurityW",
                path: path.display().to_string(),
                error: std::io::Error::last_os_error(),
            });
        }
        Ok(true)
    }

    /// Add `aces` to the DACL of the kernel object `handle` (a process or a
    /// thread) when missing.
    fn ensure_object_aces(
        handle: HANDLE,
        object_type: SE_OBJECT_TYPE,
        what: &str,
        aces: &[Ace<'_>],
    ) -> Result<(), HidingError> {
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `handle` is valid with READ_CONTROL; the descriptor is
        // freed by `LocalBox`.
        let rc = unsafe {
            GetSecurityInfo(
                handle,
                object_type,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut dacl,
                std::ptr::null_mut(),
                &mut sd,
            )
        };
        let _sd = LocalBox(sd);
        if rc != ERROR_SUCCESS {
            return Err(HidingError::Os {
                call: "GetSecurityInfo",
                path: what.to_string(),
                error: std::io::Error::from_raw_os_error(rc as i32),
            });
        }
        let missing: Vec<&Ace<'_>> = aces.iter().filter(|a| !has_explicit_ace(dacl, a)).collect();
        if missing.is_empty() {
            return Ok(());
        }
        let new_acl = merged_acl(what, dacl, &missing)?;
        // SAFETY: `handle` is valid with WRITE_DAC; the ACL is valid.
        let rc = unsafe {
            SetSecurityInfo(
                handle,
                object_type,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                new_acl.0 as *const ACL,
                std::ptr::null(),
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(HidingError::Os {
                call: "SetSecurityInfo",
                path: what.to_string(),
                error: std::io::Error::from_raw_os_error(rc as i32),
            });
        }
        Ok(())
    }

    /// Refuse to add entries to a NULL DACL (everyone allowed everything):
    /// a DACL built from it would hold only the new entries and lock the
    /// user out.
    fn refuse_null_dacl(path: &Path, dacl: *const ACL) -> Result<(), HidingError> {
        if dacl.is_null() {
            return Err(HidingError::Os {
                call: "GetNamedSecurityInfoW",
                path: path.display().to_string(),
                error: std::io::Error::other(
                    "it has a NULL DACL (no access control at all); give it permissions first",
                ),
            });
        }
        Ok(())
    }

    /// An ACL holding `entries` (allow?, mask, SID) in the order given, in a
    /// buffer aligned for it.
    fn build_acl(entries: &[(bool, u32, *const u8)]) -> Result<Vec<u32>, HidingError> {
        let mut buf = vec![0u32; 256];
        let acl = buf.as_mut_ptr().cast::<ACL>();
        // SAFETY: `buf` is 1 KiB and aligned for an ACL; each SID pointer is
        // valid for its call (the caller keeps them alive).
        let mut ok = unsafe { InitializeAcl(acl, (buf.len() * 4) as u32, ACL_REVISION) != 0 };
        for (allow, mask, sid) in entries {
            ok = ok
                && unsafe {
                    if *allow {
                        AddAccessAllowedAce(acl, ACL_REVISION, *mask, *sid as PSID)
                    } else {
                        AddAccessDeniedAce(acl, ACL_REVISION, *mask, *sid as PSID)
                    }
                } != 0;
        }
        if !ok {
            return Err(HidingError::Os {
                call: "InitializeAcl",
                path: "an access-control list".to_string(),
                error: std::io::Error::last_os_error(),
            });
        }
        Ok(buf)
    }

    /// The SID of this process's user.
    fn current_user_sid() -> Result<Vec<u8>, HidingError> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: this process's own token, for querying.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(HidingError::Os {
                call: "OpenProcessToken",
                path: "this process".to_string(),
                error: std::io::Error::last_os_error(),
            });
        }
        let token = OwnedHandle::new(token);
        let user = token_information(token.raw(), TokenUser)?;
        // SAFETY: the buffer holds a `TOKEN_USER`; its SID lies inside it.
        let sid = unsafe {
            let sid = (*(user.as_ptr() as *const TOKEN_USER)).User.Sid;
            std::slice::from_raw_parts(sid as *const u8, GetLengthSid(sid) as usize).to_vec()
        };
        Ok(sid)
    }

    /// The token information of class `class`, in a buffer aligned for it.
    fn token_information(token: HANDLE, class: i32) -> Result<Vec<u64>, HidingError> {
        let mut needed = 0u32;
        // SAFETY: a size query with a null buffer.
        unsafe { GetTokenInformation(token, class, std::ptr::null_mut(), 0, &mut needed) };
        let mut buffer = vec![0u64; (needed as usize).div_ceil(8).max(1)];
        // SAFETY: `buffer` holds `needed` bytes.
        let ok = unsafe {
            GetTokenInformation(
                token,
                class,
                buffer.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        };
        if ok == 0 {
            return Err(HidingError::Os {
                call: "GetTokenInformation",
                path: "the launcher's token".to_string(),
                error: std::io::Error::last_os_error(),
            });
        }
        Ok(buffer)
    }

    /// The restricted primary token of the workload: the launcher's token
    /// without its privileges (`DISABLE_MAX_PRIVILEGE` keeps only the
    /// bypass-traverse privilege), restricted to its user, its enabled
    /// groups, `RESTRICTED`, the sandbox SID `hidden`, the launch's
    /// `session` SID and the carve-out SIDs `carve_sids`; with a default
    /// DACL that lets the session in, keeps every other sandbox out, and
    /// lets the user and SYSTEM in, for the processes and objects the
    /// workload creates.
    fn restricted_token(
        hidden: &[u8],
        session: &[u8],
        carve_sids: &[Vec<u8>],
    ) -> Result<OwnedHandle, HidingError> {
        let mut process_token: HANDLE = std::ptr::null_mut();
        // SAFETY: the pseudo-handle of the current process; the out-pointer
        // is valid.
        let ok = unsafe {
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_DUPLICATE
                    | TOKEN_QUERY
                    | TOKEN_ASSIGN_PRIMARY
                    | TOKEN_ADJUST_DEFAULT
                    | TOKEN_ADJUST_SESSIONID,
                &mut process_token,
            )
        };
        if ok == 0 {
            return Err(HidingError::Os {
                call: "OpenProcessToken",
                path: "the launcher's process".to_string(),
                error: std::io::Error::last_os_error(),
            });
        }
        let process_token = OwnedHandle::new(process_token);

        let user = token_information(process_token.raw(), TokenUser)?;
        let groups = token_information(process_token.raw(), TokenGroups)?;
        // SAFETY: the buffer holds a `TOKEN_USER` as returned above.
        let user_sid: PSID = unsafe { (*(user.as_ptr() as *const TOKEN_USER)).User.Sid };
        let mut restrict: Vec<SID_AND_ATTRIBUTES> = vec![SID_AND_ATTRIBUTES {
            Sid: user_sid,
            Attributes: 0,
        }];
        // SAFETY: the buffer holds a `TOKEN_GROUPS` as returned by
        // `GetTokenInformation`, alive until the token is made.
        unsafe {
            let groups = &*(groups.as_ptr() as *const TOKEN_GROUPS);
            let list =
                std::slice::from_raw_parts(groups.Groups.as_ptr(), groups.GroupCount as usize);
            for group in list {
                let attrs = group.Attributes;
                if attrs & SE_GROUP_ENABLED != 0
                    && attrs & (SE_GROUP_USE_FOR_DENY_ONLY | SE_GROUP_INTEGRITY) == 0
                {
                    restrict.push(SID_AND_ATTRIBUTES {
                        Sid: group.Sid,
                        Attributes: 0,
                    });
                }
            }
        }
        let mut extra: Vec<Vec<u8>> =
            vec![RESTRICTED_SID.to_vec(), hidden.to_vec(), session.to_vec()];
        extra.extend(carve_sids.iter().cloned());
        for sid in &mut extra {
            restrict.push(SID_AND_ATTRIBUTES {
                Sid: sid.as_mut_ptr().cast(),
                Attributes: 0,
            });
        }

        let mut restricted: HANDLE = std::ptr::null_mut();
        // SAFETY: every SID pointer in `restrict` points into `user`,
        // `groups` or `extra`, all alive for this call.
        let ok = unsafe {
            CreateRestrictedToken(
                process_token.raw(),
                DISABLE_MAX_PRIVILEGE,
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
                restrict.len() as u32,
                restrict.as_ptr(),
                &mut restricted,
            )
        };
        if ok == 0 {
            return Err(HidingError::Os {
                call: "CreateRestrictedToken",
                path: "the launcher's token".to_string(),
                error: std::io::Error::last_os_error(),
            });
        }
        let restricted = OwnedHandle::new(restricted);

        // A process started with this token gets its own copy of it, whose
        // permissions come from this default DACL, as the process's own do; so
        // the workload reaches its own token and no other session does.
        // The default DACL, in this order (non-canonical on purpose): the
        // session first, so the workload reaches its own processes; then a
        // deny of every sandbox, so no other session does; then `OWNER
        // RIGHTS` (read the permissions only), which takes the owner's
        // implicit right to rewrite them from every sandbox, since the
        // workloads all run as the owner; then the user and SYSTEM, as a
        // default DACL has them.
        let mut acl_buf = vec![0u32; 256];
        let acl = acl_buf.as_mut_ptr().cast::<ACL>();
        // SAFETY: `acl_buf` is 1 KiB, aligned for an ACL, and outlives the
        // `SetTokenInformation` call; every SID is valid for its call.
        let built = unsafe {
            InitializeAcl(acl, (acl_buf.len() * 4) as u32, ACL_REVISION) != 0
                && AddAccessAllowedAce(acl, ACL_REVISION, GENERIC_ALL, session.as_ptr() as PSID)
                    != 0
                && AddAccessDeniedAce(acl, ACL_REVISION, GENERIC_ALL, hidden.as_ptr() as PSID) != 0
                && AddAccessAllowedAce(
                    acl,
                    ACL_REVISION,
                    READ_CONTROL,
                    OWNER_RIGHTS_SID.as_ptr() as PSID,
                ) != 0
                && AddAccessAllowedAce(acl, ACL_REVISION, GENERIC_ALL, user_sid) != 0
                && AddAccessAllowedAce(acl, ACL_REVISION, GENERIC_ALL, SYSTEM_SID.as_ptr() as PSID)
                    != 0
        };
        let default_dacl = TOKEN_DEFAULT_DACL { DefaultDacl: acl };
        // SAFETY: `default_dacl` points at the ACL built above.
        let set = built
            && unsafe {
                SetTokenInformation(
                    restricted.raw(),
                    TokenDefaultDacl,
                    (&default_dacl as *const TOKEN_DEFAULT_DACL).cast(),
                    std::mem::size_of::<TOKEN_DEFAULT_DACL>() as u32,
                )
            } != 0;
        if !set {
            return Err(HidingError::Os {
                call: "SetTokenInformation(TokenDefaultDacl)",
                path: "the sandbox token".to_string(),
                error: std::io::Error::last_os_error(),
            });
        }
        drop(user);
        drop(groups);
        Ok(restricted)
    }

    /// An impersonation copy of `primary`, for `AccessCheck`.
    fn impersonation_token(primary: HANDLE) -> Result<OwnedHandle, HidingError> {
        let mut out: HANDLE = std::ptr::null_mut();
        // SAFETY: `primary` is a valid token handle; the out-pointer is valid.
        let ok = unsafe {
            DuplicateTokenEx(
                primary,
                TOKEN_QUERY | TOKEN_IMPERSONATE | TOKEN_DUPLICATE,
                std::ptr::null(),
                SecurityImpersonation,
                TokenImpersonation,
                &mut out,
            )
        };
        if ok == 0 {
            return Err(HidingError::Os {
                call: "DuplicateTokenEx",
                path: "the sandbox token".to_string(),
                error: std::io::Error::last_os_error(),
            });
        }
        Ok(OwnedHandle::new(out))
    }

    /// Whether `token` is granted `right` on `path` by its security
    /// descriptor, as the kernel would decide an open.
    fn access_granted(token: &OwnedHandle, path: &Path, right: u32) -> Result<bool, HidingError> {
        let (sd, _) = security_of(
            path,
            OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
        )?;
        let mut privileges = [0u64; 8];
        let mut privileges_len = std::mem::size_of_val(&privileges) as u32;
        let mut granted = 0u32;
        let mut status = 0;
        // SAFETY: `sd` is a complete self-relative descriptor; the token is
        // an impersonation token; the buffers are valid for their lengths.
        let ok = unsafe {
            AccessCheck(
                sd.0,
                token.raw(),
                right,
                &FILE_MAPPING,
                privileges.as_mut_ptr().cast::<PRIVILEGE_SET>(),
                &mut privileges_len,
                &mut granted,
                &mut status,
            )
        };
        if ok == 0 {
            return Err(HidingError::Os {
                call: "AccessCheck",
                path: path.display().to_string(),
                error: std::io::Error::last_os_error(),
            });
        }
        Ok(status != 0 && granted & right == right)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derived_sids_are_resource_manager_sids_and_stable() {
        let sid = hidden_sid();
        assert_eq!(sid.len(), 24);
        assert!(
            sid_string(&sid).starts_with("S-1-9-"),
            "{}",
            sid_string(&sid)
        );
        assert_eq!(sid, hidden_sid());
        assert_eq!(sid_string(&sid).split('-').count(), 7);
    }

    /// A carve-out SID belongs to one path and one access: two spellings of
    /// a path share it, another path or the other access does not, and none
    /// is the sandbox SID.
    #[test]
    fn carve_out_sids_name_one_path_and_access() {
        let a = carve_out_sid(
            Path::new(r"C:\Users\u\AppData\Roaming\agent-harbor\session-secrets\s1"),
            true,
        );
        let same = carve_out_sid(
            Path::new("c:/users/U/appdata/roaming/agent-harbor/session-secrets/s1/"),
            true,
        );
        let other = carve_out_sid(
            Path::new(r"C:\Users\u\AppData\Roaming\agent-harbor\session-secrets\s2"),
            true,
        );
        let read_only = carve_out_sid(
            Path::new(r"C:\Users\u\AppData\Roaming\agent-harbor\session-secrets\s1"),
            false,
        );
        assert_eq!(a, same);
        assert_ne!(a, other);
        assert_ne!(a, read_only);
        assert_ne!(a, hidden_sid());
    }
}

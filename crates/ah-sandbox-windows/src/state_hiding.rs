// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Kernel-enforced hiding of Agent Harbor's sensitive state from a Windows
//! sandbox (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.3.1, audit
//! #699).
//!
//! What is hidden is decided once for every platform
//! ([`ah_domain_types::windows_state_hiding::WindowsHidePlan`]); this module
//! enforces it with Windows access control, which the kernel applies to every
//! process of the session whatever API it calls and whether or not the
//! interpose shim is loaded into it:
//!
//! - The workload runs with a **restricted token**. Its restricting SIDs are
//!   the launcher's own enabled SIDs (so the workload reaches what the user
//!   reaches), plus the **sandbox SID** ([`hidden_sid`]) and one **carve-out
//!   SID** per path the plan re-allows ([`carve_out_sid`]). A process created
//!   with that token, and every process it creates, carries it.
//! - Each hidden path carries an explicit **deny** for the sandbox SID,
//!   inherited by everything below it, so a file Agent Harbor creates there
//!   later is hidden too, and an explicit `OWNER RIGHTS` allow that replaces
//!   the owner's implicit right to rewrite the permissions (the workload runs
//!   as the owner).
//! - Each carve-out carries an explicit **allow** for its own SID, which a
//!   Windows access check reads before the inherited deny; only a launch
//!   that was handed the path holds that SID.
//!
//! The entries are durable: they name SIDs no unsandboxed process holds, so
//! they change nothing for the user, the daemon or any other program, and a
//! launch adds only those still missing. Before the workload starts, the
//! launcher checks the plan against the real token with `AccessCheck` and
//! refuses the launch if any hidden path is still reachable.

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
    windows_hide_plan(
        &env,
        WindowsHideLaunch {
            sensitive_paths: &sensitive,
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
    /// Not available on this platform.
    #[error("the Windows sandbox's state hiding is available on Windows only")]
    Unsupported,
}

#[cfg(windows)]
pub use windows_impl::{PreparedHiding, prepare};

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

#[cfg(windows)]
mod windows_impl {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::{Path, PathBuf};

    use windows_sys::Win32::Foundation::{ERROR_SUCCESS, HANDLE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        DENY_ACCESS, EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW, NO_MULTIPLE_TRUSTEE,
        SE_FILE_OBJECT, SetEntriesInAclW, SetNamedSecurityInfoW, TRUSTEE_IS_SID,
        TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
    };
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AccessCheck, AclSizeInformation,
        CreateRestrictedToken, DACL_SECURITY_INFORMATION, DuplicateTokenEx, GENERIC_MAPPING,
        GROUP_SECURITY_INFORMATION, GetAce, GetAclInformation, GetLengthSid, GetTokenInformation,
        INHERIT_ONLY, INHERITED_ACE, NO_INHERITANCE, OWNER_SECURITY_INFORMATION, PRIVILEGE_SET,
        PSECURITY_DESCRIPTOR, PSID, SID_AND_ATTRIBUTES, SUB_CONTAINERS_AND_OBJECTS_INHERIT,
        SecurityImpersonation, TOKEN_GROUPS, TOKEN_USER, TokenGroups, TokenImpersonation,
        TokenUser,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_ALL_ACCESS, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
        FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_TRAVERSE, FILE_WRITE_DATA, READ_CONTROL,
        SYNCHRONIZE, WRITE_DAC, WRITE_OWNER,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    use ah_domain_types::windows_state_hiding::{WindowsHidePlan, same_path, strictly_inside};

    use super::{HidingError, carve_out_sid, hidden_sid, sid_string};
    use crate::token::OwnedHandle;

    const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
    const ACCESS_DENIED_ACE_TYPE: u8 = 1;
    const SE_GROUP_ENABLED: u32 = 0x4;
    const SE_GROUP_USE_FOR_DENY_ONLY: u32 = 0x10;
    const SE_GROUP_INTEGRITY: u32 = 0x20;
    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_DUPLICATE: u32 = 0x0002;
    const TOKEN_ASSIGN_PRIMARY: u32 = 0x0001;
    const TOKEN_IMPERSONATE: u32 = 0x0004;
    const TOKEN_ADJUST_DEFAULT: u32 = 0x0080;
    const TOKEN_ADJUST_SESSIONID: u32 = 0x0100;

    /// `OWNER RIGHTS` (S-1-3-4): an ACE for it replaces the rights the
    /// owner of an object holds implicitly (`READ_CONTROL`, `WRITE_DAC`).
    const OWNER_RIGHTS_SID: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 3, 4, 0, 0, 0];
    /// `RESTRICTED` (S-1-5-12), which system objects grant restricted
    /// tokens.
    const RESTRICTED_SID: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 5, 12, 0, 0, 0];

    /// What a hidden directory denies the sandbox on itself: everything but
    /// reading its attributes and passing through it, so a carve-out below
    /// it stays reachable by its path.
    const HIDDEN_DIR_SELF_DENY: u32 =
        FILE_ALL_ACCESS & !(FILE_READ_ATTRIBUTES | FILE_TRAVERSE | SYNCHRONIZE);
    /// What every hidden path denies the sandbox below it, and a hidden file
    /// on itself.
    const HIDDEN_DENY: u32 = FILE_ALL_ACCESS;
    /// The owner's rights, held through an `OWNER RIGHTS` ACE instead of
    /// implicitly, so the sandbox deny before it applies to them.
    const OWNER_RIGHTS_ALLOW: u32 = READ_CONTROL | WRITE_DAC;
    /// What a read-write carve-out allows its launch: everything but
    /// changing its permissions or owner.
    const READ_WRITE_ALLOW: u32 = FILE_ALL_ACCESS & !(WRITE_DAC | WRITE_OWNER);
    /// What a read-only carve-out allows its launch.
    const READ_ONLY_ALLOW: u32 = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
    /// What a directory between a hidden path and a carve-out allows the
    /// carve-out's launch: its attributes and passing through.
    const PASSAGE_ALLOW: u32 = FILE_READ_ATTRIBUTES | FILE_TRAVERSE | SYNCHRONIZE;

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
    }

    impl PreparedHiding {
        /// The restricted primary token to create the workload with.
        pub fn primary_token(&self) -> HANDLE {
            self.token.raw()
        }
    }

    /// One access-control entry to have on a path.
    struct Ace<'a> {
        allow: bool,
        sid: &'a [u8],
        mask: u32,
        inheritance: u32,
    }

    /// Put `plan` in place, build the restricted token, and check the plan
    /// against it.
    ///
    /// # Errors
    ///
    /// Any failure to create a state root, to change a path's permissions,
    /// to build the token, or a check that finds the plan unenforced: the
    /// launch must not start.
    pub fn prepare(plan: &WindowsHidePlan) -> Result<PreparedHiding, HidingError> {
        let hidden = hidden_sid();
        let started = std::time::Instant::now();
        let mut changed_paths = 0usize;
        for root in &plan.hidden_roots {
            if std::fs::symlink_metadata(root).is_err() {
                std::fs::create_dir_all(root).map_err(|error| HidingError::Os {
                    call: "create_dir_all",
                    path: root.display().to_string(),
                    error,
                })?;
            }
        }
        for grant in &plan.read_write {
            if std::fs::symlink_metadata(grant).is_err() {
                std::fs::create_dir_all(grant).map_err(|error| HidingError::Os {
                    call: "create_dir_all",
                    path: grant.display().to_string(),
                    error,
                })?;
            }
        }

        // Shallow paths first, so a parent's inherited entries reach a
        // child before the child's own are added.
        let mut hidden_paths: Vec<&PathBuf> = plan.hidden.iter().collect();
        hidden_paths.sort_by_key(|p| p.components().count());
        for path in hidden_paths {
            let Ok(meta) = std::fs::symlink_metadata(path) else {
                continue; // an entry that does not exist yet
            };
            let aces: Vec<Ace<'_>> = if meta.is_dir() {
                vec![
                    Ace {
                        allow: false,
                        sid: &hidden,
                        mask: HIDDEN_DIR_SELF_DENY,
                        inheritance: NO_INHERITANCE,
                    },
                    Ace {
                        allow: false,
                        sid: &hidden,
                        mask: HIDDEN_DENY,
                        inheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT | INHERIT_ONLY,
                    },
                    Ace {
                        allow: true,
                        sid: &OWNER_RIGHTS_SID,
                        mask: OWNER_RIGHTS_ALLOW,
                        inheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
                    },
                ]
            } else {
                vec![
                    Ace {
                        allow: false,
                        sid: &hidden,
                        mask: HIDDEN_DENY,
                        inheritance: NO_INHERITANCE,
                    },
                    Ace {
                        allow: true,
                        sid: &OWNER_RIGHTS_SID,
                        mask: OWNER_RIGHTS_ALLOW,
                        inheritance: NO_INHERITANCE,
                    },
                ]
            };
            changed_paths += usize::from(ensure_aces(path, &aces)?);
        }

        let mut carve_sids: Vec<Vec<u8>> = Vec::new();
        for (path, read_write) in plan.carve_outs() {
            let sid = carve_out_sid(path, read_write);
            let Ok(meta) = std::fs::symlink_metadata(path) else {
                continue; // a configuration file that does not exist
            };
            let (mask, inheritance) = match (read_write, meta.is_dir()) {
                (true, true) => (READ_WRITE_ALLOW, SUB_CONTAINERS_AND_OBJECTS_INHERIT),
                (true, false) => (READ_WRITE_ALLOW, NO_INHERITANCE),
                (false, true) => (READ_ONLY_ALLOW, SUB_CONTAINERS_AND_OBJECTS_INHERIT),
                (false, false) => (READ_ONLY_ALLOW, NO_INHERITANCE),
            };
            changed_paths += usize::from(ensure_aces(
                path,
                &[Ace {
                    allow: true,
                    sid: &sid,
                    mask,
                    inheritance,
                }],
            )?);
            for (dir, to) in &plan.passages {
                if same_path(to, path) && std::fs::symlink_metadata(dir).is_ok() {
                    changed_paths += usize::from(ensure_aces(
                        dir,
                        &[Ace {
                            allow: true,
                            sid: &sid,
                            mask: PASSAGE_ALLOW,
                            inheritance: NO_INHERITANCE,
                        }],
                    )?);
                }
            }
            carve_sids.push(sid);
        }

        let token = restricted_token(&hidden, &carve_sids)?;
        let prepared = PreparedHiding {
            token,
            plan: plan.clone(),
            changed_paths,
        };
        verify(&prepared)?;
        tracing::info!(
            target: "ah::sandbox::windows",
            hidden = plan.hidden.len(),
            hidden_roots = plan.hidden_roots.len(),
            carve_outs = plan.read_only.len() + plan.read_write.len(),
            changed_paths,
            elapsed_ms = started.elapsed().as_millis() as u64,
            sandbox_sid = %sid_string(&hidden),
            "Windows sandbox: Agent Harbor state hidden from the workload"
        );
        Ok(prepared)
    }

    /// Check `prepared`'s plan against its token: every existing hidden path,
    /// and every existing direct child of a hidden root, denies the token
    /// each of [`DENIED_RIGHTS`] (a carve-out and the directories leading to
    /// one excepted); each read-write carve-out grants reading and writing,
    /// each read-only one reading and not writing.
    fn verify(prepared: &PreparedHiding) -> Result<(), HidingError> {
        let plan = &prepared.plan;
        let impersonation = impersonation_token(prepared.primary_token())?;
        // A carve-out and what is inside it are reachable by design; every
        // other path, the hidden roots and the passages included, must deny
        // each right (a passage allows only attributes and traversal).
        let in_carve_out = |path: &Path| {
            plan.carve_outs().any(|(c, _)| same_path(c, path) || strictly_inside(path, c))
        };

        let mut to_check: Vec<PathBuf> = plan.hidden.clone();
        for root in &plan.hidden_roots {
            if let Ok(children) = std::fs::read_dir(root) {
                to_check.extend(children.flatten().map(|c| c.path()));
            }
        }
        for path in &to_check {
            if std::fs::symlink_metadata(path).is_err() || in_carve_out(path) {
                continue;
            }
            for (right, name) in DENIED_RIGHTS {
                if access_granted(&impersonation, path, *right)? {
                    return Err(HidingError::Unenforced {
                        path: path.display().to_string(),
                        right: name,
                        verdict: "still has",
                    });
                }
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
        // SAFETY: `dacl` is a valid ACL from `GetNamedSecurityInfoW`.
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
        let flag_bits = (SUB_CONTAINERS_AND_OBJECTS_INHERIT | INHERIT_ONLY) as u8;
        for index in 0..info.AceCount {
            let mut raw: *mut c_void = std::ptr::null_mut();
            // SAFETY: `index` is below the ACL's ACE count.
            if unsafe { GetAce(dacl, index, &mut raw) } == 0 || raw.is_null() {
                continue;
            }
            // SAFETY: every ACE starts with an `ACE_HEADER`; allowed and
            // denied ACEs share `ACCESS_ALLOWED_ACE`'s layout.
            let header = unsafe { &*(raw as *const ACE_HEADER) };
            if header.AceType != want_type
                || header.AceFlags & INHERITED_ACE as u8 != 0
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

    /// Add to `path`'s DACL each of `aces` it does not hold yet, letting
    /// Windows carry inheritable ones to what is below it. Returns whether
    /// the DACL changed.
    fn ensure_aces(path: &Path, aces: &[Ace<'_>]) -> Result<bool, HidingError> {
        let (_sd, dacl) = security_of(path, DACL_SECURITY_INFORMATION)?;
        let missing: Vec<&Ace<'_>> = aces.iter().filter(|a| !has_explicit_ace(dacl, a)).collect();
        if missing.is_empty() {
            return Ok(false);
        }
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
            return Err(os_error("SetEntriesInAclW", path, rc));
        }
        let _new = LocalBox(new_acl.cast());
        let name = wide(path);
        // SAFETY: `name` is NUL-terminated and `new_acl` a valid ACL.
        let rc = unsafe {
            SetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                new_acl,
                std::ptr::null(),
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(os_error("SetNamedSecurityInfoW", path, rc));
        }
        Ok(true)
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

    /// The restricted primary token of the workload: the launcher's token,
    /// restricted to its user, its enabled groups, `RESTRICTED`, the sandbox
    /// SID `hidden` and the carve-out SIDs `carve_sids`. Privileges and
    /// groups are kept as they are, so the workload can do what the user can
    /// except reach what the plan denies the sandbox SID.
    fn restricted_token(hidden: &[u8], carve_sids: &[Vec<u8>]) -> Result<OwnedHandle, HidingError> {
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
        let mut restrict: Vec<SID_AND_ATTRIBUTES> = Vec::new();
        // SAFETY: the buffers hold a `TOKEN_USER` and a `TOKEN_GROUPS` as
        // returned by `GetTokenInformation`, alive until the token is made.
        unsafe {
            let user = &*(user.as_ptr() as *const TOKEN_USER);
            restrict.push(SID_AND_ATTRIBUTES {
                Sid: user.User.Sid,
                Attributes: 0,
            });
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
        let mut extra: Vec<Vec<u8>> = vec![RESTRICTED_SID.to_vec(), hidden.to_vec()];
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
                0,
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
        Ok(OwnedHandle::new(restricted))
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

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Owner-only key files and directories (`specs/Interactive-Login-Requests.md`
//! APR-AREQ14, "owner-only key files on every platform"; SEC-761).
//!
//! A decision key store creates its directory and its key files owner-only,
//! and checks them every time it opens one. A looser one is refused with an
//! error [`is_looser`] recognizes, and nothing is tightened or loosened
//! silently.
//!
//! - **Unix.** A file is `0600` or tighter, and a directory `0700` or tighter
//!   (no group or other bit). Both are owned by the process's effective uid.
//! - **Windows.** The DACL is protected, so it inherits nothing, and its owner
//!   is the process's user. Its entries, in order: a deny of all access for
//!   the Windows sandbox SID (`ah_domain_types::windows_state_hiding::hidden_sid`),
//!   an allow of all access for the user, and an `OWNER RIGHTS` allow of
//!   `READ_CONTROL | WRITE_DAC`, which takes away the owner's implicit right to
//!   rewrite the DACL (a sandboxed workload runs as the owner). The check
//!   refuses a DACL without that deny, with an allow entry before it, or
//!   without the `OWNER RIGHTS` entry, and any allow entry for anyone but the
//!   user and LocalSystem; a missing (NULL) DACL is refused, and further deny
//!   entries are accepted. A directory is created with these entries,
//!   inheritable by what is created inside it, so a new file is owner-only
//!   from its first byte; a file is then given its own protected DACL.
//!
//! The verdicts ([`unix_mode::verdict`], [`dacl::verdict`]) are pure, so each
//! platform's rule is tested on every platform.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

/// What a checked path is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A key file.
    File,
    /// A key directory.
    Directory,
}

/// The error inside a refusal: `path` is looser than owner-only, because of
/// `why`.
#[derive(Debug)]
struct Looser {
    path: PathBuf,
    why: String,
}

impl std::fmt::Display for Looser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} is looser than owner-only ({}); it is refused, not used",
            self.path.display(),
            self.why
        )
    }
}

impl std::error::Error for Looser {}

fn looser(path: &Path, why: String) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        Looser {
            path: path.to_path_buf(),
            why,
        },
    )
}

/// Whether `error` is a refusal of a looser-than-owner-only file or
/// directory.
pub fn is_looser(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|inner| inner.is::<Looser>())
}

/// The Unix rule, as a pure verdict.
pub mod unix_mode {
    use super::Kind;

    /// `Ok` when `mode` has no group or other bit and `owner` is `me`;
    /// otherwise why not, naming the mode or the owner.
    pub fn verdict(mode: u32, owner: u32, me: u32, kind: Kind) -> Result<(), String> {
        let mode = mode & 0o7777;
        if mode & 0o077 != 0 {
            let want = match kind {
                Kind::File => "0600",
                Kind::Directory => "0700",
            };
            return Err(format!(
                "mode {mode:04o}: group or others have access; want {want} or tighter"
            ));
        }
        if owner != me {
            return Err(format!(
                "owned by uid {owner}, not by this store's uid {me}"
            ));
        }
        Ok(())
    }
}

/// The Windows rule, as a pure verdict over what a DACL says.
pub mod dacl {
    /// `FILE_ALL_ACCESS`: everything a file or directory grants.
    pub const FILE_ALL_ACCESS: u32 = 0x001F_01FF;
    /// `READ_CONTROL | WRITE_DAC`: the rights an owner holds implicitly, and
    /// all an `OWNER RIGHTS` entry may grant.
    pub const OWNER_RIGHTS_MASK: u32 = 0x0002_0000 | 0x0004_0000;

    /// Whom an entry or the owner names.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Trustee {
        /// The process's own user.
        User,
        /// LocalSystem (`S-1-5-18`).
        System,
        /// `OWNER RIGHTS` (`S-1-3-4`), whose entry replaces the owner's
        /// implicit rights.
        OwnerRights,
        /// The sandbox SID every Windows sandbox token restricts to
        /// (`ah_domain_types::windows_state_hiding::hidden_sid`).
        Sandbox,
        /// Anyone else, by SID string.
        Other(String),
    }

    /// An access control entry's type.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum AceKind {
        /// `ACCESS_ALLOWED_ACE_TYPE`.
        Allow,
        /// Any access-denied type.
        Deny,
        /// Any other type, by number (object and callback allow entries
        /// among them).
        Other(u8),
    }

    /// One access control entry.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Ace {
        /// Its type.
        pub kind: AceKind,
        /// Whether it was inherited from a parent.
        pub inherited: bool,
        /// Whether it applies only to what is created inside, not to the
        /// object itself (`INHERIT_ONLY_ACE`).
        pub inherit_only: bool,
        /// The access it allows or denies.
        pub mask: u32,
        /// Whom it names.
        pub trustee: Trustee,
    }

    /// What a security descriptor says about access.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Dacl {
        /// Whether there is a DACL. A NULL DACL grants everyone everything.
        pub present: bool,
        /// Whether it is protected from inheritance (`SE_DACL_PROTECTED`).
        pub protected: bool,
        /// The owner, who may always change the DACL.
        pub owner: Trustee,
        /// Its entries, in order.
        pub aces: Vec<Ace>,
    }

    fn name(trustee: &Trustee) -> &str {
        match trustee {
            Trustee::User => "this user",
            Trustee::System => "LocalSystem",
            Trustee::OwnerRights => "OWNER RIGHTS",
            Trustee::Sandbox => "the sandbox SID",
            Trustee::Other(sid) => sid,
        }
    }

    /// `Ok` when `dacl` is owner-only; otherwise why not. Owner-only means:
    /// a protected DACL owned by the user, nothing inherited, a deny of all
    /// access for the sandbox SID on the object itself before any allow
    /// entry, an `OWNER RIGHTS` allow of at most `READ_CONTROL | WRITE_DAC`
    /// (so the owner, as which a sandboxed workload runs, has no implicit
    /// right to rewrite the DACL), and no other allow entry than the
    /// user's and LocalSystem's.
    pub fn verdict(dacl: &Dacl) -> Result<(), String> {
        if !dacl.present {
            return Err("no DACL: everyone has access".to_string());
        }
        if !dacl.protected {
            return Err("the DACL inherits entries from its parent".to_string());
        }
        if dacl.owner != Trustee::User {
            return Err(format!("owned by {}, not by this user", name(&dacl.owner)));
        }
        let sandbox_deny = dacl.aces.iter().position(|ace| {
            ace.kind == AceKind::Deny
                && ace.trustee == Trustee::Sandbox
                && !ace.inherit_only
                && ace.mask & FILE_ALL_ACCESS == FILE_ALL_ACCESS
        });
        let Some(sandbox_deny) = sandbox_deny else {
            return Err(
                "no entry denying the sandbox SID all access: a sandboxed workload could open it"
                    .to_string(),
            );
        };
        let mut owner_rights = false;
        for (index, ace) in dacl.aces.iter().enumerate() {
            if ace.inherited {
                return Err(format!(
                    "an entry for {} is inherited from the parent",
                    name(&ace.trustee)
                ));
            }
            match (ace.kind, &ace.trustee) {
                (AceKind::Deny, _) => continue,
                (AceKind::Other(kind), trustee) => {
                    return Err(format!(
                        "an entry of type {kind} for {}, which this store does not create",
                        name(trustee)
                    ));
                }
                (AceKind::Allow, _) if index < sandbox_deny => {
                    return Err(format!(
                        "an allow entry for {} comes before the sandbox deny, so it would be \
                         granted to a sandboxed workload first",
                        name(&ace.trustee)
                    ));
                }
                (AceKind::Allow, Trustee::User | Trustee::System) => {}
                (AceKind::Allow, Trustee::OwnerRights) => {
                    if ace.mask & !OWNER_RIGHTS_MASK != 0 {
                        return Err(format!(
                            "the OWNER RIGHTS entry grants {:#x}, more than READ_CONTROL and \
                             WRITE_DAC",
                            ace.mask
                        ));
                    }
                    owner_rights |= !ace.inherit_only;
                }
                (AceKind::Allow, other) => {
                    return Err(format!("an allow entry for {}", name(other)));
                }
            }
        }
        if !owner_rights {
            return Err(
                "no OWNER RIGHTS entry: the owner, as which a sandboxed workload runs, keeps its \
                 implicit right to rewrite the DACL"
                    .to_string(),
            );
        }
        Ok(())
    }
}

/// Create `dir` (and its parents) with `dir` itself owner-only, or, when it
/// exists, check it: an existing looser directory is refused, not tightened.
pub fn create_dir(dir: &Path) -> io::Result<()> {
    if dir.is_dir() {
        return check_dir(dir);
    }
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    platform::create_dir(dir)?;
    check_dir(dir)
}

/// Check that `dir` is owner-only.
pub fn check_dir(dir: &Path) -> io::Result<()> {
    platform::check_dir(dir)
}

/// Create `path` as a new owner-only file for writing; one that exists is
/// `AlreadyExists`.
pub fn create_new(path: &Path) -> io::Result<File> {
    let file = platform::create_new(path)?;
    if let Err(error) = platform::check_file(&file, path) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(error);
    }
    Ok(file)
}

/// Open `path` for reading, refusing it unless the opened file is
/// owner-only. The check is on the open handle, so the file checked is the
/// file read.
pub fn open(path: &Path) -> io::Result<File> {
    let file = File::open(path)?;
    platform::check_file(&file, path)?;
    Ok(file)
}

#[cfg(unix)]
mod platform {
    use std::fs::File;
    use std::io;
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
    use std::path::Path;

    use super::{Kind, looser, unix_mode};

    fn me() -> u32 {
        // SAFETY: geteuid has no preconditions and cannot fail.
        unsafe { libc::geteuid() }
    }

    fn judge(meta: &std::fs::Metadata, path: &Path, kind: Kind) -> io::Result<()> {
        unix_mode::verdict(meta.mode(), meta.uid(), me(), kind).map_err(|why| looser(path, why))
    }

    pub(super) fn create_dir(dir: &Path) -> io::Result<()> {
        std::fs::DirBuilder::new().mode(0o700).create(dir)
    }

    pub(super) fn check_dir(dir: &Path) -> io::Result<()> {
        let meta = std::fs::metadata(dir)?;
        if !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("{} is not a directory", dir.display()),
            ));
        }
        judge(&meta, dir, Kind::Directory)
    }

    pub(super) fn create_new(path: &Path) -> io::Result<File> {
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
    }

    pub(super) fn check_file(file: &File, path: &Path) -> io::Result<()> {
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not a regular file", path.display()),
            ));
        }
        judge(&meta, path, Kind::File)
    }
}

#[cfg(windows)]
mod platform {
    //! The DACL rule through the Win32 security API.

    use std::ffi::c_void;
    use std::fs::File;
    use std::io;
    use std::os::windows::ffi::OsStrExt as _;
    use std::os::windows::io::AsRawHandle as _;
    use std::path::Path;

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_SUCCESS, HANDLE, HLOCAL, LocalFree, WIN32_ERROR,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, GetNamedSecurityInfoW, GetSecurityInfo, SE_FILE_OBJECT,
        SetNamedSecurityInfoW,
    };
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACE_FLAGS, ACE_HEADER, ACL, ACL_REVISION, ACL_SIZE_INFORMATION,
        AclSizeInformation, AddAccessAllowedAceEx, AddAccessDeniedAceEx, CONTAINER_INHERIT_ACE,
        CreateWellKnownSid, DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation,
        GetLengthSid, GetSecurityDescriptorControl, GetTokenInformation, INHERIT_ONLY_ACE,
        INHERITED_ACE, InitializeAcl, IsWellKnownSid, OBJECT_INHERIT_ACE,
        OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
        PSID, SE_DACL_PROTECTED, SECURITY_MAX_SID_SIZE, TOKEN_QUERY, TOKEN_USER, TokenUser,
        WinCreatorOwnerRightsSid, WinLocalSystemSid,
    };
    use windows_sys::Win32::System::SystemServices::{
        ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE, ACCESS_DENIED_CALLBACK_ACE_TYPE,
        ACCESS_DENIED_CALLBACK_OBJECT_ACE_TYPE, ACCESS_DENIED_OBJECT_ACE_TYPE,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    use super::dacl::{self, Ace, AceKind, Dacl, OWNER_RIGHTS_MASK, Trustee};
    use super::looser;

    fn win32(code: WIN32_ERROR) -> io::Result<()> {
        if code == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(code as i32))
        }
    }

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    /// The process's user SID, copied out of its token.
    struct UserSid(Vec<u8>);

    impl UserSid {
        fn current() -> io::Result<Self> {
            let mut token: HANDLE = std::ptr::null_mut();
            // SAFETY: GetCurrentProcess is a pseudo-handle; `token` is an out
            // parameter, closed below.
            if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let result = (|| {
                let mut needed = 0u32;
                // SAFETY: a size query with no buffer.
                unsafe {
                    GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed)
                };
                let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
                // SAFETY: `buffer` holds `needed` bytes, 8-aligned for TOKEN_USER.
                if unsafe {
                    GetTokenInformation(
                        token,
                        TokenUser,
                        buffer.as_mut_ptr().cast(),
                        needed,
                        &mut needed,
                    )
                } == 0
                {
                    return Err(io::Error::last_os_error());
                }
                // SAFETY: the buffer now holds a TOKEN_USER whose SID points
                // into the same buffer.
                let sid = unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid };
                // SAFETY: a valid SID from the token.
                let len = unsafe { GetLengthSid(sid) } as usize;
                // SAFETY: `len` bytes of that SID.
                let bytes = unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), len) };
                Ok(Self(bytes.to_vec()))
            })();
            // SAFETY: closing the token opened above.
            unsafe { CloseHandle(token) };
            result
        }

        fn psid(&self) -> PSID {
            self.0.as_ptr() as PSID
        }
    }

    /// The SIDs an owner-only DACL names: the process's user, the sandbox
    /// SID every Windows sandbox token restricts to (the sandbox launch's
    /// own source, `ah_domain_types::windows_state_hiding::hidden_sid`),
    /// and `OWNER RIGHTS`.
    struct Sids {
        user: UserSid,
        sandbox: Vec<u8>,
        owner_rights: Vec<u8>,
    }

    impl Sids {
        fn current() -> io::Result<Self> {
            let mut owner_rights = vec![0u8; SECURITY_MAX_SID_SIZE as usize];
            let mut len = SECURITY_MAX_SID_SIZE;
            // SAFETY: `owner_rights` holds SECURITY_MAX_SID_SIZE bytes.
            if unsafe {
                CreateWellKnownSid(
                    WinCreatorOwnerRightsSid,
                    std::ptr::null_mut(),
                    owner_rights.as_mut_ptr().cast(),
                    &mut len,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            owner_rights.truncate(len as usize);
            Ok(Self {
                user: UserSid::current()?,
                sandbox: ah_domain_types::windows_state_hiding::hidden_sid(),
                owner_rights,
            })
        }
    }

    fn psid(sid: &[u8]) -> PSID {
        sid.as_ptr() as PSID
    }

    /// The owner-only DACL, in this order: the sandbox SID denied all
    /// access, the user allowed all access, and `OWNER RIGHTS` allowed
    /// `READ_CONTROL | WRITE_DAC` (which takes away the owner's implicit
    /// rights, the owner being as whom a sandboxed workload runs). Each entry
    /// carries `flags`.
    fn owner_only_acl(sids: &Sids, flags: ACE_FLAGS) -> io::Result<Vec<u64>> {
        let entry = std::mem::size_of::<ACCESS_ALLOWED_ACE>() - std::mem::size_of::<u32>();
        let size = std::mem::size_of::<ACL>()
            + 3 * entry
            + sids.sandbox.len()
            + sids.user.0.len()
            + sids.owner_rights.len();
        let size = ((size + 3) & !3) as u32;
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        let acl = buffer.as_mut_ptr().cast::<ACL>();
        // SAFETY: `buffer` holds `size` bytes, DWORD-aligned.
        if unsafe { InitializeAcl(acl, size, ACL_REVISION) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the ACL was sized for exactly these three entries; the
        // SIDs are valid.
        let added = unsafe {
            AddAccessDeniedAceEx(
                acl,
                ACL_REVISION,
                flags,
                dacl::FILE_ALL_ACCESS,
                psid(&sids.sandbox),
            ) != 0
                && AddAccessAllowedAceEx(
                    acl,
                    ACL_REVISION,
                    flags,
                    dacl::FILE_ALL_ACCESS,
                    sids.user.psid(),
                ) != 0
                && AddAccessAllowedAceEx(
                    acl,
                    ACL_REVISION,
                    flags,
                    OWNER_RIGHTS_MASK,
                    psid(&sids.owner_rights),
                ) != 0
        };
        if !added {
            return Err(io::Error::last_os_error());
        }
        Ok(buffer)
    }

    /// Set `path`'s owner to the user and its DACL to the protected
    /// owner-only one.
    fn protect(path: &Path, sids: &Sids, flags: ACE_FLAGS) -> io::Result<()> {
        let acl = owner_only_acl(sids, flags)?;
        let name = wide(path);
        // SAFETY: a NUL-terminated path, a valid SID and ACL; nothing is kept.
        win32(unsafe {
            SetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION
                    | DACL_SECURITY_INFORMATION
                    | PROTECTED_DACL_SECURITY_INFORMATION,
                sids.user.psid(),
                std::ptr::null_mut(),
                acl.as_ptr().cast(),
                std::ptr::null(),
            )
        })
    }

    /// A security descriptor the system allocated, freed on drop.
    struct Descriptor(PSECURITY_DESCRIPTOR);

    impl Drop for Descriptor {
        fn drop(&mut self) {
            // SAFETY: allocated by Get*SecurityInfo with LocalAlloc.
            unsafe { LocalFree(self.0 as HLOCAL) };
        }
    }

    fn sid_string(sid: PSID) -> String {
        let mut text = std::ptr::null_mut();
        // SAFETY: a valid SID; `text` is LocalAlloc'd and freed below.
        if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
            return "an unreadable SID".to_string();
        }
        // SAFETY: a NUL-terminated wide string from the call above.
        let len = (0..).take_while(|&i| unsafe { *text.add(i) } != 0).count();
        // SAFETY: `len` UTF-16 units.
        let string = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
        // SAFETY: freeing the string allocated above.
        unsafe { LocalFree(text as HLOCAL) };
        string
    }

    fn trustee(sid: PSID, sids: &Sids) -> Trustee {
        if sid.is_null() {
            return Trustee::Other("no SID".to_string());
        }
        // SAFETY: all are valid SIDs.
        if unsafe { EqualSid(sid, sids.user.psid()) } != 0 {
            Trustee::User
        } else if unsafe { EqualSid(sid, psid(&sids.sandbox)) } != 0 {
            Trustee::Sandbox
        } else if unsafe { IsWellKnownSid(sid, WinLocalSystemSid) } != 0 {
            Trustee::System
        } else if unsafe { IsWellKnownSid(sid, WinCreatorOwnerRightsSid) } != 0 {
            Trustee::OwnerRights
        } else {
            Trustee::Other(sid_string(sid))
        }
    }

    /// What `descriptor`'s owner and DACL say, for [`dacl::verdict`].
    fn facts(descriptor: &Descriptor, owner: PSID, acl: *mut ACL, sids: &Sids) -> io::Result<Dacl> {
        let mut control = 0u16;
        let mut revision = 0u32;
        // SAFETY: a valid descriptor from Get*SecurityInfo.
        if unsafe { GetSecurityDescriptorControl(descriptor.0, &mut control, &mut revision) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut aces = Vec::new();
        if !acl.is_null() {
            let mut info = ACL_SIZE_INFORMATION {
                AceCount: 0,
                AclBytesInUse: 0,
                AclBytesFree: 0,
            };
            // SAFETY: a valid ACL; `info` is the size class's struct.
            if unsafe {
                GetAclInformation(
                    acl,
                    (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
                    std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                    AclSizeInformation,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            for index in 0..info.AceCount {
                let mut entry: *mut c_void = std::ptr::null_mut();
                // SAFETY: `index` is below the ACL's entry count.
                if unsafe { GetAce(acl, index, &mut entry) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                // SAFETY: every entry starts with an ACE_HEADER.
                let header = unsafe { *entry.cast::<ACE_HEADER>() };
                let kind = match u32::from(header.AceType) {
                    ACCESS_ALLOWED_ACE_TYPE => AceKind::Allow,
                    ACCESS_DENIED_ACE_TYPE
                    | ACCESS_DENIED_OBJECT_ACE_TYPE
                    | ACCESS_DENIED_CALLBACK_ACE_TYPE
                    | ACCESS_DENIED_CALLBACK_OBJECT_ACE_TYPE => AceKind::Deny,
                    other => AceKind::Other(other as u8),
                };
                let simple = matches!(
                    u32::from(header.AceType),
                    ACCESS_ALLOWED_ACE_TYPE | ACCESS_DENIED_ACE_TYPE
                );
                let (who, mask) = if simple {
                    // SAFETY: ACCESS_ALLOWED_ACE and ACCESS_DENIED_ACE share
                    // one layout: the header, the mask, then the SID.
                    let ace = entry.cast::<ACCESS_ALLOWED_ACE>();
                    let sid = unsafe { std::ptr::addr_of_mut!((*ace).SidStart) };
                    (trustee(sid.cast(), sids), unsafe { (*ace).Mask })
                } else {
                    (
                        Trustee::Other(format!("an entry of type {}", header.AceType)),
                        0,
                    )
                };
                let flags = u32::from(header.AceFlags);
                aces.push(Ace {
                    kind,
                    inherited: flags & INHERITED_ACE != 0,
                    inherit_only: flags & INHERIT_ONLY_ACE != 0,
                    mask,
                    trustee: who,
                });
            }
        }
        Ok(Dacl {
            present: !acl.is_null(),
            protected: control & SE_DACL_PROTECTED != 0,
            owner: trustee(owner, sids),
            aces,
        })
    }

    fn judge(
        result: WIN32_ERROR,
        descriptor: PSECURITY_DESCRIPTOR,
        owner: PSID,
        acl: *mut ACL,
        path: &Path,
    ) -> io::Result<()> {
        win32(result)?;
        let descriptor = Descriptor(descriptor);
        let sids = Sids::current()?;
        let facts = facts(&descriptor, owner, acl, &sids)?;
        dacl::verdict(&facts).map_err(|why| looser(path, why))
    }

    pub(super) fn create_dir(dir: &Path) -> io::Result<()> {
        std::fs::create_dir(dir)?;
        let sids = Sids::current()?;
        protect(dir, &sids, OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE)
    }

    pub(super) fn check_dir(dir: &Path) -> io::Result<()> {
        if !std::fs::metadata(dir)?.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("{} is not a directory", dir.display()),
            ));
        }
        let name = wide(dir);
        let (mut owner, mut acl, mut descriptor) = (
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        // SAFETY: a NUL-terminated path; the out parameters point into
        // `descriptor`, which `judge` frees.
        let result = unsafe {
            GetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                std::ptr::null_mut(),
                &mut acl,
                std::ptr::null_mut(),
                &mut descriptor,
            )
        };
        judge(result, descriptor, owner, acl, dir)
    }

    pub(super) fn create_new(path: &Path) -> io::Result<File> {
        // Created inside an owner-only directory, the file inherits its
        // entries from its first byte; it then gets its own protected DACL.
        let file = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
        let sids = Sids::current()?;
        if let Err(error) = protect(path, &sids, 0) {
            drop(file);
            let _ = std::fs::remove_file(path);
            return Err(error);
        }
        Ok(file)
    }

    pub(super) fn check_file(file: &File, path: &Path) -> io::Result<()> {
        let (mut owner, mut acl, mut descriptor) = (
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        // SAFETY: an open file handle; the out parameters point into
        // `descriptor`, which `judge` frees.
        let result = unsafe {
            GetSecurityInfo(
                file.as_raw_handle() as HANDLE,
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                std::ptr::null_mut(),
                &mut acl,
                std::ptr::null_mut(),
                &mut descriptor,
            )
        };
        judge(result, descriptor, owner, acl, path)
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    use std::fs::File;
    use std::io;
    use std::path::Path;

    fn unsupported(path: &Path) -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "{}: this platform has no owner-only file check, so it keeps no key files",
                path.display()
            ),
        )
    }

    pub(super) fn create_dir(dir: &Path) -> io::Result<()> {
        Err(unsupported(dir))
    }
    pub(super) fn check_dir(dir: &Path) -> io::Result<()> {
        Err(unsupported(dir))
    }
    pub(super) fn create_new(path: &Path) -> io::Result<File> {
        Err(unsupported(path))
    }
    pub(super) fn check_file(_file: &File, path: &Path) -> io::Result<()> {
        Err(unsupported(path))
    }
}

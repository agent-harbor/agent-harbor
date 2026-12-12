// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The private-directory policy, written against [`AclPlatform`] so that
//! its unit tests run on every platform (`tests.rs`, against an in-memory
//! model of Windows security) and Windows runs it for real
//! ([`super::windows::WindowsAcl`]).
//!
//! Compiled on Windows and in tests only: elsewhere
//! [`super::ensure_private_dir_all`] is `create_dir_all`, so nothing would
//! call it.

use super::PrivateDirOutcome;
use std::io;
use std::path::Path;

/// `SYSTEM`.
pub(crate) const SYSTEM_SID: &str = "S-1-5-18";
/// `BUILTIN\Administrators`.
pub(crate) const ADMINISTRATORS_SID: &str = "S-1-5-32-544";
/// `FILE_ALL_ACCESS` (`FullControl`; SDDL `FA`).
pub(crate) const FILE_ALL_ACCESS: u32 = 0x001F_01FF;
/// `OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE` (SDDL `OICI`).
pub(crate) const INHERIT_TO_CHILDREN: u8 = 0x03;
/// `ACCESS_ALLOWED_ACE_TYPE`.
pub(crate) const ACCESS_ALLOWED: u8 = 0;
/// `ACCESS_DENIED_ACE_TYPE`.
pub(crate) const ACCESS_DENIED: u8 = 1;

/// Whether `s` is a SID in its string form (`S-1-` and dash-separated
/// decimal numbers), so that putting it into SDDL cannot change what the
/// SDDL says.
pub(crate) fn is_sid(s: &str) -> bool {
    s.strip_prefix("S-1-").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .split('-')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// The principals the private DACL grants, each once, in this order: the
/// user, `SYSTEM` and Administrators.
///
/// A process running as `SYSTEM` is both the user and `SYSTEM`; a
/// service-hosted Agent Harbor runs as LocalSystem
/// (`ah_core::session_identity`). It gets a single entry. Two identical
/// entries would make a DACL that [`check_private_dacl`] calls wider than
/// private: every directory would be "tightened" to that same DACL and
/// then refused because the change did not take effect.
pub(crate) fn private_principals(user_sid: &str) -> Vec<&str> {
    let mut principals = vec![user_sid];
    for sid in [SYSTEM_SID, ADMINISTRATORS_SID] {
        if !principals.contains(&sid) {
            principals.push(sid);
        }
    }
    principals
}

/// The private DACL as SDDL: protected (`P`), and one `FullControl` entry,
/// inherited by files and subdirectories (`OICI`), for each of
/// [`private_principals`]: the user, `SYSTEM` and Administrators.
pub(crate) fn private_dacl_sddl(user_sid: &str) -> io::Result<String> {
    if !is_sid(user_sid) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{user_sid:?} is not a SID"),
        ));
    }
    let entries: String = private_principals(user_sid)
        .into_iter()
        .map(|sid| format!("(A;OICI;FA;;;{sid})"))
        .collect();
    Ok(format!("D:P{entries}"))
}

/// The security descriptor a private directory is created with: owned by
/// the user, with [`private_dacl_sddl`]. The same string
/// `ah-windows-updater`'s `acl::private_dir_sddl` creates its private
/// directory from.
pub(crate) fn private_dir_sddl(user_sid: &str) -> io::Result<String> {
    Ok(format!("O:{user_sid}{}", private_dacl_sddl(user_sid)?))
}

/// One ACE of a DACL, as Windows reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AceFacts {
    pub(crate) ace_type: u8,
    pub(crate) flags: u8,
    pub(crate) mask: u32,
    /// The trustee, as a string SID; empty for an ACE type whose trustee is
    /// not read.
    pub(crate) sid: String,
}

/// A directory's owner and DACL, as Windows reports them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SecurityFacts {
    pub(crate) owner_sid: String,
    /// `SE_DACL_PROTECTED` is set.
    pub(crate) dacl_protected: bool,
    /// `None` for a NULL DACL, which grants everyone full access.
    pub(crate) aces: Option<Vec<AceFacts>>,
}

/// Check a DACL against the private one; `Err` says how it is wider. The
/// owner is judged separately, by [`judge`].
///
/// The same check `ah-windows-updater`'s `acl::verify_private_acl` makes of
/// its private directory's DACL.
pub(crate) fn check_private_dacl(
    user_sid: &str,
    dacl_protected: bool,
    aces: Option<&[AceFacts]>,
) -> Result<(), String> {
    let Some(aces) = aces else {
        return Err("has a NULL DACL, which grants everyone full access".to_string());
    };
    if !dacl_protected {
        return Err("inherits entries from its parent (its DACL is not protected)".to_string());
    }
    let expected = private_principals(user_sid);
    let mut seen: Vec<&str> = Vec::new();
    for ace in aces {
        if ace.ace_type != ACCESS_ALLOWED
            || ace.flags != INHERIT_TO_CHILDREN
            || ace.mask != FILE_ALL_ACCESS
            || !expected.contains(&ace.sid.as_str())
            || seen.contains(&ace.sid.as_str())
        {
            return Err(format!(
                "has an entry the private ACL does not have (type {}, flags {:#x}, rights {:#x}, {})",
                ace.ace_type,
                ace.flags,
                ace.mask,
                if ace.sid.is_empty() { "?" } else { &ace.sid }
            ));
        }
        seen.push(&ace.sid);
    }
    if seen.len() != expected.len() {
        return Err(
            "does not grant full control to each of the user, SYSTEM and Administrators"
                .to_string(),
        );
    }
    Ok(())
}

/// What to do with a directory that is already there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Judgement {
    /// Private: use it as it is.
    Private,
    /// Wider than private, and owned by the user or Administrators: replace
    /// its DACL. Carries how it is wider.
    Tighten(String),
    /// Owned by another account, which can rewrite its DACL at any time:
    /// refuse it, whatever the DACL says now.
    ForeignOwner,
}

/// Judge an existing directory's security for `user_sid`.
pub(crate) fn judge(facts: &SecurityFacts, user_sid: &str) -> Judgement {
    if facts.owner_sid != user_sid && facts.owner_sid != ADMINISTRATORS_SID {
        return Judgement::ForeignOwner;
    }
    match check_private_dacl(user_sid, facts.dacl_protected, facts.aces.as_deref()) {
        Ok(()) => Judgement::Private,
        Err(why) => Judgement::Tighten(why),
    }
}

/// Check that a DACL lets nobody but [`private_principals`] in: every allow
/// entry names one of them, whether it is inherited or not and whether it
/// applies to the directory itself or only to what is created inside it.
/// Deny entries only take access away, so they pass. `Err` says who else
/// is let in.
///
/// Laxer than [`check_private_dacl`] in two ways that do not let anyone
/// else in: the DACL need not be protected, and need not grant each
/// principal full control. A directory created inside a private one
/// inherits exactly the private entries, unprotected, and nobody else can
/// have written to it.
pub(crate) fn check_grants_only_private_principals(
    user_sid: &str,
    aces: Option<&[AceFacts]>,
) -> Result<(), String> {
    let Some(aces) = aces else {
        return Err("has a NULL DACL, which grants everyone full access".to_string());
    };
    let principals = private_principals(user_sid);
    for ace in aces {
        match ace.ace_type {
            ACCESS_DENIED => {}
            ACCESS_ALLOWED if principals.contains(&ace.sid.as_str()) => {}
            ACCESS_ALLOWED => {
                return Err(format!(
                    "grants rights {:#x} to {}, which is none of the current user, SYSTEM \
                     and Administrators",
                    ace.mask, ace.sid
                ));
            }
            // An object, callback or other entry whose trustee is not
            // read: it could let anyone in.
            other => {
                return Err(format!(
                    "has an entry of type {other}, whose trustee this check does not read"
                ));
            }
        }
    }
    Ok(())
}

/// What is at a path, seen without following a final link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ObjectKind {
    Directory,
    /// A symbolic link, junction or any other reparse point.
    Link,
    /// A file, or anything else that is not a directory.
    Other,
}

/// The operations the policy is written against: the Windows security API
/// ([`windows::WindowsAcl`]), or the in-memory model the unit tests use.
pub(crate) trait AclPlatform {
    /// What is at a path, held open: its security is read and replaced
    /// through it, so the object checked is the object changed.
    type Object;

    /// The SID of the user this process runs as.
    fn user_sid(&self) -> io::Result<String>;

    /// Create the directory `path`, whose parent exists, with the security
    /// descriptor `sddl` applied by the same call. `AlreadyExists` when
    /// something is already there, `NotFound` when the parent is missing.
    fn create_dir_with_sddl(&self, path: &Path, sddl: &str) -> io::Result<()>;

    /// Open what is at `path` without following a final link.
    fn open_no_follow(&self, path: &Path) -> io::Result<Self::Object>;

    /// What `object` is.
    fn kind(&self, object: &Self::Object) -> io::Result<ObjectKind>;

    /// `object`'s owner and DACL.
    fn security(&self, object: &Self::Object) -> io::Result<SecurityFacts>;

    /// Replace `object`'s DACL with the one in `dacl_sddl`, protected.
    /// Nothing else changes, and existing children are not rewritten.
    fn set_dacl(&self, object: &Self::Object, dacl_sddl: &str) -> io::Result<()>;
}

/// [`ensure_private_dir_all`] against any [`AclPlatform`]. Returns the
/// outcome and the open directory.
pub(crate) fn ensure_private_dir_with<P: AclPlatform>(
    platform: &P,
    path: &Path,
) -> io::Result<(PrivateDirOutcome, P::Object)> {
    let (user, created, object) = create_and_open(platform, path)?;
    let facts = platform
        .security(&object)
        .map_err(|e| with_path(e, "could not read the owner and ACL of", path))?;
    match judge(&facts, &user) {
        Judgement::Private => {
            let outcome = if created {
                PrivateDirOutcome::Created
            } else {
                PrivateDirOutcome::AlreadyPrivate
            };
            Ok((outcome, object))
        }
        Judgement::ForeignOwner => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            foreign_owner_refusal(path, &facts.owner_sid, &user),
        )),
        Judgement::Tighten(why) => {
            platform.set_dacl(&object, &private_dacl_sddl(&user)?).map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!(
                        "could not restrict {} to the current user, SYSTEM and Administrators \
                         (it {why}): {e}",
                        path.display()
                    ),
                )
            })?;
            let after = platform
                .security(&object)
                .map_err(|e| with_path(e, "could not read back the ACL of", path))?;
            match judge(&after, &user) {
                Judgement::Private => Ok((PrivateDirOutcome::Tightened, object)),
                Judgement::Tighten(still) => Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "restricting {} to the current user, SYSTEM and Administrators did not \
                         take effect: it still {still}",
                        path.display()
                    ),
                )),
                Judgement::ForeignOwner => Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "refusing to use {}: its owner changed to {} while it was being restricted",
                        path.display(),
                        after.owner_sid
                    ),
                )),
            }
        }
    }
}

/// [`super::ensure_trusted_dir`] against any [`AclPlatform`]. Returns the
/// outcome and the open directory.
///
/// Unlike [`ensure_private_dir_with`], an existing directory that is not
/// trusted is refused, never tightened: its DACL may have let another
/// account in before, and tightening it would protect whatever that account
/// put inside.
pub(crate) fn ensure_trusted_dir_with<P: AclPlatform>(
    platform: &P,
    path: &Path,
) -> io::Result<(PrivateDirOutcome, P::Object)> {
    let (user, created, object) = create_and_open(platform, path)?;
    let facts = platform
        .security(&object)
        .map_err(|e| with_path(e, "could not read the owner and ACL of", path))?;
    let untrusted = if facts.owner_sid == EVERYONE_SID {
        Some(format!(
            "is owned by Everyone ({EVERYONE_SID}), which is what Windows reports on a volume \
             without access control, such as FAT or exFAT"
        ))
    } else if facts.owner_sid != user && facts.owner_sid != ADMINISTRATORS_SID {
        Some(format!(
            "is owned by {}, not by the current user ({user}) or BUILTIN\\Administrators \
             ({ADMINISTRATORS_SID})",
            facts.owner_sid
        ))
    } else {
        check_grants_only_private_principals(&user, facts.aces.as_deref()).err()
    };
    if let Some(why) = untrusted {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "refusing to use {}: it {why}, so another account may have planted or replaced \
                 what is inside it (a directory created before its parent was made private to \
                 the current user inherited the parent's wider ACL); its contents cannot be \
                 trusted, so delete it and retry, and it is created again, private",
                path.display()
            ),
        ));
    }
    let outcome = if created {
        PrivateDirOutcome::Created
    } else {
        PrivateDirOutcome::AlreadyPrivate
    };
    Ok((outcome, object))
}

/// The steps both policies start with: refuse a volume root, create `path`
/// (and any missing parent) private when it is missing, and open what is
/// there without following a final link, refusing anything but a
/// directory. Returns the user's SID, whether `path` was created, and the
/// open directory.
fn create_and_open<P: AclPlatform>(
    platform: &P,
    path: &Path,
) -> io::Result<(String, bool, P::Object)> {
    if path.parent().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "refusing to restrict {} to the current user: it is a volume or filesystem root",
                path.display()
            ),
        ));
    }
    let user = platform.user_sid()?;
    let created = create_private(platform, path, &private_dir_sddl(&user)?)
        .map_err(|e| with_path(e, "could not create", path))?;

    // Checked even when it was just created: the name could have been
    // replaced in between, and a platform could have ignored the
    // descriptor. Only the open object counts from here on.
    let object = platform
        .open_no_follow(path)
        .map_err(|e| with_path(e, "could not open", path))?;
    match platform
        .kind(&object)
        .map_err(|e| with_path(e, "could not read the attributes of", path))?
    {
        ObjectKind::Directory => Ok((user, created, object)),
        ObjectKind::Link => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "refusing to use {}: it is a symbolic link, junction or other reparse point, \
                 not a directory",
                path.display()
            ),
        )),
        ObjectKind::Other => Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            format!("{} exists and is not a directory", path.display()),
        )),
    }
}

/// `Everyone`: the owner Windows reports for everything on a volume that
/// keeps no access control, such as FAT or exFAT.
const EVERYONE_SID: &str = "S-1-1-0";

/// Why a directory owned by `owner` is refused, naming `path` and saying
/// what to do about it.
fn foreign_owner_refusal(path: &Path, owner: &str, user: &str) -> String {
    if owner == EVERYONE_SID {
        // There is no owner to change: the volume cannot keep a DACL at
        // all, so every account can write there whatever this code does.
        return format!(
            "refusing to use {}: it is owned by Everyone ({EVERYONE_SID}), which is what \
             Windows reports on a volume without access control, such as FAT or exFAT; any \
             account can plant or replace what is inside it there, so put it on an NTFS or \
             ReFS volume",
            path.display()
        );
    }
    format!(
        "refusing to use {}: it is owned by {owner}, not by the current user ({user}) or \
         BUILTIN\\Administrators ({ADMINISTRATORS_SID}), and its owner can give any account \
         the right to plant or replace what is inside it; remove the directory, or make the \
         current user its owner, and retry",
        path.display()
    )
}

/// Create `path`, and every missing parent, each with `sddl`. `true` when
/// `path` itself was created by this call.
fn create_private<P: AclPlatform>(platform: &P, path: &Path, sddl: &str) -> io::Result<bool> {
    match platform.create_dir_with_sddl(path, sddl) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
                return Err(e);
            };
            create_private(platform, parent, sddl)?;
            match platform.create_dir_with_sddl(path, sddl) {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
                Err(e) => Err(e),
            }
        }
        Err(e) => Err(e),
    }
}

/// `e`, with what was being done to which path in front of it.
fn with_path(e: io::Error, doing: &str, path: &Path) -> io::Error {
    io::Error::new(e.kind(), format!("{doing} {}: {e}", path.display()))
}

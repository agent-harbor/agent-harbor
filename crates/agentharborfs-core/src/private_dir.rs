// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Directories that only the current user — plus `SYSTEM` and
//! `BUILTIN\Administrators` — may use (Windows).
//!
//! # Why this exists (#639)
//!
//! On a clone-capable workspace volume the AgentHarborFS backstore base is
//! `<volume>\AgentHarbor\agentharborfs-backstores`
//! ([`crate::config::backstore_placement_for_workspace`]), and the interpose
//! sandbox keeps its session backstores in that base's
//! [`INTERPOSE_SESSIONS_DIR`](crate::session_backstore::INTERPOSE_SESSIONS_DIR)
//! child. Both used to be created with a plain `create_dir_all`, so they
//! inherited the volume root's ACL — and the default ACL of an NTFS or ReFS
//! volume root hands **Authenticated Users: Modify** to everything created
//! below it. Any local account could then plant or replace session
//! backstores, their `.lease` files and the content blobs inside them: the
//! files a victim's overlay serves to its build as the workspace's own.
//!
//! `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 10.1 scopes a
//! session's temp roots to the user and forbids granting `Authenticated
//! Users` broader access than necessary; § 10.3 places the base. This module
//! is the enforcement point for both directories, used by
//! `compute_backstore_placement` (the per-volume base) and by
//! [`crate::session_backstore::SessionBackstore::create_in`] (the directory
//! every session backstore and lease is created in).
//!
//! # What "private" means
//!
//! The ACL `ah-windows-updater`'s private directory (`acl::private_dir_sddl`)
//! and `install/install.ps1`'s `Set-AhOwnerOnlyAcl` use:
//!
//! - a **protected** DACL (`SE_DACL_PROTECTED`): nothing is inherited from
//!   the parent, neither now nor after a later change of the parent's ACL;
//! - exactly one `FullControl` allow entry for each of the current user,
//!   `SYSTEM` (`S-1-5-18`) and `BUILTIN\Administrators` (`S-1-5-32-544`),
//!   inherited by files and subdirectories (`OICI`) and not itself
//!   inherited — and no other entry;
//! - an owner that is the current user or Administrators. An owner can
//!   always rewrite the DACL, so a directory owned by anyone else is not
//!   private whatever its DACL says. Administrators are accepted because an
//!   elevated process's default owner is the Administrators group, so a
//!   base an elevated `ah` created is owned by it.
//!
//! Children created inside a private directory (session backstores, their
//! leases, every blob) inherit the three entries and nothing else.
//!
//! # The decision
//!
//! [`ensure_private_dir_all`] looks at what is at the path, without following
//! a final link:
//!
//! | At the path | Result |
//! | --- | --- |
//! | nothing | created with the private security descriptor **by the same call** (`CreateDirectoryW` with `SECURITY_ATTRIBUTES`), so it never carries the parent's ACL, not even for an instant; missing parents are created the same way |
//! | a private directory | used as it is |
//! | a directory with a wider ACL, owned by the current user or by Administrators | its DACL is replaced by the private one, then read back and checked |
//! | a directory owned by any other account | refused, with an error naming the path and the owner; nothing is changed |
//! | a symbolic link, junction or other reparse point, or a file | refused |
//! | a volume root | refused: a volume's root ACL is never rewritten |
//!
//! The directory is examined, and tightened, through **one handle**, opened
//! with traverse access and without `FILE_SHARE_DELETE`. Without the
//! traverse access Windows would not record the share mode at all. The
//! object checked is the object changed,
//! and while the returned [`PrivateDir`] lives nobody can rename or delete
//! the directory — and so swap another one in under its name — between the
//! check and the caller's use of it.
//!
//! Tightening rewrites the directory's own DACL only
//! (`SetKernelObjectSecurity`). It deliberately does not use
//! `SetSecurityInfo`, which also walks every existing child to re-apply
//! inheritance: in a directory other accounts could write to, such a child
//! may be a hard link to a file elsewhere, and the walk would rewrite that
//! file's ACL. Children that predate the tightening keep the ACL they were
//! created with. Session backstores are never reused: each session creates
//! its own, and stale ones are removed by the next sweep
//! (`session_backstore::sweep_backstore_base`). The children that *are*
//! reused — a workspace's persistent store root, `<base>\<leaf>-<hash>`,
//! which the WinFsp host's `--backstore persistent` opens again on every
//! start — go through [`ensure_trusted_dir`] instead.
//!
//! # Trusted directories: refused, never tightened
//!
//! [`ensure_trusted_dir`] is for a directory whose **contents** are reused.
//! A missing one is created private, as above. An existing one is used only
//! if nobody but the user, `SYSTEM` and Administrators can have written to
//! it: owned by the user or Administrators, and every allow entry of its
//! DACL — inherited or not — naming one of the three. That is exactly what
//! a directory created inside a private one carries. Anything else is
//! refused, with an error naming the path and telling the user to delete
//! it: tightening it would protect whatever another account may already
//! have put inside. `crate::config::ensure_backstore_root_trusted` applies
//! it to every HostFs and persistent store root a core opens directly in
//! its workspace's backstore base (#639).
//!
//! # Other platforms
//!
//! Nothing is enforced: [`ensure_private_dir_all`] is `create_dir_all` and
//! reports [`PrivateDirOutcome::NotEnforced`]. The base there is the user's
//! own cache directory (`$XDG_CACHE_HOME`, `~/.cache`, `~/Library/Caches`);
//! the `/tmp` fallback used when neither `$XDG_CACHE_HOME` nor `$HOME` is set
//! is not covered.
//!
//! References:
//! - Security descriptor string format:
//!   <https://learn.microsoft.com/windows/win32/secauthz/security-descriptor-string-format>
//! - `CreateDirectoryW` with a security descriptor:
//!   <https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-createdirectoryw>
//! - `SetKernelObjectSecurity`:
//!   <https://learn.microsoft.com/windows/win32/api/securitybaseapi/nf-securitybaseapi-setkernelobjectsecurity>
//! - `SetSecurityInfo` propagates inheritable ACEs to existing children:
//!   <https://learn.microsoft.com/windows/win32/api/aclapi/nf-aclapi-setsecurityinfo>

use std::io;
use std::path::{Path, PathBuf};

/// What [`ensure_private_dir_all`] found at the path and did about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivateDirOutcome {
    /// Nothing was there: the directory was created with the private ACL
    /// already in place.
    Created,
    /// A private directory was already there — or, for
    /// [`ensure_trusted_dir`], one nobody else can have written to; nothing
    /// was changed.
    AlreadyPrivate,
    /// A directory with a wider ACL, owned by the current user or by
    /// Administrators, was there: its DACL was replaced by the private one.
    Tightened,
    /// Not Windows: the directory was created with `create_dir_all`, and no
    /// ACL was checked or applied (see the module documentation).
    NotEnforced,
}

/// A directory [`ensure_private_dir_all`] has made private.
///
/// On Windows it holds the directory open, with traverse access and
/// without `FILE_SHARE_DELETE`, so the directory cannot be renamed, deleted
/// or replaced while this value lives. Keep it alive until the files that must land in the private
/// directory have been created there.
#[derive(Debug)]
pub struct PrivateDir {
    path: PathBuf,
    outcome: PrivateDirOutcome,
    /// The checked directory (Windows). Never read: holding it is the point.
    _held: Option<std::fs::File>,
}

impl PrivateDir {
    /// The directory.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// What was found at the path, and what was done about it.
    pub fn outcome(&self) -> PrivateDirOutcome {
        self.outcome
    }
}

/// Make `path` a directory that only the current user, `SYSTEM` and
/// Administrators may use, creating it — and any missing parent — with that
/// ACL in place, or tightening or refusing what is already there (see the
/// module documentation for the full decision).
///
/// Errors name the path. A refusal (another account owns the directory, or
/// it is a link) is [`io::ErrorKind::PermissionDenied`].
///
/// On platforms other than Windows this is [`std::fs::create_dir_all`].
pub fn ensure_private_dir_all(path: &Path) -> io::Result<PrivateDir> {
    #[cfg(windows)]
    {
        let checked = ensure_private_dir_with(&windows::WindowsAcl::current_user(), path)?;
        Ok(held(path, checked))
    }
    #[cfg(not(windows))]
    {
        not_enforced(path)
    }
}

/// Make sure `path` is a directory that nobody but the current user,
/// `SYSTEM` and Administrators can have written to, creating it — and any
/// missing parent — private when it is missing (see "Trusted directories"
/// in the module documentation).
///
/// For a directory whose contents are reused, such as a persistent store
/// root. Unlike [`ensure_private_dir_all`], an existing directory that is
/// owned by another account, or whose DACL lets another account in, is
/// refused — [`io::ErrorKind::PermissionDenied`], naming the path and
/// telling the user to delete it — and never tightened.
///
/// On platforms other than Windows this is [`std::fs::create_dir_all`].
pub fn ensure_trusted_dir(path: &Path) -> io::Result<PrivateDir> {
    #[cfg(windows)]
    {
        let checked = ensure_trusted_dir_with(&windows::WindowsAcl::current_user(), path)?;
        Ok(held(path, checked))
    }
    #[cfg(not(windows))]
    {
        not_enforced(path)
    }
}

/// A [`PrivateDir`] holding the directory a policy checked, after logging
/// what was done to it.
#[cfg(windows)]
fn held(path: &Path, (outcome, held): (PrivateDirOutcome, std::fs::File)) -> PrivateDir {
    match outcome {
        PrivateDirOutcome::Tightened => tracing::warn!(
            target: "agentharborfs::backstore",
            path = %path.display(),
            "restricted a directory other accounts could write to: its DACL now \
             grants only the current user, SYSTEM and Administrators"
        ),
        PrivateDirOutcome::Created => tracing::debug!(
            target: "agentharborfs::backstore",
            path = %path.display(),
            "created a directory private to the current user"
        ),
        PrivateDirOutcome::AlreadyPrivate | PrivateDirOutcome::NotEnforced => {}
    }
    PrivateDir {
        path: path.to_path_buf(),
        outcome,
        _held: Some(held),
    }
}

/// Not Windows: `create_dir_all`, and nothing checked.
#[cfg(not(windows))]
fn not_enforced(path: &Path) -> io::Result<PrivateDir> {
    std::fs::create_dir_all(path)?;
    Ok(PrivateDir {
        path: path.to_path_buf(),
        outcome: PrivateDirOutcome::NotEnforced,
        _held: None,
    })
}

// The policy, platform-neutral: on Windows it runs for real; elsewhere only
// its unit tests drive it.
#[cfg(any(windows, test))]
mod policy;
#[cfg(any(windows, test))]
pub(crate) use policy::*;

#[cfg(windows)]
pub(crate) mod windows;

#[cfg(test)]
mod tests;

#[cfg(all(test, windows))]
mod windows_tests;

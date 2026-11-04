// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which peers the Linux custodian serves: the decision, kept pure so every
//! rule is tested on constructed snapshots as well as on real processes.
//!
//! A peer is served only when all of these hold (spec § Tier 1, "Peer
//! verification by signed binary", Linux):
//!
//! 1. Yama restricts `ptrace` (`ptrace_scope` at least the policy's minimum),
//!    so no same-user process can attach to the peer after it was checked
//!    unless it is the peer's ancestor
//!    ([Yama](https://www.kernel.org/doc/html/latest/admin-guide/LSM/Yama.html)).
//! 2. All four of its uids are the user this custodian serves.
//! 3. It is not being traced (`TracerPid` 0).
//! 4. Its executable is not deleted, and is the very file (device and inode,
//!    and the kernel's path for it) of a pinned executable: a root-owned
//!    regular file under `/nix/store` whose directories up to the store are
//!    root-owned and not writable by anyone else. A copy anywhere else is
//!    another file; a symlink resolves to the file it names before `execve`
//!    runs it.
//! 5. Every executable mapping is a file under the store (no `LD_PRELOAD`
//!    library from a user-writable path, no `memfd`, no anonymous executable
//!    memory).
//!
//! Rule 5 is defence in depth, not a boundary: code injected by an ancestor
//! that attached and detached again (allowed by Yama scope 1) need not leave
//! an executable mapping behind. Tier 2 (a BPF LSM policy) is what closes it.

use std::io;
use std::path::{Path, PathBuf};

use super::process::{ExecutableMapping, ProcessSnapshot};
use super::sys;
use crate::protocol::{Refusal, RefusalCode};

/// The trusted store every pinned executable and every mapped library must be
/// in.
pub const NIX_STORE: &str = "/nix/store";

/// Pseudo-mappings the kernel gives every process.
const KERNEL_MAPPINGS: [&str; 2] = ["[vdso]", "[vsyscall]"];

/// Why a policy could not be built.
#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    /// A pinned path could not be resolved or examined.
    #[error("cannot examine pinned executable {path}: {source}")]
    Io {
        /// The path given.
        path: PathBuf,
        /// What failed.
        source: io::Error,
    },
    /// A pinned path is not a trusted store file.
    #[error("pinned executable {path} is not trusted: {reason}")]
    Untrusted {
        /// The path given.
        path: PathBuf,
        /// Why.
        reason: String,
    },
}

/// One pinned executable: the file, identified by device and inode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedExecutable {
    /// Its canonical path.
    pub path: PathBuf,
    /// Its device.
    pub dev: u64,
    /// Its inode.
    pub ino: u64,
}

/// The executables a custodian serves: known Agent Harbor builds.
#[derive(Debug, Clone, Default)]
pub struct PinnedExecutables {
    entries: Vec<PinnedExecutable>,
}

impl PinnedExecutables {
    /// Pin `paths`. Each is resolved (a symlink such as a profile's
    /// `bin/ah` is pinned as the store file it names) and must be a regular
    /// file under [`NIX_STORE`] owned by `trusted_owner_uid`, writable by no
    /// one else, in directories with the same properties up to the store.
    /// `trusted_owner_uid` is 0, except inside a user namespace where host
    /// root shows as the overflow uid.
    pub fn new(paths: &[PathBuf], trusted_owner_uid: u32) -> Result<Self, PolicyError> {
        let mut entries = Vec::new();
        for path in paths {
            let canonical = std::fs::canonicalize(path).map_err(|source| PolicyError::Io {
                path: path.clone(),
                source,
            })?;
            let untrusted = |reason: String| PolicyError::Untrusted {
                path: path.clone(),
                reason,
            };
            if !canonical.starts_with(NIX_STORE) || canonical == Path::new(NIX_STORE) {
                return Err(untrusted(format!(
                    "{} is not under {NIX_STORE}",
                    canonical.display()
                )));
            }
            let stat = sys::lstat(&canonical).map_err(|source| PolicyError::Io {
                path: path.clone(),
                source,
            })?;
            if stat.st_mode & libc::S_IFMT != libc::S_IFREG {
                return Err(untrusted("not a regular file".to_string()));
            }
            check_trusted_inode(&stat, trusted_owner_uid).map_err(untrusted)?;
            let mut dir = canonical.parent();
            while let Some(current) = dir {
                if current == Path::new(NIX_STORE) {
                    break;
                }
                let dir_stat = sys::lstat(current).map_err(|source| PolicyError::Io {
                    path: current.to_path_buf(),
                    source,
                })?;
                check_trusted_inode(&dir_stat, trusted_owner_uid)
                    .map_err(|reason| untrusted(format!("{}: {reason}", current.display())))?;
                dir = current.parent();
            }
            entries.push(PinnedExecutable {
                path: canonical,
                dev: stat.st_dev,
                ino: stat.st_ino,
            });
        }
        Ok(Self { entries })
    }

    /// The pinned executables.
    pub fn entries(&self) -> &[PinnedExecutable] {
        &self.entries
    }
}

fn check_trusted_inode(stat: &libc::stat, trusted_owner_uid: u32) -> Result<(), String> {
    if stat.st_uid != trusted_owner_uid {
        return Err(format!(
            "owned by uid {}, not the trusted owner {trusted_owner_uid}",
            stat.st_uid
        ));
    }
    if stat.st_mode & (libc::S_IWGRP | libc::S_IWOTH) != 0 {
        return Err(format!(
            "writable by group or others (mode {:o})",
            stat.st_mode & 0o7777
        ));
    }
    Ok(())
}

/// The whole peer policy.
#[derive(Debug, Clone)]
pub struct PeerPolicy {
    /// The uid whose processes are served (the custodian itself runs as
    /// another uid in production).
    pub served_uid: u32,
    /// The executables served.
    pub pinned: PinnedExecutables,
    /// Owner every pinned file must still have; see [`PinnedExecutables::new`].
    pub trusted_owner_uid: u32,
    /// The lowest Yama `ptrace_scope` under which anything is served.
    pub min_ptrace_scope: u8,
}

/// Decide whether `peer` is served, under Yama scope `ptrace_scope` (`None`
/// when Yama is not active).
pub fn decide(
    policy: &PeerPolicy,
    peer: &ProcessSnapshot,
    ptrace_scope: Option<u8>,
) -> Result<(), Refusal> {
    match ptrace_scope {
        Some(scope) if scope >= policy.min_ptrace_scope => {}
        Some(scope) => {
            return Err(Refusal::new(
                RefusalCode::PtraceUnrestricted,
                format!(
                    "Yama ptrace_scope is {scope}; at least {} is required",
                    policy.min_ptrace_scope
                ),
            ));
        }
        None => {
            return Err(Refusal::new(
                RefusalCode::PtraceUnrestricted,
                "Yama is not active, so any same-user process may ptrace the peer",
            ));
        }
    }
    if peer.uids.iter().any(|uid| *uid != policy.served_uid) {
        return Err(Refusal::new(
            RefusalCode::WrongUser,
            format!(
                "pid {} runs with uids {:?}; this custodian serves uid {}",
                peer.pid, peer.uids, policy.served_uid
            ),
        ));
    }
    if peer.tracer_pid != 0 {
        return Err(Refusal::new(
            RefusalCode::Traced,
            format!("pid {} is traced by pid {}", peer.pid, peer.tracer_pid),
        ));
    }
    let exe = &peer.executable;
    if exe.nlink == 0 || exe.path.as_os_str().as_encoded_bytes().ends_with(b" (deleted)") {
        return Err(Refusal::new(
            RefusalCode::ExecutableDeleted,
            format!(
                "pid {} runs a deleted file ({})",
                peer.pid,
                exe.path.display()
            ),
        ));
    }
    let pinned =
        policy.pinned.entries().iter().find(|pinned| {
            pinned.dev == exe.dev && pinned.ino == exe.ino && pinned.path == exe.path
        });
    if pinned.is_none() {
        return Err(Refusal::new(
            RefusalCode::NotPinned,
            format!(
                "pid {} runs {}, which is not a pinned Agent Harbor executable",
                peer.pid,
                exe.path.display()
            ),
        ));
    }
    if exe.owner_uid != policy.trusted_owner_uid || exe.mode & (libc::S_IWGRP | libc::S_IWOTH) != 0
    {
        return Err(Refusal::new(
            RefusalCode::NotPinned,
            format!(
                "{} is no longer a root-owned read-only file",
                exe.path.display()
            ),
        ));
    }
    for mapping in &peer.executable_mappings {
        match mapping {
            ExecutableMapping::File(path) => {
                let deleted = path.as_os_str().as_encoded_bytes().ends_with(b" (deleted)");
                if !path.starts_with(NIX_STORE) || deleted {
                    return Err(Refusal::new(
                        RefusalCode::ForeignCode,
                        format!("pid {} maps code from {}", peer.pid, path.display()),
                    ));
                }
            }
            ExecutableMapping::Anonymous(name) if KERNEL_MAPPINGS.contains(&name.as_str()) => {}
            ExecutableMapping::Anonymous(name) => {
                return Err(Refusal::new(
                    RefusalCode::ForeignCode,
                    format!(
                        "pid {} has anonymous executable memory{}",
                        peer.pid,
                        if name.is_empty() {
                            String::new()
                        } else {
                            format!(" ({name})")
                        }
                    ),
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::process::ExecutableInfo;
    use super::*;

    const STORE_EXE: &str = "/nix/store/0000000000000000000000000000000a-ah/bin/ah";

    fn policy() -> PeerPolicy {
        PeerPolicy {
            served_uid: 1000,
            pinned: PinnedExecutables {
                entries: vec![PinnedExecutable {
                    path: STORE_EXE.into(),
                    dev: 31,
                    ino: 7,
                }],
            },
            trusted_owner_uid: 0,
            min_ptrace_scope: 1,
        }
    }

    fn served_peer() -> ProcessSnapshot {
        ProcessSnapshot {
            pid: 4242,
            uids: [1000; 4],
            tracer_pid: 0,
            executable: ExecutableInfo {
                path: STORE_EXE.into(),
                dev: 31,
                ino: 7,
                owner_uid: 0,
                mode: libc::S_IFREG | 0o555,
                nlink: 1,
            },
            executable_mappings: vec![
                ExecutableMapping::File(STORE_EXE.into()),
                ExecutableMapping::File(
                    "/nix/store/0000000000000000000000000000000b-glibc/lib/libc.so.6".into(),
                ),
                ExecutableMapping::Anonymous("[vdso]".into()),
            ],
        }
    }

    fn code(peer: &ProcessSnapshot, scope: Option<u8>) -> Option<RefusalCode> {
        decide(&policy(), peer, scope).err().map(|refusal| refusal.code)
    }

    #[test]
    fn the_pinned_store_executable_is_served() {
        assert_eq!(code(&served_peer(), Some(1)), None);
        assert_eq!(code(&served_peer(), Some(3)), None);
    }

    #[test]
    fn unrestricted_or_absent_yama_refuses_everyone() {
        assert_eq!(
            code(&served_peer(), Some(0)),
            Some(RefusalCode::PtraceUnrestricted)
        );
        assert_eq!(
            code(&served_peer(), None),
            Some(RefusalCode::PtraceUnrestricted)
        );
    }

    #[test]
    fn any_foreign_uid_refuses() {
        for index in 0..4 {
            let mut peer = served_peer();
            peer.uids[index] = 1001;
            assert_eq!(
                code(&peer, Some(1)),
                Some(RefusalCode::WrongUser),
                "uid slot {index}"
            );
        }
    }

    #[test]
    fn a_traced_peer_is_refused() {
        let mut peer = served_peer();
        peer.tracer_pid = 99;
        assert_eq!(code(&peer, Some(1)), Some(RefusalCode::Traced));
    }

    #[test]
    fn a_copy_or_a_lookalike_path_is_refused() {
        // A copy: another inode, at a user-writable path.
        let mut copy = served_peer();
        copy.executable.path = "/home/user/.cache/ah".into();
        copy.executable.ino = 8;
        copy.executable.owner_uid = 1000;
        assert_eq!(code(&copy, Some(1)), Some(RefusalCode::NotPinned));
        // A path that spells the store path elsewhere, or the same path
        // string for another file (a bind mount in another namespace).
        let mut lookalike = served_peer();
        lookalike.executable.path = format!("/home/user{STORE_EXE}").into();
        assert_eq!(code(&lookalike, Some(1)), Some(RefusalCode::NotPinned));
        let mut other_inode = served_peer();
        other_inode.executable.ino = 9;
        assert_eq!(code(&other_inode, Some(1)), Some(RefusalCode::NotPinned));
        let mut other_device = served_peer();
        other_device.executable.dev = 32;
        assert_eq!(code(&other_device, Some(1)), Some(RefusalCode::NotPinned));
    }

    #[test]
    fn a_deleted_executable_is_refused() {
        let mut peer = served_peer();
        peer.executable.path = format!("{STORE_EXE} (deleted)").into();
        assert_eq!(code(&peer, Some(1)), Some(RefusalCode::ExecutableDeleted));
        let mut unlinked = served_peer();
        unlinked.executable.nlink = 0;
        assert_eq!(
            code(&unlinked, Some(1)),
            Some(RefusalCode::ExecutableDeleted)
        );
    }

    #[test]
    fn a_pinned_file_that_lost_its_owner_or_mode_is_refused() {
        let mut peer = served_peer();
        peer.executable.owner_uid = 1000;
        assert_eq!(code(&peer, Some(1)), Some(RefusalCode::NotPinned));
        let mut writable = served_peer();
        writable.executable.mode |= 0o002;
        assert_eq!(code(&writable, Some(1)), Some(RefusalCode::NotPinned));
    }

    #[test]
    fn code_from_outside_the_store_is_refused() {
        for mapping in [
            ExecutableMapping::File("/home/user/preload.so".into()),
            ExecutableMapping::File("/memfd:payload (deleted)".into()),
            ExecutableMapping::File(
                "/nix/store/0000000000000000000000000000000c-x/lib/x.so (deleted)".into(),
            ),
            ExecutableMapping::Anonymous(String::new()),
            ExecutableMapping::Anonymous("[heap]".into()),
        ] {
            let mut peer = served_peer();
            peer.executable_mappings.push(mapping.clone());
            assert_eq!(
                code(&peer, Some(1)),
                Some(RefusalCode::ForeignCode),
                "{mapping:?}"
            );
        }
    }

    #[test]
    fn pinning_refuses_paths_outside_the_store() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("ah");
        std::fs::write(&file, b"#!/bin/sh\n").expect("write");
        let error = PinnedExecutables::new(&[file], 0).expect_err("outside the store");
        assert!(matches!(error, PolicyError::Untrusted { .. }), "{error}");
        // A symlink into the store from a user directory pins the store file.
        // The dev shell's toolchain links every test binary against a store
        // glibc, so this process maps at least one store file.
        let maps = std::fs::read_to_string("/proc/self/maps").expect("maps");
        let store_file = super::super::process::parse_executable_mappings(&maps)
            .into_iter()
            .find_map(|mapping| match mapping {
                ExecutableMapping::File(path) if path.starts_with(NIX_STORE) => Some(path),
                _ => None,
            })
            .expect("this test binary maps no /nix/store file; build it in the Nix dev shell");
        let link = dir.path().join("lib");
        std::os::unix::fs::symlink(&store_file, &link).expect("symlink");
        let pinned = PinnedExecutables::new(&[link], 0).expect("a store file");
        assert_eq!(pinned.entries()[0].path, store_file);
    }
}

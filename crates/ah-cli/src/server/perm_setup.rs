// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M11: Unix group-based access control setup for the
//! enrollment-daemon.
//!
//! Per Executor-Enrollment.md §2.3.1, the daemon's runtime sockets and
//! on-disk state are owned by the `ah-enroll` user and grouped by
//! `ah-enroll-admin` / `ah-enroll-client` / `ah-enroll`. The daemon
//! resolves the GIDs at startup (refusing to start if the groups don't
//! exist) and then chmod/chowns each socket and state-dir entry.
//!
//! This module exposes the minimal kernel of helpers shared between
//! production startup (`enrollment_agent::run`) and the integration /
//! unit tests:
//!
//! - [`GroupIds`] — the resolved GIDs of the three groups.
//! - [`PermSpec`] — declarative (mode, gid) pair applied to a path.
//! - [`PermBackend`] — trait that records or actually performs the
//!   `chmod` + `chown` syscalls. Tests pass the [`RecordingPermBackend`]
//!   so they can assert the daemon would issue the right calls on a
//!   non-Linux dev host where the syscalls themselves can't run for
//!   real (macOS has different dscl semantics; we can't `chown` to a
//!   non-existent group in CI without root).
//! - [`apply_perm_spec`] — top-level helper that maps a logical path
//!   classification (`PermTarget`) → [`PermSpec`] → backend call.
//!
//! All paths in §2.3.1 fall into one of four target classes; the
//! daemon's startup builds a [`PermPlan`] of `(path, target)` pairs
//! and applies them in order. New paths inherit the right perms by
//! adding them to the plan.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};

/// Names of the three Unix groups Executor-Enrollment.md §2.3.1
/// requires. Centralized here so the postinstall script and the daemon
/// stay in lockstep.
pub const GROUP_AH_ENROLL: &str = "ah-enroll";
pub const GROUP_AH_ENROLL_ADMIN: &str = "ah-enroll-admin";
pub const GROUP_AH_ENROLL_CLIENT: &str = "ah-enroll-client";

/// The §2.3.1 target classification for a path. Each variant carries
/// the exact mode + group ownership the table calls for, so callers
/// only have to identify *what kind* of path they are creating.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermTarget {
    /// Control socket: `srw-rw---- ah-enroll:ah-enroll-admin`.
    ControlSocket,
    /// Client-facing IPC socket (router / task_manager / notification):
    /// `srw-rw---- ah-enroll:ah-enroll-client`.
    ClientSocket,
    /// `enrollments.toml`: `0640 ah-enroll:ah-enroll-admin`.
    EnrollmentsToml,
    /// Per-enrollment state subdir (`$STATE/.../<name>/`):
    /// `0700 ah-enroll:ah-enroll`.
    PerEnrollmentDir,
    /// Per-enrollment identity material (`identity.crt` / `identity.key`):
    /// `0600 ah-enroll:ah-enroll`.
    IdentityMaterial,
}

impl PermTarget {
    /// Resolve the target to a concrete `(mode, gid)` pair using the
    /// daemon's resolved [`GroupIds`].
    pub fn to_spec(self, groups: &GroupIds) -> PermSpec {
        match self {
            PermTarget::ControlSocket => PermSpec {
                mode: 0o660,
                gid: groups.admin,
            },
            PermTarget::ClientSocket => PermSpec {
                mode: 0o660,
                gid: groups.client,
            },
            PermTarget::EnrollmentsToml => PermSpec {
                mode: 0o640,
                gid: groups.admin,
            },
            PermTarget::PerEnrollmentDir => PermSpec {
                mode: 0o700,
                gid: groups.daemon,
            },
            PermTarget::IdentityMaterial => PermSpec {
                mode: 0o600,
                gid: groups.daemon,
            },
        }
    }
}

/// Concrete (mode, gid) pair for a path on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermSpec {
    pub mode: u32,
    pub gid: u32,
}

/// The three GIDs the daemon needs at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupIds {
    /// GID of the `ah-enroll` group (daemon's own group).
    pub daemon: u32,
    /// GID of the `ah-enroll-admin` group.
    pub admin: u32,
    /// GID of the `ah-enroll-client` group.
    pub client: u32,
}

/// Error returned when one of the §2.3.1 required groups is missing.
#[derive(Debug, thiserror::Error)]
#[error(
    "required Unix group '{group}' is missing on this host. \
     Run the enrollment-daemon postinstall script (packaging/linux/postinstall.sh) \
     or, on NixOS, enable `services.agent-harbor.enrollment-daemon`. \
     See `ah login service --help` for setup instructions."
)]
pub struct MissingGroupError {
    pub group: String,
}

impl GroupIds {
    /// Resolve every group named in §2.3.1 against the local user
    /// database (NSS on Linux, dscl-backed on macOS via the same libc
    /// `getgrnam` path).
    #[cfg(unix)]
    pub fn resolve_from_system() -> Result<Self, MissingGroupError> {
        Self::resolve_with(|name| {
            nix::unistd::Group::from_name(name).ok().flatten().map(|g| g.gid.as_raw())
        })
    }

    /// Stub used by tests and on non-Unix platforms; takes a closure
    /// that maps a group name to an optional GID (matching the shape
    /// of `nix::unistd::Group::from_name`).
    pub fn resolve_with<F>(mut lookup: F) -> Result<Self, MissingGroupError>
    where
        F: FnMut(&str) -> Option<u32>,
    {
        let daemon = lookup(GROUP_AH_ENROLL).ok_or_else(|| MissingGroupError {
            group: GROUP_AH_ENROLL.to_string(),
        })?;
        let admin = lookup(GROUP_AH_ENROLL_ADMIN).ok_or_else(|| MissingGroupError {
            group: GROUP_AH_ENROLL_ADMIN.to_string(),
        })?;
        let client = lookup(GROUP_AH_ENROLL_CLIENT).ok_or_else(|| MissingGroupError {
            group: GROUP_AH_ENROLL_CLIENT.to_string(),
        })?;
        Ok(Self {
            daemon,
            admin,
            client,
        })
    }
}

/// Backend trait that performs (or records) chmod + chown syscalls.
///
/// Production code uses [`LiveFsBackend`] which actually invokes
/// `set_permissions` + `chown`. Tests use [`RecordingPermBackend`] so
/// they can assert the call sequence the daemon would issue without
/// needing the target groups to exist on the dev host's user database.
pub trait PermBackend: Send + Sync {
    fn apply(&self, path: &Path, spec: PermSpec) -> Result<()>;
}

/// Production backend: actually chmod + chown the path. Owner UID is
/// left as the current effective UID (the daemon's `ah-enroll` UID
/// when running under systemd); only the group is changed.
pub struct LiveFsBackend;

impl PermBackend for LiveFsBackend {
    fn apply(&self, path: &Path, spec: PermSpec) -> Result<()> {
        let perms = std::fs::Permissions::from_mode(spec.mode);
        std::fs::set_permissions(path, perms)
            .with_context(|| format!("chmod {} to {:o}", path.display(), spec.mode))?;

        // `nix::unistd::chown` accepts `None` for "leave unchanged" on
        // either side; we only ever change the group here. Owner UID
        // is implicit (the daemon's own UID).
        #[cfg(unix)]
        {
            use nix::unistd::{Gid, chown};
            chown(path, None, Some(Gid::from_raw(spec.gid)))
                .with_context(|| format!("chown {} to gid {}", path.display(), spec.gid))?;
        }
        Ok(())
    }
}

/// Test backend that records every `(path, spec)` pair the daemon
/// would apply. Used by the M11 unit tests to validate the call
/// sequence without needing real groups present.
#[derive(Default)]
pub struct RecordingPermBackend {
    calls: Mutex<Vec<(PathBuf, PermSpec)>>,
}

impl RecordingPermBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn calls(&self) -> Vec<(PathBuf, PermSpec)> {
        self.calls.lock().expect("recording backend mutex").clone()
    }
}

impl PermBackend for RecordingPermBackend {
    fn apply(&self, path: &Path, spec: PermSpec) -> Result<()> {
        self.calls
            .lock()
            .expect("recording backend mutex")
            .push((path.to_path_buf(), spec));
        Ok(())
    }
}

/// Convenience entry point: classify a path, resolve its spec against
/// the daemon's [`GroupIds`], and hand off to the backend. Used by
/// every site in the daemon that creates a §2.3.1 path.
pub fn apply_perm_spec(
    backend: &dyn PermBackend,
    path: &Path,
    target: PermTarget,
    groups: &GroupIds,
) -> Result<()> {
    backend.apply(path, target.to_spec(groups))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn resolve_with_finds_all_three_groups() {
        let g = GroupIds::resolve_with(|name| match name {
            GROUP_AH_ENROLL => Some(1500),
            GROUP_AH_ENROLL_ADMIN => Some(1501),
            GROUP_AH_ENROLL_CLIENT => Some(1502),
            _ => None,
        })
        .expect("resolve");
        assert_eq!(g.daemon, 1500);
        assert_eq!(g.admin, 1501);
        assert_eq!(g.client, 1502);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn resolve_with_reports_first_missing_group() {
        let err = GroupIds::resolve_with(|name| match name {
            GROUP_AH_ENROLL => Some(1500),
            _ => None,
        })
        .unwrap_err();
        assert_eq!(err.group, GROUP_AH_ENROLL_ADMIN);
        let msg = err.to_string();
        assert!(
            msg.contains("postinstall"),
            "error message must guide operator to postinstall: {msg}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn perm_target_maps_match_2_3_1_table() {
        let g = GroupIds {
            daemon: 1500,
            admin: 1501,
            client: 1502,
        };
        assert_eq!(
            PermTarget::ControlSocket.to_spec(&g),
            PermSpec {
                mode: 0o660,
                gid: 1501
            }
        );
        assert_eq!(
            PermTarget::ClientSocket.to_spec(&g),
            PermSpec {
                mode: 0o660,
                gid: 1502
            }
        );
        assert_eq!(
            PermTarget::EnrollmentsToml.to_spec(&g),
            PermSpec {
                mode: 0o640,
                gid: 1501
            }
        );
        assert_eq!(
            PermTarget::PerEnrollmentDir.to_spec(&g),
            PermSpec {
                mode: 0o700,
                gid: 1500
            }
        );
        assert_eq!(
            PermTarget::IdentityMaterial.to_spec(&g),
            PermSpec {
                mode: 0o600,
                gid: 1500
            }
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn recording_backend_captures_each_apply() {
        let backend = RecordingPermBackend::new();
        let groups = GroupIds {
            daemon: 10,
            admin: 11,
            client: 12,
        };

        apply_perm_spec(
            &backend,
            Path::new("/run/ah/enrollment-daemon.ctl.sock"),
            PermTarget::ControlSocket,
            &groups,
        )
        .unwrap();
        apply_perm_spec(
            &backend,
            Path::new("/run/ah/enrollment-router.sock"),
            PermTarget::ClientSocket,
            &groups,
        )
        .unwrap();
        apply_perm_spec(
            &backend,
            Path::new("/var/lib/ah/enrollments.toml"),
            PermTarget::EnrollmentsToml,
            &groups,
        )
        .unwrap();
        apply_perm_spec(
            &backend,
            Path::new("/var/lib/ah/prod/identity.key"),
            PermTarget::IdentityMaterial,
            &groups,
        )
        .unwrap();

        let calls = backend.calls();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[0].1.mode, 0o660);
        assert_eq!(calls[0].1.gid, 11);
        assert_eq!(calls[1].1.mode, 0o660);
        assert_eq!(calls[1].1.gid, 12);
        assert_eq!(calls[2].1.mode, 0o640);
        assert_eq!(calls[2].1.gid, 11);
        assert_eq!(calls[3].1.mode, 0o600);
        assert_eq!(calls[3].1.gid, 10);
    }
}

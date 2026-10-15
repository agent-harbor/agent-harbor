// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The branch view: a FUSE mount of a core that the process also serves
//! through another transport (the interpose daemon), so everything that
//! does not reach that transport reaches the core through the mount
//! (`specs/AgentHarborFS/AgentHarborFS-Persistence.md` § The interpose
//! transport, item 2). Branches appear under `branches/<id>/`.

use crate::AgentHarborFsFuse;
use agentharborfs_core::{FsConfig, FsCore};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A mounted branch view. Unmounted when dropped.
pub struct BranchView {
    mount_point: PathBuf,
    _session: fuser::BackgroundSession,
}

impl BranchView {
    /// Mount `core` (made with `config`) at `mount_point`.
    pub fn mount(core: Arc<FsCore>, config: FsConfig, mount_point: &Path) -> anyhow::Result<Self> {
        let use_default_permissions =
            config.security.root_bypass_permissions || !config.security.enforce_posix_permissions;
        let filesystem = AgentHarborFsFuse::with_core(core, config)
            .map_err(|e| anyhow::anyhow!("cannot serve the branch view: {e}"))?;
        let notifier = filesystem.notifier_registration();
        let mut options = vec![
            fuser::MountOption::FSName("agentharborfs".to_string()),
            fuser::MountOption::Subtype("agentharborfs".to_string()),
        ];
        if use_default_permissions {
            options.push(fuser::MountOption::DefaultPermissions);
        }
        // A privileged daemon (the session supervisor runs it as root)
        // serves the session's unprivileged processes.
        if unsafe { libc::geteuid() } == 0 {
            options.push(fuser::MountOption::AllowOther);
        }
        ensure_fusermount_on_path();
        let session = fuser::spawn_mount2(filesystem, mount_point, &options)?;
        notifier.install(session.notifier());
        Ok(Self {
            mount_point: mount_point.to_path_buf(),
            _session: session,
        })
    }

    /// Where the view is mounted.
    pub fn mount_point(&self) -> &Path {
        &self.mount_point
    }

    /// The directory a branch's tree is served at.
    pub fn branch_root(&self, branch: &str) -> PathBuf {
        self.mount_point.join("branches").join(branch)
    }
}

/// An unprivileged mount goes through the setuid `fusermount3` helper, which
/// fuser runs from `PATH`. A daemon a supervisor starts may get a `PATH`
/// without it (NixOS keeps it in `/run/wrappers/bin`), so the usual
/// locations are added when `PATH` has none.
fn ensure_fusermount_on_path() {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let found = std::env::split_paths(&path)
        .any(|dir| dir.join("fusermount3").is_file() || dir.join("fusermount").is_file());
    if found {
        return;
    }
    let extra = ["/run/wrappers/bin", "/usr/bin", "/bin", "/usr/local/bin"]
        .into_iter()
        .map(PathBuf::from)
        .filter(|dir| dir.join("fusermount3").is_file() || dir.join("fusermount").is_file());
    if let Ok(joined) = std::env::join_paths(extra.chain(std::env::split_paths(&path))) {
        std::env::set_var("PATH", joined);
    }
}

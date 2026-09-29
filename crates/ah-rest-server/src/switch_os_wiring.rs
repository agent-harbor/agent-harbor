// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Leadership-Migration — the deployment wiring that makes
//! `switch-os` reachable over REST.
//!
//! [`crate::switch_os`] (M1/M3) and [`crate::switch_os_materialize`] (M2)
//! implement the handoff and the content-addressed working-tree materialization.
//! Both take their environment-specific boundaries as trait objects, so neither
//! can be constructed from [`crate::state::AppState`] alone. This module is the
//! single place a deployment supplies those boundaries, and
//! [`crate::handlers::switch_os`] is the REST surface that composes them.
//!
//! # Which boundaries a deployment must supply
//!
//! Exactly the seams the two milestone modules document as the mocked
//! network/substrate boundaries — nothing else:
//!
//! - [`TargetExecutorProvisioner`] — provision/select the target-OS executor and
//!   tear the source down. There is **no** in-repo production implementation
//!   (M1's doc says production wires it to the VM-session launcher /
//!   provisioning orchestrator; nothing does yet), which is why
//!   [`crate::state::AppState::switch_os`] is an `Option` and the REST route
//!   answers `501 Not Implemented` until a deployment installs one.
//! - [`BlobTransport`] — fetch a blob the target is missing from the host that
//!   holds the fenced snapshot.
//! - [`CleanClone`] — produce the pristine, VCS-tracked-only checkout of the base
//!   commit that the fenced content is materialized on top of.
//!
//! Everything else has a real default: the entitlement policy defaults to
//! [`AllowAllSwitchOsPolicy`], the M3 fleet-placement and teardown-publish seams
//! default to [`NoFleetPlacement`] / [`NoSnapshotPublisher`] (i.e. exactly the
//! M1/M2 behavior), the content-addressed store is a real
//! [`agentharborfs_cas::DiskBlobStore`], and the continuation runs the real
//! [`crate::resume_machinery::ProductionResumeMachinery`] whose launcher is the
//! production [`crate::session_delivery::BridgeLauncher`] over the server's
//! [`crate::dependencies::TaskController`] — so the migrated leader's process is
//! owned by the same controller every later delivery routes through.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_core::observed_events::AgentType;
use ah_core::session_writer::AgentSessionWriter;

use crate::resume_machinery::ProviderFactory;
use crate::switch_os::{
    AllowAllSwitchOsPolicy, FleetPlacement, NoFleetPlacement, NoSnapshotPublisher,
    SnapshotPublisher, SwitchOsPolicy, TargetExecutorProvisioner,
};
use crate::switch_os_materialize::BlobTransport;

/// The clean-clone boundary: produce a pristine checkout of `base_commit` at
/// `target_root`.
///
/// Production wires this to `ah-starting-point`'s `create_clean_clone` + workspace
/// prep (the same materialization the fresh-executor path uses); a deployment
/// without a reachable source remote supplies its own equivalent. It is a
/// boundary rather than a default because *where* the base commit is cloned from
/// is deployment-specific (a local mirror, the origin remote, a starting-point
/// image), while the guarantee is not: the resulting tree must contain only
/// version-controlled content, so nothing outside version control can leak into
/// the migrated session.
pub trait CleanClone: Send + Sync {
    /// Clean-clone `base_commit` into `target_root`, creating it if needed.
    fn clean_clone(&self, base_commit: &str, target_root: &Path) -> Result<(), String>;
}

/// The deployment-supplied boundaries `switch-os` needs, installed on
/// [`crate::state::AppState::switch_os`].
pub struct SwitchOsWiring {
    /// Entitlement / policy gate for a switch request (pre-confirmation).
    pub policy: Arc<dyn SwitchOsPolicy>,
    /// The network / substrate provisioning boundary (M1).
    pub provisioner: Arc<dyn TargetExecutorProvisioner>,
    /// M3 fleet-placement preference.
    pub placement: Arc<dyn FleetPlacement>,
    /// M3 teardown snapshot-publish.
    pub publisher: Arc<dyn SnapshotPublisher>,
    /// Root of the target host's content-addressed store. `has_blob` against the
    /// [`agentharborfs_cas::DiskBlobStore`] rooted here is the presence-skip that
    /// avoids re-fetching content the host already holds; anything the transport
    /// does fetch is verified and written here, so the host genuinely holds the
    /// snapshot afterwards. It is a path rather than an open handle because
    /// `BlobStore` is not `Send + Sync`, so the store is opened on the blocking
    /// thread that performs the materialization.
    pub cas_root: PathBuf,
    /// The cross-host blob transport (M2).
    pub transport: Arc<dyn BlobTransport>,
    /// The clean-clone boundary (M2).
    pub clean_clone: Arc<dyn CleanClone>,
    /// Base directory the migrated working trees are materialized under; each
    /// session gets `workspaces_root/<session_id>`.
    pub workspaces_root: PathBuf,
    /// Snapshot-provider factory for the continuation's fork/restore step.
    /// `None` uses the production auto-detect
    /// (`ah_fs_snapshots::provider_for`).
    pub resume_provider_factory: Option<ProviderFactory>,
    /// Extra per-agent session writers to register on the continuation's forker
    /// (beyond the built-in defaults).
    pub resume_writers: Vec<(AgentType, Arc<dyn AgentSessionWriter>)>,
}

impl SwitchOsWiring {
    /// Build wiring from the three boundaries a deployment must supply, with the
    /// real defaults for everything else and a [`agentharborfs_cas::DiskBlobStore`]
    /// content-addressed store under `cas_root`.
    pub fn new(
        provisioner: Arc<dyn TargetExecutorProvisioner>,
        transport: Arc<dyn BlobTransport>,
        clean_clone: Arc<dyn CleanClone>,
        cas_root: impl Into<PathBuf>,
        workspaces_root: impl Into<PathBuf>,
    ) -> Self {
        Self {
            policy: Arc::new(AllowAllSwitchOsPolicy),
            provisioner,
            placement: Arc::new(NoFleetPlacement),
            publisher: Arc::new(NoSnapshotPublisher),
            cas_root: cas_root.into(),
            transport,
            clean_clone,
            workspaces_root: workspaces_root.into(),
            resume_provider_factory: None,
            resume_writers: Vec::new(),
        }
    }

    /// Open the target host's content-addressed store. Called on the blocking
    /// thread that runs the materialization.
    pub fn open_cas(&self) -> Result<agentharborfs_cas::DiskBlobStore, String> {
        agentharborfs_cas::DiskBlobStore::new(self.cas_root.clone())
            .map_err(|error| format!("failed to open switch-os content-addressed store: {error}"))
    }

    /// Replace the default permissive entitlement policy.
    pub fn with_policy(mut self, policy: Arc<dyn SwitchOsPolicy>) -> Self {
        self.policy = policy;
        self
    }

    /// Enable the M3 optimization (fleet-placement preference + teardown
    /// snapshot-publish). Purely a performance path.
    pub fn with_fleet_optimization(
        mut self,
        placement: Arc<dyn FleetPlacement>,
        publisher: Arc<dyn SnapshotPublisher>,
    ) -> Self {
        self.placement = placement;
        self.publisher = publisher;
        self
    }

    /// Override the continuation's snapshot-provider factory.
    pub fn with_resume_provider_factory(mut self, factory: ProviderFactory) -> Self {
        self.resume_provider_factory = Some(factory);
        self
    }

    /// Register an additional per-agent session writer on the continuation's
    /// forker.
    pub fn with_resume_writer(
        mut self,
        agent_type: AgentType,
        writer: Arc<dyn AgentSessionWriter>,
    ) -> Self {
        self.resume_writers.push((agent_type, writer));
        self
    }

    /// The directory the migrated working tree for `session_id` is materialized
    /// into.
    pub fn workspace_for(&self, session_id: &str) -> PathBuf {
        self.workspaces_root.join(session_id)
    }
}

/// A [`CleanClone`] that clones from a fixed source repository (a local mirror or
/// any git-reachable URL) and checks out the requested base commit, leaving a
/// pristine, VCS-tracked-only tree.
pub struct GitCleanClone {
    source: String,
}

impl GitCleanClone {
    /// Clone from `source` (a path or any git-reachable URL).
    pub fn new(source: impl Into<String>) -> Self {
        Self {
            source: source.into(),
        }
    }
}

impl CleanClone for GitCleanClone {
    fn clean_clone(&self, base_commit: &str, target_root: &Path) -> Result<(), String> {
        if let Some(parent) = target_root.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("failed to create {}: {error}", parent.display()))?;
        }
        run_git(
            None,
            &[
                "clone",
                "--quiet",
                &self.source,
                &target_root.to_string_lossy(),
            ],
        )?;
        run_git(Some(target_root), &["checkout", "--quiet", base_commit])?;
        // A pristine checkout: no untracked content, no build outputs.
        run_git(Some(target_root), &["clean", "-fdx"])?;
        Ok(())
    }
}

fn run_git(cwd: Option<&Path>, args: &[&str]) -> Result<(), String> {
    let mut command = std::process::Command::new("git");
    command.args(args);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let output = command.output().map_err(|error| format!("failed to run git: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

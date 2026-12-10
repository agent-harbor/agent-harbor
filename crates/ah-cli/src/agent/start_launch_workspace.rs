// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Recording the workspace a direct launch prepared on the session row its
//! launcher registered for it (`specs/CLI/README.md` § "Session Workspace
//! Recording"), for `AgentStartArgs::settle_launch_workspace`: a
//! ZFS or Btrfs clone or a Linux kernel-transport AgentHarborFS branch bound
//! over the source path, or an AgentHarborFS branch the agent runs in where
//! it is. It also builds the record the ACP path writes for the workspace it
//! was handed (`AgentStartArgs::acp_workspace_record`), and the launch's
//! recorded opt-in to continuous snapshots both paths carry.

use std::path::Path;

use ah_fs_snapshots::PreparedWorkspace;

use super::AgentStartArgs;
use crate::tui::FsSnapshotsType;

impl AgentStartArgs {
    /// Record the workspace this launch prepared on the session row its
    /// launcher registered for it, before the agent starts
    /// (`specs/CLI/README.md` § "Session Workspace Recording"): the resolved
    /// `provider` and working-copy mode, the launch's opt-in to continuous
    /// snapshots, and the workspace path — where the agent's processes run.
    ///
    /// - `bound` = `(exec_path, source_path)` for a working copy bound over
    ///   the source path in the agent's mount namespace (a ZFS or Btrfs
    ///   clone, and on Linux an AgentHarborFS branch made through the kernel
    ///   transport): `source_path` is the workspace path (where the agent
    ///   sees its files, and the checkout the session's other readers keep
    ///   using once the working copy is gone), and the working copy's own
    ///   path is its bound clone, with the dataset the cleanup token names
    ///   (empty when it names none, as for an AgentHarborFS branch:
    ///   `BoundClone::dataset`). `ah session run` enters the same view of it
    ///   (`crate::session_run`).
    /// - `None` for a working copy the agent runs in where it is: an
    ///   AgentHarborFS interpose branch, or any AgentHarborFS branch off
    ///   Linux. The host-visible branch directory (`workspace.exec_path`;
    ///   `specs/CLI/snapshot.md` § `ah branch exec`) is the workspace path,
    ///   with no bound clone, and `ah session run` runs a workspace tool
    ///   there, with no namespace.
    ///
    /// An AgentHarborFS workspace also records, as provider metadata, the
    /// branch's `ah branch` id (`branch_id`) and the transport it was made
    /// through ([`Self::agentharborfs_transport_of`]); every AgentHarborFS
    /// workspace records a transport, FSKit's included. The provider stays
    /// `agentharborfs`: `agentharborfs-<transport>` is only an
    /// `--fs-snapshots` selector value.
    ///
    /// The row is the one registered for this very launch
    /// ([`Self::launch_registered_runs`]); without one (a bare `--no-record`
    /// launch) nothing is recorded. Where the agent runs is not changed here.
    pub(super) async fn record_launch_workspace(
        &self,
        provider: &str,
        workspace: &PreparedWorkspace,
        branch_id: Option<&str>,
        bound: Option<(&Path, &Path)>,
    ) {
        let agentharborfs =
            workspace.provider == ah_fs_snapshots::SnapshotProviderKind::AgentHarborFs;
        let transport = agentharborfs.then(|| self.agentharborfs_transport_of(workspace));
        let mount_path = bound.map_or(workspace.exec_path.as_path(), |(_, source)| source);
        let Some(runs) = self.launch_registered_runs(mount_path).await else {
            return;
        };
        let bound_clone = bound.map(|(exec_path, _)| {
            // Empty when the provider's cleanup token names no dataset; the
            // contract says so (`BoundClone::dataset`).
            let dataset =
                crate::run_sessions::clone_dataset_from_cleanup_token(&workspace.cleanup_token)
                    .unwrap_or_default();
            (exec_path.to_path_buf(), dataset)
        });
        runs.record_workspace(&crate::run_sessions::WorkspaceRecord {
            bound_clone,
            working_copy: Some(workspace.working_copy.as_str().to_string()),
            branch_id: agentharborfs.then(|| branch_id.map(str::to_string)).flatten(),
            transport: transport.map(str::to_string),
            continuous_snapshots: self.recorded_continuous_snapshots(),
            ..crate::run_sessions::WorkspaceRecord::new(provider, mount_path.to_path_buf())
        })
        .await;
    }

    /// The transport the AgentHarborFS branch `workspace` was made through
    /// ([`crate::run_sessions::agentharborfs_transport`]): read from its
    /// cleanup token, then this launch's selector, then the platform's
    /// default.
    pub(super) fn agentharborfs_transport_of(&self, workspace: &PreparedWorkspace) -> &'static str {
        crate::run_sessions::agentharborfs_transport(
            self.transport_selector(),
            &workspace.cleanup_token,
            std::env::consts::OS,
        )
    }

    /// This launch's opt-in to continuous snapshots as its session's
    /// workspace record carries it (`continuousSnapshots`): the decision
    /// [`Self::continuous_snapshot_provider`] makes and the launch exports to
    /// its agent as `AH_CONTINUOUS_SNAPSHOTS`
    /// (`specs/CLI/README.md` § "Session Workspace Recording").
    ///
    /// `None` when an orchestrator's `--continuous-snapshots` override decided
    /// it: the REST executor passes `off` to every agent it launches only to
    /// keep the agent's own hook quiet, because the server takes the session's
    /// snapshots itself and has recorded the session's opt-in
    /// (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Continuous snapshots
    /// are opt-in"), so the launch records no decision of its own.
    pub(crate) fn recorded_continuous_snapshots(
        &self,
    ) -> Option<ah_rest_api_contract::ContinuousSnapshots> {
        if self.continuous_snapshots.is_some() {
            return None;
        }
        Some(ah_rest_api_contract::ContinuousSnapshots::from_opted_in(
            self.continuous_snapshot_provider().is_some(),
        ))
    }

    /// What the ACP path records about the workspace `ws` it was handed
    /// (`specs/CLI/README.md` § "Session Workspace Recording"): the provider
    /// that prepared it (`in_place` for a genuinely in-place working copy), the
    /// clone's dataset when the provider names one, the working-copy mode, and
    /// the launch's own opt-in to continuous snapshots, never inferred from
    /// the provider: an `auto` launch that resolved to ZFS records `zfs` and
    /// `off`, so the REST server does not snapshot it per event
    /// (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Continuous snapshots
    /// are opt-in").
    ///
    /// An AgentHarborFS workspace's `transport` is recorded as its provider
    /// metadata. A launch an orchestrator drives (`--continuous-snapshots`
    /// given: the REST executor's) records no opt-in of its own
    /// ([`Self::recorded_continuous_snapshots`]); the session's record keeps
    /// the one the server wrote when it created the session.
    pub(crate) fn acp_workspace_record(
        &self,
        ws: &PreparedWorkspace,
    ) -> crate::run_sessions::WorkspaceRecord {
        let is_in_place = ws.working_copy == ah_domain_types::WorkingCopyMode::InPlace;
        let recorded_provider = if is_in_place {
            "in_place".to_string()
        } else {
            format!("{:?}", ws.provider).to_lowercase()
        };
        let clone_dataset = if is_in_place {
            None
        } else {
            crate::run_sessions::clone_dataset_from_cleanup_token(&ws.cleanup_token)
        };
        let transport = (ws.provider == ah_fs_snapshots::SnapshotProviderKind::AgentHarborFs)
            .then(|| self.agentharborfs_transport_of(ws));
        crate::run_sessions::WorkspaceRecord {
            bound_clone: clone_dataset.map(|dataset| (ws.exec_path.clone(), dataset)),
            working_copy: Some(ws.working_copy.as_str().to_string()),
            transport: transport.map(str::to_string),
            continuous_snapshots: self.recorded_continuous_snapshots(),
            ..crate::run_sessions::WorkspaceRecord::new(recorded_provider, ws.exec_path.clone())
        }
    }

    /// The `--fs-snapshots` selector that chose this launch's transport: its
    /// own flag, or, when that is `auto`, the configured one.
    fn transport_selector(&self) -> FsSnapshotsType {
        match self.fs_snapshots {
            FsSnapshotsType::Auto => crate::continuous_snapshots::configured_fs_snapshots()
                .unwrap_or(FsSnapshotsType::Auto),
            selector => selector,
        }
    }
}

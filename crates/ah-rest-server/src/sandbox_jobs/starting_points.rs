// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Starting a sandbox job from a starting point (AH5).
//!
//! Spec: `specs/REST-Service/Direct-Sandbox-Launch.md` § Starting a job from a
//! starting point. A launch that names a starting point gets a workspace that
//! is a **writable branch** of that starting point's snapshot, created for the
//! job and dropped with it. The job never writes the starting point itself.
//!
//! The manager talks to starting points through [`StartingPointSource`]. The
//! production implementation, [`ProviderStartingPointSource`], is a thin
//! adapter over the Layer-2 [`StartingPointProvider`] (`ah-starting-point`),
//! which in turn branches through the Layer-1 `FsSnapshotProvider`. Only
//! providers that can branch a snapshot into an independent writable
//! workspace (AgentHarborFS, ZFS, Btrfs) qualify.
//!
//! Resolution never builds anything: it either finds an existing starting
//! point or reports it unavailable, so launch latency stays bounded.

use std::path::PathBuf;

use ah_domain_types::fs_snapshots::{SnapshotProviderKind, WorkingCopyMode};
use ah_domain_types::starting_point::{
    StartingPoint, StartingPointArchitecture, StartingPointExecutionEnvironmentKind,
    StartingPointId, StartingPointKind, StorageBackend,
};
use ah_fs_snapshots_traits::PreparedWorkspace;
use ah_rest_api_contract::sandbox_jobs::{
    ResolvedStartingPoint, SandboxStartingPointKind, StartingPointCapability, StartingPointRequest,
    StartingPointSelector,
};
use ah_starting_point::StartingPointProvider;
use anyhow::{Context, Result};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// The writable branch a job runs in. Persisted in the ledger record and in
/// the job's cleanup token, so it can be dropped without a live handle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobBranch {
    /// The job's working directory.
    pub exec_path: PathBuf,
    pub working_copy: WorkingCopyMode,
    pub provider: SnapshotProviderKind,
    /// The snapshot provider's own teardown token for the branch.
    pub cleanup_token: String,
}

impl JobBranch {
    fn from_workspace(ws: PreparedWorkspace) -> Self {
        Self {
            exec_path: ws.exec_path,
            working_copy: ws.working_copy,
            provider: ws.provider,
            cleanup_token: ws.cleanup_token,
        }
    }

    fn to_workspace(&self) -> PreparedWorkspace {
        PreparedWorkspace {
            exec_path: self.exec_path.clone(),
            working_copy: self.working_copy,
            provider: self.provider.clone(),
            cleanup_token: self.cleanup_token.clone(),
        }
    }
}

/// Why a starting point could not be resolved.
#[derive(Debug)]
pub enum ResolveError {
    /// No starting point matches (`422 starting-point-unavailable`).
    Unavailable(String),
    /// The lookup itself failed.
    Internal(anyhow::Error),
}

/// Where a sandbox-job manager gets starting points from (see module docs).
#[async_trait]
pub trait StartingPointSource: Send + Sync {
    /// What the capability manifest advertises.
    fn capability(&self) -> StartingPointCapability;

    /// Resolve a validated request to one starting point held for `tenant`.
    /// `maxAgeSeconds` is enforced by the caller.
    async fn resolve(
        &self,
        tenant: &str,
        request: &StartingPointRequest,
    ) -> Result<ResolvedStartingPoint, ResolveError>;

    /// Create a fresh writable branch of `starting_point` for one job.
    async fn branch(
        &self,
        tenant: &str,
        starting_point: &ResolvedStartingPoint,
    ) -> Result<JobBranch>;

    /// Drop a branch made by [`Self::branch`]. Must accept a branch recorded
    /// by an earlier server process (startup reconcile, cleanup token).
    async fn drop_branch(&self, branch: &JobBranch) -> Result<()>;
}

/// Snapshot providers whose snapshots can be branched into an independent
/// writable workspace (spec § Starting a job from a starting point,
/// "Substrates"). Git snapshots are commits in a shadow repository and do not
/// qualify.
pub fn provider_kind_can_branch(kind: &SnapshotProviderKind) -> bool {
    matches!(
        kind,
        SnapshotProviderKind::AgentHarborFs
            | SnapshotProviderKind::Zfs
            | SnapshotProviderKind::Btrfs
    )
}

/// The API spelling of a starting point's kind.
pub fn wire_kind(kind: StartingPointKind) -> SandboxStartingPointKind {
    match kind {
        StartingPointKind::CleanClone => SandboxStartingPointKind::CleanClone,
        StartingPointKind::CleanBuild => SandboxStartingPointKind::CleanBuild,
        StartingPointKind::Dirty => SandboxStartingPointKind::Dirty,
    }
}

fn storage_provider(sp: &StartingPoint) -> Option<&SnapshotProviderKind> {
    let StorageBackend::FsSnapshot { provider_kind, .. } = &sp.storage;
    Some(provider_kind)
}

/// Whether `sp` is valid for jobs on this host: no artifact metadata (older
/// host records), or artifact metadata for the local host and this OS/CPU.
fn valid_for_this_host(sp: &StartingPoint) -> bool {
    let Some(artifact) = &sp.artifact else {
        return true;
    };
    let here = StartingPointArchitecture::current();
    artifact.execution_environment.kind == StartingPointExecutionEnvironmentKind::LocalHost
        && artifact.architecture.os == here.os
        && artifact.architecture.arch == here.arch
}

/// The ref a starting point records, if any.
fn recorded_ref(sp: &StartingPoint) -> Option<&str> {
    sp.artifact.as_ref().and_then(|a| a.source_ref.as_deref())
}

/// Pick the newest starting point of `kind` for `git_ref` among `candidates`
/// (all of one repository) that `branch_kind` can branch and that is valid on
/// this host. A starting point is "for" `git_ref` when it records `git_ref` as
/// its source ref, or when `git_ref` is the commit it was made from.
pub fn select_newest_for_ref<'a>(
    candidates: &'a [StartingPoint],
    git_ref: &str,
    kind: SandboxStartingPointKind,
    branch_kind: &SnapshotProviderKind,
) -> Option<&'a StartingPoint> {
    candidates
        .iter()
        .filter(|sp| wire_kind(sp.kind) == kind)
        .filter(|sp| storage_provider(sp) == Some(branch_kind))
        .filter(|sp| valid_for_this_host(sp))
        .filter(|sp| recorded_ref(sp) == Some(git_ref) || sp.base_commit == git_ref)
        .max_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.0.cmp(&b.id.0)))
}

/// The record a job echoes for a resolved starting point.
pub fn resolved_from(sp: &StartingPoint, requested_ref: Option<&str>) -> ResolvedStartingPoint {
    ResolvedStartingPoint {
        snapshot_id: sp.id.as_str().to_string(),
        repo: sp.repo_url.clone(),
        git_ref: requested_ref
            .map(str::to_string)
            .or_else(|| recorded_ref(sp).map(str::to_string)),
        kind: wire_kind(sp.kind),
        source_commit: sp
            .artifact
            .as_ref()
            .map(|a| a.resolved_source_commit.clone())
            .filter(|c| !c.is_empty())
            .unwrap_or_else(|| sp.base_commit.clone()),
        created_at: sp.created_at,
    }
}

/// [`StartingPointSource`] over a Layer-2 [`StartingPointProvider`] whose
/// snapshots are made by a branching provider (`branch_kind`).
///
/// One instance serves the starting points of one tenant (the per-user
/// daemon's); other tenants see none.
pub struct ProviderStartingPointSource {
    provider: Arc<dyn StartingPointProvider>,
    branch_kind: SnapshotProviderKind,
    tenant: String,
}

impl ProviderStartingPointSource {
    /// Fails when `branch_kind` cannot branch (the caller must then report
    /// starting points as unsupported instead).
    pub fn new(
        provider: Arc<dyn StartingPointProvider>,
        branch_kind: SnapshotProviderKind,
        tenant: impl Into<String>,
    ) -> Result<Self> {
        anyhow::ensure!(
            provider_kind_can_branch(&branch_kind),
            "the {branch_kind:?} snapshot provider cannot branch starting points"
        );
        Ok(Self {
            provider,
            branch_kind,
            tenant: tenant.into(),
        })
    }
}

#[async_trait]
impl StartingPointSource for ProviderStartingPointSource {
    fn capability(&self) -> StartingPointCapability {
        StartingPointCapability {
            supported: true,
            kinds: SandboxStartingPointKind::RESOLVABLE.to_vec(),
            reason: None,
        }
    }

    async fn resolve(
        &self,
        tenant: &str,
        request: &StartingPointRequest,
    ) -> Result<ResolvedStartingPoint, ResolveError> {
        if tenant != self.tenant {
            return Err(ResolveError::Unavailable(
                "this server holds no starting points for the caller's tenant".into(),
            ));
        }
        match request.selector() {
            Some(StartingPointSelector::Snapshot { snapshot_id }) => {
                let sp = self
                    .provider
                    .get(&StartingPointId::new(snapshot_id))
                    .await
                    .map_err(|e| ResolveError::Unavailable(format!("{e:#}")))?;
                match storage_provider(&sp) {
                    Some(kind) if *kind == self.branch_kind => Ok(resolved_from(&sp, None)),
                    other => Err(ResolveError::Unavailable(format!(
                        "it is stored by the {other:?} snapshot provider; jobs on this server \
                         branch {:?} starting points only",
                        self.branch_kind
                    ))),
                }
            }
            Some(StartingPointSelector::Ref {
                repo,
                git_ref,
                kind,
            }) => {
                let candidates = self
                    .provider
                    .list(repo)
                    .await
                    .context("listing starting points")
                    .map_err(ResolveError::Internal)?;
                select_newest_for_ref(&candidates, git_ref, kind, &self.branch_kind)
                    .map(|sp| resolved_from(sp, Some(git_ref)))
                    .ok_or_else(|| {
                        ResolveError::Unavailable(format!(
                            "no {kind} starting point for this ref is held for this host"
                        ))
                    })
            }
            None => Err(ResolveError::Internal(anyhow::anyhow!(
                "starting-point request was not validated"
            ))),
        }
    }

    async fn branch(
        &self,
        _tenant: &str,
        starting_point: &ResolvedStartingPoint,
    ) -> Result<JobBranch> {
        let sp = self
            .provider
            .get(&StartingPointId::new(starting_point.snapshot_id.clone()))
            .await
            .with_context(|| format!("starting point {} vanished", starting_point.snapshot_id))?;
        let ws = self
            .provider
            .prepare_workspace(&sp, WorkingCopyMode::Isolated)
            .await
            .with_context(|| format!("branching starting point {}", starting_point.snapshot_id))?;
        Ok(JobBranch::from_workspace(ws))
    }

    async fn drop_branch(&self, branch: &JobBranch) -> Result<()> {
        self.provider.cleanup_workspace(&branch.to_workspace()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::starting_point::{
        StartingPointArtifact, StartingPointExecutionEnvironment,
    };
    use std::collections::HashMap;

    fn sp(
        id: &str,
        kind: StartingPointKind,
        commit: &str,
        provider: SnapshotProviderKind,
        age_minutes: i64,
    ) -> StartingPoint {
        StartingPoint {
            id: StartingPointId::new(id),
            kind,
            repo_url: "https://example.com/r".into(),
            base_commit: commit.into(),
            working_copy_patch: None,
            storage: StorageBackend::FsSnapshot {
                snapshot_id: format!("snap-{id}"),
                provider_kind: provider,
                snapshot_meta: HashMap::new(),
            },
            artifact: None,
            created_at: chrono::Utc::now() - chrono::Duration::minutes(age_minutes),
            disk_usage_bytes: 0,
            creation_duration: std::time::Duration::ZERO,
            last_used_at: None,
            use_count: 0,
        }
    }

    fn with_ref(
        mut s: StartingPoint,
        git_ref: &str,
        env: StartingPointExecutionEnvironment,
    ) -> StartingPoint {
        let mut artifact = StartingPointArtifact::filesystem_snapshot(
            format!("snap-{}", s.id),
            SnapshotProviderKind::Zfs,
            &HashMap::new(),
            s.base_commit.clone(),
            0,
            std::time::Duration::ZERO,
            s.created_at,
        );
        artifact.source_ref = Some(git_ref.into());
        artifact.execution_environment = env;
        s.artifact = Some(artifact);
        s
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ref_resolution_picks_the_newest_matching_branchable_host_starting_point() {
        let zfs = SnapshotProviderKind::Zfs;
        let main = "refs/heads/main";
        let local = StartingPointExecutionEnvironment::local_host;
        let candidates = vec![
            with_ref(
                sp("old", StartingPointKind::CleanBuild, "c1", zfs.clone(), 60),
                main,
                local(),
            ),
            with_ref(
                sp("new", StartingPointKind::CleanBuild, "c2", zfs.clone(), 5),
                main,
                local(),
            ),
            // Newer, but the wrong kind / provider / ref / environment.
            with_ref(
                sp("clone", StartingPointKind::CleanClone, "c3", zfs.clone(), 1),
                main,
                local(),
            ),
            with_ref(
                sp(
                    "git",
                    StartingPointKind::CleanBuild,
                    "c3",
                    SnapshotProviderKind::Git,
                    1,
                ),
                main,
                local(),
            ),
            with_ref(
                sp("dev", StartingPointKind::CleanBuild, "c3", zfs.clone(), 1),
                "refs/heads/dev",
                local(),
            ),
            with_ref(
                sp("vm", StartingPointKind::CleanBuild, "c3", zfs.clone(), 1),
                main,
                StartingPointExecutionEnvironment {
                    kind: StartingPointExecutionEnvironmentKind::LocalVm,
                    name: "lima".into(),
                },
            ),
        ];
        let pick =
            |r: &str, k| select_newest_for_ref(&candidates, r, k, &zfs).map(|s| s.id.0.clone());
        assert_eq!(
            pick(main, SandboxStartingPointKind::CleanBuild).as_deref(),
            Some("new")
        );
        assert_eq!(
            pick(main, SandboxStartingPointKind::CleanClone).as_deref(),
            Some("clone")
        );
        assert_eq!(
            pick("refs/heads/nope", SandboxStartingPointKind::CleanBuild),
            None
        );
        // A commit selects the starting point made from it, with or without a recorded ref.
        assert_eq!(
            pick("c1", SandboxStartingPointKind::CleanBuild).as_deref(),
            Some("old")
        );
        let bare = vec![sp(
            "bare",
            StartingPointKind::CleanBuild,
            "c9",
            zfs.clone(),
            3,
        )];
        assert_eq!(
            select_newest_for_ref(&bare, "c9", SandboxStartingPointKind::CleanBuild, &zfs)
                .map(|s| s.id.0.as_str()),
            Some("bare")
        );
        assert!(
            select_newest_for_ref(&bare, main, SandboxStartingPointKind::CleanBuild, &zfs)
                .is_none()
        );
        // Different provider kinds never match.
        assert!(
            select_newest_for_ref(
                &candidates,
                main,
                SandboxStartingPointKind::CleanBuild,
                &SnapshotProviderKind::Btrfs
            )
            .is_none()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn echo_reports_requested_ref_commit_and_kind() {
        let s = with_ref(
            sp(
                "a",
                StartingPointKind::CleanBuild,
                "c1",
                SnapshotProviderKind::Zfs,
                2,
            ),
            "refs/heads/main",
            StartingPointExecutionEnvironment::local_host(),
        );
        let echo = resolved_from(&s, None);
        assert_eq!(echo.snapshot_id, "a");
        assert_eq!(echo.git_ref.as_deref(), Some("refs/heads/main"));
        assert_eq!(echo.kind, SandboxStartingPointKind::CleanBuild);
        assert_eq!(echo.source_commit, "c1");
        assert_eq!(echo.created_at, s.created_at);
        assert_eq!(
            resolved_from(&s, Some("main")).git_ref.as_deref(),
            Some("main")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_cow_providers_can_branch() {
        for k in [
            SnapshotProviderKind::AgentHarborFs,
            SnapshotProviderKind::Zfs,
            SnapshotProviderKind::Btrfs,
        ] {
            assert!(provider_kind_can_branch(&k));
        }
        for k in [
            SnapshotProviderKind::Git,
            SnapshotProviderKind::Auto,
            SnapshotProviderKind::Disable,
        ] {
            assert!(!provider_kind_can_branch(&k));
        }
    }
}

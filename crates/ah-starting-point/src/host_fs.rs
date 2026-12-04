// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Host-filesystem-backed `StartingPointProvider` implementation.
//!
//! [`HostFsStartingPointProvider`] is the primary production implementation
//! of the [`StartingPointProvider`] trait. It wraps a Layer 1
//! [`FsSnapshotProvider`] (ZFS, Btrfs, AgentHarborFS, or Git) and adds
//! repository + commit + build lifecycle semantics on top.
//!
//! # Milestone scope
//!
//! - **M4** (done): Struct definition, in-memory metadata store, type mapping
//!   functions, and partial trait implementation (metadata-level CRUD).
//! - **M5** (done): Full VCS cleanup for `create_clean_clone`, build execution
//!   for `create_clean_build`, real snapshot integration, and `snapshot_meta`
//!   round-tripping for provider-specific metadata.
//! - **M7 provider + CLI** (done): Tenant-scoped SQLite metadata for
//!   cross-restart durability, while retaining an explicit in-memory
//!   constructor for tests and injection.
//! - **M7 REST integration** (pending): The REST task executor still injects
//!   an in-memory stub provider until it has request-scoped tenant/provider
//!   construction.

use ah_process_output::ReliableOutput;
use ah_process_output::ReliableWaitWithOutput;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use std::path::Path;

use ah_domain_types::fs_snapshots::{SnapshotProviderKind, WorkingCopyMode};
use ah_domain_types::starting_point::{
    BuildConfig, StartingPoint, StartingPointArtifact, StartingPointId, StartingPointKind,
    StorageBackend, StorageStats,
};
use ah_fs_snapshots_traits::{FsSnapshotProvider, PreparedWorkspace, SnapshotOptions, SnapshotRef};
use ah_local_db::{
    CreateStartingPointArtifactParams, CreateStartingPointParams, Database,
    PersistedStartingPointBacking, StartingPointRecord, StartingPointStore, TenantContext,
};
// Consumed only by the `#[cfg(all(feature = "zfs", unix))]` ZFS starting-point
// path below, so importing them unconditionally trips `-D unused-imports`
// wherever that path is not compiled.
#[cfg(all(feature = "zfs", unix))]
use ah_local_db::{PublishZfsStartingPointClosure, ResourceIntent, ResourceIntentStore};
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use wait_timeout::ChildExt;

use crate::build_shell::BuildShell;
use crate::provider::StartingPointProvider;

const DEFAULT_GIT_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

fn git_command_timeout() -> Duration {
    std::env::var("AH_STARTING_POINT_GIT_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_GIT_COMMAND_TIMEOUT)
}

fn run_git_command(
    cwd: &std::path::Path,
    args: &[&str],
    operation: &str,
) -> Result<std::process::Output> {
    let timeout = git_command_timeout();
    let mut child = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .with_context(|| {
            format!(
                "failed to start git {operation} in workspace {}",
                cwd.display()
            )
        })?;

    match child
        .wait_timeout(timeout)
        .with_context(|| format!("failed to wait for git {operation}"))?
    {
        Some(_) => child
            .reliable_wait_with_output()
            .with_context(|| format!("failed to collect git {operation} output")),
        None => {
            let _ = child.kill();
            let output = child
                .reliable_wait_with_output()
                .with_context(|| format!("failed to collect timed-out git {operation} output"))?;
            bail!(
                "git {operation} timed out after {:?} in {}; stdout: {}; stderr: {}",
                timeout,
                cwd.display(),
                String::from_utf8_lossy(&output.stdout).trim(),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
    }
}

fn ensure_git_success(output: std::process::Output, operation: &str) -> Result<String> {
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    if output.status.success() {
        Ok(stdout)
    } else {
        bail!(
            "git {operation} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
    }
}

fn resolve_workspace_commit(cwd: &std::path::Path, commit: &str) -> Result<String> {
    let commit_object = format!("{commit}^{{commit}}");
    let output = run_git_command(
        cwd,
        &["rev-parse", "--verify", "--end-of-options", &commit_object],
        "rev-parse commit",
    )?;
    let resolved = ensure_git_success(output, "rev-parse commit")?;
    let resolved = resolved.trim();
    if resolved.is_empty() || !resolved.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("git rev-parse commit returned an invalid object id: {resolved:?}");
    }
    Ok(resolved.to_owned())
}

fn workspace_head_matches_commit(cwd: &std::path::Path, resolved_commit: &str) -> Result<bool> {
    let output = run_git_command(cwd, &["rev-parse", "HEAD"], "rev-parse HEAD")?;
    let head = ensure_git_success(output, "rev-parse HEAD")?;
    Ok(head.trim() == resolved_commit)
}

fn checkout_workspace_commit(cwd: &std::path::Path, commit: &str) -> Result<()> {
    let resolved_commit = resolve_workspace_commit(cwd, commit)?;
    if workspace_head_matches_commit(cwd, &resolved_commit)? {
        return Ok(());
    }

    let output = run_git_command(
        cwd,
        &["checkout", "--detach", "--force", &resolved_commit],
        "checkout",
    )?;
    ensure_git_success(output, "checkout").map(|_| ())
}

fn clean_workspace(cwd: &std::path::Path) -> Result<()> {
    let output = run_git_command(cwd, &["clean", "-fdx"], "clean")?;
    ensure_git_success(output, "clean").map(|_| ())
}

fn commit_distance_if_ancestor(
    repo: &Path,
    ancestor: &str,
    descendant: &str,
) -> Result<Option<u64>> {
    let output = run_git_command(
        repo,
        &["merge-base", "--is-ancestor", ancestor, descendant],
        "merge-base --is-ancestor",
    )?;

    if output.status.success() {
        let range = format!("{ancestor}..{descendant}");
        let count_output =
            run_git_command(repo, &["rev-list", "--count", &range], "rev-list --count")?;
        let count = ensure_git_success(count_output, "rev-list --count")?;
        let distance = count.trim().parse::<u64>().with_context(|| {
            format!(
                "git rev-list --count returned a non-integer distance for range {range:?}: {count:?}"
            )
        })?;
        return Ok(Some(distance));
    }

    if output.status.code() == Some(1) {
        return Ok(None);
    }

    bail!(
        "git merge-base --is-ancestor failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    )
}

fn finish_workspace_operation<T>(
    operation: Result<T>,
    cleanup: Result<()>,
    operation_name: &str,
) -> Result<T> {
    match (operation, cleanup) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), Ok(())) => Err(error.context(format!(
            "{operation_name} failed; temporary workspace cleaned up"
        ))),
        (Ok(_), Err(cleanup_error)) => Err(cleanup_error.context(format!(
            "{operation_name} succeeded but temporary workspace cleanup remains retryable"
        ))),
        (Err(error), Err(cleanup_error)) => Err(error.context(format!(
            "{operation_name} failed and temporary workspace cleanup remains retryable: {cleanup_error:#}"
        ))),
    }
}

#[cfg(all(feature = "zfs", unix))]
fn zfs_configured_builder_heartbeat_interval() -> Duration {
    std::env::var("AH_STARTING_POINT_ZFS_HEARTBEAT_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
        .unwrap_or_else(|| Duration::from_secs(30))
}

#[cfg(all(feature = "zfs", unix))]
fn zfs_builder_lease_ttl() -> Duration {
    std::env::var("AH_ZFS_LEASE_TTL_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
        .unwrap_or_else(|| Duration::from_secs(24 * 60 * 60))
}

#[cfg(all(feature = "zfs", unix))]
fn bounded_zfs_builder_heartbeat_interval(configured: Duration, lease_ttl: Duration) -> Duration {
    configured.min((lease_ttl / 3).max(Duration::from_millis(100)))
}

#[cfg(all(feature = "zfs", unix))]
struct ZfsIntentHeartbeat {
    shutdown: tokio::sync::oneshot::Sender<()>,
    task: tokio::task::JoinHandle<Result<()>>,
}

#[cfg(all(feature = "zfs", unix))]
impl ZfsIntentHeartbeat {
    fn start(
        store: ResourceIntentStore,
        provider: ah_fs_snapshots::ZfsProvider,
        intent: ResourceIntent,
        targets: Vec<String>,
    ) -> Self {
        let (shutdown, mut shutdown_rx) = tokio::sync::oneshot::channel();
        let lease_ttl = zfs_builder_lease_ttl();
        let heartbeat_interval = bounded_zfs_builder_heartbeat_interval(
            zfs_configured_builder_heartbeat_interval(),
            lease_ttl,
        );
        let task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(heartbeat_interval);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => return Ok(()),
                    _ = interval.tick() => {
                        let observed = store
                            .branch_last_seen(&intent.branch_id)
                            .await?
                            .ok_or_else(|| anyhow::anyhow!(
                                "ZFS starting-point operation branch '{}' vanished",
                                intent.branch_id
                            ))?;
                        let renewal_provider = provider.clone();
                        let renewal_targets = targets.clone();
                        let renewal_branch = intent.branch_id.clone();
                        let renewal_token = intent.idempotency_token.clone();
                        let renewed = store
                            .renew_if_intent_active_fenced(
                                &intent.id,
                                &intent.branch_id,
                                &observed,
                                move || async move {
                                    tokio::task::spawn_blocking(move || {
                                        renewal_provider
                                            .renew_workspace_lease(
                                                renewal_targets,
                                                &renewal_branch,
                                                &renewal_token,
                                                &HostFsStartingPointProvider::zfs_owner(),
                                                lease_ttl,
                                            )
                                            .map_err(|error| {
                                                ah_local_db::Error::generic(error.to_string())
                                            })
                                    })
                                    .await
                                    .map_err(|error| {
                                        ah_local_db::Error::generic(format!(
                                            "ZFS starting-point lease worker failed: {error}"
                                        ))
                                    })?
                                },
                            )
                            .await?;
                        if renewed.is_none()
                            || !store
                                .heartbeat_branch_if_intent_active(
                                    &intent.id,
                                    &intent.branch_id,
                                )
                                .await?
                        {
                            bail!(
                                "ZFS starting-point operation '{}' lost active ownership",
                                intent.id
                            );
                        }
                    }
                }
            }
        });
        Self { shutdown, task }
    }

    async fn stop(self) -> Result<()> {
        let _ = self.shutdown.send(());
        self.task
            .await
            .map_err(|error| anyhow::anyhow!("ZFS builder heartbeat task failed: {error}"))?
    }
}

#[cfg(all(feature = "zfs", unix))]
fn copy_workspace_contents(source: &Path, destination: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;

    let source = source
        .canonicalize()
        .with_context(|| format!("canonicalize source workspace {}", source.display()))?;
    let destination = destination.canonicalize().with_context(|| {
        format!(
            "canonicalize starting-point destination {}",
            destination.display()
        )
    })?;
    if !destination.is_dir() {
        bail!(
            "starting-point destination is not a directory: {}",
            destination.display()
        );
    }
    if std::fs::read_dir(&destination)
        .with_context(|| {
            format!(
                "inspect starting-point destination {}",
                destination.display()
            )
        })?
        .next()
        .is_some()
    {
        bail!(
            "refusing to populate non-empty starting-point dataset {}",
            destination.display()
        );
    }

    let source_device = std::fs::metadata(&source)
        .with_context(|| format!("inspect source workspace {}", source.display()))?
        .dev();
    for entry in std::fs::read_dir(&source)
        .with_context(|| format!("read source workspace {}", source.display()))?
    {
        let entry = entry.context("read source workspace entry")?;
        let entry_path = entry.path();
        if entry_path.canonicalize().is_ok_and(|canonical| canonical == destination) {
            continue;
        }
        let metadata = std::fs::symlink_metadata(&entry_path)
            .with_context(|| format!("inspect source entry {}", entry_path.display()))?;
        if metadata.is_dir() && metadata.dev() != source_device {
            continue;
        }
        let output = std::process::Command::new("cp")
            .args(["-a", "-x"])
            .arg(&entry_path)
            .arg(&destination)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .reliable_output()
            .with_context(|| {
                format!(
                    "copy source entry {} into starting-point dataset {}",
                    entry_path.display(),
                    destination.display()
                )
            })?;
        if !output.status.success() {
            bail!(
                "copy source entry {} into starting-point dataset failed: {}",
                entry_path.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Internal state
// ---------------------------------------------------------------------------

struct HostFsState {
    /// All known starting points, ordered by insertion time.
    starting_points: Vec<StartingPoint>,
}

// One per host-fs provider, built once: the size difference costs nothing.
// Allowed for clippy 1.94's large_enum_variant, which the pre-commit hook
// (touched packages and their dependents) met on the 0.6.18 hub hotfix line.
#[allow(clippy::large_enum_variant)]
enum HostFsMetadata {
    InMemory(Arc<Mutex<HostFsState>>),
    Persistent(StartingPointStore),
}

impl HostFsState {
    /// Create a new empty state.
    fn new() -> Self {
        Self {
            starting_points: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// HostFsStartingPointProvider
// ---------------------------------------------------------------------------

/// A [`StartingPointProvider`] backed by host filesystem snapshots.
///
/// This is the primary production implementation. It wraps a Layer 1
/// [`FsSnapshotProvider`] (ZFS, Btrfs, AgentHarborFS, or Git) and adds
/// repository + commit + build lifecycle semantics.
///
/// Production callers must use [`Self::persistent`] so metadata and cleanup
/// authority survive process restarts. [`Self::new`] is intentionally an
/// in-memory dependency-injection constructor.
pub struct HostFsStartingPointProvider {
    /// The Layer 1 filesystem snapshot provider.
    fs_provider: Box<dyn FsSnapshotProvider>,
    metadata: HostFsMetadata,
    /// Monotonic counter for generating unique starting point IDs.
    /// Lives outside the Mutex to allow lock-free ID generation.
    next_id: AtomicU64,
    /// Interpreter used for the `build-command` string, resolved from the
    /// merged `command-execution-shell*` configuration by the caller that owns
    /// that configuration (see [`Self::with_command_shell`]).
    ///
    /// `None` means "no caller supplied one", in which case the interpreter is
    /// resolved per build from the environment layer of the same keys plus the
    /// platform default. It is deliberately provider-scoped rather than part of
    /// [`BuildConfig`]: the interpreter is a property of the host and its
    /// deployment, not of a build request, so it must never be settable by a
    /// tenant-supplied REST payload.
    command_shell: Option<BuildShell>,
}

impl HostFsStartingPointProvider {
    /// Capture `workspace` as a snapshot that `--from-snapshot <id>` resolves
    /// (the local form of `ah snapshot create`, `specs/CLI/snapshot.md`
    /// § `ah snapshot`).
    ///
    /// It is a dirty starting point (the working copy as it is), captured
    /// through the same provider path as [`StartingPointProvider::capture_dirty`]
    /// (a durable retained snapshot on ZFS), whose snapshot metadata also
    /// carries `meta` — the branch the snapshot was taken of and its name.
    pub async fn capture_snapshot(
        &self,
        workspace: &PreparedWorkspace,
        meta: std::collections::HashMap<String, String>,
    ) -> Result<StartingPoint> {
        let id = self.next_id();
        let mut snap = self
            .snapshot_provider_workspace(
                workspace,
                &format!("dirty-{}", id.as_str()),
                SnapshotOptions::default(),
            )
            .await
            .context("failed to snapshot workspace")?;
        snap.meta.extend(meta);
        let repo_url = workspace.exec_path.display().to_string();
        let sp = snapshot_ref_to_starting_point(
            id,
            &snap,
            &repo_url,
            "dirty-capture",
            StartingPointKind::Dirty,
        );
        self.insert(sp).await
    }

    /// Create an in-memory provider wrapping the given Layer 1 provider.
    ///
    /// This constructor never survives a process restart. It is intended for
    /// tests and callers that explicitly own a transient metadata lifecycle;
    /// production code must use [`Self::persistent`].
    pub fn new(fs_provider: Box<dyn FsSnapshotProvider>) -> Self {
        Self {
            fs_provider,
            metadata: HostFsMetadata::InMemory(Arc::new(Mutex::new(HostFsState::new()))),
            next_id: AtomicU64::new(1),
            command_shell: None,
        }
    }

    /// Create a durable provider whose metadata survives process restarts.
    ///
    /// The caller must supply the database and tenant authority for the
    /// surrounding request or CLI operation. REST integrations must construct
    /// this provider with request-scoped tenant authority rather than sharing a
    /// default-tenant instance across requests.
    pub fn persistent(
        fs_provider: Box<dyn FsSnapshotProvider>,
        database: &Database,
        tenant: &TenantContext,
    ) -> Self {
        Self {
            fs_provider,
            metadata: HostFsMetadata::Persistent(StartingPointStore::for_database(
                database, tenant,
            )),
            next_id: AtomicU64::new(1),
            command_shell: None,
        }
    }

    /// Pin the interpreter used to run `build-command`, as resolved from the
    /// merged `command-execution-shell*` configuration.
    ///
    /// Callers that load configuration (the CLI, the REST server) resolve the
    /// key family once and hand the result here. Callers that do not leave it
    /// unset and get the environment-plus-platform-default resolution.
    #[must_use]
    pub fn with_command_shell(mut self, shell: BuildShell) -> Self {
        self.command_shell = Some(shell);
        self
    }

    /// The interpreter to run `build-command` under.
    ///
    /// Falls back to [`BuildShell::resolve`] when no caller supplied one, so
    /// the `AH_COMMAND_EXECUTION_SHELL*` environment layer still applies to
    /// providers constructed without configuration.
    fn command_shell(&self) -> BuildShell {
        self.command_shell.clone().unwrap_or_else(BuildShell::resolve)
    }

    fn internal_branch_mode(&self) -> WorkingCopyMode {
        match self.fs_provider.kind() {
            SnapshotProviderKind::Git => WorkingCopyMode::Worktree,
            _ => WorkingCopyMode::CowOverlay,
        }
    }

    #[cfg(all(feature = "zfs", unix))]
    fn zfs_owner() -> String {
        std::env::var("AH_DEPLOYMENT_ID").unwrap_or_else(|_| "ah-local".to_string())
    }

    #[cfg(all(feature = "zfs", unix))]
    fn persistent_store(&self) -> Result<&StartingPointStore> {
        match &self.metadata {
            HostFsMetadata::Persistent(store) => Ok(store),
            HostFsMetadata::InMemory(_) => bail!(
                "production ZFS starting-point operations require durable tenant-scoped metadata"
            ),
        }
    }

    #[cfg(all(feature = "zfs", unix))]
    fn zfs_resource_store(&self) -> Result<ResourceIntentStore> {
        Ok(self.persistent_store()?.resource_intent_store())
    }

    #[cfg(all(feature = "zfs", unix))]
    fn next_zfs_workspace_identity(&self, role: &str) -> (String, String) {
        let operation_id = ah_fs_snapshots::generate_unique_id();
        let branch_id = format!("starting-point-{role}-{operation_id}");
        let token = format!("zfs-workspace:{branch_id}");
        (branch_id, token)
    }

    #[cfg(all(feature = "zfs", unix))]
    async fn allocate_zfs_starting_point_candidate(
        &self,
        storage_root: &Path,
        id: &StartingPointId,
        label: &str,
    ) -> Result<(
        ah_fs_snapshots::ZfsProvider,
        ah_fs_snapshots::ZfsStartingPointPlan,
        ResourceIntent,
        PreparedWorkspace,
        ZfsIntentHeartbeat,
    )> {
        let provider = ah_fs_snapshots::ZfsProvider::new();
        let operation_id = ah_fs_snapshots::generate_unique_id();
        let plan = provider
            .plan_starting_point(storage_root, Some(label), &operation_id)
            .context("plan independent ZFS starting-point closure")?;
        let intent_plan = plan.intent_plan()?;
        let metadata = self.persistent_store()?;
        let resources = metadata.resource_intent_store();

        resources.ensure_branch(plan.branch_id()).await.with_context(|| {
            format!(
                "commit durable branch '{}' before ZFS starting-point allocation",
                plan.branch_id()
            )
        })?;
        let candidate = metadata
            .commit_zfs_candidate(&intent_plan)
            .await
            .with_context(|| format!("commit write-ahead ZFS candidate for {id}"))?;
        let workspace = provider
            .allocate_starting_point_after_candidate(&plan, &candidate, WorkingCopyMode::CowOverlay)
            .await
            .with_context(|| format!("allocate ZFS candidate dataset for {id}"))?;
        let heartbeat = ZfsIntentHeartbeat::start(
            resources,
            provider.clone(),
            candidate.clone(),
            vec![plan.dataset().to_string()],
        );
        Ok((provider, plan, candidate, workspace, heartbeat))
    }

    #[cfg(all(feature = "zfs", unix))]
    async fn publish_zfs_starting_point(
        &self,
        starting_point: &StartingPoint,
        plan: &ah_fs_snapshots::ZfsStartingPointPlan,
        candidate: &ResourceIntent,
    ) -> Result<StartingPoint> {
        let params = starting_point_create_params(starting_point)?;
        let authority = PublishZfsStartingPointClosure {
            intent_id: candidate.id.clone(),
            branch_id: plan.branch_id().to_string(),
            idempotency_token: plan.idempotency_token().to_string(),
            closure: plan.closure().clone(),
        };
        self.persistent_store()?
            .publish_zfs_closure(&params, starting_point.created_at, &authority)
            .await
            .with_context(|| {
                format!(
                    "atomically publish ZFS starting point {} and its exact closure",
                    starting_point.id
                )
            })?;
        Ok(starting_point.clone())
    }

    #[cfg(all(feature = "zfs", unix))]
    fn zfs_starting_point_closure(
        starting_point: &StartingPoint,
    ) -> Result<Option<ah_local_db::ZfsStartingPointClosureIdentity>> {
        let snapshot = reconstruct_snapshot_ref(starting_point);
        if snapshot.provider != SnapshotProviderKind::Zfs
            || snapshot.meta.get("zfs_starting_point_closure").map(String::as_str) != Some("v1")
        {
            return Ok(None);
        }
        let dataset =
            snapshot.meta.get("dataset").filter(|dataset| !dataset.is_empty()).ok_or_else(
                || anyhow::anyhow!("ZFS starting-point closure metadata has no dataset"),
            )?;
        Ok(Some(
            ah_local_db::ZfsStartingPointClosureIdentity::new(dataset, &snapshot.id)
                .context("validate persisted ZFS starting-point closure")?,
        ))
    }

    #[cfg(all(feature = "zfs", unix))]
    async fn delete_zfs_starting_point_closure(
        &self,
        id: &StartingPointId,
        closure: ah_local_db::ZfsStartingPointClosureIdentity,
    ) -> Result<()> {
        let store = self.persistent_store()?;
        let claim = store
            .claim_zfs_closure_for_delete(id.as_str(), &closure)
            .await
            .with_context(|| format!("claim exact ZFS closure for starting point {id}"))?
            .ok_or_else(|| anyhow::anyhow!("starting point is in use or already deleting: {id}"))?;
        let provider = ah_fs_snapshots::ZfsProvider::new();
        let deletion = tokio::task::spawn_blocking({
            let provider = provider.clone();
            let claim = claim.clone();
            move || {
                provider
                    .delete_starting_point_closure_exact(
                        &claim.closure,
                        &claim.branch_id,
                        &claim.idempotency_token,
                    )
                    .map_err(anyhow::Error::from)?;
                provider
                    .confirm_starting_point_closure_absent_exact(
                        &claim.closure,
                        &claim.branch_id,
                        &claim.idempotency_token,
                    )
                    .map_err(anyhow::Error::from)
            }
        })
        .await
        .map_err(|error| anyhow::anyhow!("ZFS starting-point cleanup worker failed: {error}"))?;

        let confirmed_absent = match deletion {
            Ok(confirmed_absent) => confirmed_absent,
            Err(error) => {
                let restored =
                    store.restore_gc_claim(id.as_str(), &claim.claim_token).await.with_context(
                        || format!("restore ZFS starting-point deletion claim for {id}"),
                    )?;
                if !restored {
                    bail!(
                        "failed to restore exact deletion authority for ZFS starting point {id}: {error:#}"
                    );
                }
                return Err(error)
                    .with_context(|| format!("delete exact ZFS closure for starting point {id}"));
            }
        };

        if let Err(error) =
            store.finalize_zfs_closure_delete(id.as_str(), &claim, confirmed_absent).await
        {
            let restored =
                store.restore_gc_claim(id.as_str(), &claim.claim_token).await.with_context(
                    || format!("restore ZFS deletion claim after finalization failure for {id}"),
                )?;
            if !restored {
                bail!(
                    "ZFS closure for {id} is absent but exact metadata deletion authority could not be restored after finalization failed: {error}"
                );
            }
            return Err(anyhow::Error::from(error))
                .with_context(|| format!("finalize exact ZFS closure deletion for {id}"));
        }
        Ok(())
    }

    async fn prepare_provider_workspace(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        #[cfg(all(feature = "zfs", unix))]
        if self.fs_provider.kind() == SnapshotProviderKind::Zfs {
            let provider = ah_fs_snapshots::ZfsProvider::new();
            let (branch_id, token) = self.next_zfs_workspace_identity("create");
            let plan = provider
                .plan_writable_workspace(repo, &branch_id, &token, &Self::zfs_owner())
                .context("plan starting-point ZFS workspace")?;
            let store = self.zfs_resource_store()?;
            return provider
                .allocate_plan_after_intent(&store, &plan, mode)
                .await
                .map(|(workspace, _intent)| workspace)
                .context("allocate starting-point ZFS workspace after durable intent");
        }

        self.fs_provider
            .prepare_writable_workspace(repo, mode)
            .map_err(anyhow::Error::from)
    }

    async fn branch_provider_snapshot(
        &self,
        snapshot: &SnapshotRef,
        mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        #[cfg(all(feature = "zfs", unix))]
        if self.fs_provider.kind() == SnapshotProviderKind::Zfs {
            return self
                .branch_zfs_snapshot_with_intent(snapshot, mode)
                .await
                .map(|(workspace, _, _)| workspace);
        }

        self.fs_provider
            .branch_from_snapshot(snapshot, mode)
            .map_err(anyhow::Error::from)
    }

    #[cfg(all(feature = "zfs", unix))]
    async fn branch_zfs_snapshot_with_intent(
        &self,
        snapshot: &SnapshotRef,
        mode: WorkingCopyMode,
    ) -> Result<(
        PreparedWorkspace,
        ah_fs_snapshots::ZfsWorkspaceAllocationPlan,
        ResourceIntent,
    )> {
        let provider = ah_fs_snapshots::ZfsProvider::new();
        let (branch_id, token) = self.next_zfs_workspace_identity("restore");
        let plan = provider
            .plan_branch_from_snapshot(snapshot, &branch_id, &token, &Self::zfs_owner())
            .context("plan starting-point ZFS restore workspace")?;
        let store = self.zfs_resource_store()?;
        let (workspace, intent) = provider
            .allocate_plan_after_intent(&store, &plan, mode)
            .await
            .context("allocate starting-point ZFS restore after durable intent")?;
        Ok((workspace, plan, intent))
    }

    async fn snapshot_provider_workspace(
        &self,
        workspace: &PreparedWorkspace,
        label: &str,
        options: SnapshotOptions,
    ) -> Result<SnapshotRef> {
        #[cfg(all(feature = "zfs", unix))]
        if self.fs_provider.kind() == SnapshotProviderKind::Zfs {
            let provider = ah_fs_snapshots::ZfsProvider::new();
            let operation_id = ah_fs_snapshots::generate_unique_id();
            let plan = provider
                .plan_retained_snapshot(workspace, Some(label), &operation_id)
                .context("plan retained starting-point ZFS snapshot")?;
            let store = self.zfs_resource_store()?;
            return provider
                .allocate_retained_snapshot_after_intent(&store, &plan)
                .await
                .map(|(snapshot, _intent)| snapshot)
                .context("allocate retained starting-point ZFS snapshot after durable intent");
        }

        self.fs_provider
            .snapshot_now_with_options(workspace, Some(label), options.retained())
            .map_err(anyhow::Error::from)
    }

    async fn cleanup_provider_workspace(&self, workspace: &PreparedWorkspace) -> Result<()> {
        #[cfg(all(feature = "zfs", unix))]
        if workspace.provider == SnapshotProviderKind::Zfs {
            let store = self.zfs_resource_store()?;
            ah_fs_snapshots::ZfsProvider::new()
                .cleanup_workspace_after_intent(&store, &workspace.cleanup_token)
                .await
                .context("close starting-point ZFS workspace intent")?;
            return Ok(());
        }

        self.fs_provider.cleanup(&workspace.cleanup_token).map_err(anyhow::Error::from)
    }

    async fn delete_provider_snapshot(&self, snapshot: &SnapshotRef) -> Result<()> {
        #[cfg(all(feature = "zfs", unix))]
        if snapshot.provider == SnapshotProviderKind::Zfs {
            let store = self.zfs_resource_store()?;
            ah_fs_snapshots::ZfsProvider::new()
                .delete_retained_snapshot_after_intent(&store, snapshot)
                .await
                .context("delete retained starting-point ZFS snapshot")?;
            return Ok(());
        }

        self.fs_provider.delete_retained_snapshot(snapshot).map_err(anyhow::Error::from)
    }

    /// Generate the next unique starting point ID.
    ///
    /// Include wall-clock nanoseconds so IDs remain collision-resistant across
    /// separate CLI processes once starting-point metadata is persisted.
    fn next_id(&self) -> StartingPointId {
        let n = self.next_id.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        StartingPointId::new(format!("sp-host-{nanos:x}-{n}"))
    }

    async fn insert(&self, sp: StartingPoint) -> Result<StartingPoint> {
        match &self.metadata {
            HostFsMetadata::InMemory(state) => {
                state
                    .lock()
                    .map_err(|e| anyhow::anyhow!("lock poisoned: {e}"))?
                    .starting_points
                    .push(sp.clone());
            }
            HostFsMetadata::Persistent(store) => {
                let persistence = async {
                    let params = starting_point_create_params(&sp)?;
                    store
                        .insert_with_created_at(&params, sp.created_at)
                        .await
                        .with_context(|| format!("persist starting point {}", sp.id))?;
                    Ok::<(), anyhow::Error>(())
                }
                .await;
                if let Err(error) = persistence {
                    let snapshot = reconstruct_snapshot_ref(&sp);
                    return match self.delete_provider_snapshot(&snapshot).await {
                        Ok(()) => Err(error.context(format!(
                            "starting point {} was not published; backing snapshot reclaimed",
                            sp.id
                        ))),
                        Err(cleanup_error) => Err(error.context(format!(
                            "starting point {} was not published and backing snapshot cleanup failed: {cleanup_error:#}",
                            sp.id
                        ))),
                    };
                }
            }
        }
        Ok(sp)
    }

    async fn all_starting_points(&self) -> Result<Vec<StartingPoint>> {
        match &self.metadata {
            HostFsMetadata::InMemory(state) => Ok(state
                .lock()
                .map_err(|e| anyhow::anyhow!("lock poisoned: {e}"))?
                .starting_points
                .clone()),
            HostFsMetadata::Persistent(store) => {
                let records = store.list_all().await.context("list persistent starting points")?;
                let mut starting_points = Vec::with_capacity(records.len());
                for record in records {
                    if let Some(starting_point) = filesystem_starting_point_from_record(record)? {
                        starting_points.push(starting_point);
                    }
                }
                Ok(starting_points)
            }
        }
    }

    #[cfg(all(feature = "zfs", unix))]
    async fn create_clean_clone_zfs(&self, repo_url: &str, commit: &str) -> Result<StartingPoint> {
        let start = std::time::Instant::now();
        let id = self.next_id();
        let repo_path = Path::new(repo_url);
        let (provider, plan, candidate, workspace, heartbeat) = self
            .allocate_zfs_starting_point_candidate(
                repo_path,
                &id,
                &format!("clean-clone-{}", id.as_str()),
            )
            .await?;

        let operation = async {
            let source = repo_path.to_path_buf();
            let destination = workspace.exec_path.clone();
            let commit = commit.to_string();
            tokio::task::spawn_blocking(move || {
                copy_workspace_contents(&source, &destination)?;
                checkout_workspace_commit(&destination, &commit)
                    .with_context(|| format!("git checkout failed for commit {commit}"))?;
                clean_workspace(&destination).context("git clean failed")
            })
            .await
            .map_err(|error| anyhow::anyhow!("clean-clone population worker failed: {error}"))??;
            provider
                .snapshot_starting_point_candidate(&plan, &candidate, &workspace)
                .await
                .context("snapshot independent clean-clone ZFS closure")
        }
        .await;
        let heartbeat_result = heartbeat.stop().await;
        let snap = match (operation, heartbeat_result) {
            (Ok(snapshot), Ok(())) => snapshot,
            (Err(error), Ok(())) => {
                return Err(error).context(
                    "clean-clone candidate remains discoverable for exact crash recovery",
                );
            }
            (Ok(_), Err(error)) => {
                return Err(error)
                    .context("clean-clone builder heartbeat failed before atomic publication");
            }
            (Err(error), Err(heartbeat_error)) => {
                return Err(error).context(format!(
                    "clean-clone candidate remains recoverable; builder heartbeat also failed: {heartbeat_error:#}"
                ));
            }
        };

        let starting_point = completed_starting_point_from_snapshot(
            id,
            &snap,
            repo_url,
            commit,
            StartingPointKind::CleanClone,
            start.elapsed(),
        );
        self.publish_zfs_starting_point(&starting_point, &plan, &candidate).await
    }

    #[cfg(all(feature = "zfs", unix))]
    async fn create_clean_build_zfs(
        &self,
        repo_url: &str,
        commit: &str,
        build_config: &BuildConfig,
    ) -> Result<StartingPoint> {
        let start = std::time::Instant::now();
        let id = self.next_id();
        let repo_path = Path::new(repo_url);
        let base = if let Some(clean_clone) = self.clean_clone_for_commit(repo_url, commit).await? {
            clean_clone
        } else if let Some(clean_build) =
            self.best_incremental_clean_build(repo_url, commit, repo_path).await?
        {
            clean_build
        } else {
            self.create_clean_clone_zfs(repo_url, commit).await?
        };

        let (provider, plan, candidate, workspace, heartbeat) = self
            .allocate_zfs_starting_point_candidate(
                repo_path,
                &id,
                &format!("clean-build-{}", id.as_str()),
            )
            .await?;
        let base_snapshot = reconstruct_snapshot_ref(&base);
        let (source_workspace, source_plan, source_intent) = match self
            .branch_zfs_snapshot_with_intent(&base_snapshot, self.internal_branch_mode())
            .await
        {
            Ok(workspace) => workspace,
            Err(error) => {
                let heartbeat_error = heartbeat.stop().await.err();
                return match heartbeat_error {
                    Some(heartbeat_error) => Err(error).context(format!(
                        "failed to restore clean-build base; candidate remains recoverable and heartbeat failed: {heartbeat_error:#}"
                    )),
                    None => Err(error).context(
                        "failed to restore clean-build base; candidate remains recoverable",
                    ),
                };
            }
        };
        let source_heartbeat = ZfsIntentHeartbeat::start(
            self.zfs_resource_store()?,
            ah_fs_snapshots::ZfsProvider::new(),
            source_intent,
            source_plan.targets(),
        );

        let operation = async {
            let source = source_workspace.exec_path.clone();
            let destination = workspace.exec_path.clone();
            let commit = commit.to_string();
            let build_config = build_config.clone();
            // The interpreter is chosen by `BuildShell` from the
            // `command-execution-shell*` configuration, never hardcoded here —
            // see `crate::build_shell` for the contract.
            let shell = self.command_shell();
            tokio::task::spawn_blocking(move || {
                copy_workspace_contents(&source, &destination)?;
                checkout_workspace_commit(&destination, &commit)
                    .with_context(|| format!("git checkout failed for commit {commit}"))?;
                if !build_config.build_command.is_empty() {
                    let mut command = shell.command(&build_config.build_command);
                    command
                        .current_dir(&destination)
                        .stdout(std::process::Stdio::piped())
                        .stderr(std::process::Stdio::piped());
                    for (key, value) in &build_config.env {
                        command.env(key, value);
                    }
                    let output = command.reliable_output().with_context(|| {
                        format!(
                            "failed to run build command via {}. {}",
                            shell.describe(),
                            shell.hint()
                        )
                    })?;
                    if !output.status.success() {
                        bail!(
                            "build command failed under {}: {}\n{}",
                            shell.describe(),
                            String::from_utf8_lossy(&output.stderr),
                            shell.hint()
                        );
                    }
                }
                Ok::<(), anyhow::Error>(())
            })
            .await
            .map_err(|error| anyhow::anyhow!("clean-build population worker failed: {error}"))??;
            provider
                .snapshot_starting_point_candidate(&plan, &candidate, &workspace)
                .await
                .context("snapshot independent clean-build ZFS closure")
        }
        .await;
        let heartbeat_result = heartbeat.stop().await;
        let source_heartbeat_result = source_heartbeat.stop().await;
        let source_cleanup = self.cleanup_provider_workspace(&source_workspace).await;
        let snap = match (
            operation,
            heartbeat_result,
            source_heartbeat_result,
            source_cleanup,
        ) {
            (Ok(snapshot), Ok(()), Ok(()), Ok(())) => snapshot,
            (operation, heartbeat, source_heartbeat, cleanup) => {
                let mut failures = Vec::new();
                if let Err(error) = operation {
                    failures.push(format!("build/snapshot failed: {error:#}"));
                }
                if let Err(error) = heartbeat {
                    failures.push(format!("builder heartbeat failed: {error:#}"));
                }
                if let Err(error) = source_heartbeat {
                    failures.push(format!("restored base heartbeat failed: {error:#}"));
                }
                if let Err(error) = cleanup {
                    failures.push(format!("restored base cleanup failed: {error:#}"));
                }
                bail!(
                    "clean-build candidate remains discoverable and unpublished: {}",
                    failures.join("; ")
                );
            }
        };

        let starting_point = completed_starting_point_from_snapshot(
            id,
            &snap,
            repo_url,
            commit,
            StartingPointKind::CleanBuild,
            start.elapsed(),
        );
        self.publish_zfs_starting_point(&starting_point, &plan, &candidate).await
    }

    async fn clean_clone_for_commit(
        &self,
        repo_url: &str,
        commit: &str,
    ) -> Result<Option<StartingPoint>> {
        let mut matched: Vec<StartingPoint> = self
            .all_starting_points()
            .await?
            .into_iter()
            .filter(|sp| {
                sp.repo_url == repo_url
                    && sp.base_commit == commit
                    && sp.kind == StartingPointKind::CleanClone
            })
            .collect();
        matched.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(matched.into_iter().next())
    }

    async fn best_incremental_clean_build(
        &self,
        repo_url: &str,
        commit: &str,
        repo_path: &Path,
    ) -> Result<Option<StartingPoint>> {
        let candidates: Vec<StartingPoint> = self
            .all_starting_points()
            .await?
            .into_iter()
            .filter(|sp| sp.repo_url == repo_url && sp.kind == StartingPointKind::CleanBuild)
            .collect();

        let mut best: Option<(u64, chrono::DateTime<chrono::Utc>, StartingPoint)> = None;
        for candidate in candidates {
            let Some(distance) =
                commit_distance_if_ancestor(repo_path, &candidate.base_commit, commit)?
            else {
                continue;
            };
            let replace = match &best {
                None => true,
                Some((best_distance, best_created_at, _)) => {
                    distance < *best_distance
                        || (distance == *best_distance && candidate.created_at > *best_created_at)
                }
            };
            if replace {
                best = Some((distance, candidate.created_at, candidate));
            }
        }

        Ok(best.map(|(_, _, sp)| sp))
    }
}

// ---------------------------------------------------------------------------
// Type mapping: Layer 1 (FsSnapshotProvider) <-> Layer 2 (StartingPointProvider)
// ---------------------------------------------------------------------------

/// Convert a Layer 1 [`SnapshotRef`] to a Layer 2 [`StartingPoint`].
///
/// Used when creating starting points from filesystem snapshots. The caller
/// must supply the repository URL, commit hash, and kind because these are
/// Layer 2 concepts that do not exist in the Layer 1 snapshot model.
///
/// The generated [`StartingPointId`] is derived from the snapshot's opaque
/// `id` field with a `sp-` prefix to make the provenance clear.
fn snapshot_ref_to_starting_point(
    id: StartingPointId,
    snap: &SnapshotRef,
    repo_url: &str,
    commit: &str,
    kind: StartingPointKind,
) -> StartingPoint {
    let created_at = chrono::Utc::now();
    StartingPoint {
        id,
        kind,
        repo_url: repo_url.to_owned(),
        base_commit: commit.to_owned(),
        working_copy_patch: None,
        storage: StorageBackend::FsSnapshot {
            snapshot_id: snap.id.clone(),
            provider_kind: snap.provider.clone(),
            snapshot_meta: snap.meta.clone(),
        },
        artifact: Some(StartingPointArtifact::filesystem_snapshot(
            snap.id.clone(),
            snap.provider.clone(),
            &snap.meta,
            commit.to_owned(),
            0,
            Duration::ZERO,
            created_at,
        )),
        created_at,
        // Disk usage is not known at creation time; will be populated
        // by Layer 1 queries in a future milestone.
        disk_usage_bytes: 0,
        creation_duration: Duration::ZERO,
        last_used_at: None,
        use_count: 0,
    }
}

// Both call sites are `#[cfg(all(feature = "zfs", unix))]`, so this is dead
// wherever that path is not compiled. Gate it to match its callers rather
// than silencing the lint.
#[cfg(all(feature = "zfs", unix))]
fn completed_starting_point_from_snapshot(
    id: StartingPointId,
    snap: &SnapshotRef,
    repo_url: &str,
    commit: &str,
    kind: StartingPointKind,
    creation_duration: Duration,
) -> StartingPoint {
    let created_at = chrono::Utc::now();
    StartingPoint {
        id,
        kind,
        repo_url: repo_url.to_owned(),
        base_commit: commit.to_owned(),
        working_copy_patch: None,
        storage: StorageBackend::FsSnapshot {
            snapshot_id: snap.id.clone(),
            provider_kind: snap.provider.clone(),
            snapshot_meta: snap.meta.clone(),
        },
        artifact: Some(StartingPointArtifact::filesystem_snapshot(
            snap.id.clone(),
            snap.provider.clone(),
            &snap.meta,
            commit.to_owned(),
            0,
            creation_duration,
            created_at,
        )),
        created_at,
        disk_usage_bytes: 0,
        creation_duration,
        last_used_at: None,
        use_count: 0,
    }
}

/// Extract the Layer 1 snapshot ID from a Layer 2 [`StartingPoint`].
///
/// Returns the `snapshot_id` stored in the [`StorageBackend::FsSnapshot`]
/// variant. Panics if the storage backend is not `FsSnapshot` — this is an
/// internal invariant: `HostFsStartingPointProvider` only creates starting
/// points with `FsSnapshot` storage.
fn starting_point_snapshot_id(sp: &StartingPoint) -> &str {
    match &sp.storage {
        StorageBackend::FsSnapshot { snapshot_id, .. } => snapshot_id,
    }
}

/// Reconstruct a Layer 1 [`SnapshotRef`] from a [`StartingPoint`]'s storage
/// metadata.
///
/// This is the inverse of the metadata stored by `snapshot_ref_to_starting_point`
/// and the inline `StorageBackend::FsSnapshot` construction in the `create_*`
/// methods. The `snapshot_meta` field carries provider-specific metadata
/// (e.g. the Git provider's `shadow_repo` path) that is required to perform
/// `branch_from_snapshot()`.
fn reconstruct_snapshot_ref(sp: &StartingPoint) -> SnapshotRef {
    match &sp.storage {
        StorageBackend::FsSnapshot {
            snapshot_id,
            provider_kind,
            snapshot_meta,
        } => SnapshotRef {
            id: snapshot_id.clone(),
            label: None,
            provider: provider_kind.clone(),
            meta: snapshot_meta.clone(),
        },
    }
}

fn starting_point_kind_name(kind: StartingPointKind) -> &'static str {
    match kind {
        StartingPointKind::CleanClone => "clean-clone",
        StartingPointKind::CleanBuild => "clean-build",
        StartingPointKind::Dirty => "dirty",
    }
}

fn parse_starting_point_kind(kind: &str) -> Result<StartingPointKind> {
    match kind {
        "clean-clone" => Ok(StartingPointKind::CleanClone),
        "clean-build" => Ok(StartingPointKind::CleanBuild),
        "dirty" => Ok(StartingPointKind::Dirty),
        other => bail!("unknown persisted starting point kind {other:?}"),
    }
}

fn starting_point_artifact_params(
    starting_point: &StartingPoint,
) -> Result<Option<CreateStartingPointArtifactParams>> {
    let Some(artifact) = starting_point.artifact_or_derived() else {
        return Ok(None);
    };
    Ok(Some(CreateStartingPointArtifactParams {
        artifact_json: serde_json::to_string(&artifact)
            .context("serialize starting point artifact")?,
        artifact_kind: artifact.kind.as_str().to_string(),
        artifact_identity: artifact.id.as_str().to_string(),
        parent_artifact_identity: artifact.parent_layer.as_ref().map(|id| id.as_str().to_string()),
        recipe_cache_key: artifact.recipe_cache_key.clone(),
        resolved_source_commit: artifact.resolved_source_commit.clone(),
        source_ref: artifact.source_ref.clone(),
        execution_environment_json: serde_json::to_string(&artifact.execution_environment)
            .context("serialize starting point execution environment")?,
        architecture_json: serde_json::to_string(&artifact.architecture)
            .context("serialize starting point architecture")?,
        provider_artifact_ref_json: serde_json::to_string(&artifact.provider_native_artifact_ref)
            .context(
            "serialize starting point provider artifact reference",
        )?,
        artifact_size_bytes: checked_i64_from_u64(
            artifact.size_bytes,
            "artifact size",
            starting_point.id.as_str(),
        )?,
        artifact_build_duration_ms: checked_i64_from_u128(
            artifact.build_duration.as_millis(),
            "artifact build duration",
            starting_point.id.as_str(),
        )?,
        artifact_created_at: artifact.created_at.to_rfc3339(),
        artifact_last_used_at: artifact.last_used_at.map(|used_at| used_at.to_rfc3339()),
        artifact_use_count: checked_i64_from_u64(
            artifact.use_count,
            "artifact use count",
            starting_point.id.as_str(),
        )?,
        retention_class: artifact.retention_class.as_str().to_string(),
    }))
}

fn starting_point_create_params(
    starting_point: &StartingPoint,
) -> Result<CreateStartingPointParams> {
    Ok(CreateStartingPointParams {
        id: Some(starting_point.id.as_str().to_string()),
        kind: starting_point_kind_name(starting_point.kind).to_string(),
        repo_url: starting_point.repo_url.clone(),
        base_commit: starting_point.base_commit.clone(),
        working_copy_patch: starting_point.working_copy_patch.clone(),
        storage_json: serde_json::to_string(&starting_point.storage)
            .context("serialize starting point storage")?,
        disk_usage_bytes: checked_i64_from_u64(
            starting_point.disk_usage_bytes,
            "disk usage",
            starting_point.id.as_str(),
        )?,
        creation_duration_ms: checked_i64_from_u128(
            starting_point.creation_duration.as_millis(),
            "creation duration",
            starting_point.id.as_str(),
        )?,
        artifact: starting_point_artifact_params(starting_point)?,
    })
}

fn checked_i64_from_u64(value: u64, field: &str, id: &str) -> Result<i64> {
    i64::try_from(value).with_context(|| {
        format!("starting point {id} has {field} outside SQLite i64 range: {value}")
    })
}

fn checked_i64_from_u128(value: u128, field: &str, id: &str) -> Result<i64> {
    i64::try_from(value).with_context(|| {
        format!("starting point {id} has {field} outside SQLite i64 range: {value}")
    })
}

fn nonnegative_u64(value: i64, field: &str, id: &str) -> Result<u64> {
    u64::try_from(value)
        .with_context(|| format!("starting point {id} has negative {field}: {value}"))
}

fn filesystem_starting_point_from_record(
    record: StartingPointRecord,
) -> Result<Option<StartingPoint>> {
    match record
        .parse_persisted_backing()
        .with_context(|| format!("validate backing for starting point {}", record.id))?
    {
        PersistedStartingPointBacking::Filesystem(_) => {
            starting_point_from_record(record).map(Some)
        }
        PersistedStartingPointBacking::ImageArtifact { .. } => Ok(None),
    }
}

fn starting_point_from_record(record: StartingPointRecord) -> Result<StartingPoint> {
    let created_at = chrono::DateTime::parse_from_rfc3339(&record.created_at)
        .with_context(|| format!("parse created_at for starting point {}", record.id))?
        .with_timezone(&chrono::Utc);
    let last_used_at = record
        .last_used_at
        .as_deref()
        .map(chrono::DateTime::parse_from_rfc3339)
        .transpose()
        .with_context(|| format!("parse last_used_at for starting point {}", record.id))?
        .map(|value| value.with_timezone(&chrono::Utc));
    let artifact = record
        .artifact_json
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .with_context(|| format!("parse artifact for starting point {}", record.id))?;
    Ok(StartingPoint {
        id: StartingPointId::new(record.id.clone()),
        kind: parse_starting_point_kind(&record.kind)?,
        repo_url: record.repo_url,
        base_commit: record.base_commit,
        working_copy_patch: record.working_copy_patch,
        storage: serde_json::from_str(&record.storage_json)
            .with_context(|| format!("parse storage for starting point {}", record.id))?,
        artifact,
        created_at,
        disk_usage_bytes: nonnegative_u64(record.disk_usage_bytes, "disk usage", &record.id)?,
        creation_duration: Duration::from_millis(nonnegative_u64(
            record.creation_duration_ms,
            "creation duration",
            &record.id,
        )?),
        last_used_at,
        use_count: nonnegative_u64(record.use_count, "use count", &record.id)?,
    })
}

// ---------------------------------------------------------------------------
// StartingPointProvider implementation
// ---------------------------------------------------------------------------

#[async_trait]
impl StartingPointProvider for HostFsStartingPointProvider {
    // -----------------------------------------------------------------
    // Read-only operations
    // -----------------------------------------------------------------

    async fn list(&self, repo_url: &str) -> Result<Vec<StartingPoint>> {
        let mut matched: Vec<StartingPoint> = self
            .all_starting_points()
            .await?
            .into_iter()
            .filter(|sp| sp.repo_url == repo_url)
            .collect();

        // Newest first, as specified by the trait contract.
        matched.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(matched)
    }

    async fn find(
        &self,
        repo_url: &str,
        commit: &str,
        kind: Option<StartingPointKind>,
    ) -> Result<Option<StartingPoint>> {
        let mut matched: Vec<StartingPoint> = self
            .all_starting_points()
            .await?
            .into_iter()
            .filter(|sp| sp.repo_url == repo_url && sp.base_commit == commit)
            .filter(|sp| kind.is_none_or(|k| sp.kind == k))
            .collect();

        // Return the newest match.
        matched.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(matched.into_iter().next())
    }

    async fn get(&self, id: &StartingPointId) -> Result<StartingPoint> {
        match &self.metadata {
            HostFsMetadata::InMemory(state) => state
                .lock()
                .map_err(|e| anyhow::anyhow!("lock poisoned: {e}"))?
                .starting_points
                .iter()
                .find(|sp| sp.id == *id)
                .cloned()
                .context(format!("starting point not found: {id}")),
            HostFsMetadata::Persistent(store) => {
                let record = store
                    .get(id.as_str())
                    .await
                    .with_context(|| format!("load persistent starting point {id}"))?
                    .context(format!("starting point not found: {id}"))?;
                filesystem_starting_point_from_record(record)?.with_context(|| {
                    format!(
                        "starting point {id} is image-backed and cannot be opened by the host filesystem provider"
                    )
                })
            }
        }
    }

    async fn storage_stats(&self) -> Result<StorageStats> {
        let starting_points = self.all_starting_points().await?;

        let total_size_bytes: u64 = starting_points.iter().map(|sp| sp.disk_usage_bytes).sum();
        let starting_point_count = starting_points.len() as u64;

        // Oldest age: difference between now and the earliest created_at.
        let oldest_age = starting_points
            .iter()
            .map(|sp| sp.created_at)
            .min()
            .map(|oldest| chrono::Utc::now() - oldest);

        // Per-repository breakdown.
        let mut per_repo_map = std::collections::HashMap::<String, (u64, u64)>::new();
        for sp in &starting_points {
            let entry = per_repo_map.entry(sp.repo_url.clone()).or_default();
            entry.0 += sp.disk_usage_bytes;
            entry.1 += 1;
        }

        let per_repo = per_repo_map
            .into_iter()
            .map(|(repo_url, (size_bytes, count))| {
                ah_domain_types::starting_point::RepoStorageStats {
                    repo_url,
                    size_bytes,
                    count,
                }
            })
            .collect();

        Ok(StorageStats {
            total_size_bytes,
            starting_point_count,
            oldest_age,
            per_repo,
        })
    }

    // -----------------------------------------------------------------
    // Mutating operations (M4 partial scope — metadata-level only)
    // -----------------------------------------------------------------

    /// Create a clean clone starting point.
    ///
    /// Interprets `repo_url` as a local path to a git repository.
    /// Creates a writable workspace, checks out the specified commit,
    /// removes all untracked files and build artifacts, snapshots the
    /// clean state, and cleans up the temporary workspace.
    async fn create_clean_clone(&self, repo_url: &str, commit: &str) -> Result<StartingPoint> {
        #[cfg(all(feature = "zfs", unix))]
        if self.fs_provider.kind() == SnapshotProviderKind::Zfs {
            return self.create_clean_clone_zfs(repo_url, commit).await;
        }

        let start = std::time::Instant::now();
        let id = self.next_id();
        let repo_path = std::path::Path::new(repo_url);

        // Step 1: Create a writable workspace from the repository.
        let workspace = self
            .prepare_provider_workspace(repo_path, WorkingCopyMode::Isolated)
            .await
            .with_context(|| format!("failed to create workspace from {repo_url}"))?;

        let operation = async {
            // AgentHarborFS and other CoW providers often prepare a branch that is
            // already at the requested HEAD. Avoid no-op checkout churn.
            checkout_workspace_commit(&workspace.exec_path, commit)
                .with_context(|| format!("git checkout failed for commit {commit}"))?;
            clean_workspace(&workspace.exec_path).context("git clean failed")?;
            self.snapshot_provider_workspace(
                &workspace,
                &format!("clean-clone-{}", id.as_str()),
                SnapshotOptions::default(),
            )
            .await
            .context("failed to snapshot clean clone")
        }
        .await;
        let cleanup = self.cleanup_provider_workspace(&workspace).await;
        let snap = finish_workspace_operation(operation, cleanup, "create clean clone")?;

        let creation_duration = start.elapsed();
        let created_at = chrono::Utc::now();
        let sp = StartingPoint {
            id,
            kind: StartingPointKind::CleanClone,
            repo_url: repo_url.to_owned(),
            base_commit: commit.to_owned(),
            working_copy_patch: None,
            storage: StorageBackend::FsSnapshot {
                snapshot_id: snap.id.clone(),
                provider_kind: snap.provider.clone(),
                snapshot_meta: snap.meta.clone(),
            },
            artifact: Some(StartingPointArtifact::filesystem_snapshot(
                snap.id.clone(),
                snap.provider.clone(),
                &snap.meta,
                commit.to_owned(),
                0,
                creation_duration,
                created_at,
            )),
            created_at,
            disk_usage_bytes: 0,
            creation_duration,
            last_used_at: None,
            use_count: 0,
        };

        self.insert(sp).await
    }

    /// Create a clean build starting point.
    ///
    /// Like `create_clean_clone`, but also runs the supplied build command
    /// after checking out the commit and cleaning the workspace. The
    /// resulting snapshot includes both the clean source and the build
    /// artifacts produced by `build_config.build_command`.
    async fn create_clean_build(
        &self,
        repo_url: &str,
        commit: &str,
        build_config: &BuildConfig,
    ) -> Result<StartingPoint> {
        #[cfg(all(feature = "zfs", unix))]
        if self.fs_provider.kind() == SnapshotProviderKind::Zfs {
            return self.create_clean_build_zfs(repo_url, commit, build_config).await;
        }

        let start = std::time::Instant::now();
        let id = self.next_id();
        let repo_path = std::path::Path::new(repo_url);

        let base = if let Some(clean_clone) = self.clean_clone_for_commit(repo_url, commit).await? {
            clean_clone
        } else if let Some(clean_build) =
            self.best_incremental_clean_build(repo_url, commit, repo_path).await?
        {
            clean_build
        } else {
            self.create_clean_clone(repo_url, commit).await?
        };

        let base_snapshot = reconstruct_snapshot_ref(&base);
        let workspace = self
            .branch_provider_snapshot(&base_snapshot, self.internal_branch_mode())
            .await
            .with_context(|| {
                format!(
                    "failed to branch clean build workspace from starting point {}",
                    base.id
                )
            })?;

        let operation = async {
            checkout_workspace_commit(&workspace.exec_path, commit)
                .with_context(|| format!("git checkout failed for commit {commit}"))?;

            if !build_config.build_command.is_empty() {
                // The interpreter is chosen by `BuildShell` from the
                // `command-execution-shell*` configuration, never hardcoded
                // here — see `crate::build_shell` for the contract. Hardcoding
                // `sh` made this path require an MSYS/Git-for-Windows shell on
                // `PATH`, so it worked only on Windows machines that happened
                // to have one installed.
                let shell = self.command_shell();
                let mut cmd = shell.command(&build_config.build_command);
                cmd.current_dir(&workspace.exec_path)
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped());
                for (key, value) in &build_config.env {
                    cmd.env(key, value);
                }
                let build_output = cmd.reliable_output().with_context(|| {
                    format!(
                        "failed to run build command via {}. {}",
                        shell.describe(),
                        shell.hint()
                    )
                })?;
                if !build_output.status.success() {
                    bail!(
                        "build command failed under {}: {}\n{}",
                        shell.describe(),
                        String::from_utf8_lossy(&build_output.stderr),
                        shell.hint()
                    );
                }
            }

            self.snapshot_provider_workspace(
                &workspace,
                &format!("clean-build-{}", id.as_str()),
                SnapshotOptions::all_files(),
            )
            .await
            .context("failed to snapshot clean build")
        }
        .await;
        let cleanup = self.cleanup_provider_workspace(&workspace).await;
        let snap = finish_workspace_operation(operation, cleanup, "create clean build")?;

        let creation_duration = start.elapsed();
        let created_at = chrono::Utc::now();
        let sp = StartingPoint {
            id,
            kind: StartingPointKind::CleanBuild,
            repo_url: repo_url.to_owned(),
            base_commit: commit.to_owned(),
            working_copy_patch: None,
            storage: StorageBackend::FsSnapshot {
                snapshot_id: snap.id.clone(),
                provider_kind: snap.provider.clone(),
                snapshot_meta: snap.meta.clone(),
            },
            artifact: Some(StartingPointArtifact::filesystem_snapshot(
                snap.id.clone(),
                snap.provider.clone(),
                &snap.meta,
                commit.to_owned(),
                0,
                creation_duration,
                created_at,
            )),
            created_at,
            disk_usage_bytes: 0,
            creation_duration,
            last_used_at: None,
            use_count: 0,
        };

        self.insert(sp).await
    }

    /// Capture a dirty starting point (M4: metadata-level only).
    ///
    /// In M4, this creates a `StartingPoint` with `kind = Dirty` by
    /// snapshotting the given workspace via the Layer 1 provider. This is
    /// the one mutating operation that CAN delegate to the real filesystem
    /// provider in M4, since it only needs `snapshot_now()`.
    async fn capture_dirty(&self, workspace: &PreparedWorkspace) -> Result<StartingPoint> {
        let id = self.next_id();

        // Delegate to Layer 1 to take a real snapshot of the workspace.
        let snap = self
            .snapshot_provider_workspace(
                workspace,
                &format!("dirty-{}", id.as_str()),
                SnapshotOptions::default(),
            )
            .await
            .context("failed to snapshot workspace")?;

        // Derive repo_url from the workspace path (best effort in M4).
        let repo_url = workspace.exec_path.display().to_string();
        let commit = "dirty-capture";

        let sp =
            snapshot_ref_to_starting_point(id, &snap, &repo_url, commit, StartingPointKind::Dirty);

        self.insert(sp).await
    }

    /// Prepare a workspace from a starting point for agent execution.
    ///
    /// Delegates to the Layer 1 provider's `branch_from_snapshot()` to
    /// create a new writable branch from the starting point's backing
    /// snapshot. Returns an error if the starting point is not found or
    /// if the snapshot no longer exists.
    async fn prepare_workspace(
        &self,
        starting_point: &StartingPoint,
        working_copy_mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        // Verify the starting point exists in our metadata store.
        let authoritative = self.get(&starting_point.id).await?;

        // Reconstruct the full SnapshotRef (including provider-specific
        // metadata such as the Git shadow repo path) from the stored
        // starting point metadata.
        let snap = reconstruct_snapshot_ref(&authoritative);

        // Delegate to Layer 1.
        let workspace = self
            .branch_provider_snapshot(&snap, working_copy_mode)
            .await
            .context("failed to branch from snapshot")?;

        Ok(workspace)
    }

    async fn cleanup_workspace(&self, workspace: &PreparedWorkspace) -> Result<()> {
        self.cleanup_provider_workspace(workspace).await.with_context(|| {
            format!(
                "failed to clean prepared workspace {} with provider {:?}",
                workspace.exec_path.display(),
                workspace.provider
            )
        })
    }

    /// Delete a starting point and reclaim storage.
    ///
    /// Reclaims the backing snapshot before removing metadata. A failed
    /// provider cleanup remains visible and retryable through the same ID.
    async fn delete(&self, id: &StartingPointId) -> Result<()> {
        let starting_point = self.get(id).await?;
        #[cfg(all(feature = "zfs", unix))]
        if let Some(closure) = Self::zfs_starting_point_closure(&starting_point)? {
            return self.delete_zfs_starting_point_closure(id, closure).await;
        }

        let claim = match &self.metadata {
            HostFsMetadata::InMemory(_) => None,
            HostFsMetadata::Persistent(store) => Some(
                store
                    .claim_for_gc_if_not_in_use(
                        id.as_str(),
                        starting_point.artifact.as_ref().map(|artifact| artifact.id.as_str()),
                    )
                    .await
                    .with_context(|| format!("claim starting point {id} for deletion"))?
                    .ok_or_else(|| {
                        anyhow::anyhow!("starting point is in use or already deleting: {id}")
                    })?,
            ),
        };
        let snapshot = reconstruct_snapshot_ref(&starting_point);
        debug_assert_eq!(snapshot.id, starting_point_snapshot_id(&starting_point));
        if let Err(error) = self.delete_provider_snapshot(&snapshot).await {
            if let (HostFsMetadata::Persistent(store), Some(claim)) =
                (&self.metadata, claim.as_deref())
            {
                let restored = store
                    .restore_gc_claim(id.as_str(), claim)
                    .await
                    .with_context(|| format!("restore deletion claim for starting point {id}"))?;
                if !restored {
                    bail!(
                        "failed to restore the exact deletion claim for starting point {id} after provider cleanup failed: {error:#}"
                    );
                }
            }
            return Err(error).with_context(|| format!("failed to reclaim starting point {id}"));
        }

        match &self.metadata {
            HostFsMetadata::InMemory(state) => {
                let mut state =
                    state.lock().map_err(|error| anyhow::anyhow!("lock poisoned: {error}"))?;
                let original_len = state.starting_points.len();
                state.starting_points.retain(|candidate| candidate.id != *id);
                if state.starting_points.len() == original_len {
                    bail!("starting point metadata changed during delete: {id}");
                }
            }
            HostFsMetadata::Persistent(store) => {
                let claim = claim.as_deref().ok_or_else(|| {
                    anyhow::anyhow!("missing persistent deletion claim for starting point {id}")
                })?;
                let finalized =
                    store.delete_gc_claim(id.as_str(), claim).await.with_context(|| {
                        format!("finalize exact starting point metadata deletion claim {id}")
                    })?;
                if !finalized {
                    bail!(
                        "provider snapshot was deleted but the exact metadata claim changed before finalization: {id}"
                    );
                }
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::Write;
    use std::path::PathBuf;

    use ah_domain_types::fs_snapshots::SnapshotProviderKind;

    fn lifecycle_test_log(name: &str) -> PathBuf {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-starting-point-host-fs");
        std::fs::create_dir_all(&directory).expect("create starting-point lifecycle log directory");
        let path = directory.join(format!(
            "{name}-{}-{}.log",
            std::process::id(),
            ah_fs_snapshots_traits::generate_unique_id()
        ));
        std::fs::write(&path, format!("test={name}\n")).expect("create lifecycle test log");
        path
    }

    fn append_lifecycle_test_log(path: &Path, line: impl AsRef<str>) {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .expect("open lifecycle test log");
        writeln!(file, "{}", line.as_ref()).expect("append lifecycle test log");
    }

    struct FailureLog<'a>(&'a Path);

    impl Drop for FailureLog<'_> {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = std::fs::metadata(self.0).map(|metadata| metadata.len()).unwrap_or(0);
                let mut stderr = std::io::stderr().lock();
                let _ = writeln!(stderr, "test log: {} ({size} bytes)", self.0.display());
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn zfs_builder_heartbeat_is_bounded_by_lease_ttl() {
        let log = lifecycle_test_log("zfs-builder-heartbeat-bounded-by-lease");
        let _failure_log = FailureLog(&log);
        let configured = Duration::from_secs(30);
        let short_ttl = Duration::from_secs(1);
        let bounded = bounded_zfs_builder_heartbeat_interval(configured, short_ttl);
        append_lifecycle_test_log(
            &log,
            format!(
                "configured_ms={} short_ttl_ms={} bounded_ms={}",
                configured.as_millis(),
                short_ttl.as_millis(),
                bounded.as_millis()
            ),
        );
        assert_eq!(bounded, short_ttl / 3, "log={}", log.display());
        assert!(bounded < short_ttl, "log={}", log.display());
        assert_eq!(
            bounded_zfs_builder_heartbeat_interval(Duration::from_secs(2), Duration::from_secs(60)),
            Duration::from_secs(2),
            "a healthy configured cadence must remain unchanged; log={}",
            log.display()
        );
        assert_eq!(
            bounded_zfs_builder_heartbeat_interval(
                Duration::from_secs(1),
                Duration::from_millis(150)
            ),
            Duration::from_millis(100),
            "the cadence must remain non-zero for a sub-second test lease; log={}",
            log.display()
        );
    }

    #[cfg(unix)]
    #[test]
    fn copy_workspace_contents_skips_destination_nested_below_source() {
        let log = lifecycle_test_log("copy-workspace-skips-nested-destination");
        let _failure_log = FailureLog(&log);
        let source = tempfile::tempdir().expect("create source workspace");
        let destination = source.path().join("starting-point-dataset");
        std::fs::create_dir(&destination).expect("create nested destination");
        std::fs::write(source.path().join("README.md"), "tracked source\n")
            .expect("write source file");
        std::fs::create_dir(source.path().join("src")).expect("create source directory");
        std::fs::write(source.path().join("src/lib.rs"), "pub fn source() {}\n")
            .expect("write nested source file");

        copy_workspace_contents(source.path(), &destination)
            .expect("populate destination nested below source without recursion");
        let copied_readme =
            std::fs::read_to_string(destination.join("README.md")).expect("read copied README");
        let copied_source =
            std::fs::read_to_string(destination.join("src/lib.rs")).expect("read copied source");
        append_lifecycle_test_log(
            &log,
            format!(
                "destination={}\nreadme={copied_readme:?}\nsource={copied_source:?}",
                destination.display()
            ),
        );
        assert_eq!(copied_readme, "tracked source\n", "log={}", log.display());
        assert_eq!(
            copied_source,
            "pub fn source() {}\n",
            "log={}",
            log.display()
        );
        assert!(
            !destination.join("starting-point-dataset").exists(),
            "the destination must never be copied into itself; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn starting_point_persistent_delete_restores_claim_when_cleanup_fails() {
        let log = lifecycle_test_log("starting-point-persistent-delete-restores-failed-claim");
        let _failure_log = FailureLog(&log);
        let database = Database::open_in_memory().await.expect("open in-memory database");
        let tenant = TenantContext::default();
        let provider = HostFsStartingPointProvider::persistent(
            Box::new(crate::StubFsSnapshotProvider::with_cleanup_error(
                "injected provider cleanup failure",
            )),
            &database,
            &tenant,
        );
        let workspace = PreparedWorkspace {
            exec_path: PathBuf::from("/synthetic/dirty-workspace"),
            working_copy: WorkingCopyMode::Worktree,
            provider: SnapshotProviderKind::Git,
            cleanup_token: "synthetic-workspace".to_string(),
        };
        let starting_point = provider
            .capture_dirty(&workspace)
            .await
            .expect("capture synthetic starting point");
        let error = provider
            .delete(&starting_point.id)
            .await
            .expect_err("cleanup failure must fail delete");
        append_lifecycle_test_log(&log, format!("delete_error={error:#}"));

        assert!(
            format!("{error:#}").contains("injected provider cleanup failure"),
            "cleanup failure must propagate; log={}",
            log.display()
        );
        assert_eq!(
            provider
                .get(&starting_point.id)
                .await
                .expect("failed delete must preserve metadata")
                .id,
            starting_point.id,
            "failed cleanup must remain retryable by starting-point ID; log={}",
            log.display()
        );
        let record = StartingPointStore::for_database(&database, &tenant)
            .get_including_tombstoned(starting_point.id.as_str())
            .await
            .expect("inspect restored persistent metadata")
            .expect("failed cleanup must preserve persistent metadata");
        assert_eq!(record.status, "active", "log={}", log.display());
        assert!(record.tombstoned_at.is_none(), "log={}", log.display());
        append_lifecycle_test_log(&log, "metadata=preserved");
    }

    #[tokio::test]
    async fn starting_point_prepare_uses_authoritative_stored_snapshot() {
        let log = lifecycle_test_log("starting-point-prepare-authoritative-snapshot");
        let _failure_log = FailureLog(&log);
        let provider =
            HostFsStartingPointProvider::new(Box::new(crate::StubFsSnapshotProvider::new()));
        let workspace = PreparedWorkspace {
            exec_path: PathBuf::from("/synthetic/dirty-workspace"),
            working_copy: WorkingCopyMode::Worktree,
            provider: SnapshotProviderKind::Git,
            cleanup_token: "synthetic-workspace".to_string(),
        };
        let stored = provider
            .capture_dirty(&workspace)
            .await
            .expect("capture synthetic starting point");
        let stored_snapshot_id = starting_point_snapshot_id(&stored).to_string();
        let mut forged = stored.clone();
        let StorageBackend::FsSnapshot { snapshot_id, .. } = &mut forged.storage;
        *snapshot_id = "attacker-selected-snapshot".to_string();

        let prepared = provider
            .prepare_workspace(&forged, WorkingCopyMode::Worktree)
            .await
            .expect("prepare from authoritative stored metadata");
        append_lifecycle_test_log(
            &log,
            format!(
                "stored_snapshot_id={stored_snapshot_id}\nprepared_path={}\ncleanup_token={}",
                prepared.exec_path.display(),
                prepared.cleanup_token
            ),
        );
        assert!(
            prepared.cleanup_token.contains(&stored_snapshot_id),
            "the stored snapshot must be branched; log={}",
            log.display()
        );
        assert!(
            !prepared.cleanup_token.contains("attacker-selected-snapshot"),
            "caller-supplied snapshot metadata must not select provider state; log={}",
            log.display()
        );
    }

    #[test]
    fn starting_point_persistence_rejects_numeric_overflow() {
        let log = lifecycle_test_log("starting-point-persistence-rejects-numeric-overflow");
        let _failure_log = FailureLog(&log);
        let created_at = chrono::Utc::now();
        let base = StartingPoint {
            id: StartingPointId::new("overflow-regression"),
            kind: StartingPointKind::CleanClone,
            repo_url: "/repo".to_string(),
            base_commit: "0123456789abcdef".to_string(),
            working_copy_patch: None,
            storage: StorageBackend::FsSnapshot {
                snapshot_id: "snapshot-overflow".to_string(),
                provider_kind: SnapshotProviderKind::Git,
                snapshot_meta: HashMap::new(),
            },
            artifact: None,
            created_at,
            disk_usage_bytes: u64::MAX,
            creation_duration: Duration::ZERO,
            last_used_at: None,
            use_count: 0,
        };
        let disk_error = starting_point_create_params(&base)
            .expect_err("u64 disk usage outside i64 range must not be saturated");
        append_lifecycle_test_log(&log, format!("disk_error={disk_error:#}"));
        assert!(
            format!("{disk_error:#}").contains("disk usage outside SQLite i64 range"),
            "log={}",
            log.display()
        );

        let duration_overflow = StartingPoint {
            disk_usage_bytes: 0,
            creation_duration: Duration::MAX,
            ..base
        };
        let duration_error = starting_point_create_params(&duration_overflow)
            .expect_err("duration outside i64 millisecond range must not be saturated");
        append_lifecycle_test_log(&log, format!("duration_error={duration_error:#}"));
        assert!(
            format!("{duration_error:#}").contains("creation duration outside SQLite i64 range"),
            "log={}",
            log.display()
        );
    }

    #[cfg(unix)]
    struct EnvVarGuard {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    #[cfg(unix)]
    impl EnvVarGuard {
        fn set_path(key: &'static str, value: &std::path::Path) -> Self {
            let previous = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, previous }
        }

        fn set_os(key: &'static str, value: std::ffi::OsString) -> Self {
            let previous = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, previous }
        }
    }

    #[cfg(unix)]
    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            if let Some(previous) = &self.previous {
                std::env::set_var(self.key, previous);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(host_fs_git_path)]
    fn checkout_workspace_commit_terminates_git_options_before_commit() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        std::fs::create_dir_all(&fake_bin).expect("create fake git bin");
        let git_path = fake_bin.join("git");
        let log_path = temp.path().join("git-argv.log");
        std::fs::write(
            &git_path,
            r#"#!/bin/sh
printf '%s' "$#" >> "$AH_FAKE_GIT_ARGV_LOG"
for arg in "$@"; do
  printf '\t%s' "$arg" >> "$AH_FAKE_GIT_ARGV_LOG"
done
printf '\n' >> "$AH_FAKE_GIT_ARGV_LOG"
if [ "$1" = "rev-parse" ]; then
  printf 'not a revision\n' >&2
  exit 1
fi
if [ "$1" = "checkout" ]; then
  printf 'checkout must not run for an invalid attacker-controlled revision\n' >&2
  exit 2
fi
exit 1
"#,
        )
        .expect("write fake git");
        let mut permissions =
            std::fs::metadata(&git_path).expect("fake git metadata").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&git_path, permissions).expect("chmod fake git");

        let mut path = std::ffi::OsString::from(fake_bin.as_os_str());
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        let _path_guard = EnvVarGuard::set_os("PATH", path);
        let _log_guard = EnvVarGuard::set_path("AH_FAKE_GIT_ARGV_LOG", &log_path);

        let error = checkout_workspace_commit(temp.path(), "--orphan=pwn")
            .expect_err("attacker-controlled option-like revision should be rejected");
        assert!(
            error.to_string().contains("rev-parse commit failed"),
            "unexpected checkout error: {error:#}"
        );

        let log = std::fs::read_to_string(&log_path).expect("read fake git argv log");
        assert!(
            log.lines()
                .any(|line| line
                    == "4\trev-parse\t--verify\t--end-of-options\t--orphan=pwn^{commit}"),
            "rev-parse must terminate options before attacker-controlled commit names; log:\n{log}"
        );
        assert!(
            !log.lines().any(|line| line.contains("\tcheckout\t")),
            "checkout must not receive attacker-controlled commit names; log:\n{log}"
        );
    }

    #[test]
    #[serial_test::serial(host_fs_git_path)]
    fn checkout_workspace_commit_detaches_at_real_commit_oid() {
        fn run_git(repo: &std::path::Path, args: &[&str], log_path: &std::path::Path) -> String {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(repo)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .reliable_output()
                .expect("git command should execute");

            let mut log = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(log_path)
                .expect("open git test log");
            writeln!(log, "$ git {}", args.join(" ")).expect("write git test log");
            writeln!(log, "status: {}", output.status).expect("write git test log");
            writeln!(log, "stdout:\n{}", String::from_utf8_lossy(&output.stdout))
                .expect("write git test log");
            writeln!(log, "stderr:\n{}", String::from_utf8_lossy(&output.stderr))
                .expect("write git test log");

            if !output.status.success() {
                let size =
                    std::fs::metadata(log_path).map(|metadata| metadata.len()).unwrap_or_default();
                panic!(
                    "git {} failed; log: {} ({} bytes)",
                    args.join(" "),
                    log_path.display(),
                    size
                );
            }

            String::from_utf8(output.stdout).expect("git stdout should be utf-8")
        }

        let temp = tempfile::tempdir().expect("tempdir");
        let log_dir = tempfile::tempdir().expect("git test log dir");
        let repo = temp.path();
        let log_path = log_dir.path().join("checkout-real-commit-git.log");

        run_git(repo, &["init"], &log_path);
        run_git(repo, &["config", "user.email", "test@test.com"], &log_path);
        run_git(repo, &["config", "user.name", "Test"], &log_path);
        run_git(repo, &["config", "commit.gpgSign", "false"], &log_path);

        std::fs::write(repo.join("src.txt"), "commit a\n").expect("write commit A file");
        run_git(repo, &["add", "."], &log_path);
        run_git(repo, &["commit", "-m", "commit A"], &log_path);
        let commit_a = run_git(repo, &["rev-parse", "HEAD"], &log_path).trim().to_owned();

        std::fs::write(repo.join("src.txt"), "commit b\n").expect("write commit B file");
        run_git(repo, &["commit", "-am", "commit B"], &log_path);
        let commit_b = run_git(repo, &["rev-parse", "HEAD"], &log_path).trim().to_owned();

        checkout_workspace_commit(repo, &commit_a).expect("checkout commit A");
        assert_eq!(
            run_git(repo, &["rev-parse", "HEAD"], &log_path).trim(),
            commit_a
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("src.txt")).expect("read commit A file"),
            "commit a\n"
        );

        checkout_workspace_commit(repo, &commit_b).expect("checkout commit B");
        assert_eq!(
            run_git(repo, &["rev-parse", "HEAD"], &log_path).trim(),
            commit_b
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("src.txt")).expect("read commit B file"),
            "commit b\n"
        );
        assert_eq!(
            run_git(repo, &["branch", "--show-current"], &log_path).trim(),
            "",
            "checkout should leave the workspace detached"
        );
    }

    /// Verify that `starting_point_snapshot_id` correctly extracts the
    /// snapshot ID from a `StorageBackend::FsSnapshot` variant.
    #[test]
    fn test_starting_point_snapshot_id_extraction() {
        let sp = StartingPoint {
            id: StartingPointId::new("sp-test-1"),
            kind: StartingPointKind::CleanClone,
            repo_url: "https://github.com/example/repo".to_string(),
            base_commit: "abc123".to_string(),
            working_copy_patch: None,
            storage: StorageBackend::FsSnapshot {
                snapshot_id: "snap-42".to_string(),
                provider_kind: SnapshotProviderKind::Git,
                snapshot_meta: HashMap::new(),
            },
            artifact: None,
            created_at: chrono::Utc::now(),
            disk_usage_bytes: 0,
            creation_duration: Duration::ZERO,
            last_used_at: None,
            use_count: 0,
        };

        assert_eq!(starting_point_snapshot_id(&sp), "snap-42");
    }

    /// Verify that `snapshot_ref_to_starting_point` maps all fields correctly.
    #[test]
    fn test_snapshot_ref_to_starting_point_mapping() {
        let snap = SnapshotRef {
            id: "snap-original-123".to_string(),
            label: Some("test label".to_string()),
            provider: SnapshotProviderKind::Btrfs,
            meta: std::collections::HashMap::new(),
        };

        let id = StartingPointId::new("sp-mapped-1");
        let sp = snapshot_ref_to_starting_point(
            id.clone(),
            &snap,
            "https://github.com/test/repo",
            "deadbeef",
            StartingPointKind::CleanBuild,
        );

        assert_eq!(sp.id, id);
        assert_eq!(sp.kind, StartingPointKind::CleanBuild);
        assert_eq!(sp.repo_url, "https://github.com/test/repo");
        assert_eq!(sp.base_commit, "deadbeef");
        assert!(sp.working_copy_patch.is_none());
        assert_eq!(sp.disk_usage_bytes, 0);
        assert_eq!(sp.creation_duration, Duration::ZERO);

        // Verify storage backend references the original snapshot.
        match &sp.storage {
            StorageBackend::FsSnapshot {
                snapshot_id,
                provider_kind,
                snapshot_meta,
            } => {
                assert_eq!(snapshot_id, "snap-original-123");
                assert_eq!(*provider_kind, SnapshotProviderKind::Btrfs);
                assert!(
                    snapshot_meta.is_empty(),
                    "empty meta should round-trip as empty"
                );
            }
        }

        // Verify the round-trip: extracting the snapshot ID from the
        // created starting point yields the original snapshot's ID.
        assert_eq!(starting_point_snapshot_id(&sp), "snap-original-123");
    }
}

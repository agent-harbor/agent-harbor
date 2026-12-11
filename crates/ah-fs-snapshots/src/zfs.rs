// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ZFS snapshot provider implementation for Agent Harbor.

use ah_fs_snapshots_daemon::client::{DaemonClient, DaemonError};
use ah_fs_snapshots_daemon::types::{
    ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE, ZFS_LIFECYCLE_RETAINED_SNAPSHOT, ZfsExactResourcePolicy,
    ZfsResourceIdentity, ZfsResourcePolicy,
};
use ah_fs_snapshots_traits::{
    FsSnapshotProvider, PreparedWorkspace, ProviderCapabilities, Result, SnapshotPresence,
    SnapshotProviderKind, SnapshotRef, WorkingCopyMode,
};
use ah_local_db::{
    ResourceIntent, ResourceIntentPlan, ResourceIntentState, ResourceIntentStore,
    ResourceProvider as LedgerProvider, ZFS_STARTING_POINT_CANDIDATE_KIND,
    ZfsStartingPointClosureIdentity,
};
use ah_process_output::ReliableOutput;
use std::collections::HashMap;
use std::path::Component;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::run_zfs_cleanup_state_machine;
// The cleanup-token derivation/parsing pair lives in a substrate-free module so
// it also exists on non-POSIX hosts, where the privileged daemon (and therefore
// this provider) cannot be built. Re-exported here so `crate::zfs::…` paths and
// this module's own callers are unchanged.
pub use crate::zfs_tokens::{zfs_cleanup_targets, zfs_workspace_cleanup_token_from_intent};

/// `component` field value for every cost line this module emits, per
/// `specs/Logging-Guidelines.md`.
const LOG_COMPONENT: &str = "ah-fs-snapshots";

/// Per-process running totals for the substrate operations below.
///
/// Deliberately not per session: nothing in this crate is session-scoped —
/// `ZfsProvider` is a stateless `Clone` handle to the daemon socket, and a
/// provider is constructed wherever one is needed — so introducing real
/// session bookkeeping would be a new subsystem rather than a log line. For a
/// session driven by one `ah` process these totals *are* the session's totals,
/// and carrying them on every line means the last line answers "how many
/// operations, how much time, how many bytes" without a reader adding up
/// hundreds of individual lines.
///
/// `MEASUREMENTS`/`USED_BYTES` count measurements, not distinct resources: a
/// caller that asks for the same snapshot's usage twice is counted twice.
static ZFS_OPERATIONS_TOTAL: AtomicU64 = AtomicU64::new(0);
static ZFS_DURATION_MS_TOTAL: AtomicU64 = AtomicU64::new(0);
static ZFS_SPACE_MEASUREMENTS_TOTAL: AtomicU64 = AtomicU64::new(0);
static ZFS_USED_BYTES_TOTAL: AtomicU64 = AtomicU64::new(0);

/// Renders an error with its whole cause chain (`{:#}`) for the `error` field,
/// as `specs/Logging-Guidelines.md` requires: plain `Display` on a wrapped
/// error drops every cause beneath the outermost layer.
struct ErrorChain<'a, E: ?Sized>(&'a E);

impl<E: std::fmt::Display + ?Sized> std::fmt::Display for ErrorChain<'_, E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

/// Run one substrate operation and report what it cost at `debug`
/// (`duration_ms`), as observed by the client.
///
/// The wall time a session spends in ZFS commands was unrecoverable after the
/// fact — `zfs get creation` has one-second resolution and nothing recorded a
/// duration — so each operation is timed here, at the granularity a session
/// actually performs them: create a snapshot, create a clone, mount, unmount,
/// destroy.
///
/// The closure's result is returned untouched: the error type, its value, and
/// the ordering of everything inside are unchanged, so enabling or disabling
/// logs cannot change behaviour. A *failing* operation is reported with its
/// duration too, because a slow failure is exactly what a reader is hunting.
/// Every call site is per-operation — none is inside a per-file or per-event
/// loop — so even the formatting cost of a filtered-out line is bounded by the
/// number of ZFS commands the session issues.
fn timed_zfs_operation<T, E>(
    operation: &'static str,
    target: &str,
    run: impl FnOnce() -> std::result::Result<T, E>,
) -> std::result::Result<T, E>
where
    E: std::fmt::Display,
{
    let started = Instant::now();
    let result = run();
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let operations_total = ZFS_OPERATIONS_TOTAL.fetch_add(1, Ordering::Relaxed) + 1;
    let duration_ms_total =
        ZFS_DURATION_MS_TOTAL.fetch_add(elapsed_ms, Ordering::Relaxed) + elapsed_ms;
    match &result {
        Ok(_) => tracing::debug!(
            component = LOG_COMPONENT,
            operation,
            target = %target,
            duration_ms = elapsed_ms,
            outcome = "ok",
            operations_total,
            duration_ms_total,
            "ZFS substrate operation completed"
        ),
        Err(error) => tracing::debug!(
            component = LOG_COMPONENT,
            operation,
            target = %target,
            duration_ms = elapsed_ms,
            outcome = "error",
            operations_total,
            duration_ms_total,
            error = %ErrorChain(error),
            "ZFS substrate operation failed"
        ),
    }
    result
}

/// Report the space a ZFS target is about to release, at `debug`, before it is
/// destroyed.
///
/// Teardown is the one place where paying for this is worth it. A snapshot's
/// `used` is the delta unique to it, so at creation it is ~0 and says nothing;
/// it only becomes the interesting number once the working tree has diverged,
/// which is also the moment it is about to be lost. Logging it *before* the
/// destroy is attempted means a target that then fails to be destroyed is
/// described too.
///
/// The measurement costs one extra `zfs list` for the target, so it is skipped
/// entirely unless a `debug` subscriber is actually listening — at the default
/// `info` level a teardown issues exactly the commands it did before.
fn log_zfs_space_before_destroy(client: &DaemonClient, target: &str) {
    if !zfs_space_logging_enabled() {
        return;
    }
    emit_zfs_space(target, "before_destroy", query_zfs_space(client, target));
}

/// Whether anything is listening for the space figures at `debug`.
///
/// This is the guard that keeps the extra `zfs list` off the default path: at
/// `info` a teardown of a hundred snapshots issues exactly the commands it did
/// before, and the measurement is paid for only by the run that asked for it.
fn zfs_space_logging_enabled() -> bool {
    tracing::enabled!(tracing::Level::DEBUG)
}

/// `used`/`referenced` bytes for a snapshot, clone, or dataset, or `None` when
/// the substrate cannot answer.
///
/// Never fails and never propagates: this is diagnostics, and a teardown must
/// not change its outcome because a property read did not work.
fn query_zfs_space(client: &DaemonClient, target: &str) -> Option<(u64, u64)> {
    let direct = std::process::Command::new("zfs")
        .args(["list", "-H", "-p", "-o", "used,referenced", target])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .reliable_output();
    if let Ok(output) = &direct {
        if output.status.success() {
            if let Some(space) = parse_zfs_space_fields(&String::from_utf8_lossy(&output.stdout)) {
                return Some(space);
            }
        }
    }
    // Same fallback `snapshot_usage` uses: an in-sandbox user without ZFS
    // delegation sees no datasets at all, while the privileged daemon does.
    // Only snapshots have a daemon selector for this query.
    if target.contains('@') {
        return client.zfs_list_snapshot(target).ok();
    }
    None
}

/// Parse the two tab-separated integers `zfs list -H -p -o used,referenced`
/// prints.
fn parse_zfs_space_fields(output: &str) -> Option<(u64, u64)> {
    let mut fields = output.split_whitespace();
    let used = fields.next()?.parse::<u64>().ok()?;
    let referenced = fields.next()?.parse::<u64>().ok()?;
    Some((used, referenced))
}

/// Emit one space measurement at `debug`, with the per-process totals so a
/// reader gets "N resources, M bytes" from the last line instead of summing
/// hundreds of them.
///
/// `phase` says what occasioned the measurement, because their costs differ:
/// `usage_query` is free (the caller was already asking the substrate for these
/// numbers) while `before_destroy` paid an extra `zfs list` for them.
fn emit_zfs_space(target: &str, phase: &'static str, space: Option<(u64, u64)>) {
    match space {
        Some((used, referenced)) => {
            let measurements_total =
                ZFS_SPACE_MEASUREMENTS_TOTAL.fetch_add(1, Ordering::Relaxed) + 1;
            let used_bytes_total = ZFS_USED_BYTES_TOTAL.fetch_add(used, Ordering::Relaxed) + used;
            tracing::debug!(
                component = LOG_COMPONENT,
                operation = "zfs_space",
                target = %target,
                phase,
                used_bytes = used,
                referenced_bytes = referenced,
                measurements_total,
                used_bytes_total,
                "ZFS resource space measured"
            );
        }
        None => tracing::debug!(
            component = LOG_COMPONENT,
            operation = "zfs_space",
            target = %target,
            phase,
            space = "unavailable",
            "ZFS resource space could not be measured"
        ),
    }
}

/// ZFS snapshot provider implementation.
#[derive(Clone)]
pub struct ZfsProvider {
    daemon_client: DaemonClient,
    /// Whether [`ZfsProvider::cleanup_workspace_exact`] waits out a dataset
    /// that is still busy ([`ZfsProvider::waiting_out_busy_teardown`]).
    wait_out_busy_teardown: bool,
}

/// A complete, stable production allocation plan. It is constructed before
/// the M1 intent is committed and then passed unchanged to both privileged ZFS
/// allocation commands, closing the write-ahead and create/tag crash gaps.
#[derive(Debug, Clone)]
pub struct ZfsWorkspaceAllocationPlan {
    source_dataset: String,
    origin_snapshot: String,
    private_snapshot: Option<String>,
    clone: String,
    workspace_relpath: PathBuf,
    identity: ZfsResourceIdentity,
}

/// A complete retained-snapshot allocation plan. The dataset-relative path,
/// substrate name, and exact ZFS authority are all fixed before the M1 intent
/// is committed, so neither an uncertain daemon response nor a process restart
/// can invent a second identity.
#[derive(Debug, Clone)]
pub struct ZfsRetainedSnapshotPlan {
    source_dataset: String,
    snapshot_name: String,
    label: Option<String>,
    metadata: HashMap<String, String>,
    identity: ZfsResourceIdentity,
}

/// Exact write-ahead plan for one durable starting-point filesystem.
///
/// Starting points use an independent owned child dataset rather than retaining
/// a snapshot below an ephemeral clone. This keeps the persistent closure
/// complete and independently reclaimable: the direct snapshot is deleted
/// first, followed by its dataset, with no hidden clone-origin dependency.
#[derive(Debug, Clone)]
pub struct ZfsStartingPointPlan {
    closure: ZfsStartingPointClosureIdentity,
    label: Option<String>,
    identity: ZfsResourceIdentity,
}

impl ZfsStartingPointPlan {
    /// Canonical two-member closure committed before either member is allocated.
    pub fn closure(&self) -> &ZfsStartingPointClosureIdentity {
        &self.closure
    }

    /// Durable ownership root shared by the dataset and its snapshot.
    pub fn branch_id(&self) -> &str {
        std::str::from_utf8(&self.identity.branch)
            .expect("planned starting-point ZFS branch id is UTF-8")
    }

    /// Stable allocation and lease token shared by the complete closure.
    pub fn idempotency_token(&self) -> &str {
        std::str::from_utf8(&self.identity.lease_id)
            .expect("planned starting-point ZFS lease id is UTF-8")
    }

    /// Tenant-scoped candidate intent that must precede substrate allocation.
    pub fn intent_plan(&self) -> anyhow::Result<ResourceIntentPlan> {
        Ok(ResourceIntentPlan {
            branch_id: self.branch_id().to_string(),
            provider: LedgerProvider::Zfs,
            resource_kind: ZFS_STARTING_POINT_CANDIDATE_KIND.to_string(),
            planned_name: self.closure.to_resource_identity()?,
            idempotency_token: self.idempotency_token().to_string(),
        })
    }

    /// Dataset member of the persistent closure.
    pub fn dataset(&self) -> &str {
        &self.closure.dataset
    }

    /// Snapshot member of the persistent closure.
    pub fn snapshot(&self) -> &str {
        &self.closure.snapshot
    }
}

impl ZfsRetainedSnapshotPlan {
    /// Durable ownership root committed before snapshot allocation.
    pub fn branch_id(&self) -> &str {
        std::str::from_utf8(&self.identity.branch).expect("planned retained ZFS branch id is UTF-8")
    }

    /// Durable per-allocation idempotency token.
    pub fn idempotency_token(&self) -> &str {
        std::str::from_utf8(&self.identity.lease_id)
            .expect("planned retained ZFS lease id is UTF-8")
    }

    /// Exact substrate identity selected before allocation.
    pub fn planned_name(&self) -> &str {
        &self.snapshot_name
    }

    /// The resource intent committed before the snapshot is allocated (R1).
    /// Public for the sandboxed path, which commits it through the daemon
    /// (`ah_snapshot_service::session_intents`).
    pub fn intent_plan(&self) -> ResourceIntentPlan {
        ResourceIntentPlan {
            branch_id: self.branch_id().to_string(),
            provider: LedgerProvider::Zfs,
            resource_kind: "persistent-retained-snapshot".to_string(),
            planned_name: self.snapshot_name.clone(),
            idempotency_token: self.idempotency_token().to_string(),
        }
    }
}

impl ZfsWorkspaceAllocationPlan {
    /// The durable name stored in the resource intent before allocation.
    pub fn planned_name(&self) -> &str {
        &self.clone
    }

    /// Stable idempotency/lease token shared by every closure member.
    pub fn idempotency_token(&self) -> &str {
        std::str::from_utf8(&self.identity.lease_id).expect("planned ZFS lease id is UTF-8")
    }

    /// Ledger resource kind. A restored starting point has one ephemeral clone;
    /// an ordinary workspace owns a private snapshot/clone closure.
    pub fn resource_kind(&self) -> &'static str {
        if self.private_snapshot.is_some() {
            "workspace-closure"
        } else {
            "workspace-clone"
        }
    }

    /// Exact child-before-parent resource list used for renewal/confirmation.
    pub fn targets(&self) -> Vec<String> {
        let mut targets = vec![self.clone.clone()];
        if let Some(snapshot) = &self.private_snapshot {
            targets.push(snapshot.clone());
        }
        targets
    }

    pub fn cleanup_token(&self) -> String {
        match &self.private_snapshot {
            Some(snapshot) => format!("zfs:cow-v2:{}:{snapshot}{}", snapshot.len(), self.clone),
            None => format!("zfs:branch:{}", self.clone),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ZfsDaemonDatasetAccess {
    Allowed,
    Unavailable(String),
    Denied(String),
}

/// The locally-set (`source` = `local`) `ah:owner` and `ah:lifecycle` of a
/// dataset, `None` for a property that is unset or only inherited.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LocalOwnership {
    pub owner: Option<String>,
    pub lifecycle: Option<String>,
}

/// Parse `zfs get -H -p -o property,value,source ah:owner,ah:lifecycle <ds>`.
/// Only locally-set values count: an inherited `ah:owner` says nothing about
/// whether *this* dataset is an Agent Harbor workspace.
pub(crate) fn parse_local_ownership(output: &str) -> LocalOwnership {
    let mut ownership = LocalOwnership::default();
    for line in output.lines() {
        let mut fields = line.split('\t');
        let (Some(property), Some(value), Some(source)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if source.trim() != "local" || value.is_empty() || value == "-" {
            continue;
        }
        match property {
            "ah:owner" => ownership.owner = Some(value.to_string()),
            "ah:lifecycle" => ownership.lifecycle = Some(value.to_string()),
            _ => {}
        }
    }
    ownership
}

/// Read [`LocalOwnership`] of `dataset` (an unprivileged `zfs get`).
fn query_local_ownership(dataset: &str) -> Result<LocalOwnership> {
    let output = std::process::Command::new("zfs")
        .args([
            "get",
            "-H",
            "-p",
            "-o",
            "property,value,source",
            "ah:owner,ah:lifecycle",
            dataset,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .reliable_output()?;
    if !output.status.success() {
        return Err(ah_fs_snapshots_traits::Error::provider(format!(
            "could not read the Agent Harbor ownership of ZFS dataset '{dataset}': {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(parse_local_ownership(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

/// Decide whether a retained snapshot of `dataset` may be taken for a
/// workspace at `workspace`.
///
/// A ZFS snapshot always captures a whole dataset, and a retained one pins
/// every block of it for its lease and beyond. Taken for a workspace that is
/// only a subdirectory of a larger dataset — a repository in the user's home —
/// it pins the user's entire home on every call
/// (milestone HSL1, `milestones/2026-11-02-Host-Home-Snapshot-Leak.milestones.org`:
/// 2.9 TB of `/home` snapshots filled a host). So it is taken only of a
/// dataset the session owns:
///
/// - the workspace **is** the dataset's mount point (the dataset holds the
///   workspace and nothing else the session did not choose), or
/// - the dataset is an Agent Harbor workspace of this deployment: its
///   `ah:owner` is `deployment` and it carries an `ah:lifecycle`, both set
///   locally (a session clone or a branch).
///
/// Anything else is refused with an error naming the dataset and the ways out.
/// `ownership` is only consulted when the first rule does not decide.
pub(crate) fn retained_snapshot_scope(
    workspace: &Path,
    dataset: &str,
    mountpoint: &Path,
    deployment: &str,
    ownership: impl FnOnce() -> Result<LocalOwnership>,
) -> Result<()> {
    let canonical = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if canonical(workspace) == canonical(mountpoint) {
        return Ok(());
    }
    let ownership = ownership()?;
    if ownership.owner.as_deref() == Some(deployment) && ownership.lifecycle.is_some() {
        return Ok(());
    }
    Err(ah_fs_snapshots_traits::Error::provider(format!(
        "refusing to take a retained ZFS snapshot of dataset '{dataset}' (mounted at {}): the \
         workspace {} is only a subdirectory of it, and the dataset is not an Agent Harbor \
         workspace of this deployment. A snapshot would capture and pin the whole dataset, not \
         the workspace. Run the session in an isolated working copy (--working-copy auto), give \
         the workspace a ZFS dataset of its own, or use --fs-snapshots git",
        mountpoint.display(),
        workspace.display(),
    )))
}

impl ZfsProvider {
    const DEFAULT_LEASE_TTL_SECS: u64 = 24 * 60 * 60;

    /// Create a new ZFS provider.
    pub fn new() -> Self {
        Self {
            daemon_client: DaemonClient::new(),
            wait_out_busy_teardown: false,
        }
    }

    /// This provider tears down a workspace **right after its session
    /// ended**: an unmount or destroy of the workspace's dataset that fails
    /// only because the dataset is busy is retried for up to 6.3 s
    /// ([`ZFS_BUSY_RETRY_DELAYS`]), because the session's mount namespace
    /// releases its mounts asynchronously after its last process exits.
    ///
    /// Only that caller should wait (`specs/Task-Resource-Management.md`,
    /// "Processes a session leaves behind"): elsewhere a busy dataset is held
    /// by something waiting will not end, and a snapshot is never waited out
    /// (a user hold also reports "dataset is busy").
    pub fn waiting_out_busy_teardown(mut self) -> Self {
        self.wait_out_busy_teardown = true;
        self
    }

    fn planned_identity_with_lifecycle(
        branch_id: &str,
        token: &str,
        owner: &str,
        lifecycle: &str,
    ) -> ZfsResourceIdentity {
        let ttl = std::env::var("AH_ZFS_LEASE_TTL_SECS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|ttl| *ttl > 0)
            .unwrap_or(Self::DEFAULT_LEASE_TTL_SECS);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        ZfsResourceIdentity {
            owner: owner.as_bytes().to_vec(),
            branch: branch_id.as_bytes().to_vec(),
            lease_id: token.as_bytes().to_vec(),
            lease_expires_epoch: now.saturating_add(ttl),
            lifecycle: lifecycle.as_bytes().to_vec(),
        }
    }

    fn planned_identity(branch_id: &str, token: &str, owner: &str) -> ZfsResourceIdentity {
        Self::planned_identity_with_lifecycle(
            branch_id,
            token,
            owner,
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
        )
    }

    /// Plan a user-visible retained snapshot without allocating it. The
    /// operation id is embedded in both the ownership root and substrate name,
    /// and is validated against the canonical R3 name alphabet.
    pub fn plan_retained_snapshot(
        &self,
        workspace: &PreparedWorkspace,
        label: Option<&str>,
        operation_id: &str,
    ) -> Result<ZfsRetainedSnapshotPlan> {
        // Planning is not free: it resolves the dataset and mountpoint for the
        // workspace path (`zfs list`, `zfs get`) and probes the daemon's owned
        // protocol, so it is part of what a retained snapshot costs.
        timed_zfs_operation("zfs_plan_retained_snapshot", operation_id, || {
            self.plan_retained_snapshot_inner(workspace, label, operation_id)
        })
    }

    fn plan_retained_snapshot_inner(
        &self,
        workspace: &PreparedWorkspace,
        label: Option<&str>,
        operation_id: &str,
    ) -> Result<ZfsRetainedSnapshotPlan> {
        crate::resource_provider::validate_embeddable_branch_id(operation_id)?;
        let branch_id = format!("retained-snapshot-{operation_id}");
        let token = format!("zfs-retained-snapshot-{operation_id}");
        let (dataset, dataset_mountpoint) =
            self.get_dataset_and_mountpoint_for_path(&workspace.exec_path)?;
        // Bound before anything is asked of the daemon: a retained snapshot
        // pins the WHOLE dataset, so it is taken only of a dataset the session
        // owns (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "What a
        // retained ZFS snapshot may capture").
        retained_snapshot_scope(
            &workspace.exec_path,
            &dataset,
            &dataset_mountpoint,
            &Self::resource_owner(),
            || query_local_ownership(&dataset),
        )?;
        self.daemon_client.validate_zfs_owned_protocol(&dataset).map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "ZFS daemon cannot perform owned operations on dataset '{dataset}': {error}"
            ))
        })?;
        let workspace_relpath = Self::normalize_dataset_relpath(
            workspace.exec_path.strip_prefix(&dataset_mountpoint).map_err(|error| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Failed to compute dataset-relative workspace path: {error}"
                ))
            })?,
        )?;
        let snapshot_name =
            crate::resource_provider::zfs_identity::plan_snapshot_name(&dataset, &branch_id);
        let mut metadata = HashMap::new();
        metadata.insert("dataset".to_string(), dataset.clone());
        metadata.insert(
            "mountpoint".to_string(),
            dataset_mountpoint.to_string_lossy().to_string(),
        );
        metadata.insert(
            "workspace_path".to_string(),
            workspace.exec_path.to_string_lossy().to_string(),
        );
        metadata.insert("timestamp".to_string(), chrono::Utc::now().to_rfc3339());
        metadata.insert(
            "zfs_lifecycle".to_string(),
            ZFS_LIFECYCLE_RETAINED_SNAPSHOT.to_string(),
        );
        metadata.insert("resource_branch_id".to_string(), branch_id.clone());
        metadata.insert("resource_intent_token".to_string(), token.clone());
        if !workspace_relpath.as_os_str().is_empty() {
            metadata.insert(
                "workspace_relpath".to_string(),
                workspace_relpath.to_string_lossy().to_string(),
            );
        }
        Ok(ZfsRetainedSnapshotPlan {
            source_dataset: dataset,
            snapshot_name,
            label: label.map(str::to_string),
            metadata,
            identity: Self::planned_identity_with_lifecycle(
                &branch_id,
                &token,
                &Self::resource_owner(),
                ZFS_LIFECYCLE_RETAINED_SNAPSHOT,
            ),
        })
    }

    /// Plan an independent durable starting-point dataset and its direct
    /// snapshot without allocating either member.
    ///
    /// `storage_root` identifies the stable ZFS filesystem below which the
    /// owned child is created. Callers must pass the original project storage
    /// root, not a temporary restored clone, so the published closure has no
    /// unrecorded origin dependency.
    pub fn plan_starting_point(
        &self,
        storage_root: &Path,
        label: Option<&str>,
        operation_id: &str,
    ) -> Result<ZfsStartingPointPlan> {
        crate::resource_provider::validate_embeddable_branch_id(operation_id)?;
        let (source_dataset, _) = self.get_dataset_and_mountpoint_for_path(storage_root)?;
        self.daemon_client
            .validate_zfs_owned_create_protocol(&source_dataset)
            .map_err(|error| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "ZFS daemon cannot allocate a starting-point child below '{source_dataset}': {error}"
                ))
            })?;

        let branch_id = format!("starting-point-{operation_id}");
        let token = format!("zfs-starting-point-{operation_id}");
        let dataset = format!("{source_dataset}/ah_starting_point_{operation_id}");
        let snapshot =
            crate::resource_provider::zfs_identity::plan_snapshot_name(&dataset, &branch_id);
        let closure = ZfsStartingPointClosureIdentity::new(dataset, snapshot)
            .map_err(|error| ah_fs_snapshots_traits::Error::provider(error.to_string()))?;
        Ok(ZfsStartingPointPlan {
            closure,
            label: label.map(str::to_string),
            identity: Self::planned_identity(&branch_id, &token, &Self::resource_owner()),
        })
    }

    fn validate_starting_point_candidate(
        plan: &ZfsStartingPointPlan,
        candidate: &ResourceIntent,
    ) -> anyhow::Result<()> {
        let planned_name = plan.closure.to_resource_identity()?;
        if candidate.provider != LedgerProvider::Zfs
            || candidate.resource_kind != ZFS_STARTING_POINT_CANDIDATE_KIND
            || candidate.branch_id != plan.branch_id()
            || candidate.idempotency_token != plan.idempotency_token()
            || candidate.planned_name != planned_name
            || candidate.state != ResourceIntentState::Creating
            || candidate.resource_identity.is_some()
        {
            anyhow::bail!(
                "ZFS starting-point allocation requires the exact unpromoted candidate intent"
            );
        }
        Ok(())
    }

    /// Allocate the independent dataset after its complete closure candidate is
    /// durable. The returned workspace is the persistent dataset itself; callers
    /// populate and snapshot it before atomically publishing the candidate.
    pub async fn allocate_starting_point_after_candidate(
        &self,
        plan: &ZfsStartingPointPlan,
        candidate: &ResourceIntent,
        mode: WorkingCopyMode,
    ) -> anyhow::Result<PreparedWorkspace> {
        let provider = self.clone();
        let allocation_plan = plan.clone();
        self.allocate_starting_point_after_candidate_with(plan, candidate, move || async move {
            tokio::task::spawn_blocking(move || {
                let mountpoint = provider
                    .daemon_client
                    .create_zfs_owned(allocation_plan.dataset(), allocation_plan.identity.clone())
                    .map_err(|error| {
                        anyhow::anyhow!(
                            "failed to create or adopt starting-point ZFS dataset '{}': {error}",
                            allocation_plan.dataset()
                        )
                    })?;
                let exec_path = PathBuf::from(mountpoint);
                if !exec_path.is_dir() {
                    anyhow::bail!(
                        "starting-point ZFS dataset '{}' returned unusable mountpoint '{}'",
                        allocation_plan.dataset(),
                        exec_path.display()
                    );
                }
                Ok(PreparedWorkspace {
                    exec_path,
                    working_copy: mode,
                    provider: SnapshotProviderKind::Zfs,
                    cleanup_token: format!(
                        "zfs:starting-point-candidate:{}",
                        allocation_plan.idempotency_token()
                    ),
                })
            })
            .await
            .map_err(|error| {
                anyhow::anyhow!("starting-point ZFS allocation worker failed: {error}")
            })?
        })
        .await
    }

    async fn allocate_starting_point_after_candidate_with<F, Fut>(
        &self,
        plan: &ZfsStartingPointPlan,
        candidate: &ResourceIntent,
        allocate: F,
    ) -> anyhow::Result<PreparedWorkspace>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = anyhow::Result<PreparedWorkspace>>,
    {
        Self::validate_starting_point_candidate(plan, candidate)?;
        allocate().await
    }

    /// Snapshot a populated candidate dataset under the same exact authority.
    /// This does not promote the candidate; publication remains a separate
    /// tenant-scoped atomic database operation.
    pub async fn snapshot_starting_point_candidate(
        &self,
        plan: &ZfsStartingPointPlan,
        candidate: &ResourceIntent,
        workspace: &PreparedWorkspace,
    ) -> anyhow::Result<SnapshotRef> {
        Self::validate_starting_point_candidate(plan, candidate)?;
        if workspace.provider != SnapshotProviderKind::Zfs {
            anyhow::bail!("starting-point ZFS snapshot received a non-ZFS workspace");
        }
        let provider = self.clone();
        let allocation_plan = plan.clone();
        let workspace_path = workspace.exec_path.clone();
        tokio::task::spawn_blocking(move || {
            provider
                .daemon_client
                .snapshot_zfs_owned(
                    allocation_plan.dataset(),
                    allocation_plan.snapshot(),
                    allocation_plan.identity.clone(),
                )
                .map_err(|error| {
                    anyhow::anyhow!(
                        "failed to create or adopt starting-point ZFS snapshot '{}': {error}",
                        allocation_plan.snapshot()
                    )
                })?;
            let mut metadata = HashMap::new();
            metadata.insert("dataset".to_string(), allocation_plan.dataset().to_string());
            metadata.insert(
                "mountpoint".to_string(),
                workspace_path.to_string_lossy().to_string(),
            );
            metadata.insert(
                "workspace_path".to_string(),
                workspace_path.to_string_lossy().to_string(),
            );
            metadata.insert("timestamp".to_string(), chrono::Utc::now().to_rfc3339());
            metadata.insert("zfs_starting_point_closure".to_string(), "v1".to_string());
            metadata.insert(
                "resource_branch_id".to_string(),
                allocation_plan.branch_id().to_string(),
            );
            metadata.insert(
                "resource_intent_token".to_string(),
                allocation_plan.idempotency_token().to_string(),
            );
            Ok(SnapshotRef {
                id: allocation_plan.snapshot().to_string(),
                label: allocation_plan.label.clone(),
                provider: SnapshotProviderKind::Zfs,
                meta: metadata,
            })
        })
        .await
        .map_err(|error| anyhow::anyhow!("starting-point ZFS snapshot worker failed: {error}"))?
    }

    /// Delete an exact published starting-point closure. The direct snapshot is
    /// always deleted before its dataset; no recursive destroy is issued.
    pub fn delete_starting_point_closure_exact(
        &self,
        closure: &ZfsStartingPointClosureIdentity,
        branch_id: &str,
        lease_id: &str,
    ) -> Result<()> {
        let actions = zfs_starting_point_cleanup_plan(closure)?;
        execute_zfs_cleanup_plan(
            &self.daemon_client,
            &actions,
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
            Some((branch_id, lease_id)),
        )
    }

    /// Confirm both exact closure members absent before durable finalization.
    pub fn confirm_starting_point_closure_absent_exact(
        &self,
        closure: &ZfsStartingPointClosureIdentity,
        branch_id: &str,
        lease_id: &str,
    ) -> Result<bool> {
        let policy =
            Self::exact_resource_policy(ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE, branch_id, lease_id);
        for target in [&closure.snapshot, &closure.dataset] {
            self.daemon_client
                .confirm_zfs_absent_exact(target, policy.clone())
                .map_err(|error| ah_fs_snapshots_traits::Error::provider(error.to_string()))?;
        }
        Ok(true)
    }

    /// Create or adopt the planned retained snapshot through the ZFS daemon.
    ///
    /// Only after the plan's intent is durable: in-process that is
    /// [`Self::allocate_retained_snapshot_after_intent`]; inside an agent's
    /// sandbox the intent is committed through the Agent Harbor daemon first
    /// (`ah_snapshot_service::session_intents`), which is why this is public.
    pub fn allocate_retained_snapshot_plan(
        &self,
        plan: &ZfsRetainedSnapshotPlan,
    ) -> Result<SnapshotRef> {
        timed_zfs_operation("zfs_snapshot_create", &plan.snapshot_name, || {
            self.daemon_client.snapshot_zfs_owned(
                &plan.source_dataset,
                &plan.snapshot_name,
                plan.identity.clone(),
            )
        })
        .map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to create or adopt retained ZFS snapshot: {error}"
            ))
        })?;
        Ok(SnapshotRef {
            id: plan.snapshot_name.clone(),
            label: plan.label.clone(),
            provider: SnapshotProviderKind::Zfs,
            meta: plan.metadata.clone(),
        })
    }

    /// Allocate a retained snapshot only after its exact plan is durable. Raw
    /// trait allocation is disabled below, making this the production ZFS
    /// SnapshotRef creation boundary.
    pub async fn allocate_retained_snapshot_after_intent(
        &self,
        store: &ResourceIntentStore,
        plan: &ZfsRetainedSnapshotPlan,
    ) -> anyhow::Result<(SnapshotRef, ResourceIntent)> {
        let provider = self.clone();
        let allocation_plan = plan.clone();
        self.allocate_retained_snapshot_after_intent_with(store, plan, move |_intent| async move {
            tokio::task::spawn_blocking(move || {
                provider.allocate_retained_snapshot_plan(&allocation_plan)
            })
            .await
            .map_err(|error| anyhow::anyhow!("retained ZFS allocation worker failed: {error}"))?
            .map_err(anyhow::Error::from)
        })
        .await
    }

    async fn allocate_retained_snapshot_after_intent_with<F, Fut>(
        &self,
        store: &ResourceIntentStore,
        plan: &ZfsRetainedSnapshotPlan,
        allocate: F,
    ) -> anyhow::Result<(SnapshotRef, ResourceIntent)>
    where
        F: FnOnce(ResourceIntent) -> Fut,
        Fut: std::future::Future<Output = anyhow::Result<SnapshotRef>>,
    {
        let intent_plan = plan.intent_plan();
        let expected_identity = plan.snapshot_name.clone();
        store.ensure_branch(&intent_plan.branch_id).await?;
        store
            .provision_fenced(&intent_plan, move |intent| async move {
                let snapshot = allocate(intent)
                    .await
                    .map_err(|error| ah_local_db::Error::generic(format!("{error:#}")))?;
                if snapshot.id != expected_identity {
                    return Err(ah_local_db::Error::generic(format!(
                        "retained ZFS allocation returned '{}' instead of planned identity '{}'",
                        snapshot.id, expected_identity
                    )));
                }
                Ok((snapshot, expected_identity))
            })
            .await
            .map_err(anyhow::Error::from)
    }

    /// Explicitly delete a retained snapshot through its durable intent. This
    /// path is never called by stale-owner reconciliation or lease expiry; only
    /// a caller holding the returned `SnapshotRef` can request it.
    pub async fn delete_retained_snapshot_after_intent(
        &self,
        store: &ResourceIntentStore,
        snapshot: &SnapshotRef,
    ) -> anyhow::Result<ResourceIntent> {
        let delete_provider = self.clone();
        let delete_target = snapshot.id.clone();
        let confirm_provider = self.clone();
        let confirm_target = snapshot.id.clone();
        self.delete_retained_snapshot_after_intent_with(
            store,
            snapshot,
            move |intent| async move {
                tokio::task::spawn_blocking(move || {
                    delete_provider.cleanup_retained_snapshot_exact(
                        &delete_target,
                        &intent.branch_id,
                        &intent.idempotency_token,
                    )
                })
                .await
                .map_err(|error| anyhow::anyhow!("retained ZFS delete worker failed: {error}"))?
                .map_err(anyhow::Error::from)
            },
            move |intent| async move {
                tokio::task::spawn_blocking(move || {
                    confirm_provider.confirm_retained_snapshot_absent_exact(
                        &confirm_target,
                        &intent.branch_id,
                        &intent.idempotency_token,
                    )
                })
                .await
                .map_err(|error| {
                    anyhow::anyhow!("retained ZFS confirmation worker failed: {error}")
                })?
                .map_err(anyhow::Error::from)
            },
        )
        .await
    }

    async fn delete_retained_snapshot_after_intent_with<C, CF, O, OF>(
        &self,
        store: &ResourceIntentStore,
        snapshot: &SnapshotRef,
        cleanup: C,
        confirm_absent: O,
    ) -> anyhow::Result<ResourceIntent>
    where
        C: FnOnce(ResourceIntent) -> CF,
        CF: std::future::Future<Output = anyhow::Result<()>>,
        O: FnOnce(ResourceIntent) -> OF,
        OF: std::future::Future<Output = anyhow::Result<bool>>,
    {
        let intent = self.resolve_retained_snapshot_intent(store, snapshot).await?;
        let cleanup_intent = intent.clone();
        let confirm_intent = intent.clone();
        run_zfs_cleanup_state_machine(
            store,
            &intent,
            || cleanup(cleanup_intent),
            || confirm_absent(confirm_intent),
        )
        .await?;
        store
            .get(&intent.id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("retained ZFS intent vanished after cleanup"))
    }

    /// Refuse a `SnapshotRef` that is not a retained ZFS snapshot's: another
    /// provider, or conflicting client lifecycle metadata. The check
    /// [`Self::delete_retained_snapshot_after_intent`] makes before it reads
    /// the intent; public for the sandboxed path.
    pub fn check_retained_snapshot_ref(snapshot: &SnapshotRef) -> anyhow::Result<()> {
        if snapshot.provider != SnapshotProviderKind::Zfs {
            anyhow::bail!("retained ZFS cleanup received a non-ZFS SnapshotRef");
        }
        validate_zfs_snapshot_client_lifecycle(snapshot).map_err(anyhow::Error::from)
    }

    async fn resolve_retained_snapshot_intent(
        &self,
        store: &ResourceIntentStore,
        snapshot: &SnapshotRef,
    ) -> anyhow::Result<ResourceIntent> {
        Self::check_retained_snapshot_ref(snapshot)?;
        let branch_id = snapshot
            .meta
            .get("resource_branch_id")
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
            anyhow::anyhow!("retained ZFS snapshot is missing durable branch id")
        })?;
        let token = snapshot
            .meta
            .get("resource_intent_token")
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow::anyhow!("retained ZFS snapshot is missing intent token"))?;
        let intent = store.get_by_token(token).await?.ok_or_else(|| {
            anyhow::anyhow!("refusing retained ZFS cleanup without a matching resource intent")
        })?;
        if intent.provider != LedgerProvider::Zfs
            || intent.resource_kind != "persistent-retained-snapshot"
            || intent.branch_id != branch_id.as_str()
            || intent.idempotency_token != token.as_str()
            || intent.planned_name != snapshot.id.as_str()
            || intent
                .resource_identity
                .as_deref()
                .is_some_and(|identity| identity != snapshot.id)
        {
            anyhow::bail!("retained ZFS SnapshotRef does not match its durable resource intent");
        }
        Ok(intent)
    }

    /// Plan an ordinary private snapshot/clone workspace without allocating it.
    pub fn plan_writable_workspace(
        &self,
        repo: &Path,
        branch_id: &str,
        token: &str,
        owner: &str,
    ) -> Result<ZfsWorkspaceAllocationPlan> {
        let (dataset, dataset_mountpoint) = self.get_dataset_and_mountpoint_for_path(repo)?;
        self.daemon_client.validate_zfs_owned_protocol(&dataset).map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "ZFS daemon cannot perform owned operations on dataset '{dataset}': {error}"
            ))
        })?;
        let workspace_relpath = Self::normalize_dataset_relpath(
            repo.strip_prefix(&dataset_mountpoint).map_err(|error| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Failed to compute dataset-relative workspace path: {error}"
                ))
            })?,
        )?;
        let snapshot =
            crate::resource_provider::zfs_identity::plan_snapshot_name(&dataset, branch_id);
        let clone = crate::resource_provider::zfs_identity::plan_clone_name(&dataset, branch_id);
        Ok(ZfsWorkspaceAllocationPlan {
            source_dataset: dataset,
            origin_snapshot: snapshot.clone(),
            private_snapshot: Some(snapshot),
            clone,
            workspace_relpath,
            identity: Self::planned_identity(branch_id, token, owner),
        })
    }

    /// Plan a writable clone of a retained starting-point snapshot.
    pub fn plan_branch_from_snapshot(
        &self,
        snap: &SnapshotRef,
        branch_id: &str,
        token: &str,
        owner: &str,
    ) -> Result<ZfsWorkspaceAllocationPlan> {
        let dataset = snap
            .meta
            .get("dataset")
            .cloned()
            .or_else(|| snap.id.split('@').next().map(str::to_string))
            .filter(|dataset| !dataset.is_empty())
            .ok_or_else(|| {
                ah_fs_snapshots_traits::Error::provider("ZFS snapshot has no dataset")
            })?;
        self.daemon_client.validate_zfs_owned_protocol(&dataset).map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "ZFS daemon cannot perform owned operations on dataset '{dataset}': {error}"
            ))
        })?;
        Ok(ZfsWorkspaceAllocationPlan {
            source_dataset: dataset.clone(),
            origin_snapshot: snap.id.clone(),
            private_snapshot: None,
            clone: crate::resource_provider::zfs_identity::plan_clone_name(&dataset, branch_id),
            workspace_relpath: Self::parse_workspace_relpath(&snap.meta)?.unwrap_or_default(),
            identity: Self::planned_identity(branch_id, token, owner),
        })
    }

    /// Execute a previously persisted plan. Reissuing the same plan adopts only
    /// matching resources, making both allocation crash boundaries replay-safe.
    fn allocate_workspace_plan(
        &self,
        plan: &ZfsWorkspaceAllocationPlan,
        mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        let branch = std::str::from_utf8(&plan.identity.branch).map_err(|_| {
            ah_fs_snapshots_traits::Error::provider("planned ZFS branch identity is not UTF-8")
        })?;
        let lease_id = std::str::from_utf8(&plan.identity.lease_id).map_err(|_| {
            ah_fs_snapshots_traits::Error::provider("planned ZFS lease identity is not UTF-8")
        })?;
        let mut partial_cleanup =
            PartialZfsCleanup::new_exact(&self.daemon_client, branch, lease_id);
        if let Some(snapshot) = &plan.private_snapshot {
            // Opt-in free-space guard: refuse a *new* branch snapshot when the
            // dataset is below the operator-configured floor. Only fresh
            // branches carry a `private_snapshot`; a re-clone from an existing
            // snapshot (resume) has none and is never blocked here. The guard
            // fails open on any probe error so it never spuriously blocks.
            if let Some(floor) = configured_min_free_bytes() {
                if let Some(available) = dataset_available_bytes(&plan.source_dataset) {
                    if let Some(message) =
                        insufficient_free_space_refusal(&plan.source_dataset, available, floor)
                    {
                        return Err(ah_fs_snapshots_traits::Error::provider(message));
                    }
                }
            }
            partial_cleanup.track_snapshot(snapshot.clone());
            timed_zfs_operation("zfs_snapshot_create", snapshot, || {
                self.daemon_client.snapshot_zfs_owned(
                    &plan.source_dataset,
                    snapshot,
                    plan.identity.clone(),
                )
            })
            .map_err(|error| {
                let error = error.to_string();
                let hint = snapshot_out_of_space_hint(&plan.source_dataset, &error)
                    .map(|hint| format!(". {hint}"))
                    .unwrap_or_default();
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Failed to create or adopt ZFS snapshot: {error}{hint}"
                ))
            })?;
        }
        partial_cleanup.track_clone(plan.clone.clone());
        // The daemon mounts the clone as part of servicing this request, so the
        // duration reported here is create-and-mount, not create alone.
        let mountpoint = timed_zfs_operation("zfs_clone_create", &plan.clone, || {
            self.daemon_client.clone_zfs_owned(
                &plan.origin_snapshot,
                &plan.clone,
                plan.identity.clone(),
            )
        })
        .map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to create or adopt ZFS clone: {error}"
            ))
        })?;
        let returned_mountpoint = mountpoint
            .map(|path| path.trim().to_string())
            .filter(|path| {
                !path.is_empty()
                    && !matches!(path.as_str(), "-" | "none" | "legacy")
                    && Path::new(path).is_absolute()
            })
            .map(PathBuf::from)
            .ok_or_else(|| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Privileged ZFS daemon created or adopted clone '{}' but did not return a usable absolute mountpoint; refusing local privilege fallback",
                    plan.clone
                ))
            })?;
        let observed_mountpoint = Self::get_mounted_dataset_mountpoint(&plan.clone)?;
        let clone_mountpoint = Self::validate_daemon_clone_mountpoint(
            &plan.clone,
            returned_mountpoint,
            observed_mountpoint,
        )?;
        let exec_path = clone_mountpoint.join(&plan.workspace_relpath);
        if !exec_path.is_dir() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "ZFS clone mounted at '{}' but workspace path '{}' was not found",
                clone_mountpoint.display(),
                exec_path.display()
            )));
        }
        let workspace = PreparedWorkspace {
            exec_path,
            working_copy: mode,
            provider: SnapshotProviderKind::Zfs,
            cleanup_token: plan.cleanup_token(),
        };
        partial_cleanup.disarm();
        Ok(workspace)
    }

    /// Execute a production allocation only after its stable plan has been
    /// committed to the M1 ledger. The callback boundary is intentionally
    /// public so every higher-level session/branch path shares identical replay
    /// validation and R2 identity writeback.
    pub async fn allocate_plan_after_intent(
        &self,
        store: &ResourceIntentStore,
        plan: &ZfsWorkspaceAllocationPlan,
        mode: WorkingCopyMode,
    ) -> anyhow::Result<(PreparedWorkspace, ResourceIntent)> {
        self.allocate_plan_after_intent_with_kind(store, plan, mode, plan.resource_kind())
            .await
    }

    /// Execute a persisted production plan with an explicit durable lifecycle
    /// kind. Session workspaces use the plan's ephemeral kind; user-created
    /// branches prefix it with `persistent-` so owner-process loss can never
    /// become implicit deletion authority for durable branch data.
    pub async fn allocate_plan_after_intent_with_kind(
        &self,
        store: &ResourceIntentStore,
        plan: &ZfsWorkspaceAllocationPlan,
        mode: WorkingCopyMode,
        resource_kind: &str,
    ) -> anyhow::Result<(PreparedWorkspace, ResourceIntent)> {
        if resource_kind.trim().is_empty() {
            anyhow::bail!("ZFS resource intent kind must not be empty");
        }
        let branch_id = std::str::from_utf8(&plan.identity.branch)
            .map_err(|_| anyhow::anyhow!("planned ZFS branch identity is not UTF-8"))?;
        let intent_plan = ResourceIntentPlan {
            branch_id: branch_id.to_string(),
            provider: LedgerProvider::Zfs,
            resource_kind: resource_kind.to_string(),
            planned_name: plan.planned_name().to_string(),
            idempotency_token: plan.idempotency_token().to_string(),
        };
        let provider = self.clone();
        let allocation_plan = plan.clone();
        let identity = plan.planned_name().to_string();
        allocate_zfs_after_intent(store, &intent_plan, || async move {
            let workspace = tokio::task::spawn_blocking(move || {
                provider.allocate_workspace_plan(&allocation_plan, mode)
            })
            .await
            .map_err(|error| anyhow::anyhow!("ZFS allocation worker failed: {error}"))?
            .map_err(anyhow::Error::from)?;
            Ok((workspace, identity))
        })
        .await
    }

    /// Renew a production workspace lease through the privileged daemon.
    pub fn renew_workspace_lease(
        &self,
        targets: Vec<String>,
        branch_id: &str,
        token: &str,
        owner: &str,
        ttl: std::time::Duration,
    ) -> Result<()> {
        let mut identity = Self::planned_identity(branch_id, token, owner);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        identity.lease_expires_epoch = now.saturating_add(ttl.as_secs().max(1));
        self.daemon_client
            .renew_zfs_lease(targets, identity)
            .map_err(|error| ah_fs_snapshots_traits::Error::provider(error.to_string()))
    }

    /// Check if ZFS is available on this system.
    fn zfs_available() -> bool {
        // Available on Linux and macOS (OpenZFS)
        if !cfg!(any(target_os = "linux", target_os = "macos")) {
            return false;
        }

        // Check if the zfs command exists. See `BtrfsProvider::btrfs_available`
        // for why this is an in-process `PATH` walk rather than a spawn of the
        // external `which(1)`.
        which::which("zfs").is_ok()
    }

    /// Get the filesystem type for a given path.
    fn fs_type(path: &Path) -> Result<String> {
        // Try Linux syntax first (stat -f -c %T)
        let stat_fs_name = {
            let linux_output = std::process::Command::new("stat")
                .args(["-f", "-c", "%T"])
                .arg(path)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .reliable_output()?;

            if linux_output.status.success() {
                let name = String::from_utf8_lossy(&linux_output.stdout).trim().to_string();
                // stat(2) reports the f_type magic number as a human-readable name.
                // ZFS is recognised natively on kernels with built-in ZFS support,
                // so trust the answer immediately when it says "zfs".
                if name == "zfs" {
                    return Ok(name);
                }
                // For other filesystem types (e.g. "tmpfs", "ext2/ext3"), remember
                // the result but don't return yet — file-backed or ZVOL-backed ZFS
                // test pools often report a misleading underlying fs type. We need
                // to probe the ZFS dataset list before concluding this isn't ZFS.
                Some(name)
            } else {
                None
            }
        };

        // Fall back to checking mount output for ZFS (works on macOS and Linux)
        let mount_output = std::process::Command::new("mount")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .reliable_output()?;

        if mount_output.status.success() {
            let mount_stdout = String::from_utf8_lossy(&mount_output.stdout);
            // Find the *most specific* (longest) mount point that contains our
            // path, and report ZFS only if that winning mount is a ZFS mount.
            // A naive "first zfs line whose mountpoint is a prefix" check is
            // wrong on ZFS-root systems: the root dataset is mounted at "/",
            // which is an ancestor of every path (including /proc), so it would
            // misclassify non-ZFS pseudo-filesystems as ZFS. The kernel resolves
            // a path to the deepest matching mount, so we must do the same.
            let mut best_len: Option<usize> = None;
            let mut best_is_zfs = false;
            for line in mount_stdout.lines() {
                // Linux `mount` format: "<dev> on <mountpoint> type <fstype> (...)"
                let mut parts = line.split_whitespace();
                let _dev = parts.next();
                if parts.next() != Some("on") {
                    continue;
                }
                let Some(mount_point) = parts.next() else {
                    continue;
                };
                let is_zfs = parts.next() == Some("type") && parts.next() == Some("zfs");
                if Path::new(path).starts_with(mount_point) {
                    let len = mount_point.len();
                    if best_len.map(|b| len > b).unwrap_or(true) {
                        best_len = Some(len);
                        best_is_zfs = is_zfs;
                    }
                }
            }
            if best_is_zfs {
                return Ok("zfs".to_string());
            }
            // If the deepest matching mount is explicitly non-ZFS, trust that and
            // don't fall through to the dataset-list probe below.
            if best_len.is_some() {
                if let Some(name) = stat_fs_name {
                    return Ok(name);
                }
            }
        }

        // Final fallback: query ZFS directly for datasets whose mountpoint
        // contains our path. This catches file-backed or ZVOL-backed pools
        // whose mounts don't appear in `/proc/mounts` with a "zfs" type.
        // See https://github.com/openzfs/zfs/issues/4984
        let zfs_list = std::process::Command::new("zfs")
            .args(["list", "-H", "-o", "mountpoint"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .reliable_output();

        if let Ok(output) = zfs_list {
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                for line in stdout.lines() {
                    let mountpoint = line.trim();
                    if !mountpoint.is_empty()
                        && mountpoint != "-"
                        && mountpoint != "none"
                        && path.starts_with(mountpoint)
                    {
                        return Ok("zfs".to_string());
                    }
                }
            }
        }

        // Return the stat result if we got one, otherwise report failure.
        match stat_fs_name {
            Some(name) => Ok(name),
            None => Err(ah_fs_snapshots_traits::Error::provider(
                "Failed to determine filesystem type",
            )),
        }
    }

    /// Where the privileged daemon mounts `clone_dataset` for `uid` below a
    /// clone mount `root`: `<root>/<uid>/<component>`, in the uid's own
    /// directory, which no other user may reach.
    fn temporary_clone_mountpoint_in(root: &Path, uid: u32, clone_dataset: &str) -> PathBuf {
        ah_domain_types::zfs_clone_mountpoint_in(root, uid, clone_dataset)
    }

    /// Where a dataset is currently mounted, or `None` when it is not mounted.
    ///
    /// Public because a clone's mount state is the difference between a usable
    /// branch working copy and an empty directory: `ah branch exec` must refuse
    /// to run in a recorded `exec_path` whose clone is not mounted, or it would
    /// run the command in a bare directory under `/tmp` while reporting that it
    /// was running in the branch.
    pub fn mounted_dataset_mountpoint(dataset: &str) -> Result<Option<PathBuf>> {
        Self::get_mounted_dataset_mountpoint(dataset)
    }

    /// Resolve an already-mounted dataset through the unprivileged ZFS query
    /// interface. This never changes mount state; all privileged mount
    /// mutations remain owned daemon operations.
    fn get_mounted_dataset_mountpoint(dataset: &str) -> Result<Option<PathBuf>> {
        let output = std::process::Command::new("zfs")
            .arg("mount")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .reliable_output()
            .map_err(|error| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Failed to query ZFS mounts: {error}"
                ))
            })?;
        if !output.status.success() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to query ZFS mounts: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }

        for (idx, line) in String::from_utf8_lossy(&output.stdout).lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || (idx == 0 && line.starts_with("Filesystem")) {
                continue;
            }
            let mut parts = line.split_whitespace();
            if let (Some(name), Some(mountpoint)) = (parts.next(), parts.next()) {
                if name == dataset {
                    return Ok(Some(PathBuf::from(mountpoint)));
                }
            }
        }
        Ok(None)
    }

    fn validate_daemon_clone_mountpoint(
        dataset: &str,
        returned: PathBuf,
        observed: Option<PathBuf>,
    ) -> Result<PathBuf> {
        // The daemon mounts a clone in the directory of the uid it read from
        // this connection's peer credentials: this process's effective uid.
        // SAFETY: geteuid has no preconditions and cannot fail.
        let uid = unsafe { libc::geteuid() };
        Self::validate_daemon_clone_mountpoint_in(
            Path::new(ah_domain_types::ZFS_CLONE_MOUNT_ROOT),
            uid,
            dataset,
            returned,
            observed,
        )
    }

    fn validate_daemon_clone_mountpoint_in(
        root: &Path,
        uid: u32,
        dataset: &str,
        returned: PathBuf,
        observed: Option<PathBuf>,
    ) -> Result<PathBuf> {
        let expected = Self::temporary_clone_mountpoint_in(root, uid, dataset);
        if returned != expected {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Privileged ZFS daemon returned unauthorized mountpoint '{}' for clone '{dataset}'; expected '{}'",
                returned.display(),
                expected.display()
            )));
        }
        let observed = observed.ok_or_else(|| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Privileged ZFS daemon returned mountpoint '{}' for clone '{dataset}', but the clone is not present in the authoritative mounted-dataset list",
                returned.display()
            ))
        })?;
        if observed != returned {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Privileged ZFS daemon returned mountpoint '{}' for clone '{dataset}', but ZFS reports '{}'",
                returned.display(),
                observed.display()
            )));
        }
        let metadata = std::fs::symlink_metadata(&returned).map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "ZFS clone '{dataset}' mountpoint '{}' cannot be inspected: {error}",
                returned.display()
            ))
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "ZFS clone '{dataset}' mountpoint '{}' is not a real directory",
                returned.display()
            )));
        }
        Ok(returned)
    }

    fn normalize_dataset_relpath(relpath: &Path) -> Result<PathBuf> {
        if relpath.as_os_str().is_empty() {
            return Ok(PathBuf::new());
        }

        if relpath.is_absolute() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Invalid workspace relpath '{}': must be relative",
                relpath.display()
            )));
        }

        let mut normalized = PathBuf::new();
        for component in relpath.components() {
            match component {
                Component::CurDir => {}
                Component::Normal(part) => normalized.push(part),
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(ah_fs_snapshots_traits::Error::provider(format!(
                        "Invalid workspace relpath '{}': contains disallowed component {:?}",
                        relpath.display(),
                        component
                    )));
                }
            }
        }

        Ok(normalized)
    }

    fn parse_workspace_relpath(meta: &HashMap<String, String>) -> Result<Option<PathBuf>> {
        let Some(value) = meta.get("workspace_relpath") else {
            return Ok(None);
        };
        let raw = value.trim();
        if raw.is_empty() {
            return Ok(None);
        }

        let relpath = PathBuf::from(raw);
        let normalized = Self::normalize_dataset_relpath(&relpath)?;
        Ok(Some(normalized))
    }

    /// Get the ZFS dataset and mountpoint for a given path.
    fn get_dataset_and_mountpoint_for_path(&self, path: &Path) -> Result<(String, PathBuf)> {
        fn best_match_for_path<'a>(
            path: &Path,
            candidates: impl IntoIterator<Item = (String, PathBuf)> + 'a,
        ) -> Option<(String, PathBuf)> {
            candidates
                .into_iter()
                .filter(|(_, mount)| path.starts_with(mount))
                .max_by_key(|(_, mount)| mount.to_string_lossy().len())
        }

        // First try using `zfs mount` to find mounted datasets and their mountpoints.
        let mount_output = std::process::Command::new("zfs")
            .args(["mount"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .reliable_output()?;

        if mount_output.status.success() {
            let mut candidates = Vec::new();
            for (idx, line) in String::from_utf8_lossy(&mount_output.stdout).lines().enumerate() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }

                // Skip header line: "Filesystem Mountpoint"
                if idx == 0 && line.starts_with("Filesystem") {
                    continue;
                }

                let mut parts = line.split_whitespace();
                let Some(dataset) = parts.next() else {
                    continue;
                };
                let Some(mountpoint) = parts.next() else {
                    continue;
                };

                if mountpoint == "-" || mountpoint == "none" || mountpoint == "legacy" {
                    continue;
                }

                candidates.push((dataset.to_string(), PathBuf::from(mountpoint)));
            }

            if let Some(best) = best_match_for_path(path, candidates) {
                return Ok(best);
            }
        }

        // Fallback to `zfs list` for datasets that might not be mounted (or when `zfs mount`
        // output isn't accessible to the current user).
        let output = std::process::Command::new("zfs")
            .args(["list", "-H", "-o", "name,mountpoint"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .reliable_output()?;

        if !output.status.success() {
            return Err(ah_fs_snapshots_traits::Error::provider(
                "Failed to list ZFS datasets",
            ));
        }

        // Build a map of actual mounts for legacy datasets
        let actual_mounts = Self::get_actual_zfs_mounts()?;

        let datasets: Vec<(String, String)> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let parts: Vec<&str> = line.split('\t').collect();
                if parts.len() == 2 {
                    let (name, mount) = (parts[0].to_string(), parts[1].to_string());

                    // Handle legacy mountpoints by checking actual mount table
                    let effective_mount = if mount == "legacy" {
                        // Look up actual mount point from /proc/mounts
                        actual_mounts.get(&name).map(|s| s.as_str()).unwrap_or("")
                    } else {
                        &mount
                    };

                    // Filter out non-mounted datasets and root
                    if !effective_mount.is_empty()
                        && effective_mount != "none"
                        && effective_mount != "/"
                        && path.starts_with(effective_mount)
                    {
                        tracing::debug!(
                            dataset = %name,
                            mountpoint = %effective_mount,
                            "Found matching ZFS dataset for path"
                        );
                        Some((name, effective_mount.to_string()))
                    } else {
                        None
                    }
                } else {
                    None
                }
            })
            .collect();

        // Find the dataset with the longest mountpoint that contains the path
        let best_match = datasets
            .into_iter()
            .filter(|(_, mount)| path.starts_with(Path::new(mount)))
            .max_by_key(|(_, mount)| mount.len());

        match best_match {
            Some((dataset, mountpoint)) => Ok((dataset, PathBuf::from(mountpoint))),
            None => Err(ah_fs_snapshots_traits::Error::UnsupportedFilesystem {
                path: path.to_path_buf(),
            }),
        }
    }

    /// Get the ZFS dataset for a given path.
    fn get_dataset_for_path(&self, path: &Path) -> Result<String> {
        Ok(self.get_dataset_and_mountpoint_for_path(path)?.0)
    }

    fn capabilities_for_detected_dataset(
        dataset: String,
        daemon_access: ZfsDaemonDatasetAccess,
    ) -> ProviderCapabilities {
        let mut metadata = HashMap::new();
        metadata.insert("dataset".to_string(), dataset.clone());

        match daemon_access {
            ZfsDaemonDatasetAccess::Allowed => ProviderCapabilities {
                kind: SnapshotProviderKind::Zfs,
                score: 90,
                supports_cow_overlay: true,
                notes: vec![format!("Using ZFS dataset: {dataset}")],
                metadata,
            },
            ZfsDaemonDatasetAccess::Unavailable(reason) => ProviderCapabilities {
                kind: SnapshotProviderKind::Zfs,
                score: 0,
                supports_cow_overlay: false,
                notes: vec![
                    format!("ZFS dataset detected: {dataset}"),
                    "ZFS snapshots daemon is not available; enable the \
                     ah-fs-snapshots-daemon system service (on Linux its socket \
                     is /run/agentharborfsd/ah-fs-snapshots-daemon and only \
                     members of the agent-harbor group may use it), or start a \
                     development daemon with `just start-ah-fs-snapshots-daemon`"
                        .to_string(),
                    reason,
                ],
                metadata,
            },
            ZfsDaemonDatasetAccess::Denied(reason) => ProviderCapabilities {
                kind: SnapshotProviderKind::Zfs,
                score: 0,
                supports_cow_overlay: false,
                notes: vec![
                    format!("ZFS dataset detected: {dataset}"),
                    format!("ZFS snapshots daemon cannot manage this dataset: {reason}"),
                ],
                metadata,
            },
        }
    }

    fn daemon_dataset_access(&self, dataset: &str) -> ZfsDaemonDatasetAccess {
        match self.daemon_client.validate_zfs_owned_protocol(dataset) {
            Ok(()) => ZfsDaemonDatasetAccess::Allowed,
            Err(DaemonError::DaemonError(reason)) => ZfsDaemonDatasetAccess::Denied(reason),
            Err(error) => ZfsDaemonDatasetAccess::Unavailable(error.to_string()),
        }
    }

    /// Get actual ZFS mount points from the mount table.
    /// This is needed to support legacy mountpoints which are managed outside ZFS.
    fn get_actual_zfs_mounts() -> Result<HashMap<String, String>> {
        // Read /proc/mounts to find actual ZFS mounts
        let mount_output = std::process::Command::new("mount")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .reliable_output()?;

        if mount_output.status.success() {
            let mount_stdout = String::from_utf8_lossy(&mount_output.stdout);
            Ok(parse_zfs_mounts_from_output(&mount_stdout))
        } else {
            Ok(HashMap::new())
        }
    }

    fn resource_owner() -> String {
        std::env::var("AH_DEPLOYMENT_ID").unwrap_or_else(|_| "ah-local".to_string())
    }

    fn resource_policy(lifecycle: &str) -> ZfsResourcePolicy {
        ZfsResourcePolicy {
            owner: Self::resource_owner().into_bytes(),
            lifecycle: lifecycle.as_bytes().to_vec(),
        }
    }

    fn exact_resource_policy(
        lifecycle: &str,
        branch: &str,
        lease_id: &str,
    ) -> ZfsExactResourcePolicy {
        ZfsExactResourcePolicy {
            owner: Self::resource_owner().into_bytes(),
            branch: branch.as_bytes().to_vec(),
            lease_id: lease_id.as_bytes().to_vec(),
            lifecycle: lifecycle.as_bytes().to_vec(),
        }
    }

    /// Tear down an ephemeral workspace using the stable identity committed in
    /// the resource-intent ledger. The privileged daemon compares this exact
    /// branch/token pair while holding the same mutation lock as lease renewal.
    pub fn cleanup_workspace_exact(
        &self,
        token: &str,
        branch_id: &str,
        lease_id: &str,
    ) -> Result<()> {
        let targets = zfs_cleanup_targets(token)?;
        let plan = if targets.len() == 2 {
            zfs_cow_cleanup_plan(&targets[1], &targets[0])?
        } else {
            zfs_branch_cleanup_plan(&targets[0])?
        };
        let busy_retry_delays: &[Duration] = if self.wait_out_busy_teardown {
            &ZFS_BUSY_RETRY_DELAYS
        } else {
            &[]
        };
        execute_zfs_cleanup_plan_with_busy_retry(
            &self.daemon_client,
            &plan,
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
            Some((branch_id, lease_id)),
            busy_retry_delays,
            &std::thread::sleep,
        )
    }

    /// Resolve and close an ephemeral workspace through its durable intent.
    ///
    /// The caller-supplied token identifies a candidate closure but is never
    /// deletion authority by itself. This method reconstructs the expected
    /// closure from the committed plan, requires an exact match, transitions
    /// the intent to `terminating`, deletes child before origin, and confirms
    /// every target absent before recording terminal state.
    pub async fn cleanup_workspace_after_intent(
        &self,
        store: &ResourceIntentStore,
        cleanup_token: &str,
    ) -> anyhow::Result<ResourceIntent> {
        let intent = resolve_zfs_workspace_cleanup_intent(store, cleanup_token).await?;
        let targets = zfs_cleanup_targets(cleanup_token).map_err(anyhow::Error::from)?;
        let clone = targets
            .first()
            .ok_or_else(|| anyhow::anyhow!("ZFS cleanup token has no clone target"))?
            .clone();
        let delete_provider = self.clone();
        let delete_token = cleanup_token.to_string();
        let delete_branch = intent.branch_id.clone();
        let delete_lease = intent.idempotency_token.clone();
        let confirm_provider = self.clone();
        let confirm_token = cleanup_token.to_string();
        let confirm_branch = intent.branch_id.clone();
        let confirm_lease = intent.idempotency_token.clone();
        run_zfs_cleanup_state_machine(
            store,
            &intent,
            move || async move {
                // Delete retained snapshots taken inside the workspace before
                // its clone: ZFS cannot destroy a dataset with children, and
                // retained rows are deliberately invisible to async
                // reconciliation, so without this cascade the teardown fails
                // and the whole workspace leaks (there is no other deletion
                // path). Each child is deleted by exact name — through its
                // durable intent when the row is visible in this ledger, else
                // through an exact-policy daemon delete verified against the
                // child's own local properties — never via recursive destroy.
                // (The sync `cleanup_workspace_exact` below cannot cascade: it
                // has no store or daemon-listing access. Its callers only roll
                // back failed provisions, which never hold snapshots.)
                //
                // This cascade lives INSIDE the cleanup step, not ahead of the
                // state machine: everything that touches the substrate must
                // happen after `mark_terminating`, because that transition is
                // the only durable record that teardown was entered. Listing
                // the clone's children is a daemon round trip and can fail for
                // reasons that have nothing to do with the decision (no
                // daemon, a dataset outside the allowlist, a pool that is
                // gone). Run before the transition, such a failure left the
                // intent `running` — indistinguishable from "the owner chose
                // to keep this workspace" — so the obligation was silently
                // dropped instead of retried.
                //
                // First, keep every branch that depends on this one (WA3b D1,
                // `specs/CLI/snapshot.md` § `delete`): the daemon promotes
                // the dependent clone of the newest depended-on snapshot, so
                // those snapshots move to it, and reports this branch's own
                // snapshots and the origin a promote charged to it, which go
                // with the clone.
                let prepare = |provider: Self, target: String, branch: String, lease: String| async move {
                    let what = target.clone();
                    tokio::task::spawn_blocking(move || {
                        provider.daemon_client.prepare_zfs_clone_teardown_exact(
                            &target,
                            Self::exact_resource_policy(
                                ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
                                &branch,
                                &lease,
                            ),
                        )
                    })
                    .await
                    .map_err(|error| anyhow::anyhow!("ZFS teardown worker failed: {error}"))?
                    .map_err(|error| {
                        anyhow::anyhow!("failed to prepare the teardown of {what}: {error}")
                    })
                };
                let mut teardown = prepare(
                    delete_provider.clone(),
                    clone.clone(),
                    delete_branch.clone(),
                    delete_lease.clone(),
                )
                .await?;
                // Retained snapshots of this branch that nothing depends on
                // and that a promote would move go first, through their own
                // obligations, as every retained snapshot of a deleted
                // branch does; then the promote moves none of them.
                if !teardown.retained_first.is_empty() {
                    delete_provider
                        .cleanup_workspace_retained_children(
                            store,
                            &clone,
                            Some(&teardown.retained_first),
                        )
                        .await?;
                    teardown = prepare(
                        delete_provider.clone(),
                        clone.clone(),
                        delete_branch.clone(),
                        delete_lease.clone(),
                    )
                    .await?;
                    anyhow::ensure!(
                        teardown.retained_first.is_empty(),
                        "retained snapshots of {clone} remain after their deletion: {:?}",
                        teardown.retained_first
                    );
                }
                for charged in &teardown.charged {
                    tracing::info!(
                        component = LOG_COMPONENT,
                        clone = %clone,
                        snapshot = %charged,
                        "charged a moved snapshot to the promoted branch"
                    );
                }
                if let Some(promoted) = &teardown.promoted {
                    tracing::info!(
                        component = LOG_COMPONENT,
                        clone = %clone,
                        promoted = %promoted,
                        "promoted the dependent clone before deleting its parent"
                    );
                }
                delete_provider
                    .delete_exact_targets(&teardown.own_snapshots, &delete_branch, &delete_lease)
                    .await?;
                delete_provider.cleanup_workspace_retained_children(store, &clone, None).await?;
                let origin = teardown.origin.clone();
                let after = delete_provider.clone();
                let (after_branch, after_lease) = (delete_branch.clone(), delete_lease.clone());
                tokio::task::spawn_blocking(move || {
                    delete_provider
                        .cleanup_workspace_exact(&delete_token, &delete_branch, &delete_lease)
                        .map_err(anyhow::Error::from)
                })
                .await
                .map_err(|error| anyhow::anyhow!("ZFS cleanup worker failed: {error}"))??;
                after.delete_exact_targets(origin.as_slice(), &after_branch, &after_lease).await
            },
            move || async move {
                tokio::task::spawn_blocking(move || {
                    confirm_provider
                        .confirm_workspace_absent_exact(
                            &confirm_token,
                            &confirm_branch,
                            &confirm_lease,
                        )
                        .map_err(anyhow::Error::from)
                })
                .await
                .map_err(|error| anyhow::anyhow!("ZFS confirmation worker failed: {error}"))?
            },
        )
        .await?;
        store
            .get(&intent.id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("ZFS workspace intent vanished after cleanup"))
    }

    /// Promote the durable intent this cleanup token names from session-owned
    /// to **persistent**, so the death of the process that allocated the
    /// workspace stops being authority to destroy it.
    ///
    /// The workspace itself is not touched. Only the ledger decides who may
    /// destroy a ZFS closure: `decide_zfs_intent_lease` reads the intent's kind
    /// to answer "may the reaper take this when its owner is gone?", and the
    /// owner-liveness worker reads the same field before it discharges a
    /// cleanup obligation. Promoting the intent therefore moves the workspace
    /// into exactly the class `ah branch create` produces for a user-owned
    /// branch: removable by `ah branch rm`, listed by `ah branch resources`,
    /// surfaced as abandoned once idle, and destroyed by nothing else.
    ///
    /// The R3 substrate markers are left alone **because they are already
    /// correct**: `ah:owner`, `ah:branch`, `ah:lease-id`, `ah:lease-expires`
    /// and `ah:lifecycle` are stamped identically for a session workspace and a
    /// persistent user branch (both are `ah:lifecycle=ephemeral-workspace`
    /// clones under `…-ah_branch_<branch>`), so a promoted workspace is
    /// byte-for-byte indistinguishable on the substrate from one that was
    /// created persistent in the first place. The transport cleanup token is
    /// unchanged too: [`zfs_workspace_cleanup_token_from_intent`] keys on the
    /// kind's `workspace-clone`/`workspace-closure` *suffix*, so every later
    /// token round-trip — including this function's own idempotent replay —
    /// still resolves to the same intent.
    ///
    /// Authorization is the same check a destroy goes through: the token must
    /// name the exact closure of an existing durable intent. A token that does
    /// not is refused rather than allowed to pin an unrelated resource forever.
    pub async fn promote_workspace_intent_to_persistent(
        &self,
        store: &ResourceIntentStore,
        cleanup_token: &str,
    ) -> anyhow::Result<ResourceIntent> {
        let intent = resolve_zfs_workspace_cleanup_intent(store, cleanup_token).await?;
        let promoted = store.promote_intent_to_persistent(&intent.id).await?;
        // A kind the reconciler does not recognize as persistent would leave the
        // resource exactly as reapable as before while reporting success, which
        // is the failure this whole path exists to prevent. Fail loudly instead.
        if !crate::reconciler::zfs_intent_is_persistent(&promoted.resource_kind) {
            anyhow::bail!(
                "promoted ZFS intent {} to resource kind {:?}, which the reconciler does not treat as persistent",
                promoted.id,
                promoted.resource_kind
            );
        }
        Ok(promoted)
    }

    /// Delete each of `targets` under the exact identity of a workspace
    /// closure (`branch_id`, `lease_id`), in order.
    async fn delete_exact_targets(
        &self,
        targets: &[String],
        branch_id: &str,
        lease_id: &str,
    ) -> anyhow::Result<()> {
        for target in targets {
            let provider = self.clone();
            let (target, branch, lease) =
                (target.clone(), branch_id.to_string(), lease_id.to_string());
            tokio::task::spawn_blocking(move || {
                timed_zfs_operation("zfs_delete", &target, || {
                    provider
                        .daemon_client
                        .delete_zfs_exact(
                            &target,
                            Self::exact_resource_policy(
                                ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
                                &branch,
                                &lease,
                            ),
                        )
                        .map_err(|error| {
                            ah_fs_snapshots_traits::Error::snapshot_cleanup(format!(
                                "failed to delete ZFS target {target}: {error}"
                            ))
                        })
                })
            })
            .await
            .map_err(|error| anyhow::anyhow!("ZFS delete worker failed: {error}"))??;
        }
        Ok(())
    }

    /// Delete retained snapshots living on a workspace clone ahead of its
    /// teardown: all of them, or only the ones `only` names (those a promote
    /// would otherwise move away from the deleted branch).
    ///
    /// See the call site in [`Self::cleanup_workspace_after_intent`] for why
    /// explicit teardown cascades while async reconciliation stays hold-only.
    ///
    /// The cascade is substrate-driven: the resource-intent ledger is keyed
    /// by the *invoking* worktree, so snapshots taken with a different
    /// working directory (sandbox worktrees, nested checkouts) record their
    /// intents in a ledger this cleanup cannot see. Listing the clone's
    /// actual children through the daemon is the only complete inventory.
    /// Each child is deleted by exact name: through its durable intent when
    /// the row is visible in this ledger (which also closes the row), else
    /// through an exact-policy daemon delete whose branch/lease come from
    /// the child's own local properties and which the daemon re-verifies
    /// before mutating. Children that are not AH retained snapshots are
    /// left alone so the clone destroy fails loudly instead of
    /// force-deleting foreign state.
    async fn cleanup_workspace_retained_children(
        &self,
        store: &ResourceIntentStore,
        clone: &str,
        only: Option<&[String]>,
    ) -> anyhow::Result<()> {
        let intents = store.list_active(LedgerProvider::Zfs).await?;
        let ledger_refs = workspace_retained_snapshot_refs(&intents, clone);
        let ledger_by_identity: HashMap<&str, &SnapshotRef> =
            ledger_refs.iter().map(|snapshot| (snapshot.id.as_str(), snapshot)).collect();
        let list_provider = self.clone();
        let list_clone = clone.to_string();
        let children = tokio::task::spawn_blocking(move || {
            list_provider.daemon_client.list_zfs_snapshots(&list_clone)
        })
        .await
        .map_err(|error| anyhow::anyhow!("ZFS snapshot-list worker failed: {error}"))?
        .map_err(|error| {
            anyhow::anyhow!("failed to list ZFS snapshots of workspace clone: {error}")
        })?;
        // The daemon lists recursively; only direct snapshots of the clone
        // block its destroy. Anything deeper belongs to a descendant
        // dataset, which the destroy fails loudly on as before.
        let prefix = format!("{clone}@");
        for child in children
            .iter()
            .filter(|name| name.starts_with(&prefix))
            .filter(|name| only.is_none_or(|only| only.contains(name)))
        {
            // R3.1: only AH snapshots participate. Anything else (foreign
            // snapshots, other tooling) is left for the clone destroy to
            // fail loudly on.
            let Some(branch) =
                crate::resource_provider::zfs_identity::zfs_snapshot_owning_branch(child)
            else {
                continue;
            };
            if let Some(snapshot) = ledger_by_identity.get(child.as_str()) {
                self.delete_retained_snapshot_after_intent(store, snapshot).await?;
                continue;
            }
            let read_child = child.clone();
            let (prop_branch, lease_id) =
                tokio::task::spawn_blocking(move || read_retained_child_identity(&read_child))
                    .await
                    .map_err(|error| {
                        anyhow::anyhow!("ZFS identity-read worker failed: {error}")
                    })??;
            if prop_branch != branch {
                anyhow::bail!(
                    "refusing cascade delete of {child}: name carries branch {branch:?} but \
                     local properties carry {prop_branch:?}"
                );
            }
            let delete_provider = self.clone();
            let delete_child = child.clone();
            let delete_branch = branch.clone();
            let delete_lease = lease_id.clone();
            tokio::task::spawn_blocking(move || {
                delete_provider.cleanup_retained_snapshot_exact(
                    &delete_child,
                    &delete_branch,
                    &delete_lease,
                )
            })
            .await
            .map_err(|error| anyhow::anyhow!("retained ZFS delete worker failed: {error}"))?
            .map_err(anyhow::Error::from)?;
            let confirm_provider = self.clone();
            let confirm_child = child.clone();
            let confirm_branch = branch.clone();
            let confirm_lease = lease_id.clone();
            tokio::task::spawn_blocking(move || {
                confirm_provider.confirm_retained_snapshot_absent_exact(
                    &confirm_child,
                    &confirm_branch,
                    &confirm_lease,
                )
            })
            .await
            .map_err(|error| anyhow::anyhow!("retained ZFS confirmation worker failed: {error}"))?
            .map_err(anyhow::Error::from)?;
        }
        Ok(())
    }

    /// Confirm every member of an ephemeral workspace closure absent through
    /// the privileged daemon. This is deliberately separate from deletion so a
    /// terminal replay can list-back without issuing another mutation.
    pub fn confirm_workspace_absent_exact(
        &self,
        token: &str,
        branch_id: &str,
        lease_id: &str,
    ) -> Result<bool> {
        let policy =
            Self::exact_resource_policy(ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE, branch_id, lease_id);
        for target in zfs_cleanup_targets(token)? {
            self.daemon_client
                .confirm_zfs_absent_exact(&target, policy.clone())
                .map_err(|error| ah_fs_snapshots_traits::Error::provider(error.to_string()))?;
        }
        Ok(true)
    }

    /// Whether any member of the exact workspace closure named by `token` is
    /// still present and owned by this branch/lease, as observed by the
    /// privileged daemon. Errors when the daemon cannot answer either way.
    pub fn workspace_present_exact(
        &self,
        token: &str,
        branch_id: &str,
        lease_id: &str,
    ) -> Result<bool> {
        let policy =
            Self::exact_resource_policy(ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE, branch_id, lease_id);
        for target in zfs_cleanup_targets(token)? {
            let present = self
                .daemon_client
                .zfs_exact_target_present(&target, policy.clone())
                .map_err(|error| ah_fs_snapshots_traits::Error::provider(error.to_string()))?;
            if present {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Delete exactly the retained snapshot `target` of `branch_id` and lease
    /// `lease_id`. Only between the intent's `terminating` and `terminated`
    /// (public for the sandboxed path, `ah_snapshot_service::session_intents`).
    pub fn cleanup_retained_snapshot_exact(
        &self,
        target: &str,
        branch_id: &str,
        lease_id: &str,
    ) -> Result<()> {
        let policy =
            Self::exact_resource_policy(ZFS_LIFECYCLE_RETAINED_SNAPSHOT, branch_id, lease_id);
        // Retained snapshots do not pass through the cleanup-plan machinery, so
        // the space they are about to release is measured here instead.
        log_zfs_space_before_destroy(&self.daemon_client, target);
        timed_zfs_operation("zfs_delete", target, || {
            self.daemon_client.delete_zfs_exact(target, policy)
        })
        .map_err(|error| ah_fs_snapshots_traits::Error::provider(error.to_string()))
    }

    /// Confirm the retained snapshot `target` absent, before its intent is
    /// closed (public for the sandboxed path).
    pub fn confirm_retained_snapshot_absent_exact(
        &self,
        target: &str,
        branch_id: &str,
        lease_id: &str,
    ) -> Result<bool> {
        let policy =
            Self::exact_resource_policy(ZFS_LIFECYCLE_RETAINED_SNAPSHOT, branch_id, lease_id);
        self.daemon_client
            .confirm_zfs_absent_exact(target, policy)
            .map_err(|error| ah_fs_snapshots_traits::Error::provider(error.to_string()))?;
        Ok(true)
    }

    /// Find the dataset that contains the given path.
    fn find_dataset_for_path(&self, path: &Path) -> Result<String> {
        let output = std::process::Command::new("zfs")
            .args(["list", "-H", "-o", "name", "-t", "filesystem"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .reliable_output()?;

        if !output.status.success() {
            return Err(ah_fs_snapshots_traits::Error::provider(
                "Failed to list ZFS datasets",
            ));
        }

        let datasets = String::from_utf8(output.stdout)
            .map_err(|_| ah_fs_snapshots_traits::Error::provider("Invalid ZFS output"))?;

        let path_str = path.to_string_lossy();

        // Find the most specific dataset that contains this path
        let mut best_match: Option<String> = None;
        for dataset in datasets.lines() {
            let dataset = dataset.trim();
            if dataset.is_empty() {
                continue;
            }

            // Get mountpoint for this dataset
            let mountpoint_output = std::process::Command::new("zfs")
                .args(["get", "-H", "-o", "value", "mountpoint", dataset])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .reliable_output()?;

            if mountpoint_output.status.success() {
                let mountpoint = String::from_utf8(mountpoint_output.stdout)
                    .unwrap_or_default()
                    .trim()
                    .to_string();

                if !mountpoint.is_empty() && mountpoint != "-" && path_str.starts_with(&mountpoint)
                {
                    // Check if this is a better match (longer mountpoint path)
                    if let Some(ref current_best) = best_match {
                        if mountpoint.len() > current_best.len() {
                            best_match = Some(dataset.to_string());
                        }
                    } else {
                        best_match = Some(dataset.to_string());
                    }
                }
            }
        }

        best_match.ok_or_else(|| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "No ZFS dataset found for path: {}",
                path.display()
            ))
        })
    }

    /// Parse timestamp from snapshot name if it follows a pattern like "snapshot_1234567890"
    fn parse_snapshot_timestamp(&self, snapshot_name: &str) -> Option<u64> {
        // Try to extract timestamp from common patterns
        if snapshot_name.starts_with("snapshot_") {
            snapshot_name.strip_prefix("snapshot_")?.parse::<u64>().ok()
        } else if snapshot_name.chars().all(|c| c.is_ascii_digit()) {
            snapshot_name.parse::<u64>().ok()
        } else {
            None
        }
    }

    fn validate_presence_identity(snap: &SnapshotRef) -> Result<String> {
        if snap.provider != SnapshotProviderKind::Zfs {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "ZFS presence check received a {:?} snapshot",
                snap.provider
            )));
        }
        let (dataset, snapshot_name) = snap.id.split_once('@').ok_or_else(|| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "ZFS snapshot id '{}' is not a fully-qualified dataset@snapshot identity",
                snap.id
            ))
        })?;
        if snapshot_name.contains('@')
            || !Self::valid_zfs_dataset_name(dataset)
            || !Self::valid_zfs_component(snapshot_name)
        {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "ZFS snapshot id '{}' contains an unsafe or malformed selector",
                snap.id
            )));
        }
        let persisted_dataset = snap.meta.get("dataset").ok_or_else(|| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "ZFS snapshot {} lacks exact dataset metadata",
                snap.id
            ))
        })?;
        if persisted_dataset != dataset {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "ZFS snapshot {} conflicts with persisted dataset {}",
                snap.id, persisted_dataset
            )));
        }

        if let Some(marker) = snap.meta.get("zfs_starting_point_closure") {
            if marker != "v1" {
                return Err(ah_fs_snapshots_traits::Error::provider(format!(
                    "ZFS snapshot {} has unsupported starting-point closure metadata {marker}",
                    snap.id
                )));
            }
        }
        if let Some(lifecycle) = snap.meta.get("zfs_lifecycle") {
            if lifecycle != ZFS_LIFECYCLE_RETAINED_SNAPSHOT {
                return Err(ah_fs_snapshots_traits::Error::provider(format!(
                    "ZFS snapshot {} has conflicting lifecycle metadata {lifecycle}",
                    snap.id
                )));
            }
        }

        let branch_id = snap.meta.get("resource_branch_id");
        let intent_token = snap.meta.get("resource_intent_token");
        match (branch_id, intent_token) {
            (Some(branch_id), Some(intent_token)) => {
                crate::resource_provider::validate_embeddable_branch_id(branch_id)?;
                if intent_token.is_empty()
                    || intent_token.trim() != intent_token
                    || !intent_token.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.')
                    })
                {
                    return Err(ah_fs_snapshots_traits::Error::provider(format!(
                        "ZFS snapshot {} has malformed resource intent metadata",
                        snap.id
                    )));
                }
                let expected =
                    crate::resource_provider::zfs_identity::plan_snapshot_name(dataset, branch_id);
                if snap.id != expected {
                    return Err(ah_fs_snapshots_traits::Error::provider(format!(
                        "ZFS snapshot identity {} does not match persisted branch identity {branch_id}",
                        snap.id
                    )));
                }
            }
            // Older retained rows may have recorded the exact dataset and
            // fully-qualified snapshot name before durable branch/intent
            // identity was added. The exact native identity is still enough
            // for presence reconciliation; do not reject those legacy rows.
            (None, None) => {}
            _ => {
                return Err(ah_fs_snapshots_traits::Error::provider(format!(
                    "ZFS snapshot {} has incomplete provider identity metadata",
                    snap.id
                )));
            }
        }

        Ok(dataset.to_string())
    }

    fn valid_zfs_dataset_name(dataset: &str) -> bool {
        !dataset.starts_with('-')
            && dataset.split('/').all(|component| {
                component != "." && component != ".." && Self::valid_zfs_component(component)
            })
    }

    fn valid_zfs_component(component: &str) -> bool {
        !component.is_empty()
            && !component.starts_with('-')
            && component.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b':' | b'%')
            })
    }
}

/// Persist a stable ZFS allocation plan before entering its uncertain external
/// command boundary, then bind the exact returned cleanup identity at R2.
pub use crate::zfs_write_ahead::allocate_zfs_after_intent;

/// Reconstruct deletable refs for retained snapshots living on `clone`.
///
/// Only intents with the retained-snapshot resource kind, a recorded
/// identity under exactly `{clone}@`, and an active lifecycle row qualify.
/// Anything else (other datasets, other kinds, identity-less pre-R2 rows)
/// is left for its own owner: the cascade must never delete by guess.
fn workspace_retained_snapshot_refs(intents: &[ResourceIntent], clone: &str) -> Vec<SnapshotRef> {
    let prefix = format!("{clone}@");
    intents
        .iter()
        .filter(|intent| {
            intent.resource_kind == "persistent-retained-snapshot"
                && intent
                    .resource_identity
                    .as_deref()
                    .is_some_and(|identity| identity.starts_with(&prefix))
        })
        .filter_map(|intent| {
            let identity = intent.resource_identity.clone()?;
            Some(SnapshotRef {
                id: identity,
                label: None,
                provider: SnapshotProviderKind::Zfs,
                meta: HashMap::from([
                    ("resource_branch_id".to_string(), intent.branch_id.clone()),
                    (
                        "resource_intent_token".to_string(),
                        intent.idempotency_token.clone(),
                    ),
                ]),
            })
        })
        .collect()
}

/// Read the exact-identity branch/lease of a cascade-candidate child
/// snapshot from its own local ZFS properties.
///
/// `zfs get` is an unprivileged read. Every property must be present with
/// a `local` source and the lifecycle must be `retained-snapshot`;
/// anything else fails closed so the cascade never deletes foreign or
/// mis-tagged state. The daemon re-verifies the returned pair against the
/// same local properties when the exact delete lands.
fn read_retained_child_identity(child: &str) -> anyhow::Result<(String, String)> {
    let output = std::process::Command::new("zfs")
        .args([
            "get",
            "-H",
            "-p",
            "-o",
            "property,value,source",
            "ah:owner,ah:branch,ah:lease-id,ah:lease-expires,ah:lifecycle",
            child,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .reliable_output()
        .map_err(|error| anyhow::anyhow!("failed to read AH identity of {child}: {error}"))?;
    if !output.status.success() {
        anyhow::bail!(
            "failed to read AH identity of {child}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let stdout = String::from_utf8(output.stdout)
        .map_err(|_| anyhow::anyhow!("invalid non-UTF-8 AH identity for {child}"))?;
    parse_retained_child_identity(&stdout, child)
}

/// Pure parser for [`read_retained_child_identity`]: `(branch, lease-id)`
/// from `zfs get -H -p -o property,value,source` output. Mirrors the
/// daemon's canonical parse (tab-separated, exactly three fields, no
/// duplicate properties).
fn parse_retained_child_identity(output: &str, child: &str) -> anyhow::Result<(String, String)> {
    let mut values: HashMap<String, (String, String)> = HashMap::new();
    for line in output.lines() {
        let mut fields = line.split('\t');
        let (Some(property), Some(value), Some(source)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if fields.next().is_some()
            || values
                .insert(
                    property.to_string(),
                    (value.to_string(), source.to_string()),
                )
                .is_some()
        {
            anyhow::bail!("malformed AH identity for {child}");
        }
    }
    for required in [
        "ah:owner",
        "ah:branch",
        "ah:lease-id",
        "ah:lease-expires",
        "ah:lifecycle",
    ] {
        match values.get(required) {
            Some((_, source)) if source == "local" => {}
            Some((_, source)) => anyhow::bail!(
                "refusing cascade delete of {child}: {required} is not locally set \
                 (source {source})"
            ),
            None => anyhow::bail!("refusing cascade delete of {child}: {required} is missing"),
        }
    }
    let lifecycle = values["ah:lifecycle"].0.as_str();
    if lifecycle != ZFS_LIFECYCLE_RETAINED_SNAPSHOT {
        anyhow::bail!(
            "refusing cascade delete of {child}: lifecycle is {lifecycle}, not \
             {ZFS_LIFECYCLE_RETAINED_SNAPSHOT}"
        );
    }
    let branch = values["ah:branch"].0.clone();
    let lease_id = values["ah:lease-id"].0.clone();
    crate::resource_provider::validate_embeddable_branch_id(&branch)
        .map_err(anyhow::Error::from)?;
    if lease_id.is_empty() {
        anyhow::bail!("refusing cascade delete of {child}: ah:lease-id is empty");
    }
    Ok((branch, lease_id))
}

async fn resolve_zfs_workspace_cleanup_intent(
    store: &ResourceIntentStore,
    cleanup_token: &str,
) -> anyhow::Result<ResourceIntent> {
    let targets = zfs_cleanup_targets(cleanup_token).map_err(anyhow::Error::from)?;
    let planned_clone = targets
        .first()
        .ok_or_else(|| anyhow::anyhow!("ZFS cleanup token has no clone target"))?;
    let (_, branch_id) = planned_clone
        .rsplit_once(crate::resource_provider::zfs_identity::ZFS_BRANCH_MARKER)
        .ok_or_else(|| {
            anyhow::anyhow!("ZFS cleanup target does not contain a durable branch identity")
        })?;
    let token = format!("zfs-workspace:{branch_id}");
    let intent = store.get_by_token(&token).await?.ok_or_else(|| {
        anyhow::anyhow!("refusing ZFS cleanup without a matching resource intent")
    })?;
    let expected = zfs_workspace_cleanup_token_from_intent(&intent)?;
    if expected != cleanup_token
        || intent.planned_name != *planned_clone
        || intent
            .resource_identity
            .as_deref()
            .is_some_and(|identity| identity != planned_clone)
    {
        anyhow::bail!("ZFS cleanup token does not match its exact durable resource intent");
    }
    Ok(intent)
}

/// Parse the output of the `mount` command to extract ZFS mount points.
///
/// This function parses the standard mount command output format:
/// `<device> on <mountpoint> type <fstype> (<options>)`
///
/// Only lines with `type zfs` are included in the result.
/// The device (ZFS dataset name) is used as the key and the mountpoint as the value.
///
/// # Arguments
/// * `output` - The stdout from the `mount` command
///
/// # Returns
/// A HashMap mapping ZFS dataset names to their mount points.
///
/// # Example
/// Given input: `tank/data on /mnt/data type zfs (rw,xattr,noacl)`
/// Returns: `{"tank/data": "/mnt/data"}`
fn parse_zfs_mounts_from_output(output: &str) -> HashMap<String, String> {
    let mut mounts = HashMap::new();

    for line in output.lines() {
        // Expected format: "device on /mount/point type fstype (options)"
        // Example: "tank/data on /mnt/data type zfs (rw,xattr,noacl)"
        let parts: Vec<&str> = line.split_whitespace().collect();

        // We need at least 5 parts: device, "on", mountpoint, "type", fstype
        if parts.len() >= 5 && parts[1] == "on" && parts[3] == "type" && parts[4] == "zfs" {
            let device = parts[0].to_string();
            let mountpoint = parts[2].to_string();
            mounts.insert(device, mountpoint);
        }
    }

    mounts
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ZfsCleanupAction {
    Unmount(String),
    Delete(String),
}

trait ZfsCleanupExecutor {
    fn execute_zfs_cleanup_action(
        &self,
        action: &ZfsCleanupAction,
        lifecycle: &str,
        exact_identity: Option<(&str, &str)>,
    ) -> Result<()>;

    /// Report, at `debug`, the space a target is about to release.
    ///
    /// Defaulted to nothing because only the privileged-daemon executor can
    /// answer, and it pays an extra `zfs list` to do so. Called once per
    /// destroyed target, never for an unmount, and never in a per-file loop.
    fn log_space_before_destroy(&self, _target: &str) {}
}

/// Only legacy cleanup may treat an authoritative daemon response as proof
/// that a ZFS target is already absent. Exact-identity cleanup must fail closed
/// so its caller can confirm absence through the daemon's fenced exact probe.
/// Transport errors may contain the same phrases (for example, a missing Unix
/// socket reports "No such file or directory") but mean that cleanup never
/// reached the substrate.
fn zfs_cleanup_error_is_idempotent_absence(
    error: &DaemonError,
    exact_identity: Option<(&str, &str)>,
) -> bool {
    if exact_identity.is_some() {
        return false;
    }

    match error {
        DaemonError::DaemonError(message) => crate::resource_provider::is_absent_error(message),
        DaemonError::ConnectionError(_)
        | DaemonError::CommunicationError(_)
        | DaemonError::ProtocolError(_)
        | DaemonError::RefusedUnderTest(_) => false,
    }
}

impl ZfsCleanupExecutor for DaemonClient {
    fn log_space_before_destroy(&self, target: &str) {
        log_zfs_space_before_destroy(self, target);
    }

    fn execute_zfs_cleanup_action(
        &self,
        action: &ZfsCleanupAction,
        lifecycle: &str,
        exact_identity: Option<(&str, &str)>,
    ) -> Result<()> {
        match action {
            ZfsCleanupAction::Unmount(dataset) => {
                let result = match exact_identity {
                    Some((branch, lease_id)) => self.unmount_zfs_exact(
                        dataset,
                        ZfsProvider::exact_resource_policy(lifecycle, branch, lease_id),
                    ),
                    None => {
                        self.unmount_zfs_owned(dataset, ZfsProvider::resource_policy(lifecycle))
                    }
                };
                if let Err(err) = result {
                    if zfs_cleanup_error_is_idempotent_absence(&err, exact_identity) {
                        return Ok(());
                    }
                    return Err(ah_fs_snapshots_traits::Error::snapshot_cleanup(format!(
                        "failed to unmount ZFS dataset {dataset}: {err}"
                    )));
                }
            }
            ZfsCleanupAction::Delete(target) => {
                let result = match exact_identity {
                    Some((branch, lease_id)) => self.delete_zfs_exact(
                        target,
                        ZfsProvider::exact_resource_policy(lifecycle, branch, lease_id),
                    ),
                    None => self.delete_zfs_owned(target, ZfsProvider::resource_policy(lifecycle)),
                };
                if let Err(err) = result {
                    if zfs_cleanup_error_is_idempotent_absence(&err, exact_identity) {
                        return Ok(());
                    }
                    return Err(ah_fs_snapshots_traits::Error::snapshot_cleanup(format!(
                        "failed to delete ZFS target {target}: {err}"
                    )));
                }
            }
        }
        Ok(())
    }
}

fn zfs_clone_cleanup_actions(clone: &str) -> Vec<ZfsCleanupAction> {
    vec![
        ZfsCleanupAction::Unmount(clone.to_string()),
        ZfsCleanupAction::Delete(clone.to_string()),
    ]
}

fn zfs_partial_cleanup_plan(
    snapshot_to_delete: Option<&str>,
    clone_to_delete: Option<&str>,
) -> Result<Vec<ZfsCleanupAction>> {
    let mut actions = Vec::new();
    if let Some(clone) = clone_to_delete {
        if clone.trim().is_empty() {
            return Err(ah_fs_snapshots_traits::Error::provider(
                "Invalid empty ZFS ephemeral workspace clone token",
            ));
        }
        actions.extend(zfs_clone_cleanup_actions(clone));
    }
    if let Some(snapshot) = snapshot_to_delete {
        if snapshot.trim().is_empty() {
            return Err(ah_fs_snapshots_traits::Error::provider(
                "Invalid empty ZFS ephemeral workspace snapshot token",
            ));
        }
        actions.push(ZfsCleanupAction::Delete(snapshot.to_string()));
    }
    Ok(actions)
}

fn zfs_cow_cleanup_plan(snapshot: &str, clone: &str) -> Result<Vec<ZfsCleanupAction>> {
    zfs_partial_cleanup_plan(Some(snapshot), Some(clone))
}

fn zfs_branch_cleanup_plan(clone: &str) -> Result<Vec<ZfsCleanupAction>> {
    zfs_partial_cleanup_plan(None, Some(clone))
}

fn zfs_snapshot_cleanup_plan(snapshot: &str) -> Result<Vec<ZfsCleanupAction>> {
    if snapshot.trim().is_empty() {
        return Err(ah_fs_snapshots_traits::Error::provider(
            "Invalid empty ZFS retained snapshot token",
        ));
    }
    Ok(vec![ZfsCleanupAction::Delete(snapshot.to_string())])
}

fn zfs_starting_point_cleanup_plan(
    closure: &ZfsStartingPointClosureIdentity,
) -> Result<Vec<ZfsCleanupAction>> {
    closure
        .to_resource_identity()
        .map_err(|error| ah_fs_snapshots_traits::Error::provider(error.to_string()))?;
    Ok(vec![
        ZfsCleanupAction::Delete(closure.snapshot.clone()),
        ZfsCleanupAction::Unmount(closure.dataset.clone()),
        ZfsCleanupAction::Delete(closure.dataset.clone()),
    ])
}

fn validate_zfs_snapshot_client_lifecycle(snap: &SnapshotRef) -> Result<()> {
    if snap
        .meta
        .get("zfs_lifecycle")
        .is_some_and(|lifecycle| lifecycle != ZFS_LIFECYCLE_RETAINED_SNAPSHOT)
    {
        return Err(ah_fs_snapshots_traits::Error::snapshot_cleanup(
            "refusing to delete ZFS snapshot with conflicting client lifecycle metadata",
        ));
    }
    Ok(())
}

/// How long a post-session teardown waits out a busy dataset, attempt by
/// attempt (6.3 s in all; see [`ZfsProvider::waiting_out_busy_teardown`]). A
/// dataset is busy while any mount namespace still holds it — a branch view
/// whose last process has just exited releases its mounts asynchronously — so a
/// destroy right after a session ends can race that release.
const ZFS_BUSY_RETRY_DELAYS: [Duration; 6] = [
    Duration::from_millis(100),
    Duration::from_millis(200),
    Duration::from_millis(400),
    Duration::from_millis(800),
    Duration::from_millis(1600),
    Duration::from_millis(3200),
];

/// Whether a failed unmount or destroy failed only because the target is in
/// use (`cannot destroy '…': dataset is busy`, `umount: …: target is busy`,
/// `EBUSY`) — the one failure that waiting can cure.
fn zfs_cleanup_error_is_busy(error: &impl std::fmt::Display) -> bool {
    let message = error.to_string().to_ascii_lowercase();
    message.contains("is busy") || message.contains("resource busy")
}

/// Run one cleanup action, retrying it after each of `delays` while it fails
/// only because its target — a dataset — is busy. Any other outcome is
/// returned at once, and so is a busy snapshot: a snapshot is busy because of
/// a user hold or a clone, which waiting does not cure.
fn execute_zfs_cleanup_action_retrying_busy<E: ZfsCleanupExecutor + ?Sized>(
    executor: &E,
    action: &ZfsCleanupAction,
    lifecycle: &str,
    exact_identity: Option<(&str, &str)>,
    delays: &[Duration],
    sleep: &dyn Fn(Duration),
) -> Result<()> {
    let (ZfsCleanupAction::Unmount(target) | ZfsCleanupAction::Delete(target)) = action;
    let delays: &[Duration] = if target.contains('@') { &[] } else { delays };
    let mut delays = delays.iter();
    loop {
        match executor.execute_zfs_cleanup_action(action, lifecycle, exact_identity) {
            Err(error) if zfs_cleanup_error_is_busy(&error) => {
                let Some(delay) = delays.next() else {
                    return Err(error);
                };
                tracing::debug!(
                    component = LOG_COMPONENT,
                    action = ?action,
                    retry_in_ms = delay.as_millis() as u64,
                    error = %error,
                    "ZFS cleanup target is busy; retrying"
                );
                sleep(*delay);
            }
            result => return result,
        }
    }
}

/// Run a cleanup plan, failing at once on a busy target (see
/// [`execute_zfs_cleanup_plan_with_busy_retry`] for the post-session teardown
/// that waits one out).
fn execute_zfs_cleanup_plan<E: ZfsCleanupExecutor + ?Sized>(
    executor: &E,
    actions: &[ZfsCleanupAction],
    lifecycle: &str,
    exact_identity: Option<(&str, &str)>,
) -> Result<()> {
    execute_zfs_cleanup_plan_with_busy_retry(
        executor,
        actions,
        lifecycle,
        exact_identity,
        &[],
        &std::thread::sleep,
    )
}

fn execute_zfs_cleanup_plan_with_busy_retry<E: ZfsCleanupExecutor + ?Sized>(
    executor: &E,
    actions: &[ZfsCleanupAction],
    lifecycle: &str,
    exact_identity: Option<(&str, &str)>,
    busy_retry_delays: &[Duration],
    sleep: &dyn Fn(Duration),
) -> Result<()> {
    let mut failures = Vec::new();
    for action in actions {
        // Operation names match the daemon's own (`zfs_unmount`, `zfs_delete`)
        // so a client-side line and a daemon-side line for the same teardown
        // step can be read side by side.
        let (operation, target) = match action {
            ZfsCleanupAction::Unmount(target) => ("zfs_unmount", target),
            ZfsCleanupAction::Delete(target) => ("zfs_delete", target),
        };
        if matches!(action, ZfsCleanupAction::Delete(_)) {
            executor.log_space_before_destroy(target);
        }
        if let Err(error) = timed_zfs_operation(operation, target, || {
            execute_zfs_cleanup_action_retrying_busy(
                executor,
                action,
                lifecycle,
                exact_identity,
                busy_retry_delays,
                sleep,
            )
        }) {
            failures.push(format!("{action:?}: {error}"));
            // The origin snapshot is authorized as part of the closure, but it
            // must never be attempted while its exact clone still exists.
            if matches!(action, ZfsCleanupAction::Delete(_)) {
                break;
            }
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(ah_fs_snapshots_traits::Error::snapshot_cleanup(
            failures.join("; "),
        ))
    }
}

struct PartialZfsCleanup<'a, E: ZfsCleanupExecutor + ?Sized> {
    executor: &'a E,
    snapshot_to_delete: Option<String>,
    clone_to_delete: Option<String>,
    exact_identity: Option<(String, String)>,
}

impl<'a, E: ZfsCleanupExecutor + ?Sized> PartialZfsCleanup<'a, E> {
    #[cfg(test)]
    fn new(executor: &'a E) -> Self {
        Self {
            executor,
            snapshot_to_delete: None,
            clone_to_delete: None,
            exact_identity: None,
        }
    }

    fn new_exact(executor: &'a E, branch: &str, lease_id: &str) -> Self {
        Self {
            executor,
            snapshot_to_delete: None,
            clone_to_delete: None,
            exact_identity: Some((branch.to_string(), lease_id.to_string())),
        }
    }

    fn track_snapshot(&mut self, snapshot: impl Into<String>) {
        self.snapshot_to_delete = Some(snapshot.into());
    }

    fn track_clone(&mut self, clone: impl Into<String>) {
        self.clone_to_delete = Some(clone.into());
    }

    fn disarm(mut self) {
        self.snapshot_to_delete = None;
        self.clone_to_delete = None;
    }
}

impl<E: ZfsCleanupExecutor + ?Sized> Drop for PartialZfsCleanup<'_, E> {
    fn drop(&mut self) {
        let plan = match zfs_partial_cleanup_plan(
            self.snapshot_to_delete.as_deref(),
            self.clone_to_delete.as_deref(),
        ) {
            Ok(plan) => plan,
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    snapshot = ?self.snapshot_to_delete,
                    clone = ?self.clone_to_delete,
                    "refusing to roll back unowned ZFS cleanup target"
                );
                return;
            }
        };
        if !plan.is_empty() {
            tracing::warn!(
                actions = ?plan,
                "rolling back partially prepared ZFS resources"
            );
            if let Err(error) = execute_zfs_cleanup_plan(
                self.executor,
                &plan,
                ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
                self.exact_identity
                    .as_ref()
                    .map(|(branch, lease)| (branch.as_str(), lease.as_str())),
            ) {
                tracing::warn!(
                    error = %error,
                    actions = ?plan,
                    "failed to roll back partially prepared ZFS resources"
                );
            }
        }
    }
}

impl Default for ZfsProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl FsSnapshotProvider for ZfsProvider {
    fn kind(&self) -> SnapshotProviderKind {
        SnapshotProviderKind::Zfs
    }

    fn prepare_writable_workspace_with_branch(
        &self,
        _repo: &Path,
        _mode: WorkingCopyMode,
        branch_id: &str,
    ) -> Result<PreparedWorkspace> {
        Err(ah_fs_snapshots_traits::Error::provider(format!(
            "raw ZFS branch reuse for '{branch_id}' is disabled; enter the exact durable branch through its ledger-backed launch path"
        )))
    }

    fn detect_capabilities(&self, repo: &Path) -> ProviderCapabilities {
        if !Self::zfs_available() {
            return ProviderCapabilities {
                kind: self.kind(),
                score: 0,
                supports_cow_overlay: false,
                notes: vec!["ZFS command not available".to_string()],
                metadata: HashMap::new(),
            };
        }

        match Self::fs_type(repo) {
            Ok(fs_type) if fs_type == "zfs" => match self.get_dataset_for_path(repo) {
                Ok(dataset) => {
                    let daemon_access = self.daemon_dataset_access(&dataset);
                    Self::capabilities_for_detected_dataset(dataset, daemon_access)
                }
                Err(_) => ProviderCapabilities {
                    kind: self.kind(),
                    score: 0,
                    supports_cow_overlay: false,
                    notes: vec!["No ZFS dataset found for path".to_string()],
                    metadata: HashMap::new(),
                },
            },
            Ok(fs_type) => ProviderCapabilities {
                kind: self.kind(),
                score: 0,
                supports_cow_overlay: false,
                notes: vec![format!("Path is on {} filesystem, not ZFS", fs_type)],
                metadata: HashMap::new(),
            },
            Err(e) => ProviderCapabilities {
                kind: self.kind(),
                score: 0,
                supports_cow_overlay: false,
                notes: vec![format!("Failed to detect filesystem: {}", e)],
                metadata: HashMap::new(),
            },
        }
    }

    fn prepare_writable_workspace(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        if mode == WorkingCopyMode::InPlace {
            Ok(PreparedWorkspace {
                exec_path: repo.to_path_buf(),
                working_copy: mode,
                provider: self.kind(),
                cleanup_token: format!("zfs:inplace:{}", repo.display()),
            })
        } else {
            Err(ah_fs_snapshots_traits::Error::provider(
                "raw ZFS workspace allocation is disabled; use the ledger-backed plan/allocate API",
            ))
        }
    }

    fn snapshot_now(&self, ws: &PreparedWorkspace, label: Option<&str>) -> Result<SnapshotRef> {
        let _ = (ws, label);
        Err(ah_fs_snapshots_traits::Error::provider(
            "raw retained ZFS snapshot allocation is disabled; use the ledger-backed retained-snapshot plan/allocate API",
        ))
    }

    fn snapshot_presence(&self, snap: &SnapshotRef) -> Result<SnapshotPresence> {
        let dataset = Self::validate_presence_identity(snap)?;
        let snapshots = self.daemon_client.list_zfs_snapshots(&dataset).map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to query authoritative ZFS snapshot list for dataset {dataset}: {error}"
            ))
        })?;
        if snapshots.iter().any(|snapshot| snapshot == &snap.id) {
            Ok(SnapshotPresence::Present)
        } else {
            Ok(SnapshotPresence::Missing)
        }
    }

    fn mount_readonly(&self, snap: &SnapshotRef) -> Result<PathBuf> {
        // The `.zfs/snapshot/<name>` lookup below is what triggers the kernel's
        // snapshot automount, so this duration is the mount cost.
        timed_zfs_operation("zfs_mount_readonly", &snap.id, || {
            self.mount_readonly_inner(snap)
        })
    }

    fn snapshot_usage(&self, snap: &SnapshotRef) -> Result<ah_fs_snapshots_traits::SnapshotUsage> {
        let usage = self.snapshot_usage_inner(snap)?;
        // Free: the caller already asked the substrate for exactly these
        // numbers, so reporting them costs no extra `zfs` invocation.
        emit_zfs_space(
            &snap.id,
            "usage_query",
            usage.used_bytes.zip(usage.referenced_bytes),
        );
        Ok(usage)
    }

    fn branch_from_snapshot(
        &self,
        snap: &SnapshotRef,
        _mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        Err(ah_fs_snapshots_traits::Error::provider(format!(
            "raw ZFS branch allocation from '{}' is disabled; use the ledger-backed plan/allocate API",
            snap.id
        )))
    }

    fn list_snapshots(
        &self,
        directory: &Path,
    ) -> Result<Vec<ah_fs_snapshots_traits::SnapshotInfo>> {
        use ah_fs_snapshots_traits::SnapshotInfo;

        // Find the dataset for this directory
        let dataset = self.find_dataset_for_path(directory)?;
        let snapshots = self.daemon_client.list_zfs_snapshots(&dataset).map_err(|e| {
            ah_fs_snapshots_traits::Error::provider(format!("Failed to list ZFS snapshots: {}", e))
        })?;

        let mut result = Vec::new();
        for snap_name in snapshots {
            if let Some(snapshot_part) = snap_name.split('@').nth(1) {
                let created_at =
                    self.parse_snapshot_timestamp(snapshot_part).unwrap_or_else(|| {
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs()
                    });

                let snapshot_ref = SnapshotRef {
                    id: snap_name.clone(),
                    label: Some(snapshot_part.to_string()),
                    provider: SnapshotProviderKind::Zfs,
                    meta: HashMap::new(),
                };

                result.push(SnapshotInfo {
                    snapshot: snapshot_ref,
                    created_at,
                    session_id: None,
                });
            }
        }

        Ok(result)
    }

    fn delete_snapshot(&self, snap: &SnapshotRef) -> Result<()> {
        if snap.meta.contains_key("resource_intent_token")
            || snap.meta.contains_key("resource_branch_id")
        {
            return Err(ah_fs_snapshots_traits::Error::provider(
                "durable retained ZFS snapshot deletion requires the ledger-backed async API",
            ));
        }
        // Route the reclaim through the privileged daemon's `zfs destroy`
        // (Session-Analytics M2). The snapshot id is the fully-qualified
        // ZFS snapshot name (`dataset@snap`), the same identifier
        // `snapshot_usage` queries via `zfs list`.
        validate_zfs_snapshot_client_lifecycle(snap)?;
        let plan = zfs_snapshot_cleanup_plan(&snap.id)?;
        execute_zfs_cleanup_plan(
            &self.daemon_client,
            &plan,
            ZFS_LIFECYCLE_RETAINED_SNAPSHOT,
            None,
        )
    }

    fn cleanup(&self, token: &str) -> Result<()> {
        if token.starts_with("zfs:inplace:") {
            // Nothing to cleanup for in-place mode
            Ok(())
        } else if token.starts_with("zfs:cow:") || token.starts_with("zfs:cow-v2:") {
            let targets = zfs_cleanup_targets(token)?;
            let plan = zfs_cow_cleanup_plan(&targets[1], &targets[0])?;
            execute_zfs_cleanup_plan(
                &self.daemon_client,
                &plan,
                ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
                None,
            )?;
            Ok(())
        } else if token.starts_with("zfs:branch:") {
            let targets = zfs_cleanup_targets(token)?;
            let plan = zfs_branch_cleanup_plan(&targets[0])?;
            execute_zfs_cleanup_plan(
                &self.daemon_client,
                &plan,
                ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
                None,
            )?;
            Ok(())
        } else if token.starts_with("zfs:reuse:") {
            // Format: zfs:reuse:branch_id
            // For reused branches, we don't destroy them - they are meant to persist
            tracing::debug!(
                token = %token,
                "Skipping cleanup for reused ZFS clone (persistence intended)"
            );
            Ok(())
        } else {
            Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Invalid ZFS cleanup token: {}",
                token
            )))
        }
    }
}

/// Bodies of the `FsSnapshotProvider` methods above that are wrapped for cost
/// logging. They are unchanged; only the timing/space reporting is new.
impl ZfsProvider {
    fn mount_readonly_inner(&self, snap: &SnapshotRef) -> Result<PathBuf> {
        // ZFS exposes readonly snapshot views via `<dataset mountpoint>/.zfs/snapshot/<snapname>`.
        // The `SnapshotRef` metadata includes both the dataset name and the workspace path
        // relative to that dataset's mountpoint so we can return the workspace root rather
        // than the dataset root (callers typically join paths relative to the workspace).

        let dataset = snap
            .meta
            .get("dataset")
            .cloned()
            .or_else(|| snap.id.split('@').next().map(|s| s.to_string()))
            .unwrap_or_default();

        if dataset.is_empty() {
            return Err(ah_fs_snapshots_traits::Error::provider(
                "ZFS snapshot metadata missing dataset name",
            ));
        }

        let snap_name =
            snap.id.split('@').nth(1).filter(|s| !s.trim().is_empty()).ok_or_else(|| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Invalid ZFS snapshot id '{}' (expected '<dataset>@<name>')",
                    snap.id
                ))
            })?;

        let dataset_mountpoint =
            Self::get_mounted_dataset_mountpoint(&dataset)?.ok_or_else(|| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "ZFS dataset '{}' is not mounted; cannot access snapshot via .zfs",
                    dataset
                ))
            })?;

        let snapshot_root = dataset_mountpoint.join(".zfs").join("snapshot").join(snap_name);
        if !snapshot_root.is_dir() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "ZFS snapshot view not accessible at '{}' (is 'snapdir' enabled and visible?)",
                snapshot_root.display()
            )));
        }

        let exec_path = match Self::parse_workspace_relpath(&snap.meta)? {
            Some(relpath) => snapshot_root.join(relpath),
            None => snapshot_root,
        };

        if !exec_path.is_dir() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "ZFS snapshot view exists but workspace path '{}' was not found inside it",
                exec_path.display()
            )));
        }

        Ok(exec_path)
    }

    fn snapshot_usage_inner(
        &self,
        snap: &SnapshotRef,
    ) -> Result<ah_fs_snapshots_traits::SnapshotUsage> {
        // `zfs list -t snapshot <pool>/<ds>@<label> -H -p -o used,referenced`
        // returns two tab-separated integers (bytes when `-p`). `used` is the
        // delta unique to this snapshot — what would be freed if it were
        // destroyed; `referenced` is the total content visible through it.
        //
        // Try the direct shell-out first — works when the caller is root or
        // has ZFS-delegated perms (host shell, integration tests). When that
        // fails — typically because the in-sandbox user can't see any
        // datasets without ZFS delegation — fall back to the privileged
        // daemon, same pattern as M4's btrfs qgroup query. The daemon runs
        // as root and applies the same `--allowed-zfs-dataset` restriction
        // it does for snapshot creation, so this doesn't widen the
        // dataset-visibility blast radius.
        let direct = std::process::Command::new("zfs")
            .args([
                "list",
                "-t",
                "snapshot",
                "-H",
                "-p",
                "-o",
                "used,referenced",
                &snap.id,
            ])
            .reliable_output();

        if let Ok(out) = &direct {
            if out.status.success() {
                let line = String::from_utf8_lossy(&out.stdout);
                let mut fields = line.split_whitespace();
                let used = fields.next().and_then(|s| s.parse::<u64>().ok());
                let referenced = fields.next().and_then(|s| s.parse::<u64>().ok());
                if let (Some(u), Some(r)) = (used, referenced) {
                    return Ok(ah_fs_snapshots_traits::SnapshotUsage {
                        used_bytes: Some(u),
                        referenced_bytes: Some(r),
                        captures_content: true,
                        notes: None,
                    });
                }
            }
        }

        // Direct call failed (no perms, no datasets visible, or shape
        // mismatch). Route through the daemon.
        match self.daemon_client.zfs_list_snapshot(&snap.id) {
            Ok((used, referenced)) => Ok(ah_fs_snapshots_traits::SnapshotUsage {
                used_bytes: Some(used),
                referenced_bytes: Some(referenced),
                captures_content: true,
                notes: None,
            }),
            Err(daemon_err) => {
                let direct_summary = match direct {
                    Ok(out) if !out.status.success() => format!(
                        "exit {}: {}",
                        out.status,
                        String::from_utf8_lossy(&out.stderr).trim()
                    ),
                    Ok(_) => "succeeded but output shape unexpected".to_string(),
                    Err(e) => format!("invocation failed: {}", e),
                };
                Ok(ah_fs_snapshots_traits::SnapshotUsage {
                    used_bytes: None,
                    referenced_bytes: None,
                    captures_content: true,
                    notes: Some(format!(
                        "zfs list unavailable: direct call ({}); daemon fallback failed ({})",
                        direct_summary, daemon_err
                    )),
                })
            }
        }
    }
}

/// Explain a ZFS "out of space" snapshot failure on a dataset that has room.
///
/// ZFS refuses a snapshot when the dataset carries a `refreservation` larger
/// than the space available: once a snapshot exists, every block the dataset
/// references is shared with it, so the whole refreservation must be
/// guaranteed again from free space. The pool can have hundreds of GiB free
/// and still answer "out of space", which reads as a bug in whoever asked.
/// Returns `None` unless that is demonstrably the cause.
fn snapshot_out_of_space_hint(dataset: &str, error: &str) -> Option<String> {
    if !error.contains("out of space") {
        return None;
    }
    // `-p` prints exact byte counts; reading properties needs no privilege.
    let output = std::process::Command::new("zfs")
        .args([
            "get",
            "-Hp",
            "-o",
            "value",
            "refreservation,available",
            dataset,
        ])
        .stderr(std::process::Stdio::null())
        .reliable_output()
        .ok()
        .filter(|output| output.status.success())?;
    let text = String::from_utf8_lossy(&output.stdout);
    let mut values = text.lines().map(|line| line.trim().parse::<u64>().ok());
    let refreservation = values.next()??;
    let available = values.next()??;
    refreservation_snapshot_hint(dataset, refreservation, available)
}

/// The decision behind [`snapshot_out_of_space_hint`], separated so it can be
/// tested without a pool: only a refreservation exceeding the available space
/// explains the failure.
fn refreservation_snapshot_hint(
    dataset: &str,
    refreservation: u64,
    available: u64,
) -> Option<String> {
    if refreservation == 0 || refreservation <= available {
        return None;
    }
    let gib = |bytes: u64| format!("{:.1} GiB", bytes as f64 / f64::from(1u32 << 30));
    Some(format!(
        "ZFS refused the snapshot because dataset '{dataset}' has a refreservation of {} \
         but only {} is available: once a snapshot exists ZFS must guarantee the whole \
         refreservation again. A plain reservation keeps the same guarantee without that \
         requirement (as root: `zfs set reservation={refreservation} {dataset}` then \
         `zfs set refreservation=none {dataset}`)",
        gib(refreservation),
        gib(available),
    ))
}

/// Environment variable naming an opt-in minimum free-space floor, below which
/// [`ZfsProvider::allocate_workspace_plan`] refuses to take a new branch
/// snapshot (`issues/2026-10-18-zfs-branch-snapshots-...`, "No free-space
/// check before snapshotting"). A branch snapshot of a whole dataset is cheap
/// when taken but pins everything deleted from the dataset for as long as the
/// branch lives, so on a nearly full pool it is what finally fills it and
/// drives agents into `ENOSPC`. The guard is **off unless this is set**: it
/// encodes an operator policy (the floor) with host-wide blast radius, so it
/// changes nothing by default and an operator opts in per host.
///
/// The value is a byte count, optionally suffixed with a single binary unit
/// `K`/`M`/`G`/`T` (1024-based), e.g. `AH_ZFS_MIN_FREE_BYTES=20G`.
const MIN_FREE_ENV: &str = "AH_ZFS_MIN_FREE_BYTES";

/// Parse a [`MIN_FREE_ENV`] value: a plain byte count, or an integer followed
/// by a single binary-unit suffix `K`/`M`/`G`/`T` (case-insensitive, 1024
/// based). Returns `None` for an empty or unparseable value. Pure so the floor
/// grammar is unit-testable without the environment.
fn parse_min_free_bytes(raw: &str) -> Option<u64> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let (digits, multiplier) = match raw.chars().next_back() {
        Some(unit) if unit.is_ascii_alphabetic() => {
            let multiplier = match unit.to_ascii_uppercase() {
                'K' => 1u64 << 10,
                'M' => 1u64 << 20,
                'G' => 1u64 << 30,
                'T' => 1u64 << 40,
                _ => return None,
            };
            (raw[..raw.len() - unit.len_utf8()].trim(), multiplier)
        }
        _ => (raw, 1),
    };
    digits.parse::<u64>().ok()?.checked_mul(multiplier)
}

/// The configured floor, or `None` when the guard is disabled (unset or empty).
/// A set-but-unparseable value is treated as disabled and warned about, so a
/// typo never silently blocks every branch create.
fn configured_min_free_bytes() -> Option<u64> {
    let raw = std::env::var(MIN_FREE_ENV).ok()?;
    if raw.trim().is_empty() {
        return None;
    }
    match parse_min_free_bytes(&raw) {
        floor @ Some(_) => floor,
        None => {
            tracing::warn!(
                env = MIN_FREE_ENV,
                value = %raw,
                "ignoring an unparseable ZFS minimum-free-space floor; expected a byte count \
                 optionally suffixed with K/M/G/T"
            );
            None
        }
    }
}

/// Read the dataset's currently available bytes with an unprivileged
/// `zfs get`. `None` when the read fails, so the guard fails open (a probe
/// error must not block a branch create).
fn dataset_available_bytes(dataset: &str) -> Option<u64> {
    let output = std::process::Command::new("zfs")
        .args(["get", "-Hp", "-o", "value", "available", dataset])
        .stderr(std::process::Stdio::null())
        .reliable_output()
        .ok()
        .filter(|output| output.status.success())?;
    String::from_utf8_lossy(&output.stdout).trim().parse::<u64>().ok()
}

/// The refusal message when `available` is below `floor`, or `None` when there
/// is enough space. Pure so the threshold decision and its remediation text
/// are unit-testable without a pool.
fn insufficient_free_space_refusal(dataset: &str, available: u64, floor: u64) -> Option<String> {
    if available >= floor {
        return None;
    }
    let gib = |bytes: u64| format!("{:.2} GiB", bytes as f64 / f64::from(1u32 << 30));
    Some(format!(
        "refusing to take a branch snapshot of dataset '{dataset}': only {} is free, below the \
         configured floor of {} ({MIN_FREE_ENV}). A branch snapshot pins everything later \
         deleted from the dataset, so taking one now risks filling the pool. Free space first — \
         `ah branch rm <id>` for unused branches, or `ah gc zfs-snapshots` — or lower/unset \
         {MIN_FREE_ENV}.",
        gib(available),
        gib(floor),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::ResourceIntentState;
    use std::io::{Read, Write};
    use std::path::Path;
    use std::sync::Mutex;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn min_free_floor_parses_bytes_and_binary_suffixes() {
        assert_eq!(parse_min_free_bytes("1073741824"), Some(1u64 << 30));
        assert_eq!(parse_min_free_bytes("20G"), Some(20u64 << 30));
        assert_eq!(parse_min_free_bytes("512m"), Some(512u64 << 20));
        assert_eq!(parse_min_free_bytes("4k"), Some(4u64 << 10));
        assert_eq!(parse_min_free_bytes("2T"), Some(2u64 << 40));
        // Surrounding whitespace and whitespace before the unit are tolerated.
        assert_eq!(parse_min_free_bytes("  8 G "), Some(8u64 << 30));
    }

    #[test]
    fn min_free_floor_rejects_empty_and_malformed_values() {
        assert_eq!(parse_min_free_bytes(""), None);
        assert_eq!(parse_min_free_bytes("   "), None);
        assert_eq!(parse_min_free_bytes("lots"), None);
        // An unrecognised unit (bytes "B" included) is rejected rather than
        // silently treated as bytes.
        assert_eq!(parse_min_free_bytes("5GiB"), None);
        assert_eq!(parse_min_free_bytes("5B"), None);
        assert_eq!(parse_min_free_bytes("-1"), None);
        // Overflow is rejected, not wrapped.
        assert_eq!(parse_min_free_bytes("999999999999T"), None);
    }

    #[test]
    fn free_space_refusal_fires_only_below_the_floor() {
        let floor = 20u64 << 30;
        // At or above the floor: no refusal.
        assert!(insufficient_free_space_refusal("pool/home", floor, floor).is_none());
        assert!(insufficient_free_space_refusal("pool/home", floor + 1, floor).is_none());
        // Below the floor: a refusal that names the dataset, the floor knob and
        // the remediation commands an operator needs.
        let message = insufficient_free_space_refusal("pool/home", 1u64 << 30, floor)
            .expect("below the floor must refuse");
        assert!(message.contains("pool/home"), "{message}");
        assert!(message.contains(MIN_FREE_ENV), "{message}");
        assert!(message.contains("ah branch rm"), "{message}");
        assert!(message.contains("ah gc zfs-snapshots"), "{message}");
    }

    #[derive(Default)]
    struct RecordingZfsCleanupExecutor {
        actions: Mutex<Vec<ZfsCleanupAction>>,
    }

    impl RecordingZfsCleanupExecutor {
        fn actions(&self) -> Vec<ZfsCleanupAction> {
            self.actions.lock().expect("cleanup actions mutex").clone()
        }
    }

    impl ZfsCleanupExecutor for RecordingZfsCleanupExecutor {
        fn execute_zfs_cleanup_action(
            &self,
            action: &ZfsCleanupAction,
            _lifecycle: &str,
            _exact_identity: Option<(&str, &str)>,
        ) -> Result<()> {
            self.actions.lock().expect("cleanup actions mutex").push(action.clone());
            Ok(())
        }
    }

    struct FailingZfsCleanupExecutor {
        actions: Mutex<Vec<ZfsCleanupAction>>,
        fail_unmount: bool,
        fail_delete: bool,
    }

    impl FailingZfsCleanupExecutor {
        fn new(fail_unmount: bool, fail_delete: bool) -> Self {
            Self {
                actions: Mutex::new(Vec::new()),
                fail_unmount,
                fail_delete,
            }
        }

        fn actions(&self) -> Vec<ZfsCleanupAction> {
            self.actions.lock().expect("cleanup actions mutex").clone()
        }
    }

    impl ZfsCleanupExecutor for FailingZfsCleanupExecutor {
        fn execute_zfs_cleanup_action(
            &self,
            action: &ZfsCleanupAction,
            _lifecycle: &str,
            _exact_identity: Option<(&str, &str)>,
        ) -> Result<()> {
            self.actions.lock().expect("cleanup actions mutex").push(action.clone());
            match action {
                ZfsCleanupAction::Unmount(_) if self.fail_unmount => Err(
                    ah_fs_snapshots_traits::Error::snapshot_cleanup("simulated unmount failure"),
                ),
                ZfsCleanupAction::Delete(_) if self.fail_delete => Err(
                    ah_fs_snapshots_traits::Error::snapshot_cleanup("simulated delete failure"),
                ),
                _ => Ok(()),
            }
        }
    }

    fn write_test_log(test_name: &str, body: &str) -> PathBuf {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before UNIX_EPOCH")
            .as_nanos();
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-fs-snapshots-zfs");
        std::fs::create_dir_all(&directory).expect("create persistent ZFS provider log directory");
        let path = directory.join(format!(
            "ah-test-zfs-{test_name}-{}-{now}.log",
            std::process::id()
        ));
        std::fs::write(&path, body).expect("write test log");
        path
    }

    struct FailureLog<'a>(&'a Path);

    impl Drop for FailureLog<'_> {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write as _;

                let size = std::fs::metadata(self.0).map(|meta| meta.len()).unwrap_or(0);
                let mut stderr = std::io::stderr().lock();
                let _ = writeln!(stderr, "test log: {} ({size} bytes)", self.0.display());
            }
        }
    }

    #[test]
    fn test_zfs_snapshot_presence_identity_and_daemon_errors_fail_closed() {
        let dataset = format!("ah_presence_pool_{}/dataset", std::process::id());
        let branch_id = "starting-point-presence-test";
        let snapshot_id =
            crate::resource_provider::zfs_identity::plan_snapshot_name(&dataset, branch_id);
        let mut snapshot = SnapshotRef {
            id: snapshot_id,
            label: None,
            provider: SnapshotProviderKind::Zfs,
            meta: HashMap::from([
                ("dataset".to_string(), dataset.clone()),
                ("zfs_starting_point_closure".to_string(), "v1".to_string()),
                ("resource_branch_id".to_string(), branch_id.to_string()),
                (
                    "resource_intent_token".to_string(),
                    "zfs-starting-point-presence-test".to_string(),
                ),
            ]),
        };
        let identity = ZfsProvider::validate_presence_identity(&snapshot);
        let log = write_test_log(
            "snapshot-presence-identity-and-daemon-errors",
            &format!("snapshot={snapshot:?}\nidentity_result={identity:?}\n"),
        );
        let _failure_log = FailureLog(&log);
        assert_eq!(
            identity.unwrap_or_else(|error| {
                panic!(
                    "valid exact identity was rejected: {error}; log={}",
                    log.display()
                )
            }),
            dataset,
            "log={}",
            log.display()
        );

        let legacy_snapshot = SnapshotRef {
            id: snapshot.id.clone(),
            label: None,
            provider: SnapshotProviderKind::Zfs,
            meta: HashMap::from([
                ("dataset".to_string(), dataset.clone()),
                ("zfs_starting_point_closure".to_string(), "v1".to_string()),
            ]),
        };
        let legacy_identity = ZfsProvider::validate_presence_identity(&legacy_snapshot);
        std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .and_then(|mut file| writeln!(file, "legacy_identity_result={legacy_identity:?}"))
            .expect("append legacy ZFS identity result");
        assert_eq!(
            legacy_identity.expect("legacy ZFS identity must remain compatible"),
            dataset,
            "log={}",
            log.display()
        );

        snapshot.id = "-pool/dataset@ah_snapshot_injected".to_string();
        assert!(
            ZfsProvider::validate_presence_identity(&snapshot).is_err(),
            "option-shaped ZFS selector must fail before daemon invocation; log={}",
            log.display()
        );

        snapshot.id = crate::resource_provider::zfs_identity::plan_snapshot_name(
            snapshot.meta.get("dataset").expect("dataset metadata"),
            branch_id,
        );
        snapshot
            .meta
            .insert("dataset".to_string(), "different-pool/dataset".to_string());
        assert!(
            ZfsProvider::validate_presence_identity(&snapshot).is_err(),
            "conflicting provider identity must fail closed; log={}",
            log.display()
        );

        snapshot.meta = HashMap::from([("dataset".to_string(), dataset.clone())]);
        snapshot.id = format!("{dataset}@presence_probe");
        let unavailable_socket = tempfile::tempdir()
            .expect("create isolated ZFS daemon socket directory")
            .path()
            .join("missing-daemon.sock");
        let provider = ZfsProvider {
            daemon_client: DaemonClient::for_fake_daemon(unavailable_socket),
            wait_out_busy_teardown: false,
        };
        let presence = provider.snapshot_presence(&snapshot);
        std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .and_then(|mut file| writeln!(file, "daemon_presence_result={presence:?}"))
            .expect("append daemon result to ZFS presence log");
        assert!(
            presence.is_err(),
            "an unavailable or failed authoritative ZFS query must not become Missing; log={}",
            log.display()
        );
    }

    /// Verifies that ZfsProvider is created with correct kind.
    #[test]
    fn test_zfs_provider_creation() {
        let provider = ZfsProvider::new();
        assert_eq!(provider.kind(), SnapshotProviderKind::Zfs);
    }

    fn deterministic_starting_point_plan(label: &str) -> ZfsStartingPointPlan {
        let dataset = format!("pool/project/ah_starting_point_{label}");
        let branch = format!("starting-point-{label}");
        let token = format!("zfs-starting-point-{label}");
        ZfsStartingPointPlan {
            closure: ZfsStartingPointClosureIdentity::new(
                &dataset,
                format!("{dataset}@ah_snapshot_{label}"),
            )
            .expect("valid deterministic closure"),
            label: Some(label.to_string()),
            identity: ZfsProvider::planned_identity(&branch, &token, "test-owner"),
        }
    }

    #[tokio::test]
    async fn starting_point_candidate_is_durable_before_allocation_callback() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let log = write_test_log(
            "starting-point-intent-before-allocation",
            "candidate must be durable and exact before allocation callback\n",
        );
        let _failure_log = FailureLog(&log);
        let db = ah_local_db::Database::open_in_memory().await.expect("open database");
        let tenant = ah_local_db::TenantContext::default();
        let starting_points = ah_local_db::StartingPointStore::new(db.pool(), &tenant);
        let resources = starting_points.resource_intent_store();
        let plan = deterministic_starting_point_plan("intent-before-allocation");
        resources.ensure_branch(plan.branch_id()).await.expect("commit branch first");
        let candidate = starting_points
            .commit_zfs_candidate(&plan.intent_plan().expect("candidate plan"))
            .await
            .expect("commit exact candidate");
        let attempts = Arc::new(AtomicUsize::new(0));
        let callback_attempts = attempts.clone();
        let callback_store = resources.clone();
        let callback_intent = candidate.id.clone();

        let workspace = ZfsProvider::new()
            .allocate_starting_point_after_candidate_with(&plan, &candidate, move || async move {
                let durable = callback_store.get(&callback_intent).await?.ok_or_else(|| {
                    ah_local_db::Error::generic("candidate missing at allocation")
                })?;
                if durable.state != ResourceIntentState::Creating {
                    return Err(anyhow::anyhow!("candidate was promoted before allocation"));
                }
                callback_attempts.fetch_add(1, Ordering::SeqCst);
                Ok(PreparedWorkspace {
                    exec_path: PathBuf::from("/deterministic/starting-point"),
                    working_copy: WorkingCopyMode::CowOverlay,
                    provider: SnapshotProviderKind::Zfs,
                    cleanup_token: "not-cleanup-authority".to_string(),
                })
            })
            .await
            .unwrap_or_else(|error| panic!("allocate callback: {error:#}; log={}", log.display()));
        assert_eq!(
            workspace.provider,
            SnapshotProviderKind::Zfs,
            "log={}",
            log.display()
        );
        assert_eq!(attempts.load(Ordering::SeqCst), 1, "log={}", log.display());

        let mut mismatched = candidate.clone();
        mismatched.branch_id.push_str("-foreign");
        ZfsProvider::new()
            .allocate_starting_point_after_candidate_with(&plan, &mismatched, || async {
                panic!("mismatched candidate reached allocation side effect")
            })
            .await
            .expect_err("mismatched candidate must fail before allocation");
        assert_eq!(attempts.load(Ordering::SeqCst), 1, "log={}", log.display());
    }

    #[tokio::test]
    async fn failed_starting_point_allocation_keeps_unpublished_candidate_reclaimable() {
        let log = write_test_log(
            "starting-point-allocation-failure",
            "injected allocation failure must leave creating candidate and no metadata\n",
        );
        let _failure_log = FailureLog(&log);
        let db = ah_local_db::Database::open_in_memory().await.expect("open database");
        let tenant = ah_local_db::TenantContext::default();
        let starting_points = ah_local_db::StartingPointStore::new(db.pool(), &tenant);
        let resources = starting_points.resource_intent_store();
        let plan = deterministic_starting_point_plan("allocation-failure");
        resources.ensure_branch(plan.branch_id()).await.expect("commit branch first");
        let candidate = starting_points
            .commit_zfs_candidate(&plan.intent_plan().expect("candidate plan"))
            .await
            .expect("commit exact candidate");

        ZfsProvider::new()
            .allocate_starting_point_after_candidate_with(&plan, &candidate, || async {
                anyhow::bail!("injected substrate allocation failure")
            })
            .await
            .expect_err("allocation failure must propagate");
        let durable = resources
            .get(&candidate.id)
            .await
            .expect("read candidate")
            .expect("candidate remains");
        assert_eq!(
            durable.state,
            ResourceIntentState::Creating,
            "log={}",
            log.display()
        );
        assert!(durable.resource_identity.is_none(), "log={}", log.display());
        assert!(
            starting_points.list_all().await.expect("list metadata").is_empty(),
            "failed candidate must not be auto-published; log={}",
            log.display()
        );
    }

    #[test]
    fn starting_point_cleanup_is_exact_child_before_parent_without_recursive_actions() {
        let log = write_test_log(
            "starting-point-exact-cleanup-order",
            "direct snapshot delete, exact unmount, exact dataset delete; no recursive action\n",
        );
        let _failure_log = FailureLog(&log);
        let closure = deterministic_starting_point_plan("cleanup-order").closure;
        let plan = zfs_starting_point_cleanup_plan(&closure).expect("valid cleanup plan");
        assert_eq!(
            plan,
            vec![
                ZfsCleanupAction::Delete(closure.snapshot.clone()),
                ZfsCleanupAction::Unmount(closure.dataset.clone()),
                ZfsCleanupAction::Delete(closure.dataset.clone()),
            ],
            "log={}",
            log.display()
        );
        let executor = RecordingZfsCleanupExecutor::default();
        execute_zfs_cleanup_plan(
            &executor,
            &plan,
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
            Some((
                "starting-point-cleanup-order",
                "zfs-starting-point-cleanup-order",
            )),
        )
        .expect("execute deterministic exact cleanup");
        assert_eq!(executor.actions(), plan, "log={}", log.display());
    }

    #[test]
    fn raw_zfs_workspace_allocators_require_durable_plan_api() {
        let log = write_test_log(
            "raw-workspace-allocators-require-ledger",
            "exercises both generic allocation entry points without requiring a live ZFS host\n",
        );
        let _failure_log = FailureLog(&log);
        let provider = ZfsProvider::new();
        let prepare = provider
            .prepare_writable_workspace(Path::new("/unused"), WorkingCopyMode::CowOverlay)
            .expect_err("raw CoW prepare must fail before substrate discovery");
        let snapshot = SnapshotRef {
            id: "pool/work@retained".to_string(),
            label: None,
            provider: SnapshotProviderKind::Zfs,
            meta: HashMap::new(),
        };
        let branch = provider
            .branch_from_snapshot(&snapshot, WorkingCopyMode::CowOverlay)
            .expect_err("raw snapshot branch must fail before substrate discovery");
        let prepared = PreparedWorkspace {
            exec_path: PathBuf::from("/unused"),
            working_copy: WorkingCopyMode::InPlace,
            provider: SnapshotProviderKind::Zfs,
            cleanup_token: "zfs:inplace:/unused".to_string(),
        };
        let retained = provider
            .snapshot_now(&prepared, Some("retained"))
            .expect_err("raw retained snapshot must fail before substrate discovery");
        let durable_snapshot = SnapshotRef {
            id: "pool/work@ah_snapshot_durable".to_string(),
            label: None,
            provider: SnapshotProviderKind::Zfs,
            meta: HashMap::from([
                ("resource_branch_id".to_string(), "durable".to_string()),
                (
                    "resource_intent_token".to_string(),
                    "zfs-retained-snapshot-durable".to_string(),
                ),
            ]),
        };
        let delete = provider
            .delete_snapshot(&durable_snapshot)
            .expect_err("raw durable retained delete must fail before substrate access");
        let prepare = prepare.to_string();
        let branch = branch.to_string();
        let retained = retained.to_string();
        let delete = delete.to_string();
        std::fs::write(
            &log,
            format!("prepare={prepare}\nbranch={branch}\nretained={retained}\ndelete={delete}\n"),
        )
        .expect("write test log");
        assert!(prepare.contains("ledger-backed plan/allocate API"));
        assert!(branch.contains("ledger-backed plan/allocate API"));
        assert!(retained.contains("ledger-backed retained-snapshot plan/allocate API"));
        assert!(delete.contains("ledger-backed async API"));
    }

    #[test]
    fn zfs_workspace_and_snapshotref_identities_have_distinct_lifecycles() {
        let log = write_test_log(
            "workspace-and-snapshotref-lifecycles",
            "verifies ephemeral workspace and branch-clone identities remain distinct from retained SnapshotRef identities\n",
        );
        let _failure_log = FailureLog(&log);
        let workspace = ZfsProvider::planned_identity_with_lifecycle(
            "workspace-closure",
            "workspace-closure",
            "test-owner",
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
        );
        let retained = ZfsProvider::planned_identity_with_lifecycle(
            "snapshotref",
            "snapshotref",
            "test-owner",
            ZFS_LIFECYCLE_RETAINED_SNAPSHOT,
        );
        let branch_clone = ZfsProvider::planned_identity_with_lifecycle(
            "branch-from-snapshot",
            "branch-from-snapshot",
            "test-owner",
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
        );

        assert_eq!(
            workspace.lifecycle,
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes(),
            "workspace closure members must be ephemeral"
        );
        assert_eq!(
            retained.lifecycle,
            ZFS_LIFECYCLE_RETAINED_SNAPSHOT.as_bytes(),
            "SnapshotRef snapshots must remain retained"
        );
        assert_eq!(
            branch_clone.lifecycle,
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes(),
            "branch clone from a retained SnapshotRef must be ephemeral"
        );
    }

    #[tokio::test]
    async fn production_retained_zfs_snapshot_intent_precedes_allocation_and_replays_exactly() {
        use ah_local_db::{Database, ResourceIntentState};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let log = write_test_log(
            "production-retained-snapshot-write-ahead-replay",
            "retained SnapshotRef allocation must observe one exact creating intent before each idempotent substrate attempt\n",
        );
        let _failure_log = FailureLog(&log);
        let db = Database::open_in_memory()
            .await
            .unwrap_or_else(|error| panic!("open intent database: {error}; log={}", log.display()));
        let store = ResourceIntentStore::new(db.pool());
        let branch_id = "retained-snapshot-replay-test";
        let token = "zfs-retained-snapshot-replay-test";
        let snapshot_name = "pool/work@ah_snapshot_retained-snapshot-replay-test";
        let plan = ZfsRetainedSnapshotPlan {
            source_dataset: "pool/work".to_string(),
            snapshot_name: snapshot_name.to_string(),
            label: Some("checkpoint".to_string()),
            metadata: HashMap::from([
                ("dataset".to_string(), "pool/work".to_string()),
                (
                    "zfs_lifecycle".to_string(),
                    ZFS_LIFECYCLE_RETAINED_SNAPSHOT.to_string(),
                ),
            ]),
            identity: ZfsProvider::planned_identity_with_lifecycle(
                branch_id,
                token,
                "test-owner",
                ZFS_LIFECYCLE_RETAINED_SNAPSHOT,
            ),
        };
        let attempts = Arc::new(AtomicUsize::new(0));

        for expected_attempt in 1..=2 {
            let observed_attempts = attempts.clone();
            let expected_snapshot = snapshot_name.to_string();
            let (snapshot, intent) = ZfsProvider::new()
                .allocate_retained_snapshot_after_intent_with(
                    &store,
                    &plan,
                    move |committed| async move {
                    if committed.state != ResourceIntentState::Creating
                        && committed.state != ResourceIntentState::Running
                    {
                        anyhow::bail!("allocation observed invalid intent state {:?}", committed.state);
                    }
                    if expected_attempt == 1
                        && (committed.state != ResourceIntentState::Creating
                            || committed.resource_identity.is_some())
                    {
                        anyhow::bail!(
                            "first allocation did not observe exact pre-R2 creating intent: {committed:?}"
                        );
                    }
                    observed_attempts.fetch_add(1, Ordering::SeqCst);
                    Ok(SnapshotRef {
                        id: expected_snapshot,
                        label: Some("checkpoint".to_string()),
                        provider: SnapshotProviderKind::Zfs,
                        meta: HashMap::new(),
                    })
                    },
                )
                .await
                .unwrap_or_else(|error| {
                    panic!(
                        "durable retained allocation attempt {expected_attempt}: {error:#}; log={}",
                        log.display()
                    )
                });
            assert_eq!(snapshot.id, snapshot_name, "log={}", log.display());
            assert_eq!(intent.branch_id, branch_id, "log={}", log.display());
            assert_eq!(intent.idempotency_token, token, "log={}", log.display());
            assert_eq!(
                intent.resource_identity.as_deref(),
                Some(snapshot_name),
                "log={}",
                log.display()
            );
        }

        let intents = store.list_for_branch(branch_id).await.unwrap_or_else(|error| {
            panic!("list retained intents: {error}; log={}", log.display())
        });
        std::fs::write(
            &log,
            format!(
                "attempts={}\nintents={intents:#?}\nplan={plan:#?}\n",
                attempts.load(Ordering::SeqCst)
            ),
        )
        .expect("write retained replay test log");
        assert_eq!(attempts.load(Ordering::SeqCst), 2, "log={}", log.display());
        assert_eq!(intents.len(), 1, "log={}", log.display());
        assert_eq!(
            intents[0].resource_kind,
            "persistent-retained-snapshot",
            "log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn retained_zfs_explicit_delete_is_exact_confirmed_and_retryable() {
        use ah_local_db::Database;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let log = write_test_log(
            "retained-zfs-explicit-delete-exact-confirmed-retryable",
            "explicit retained deletion must use its durable identity and remain nonterminal until confirmed absent\n",
        );
        let _failure_log = FailureLog(&log);
        let db = Database::open_in_memory()
            .await
            .unwrap_or_else(|error| panic!("open intent database: {error}; log={}", log.display()));
        let store = ResourceIntentStore::new(db.pool());
        let provider = ZfsProvider::new();
        let branch_id = "retained-snapshot-delete-test";
        let token = "zfs-retained-snapshot-delete-test";
        let snapshot_name = "pool/work@ah_snapshot_retained-snapshot-delete-test";
        let plan = ZfsRetainedSnapshotPlan {
            source_dataset: "pool/work".to_string(),
            snapshot_name: snapshot_name.to_string(),
            label: Some("checkpoint".to_string()),
            metadata: HashMap::from([
                ("dataset".to_string(), "pool/work".to_string()),
                (
                    "zfs_lifecycle".to_string(),
                    ZFS_LIFECYCLE_RETAINED_SNAPSHOT.to_string(),
                ),
                ("resource_branch_id".to_string(), branch_id.to_string()),
                ("resource_intent_token".to_string(), token.to_string()),
            ]),
            identity: ZfsProvider::planned_identity_with_lifecycle(
                branch_id,
                token,
                "test-owner",
                ZFS_LIFECYCLE_RETAINED_SNAPSHOT,
            ),
        };
        let snapshot = plan.metadata.clone();
        provider
            .allocate_retained_snapshot_after_intent_with(&store, &plan, |_| async {
                Ok(SnapshotRef {
                    id: snapshot_name.to_string(),
                    label: Some("checkpoint".to_string()),
                    provider: SnapshotProviderKind::Zfs,
                    meta: HashMap::new(),
                })
            })
            .await
            .unwrap_or_else(|error| {
                panic!("seed retained intent: {error:#}; log={}", log.display())
            });
        let snapshot = SnapshotRef {
            id: snapshot_name.to_string(),
            label: Some("checkpoint".to_string()),
            provider: SnapshotProviderKind::Zfs,
            meta: snapshot,
        };
        let cleanup_attempts = Arc::new(AtomicUsize::new(0));

        let failed_attempts = cleanup_attempts.clone();
        let failed = provider
            .delete_retained_snapshot_after_intent_with(
                &store,
                &snapshot,
                move |intent| async move {
                    assert_eq!(intent.branch_id, branch_id);
                    assert_eq!(intent.idempotency_token, token);
                    failed_attempts.fetch_add(1, Ordering::SeqCst);
                    anyhow::bail!("injected exact deletion failure")
                },
                |_| async { panic!("confirmation must not run after deletion failure") },
            )
            .await;
        assert!(
            failed.is_err(),
            "deletion failure was swallowed; log={}",
            log.display()
        );
        assert_eq!(
            store.get_by_token(token).await.expect("read intent").expect("intent").state,
            ResourceIntentState::Terminating,
            "deletion failure became terminal; log={}",
            log.display()
        );

        let unconfirmed_attempts = cleanup_attempts.clone();
        let unconfirmed = provider
            .delete_retained_snapshot_after_intent_with(
                &store,
                &snapshot,
                move |_| async move {
                    unconfirmed_attempts.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
                |_| async { Ok(false) },
            )
            .await;
        assert!(
            unconfirmed.is_err(),
            "missing list-back confirmation was accepted; log={}",
            log.display()
        );
        assert_eq!(
            store.get_by_token(token).await.expect("read intent").expect("intent").state,
            ResourceIntentState::Terminating,
            "unconfirmed deletion became terminal; log={}",
            log.display()
        );

        let confirmed_attempts = cleanup_attempts.clone();
        let terminated = provider
            .delete_retained_snapshot_after_intent_with(
                &store,
                &snapshot,
                move |_| async move {
                    confirmed_attempts.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
                |_| async { Ok(true) },
            )
            .await
            .unwrap_or_else(|error| panic!("confirmed delete: {error:#}; log={}", log.display()));
        assert_eq!(
            terminated.state,
            ResourceIntentState::Terminated,
            "log={}",
            log.display()
        );

        provider
            .delete_retained_snapshot_after_intent_with(
                &store,
                &snapshot,
                |_| async { panic!("terminal replay must not reissue retained deletion") },
                |_| async { Ok(true) },
            )
            .await
            .unwrap_or_else(|error| panic!("terminal replay: {error:#}; log={}", log.display()));
        assert_eq!(
            cleanup_attempts.load(Ordering::SeqCst),
            3,
            "log={}",
            log.display()
        );

        let mut mismatched = snapshot.clone();
        mismatched.meta.insert(
            "resource_intent_token".to_string(),
            "zfs-retained-snapshot-foreign".to_string(),
        );
        let mismatch = provider
            .delete_retained_snapshot_after_intent_with(
                &store,
                &mismatched,
                |_| async { panic!("mismatched SnapshotRef reached deletion") },
                |_| async { panic!("mismatched SnapshotRef reached confirmation") },
            )
            .await;
        assert!(
            mismatch.is_err(),
            "mismatched authority was accepted; log={}",
            log.display()
        );
        std::fs::write(
            &log,
            format!(
                "cleanup_attempts={}\nterminal_state={:?}\nmismatch={mismatch:#?}\n",
                cleanup_attempts.load(Ordering::SeqCst),
                terminated.state,
            ),
        )
        .expect("write retained deletion log");
    }

    /// Verifies that non-ZFS paths report zero capability score.
    #[test]
    fn test_zfs_capabilities_on_non_zfs_path() {
        let provider = ZfsProvider::new();
        // Use /proc which is never on ZFS (unlike /boot which may be on ZFS-root systems)
        let capabilities = provider.detect_capabilities(Path::new("/proc"));

        // On a non-ZFS path, should have low score
        assert_eq!(capabilities.kind, SnapshotProviderKind::Zfs);
        assert_eq!(capabilities.score, 0);
        assert!(!capabilities.supports_cow_overlay);
    }

    /// Verifies that auto-detection does not advertise ZFS CoW support unless
    /// the privileged snapshots daemon is reachable.
    #[test]
    fn test_zfs_capabilities_require_daemon_for_cow_overlay() {
        let _log_path = write_test_log(
            "capabilities-require-daemon",
            "verifies missing daemon prevents ZFS from being selected by Auto mode\n",
        );
        let capabilities = ZfsProvider::capabilities_for_detected_dataset(
            "pool/test".to_string(),
            ZfsDaemonDatasetAccess::Unavailable("socket not reachable".to_string()),
        );

        assert_eq!(capabilities.kind, SnapshotProviderKind::Zfs);
        assert_eq!(capabilities.score, 0);
        assert!(!capabilities.supports_cow_overlay);
        assert_eq!(
            capabilities.metadata.get("dataset").map(String::as_str),
            Some("pool/test")
        );
        assert!(
            capabilities.notes.iter().any(|note| note.contains("daemon")),
            "notes should explain the missing daemon: {:?}",
            capabilities.notes
        );
    }

    /// Verifies that Auto mode does not select ZFS when the daemon is running
    /// but its allowlist rejects the repository dataset.
    #[test]
    fn test_zfs_capabilities_denied_dataset_do_not_offer_cow_overlay() {
        let _log_path = write_test_log(
            "capabilities-denied-dataset",
            "verifies daemon dataset policy denials make ZFS non-viable for Auto mode\n",
        );
        let capabilities = ZfsProvider::capabilities_for_detected_dataset(
            "rpool/userdata/home".to_string(),
            ZfsDaemonDatasetAccess::Denied(
                "Dataset restriction: ZFS dataset 'rpool/userdata/home' is not within any allowed dataset"
                    .to_string(),
            ),
        );

        assert_eq!(capabilities.kind, SnapshotProviderKind::Zfs);
        assert_eq!(capabilities.score, 0);
        assert!(!capabilities.supports_cow_overlay);
        assert_eq!(
            capabilities.metadata.get("dataset").map(String::as_str),
            Some("rpool/userdata/home")
        );
        assert!(
            capabilities
                .notes
                .iter()
                .any(|note| note.contains("cannot manage this dataset")),
            "notes should explain the daemon policy denial: {:?}",
            capabilities.notes
        );
    }

    /// Verifies that a detected ZFS dataset remains preferred when the daemon
    /// needed for privileged clone/snapshot operations is available.
    #[test]
    fn test_zfs_capabilities_with_daemon_offer_cow_overlay() {
        let _log_path = write_test_log(
            "capabilities-daemon-allowed",
            "verifies allowed daemon policy keeps ZFS preferred for CoW overlay\n",
        );
        let capabilities = ZfsProvider::capabilities_for_detected_dataset(
            "pool/test".to_string(),
            ZfsDaemonDatasetAccess::Allowed,
        );

        assert_eq!(capabilities.kind, SnapshotProviderKind::Zfs);
        assert_eq!(capabilities.score, 90);
        assert!(capabilities.supports_cow_overlay);
        assert!(
            capabilities.notes.iter().any(|note| note.contains("pool/test")),
            "notes should include the selected dataset: {:?}",
            capabilities.notes
        );
    }

    /// Verifies that InPlace workspace mode succeeds without ZFS filesystem.
    #[test]
    fn test_zfs_inplace_workspace_creation() {
        let provider = ZfsProvider::new();
        let repo_path = Path::new("/tmp/test_repo");

        let result = provider.prepare_writable_workspace(repo_path, WorkingCopyMode::InPlace);

        // Should succeed even without ZFS
        assert!(result.is_ok());
        let ws = result.unwrap();
        assert_eq!(ws.working_copy, WorkingCopyMode::InPlace);
        assert_eq!(ws.provider, SnapshotProviderKind::Zfs);
        assert!(ws.cleanup_token.starts_with("zfs:inplace:"));
    }

    /// Verifies that Worktree mode fails with not-implemented error.
    #[test]
    fn test_zfs_worktree_mode_not_implemented() {
        let provider = ZfsProvider::new();
        let repo_path = Path::new("/tmp/test_repo");

        let result = provider.prepare_writable_workspace(repo_path, WorkingCopyMode::Worktree);

        // Should fail with not implemented error
        assert!(result.is_err());
    }

    /// Verifies that Auto mode falls back to Worktree and fails.
    #[test]
    fn test_zfs_auto_mode_falls_back_to_worktree() {
        let provider = ZfsProvider::new();
        let repo_path = Path::new("/tmp/test_repo");

        let result = provider.prepare_writable_workspace(repo_path, WorkingCopyMode::Isolated);

        // Should fail with not implemented error (same as worktree)
        assert!(result.is_err());
    }

    /// Verifies that cleanup rejects tokens with invalid format.
    #[test]
    fn test_cleanup_invalid_token() {
        let provider = ZfsProvider::new();
        let result = provider.cleanup("invalid:token");

        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Invalid ZFS cleanup token"));
    }

    /// Verifies the teardown cascade only reconstructs refs for retained
    /// snapshots living on the workspace clone: same-dataset retained rows
    /// qualify, while other datasets, other resource kinds, identity-less
    /// pre-R2 rows, and sibling datasets sharing a name prefix are left
    /// for their own owners.
    #[test]
    fn test_workspace_teardown_cascade_matches_only_clone_retained_children() {
        let log = write_test_log(
            "workspace-teardown-cascade-matcher",
            "cascade must reconstruct refs for retained snapshots on the clone only\n",
        );
        let _failure_log = FailureLog(&log);
        fn intent(
            branch_id: &str,
            token: &str,
            kind: &str,
            identity: Option<&str>,
        ) -> ResourceIntent {
            ResourceIntent {
                id: format!("intent-{token}"),
                branch_id: branch_id.to_string(),
                provider: LedgerProvider::Zfs,
                resource_kind: kind.to_string(),
                planned_name: identity.unwrap_or("pool/work@pending").to_string(),
                idempotency_token: token.to_string(),
                state: ResourceIntentState::Running,
                resource_identity: identity.map(str::to_string),
                created_at: "2026-01-01T00:00:00Z".to_string(),
                last_seen: "2026-01-01T00:00:00Z".to_string(),
            }
        }
        let clone = "pool/work-ah_branch_branch";
        let intents = vec![
            intent(
                "retained-snapshot-op1",
                "zfs-retained-snapshot-op1",
                "persistent-retained-snapshot",
                Some("pool/work-ah_branch_branch@ah_snapshot_retained-op1"),
            ),
            intent(
                "retained-snapshot-op2",
                "zfs-retained-snapshot-op2",
                "persistent-retained-snapshot",
                Some("pool/other@ah_snapshot_retained-op2"),
            ),
            intent(
                "workspace-branch",
                "zfs-workspace:workspace-branch",
                "clone",
                Some("pool/work-ah_branch_branch"),
            ),
            intent(
                "retained-snapshot-op3",
                "zfs-retained-snapshot-op3",
                "persistent-retained-snapshot",
                None,
            ),
            intent(
                "retained-snapshot-op4",
                "zfs-retained-snapshot-op4",
                "persistent-retained-snapshot",
                Some("pool/work-ah_branch_branch2@ah_snapshot_retained-op4"),
            ),
        ];
        let refs = workspace_retained_snapshot_refs(&intents, clone);
        std::fs::write(&log, format!("refs={refs:#?}\n")).expect("write cascade matcher log");
        assert_eq!(refs.len(), 1, "log={}", log.display());
        assert_eq!(
            refs[0].id,
            "pool/work-ah_branch_branch@ah_snapshot_retained-op1",
            "log={}",
            log.display()
        );
        assert_eq!(
            refs[0].provider,
            SnapshotProviderKind::Zfs,
            "log={}",
            log.display()
        );
        assert_eq!(
            refs[0].meta.get("resource_branch_id").map(String::as_str),
            Some("retained-snapshot-op1"),
            "log={}",
            log.display()
        );
        assert_eq!(
            refs[0].meta.get("resource_intent_token").map(String::as_str),
            Some("zfs-retained-snapshot-op1"),
            "log={}",
            log.display()
        );
    }

    #[test]
    fn test_cascade_child_identity_parse_accepts_local_retained() {
        let log = write_test_log(
            "cascade-child-identity-parse",
            "parser must accept local retained props and fail closed otherwise\n",
        );
        let _failure_log = FailureLog(&log);
        let child = "pool/work-ah_branch_b@ah_snapshot_retained-snapshot-op1";
        let output = [
            "ah:owner\tdepot\tlocal",
            "ah:branch\tretained-snapshot-op1\tlocal",
            "ah:lease-id\tzfs-retained-snapshot-op1\tlocal",
            "ah:lease-expires\t1790710390\tlocal",
            "ah:lifecycle\tretained-snapshot\tlocal",
        ]
        .join("\n");
        let (branch, lease) =
            parse_retained_child_identity(&output, child).expect("valid props must parse");
        assert_eq!(branch, "retained-snapshot-op1", "log={}", log.display());
        assert_eq!(lease, "zfs-retained-snapshot-op1", "log={}", log.display());

        // Non-local source fails closed.
        let inherited = output.replace(
            "ah:branch\tretained-snapshot-op1\tlocal",
            "ah:branch\tretained-snapshot-op1\tinherited from pool/work",
        );
        let error = parse_retained_child_identity(&inherited, child)
            .expect_err("inherited source must fail closed");
        assert!(
            error.to_string().contains("not locally set"),
            "log={}",
            log.display()
        );

        // Wrong lifecycle fails closed.
        let wrong_lifecycle = output.replace(
            "ah:lifecycle\tretained-snapshot\tlocal",
            "ah:lifecycle\tephemeral-workspace\tlocal",
        );
        let error = parse_retained_child_identity(&wrong_lifecycle, child)
            .expect_err("non-retained lifecycle must fail closed");
        assert!(
            error.to_string().contains("not retained-snapshot"),
            "log={}",
            log.display()
        );

        // Missing property fails closed.
        let missing: String = output
            .lines()
            .filter(|line| !line.starts_with("ah:lease-id"))
            .collect::<Vec<_>>()
            .join("\n");
        let error = parse_retained_child_identity(&missing, child)
            .expect_err("missing property must fail closed");
        assert!(
            error.to_string().contains("is missing"),
            "log={}",
            log.display()
        );

        // Malformed row (extra field) fails closed.
        let malformed = format!("{output}\nah:branch\tretained-snapshot-op1\tlocal\textra");
        parse_retained_child_identity(&malformed, child)
            .expect_err("malformed row must fail closed");
        std::fs::write(&log, "cascade child identity parse cases green\n")
            .expect("write cascade parser log");
    }

    /// Verifies that cleanup succeeds for inplace tokens (no-op).
    #[test]
    fn test_cleanup_inplace_token() {
        let provider = ZfsProvider::new();
        let result = provider.cleanup("zfs:inplace:/some/path");

        // Should succeed (no-op)
        assert!(result.is_ok());
    }

    /// A legacy success response to an owned clone is insufficient because it
    /// carries no daemon-verified mountpoint. The provider must fail closed and
    /// reclaim the clone through exact daemon operations without invoking a
    /// local privileged mount path.
    #[test]
    fn zfs_workspace_rejects_mountless_daemon_response_and_reclaims_clone() {
        use ah_fs_snapshots_daemon::types::{Request, Response};
        use ssz::{Decode as _, Encode as _};
        use std::os::unix::net::UnixListener;

        let log = write_test_log(
            "workspace-rejects-mountless-daemon-response",
            "starting fake daemon for mountless owned-clone response\n",
        );
        let _failure_log = FailureLog(&log);
        let temp = tempfile::tempdir().expect("create fake daemon tempdir");
        let socket = temp.path().join("daemon.sock");
        let listener = UnixListener::bind(&socket).expect("bind fake daemon socket");
        listener.set_nonblocking(true).expect("make fake daemon bounded");
        let server = std::thread::spawn(move || {
            let mut requests = Vec::new();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while requests.len() < 3 && std::time::Instant::now() < deadline {
                let (mut stream, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                        continue;
                    }
                    Err(error) => panic!("accept daemon request: {error}"),
                };
                let mut length = [0_u8; 4];
                stream.read_exact(&mut length).expect("read request length");
                let mut bytes = vec![0_u8; u32::from_be_bytes(length) as usize];
                stream.read_exact(&mut bytes).expect("read request body");
                requests.push(Request::from_ssz_bytes(&bytes).expect("decode daemon request"));

                // Success without a mountpoint models the stale response that
                // previously caused the provider to execute local sudo/zfs.
                let response = Response::success().as_ssz_bytes();
                stream
                    .write_all(&(response.len() as u32).to_be_bytes())
                    .expect("write response length");
                stream.write_all(&response).expect("write response body");
            }
            requests
        });

        let branch = "mountless-response";
        let lease_id = "zfs-workspace:mountless-response";
        let clone = "pool/work-ah_branch_mountless-response";
        let origin = "pool/work@starting-point";
        let identity = ZfsResourceIdentity {
            owner: ZfsProvider::resource_owner().into_bytes(),
            branch: branch.as_bytes().to_vec(),
            lease_id: lease_id.as_bytes().to_vec(),
            lease_expires_epoch: 4_000_000_000,
            lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
        };
        let plan = ZfsWorkspaceAllocationPlan {
            source_dataset: "pool/work".to_string(),
            origin_snapshot: origin.to_string(),
            private_snapshot: None,
            clone: clone.to_string(),
            workspace_relpath: PathBuf::new(),
            identity: identity.clone(),
        };
        let provider = ZfsProvider {
            daemon_client: DaemonClient::for_fake_daemon(&socket)
                .with_io_timeout(std::time::Duration::from_secs(2)),
            wait_out_busy_teardown: false,
        };

        let error = provider
            .allocate_workspace_plan(&plan, WorkingCopyMode::CowOverlay)
            .expect_err("mountless daemon response must fail closed");
        let requests = server.join().expect("join fake daemon");
        let policy =
            ZfsProvider::exact_resource_policy(ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE, branch, lease_id);
        let expected = vec![
            Request::clone_zfs_owned(origin.to_string(), clone.to_string(), identity),
            Request::unmount_zfs_exact(clone.to_string(), policy.clone()),
            Request::delete_zfs_exact(clone.to_string(), policy),
        ];

        std::fs::write(
            &log,
            format!(
                "test=workspace-rejects-mountless-daemon-response\n\
                 socket={}\nerror={error}\nrequests={requests:#?}\n",
                socket.display()
            ),
        )
        .expect("write mountless daemon response regression log");
        assert!(
            error.to_string().contains("did not return a usable absolute mountpoint"),
            "unexpected failure: {error}; log={}",
            log.display()
        );
        assert!(
            error.to_string().contains("refusing local privilege fallback"),
            "failure must document the closed privilege boundary: {error}; log={}",
            log.display()
        );
        assert_eq!(
            requests,
            expected,
            "rollback must use exact daemon operations only; log={}",
            log.display()
        );
    }

    #[test]
    fn zfs_workspace_accepts_only_authoritatively_mounted_real_directory() {
        use std::os::unix::fs::symlink;

        let log = write_test_log(
            "workspace-validates-daemon-mountpoint",
            "verifies daemon mountpoints require an exact authoritative real directory\n",
        );
        let _failure_log = FailureLog(&log);
        let temp = tempfile::tempdir().expect("create mountpoint validation tempdir");
        let dataset = "pool/work-ah_branch_mountpoint-validation";
        let uid = 4243;
        let mounted = ZfsProvider::temporary_clone_mountpoint_in(temp.path(), uid, dataset);
        std::fs::create_dir_all(&mounted).expect("create mounted clone directory");
        // Another uid's clone of the same dataset, and where a daemon that
        // kept every uid's clones in one directory would have put it.
        let other_uid = ZfsProvider::temporary_clone_mountpoint_in(temp.path(), uid + 1, dataset);
        std::fs::create_dir_all(&other_uid).expect("create another uid's clone directory");
        let shared = temp.path().join(ah_domain_types::zfs_clone_mount_component(dataset));
        std::fs::create_dir(&shared).expect("create a shared-root clone directory");
        let other = temp.path().join("other-clone");
        std::fs::create_dir(&other).expect("create mismatched clone directory");
        let mut legacy_component = dataset
            .chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
                    character
                } else {
                    '_'
                }
            })
            .collect::<String>();
        legacy_component.truncate(96);
        legacy_component.push('-');
        legacy_component.push_str(&ah_domain_types::path_hash(Path::new(dataset)));
        let legacy = temp.path().join(legacy_component);
        std::fs::create_dir(&legacy).expect("create old-daemon mountpoint");
        let accepted = ZfsProvider::validate_daemon_clone_mountpoint_in(
            temp.path(),
            uid,
            dataset,
            mounted.clone(),
            Some(mounted.clone()),
        );
        let mismatched = ZfsProvider::validate_daemon_clone_mountpoint_in(
            temp.path(),
            uid,
            dataset,
            mounted.clone(),
            Some(other.clone()),
        );
        let missing = ZfsProvider::validate_daemon_clone_mountpoint_in(
            temp.path(),
            uid,
            dataset,
            mounted.clone(),
            None,
        );
        let unauthorized = ZfsProvider::validate_daemon_clone_mountpoint_in(
            temp.path(),
            uid,
            dataset,
            other.clone(),
            Some(other.clone()),
        );
        let old_daemon = ZfsProvider::validate_daemon_clone_mountpoint_in(
            temp.path(),
            uid,
            dataset,
            legacy.clone(),
            Some(legacy.clone()),
        );
        let cross_uid = ZfsProvider::validate_daemon_clone_mountpoint_in(
            temp.path(),
            uid,
            dataset,
            other_uid.clone(),
            Some(other_uid.clone()),
        );
        let shared_root = ZfsProvider::validate_daemon_clone_mountpoint_in(
            temp.path(),
            uid,
            dataset,
            shared.clone(),
            Some(shared.clone()),
        );
        std::fs::remove_dir(&mounted).expect("remove real mountpoint");
        symlink(&other, &mounted).expect("replace mountpoint with redirect");
        let symlinked = ZfsProvider::validate_daemon_clone_mountpoint_in(
            temp.path(),
            uid,
            dataset,
            mounted.clone(),
            Some(mounted.clone()),
        );
        std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .and_then(|mut file| {
                writeln!(
                    file,
                    "dataset={dataset}\nmounted={}\nother={}\nlegacy={}\naccepted={accepted:#?}\nmismatched={mismatched:#?}\nmissing={missing:#?}\nunauthorized={unauthorized:#?}\nold_daemon={old_daemon:#?}\ncross_uid={cross_uid:#?}\nshared_root={shared_root:#?}\nsymlinked={symlinked:#?}",
                    mounted.display(),
                    other.display(),
                    legacy.display()
                )
            })
            .expect("append daemon mountpoint validation log");

        assert_eq!(accepted.expect("matching real mountpoint"), mounted);
        assert!(
            mismatched
                .expect_err("mismatched authoritative mountpoint must fail")
                .to_string()
                .contains("but ZFS reports"),
            "log={}",
            log.display()
        );
        assert!(
            missing
                .expect_err("unmounted dataset must fail")
                .to_string()
                .contains("not present in the authoritative mounted-dataset list"),
            "log={}",
            log.display()
        );
        assert!(
            unauthorized
                .expect_err("mountpoint outside exact protected path must fail")
                .to_string()
                .contains("unauthorized mountpoint"),
            "log={}",
            log.display()
        );
        assert!(
            old_daemon
                .expect_err("old daemon mountpoint naming must fail closed")
                .to_string()
                .contains("unauthorized mountpoint"),
            "log={}",
            log.display()
        );
        // SECURITY: a clone the daemon mounted for another uid, or in a root
        // every uid shares, is not this uid's clone.
        assert!(
            cross_uid
                .expect_err("another uid's clone mountpoint must fail")
                .to_string()
                .contains("unauthorized mountpoint"),
            "log={}",
            log.display()
        );
        assert!(
            shared_root
                .expect_err("a mountpoint outside the uid's own directory must fail")
                .to_string()
                .contains("unauthorized mountpoint"),
            "log={}",
            log.display()
        );
        assert!(
            symlinked
                .expect_err("symlink mountpoint must fail")
                .to_string()
                .contains("not a real directory"),
            "log={}",
            log.display()
        );
    }

    /// A local mountpoint directory must not be touched until the daemon has
    /// confirmed exact clone deletion. This prevents a transport failure or a
    /// replacement resource from turning a cleanup attempt into host-path
    /// deletion authority.
    #[test]
    fn zfs_cleanup_preserves_mountpoint_until_exact_delete_succeeds() {
        let clone = "pool/ds-ah_branch_cleanup_transport";
        let plan = zfs_branch_cleanup_plan(clone).expect("build exact clone cleanup plan");
        let executor = FailingZfsCleanupExecutor::new(false, true);
        let log = write_test_log(
            "cleanup-preserves-mountpoint-before-exact-delete",
            &format!("clone={clone}\nplan={plan:#?}\n"),
        );
        let _failure_log = FailureLog(&log);
        let error = execute_zfs_cleanup_plan(
            &executor,
            &plan,
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
            Some(("branch", "lease")),
        )
        .expect_err("failed exact deletion must stop cleanup");
        assert!(
            error.to_string().contains("simulated delete failure"),
            "cleanup should preserve its exact delete failure: {error}; log={}",
            log.display()
        );
        assert_eq!(
            executor.actions(),
            vec![
                ZfsCleanupAction::Unmount(clone.to_string()),
                ZfsCleanupAction::Delete(clone.to_string()),
            ],
            "host directory cleanup must not run before exact deletion succeeds; log={}",
            log.display(),
        );
    }

    /// Fails every action on its target with the daemon's "dataset is busy"
    /// until `busy_attempts` attempts have been made, then succeeds.
    struct BusyZfsCleanupExecutor {
        actions: Mutex<Vec<ZfsCleanupAction>>,
        busy_attempts: usize,
    }

    impl ZfsCleanupExecutor for BusyZfsCleanupExecutor {
        fn execute_zfs_cleanup_action(
            &self,
            action: &ZfsCleanupAction,
            _lifecycle: &str,
            _exact_identity: Option<(&str, &str)>,
        ) -> Result<()> {
            let mut actions = self.actions.lock().expect("cleanup actions mutex");
            actions.push(action.clone());
            if actions.len() <= self.busy_attempts {
                let (ZfsCleanupAction::Delete(target) | ZfsCleanupAction::Unmount(target)) = action;
                return Err(ah_fs_snapshots_traits::Error::snapshot_cleanup(format!(
                    "failed to delete ZFS target {target}: Daemon error: Failed to delete ZFS \
                     dataset {target}: cannot destroy '{target}': dataset is busy"
                )));
            }
            Ok(())
        }
    }

    /// A clone that is still busy when its session ends — the view's mount
    /// namespace is released asynchronously after its last process exits — is
    /// destroyed once it is released, not reported as a failed teardown.
    #[test]
    fn zfs_cleanup_waits_out_a_busy_target() {
        let clone = "pool/ds-ah_branch_cleanup_busy";
        let executor = BusyZfsCleanupExecutor {
            actions: Mutex::new(Vec::new()),
            busy_attempts: 3,
        };
        let slept = Mutex::new(Vec::new());
        let plan = vec![ZfsCleanupAction::Delete(clone.to_string())];
        execute_zfs_cleanup_plan_with_busy_retry(
            &executor,
            &plan,
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
            Some(("branch", "lease")),
            &ZFS_BUSY_RETRY_DELAYS,
            &|delay| slept.lock().expect("slept mutex").push(delay),
        )
        .expect("a target that stops being busy is destroyed");
        assert_eq!(executor.actions.lock().expect("actions").len(), 4);
        assert_eq!(
            *slept.lock().expect("slept"),
            ZFS_BUSY_RETRY_DELAYS[..3].to_vec()
        );
    }

    /// The wait is bounded: a target that stays busy fails the teardown with
    /// the daemon's own reason after the last retry, and other failures are
    /// never retried.
    #[test]
    fn zfs_cleanup_busy_retry_is_bounded_and_only_for_busy_targets() {
        let clone = "pool/ds-ah_branch_cleanup_still_busy";
        let executor = BusyZfsCleanupExecutor {
            actions: Mutex::new(Vec::new()),
            busy_attempts: usize::MAX,
        };
        let plan = vec![ZfsCleanupAction::Delete(clone.to_string())];
        let error = execute_zfs_cleanup_plan_with_busy_retry(
            &executor,
            &plan,
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
            Some(("branch", "lease")),
            &ZFS_BUSY_RETRY_DELAYS,
            &|_| {},
        )
        .expect_err("a target busy throughout fails the teardown");
        assert!(error.to_string().contains("dataset is busy"), "{error}");
        assert_eq!(
            executor.actions.lock().expect("actions").len(),
            ZFS_BUSY_RETRY_DELAYS.len() + 1
        );

        let failing = FailingZfsCleanupExecutor::new(false, true);
        execute_zfs_cleanup_plan_with_busy_retry(
            &failing,
            &plan,
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
            Some(("branch", "lease")),
            &ZFS_BUSY_RETRY_DELAYS,
            &|_| panic!("a failure other than busy is not retried"),
        )
        .expect_err("the delete fails");
        assert_eq!(failing.actions().len(), 1);
    }

    /// The busy classifier matches the texts a busy target really produces —
    /// the ZFS daemon's destroy, `umount`, `zfs unmount` and a raw `EBUSY` —
    /// and nothing else.
    #[test]
    fn zfs_cleanup_busy_classifier_matches_the_real_busy_texts_only() {
        for busy in [
            "cannot destroy 'tank/ws-ah_branch_x': dataset is busy",
            "umount: /tank/ws-ah_branch_x: target is busy.",
            "cannot unmount '/tank/ws-ah_branch_x': pool or dataset is busy",
            "failed to unmount: Device or resource busy (os error 16)",
            "EBUSY: Device or resource busy",
        ] {
            assert!(zfs_cleanup_error_is_busy(&busy), "{busy}");
        }
        for other in [
            "simulated delete failure",
            "cannot open 'tank/ws-ah_branch_x': dataset does not exist",
            "permission denied",
            "Daemon error: connection refused",
            "cannot destroy 'tank/ws': filesystem has children",
        ] {
            assert!(!zfs_cleanup_error_is_busy(&other), "{other}");
        }
    }

    /// An unmount that is busy is waited out like a destroy.
    #[test]
    fn zfs_cleanup_waits_out_a_busy_unmount() {
        let clone = "pool/ds-ah_branch_cleanup_busy_unmount";
        let executor = BusyZfsCleanupExecutor {
            actions: Mutex::new(Vec::new()),
            busy_attempts: 2,
        };
        let slept = Mutex::new(Vec::new());
        let plan = vec![ZfsCleanupAction::Unmount(clone.to_string())];
        execute_zfs_cleanup_plan_with_busy_retry(
            &executor,
            &plan,
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
            Some(("branch", "lease")),
            &ZFS_BUSY_RETRY_DELAYS,
            &|delay| slept.lock().expect("slept mutex").push(delay),
        )
        .expect("an unmount that stops being busy succeeds");
        assert_eq!(executor.actions.lock().expect("actions").len(), 3);
        assert_eq!(
            *slept.lock().expect("slept"),
            ZFS_BUSY_RETRY_DELAYS[..2].to_vec()
        );
    }

    /// A busy snapshot is never waited out — a user hold reports "dataset is
    /// busy" too, and waiting does not release it — even in a teardown that
    /// waits out its datasets.
    #[test]
    fn zfs_cleanup_never_waits_out_a_busy_snapshot() {
        let executor = BusyZfsCleanupExecutor {
            actions: Mutex::new(Vec::new()),
            busy_attempts: usize::MAX,
        };
        let plan = vec![ZfsCleanupAction::Delete(
            "pool/ds@ah_snapshot_held".to_string(),
        )];
        execute_zfs_cleanup_plan_with_busy_retry(
            &executor,
            &plan,
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
            Some(("branch", "lease")),
            &ZFS_BUSY_RETRY_DELAYS,
            &|_| panic!("a busy snapshot is not waited out"),
        )
        .expect_err("the held snapshot is reported at once");
        assert_eq!(executor.actions.lock().expect("actions").len(), 1);
    }

    /// Every cleanup but the post-session one — rollbacks, `PartialZfsCleanup`
    /// on drop, snapshot deletion, reaper sweeps — goes through
    /// `execute_zfs_cleanup_plan`, which reports a busy dataset at once rather
    /// than blocking for seconds per target.
    #[test]
    fn zfs_cleanup_outside_a_post_session_teardown_does_not_wait() {
        let executor = BusyZfsCleanupExecutor {
            actions: Mutex::new(Vec::new()),
            busy_attempts: usize::MAX,
        };
        let plan = vec![ZfsCleanupAction::Delete(
            "pool/ds-ah_branch_busy".to_string(),
        )];
        let started = Instant::now();
        execute_zfs_cleanup_plan(
            &executor,
            &plan,
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
            Some(("branch", "lease")),
        )
        .expect_err("busy");
        assert_eq!(executor.actions.lock().expect("actions").len(), 1);
        assert!(
            started.elapsed() < ZFS_BUSY_RETRY_DELAYS[0],
            "{:?}",
            started.elapsed()
        );
        assert!(
            !ZfsProvider::new().wait_out_busy_teardown
                && ZfsProvider::new().waiting_out_busy_teardown().wait_out_busy_teardown,
            "a provider waits out a busy teardown only when asked to"
        );
    }

    #[test]
    fn zfs_legacy_cleanup_only_accepts_daemon_reported_absence() {
        let daemon_absent = DaemonError::DaemonError(
            "cannot open 'pool/missing': dataset does not exist".to_string(),
        );
        let denied = DaemonError::DaemonError("permission denied".to_string());
        let transport_errors = [
            DaemonError::ConnectionError(
                "Failed to connect to daemon socket /tmp/missing.sock: No such file or directory"
                    .to_string(),
            ),
            DaemonError::CommunicationError(
                "Failed to read daemon response: No such file or directory".to_string(),
            ),
            DaemonError::ProtocolError("invalid response: dataset does not exist".to_string()),
        ];
        let exact_identity = Some(("branch-id", "lease-id"));
        let daemon_absent_legacy = zfs_cleanup_error_is_idempotent_absence(&daemon_absent, None);
        let daemon_absent_exact =
            zfs_cleanup_error_is_idempotent_absence(&daemon_absent, exact_identity);
        let denied_result = zfs_cleanup_error_is_idempotent_absence(&denied, None);
        let transport_results = transport_errors
            .iter()
            .map(|error| {
                (
                    zfs_cleanup_error_is_idempotent_absence(error, None),
                    zfs_cleanup_error_is_idempotent_absence(error, exact_identity),
                )
            })
            .collect::<Vec<_>>();
        let log = write_test_log(
            "legacy-cleanup-daemon-reported-absence",
            &format!(
                "daemon_absent={daemon_absent:#?}\n\
                 daemon_absent_legacy={daemon_absent_legacy}\n\
                 daemon_absent_exact={daemon_absent_exact}\n\
                 denied={denied:#?} => {denied_result}\n\
                 transport_errors={transport_errors:#?}\n\
                 transport_results_legacy_exact={transport_results:#?}\n"
            ),
        );
        let _failure_log = FailureLog(&log);

        assert!(daemon_absent_legacy, "log={}", log.display());
        assert!(
            !daemon_absent_exact,
            "exact-identity cleanup must not convert daemon-reported absence into success; log={}",
            log.display()
        );
        assert!(!denied_result, "log={}", log.display());
        assert!(
            transport_results.iter().all(|(legacy, exact)| !legacy && !exact),
            "transport and protocol failures must never become cleanup success; log={}",
            log.display()
        );
    }

    /// Verifies cleanup reports failures and never advances past a failed
    /// authoritative deletion into local directory removal.
    #[test]
    fn zfs_cleanup_plan_reports_failures_before_local_directory_removal() {
        let log = write_test_log(
            "cleanup-plan-reports-failures",
            "verifies failed cleanup actions are surfaced after the full plan is attempted\n",
        );
        let _failure_log = FailureLog(&log);
        let clone = "pool/work-ah_clone_cleanup_failure";
        let plan = zfs_branch_cleanup_plan(clone).expect("AH-owned clone is cleanable");
        let executor = FailingZfsCleanupExecutor::new(true, true);

        let error =
            execute_zfs_cleanup_plan(&executor, &plan, ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE, None)
                .expect_err("failed unmount/delete actions must make cleanup fail");

        assert_eq!(
            executor.actions(),
            vec![
                ZfsCleanupAction::Unmount(clone.to_string()),
                ZfsCleanupAction::Delete(clone.to_string()),
            ]
        );
        let message = error.to_string();
        assert!(
            message.contains("simulated unmount failure"),
            "cleanup error should include unmount failure: {message}"
        );
        assert!(
            message.contains("simulated delete failure"),
            "cleanup error should include delete failure: {message}"
        );
    }

    #[test]
    fn zfs_cow_cleanup_stops_before_origin_after_clone_delete_failure() {
        let log = write_test_log(
            "cow-clone-failure-preserves-origin",
            "failed exact clone deletion must suppress the origin delete action\n",
        );
        let _failure_log = FailureLog(&log);
        let clone = "pool/work-ah_clone_failure";
        let snapshot = "pool/work@origin";
        let plan = zfs_cow_cleanup_plan(snapshot, clone).expect("valid closure plan");
        let executor = FailingZfsCleanupExecutor::new(false, true);

        execute_zfs_cleanup_plan(&executor, &plan, ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE, None)
            .expect_err("clone deletion failure must fail cleanup");

        assert_eq!(
            executor.actions(),
            vec![
                ZfsCleanupAction::Unmount(clone.to_string()),
                ZfsCleanupAction::Delete(clone.to_string()),
            ],
            "origin delete must not be attempted; log={}",
            log.display()
        );
    }

    /// Verifies that a failed CoW preparation after snapshot creation rolls
    /// back the snapshot even though no cleanup token was returned.
    #[test]
    fn partial_zfs_cleanup_rolls_back_snapshot_without_token() {
        let recorder = RecordingZfsCleanupExecutor::default();
        let snapshot = "pool/work@ah_snapshot_partial";

        {
            let mut partial = PartialZfsCleanup::new(&recorder);
            partial.track_snapshot(snapshot);
        }

        let actions = recorder.actions();
        write_test_log(
            "partial-snapshot-rollback",
            &format!("actions={actions:#?}\n"),
        );
        assert_eq!(
            actions,
            vec![ZfsCleanupAction::Delete(snapshot.to_string())]
        );
    }

    /// Verifies rollback ordering for a failed CoW preparation after the clone
    /// name has been reserved: unmount/remove/delete clone, then delete snapshot.
    #[test]
    fn partial_zfs_cleanup_deletes_clone_before_snapshot_without_token() {
        let recorder = RecordingZfsCleanupExecutor::default();
        let snapshot = "pool/work@ah_snapshot_partial";
        let clone = "pool/work-ah_clone_partial";

        {
            let mut partial = PartialZfsCleanup::new(&recorder);
            partial.track_snapshot(snapshot);
            partial.track_clone(clone);
        }

        let actions = recorder.actions();
        write_test_log("partial-cow-rollback", &format!("actions={actions:#?}\n"));
        assert_eq!(
            actions,
            zfs_cow_cleanup_plan(snapshot, clone).expect("AH-owned CoW resources are cleanable")
        );
        assert_eq!(
            actions.last(),
            Some(&ZfsCleanupAction::Delete(snapshot.to_string())),
            "snapshot must be destroyed after its clone"
        );
    }

    /// Verifies that successfully prepared workspaces transfer cleanup
    /// responsibility to the returned token instead of rolling back immediately.
    #[test]
    fn partial_zfs_cleanup_disarms_after_success() {
        let recorder = RecordingZfsCleanupExecutor::default();

        {
            let mut partial = PartialZfsCleanup::new(&recorder);
            partial.track_snapshot("pool/work@ah_snapshot_success");
            partial.track_clone("pool/work-ah_clone_success");
            partial.disarm();
        }

        let actions = recorder.actions();
        write_test_log("partial-disarm", &format!("actions={actions:#?}\n"));
        assert!(
            actions.is_empty(),
            "disarmed cleanup must not execute actions"
        );
    }

    /// Verifies that branch rollback deletes only the transient branch clone
    /// and never the source snapshot that the caller asked to branch from.
    #[test]
    fn partial_zfs_branch_cleanup_preserves_source_snapshot() {
        let recorder = RecordingZfsCleanupExecutor::default();
        let source_snapshot = "pool/work@source_snapshot";
        let branch_clone = "pool/work-ah_branch_partial";

        {
            let mut partial = PartialZfsCleanup::new(&recorder);
            partial.track_clone(branch_clone);
        }

        let actions = recorder.actions();
        write_test_log(
            "partial-branch-rollback",
            &format!("source_snapshot={source_snapshot}\nactions={actions:#?}\n"),
        );
        assert_eq!(
            actions,
            zfs_branch_cleanup_plan(branch_clone).expect("AH-owned branch clone is cleanable")
        );
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, ZfsCleanupAction::Delete(target) if target == source_snapshot)),
            "branch rollback must not delete the source snapshot"
        );
    }

    /// Cleanup plans are authorized by their internally-generated lifecycle
    /// token, not a clone name spelling. The daemon allowlist remains the
    /// command boundary for the target itself.
    #[test]
    fn zfs_branch_cleanup_does_not_infer_lifecycle_from_clone_name() {
        let _log_path = write_test_log(
            "branch-cleanup-no-name-lifecycle",
            "verifies branch cleanup token lifecycle, not clone spelling, selects teardown\n",
        );
        let clone = "pool/important_dataset";
        let actions = zfs_branch_cleanup_plan(clone).expect("lifecycle token plans clone cleanup");
        assert_eq!(
            actions,
            vec![
                ZfsCleanupAction::Unmount(clone.to_string()),
                ZfsCleanupAction::Delete(clone.to_string()),
            ],
            "clone spelling must not be used as lifecycle authority"
        );
    }

    /// CoW closure membership is carried by the `zfs:cow:` token emitted at
    /// allocation, not inferred from either member's name.
    #[test]
    fn zfs_cow_cleanup_does_not_infer_lifecycle_from_member_names() {
        let _log_path = write_test_log(
            "cow-cleanup-no-name-lifecycle",
            "verifies CoW lifecycle token retains clone-before-origin ordering\n",
        );
        let actions = zfs_cow_cleanup_plan("pool/work@manual_backup", "pool/important_dataset")
            .expect("lifecycle token plans ephemeral closure");
        assert_eq!(
            actions.last(),
            Some(&ZfsCleanupAction::Delete(
                "pool/work@manual_backup".to_string()
            ))
        );
        assert!(
            matches!(actions.first(), Some(ZfsCleanupAction::Unmount(target)) if target == "pool/important_dataset")
        );
    }

    #[test]
    fn zfs_cow_v2_cleanup_token_preserves_colons_in_exact_names() {
        let snapshot = "pool:zone/work@snap:1";
        let clone = "pool:zone/work-ah:branch";
        let token = format!("zfs:cow-v2:{}:{snapshot}{clone}", snapshot.len());
        let log = write_test_log(
            "cow-v2-colon-boundaries",
            &format!("token={token}\nsnapshot={snapshot}\nclone={clone}\n"),
        );
        let _failure_log = FailureLog(&log);

        assert_eq!(
            zfs_cleanup_targets(&token).expect("parse v2 cleanup token"),
            vec![clone.to_string(), snapshot.to_string()],
            "log={}",
            log.display()
        );
    }

    /// Retained snapshot cleanup receives lifecycle from `SnapshotRef` metadata
    /// rather than classifying a raw snapshot ID by its name.
    #[test]
    fn zfs_retained_snapshot_cleanup_plan_does_not_classify_names() {
        let _log_path = write_test_log(
            "retained-snapshot-cleanup-no-name-lifecycle",
            "verifies retained snapshot plans accept opaque identifiers supplied by SnapshotRef metadata\n",
        );
        let snapshot = "pool/work@manual-label";
        let actions =
            zfs_snapshot_cleanup_plan(snapshot).expect("retained snapshot identifier is nonempty");

        assert_eq!(
            actions,
            vec![ZfsCleanupAction::Delete(snapshot.to_string())]
        );
    }

    /// Empty lifecycle tokens are rejected before an action can be planned.
    #[test]
    fn zfs_retained_snapshot_cleanup_rejects_empty_identifier() {
        let _log_path = write_test_log(
            "retained-snapshot-cleanup-empty-identifier",
            "verifies empty retained SnapshotRef identifiers are rejected\n",
        );
        let result = zfs_snapshot_cleanup_plan("");

        assert!(
            result.is_err(),
            "empty retained identifier must not produce a delete action"
        );
    }

    /// Verifies that generated unique IDs are distinct and contain process ID.
    #[test]
    fn test_generate_unique_id() {
        let id1 = ah_fs_snapshots_traits::generate_unique_id();
        let id2 = ah_fs_snapshots_traits::generate_unique_id();

        // IDs should be different
        assert_ne!(id1, id2);

        // Should contain process ID
        let pid = std::process::id().to_string();
        assert!(id1.contains(&pid));
    }

    // =========================================================================
    // Tests for parse_zfs_mounts_from_output()
    // =========================================================================

    /// Verifies parsing of a single ZFS mount line.
    #[test]
    fn test_parse_zfs_mounts_single_entry() {
        let output = "tank/data on /mnt/data type zfs (rw,xattr,noacl)";
        let mounts = super::parse_zfs_mounts_from_output(output);

        assert_eq!(mounts.len(), 1);
        assert_eq!(mounts.get("tank/data"), Some(&"/mnt/data".to_string()));
    }

    /// Verifies parsing of multiple ZFS mounts.
    #[test]
    fn test_parse_zfs_mounts_multiple_entries() {
        let output = "\
tank/data on /mnt/data type zfs (rw,xattr,noacl)
tank/home on /home type zfs (rw,xattr,noacl)
rpool/ROOT/ubuntu on / type zfs (rw,relatime,xattr,posixacl)";

        let mounts = super::parse_zfs_mounts_from_output(output);

        assert_eq!(mounts.len(), 3);
        assert_eq!(mounts.get("tank/data"), Some(&"/mnt/data".to_string()));
        assert_eq!(mounts.get("tank/home"), Some(&"/home".to_string()));
        assert_eq!(mounts.get("rpool/ROOT/ubuntu"), Some(&"/".to_string()));
    }

    /// Verifies that non-ZFS mount lines are ignored.
    #[test]
    fn test_parse_zfs_mounts_ignores_non_zfs() {
        let output = "\
/dev/sda1 on /boot type ext4 (rw,relatime)
tank/data on /mnt/data type zfs (rw,xattr,noacl)
tmpfs on /tmp type tmpfs (rw,nosuid,nodev)
/dev/sdb1 on /mnt/backup type xfs (rw,relatime)";

        let mounts = super::parse_zfs_mounts_from_output(output);

        // Only the ZFS mount should be included
        assert_eq!(mounts.len(), 1);
        assert_eq!(mounts.get("tank/data"), Some(&"/mnt/data".to_string()));
    }

    /// Verifies handling of empty input.
    #[test]
    fn test_parse_zfs_mounts_empty_input() {
        let output = "";
        let mounts = super::parse_zfs_mounts_from_output(output);

        assert!(mounts.is_empty());
    }

    /// Verifies handling of input with only whitespace.
    #[test]
    fn test_parse_zfs_mounts_whitespace_only() {
        let output = "   \n\t\n   ";
        let mounts = super::parse_zfs_mounts_from_output(output);

        assert!(mounts.is_empty());
    }

    /// Verifies handling of malformed mount lines.
    #[test]
    fn test_parse_zfs_mounts_malformed_lines() {
        let output = "\
this is not a valid mount line
tank/data on /mnt/data type zfs (rw,xattr,noacl)
incomplete mount line
on /somewhere type
/dev/sda1 type ext4";

        let mounts = super::parse_zfs_mounts_from_output(output);

        // Only the valid ZFS line should be parsed
        assert_eq!(mounts.len(), 1);
        assert_eq!(mounts.get("tank/data"), Some(&"/mnt/data".to_string()));
    }

    /// Verifies handling of ZFS pools with nested datasets.
    #[test]
    fn test_parse_zfs_mounts_nested_datasets() {
        let output = "\
rpool on /rpool type zfs (rw,relatime)
rpool/data on /rpool/data type zfs (rw,relatime)
rpool/data/subdir on /rpool/data/subdir type zfs (rw,relatime)
rpool/data/subdir/deep on /custom/mount type zfs (rw,relatime)";

        let mounts = super::parse_zfs_mounts_from_output(output);

        assert_eq!(mounts.len(), 4);
        assert_eq!(mounts.get("rpool"), Some(&"/rpool".to_string()));
        assert_eq!(mounts.get("rpool/data"), Some(&"/rpool/data".to_string()));
        assert_eq!(
            mounts.get("rpool/data/subdir"),
            Some(&"/rpool/data/subdir".to_string())
        );
        // Legacy mountpoint - different from dataset path
        assert_eq!(
            mounts.get("rpool/data/subdir/deep"),
            Some(&"/custom/mount".to_string())
        );
    }

    /// Verifies that mount options don't affect parsing.
    #[test]
    fn test_parse_zfs_mounts_various_options() {
        let output = "\
tank/simple on /simple type zfs (rw)
tank/full on /full type zfs (rw,relatime,xattr,posixacl,atime,compression=lz4)
tank/ro on /readonly type zfs (ro,noexec,nosuid)";

        let mounts = super::parse_zfs_mounts_from_output(output);

        assert_eq!(mounts.len(), 3);
        assert_eq!(mounts.get("tank/simple"), Some(&"/simple".to_string()));
        assert_eq!(mounts.get("tank/full"), Some(&"/full".to_string()));
        assert_eq!(mounts.get("tank/ro"), Some(&"/readonly".to_string()));
    }

    /// Verifies handling of mountpoints with special characters.
    /// Note: Real mount output doesn't have spaces in paths as-is, but we test robustness.
    #[test]
    fn test_parse_zfs_mounts_special_mountpoint_chars() {
        // Mountpoints with dashes and underscores work fine
        let output = "tank/user-data on /mnt/user-data_backup type zfs (rw)";
        let mounts = super::parse_zfs_mounts_from_output(output);

        assert_eq!(mounts.len(), 1);
        assert_eq!(
            mounts.get("tank/user-data"),
            Some(&"/mnt/user-data_backup".to_string())
        );
    }

    /// Verifies that input with no ZFS mounts returns empty map.
    #[test]
    fn test_parse_zfs_mounts_no_zfs_in_system() {
        let output = "\
/dev/nvme0n1p1 on /boot/efi type vfat (rw,relatime,fmask=0077,dmask=0077)
/dev/nvme0n1p2 on / type ext4 (rw,relatime,errors=remount-ro)
tmpfs on /run type tmpfs (rw,nosuid,nodev,mode=755)
/dev/sda1 on /mnt/data type ext4 (rw,relatime)";

        let mounts = super::parse_zfs_mounts_from_output(output);

        assert!(mounts.is_empty());
    }

    #[test]
    fn listed_snapshot_without_client_lifecycle_reaches_authoritative_cleanup() {
        let log = write_test_log(
            "listed-snapshot-without-client-lifecycle",
            "missing client metadata must not preempt the daemon local-property check\n",
        );
        let mut snap = SnapshotRef {
            id: "pool/work@listed".to_string(),
            label: Some("listed".to_string()),
            provider: SnapshotProviderKind::Zfs,
            meta: HashMap::new(),
        };
        validate_zfs_snapshot_client_lifecycle(&snap).unwrap_or_else(|error| {
            panic!(
                "missing metadata must reach authoritative cleanup: {error}; log={}",
                log.display()
            )
        });

        snap.meta.insert(
            "zfs_lifecycle".to_string(),
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.to_string(),
        );
        assert!(
            validate_zfs_snapshot_client_lifecycle(&snap).is_err(),
            "explicit conflicting metadata must add protection; log={}",
            log.display()
        );
    }

    /// Cost-logging tests: every substrate operation must report `duration_ms` at
    /// `debug`, on the failure path as much as the success path, and the space
    /// figures must carry the bytes they claim to.
    ///
    /// The capture harness is a minimal `tracing::Subscriber` rather than a text
    /// formatter so the assertions can name the level and the fields directly
    /// instead of pattern-matching rendered output.
    #[cfg(test)]
    mod cost_logging_tests {
        use super::*;
        use std::collections::BTreeMap;
        use std::sync::{Arc, Mutex};
        use tracing::field::{Field, Visit};
        use tracing::level_filters::LevelFilter;
        use tracing::span::{Attributes, Id, Record};
        use tracing::{Event, Level, Metadata, Subscriber};

        #[derive(Clone, Debug)]
        struct CapturedEvent {
            level: Level,
            message: String,
            fields: BTreeMap<String, String>,
        }

        impl CapturedEvent {
            fn field(&self, name: &str) -> Option<&str> {
                self.fields.get(name).map(String::as_str)
            }

            fn require(&self, name: &str) -> &str {
                self.field(name)
                    .unwrap_or_else(|| panic!("event {:?} is missing field {name}", self))
            }

            fn duration_ms(&self) -> u64 {
                self.require("duration_ms").parse().unwrap_or_else(|error| {
                    panic!("duration_ms is not a number: {error}; {self:?}")
                })
            }
        }

        #[derive(Default)]
        struct FieldVisitor(BTreeMap<String, String>);

        impl Visit for FieldVisitor {
            fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                self.0.insert(field.name().to_string(), format!("{value:?}"));
            }

            fn record_str(&mut self, field: &Field, value: &str) {
                self.0.insert(field.name().to_string(), value.to_string());
            }

            fn record_u64(&mut self, field: &Field, value: u64) {
                self.0.insert(field.name().to_string(), value.to_string());
            }
        }

        struct CapturingSubscriber {
            max_level: Level,
            events: Arc<Mutex<Vec<CapturedEvent>>>,
        }

        impl Subscriber for CapturingSubscriber {
            fn enabled(&self, metadata: &Metadata<'_>) -> bool {
                *metadata.level() <= self.max_level
            }

            fn max_level_hint(&self) -> Option<LevelFilter> {
                Some(LevelFilter::from_level(self.max_level))
            }

            fn new_span(&self, _span: &Attributes<'_>) -> Id {
                Id::from_u64(1)
            }

            fn record(&self, _span: &Id, _values: &Record<'_>) {}

            fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

            fn event(&self, event: &Event<'_>) {
                if !self.enabled(event.metadata()) {
                    return;
                }
                let mut visitor = FieldVisitor::default();
                event.record(&mut visitor);
                let mut fields = visitor.0;
                let message = fields.remove("message").unwrap_or_default();
                self.events.lock().expect("captured events mutex").push(CapturedEvent {
                    level: *event.metadata().level(),
                    message,
                    fields,
                });
            }

            fn enter(&self, _span: &Id) {}

            fn exit(&self, _span: &Id) {}
        }

        /// Run `body` with a capturing subscriber installed on this thread and
        /// return everything it recorded.
        fn capture_at<T>(max_level: Level, body: impl FnOnce() -> T) -> (T, Vec<CapturedEvent>) {
            let events = Arc::new(Mutex::new(Vec::new()));
            let subscriber = CapturingSubscriber {
                max_level,
                events: Arc::clone(&events),
            };
            let value = tracing::subscriber::with_default(subscriber, body);
            let captured = events.lock().expect("captured events mutex").clone();
            (value, captured)
        }

        fn capture_debug<T>(body: impl FnOnce() -> T) -> (T, Vec<CapturedEvent>) {
            capture_at(Level::DEBUG, body)
        }

        fn operations<'a>(events: &'a [CapturedEvent], operation: &str) -> Vec<&'a CapturedEvent> {
            events
                .iter()
                .filter(|event| event.field("operation") == Some(operation))
                .collect()
        }

        fn cow_plan() -> Vec<ZfsCleanupAction> {
            zfs_cow_cleanup_plan(
                "ah_cost_pool/dataset@ah_snapshot_cost",
                "ah_cost_pool/dataset-ah_branch_cost",
            )
            .expect("cow cleanup plan")
        }

        #[test]
        #[serial_test::serial(zfs_cost_logging)]
        fn successful_teardown_actions_each_report_duration_at_debug() {
            let executor = RecordingZfsCleanupExecutor::default();
            let plan = cow_plan();
            let (result, events) = capture_debug(|| {
                execute_zfs_cleanup_plan(&executor, &plan, ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE, None)
            });
            let log = write_test_log(
                "cost-logging-success",
                &format!("result={result:?}\nevents={events:#?}\n"),
            );
            let _failure_log = FailureLog(&log);

            assert!(
                result.is_ok(),
                "teardown must still succeed; log={}",
                log.display()
            );
            assert_eq!(
                executor.actions(),
                plan,
                "timing must not change which actions run; log={}",
                log.display()
            );

            let unmounts = operations(&events, "zfs_unmount");
            let deletes = operations(&events, "zfs_delete");
            assert_eq!(
                unmounts.len(),
                1,
                "one unmount must be timed; log={}",
                log.display()
            );
            assert_eq!(
                deletes.len(),
                2,
                "clone and origin snapshot deletes must both be timed; log={}",
                log.display()
            );

            for event in unmounts.iter().chain(deletes.iter()) {
                assert_eq!(
                    event.level,
                    Level::DEBUG,
                    "cost lines are debug-level diagnostics; log={}",
                    log.display()
                );
                assert_eq!(
                    event.field("component"),
                    Some("ah-fs-snapshots"),
                    "log={}",
                    log.display()
                );
                assert_eq!(event.field("outcome"), Some("ok"), "log={}", log.display());
                assert_eq!(
                    event.message,
                    "ZFS substrate operation completed",
                    "log={}",
                    log.display()
                );
                // Presence and plausibility: a fake executor returns immediately, so
                // the only defensible upper bound is "not absurd".
                assert!(
                    event.duration_ms() < 60_000,
                    "duration_ms must be a plausible millisecond count; log={}",
                    log.display()
                );
                assert!(
                    event.require("operations_total").parse::<u64>().expect("total") >= 1,
                    "per-run operation total must accompany each line; log={}",
                    log.display()
                );
                event.require("duration_ms_total");
            }
            assert_eq!(
                unmounts[0].field("target"),
                Some("ah_cost_pool/dataset-ah_branch_cost"),
                "log={}",
                log.display()
            );
            assert_eq!(
                deletes[1].field("target"),
                Some("ah_cost_pool/dataset@ah_snapshot_cost"),
                "the origin snapshot delete must be attributed to the snapshot; log={}",
                log.display()
            );
        }

        #[test]
        #[serial_test::serial(zfs_cost_logging)]
        fn failing_teardown_actions_still_report_duration() {
            let plan = cow_plan();

            let unmount_failure = FailingZfsCleanupExecutor::new(true, false);
            let (unmount_result, unmount_events) = capture_debug(|| {
                execute_zfs_cleanup_plan(
                    &unmount_failure,
                    &plan,
                    ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
                    None,
                )
            });

            let delete_failure = FailingZfsCleanupExecutor::new(false, true);
            let (delete_result, delete_events) = capture_debug(|| {
                execute_zfs_cleanup_plan(
                    &delete_failure,
                    &plan,
                    ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
                    None,
                )
            });

            let log = write_test_log(
                "cost-logging-failure",
                &format!(
                    "unmount_result={unmount_result:?}\nunmount_events={unmount_events:#?}\n\
                 delete_result={delete_result:?}\ndelete_events={delete_events:#?}\n"
                ),
            );
            let _failure_log = FailureLog(&log);

            assert!(
                unmount_result.is_err() && delete_result.is_err(),
                "logging must not rescue a failing teardown; log={}",
                log.display()
            );

            let failed_unmount = operations(&unmount_events, "zfs_unmount");
            assert_eq!(
                failed_unmount.len(),
                1,
                "the failing unmount must still be reported; log={}",
                log.display()
            );
            assert_eq!(
                failed_unmount[0].level,
                Level::DEBUG,
                "log={}",
                log.display()
            );
            assert_eq!(
                failed_unmount[0].field("outcome"),
                Some("error"),
                "log={}",
                log.display()
            );
            assert!(
                failed_unmount[0].duration_ms() < 60_000,
                "a slow failure is exactly what a reader hunts, so it must carry duration_ms; log={}",
                log.display()
            );
            assert!(
                failed_unmount[0].require("error").contains("simulated unmount failure"),
                "log={}",
                log.display()
            );
            assert_eq!(
                failed_unmount[0].message,
                "ZFS substrate operation failed",
                "log={}",
                log.display()
            );

            let failed_delete = operations(&delete_events, "zfs_delete");
            assert!(
                !failed_delete.is_empty(),
                "the failing delete must still be reported; log={}",
                log.display()
            );
            assert_eq!(
                failed_delete[0].field("outcome"),
                Some("error"),
                "log={}",
                log.display()
            );
            assert!(
                failed_delete[0].duration_ms() < 60_000,
                "log={}",
                log.display()
            );
            assert!(
                failed_delete[0].require("error").contains("simulated delete failure"),
                "log={}",
                log.display()
            );
        }

        #[test]
        #[serial_test::serial(zfs_cost_logging)]
        fn cost_lines_do_not_appear_at_info() {
            let executor = RecordingZfsCleanupExecutor::default();
            let plan = cow_plan();
            let (result, events) = capture_at(Level::INFO, || {
                let planned = execute_zfs_cleanup_plan(
                    &executor,
                    &plan,
                    ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
                    None,
                );
                // The space figures share the same level budget, and their extra
                // `zfs list` must not be paid for at info either.
                log_zfs_space_before_destroy(
                    &DaemonClient::for_fake_daemon("/nonexistent/ah-cost-logging.sock"),
                    "ah_cost_pool/dataset@ah_snapshot_cost",
                );
                planned
            });
            let log = write_test_log(
                "cost-logging-not-info",
                &format!("result={result:?}\nevents={events:#?}\n"),
            );
            let _failure_log = FailureLog(&log);

            assert!(result.is_ok(), "log={}", log.display());
            assert!(
                events.is_empty(),
                "per-operation cost diagnostics must stay at debug; log={}",
                log.display()
            );
        }

        #[derive(Default)]
        struct SpaceProbeRecordingExecutor {
            probed: Mutex<Vec<String>>,
        }

        impl ZfsCleanupExecutor for SpaceProbeRecordingExecutor {
            fn execute_zfs_cleanup_action(
                &self,
                _action: &ZfsCleanupAction,
                _lifecycle: &str,
                _exact_identity: Option<(&str, &str)>,
            ) -> Result<()> {
                Ok(())
            }

            fn log_space_before_destroy(&self, target: &str) {
                self.probed.lock().expect("probed targets mutex").push(target.to_string());
            }
        }

        #[test]
        #[serial_test::serial(zfs_cost_logging)]
        fn space_is_measured_for_every_destroyed_target_and_nothing_else() {
            let executor = SpaceProbeRecordingExecutor::default();
            let plan = cow_plan();
            let result =
                execute_zfs_cleanup_plan(&executor, &plan, ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE, None);
            let probed = executor.probed.lock().expect("probed targets mutex").clone();
            let log = write_test_log(
                "cost-logging-space-wiring",
                &format!("result={result:?}\nprobed={probed:#?}\n"),
            );
            let _failure_log = FailureLog(&log);

            assert!(result.is_ok(), "log={}", log.display());
            assert_eq!(
                probed,
                vec![
                    "ah_cost_pool/dataset-ah_branch_cost".to_string(),
                    "ah_cost_pool/dataset@ah_snapshot_cost".to_string(),
                ],
                "space must be measured once per destroyed target, before the destroy, \
             and never for an unmount; log={}",
                log.display()
            );
        }

        #[test]
        #[serial_test::serial(zfs_cost_logging)]
        fn space_measurements_report_bytes_and_running_totals() {
            let ((), events) = capture_debug(|| {
                emit_zfs_space(
                    "ah_cost_pool/dataset@ah_snapshot_cost",
                    "before_destroy",
                    Some((38_912, 302_055_424)),
                );
                emit_zfs_space(
                    "ah_cost_pool/dataset-ah_branch_cost",
                    "before_destroy",
                    Some((1_024, 4_096)),
                );
                emit_zfs_space("ah_cost_pool/dataset@absent", "usage_query", None);
            });
            let log = write_test_log(
                "cost-logging-space-values",
                &format!("events={events:#?}\n"),
            );
            let _failure_log = FailureLog(&log);

            let space = operations(&events, "zfs_space");
            assert_eq!(space.len(), 3, "log={}", log.display());
            for event in &space {
                assert_eq!(event.level, Level::DEBUG, "log={}", log.display());
                assert_eq!(
                    event.field("component"),
                    Some("ah-fs-snapshots"),
                    "log={}",
                    log.display()
                );
            }

            assert_eq!(
                space[0].field("used_bytes"),
                Some("38912"),
                "the unique bytes a destroy would release must be reported; log={}",
                log.display()
            );
            assert_eq!(
                space[0].field("referenced_bytes"),
                Some("302055424"),
                "log={}",
                log.display()
            );
            assert_eq!(
                space[0].field("phase"),
                Some("before_destroy"),
                "log={}",
                log.display()
            );

            let first_total: u64 = space[0].require("used_bytes_total").parse().expect("total");
            let second_total: u64 = space[1].require("used_bytes_total").parse().expect("total");
            let first_count: u64 = space[0].require("measurements_total").parse().expect("count");
            let second_count: u64 = space[1].require("measurements_total").parse().expect("count");
            assert_eq!(
                second_total - first_total,
                1_024,
                "the per-run byte total must accumulate, so the last line answers \
             'how many bytes in total'; log={}",
                log.display()
            );
            assert_eq!(
                second_count - first_count,
                1,
                "the per-run measurement count must accumulate; log={}",
                log.display()
            );

            assert_eq!(
                space[2].message,
                "ZFS resource space could not be measured",
                "log={}",
                log.display()
            );
            assert_eq!(
                space[0].message,
                "ZFS resource space measured",
                "log={}",
                log.display()
            );
            assert_eq!(
                space[2].field("space"),
                Some("unavailable"),
                "an unmeasurable target must say so rather than report a wrong figure; log={}",
                log.display()
            );
            assert_eq!(
                space[2].field("used_bytes"),
                None,
                "no byte figure may be invented when the substrate did not answer; log={}",
                log.display()
            );
        }

        #[test]
        #[serial_test::serial(zfs_cost_logging)]
        fn the_extra_space_query_is_paid_for_only_when_debug_is_listening() {
            // The measurement costs one `zfs list` per destroyed target, which a
            // teardown of a hundred snapshots would feel. The gate is what makes
            // that acceptable, so it is asserted directly rather than inferred
            // from the absence of a log line.
            let (at_debug, _) = capture_debug(zfs_space_logging_enabled);
            let (at_info, _) = capture_at(Level::INFO, zfs_space_logging_enabled);
            assert!(
                at_debug,
                "a debug subscriber must get the space figures it asked for"
            );
            assert!(
                !at_info,
                "no debug subscriber means no extra zfs invocation at all"
            );
        }

        #[test]
        fn zfs_space_fields_parse_the_substrate_output_shape() {
            assert_eq!(
                parse_zfs_space_fields("38912\t302055424\n"),
                Some((38_912, 302_055_424))
            );
            assert_eq!(parse_zfs_space_fields(""), None);
            assert_eq!(parse_zfs_space_fields("38912\n"), None);
            assert_eq!(parse_zfs_space_fields("-\t-\n"), None);
        }

        #[test]
        #[serial_test::serial(zfs_cost_logging)]
        fn space_query_never_fails_for_an_unknown_target() {
            // Diagnostics must not be able to change a teardown's outcome, so the
            // query has no error path of its own: an absent dataset, an absent
            // `zfs`, and an absent daemon all mean "no figure".
            let client = DaemonClient::for_fake_daemon("/nonexistent/ah-cost-logging.sock");
            let (measured, _events) =
                capture_debug(|| query_zfs_space(&client, "ah_cost_pool_absent/dataset_absent"));
            assert_eq!(measured, None);
        }

        /// A provider pointed at a daemon socket that does not exist. Every
        /// substrate call fails at the transport, which is exactly the shape needed
        /// to prove the *failure* path of each real call site reports its cost —
        /// without a pool, a daemon, or root.
        fn unreachable_provider() -> ZfsProvider {
            ZfsProvider {
                daemon_client: DaemonClient::for_fake_daemon(
                    "/nonexistent/ah-cost-logging-provider.sock",
                ),
                wait_out_busy_teardown: false,
            }
        }

        fn cost_test_identity(branch: &str, lease: &str, lifecycle: &str) -> ZfsResourceIdentity {
            ZfsResourceIdentity {
                owner: b"ah-cost-logging".to_vec(),
                branch: branch.as_bytes().to_vec(),
                lease_id: lease.as_bytes().to_vec(),
                lease_expires_epoch: 4_000_000_000,
                lifecycle: lifecycle.as_bytes().to_vec(),
            }
        }

        #[test]
        #[serial_test::serial(zfs_cost_logging)]
        fn every_substrate_call_site_reports_its_cost_even_when_it_fails() {
            let provider = unreachable_provider();
            let workspace_root = tempfile::tempdir().expect("create workspace tempdir");
            let workspace = PreparedWorkspace {
                exec_path: workspace_root.path().to_path_buf(),
                working_copy: WorkingCopyMode::CowOverlay,
                provider: SnapshotProviderKind::Zfs,
                cleanup_token: "zfs:cow-v2:ah_cost_pool/dataset@snap:ah_cost_pool/clone"
                    .to_string(),
            };
            let retained_plan = ZfsRetainedSnapshotPlan {
                source_dataset: "ah_cost_pool/dataset".to_string(),
                snapshot_name: "ah_cost_pool/dataset@ah_snapshot_retained-snapshot-cost"
                    .to_string(),
                label: Some("cost".to_string()),
                metadata: HashMap::new(),
                identity: cost_test_identity(
                    "retained-snapshot-cost",
                    "zfs-retained-snapshot-cost",
                    ZFS_LIFECYCLE_RETAINED_SNAPSHOT,
                ),
            };
            let workspace_plan = ZfsWorkspaceAllocationPlan {
                source_dataset: "ah_cost_pool/dataset".to_string(),
                origin_snapshot: "ah_cost_pool/dataset@ah_snapshot_branch-cost".to_string(),
                private_snapshot: Some("ah_cost_pool/dataset@ah_snapshot_branch-cost".to_string()),
                clone: "ah_cost_pool/dataset-ah_branch_branch-cost".to_string(),
                workspace_relpath: PathBuf::new(),
                identity: cost_test_identity(
                    "branch-cost",
                    "zfs-workspace:branch-cost",
                    ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
                ),
            };
            // A branch allocation from an existing snapshot has no private
            // snapshot to create, so it reaches the clone — the step the plan
            // above never gets to, because its snapshot creation fails first.
            let branch_plan = ZfsWorkspaceAllocationPlan {
                private_snapshot: None,
                ..workspace_plan.clone()
            };
            let retained_ref = SnapshotRef {
                id: retained_plan.snapshot_name.clone(),
                label: None,
                provider: SnapshotProviderKind::Zfs,
                meta: HashMap::new(),
            };

            let (outcomes, events) = capture_debug(|| {
                // (operation, the target the line must be attributed to, result)
                vec![
                    (
                        "zfs_plan_retained_snapshot",
                        "cost".to_string(),
                        provider
                            .plan_retained_snapshot(&workspace, Some("cost"), "cost")
                            .map(|_| ())
                            .map_err(|error| error.to_string()),
                    ),
                    (
                        "zfs_snapshot_create",
                        retained_plan.snapshot_name.clone(),
                        provider
                            .allocate_retained_snapshot_plan(&retained_plan)
                            .map(|_| ())
                            .map_err(|error| error.to_string()),
                    ),
                    (
                        "zfs_snapshot_create",
                        workspace_plan
                            .private_snapshot
                            .clone()
                            .expect("workspace plan has a private snapshot"),
                        provider
                            .allocate_workspace_plan(&workspace_plan, WorkingCopyMode::CowOverlay)
                            .map(|_| ())
                            .map_err(|error| error.to_string()),
                    ),
                    (
                        "zfs_clone_create",
                        branch_plan.clone.clone(),
                        provider
                            .allocate_workspace_plan(&branch_plan, WorkingCopyMode::CowOverlay)
                            .map(|_| ())
                            .map_err(|error| error.to_string()),
                    ),
                    (
                        "zfs_delete",
                        retained_plan.snapshot_name.clone(),
                        provider
                            .cleanup_retained_snapshot_exact(
                                &retained_plan.snapshot_name,
                                "retained-snapshot-cost",
                                "zfs-retained-snapshot-cost",
                            )
                            .map_err(|error| error.to_string()),
                    ),
                    (
                        "zfs_mount_readonly",
                        retained_ref.id.clone(),
                        provider
                            .mount_readonly(&retained_ref)
                            .map(|_| ())
                            .map_err(|error| error.to_string()),
                    ),
                ]
            });
            let log = write_test_log(
                "cost-logging-call-sites",
                &format!("outcomes={outcomes:#?}\nevents={events:#?}\n"),
            );
            let _failure_log = FailureLog(&log);

            for (operation, target, outcome) in &outcomes {
                assert!(
                    outcome.is_err(),
                    "{operation} must still fail without a daemon, unchanged by logging; log={}",
                    log.display()
                );
                let line = operations(&events, operation)
                    .into_iter()
                    .find(|line| line.field("target") == Some(target.as_str()))
                    .unwrap_or_else(|| {
                        panic!(
                            "{operation} on {target} must report its cost; log={}",
                            log.display()
                        )
                    });
                assert_eq!(
                    line.level,
                    Level::DEBUG,
                    "{operation} must report at debug; log={}",
                    log.display()
                );
                assert_eq!(
                    line.field("outcome"),
                    Some("error"),
                    "{operation} failed, so its line must say so; log={}",
                    log.display()
                );
                assert!(
                    line.duration_ms() < 60_000,
                    "{operation} must carry a plausible duration_ms even though it failed; log={}",
                    log.display()
                );
                assert!(
                    !line.require("error").is_empty(),
                    "{operation} must carry its cause; log={}",
                    log.display()
                );
            }

            // The retained snapshot's space is measured before its destroy is
            // attempted, so a snapshot that then fails to be destroyed is still
            // described.
            let measured = operations(&events, "zfs_space")
                .into_iter()
                .find(|line| line.field("target") == Some(retained_plan.snapshot_name.as_str()))
                .unwrap_or_else(|| {
                    panic!(
                        "the retained snapshot's space must be measured before its destroy; log={}",
                        log.display()
                    )
                });
            assert_eq!(
                measured.field("phase"),
                Some("before_destroy"),
                "log={}",
                log.display()
            );
            // The clone's space comes from the cleanup-plan path instead — the
            // privileged executor's own measurement, on the rollback the failed
            // allocation above performs.
            assert!(
                operations(&events, "zfs_space")
                    .iter()
                    .any(|line| line.field("target") == Some(branch_plan.clone.as_str())),
                "a destroyed clone's space must be measured by the cleanup-plan \
                 executor as well; log={}",
                log.display()
            );
        }

        #[test]
        #[serial_test::serial(zfs_cost_logging)]
        fn snapshot_usage_reports_a_space_line_even_when_it_cannot_be_answered() {
            let provider = unreachable_provider();
            let snapshot = SnapshotRef {
                id: "ah_cost_pool_absent/dataset@ah_snapshot_absent".to_string(),
                label: None,
                provider: SnapshotProviderKind::Zfs,
                meta: HashMap::new(),
            };
            let (usage, events) = capture_debug(|| provider.snapshot_usage(&snapshot));
            let log = write_test_log(
                "cost-logging-usage-space",
                &format!("usage={usage:?}\nevents={events:#?}\n"),
            );
            let _failure_log = FailureLog(&log);

            let usage = usage.expect("snapshot_usage degrades rather than failing");
            assert_eq!(
                usage.used_bytes,
                None,
                "an absent snapshot has no figure to report; log={}",
                log.display()
            );

            let space = operations(&events, "zfs_space");
            assert_eq!(
                space.len(),
                1,
                "a usage query must report what it learned, including nothing; log={}",
                log.display()
            );
            assert_eq!(space[0].level, Level::DEBUG, "log={}", log.display());
            assert_eq!(
                space[0].field("phase"),
                Some("usage_query"),
                "the free measurement must be distinguishable from the one teardown pays for; log={}",
                log.display()
            );
            assert_eq!(
                space[0].field("space"),
                Some("unavailable"),
                "log={}",
                log.display()
            );
        }
    }
}

/// The hint must name the refreservation exactly when it is the cause, and
/// stay silent otherwise, so a genuinely full pool is not misdiagnosed.
#[cfg(test)]
mod refreservation_hint_tests {
    use super::refreservation_snapshot_hint;

    const GIB: u64 = 1 << 30;

    #[test]
    fn a_refreservation_larger_than_available_space_explains_out_of_space() {
        // gpu-server-001, 2026-10-07: 200 GiB refreservation, 158 GiB available.
        let hint = refreservation_snapshot_hint("zfs_root/root/home", 200 * GIB, 158 * GIB)
            .expect("the refreservation is the cause");
        assert!(hint.contains("200.0 GiB"), "{hint}");
        assert!(hint.contains("158.0 GiB"), "{hint}");
        assert!(
            hint.contains(&format!(
                "zfs set reservation={} zfs_root/root/home",
                200 * GIB
            )),
            "{hint}"
        );
        assert!(
            hint.contains("zfs set refreservation=none zfs_root/root/home"),
            "{hint}"
        );
    }

    #[test]
    fn no_hint_when_the_refreservation_fits_or_is_absent() {
        assert_eq!(refreservation_snapshot_hint("tank/home", 0, 10 * GIB), None);
        assert_eq!(
            refreservation_snapshot_hint("tank/home", 50 * GIB, 158 * GIB),
            None
        );
        assert_eq!(
            refreservation_snapshot_hint("tank/home", 158 * GIB, 158 * GIB),
            None
        );
    }
}

#[cfg(test)]
mod retained_snapshot_scope_tests {
    use super::{LocalOwnership, parse_local_ownership, retained_snapshot_scope};
    use std::path::Path;

    fn owned_by(owner: &str) -> LocalOwnership {
        LocalOwnership {
            owner: Some(owner.to_string()),
            lifecycle: Some("ephemeral-workspace".to_string()),
        }
    }

    /// The dataset's own mount point is the session's to snapshot; the
    /// ownership properties are not even read.
    #[test]
    fn the_dataset_root_is_always_in_scope() {
        retained_snapshot_scope(
            Path::new("/zfs/ws"),
            "tank/ws",
            Path::new("/zfs/ws"),
            "ah-local",
            || panic!("ownership must not be consulted for the dataset root"),
        )
        .expect("the dataset root is owned by the session");
    }

    /// The leak: a repository inside the user's home dataset. Refused, and
    /// the message names the dataset, its mount point and the ways out.
    #[test]
    fn a_subdirectory_of_a_foreign_dataset_is_refused() {
        let error = retained_snapshot_scope(
            Path::new("/home/user/src/repo"),
            "zfs_root/root/home",
            Path::new("/home"),
            "ah-local",
            || Ok(LocalOwnership::default()),
        )
        .expect_err("a home subdirectory must not pin the whole home dataset");
        let message = error.to_string();
        assert!(
            message.contains("dataset 'zfs_root/root/home' (mounted at /home)"),
            "{message}"
        );
        assert!(message.contains("--working-copy auto"), "{message}");
        assert!(message.contains("--fs-snapshots git"), "{message}");
    }

    /// A subdirectory of an Agent Harbor workspace clone of this deployment
    /// (a branch view's repository) is in scope; another deployment's clone,
    /// or one without a lifecycle, is not.
    #[test]
    fn a_subdirectory_of_this_deployments_workspace_is_in_scope() {
        let call = |ownership: LocalOwnership| {
            retained_snapshot_scope(
                Path::new("/zfs/ws-ah_branch_b/repo"),
                "tank/ws-ah_branch_b",
                Path::new("/zfs/ws-ah_branch_b"),
                "ah-local",
                move || Ok(ownership),
            )
        };
        call(owned_by("ah-local")).expect("this deployment's workspace");
        call(owned_by("other-deployment")).expect_err("another deployment's dataset");
        call(LocalOwnership {
            owner: Some("ah-local".to_string()),
            lifecycle: None,
        })
        .expect_err("no AH lifecycle");
    }

    /// Only locally-set values count.
    #[test]
    fn inherited_ownership_does_not_count() {
        let ownership = parse_local_ownership(
            "ah:owner\tah-local\tinherited from tank\nah:lifecycle\tephemeral-workspace\tlocal\n",
        );
        assert_eq!(ownership.owner, None);
        assert_eq!(ownership.lifecycle.as_deref(), Some("ephemeral-workspace"));
        let ownership = parse_local_ownership("ah:owner\t-\t-\nah:lifecycle\t-\t-\n");
        assert_eq!(ownership, LocalOwnership::default());
    }
}

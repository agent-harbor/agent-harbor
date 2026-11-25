// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Snapshot helper shared by CLI, REST, and ACP paths.
//!
//! Responsibilities:
//! - Select the appropriate snapshot provider for a workspace
//! - Build a `PreparedWorkspace`
//! - Call `snapshot_now_with_options`
//! - Optionally notify the recorder via IPC (same behavior as `ah agent fs snapshot`)
//!
//! This keeps snapshot orchestration in a small, reusable crate rather than
//! duplicating it in higher layers.

use ah_fs_snapshots::{
    PreparedWorkspace, SnapshotOptions, SnapshotProviderKind, SnapshotRef, WorkingCopyMode,
    provider_for_kind,
};

/// Well-known path for sandbox context, written by the sandbox executor into
/// the sandbox's private `/tmp` tmpfs. Read by `ah agent fs snapshot` to
/// discover the active provider and cleanup token without auto-detection.
/// This file is invisible outside the sandbox's mount namespace and cannot
/// be accidentally committed.
/// Well-known path for sandbox context.
///
/// Uses `/run/ah/sandbox-context` rather than `/tmp/` because the sandbox
/// may skip the `/tmp` tmpfs mount when bind-mount targets exist under
/// `/tmp` (e.g. an AgentHarborFS FUSE mount at `/tmp/agentharborfs`), which would
/// cause the file to leak onto the host filesystem. `/run` is always a
/// tmpfs on Linux, so the sandbox can mount a fresh per-session tmpfs
/// over `/run` to make this write succeed without touching host state.
/// See `init_files` materialization in
/// `crates/sandbox-core/src/process/mod.rs` — the shadow logic also
/// rbinds host `/run` entries back into place so NixOS's
/// `/run/current-system` (PATH anchor) and `/run/systemd/resolve/...`
/// (DNS resolver chain via `/etc/resolv.conf`) stay reachable inside
/// the sandbox.
pub const SANDBOX_CONTEXT_PATH: &str = "/run/ah/sandbox-context";

#[cfg(unix)]
pub mod leak_gc_pass;
pub mod session_intents;
use ah_recorder::IpcClient;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use tokio::task::spawn_blocking;
use tracing::warn;

/// Request parameters for taking a snapshot.
#[derive(Debug, Clone)]
pub struct SnapshotRequest {
    /// Path to the workspace where the snapshot should be taken.
    pub workspace_path: PathBuf,
    /// Snapshot provider selection. Defaults to [`SnapshotProviderKind::Auto`].
    pub provider: SnapshotProviderKind,
    /// Working copy mode; defaults to in-place when using `from_workspace`.
    pub working_copy: WorkingCopyMode,
    /// Optional user-visible label.
    pub label: Option<String>,
    /// Per-operation file-selection controls.
    ///
    /// The provider default remains appropriate for ordinary source-state
    /// snapshots. Lifecycle owners that require a complete mutable workspace,
    /// including untracked and ignored files, must opt in explicitly.
    pub options: SnapshotOptions,
    /// Optional cleanup token for provider teardown.
    pub cleanup_token: Option<String>,
    /// Optional recorder IPC socket to notify after snapshot creation.
    pub recorder_socket: Option<PathBuf>,
}

impl SnapshotRequest {
    /// Convenience builder for an in-place workspace.
    pub fn from_workspace(path: impl AsRef<Path>) -> Self {
        Self {
            workspace_path: path.as_ref().to_path_buf(),
            provider: SnapshotProviderKind::Auto,
            working_copy: WorkingCopyMode::InPlace,
            label: None,
            options: SnapshotOptions::default(),
            cleanup_token: None,
            recorder_socket: std::env::var_os("AH_RECORDER_IPC_SOCKET").map(PathBuf::from),
        }
    }
}

/// Result of creating a snapshot.
#[derive(Debug, Clone)]
pub struct SnapshotResult {
    pub snapshot: SnapshotRef,
    /// Disk-usage figures for the freshly-created snapshot. The bench
    /// harness uses this to attribute per-phase storage cost per
    /// backend; providers that don't yet introspect their snapshots
    /// (or whose snapshots are metadata-only, e.g. AgentHarborFS interpose)
    /// populate the byte fields with `None` and put an explanatory
    /// string in `notes`.
    pub usage: ah_fs_snapshots::SnapshotUsage,
}

/// Sandbox context read from [`SANDBOX_CONTEXT_PATH`].
///
/// The `workspace_token` identifies the active workspace/branch for snapshot
/// operations. The sandbox launcher is responsible for cleanup — this token
/// is only used here to tell the provider *which workspace* to snapshot.
#[derive(Debug, Clone)]
pub struct SandboxContext {
    pub provider: SnapshotProviderKind,
    /// Identifies the workspace/branch to snapshot (same value as the sandbox's
    /// cleanup token, but used here only as a workspace identifier).
    pub workspace_token: String,
    pub daemon_socket: Option<String>,
}

/// Try to read sandbox context from the well-known path.
/// Returns `None` if the file doesn't exist (i.e. not running inside a sandbox).
pub fn read_sandbox_context() -> Option<SandboxContext> {
    let content = std::fs::read_to_string(SANDBOX_CONTEXT_PATH).ok()?;
    // Minimal JSON parsing without pulling in serde_json.
    let get_field = |key: &str| -> Option<String> {
        let pattern = format!("\"{}\"", key);
        let idx = content.find(&pattern)?;
        let rest = &content[idx + pattern.len()..];
        let colon = rest.find(':')?;
        let rest = &rest[colon + 1..];
        let quote_start = rest.find('"')?;
        let rest = &rest[quote_start + 1..];
        let quote_end = rest.find('"')?;
        Some(rest[..quote_end].to_string())
    };

    let provider_str = get_field("provider")?;
    let provider = match provider_str.as_str() {
        "git" => SnapshotProviderKind::Git,
        "zfs" => SnapshotProviderKind::Zfs,
        "btrfs" => SnapshotProviderKind::Btrfs,
        "agentharborfs" => SnapshotProviderKind::AgentHarborFs,
        _ => SnapshotProviderKind::Auto,
    };
    // Accept both "cleanup_token" (legacy) and "workspace_token" field names.
    let workspace_token = get_field("workspace_token").or_else(|| get_field("cleanup_token"))?;
    let daemon_socket = get_field("daemon_socket").filter(|s| !s.is_empty());

    Some(SandboxContext {
        provider,
        workspace_token,
        daemon_socket,
    })
}

/// Create a filesystem snapshot; callers should await to preserve ordering.
pub async fn take_snapshot(req: SnapshotRequest) -> Result<SnapshotResult> {
    let workspace_path = req.workspace_path.clone();
    let label = req.label.clone();
    let options = req.options;
    let provider_kind = req.provider.clone();
    let cleanup_token = req
        .cleanup_token
        .unwrap_or_else(|| format!("auto:{}", workspace_path.display()));
    let recorder_socket = req.recorder_socket.clone();
    let working_copy = req.working_copy;

    // Provider selection may probe the filesystem and invoke helper commands,
    // so keep it off the async executor. Splitting selection from allocation
    // also lets ZFS cross the durable write-ahead boundary before its daemon
    // mutation while all other providers retain the existing trait path.
    let (provider, prepared) = spawn_blocking(move || {
        let provider = match provider_kind {
            SnapshotProviderKind::Git => Box::new(ah_fs_snapshots::GitProvider::new())
                as Box<dyn ah_fs_snapshots::FsSnapshotProvider>,
            _ => provider_for_kind(&workspace_path, provider_kind)
                .context("select snapshot provider")?,
        };
        let prepared = PreparedWorkspace {
            exec_path: workspace_path,
            working_copy,
            provider: provider.kind(),
            cleanup_token,
        };
        Ok::<_, anyhow::Error>((provider, prepared))
    })
    .await??;

    let (snapshot, usage): (SnapshotRef, ah_fs_snapshots::SnapshotUsage) =
        if matches!(prepared.provider, SnapshotProviderKind::Zfs) {
            #[cfg(all(feature = "zfs", unix))]
            {
                take_durable_zfs_snapshot(prepared, label.clone()).await?
            }
            #[cfg(not(all(feature = "zfs", unix)))]
            {
                anyhow::bail!(
                    "ZFS snapshot selection requires the snapshot service 'zfs' feature on Unix"
                );
            }
        } else {
            let label_for_blocking = label.clone();
            spawn_blocking(
                move || -> Result<(SnapshotRef, ah_fs_snapshots::SnapshotUsage)> {
                    let snap = provider
                        .snapshot_now_with_options(
                            &prepared,
                            label_for_blocking.as_deref(),
                            options,
                        )
                        .context("snapshot_now_with_options")?;
                    // Usage probe runs in the same blocking thread so we don't
                    // double-await. Failures here are non-fatal — fall back to
                    // an empty usage report.
                    let usage = provider.snapshot_usage(&snap).unwrap_or_else(|err| {
                        ah_fs_snapshots::SnapshotUsage {
                            used_bytes: None,
                            referenced_bytes: None,
                            captures_content: true,
                            notes: Some(format!("snapshot_usage probe failed: {}", err)),
                        }
                    });
                    Ok((snap, usage))
                },
            )
            .await??
        };

    if let Some(socket) = recorder_socket {
        let client = IpcClient::new(socket);
        let label = label.clone().unwrap_or_else(|| snapshot.id.clone());
        // The recorder stamps the reclaimable bytes on the command spans this
        // snapshot closes (`ah.snapshot.reclaimable_bytes`,
        // `specs/OpenTelemetry-Observability-Export.md`).
        let sent = client
            .notify_snapshot_taken(
                label.clone(),
                snapshot.id.clone(),
                reclaimable_bytes(&usage),
            )
            .await;
        let sent = match sent {
            // A recorder that predates `SnapshotTaken` cannot decode it and
            // closes the connection unanswered; it still takes the legacy
            // notification, which it never received.
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::InvalidData
                ) =>
            {
                client.notify_snapshot(0, label).await
            }
            other => other,
        };
        if let Err(err) = sent {
            // Recorder notification is best-effort; warn and continue.
            warn!(error = %err, "failed to notify recorder about snapshot");
        }
    }

    Ok(SnapshotResult { snapshot, usage })
}

/// The bytes deleting the snapshot would free, as the recorder reports them
/// (`ah.snapshot.reclaimable_bytes`): the provider's exclusive bytes of a
/// snapshot that captures content. A metadata-only snapshot reports none,
/// since a byte count for it would be misleading
/// (`ah_fs_snapshots::SnapshotUsage::captures_content`).
fn reclaimable_bytes(usage: &ah_fs_snapshots::SnapshotUsage) -> Option<u64> {
    usage.used_bytes.filter(|_| usage.captures_content)
}

/// Explicitly delete a snapshot through the provider's production lifecycle.
/// Durable ZFS snapshots must close their matching resource intent; all other
/// providers retain the synchronous trait behavior on a blocking worker.
pub async fn delete_snapshot(workspace: &Path, snapshot: &SnapshotRef) -> Result<()> {
    if matches!(snapshot.provider, SnapshotProviderKind::Zfs)
        && snapshot.meta.contains_key("resource_intent_token")
    {
        #[cfg(all(feature = "zfs", unix))]
        {
            // Inside an agent's sandbox the ledger is reached through the
            // daemon, never by opening `daemon.sqlite` here (SDS3 item 8).
            if ah_local_db::daemon_db_key::process_runs_in_agent_sandbox() {
                return delete_retained_snapshot_through_daemon(snapshot).await;
            }
            let db = ah_local_db::Database::open_daemon_default()
                .await
                .context("open resource-intent ledger for retained ZFS deletion")?;
            let store = ah_local_db::ResourceIntentStore::new(db.pool());
            ah_fs_snapshots::ZfsProvider::new()
                .delete_retained_snapshot_after_intent(&store, snapshot)
                .await
                .context("delete retained ZFS snapshot after durable intent")?;
            if let Some(branch) = snapshot.meta.get("resource_branch_id") {
                ah_fs_snapshots::leak_gc::forget_branch(branch);
            }
            return Ok(());
        }
        #[cfg(not(all(feature = "zfs", unix)))]
        {
            anyhow::bail!(
                "durable ZFS snapshot deletion requires the snapshot service 'zfs' feature on Unix"
            );
        }
    }

    let workspace = workspace.to_path_buf();
    let snapshot = snapshot.clone();
    spawn_blocking(move || {
        let provider = provider_for_kind(&workspace, snapshot.provider.clone())
            .context("select snapshot provider for deletion")?;
        provider.delete_snapshot(&snapshot).context("delete snapshot")
    })
    .await??;
    Ok(())
}

#[cfg(all(feature = "zfs", unix))]
async fn take_durable_zfs_snapshot(
    workspace: PreparedWorkspace,
    label: Option<String>,
) -> Result<(SnapshotRef, ah_fs_snapshots::SnapshotUsage)> {
    let operation_id = ah_fs_snapshots::generate_unique_id();
    let plan_provider = ah_fs_snapshots::ZfsProvider::new();
    let plan = spawn_blocking(move || {
        plan_provider
            .plan_retained_snapshot(&workspace, label.as_deref(), &operation_id)
            .context("plan retained ZFS snapshot")
    })
    .await??;

    // Inside an agent's sandbox the ledger is reached through the daemon,
    // never by opening `daemon.sqlite` here (SDS3 item 8); see
    // `session_intents`.
    if ah_local_db::daemon_db_key::process_runs_in_agent_sandbox() {
        return take_durable_zfs_snapshot_through_daemon(plan).await;
    }
    let db = ah_local_db::Database::open_daemon_default()
        .await
        .context("open resource-intent ledger for retained ZFS snapshot")?;
    let store = ah_local_db::ResourceIntentStore::new(db.pool());
    let provider = ah_fs_snapshots::ZfsProvider::new();
    register_for_leak_gc(&plan);
    // A failed allocation keeps the record on purpose: the snapshot may exist
    // anyway (an uncertain daemon response), and a record whose snapshot does
    // not exist is pruned by the next sweep once this process is gone.
    let (snapshot, _intent) = provider
        .allocate_retained_snapshot_after_intent(&store, &plan)
        .await
        .context("allocate retained ZFS snapshot after durable intent")?;

    // Collect what the bounds allow, here and not only in the `ah` daemon:
    // the processes that take retained snapshots are often hooks of launches
    // that never start one. Rate-limited per user, and it never fails this
    // snapshot (`specs/Task-Resource-Management.md` § "Owner death and the
    // leak GC").
    leak_gc_pass::opportunistic_retention_pass(&db).await;

    let usage = retained_snapshot_usage(&provider, &snapshot).await?;
    Ok((snapshot, usage))
}

/// Register a retained snapshot for the leak GC before it exists, so its
/// retention is bounded even if this process dies right after allocating it
/// (`specs/Task-Resource-Management.md` § "Owner death and the leak GC").
/// Best effort: a snapshot without a record is never reclaimed automatically,
/// only reported by `ah health`.
#[cfg(all(feature = "zfs", unix))]
fn register_for_leak_gc(plan: &ah_fs_snapshots::ZfsRetainedSnapshotPlan) {
    if let Err(error) =
        ah_fs_snapshots::leak_gc::register_retained_snapshot(plan.branch_id(), plan.planned_name())
    {
        tracing::warn!(error = %error, "could not register the retained snapshot for the leak GC");
    }
}

/// The usage of a freshly allocated retained snapshot; a failed probe is
/// reported in the usage's notes, never as an error.
#[cfg(all(feature = "zfs", unix))]
async fn retained_snapshot_usage(
    provider: &ah_fs_snapshots::ZfsProvider,
    snapshot: &SnapshotRef,
) -> Result<ah_fs_snapshots::SnapshotUsage> {
    let usage_provider = provider.clone();
    let usage_snapshot = snapshot.clone();
    spawn_blocking(move || {
        use ah_fs_snapshots::FsSnapshotProvider as _;
        usage_provider.snapshot_usage(&usage_snapshot).unwrap_or_else(|error| {
            ah_fs_snapshots::SnapshotUsage {
                used_bytes: None,
                referenced_bytes: None,
                captures_content: true,
                notes: Some(format!("snapshot_usage probe failed: {error}")),
            }
        })
    })
    .await
    .context("retained ZFS usage worker failed")
}

/// [`take_durable_zfs_snapshot`] inside an agent's sandbox: the intent is
/// committed and its identity recorded through the daemon
/// ([`session_intents::SessionSnapshotIntents::provision`]); the ZFS call is
/// made here, between the two. The opportunistic leak GC pass, which reads
/// the ledger, is left to the processes outside the sandbox.
#[cfg(all(feature = "zfs", unix))]
async fn take_durable_zfs_snapshot_through_daemon(
    plan: ah_fs_snapshots::ZfsRetainedSnapshotPlan,
) -> Result<(SnapshotRef, ah_fs_snapshots::SnapshotUsage)> {
    let intents = session_intents::SessionSnapshotIntents::from_env()?;
    let wire = session_intents::RetainedSnapshotIntentPlan::from_ledger_plan(&plan.intent_plan())?;
    register_for_leak_gc(&plan);
    let provider = ah_fs_snapshots::ZfsProvider::new();
    let allocation_provider = provider.clone();
    let (snapshot, _intent) = intents
        .provision(&wire, move |_intent| async move {
            let snapshot =
                spawn_blocking(move || allocation_provider.allocate_retained_snapshot_plan(&plan))
                    .await
                    .context("retained ZFS allocation worker failed")?
                    .context("allocate retained ZFS snapshot after durable intent")?;
            let identity = snapshot.id.clone();
            Ok((snapshot, identity))
        })
        .await
        .context("allocate retained ZFS snapshot after its intent, through the daemon")?;
    let usage = retained_snapshot_usage(&provider, &snapshot).await?;
    Ok((snapshot, usage))
}

/// [`delete_snapshot`] of a retained ZFS snapshot inside an agent's sandbox:
/// the intent is moved to `terminating` and `terminated` through the daemon
/// ([`session_intents::SessionSnapshotIntents::retire`]) around the exact
/// cleanup made here.
#[cfg(all(feature = "zfs", unix))]
async fn delete_retained_snapshot_through_daemon(snapshot: &SnapshotRef) -> Result<()> {
    ah_fs_snapshots::ZfsProvider::check_retained_snapshot_ref(snapshot)?;
    let branch_id = snapshot
        .meta
        .get("resource_branch_id")
        .filter(|value| !value.is_empty())
        .context("retained ZFS snapshot is missing durable branch id")?
        .clone();
    let token = snapshot
        .meta
        .get("resource_intent_token")
        .filter(|value| !value.is_empty())
        .context("retained ZFS snapshot is missing intent token")?
        .clone();
    let intents = session_intents::SessionSnapshotIntents::from_env()?;
    let provider = ah_fs_snapshots::ZfsProvider::new();
    let (cleanup_provider, confirm_provider) = (provider.clone(), provider);
    let (cleanup_target, confirm_target) = (snapshot.id.clone(), snapshot.id.clone());
    intents
        .retire(
            &snapshot.id,
            &branch_id,
            &token,
            move |intent| async move {
                spawn_blocking(move || {
                    cleanup_provider.cleanup_retained_snapshot_exact(
                        &cleanup_target,
                        &intent.branch_id,
                        &intent.idempotency_token,
                    )
                })
                .await
                .context("retained ZFS delete worker failed")?
                .map_err(anyhow::Error::from)
            },
            move |intent| async move {
                spawn_blocking(move || {
                    confirm_provider.confirm_retained_snapshot_absent_exact(
                        &confirm_target,
                        &intent.branch_id,
                        &intent.idempotency_token,
                    )
                })
                .await
                .context("retained ZFS confirmation worker failed")?
                .map_err(anyhow::Error::from)
            },
        )
        .await
        .context("delete retained ZFS snapshot after its intent, through the daemon")?;
    ah_fs_snapshots::leak_gc::forget_branch(&branch_id);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        io::Write,
        sync::atomic::{AtomicU64, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };

    static SNAPSHOT_SERVICE_TEST_LOG_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    fn write_test_log(test_name: &str, body: &str) -> PathBuf {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before UNIX_EPOCH")
            .as_nanos();
        let log_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-snapshot-service");
        fs::create_dir_all(&log_dir).expect("create snapshot-service test log directory");
        let sequence = SNAPSHOT_SERVICE_TEST_LOG_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let log_path = log_dir.join(format!(
            "{test_name}-{}-{timestamp}-{sequence}.log",
            std::process::id(),
        ));
        let mut log = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&log_path)
            .unwrap_or_else(|err| {
                panic!(
                    "create unique snapshot-service test log {}: {err}",
                    log_path.display()
                )
            });
        log.write_all(body.as_bytes()).unwrap_or_else(|err| {
            panic!(
                "initialize snapshot-service test log {}: {err}",
                log_path.display()
            )
        });
        log_path
    }

    /// What the recorder is told a snapshot would free: the provider's
    /// exclusive bytes of a content-capturing snapshot, and nothing for a
    /// metadata-only one or a provider that cannot tell (never a false 0).
    #[test]
    fn reclaimable_bytes_reported_only_for_content_snapshots_with_known_usage() {
        let usage = |used_bytes, captures_content| ah_fs_snapshots::SnapshotUsage {
            used_bytes,
            referenced_bytes: None,
            captures_content,
            notes: None,
        };
        assert_eq!(reclaimable_bytes(&usage(Some(8192), true)), Some(8192));
        assert_eq!(reclaimable_bytes(&usage(Some(0), true)), Some(0));
        assert_eq!(reclaimable_bytes(&usage(None, true)), None);
        assert_eq!(reclaimable_bytes(&usage(Some(8192), false)), None);
    }

    /// Source-state callers must opt in before ignored or untracked files can
    /// become snapshot content.
    #[test]
    fn workspace_request_uses_provider_default_file_scope() {
        let request = SnapshotRequest::from_workspace("/workspace");
        let log_path = write_test_log(
            "workspace-request-provider-default-file-scope",
            &format!("request={request:#?}\n"),
        );

        assert_eq!(
            request.options,
            SnapshotOptions::default(),
            "SnapshotRequest::from_workspace changed its file-selection policy; full log: {}",
            log_path.display()
        );
    }
}

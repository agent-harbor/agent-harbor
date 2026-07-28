// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Automatic filesystem snapshot hooks.
//!
//! Milestone 6 requires taking a filesystem snapshot after every file edit and
//! after every terminal command execution. We reuse the same helper that backs
//! the `ah agent fs snapshot` CLI (`ah-snapshot-service::take_snapshot`) so the
//! logic lives in a lower-layer crate and can be shared by other entrypoints.

use ah_fs_snapshots::{SnapshotProviderKind, SnapshotRef, provider_for_kind};
use ah_rest_api_contract::{Session, SessionDiffEvent, SessionEvent, SessionToolStatus};
use ah_snapshot_service::{SnapshotRequest, take_snapshot};
use anyhow::Result;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};
use tokio::sync::Notify;
use tracing::{debug, info, warn};

const MAX_DIFF_BYTES: usize = 64 * 1024;
const MAX_DIFF_LINES: usize = 2_000;
const DIFF_HEAD_LINES: usize = 200;
const DIFF_TAIL_LINES: usize = 50;

#[derive(Clone, Default)]
struct SnapshotState {
    last_snapshot: Option<SnapshotRef>,
    /// Tracks which snapshot captured the most recent write for a file.
    file_snapshots: HashMap<String, SnapshotRef>,
    /// Every reclaimable snapshot created for this session.
    snapshots: Vec<SnapshotRef>,
    /// Snapshot operations that registered before lifecycle teardown began.
    in_flight: usize,
    /// Prevents late event delivery from recreating snapshots during teardown.
    closing: bool,
    notify: Arc<Notify>,
}

fn snapshot_state() -> &'static Mutex<HashMap<String, SnapshotState>> {
    static STATE: OnceLock<Mutex<HashMap<String, SnapshotState>>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(HashMap::new()))
}

struct SnapshotPermit {
    session_id: String,
    finished: bool,
}

impl SnapshotPermit {
    fn begin(session_id: &str) -> Option<Self> {
        let mut guard = snapshot_state().lock().expect("snapshot state poisoned");
        let state = guard.entry(session_id.to_string()).or_default();
        if state.closing {
            return None;
        }
        state.in_flight += 1;
        Some(Self {
            session_id: session_id.to_string(),
            finished: false,
        })
    }

    fn finish(mut self, snapshot: SnapshotRef, file_key: Option<String>) {
        let mut guard = snapshot_state().lock().expect("snapshot state poisoned");
        if let Some(state) = guard.get_mut(&self.session_id) {
            state.last_snapshot = Some(snapshot.clone());
            if let Some(file_key) = file_key {
                state.file_snapshots.insert(file_key, snapshot.clone());
            }
            state.snapshots.push(snapshot);
            state.in_flight = state.in_flight.saturating_sub(1);
            state.notify.notify_waiters();
        }
        self.finished = true;
    }
}

impl Drop for SnapshotPermit {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let mut guard = snapshot_state().lock().expect("snapshot state poisoned");
        if let Some(state) = guard.get_mut(&self.session_id) {
            state.in_flight = state.in_flight.saturating_sub(1);
            state.notify.notify_waiters();
        }
    }
}

/// Return true when the incoming event should trigger an automatic snapshot.
pub fn should_snapshot(event: &SessionEvent) -> bool {
    match event {
        SessionEvent::FileEdit(_) => true,
        SessionEvent::ToolResult(_) => true,
        // Treat a terminal command that ends with a failure the same as success.
        SessionEvent::ToolUse(evt) => matches!(
            evt.status,
            SessionToolStatus::Completed | SessionToolStatus::Failed
        ),
        SessionEvent::Diff(_) => false,
        _ => false,
    }
}

/// Create a snapshot synchronously for the given event/session and optionally
/// return an ACP/REST diff event when a file edit can be compared against a
/// previous snapshot.
pub async fn create_snapshot(
    session: &Session,
    event: &SessionEvent,
) -> Result<Option<SessionEvent>> {
    if !should_snapshot(event) {
        return Ok(None);
    }

    if session.workspace.mount_path.is_empty() {
        warn!(
            session_id = %session.id,
            "Skipping auto snapshot because workspace path is missing"
        );
        return Ok(None);
    }

    let workspace = PathBuf::from(&session.workspace.mount_path);
    let previous_snapshot = {
        let guard = snapshot_state().lock().expect("snapshot state poisoned");
        guard.get(&session.id).and_then(|state| state.last_snapshot.clone())
    };

    let diff_plan = match event {
        SessionEvent::FileEdit(edit) => {
            build_diff_plan(&workspace, edit, previous_snapshot.as_ref()).await
        }
        _ => None,
    };

    let label = build_label(session, event);
    let mut request = SnapshotRequest::from_workspace(&session.workspace.mount_path);
    request.label = Some(label.clone());
    request.provider = parse_snapshot_provider(&session.workspace.snapshot_provider);

    if matches!(request.provider, SnapshotProviderKind::Disable) {
        debug!(
            session_id = %session.id,
            "Skipping auto snapshot because workspace snapshot provider is disabled"
        );
        return Ok(None);
    }

    let Some(permit) = SnapshotPermit::begin(&session.id) else {
        debug!(
            session_id = %session.id,
            "Skipping auto snapshot because session teardown has begun"
        );
        return Ok(None);
    };
    let result = take_snapshot(request).await?;
    let snapshot = result.snapshot.clone();
    let file_key = match event {
        SessionEvent::FileEdit(edit) => {
            let normalized = normalize_path(&workspace, &bytes_to_path(&edit.file_path));
            Some(normalized.display().to_string())
        }
        _ => None,
    };
    permit.finish(snapshot, file_key);

    info!(
        session_id = %session.id,
        snapshot_id = %result.snapshot.id,
        label = %label,
        "Created auto filesystem snapshot"
    );

    let diff_event = diff_plan.map(|plan| {
        SessionEvent::Diff(SessionDiffEvent {
            path: plan.path.to_string_lossy().into_owned().into_bytes(),
            tool_execution_id: plan.tool_execution_id.map(|s| s.into_bytes()),
            old_text: plan.old_text.clone().map(|s| s.into_bytes()),
            new_text: plan.new_text.clone().map(|s| s.into_bytes()),
            old_text_head: plan.old_text_head.clone().map(|s| s.into_bytes()),
            old_text_tail: plan.old_text_tail.clone().map(|s| s.into_bytes()),
            new_text_head: plan.new_text_head.clone().map(|s| s.into_bytes()),
            new_text_tail: plan.new_text_tail.clone().map(|s| s.into_bytes()),
            truncated: plan.truncated,
            full_diff_url: Some(build_full_diff_url(&session.id, &plan.path).into_bytes()),
            timestamp: event.timestamp(),
        })
    });

    Ok(diff_event)
}

/// Create and retain a snapshot under the session lifecycle barrier.
///
/// Callers outside the automatic event hook must use this wrapper so explicit
/// stop/cancel cannot race a background snapshot into a workspace being
/// destroyed. `None` means teardown already began and no snapshot was created.
pub async fn take_session_snapshot(
    session_id: &str,
    request: SnapshotRequest,
) -> Result<Option<ah_snapshot_service::SnapshotResult>> {
    let Some(permit) = SnapshotPermit::begin(session_id) else {
        debug!(
            session_id,
            "Skipping filesystem snapshot because session teardown has begun"
        );
        return Ok(None);
    };
    let result = take_snapshot(request).await?;
    permit.finish(result.snapshot.clone(), None);
    Ok(Some(result))
}

/// Reclaim snapshots owned by a session before its provisioned workspace.
///
/// Snapshot creation registers before doing provider work. Teardown first
/// closes the session to new snapshots, waits for registered operations, and
/// then destroys reclaimable snapshots in reverse creation order. Failed
/// deletions remain tracked so a repeated stop/cancel can retry safely.
pub async fn cleanup_session_snapshots(session_id: &str, workspace: &Path) -> Result<usize> {
    let notify = {
        let mut guard = snapshot_state().lock().expect("snapshot state poisoned");
        let state = guard.entry(session_id.to_string()).or_default();
        state.closing = true;
        state.notify.clone()
    };

    loop {
        let notified = notify.notified();
        let in_flight = snapshot_state()
            .lock()
            .expect("snapshot state poisoned")
            .get(session_id)
            .map_or(0, |state| state.in_flight);
        if in_flight == 0 {
            break;
        }
        notified.await;
    }

    let snapshots = snapshot_state()
        .lock()
        .expect("snapshot state poisoned")
        .get(session_id)
        .map(|state| state.snapshots.clone())
        .unwrap_or_default();

    let mut deleted = 0;
    for snapshot in snapshots.into_iter().rev() {
        match &snapshot.provider {
            SnapshotProviderKind::Zfs | SnapshotProviderKind::Btrfs => {
                let provider = provider_for_kind(workspace, snapshot.provider.clone())?;
                provider.delete_snapshot(&snapshot)?;
                deleted += 1;
            }
            // Git snapshots are commits in a provider-owned shadow repository,
            // while AgentFS snapshots are reclaimed with their branch. Neither
            // provider exposes individual deletion through FsSnapshotProvider.
            SnapshotProviderKind::AgentFs
            | SnapshotProviderKind::Git
            | SnapshotProviderKind::Auto
            | SnapshotProviderKind::Disable => {}
        }

        let mut guard = snapshot_state().lock().expect("snapshot state poisoned");
        if let Some(state) = guard.get_mut(session_id) {
            state.snapshots.retain(|tracked| {
                tracked.id != snapshot.id || tracked.provider != snapshot.provider
            });
        }
    }

    let mut guard = snapshot_state().lock().expect("snapshot state poisoned");
    if let Some(state) = guard.get_mut(session_id) {
        state.last_snapshot = None;
        state.file_snapshots.clear();
    }
    Ok(deleted)
}

fn build_label(session: &Session, event: &SessionEvent) -> String {
    match event {
        SessionEvent::FileEdit(edit) => format!("auto-fileedit-{}-{}", session.id, edit.timestamp),
        SessionEvent::ToolResult(tool) => format!("auto-tool-{}-{}", session.id, tool.timestamp),
        SessionEvent::ToolUse(tool) => format!("auto-tool-{}-{}", session.id, tool.timestamp),
        SessionEvent::Diff(diff) => format!("auto-diff-{}-{}", session.id, diff.timestamp),
        _ => format!("auto-{}", session.id),
    }
}

#[derive(Clone, Debug)]
struct DiffPlan {
    path: PathBuf,
    tool_execution_id: Option<String>,
    old_text: Option<String>,
    new_text: Option<String>,
    old_text_head: Option<String>,
    old_text_tail: Option<String>,
    new_text_head: Option<String>,
    new_text_tail: Option<String>,
    truncated: bool,
}

async fn build_diff_plan(
    workspace: &Path,
    edit: &ah_rest_api_contract::SessionFileEditEvent,
    previous_snapshot: Option<&SnapshotRef>,
) -> Option<DiffPlan> {
    let previous_snapshot = previous_snapshot?;

    let rel_path = normalize_path(workspace, &bytes_to_path(&edit.file_path));
    let abs_path = workspace.join(&rel_path);

    let mut old_text: Option<String> = None;
    if let Ok(provider) = provider_for_kind(workspace, previous_snapshot.provider.clone()) {
        match provider.mount_readonly(previous_snapshot) {
            Ok(mount) => {
                let candidate = mount.join(&rel_path);
                old_text = read_file_lossy(&candidate);
            }
            Err(err) => {
                debug!(error = %err, snapshot_id = %previous_snapshot.id, "Failed to mount previous snapshot for diff");
            }
        }
    }

    let new_text = read_file_lossy(&abs_path);
    if new_text.is_none() && old_text.is_none() {
        debug!(
            path = %abs_path.display(),
            "Skipping diff emission because neither snapshot nor workspace contained the file"
        );
        return None;
    }

    let tool_execution_id = None;
    let diff_parts = compute_diff_blocks(old_text, new_text);

    Some(DiffPlan {
        path: abs_path,
        tool_execution_id,
        old_text: diff_parts.old_text,
        new_text: diff_parts.new_text,
        old_text_head: diff_parts.old_head,
        old_text_tail: diff_parts.old_tail,
        new_text_head: diff_parts.new_head,
        new_text_tail: diff_parts.new_tail,
        truncated: diff_parts.truncated,
    })
}

fn parse_snapshot_provider(value: &str) -> SnapshotProviderKind {
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => SnapshotProviderKind::Auto,
        "zfs" => SnapshotProviderKind::Zfs,
        "btrfs" => SnapshotProviderKind::Btrfs,
        "agentfs" | "agent_fs" | "agent-fs" => SnapshotProviderKind::AgentFs,
        "git" => SnapshotProviderKind::Git,
        "disable" | "none" => SnapshotProviderKind::Disable,
        _ => SnapshotProviderKind::Auto,
    }
}

#[derive(Default)]
struct DiffBlocks {
    old_text: Option<String>,
    new_text: Option<String>,
    old_head: Option<String>,
    old_tail: Option<String>,
    new_head: Option<String>,
    new_tail: Option<String>,
    truncated: bool,
}

fn compute_diff_blocks(old_text: Option<String>, new_text: Option<String>) -> DiffBlocks {
    let old = old_text.unwrap_or_default();
    let new = new_text.unwrap_or_default();

    let large_payload = old.len() > MAX_DIFF_BYTES
        || new.len() > MAX_DIFF_BYTES
        || old.lines().count() > MAX_DIFF_LINES
        || new.lines().count() > MAX_DIFF_LINES;

    if !large_payload {
        return DiffBlocks {
            old_text: Some(old),
            new_text: Some(new),
            truncated: false,
            ..Default::default()
        };
    }

    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();

    let old_head = slice_head(&old_lines, DIFF_HEAD_LINES);
    let old_tail = slice_tail(&old_lines, DIFF_TAIL_LINES);
    let new_head = slice_head(&new_lines, DIFF_HEAD_LINES);
    let new_tail = slice_tail(&new_lines, DIFF_TAIL_LINES);

    DiffBlocks {
        old_text: None,
        new_text: None,
        old_head: Some(old_head),
        old_tail: Some(old_tail),
        new_head: Some(new_head),
        new_tail: Some(new_tail),
        truncated: true,
    }
}

fn slice_head(lines: &[&str], max: usize) -> String {
    lines.iter().take(max).cloned().collect::<Vec<&str>>().join("\n")
}

fn slice_tail(lines: &[&str], max: usize) -> String {
    let len = lines.len();
    if len <= max {
        return lines.join("\n");
    }
    lines[len - max..].join("\n")
}

fn read_file_lossy(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .or_else(|_| fs::read(path).map(|b| String::from_utf8_lossy(&b).to_string()))
        .ok()
}

fn normalize_path(workspace: &Path, candidate: &Path) -> PathBuf {
    if candidate.is_absolute() {
        if let Ok(stripped) = candidate.strip_prefix(workspace) {
            return stripped.to_path_buf();
        }
        return candidate
            .strip_prefix("/")
            .map(PathBuf::from)
            .unwrap_or_else(|_| candidate.to_path_buf());
    }
    candidate.to_path_buf()
}

fn bytes_to_path(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).to_string())
}

fn build_full_diff_url(session_id: &str, path: &Path) -> String {
    let trimmed = path.strip_prefix("/").unwrap_or(path).to_string_lossy().to_string();
    format!("/api/v1/sessions/{}/diff/{}", session_id, trimmed)
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn reset_snapshot_state() {
    if let Ok(mut guard) = snapshot_state().lock() {
        guard.clear();
    }
}

/// Return the most recent snapshot captured for the session.
pub fn last_snapshot(session_id: &str) -> Option<SnapshotRef> {
    snapshot_state()
        .lock()
        .ok()
        .and_then(|state| state.get(session_id).and_then(|s| s.last_snapshot.clone()))
}

/// Return the snapshot associated with the latest write to the given file.
pub fn snapshot_for_file(session_id: &str, path: &Path) -> Option<SnapshotRef> {
    let key = path.to_string_lossy().to_string();
    snapshot_state()
        .lock()
        .ok()
        .and_then(|state| state.get(session_id).and_then(|s| s.file_snapshots.get(&key).cloned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_repo::test_helpers::create_git_repo;
    use ah_rest_api_contract::{Session, SessionEvent};
    use serde_json::json;
    use std::fs;
    use tokio::time::{Duration, timeout};

    fn write_test_log(test_name: &str, body: &str) -> PathBuf {
        use std::time::{SystemTime, UNIX_EPOCH};

        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before UNIX_EPOCH")
            .as_nanos();
        let log_dir =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-rest-server");
        fs::create_dir_all(&log_dir).expect("create auto-snapshot test log directory");
        let log_path = log_dir.join(format!(
            "{test_name}-{}-{timestamp}.log",
            std::process::id()
        ));
        fs::write(&log_path, body).expect("write auto-snapshot test log");
        log_path
    }

    #[tokio::test]
    async fn cleanup_waits_for_registered_snapshot_and_rejects_late_work() {
        let session_id = format!(
            "snapshot-lifecycle-{}",
            ah_fs_snapshots::generate_unique_id()
        );
        let log_path = write_test_log(
            "cleanup-waits-for-registered-snapshot",
            &format!("session_id={session_id}\nstate=started\n"),
        );
        let permit = SnapshotPermit::begin(&session_id).expect("register snapshot operation");
        let cleanup_session_id = session_id.clone();
        let mut cleanup = tokio::spawn(async move {
            cleanup_session_snapshots(&cleanup_session_id, Path::new(".")).await
        });

        timeout(Duration::from_secs(1), async {
            loop {
                let closing = snapshot_state()
                    .lock()
                    .expect("snapshot state poisoned")
                    .get(&session_id)
                    .is_some_and(|state| state.closing);
                if closing {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "cleanup did not close the snapshot lifecycle; log={}",
                log_path.display()
            )
        });

        assert!(
            SnapshotPermit::begin(&session_id).is_none(),
            "late snapshots must be rejected after teardown starts; log={}",
            log_path.display()
        );
        assert!(
            timeout(Duration::from_millis(20), &mut cleanup).await.is_err(),
            "cleanup must wait for the registered snapshot operation; log={}",
            log_path.display()
        );

        drop(permit);
        let deleted = timeout(Duration::from_secs(1), cleanup)
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "cleanup did not resume after snapshot completion; log={}",
                    log_path.display()
                )
            })
            .expect("cleanup task should not panic")
            .expect("cleanup should succeed");
        fs::write(
            &log_path,
            format!("session_id={session_id}\nlate_snapshot_rejected=true\ndeleted={deleted}\n"),
        )
        .expect("write snapshot lifecycle test log");
        assert_eq!(
            deleted,
            0,
            "the synthetic in-flight operation created no snapshot; log={}",
            log_path.display()
        );
    }

    /// Verifies diff events are emitted after a second file edit in the workspace.
    ///
    /// The test explicitly requests `snapshotProvider: "git"`, which
    /// `take_snapshot` honours via its short-circuit for `Git` (it skips
    /// capability detection and uses `GitProvider` directly) — so the test
    /// works regardless of whether AgentFS is also available on the host.
    #[tokio::test]
    async fn diff_emitted_after_second_file_edit() {
        let repo = create_git_repo(None).await.expect("git repo");
        let file_path = repo.path.join("foo.txt");
        fs::write(&file_path, "first line").unwrap();

        let session: Session = serde_json::from_value(json!({
            "id": "s1",
            "task": { "prompt": "demo" },
            "agent": {
                "agent": { "software": "Claude", "version": "latest" },
                "model": "sonnet"
            },
            "runtime": { "type": "local" },
            "workspace": { "snapshotProvider": "git", "mountPath": repo.path.to_string_lossy() },
            "vcs": { "repoUrl": null, "branch": null, "commit": null },
            "status": "running",
            "createdAt": "2026-01-01T00:00:00Z",
            "updatedAt": "2026-01-01T00:00:00Z",
            "links": { "self": "/sessions/s1", "events": "/sessions/s1/events", "logs": "/sessions/s1/logs" }
        }))
        .expect("session json");

        let ts = 1;
        let first_edit = SessionEvent::file_edit("foo.txt".into(), 1, 0, None, ts);
        let initial_result = create_snapshot(&session, &first_edit).await;
        let initial_debug = format!("{initial_result:#?}");
        let initial = initial_result.expect("snapshot").is_none();
        assert!(initial, "first snapshot should not emit diff");

        fs::write(&file_path, "second line\nmore").unwrap();
        let second_edit = SessionEvent::file_edit("foo.txt".into(), 1, 1, None, ts + 1);
        let second_result = create_snapshot(&session, &second_edit).await;
        let log_path = write_test_log(
            "diff-emitted-after-second-file-edit",
            &format!(
                "workspace={}\ninitial_result={initial_debug}\nprevious_snapshot={:#?}\nsecond_result={second_result:#?}\n",
                repo.path.display(),
                last_snapshot(&session.id)
            ),
        );
        let diff_event = second_result
            .unwrap_or_else(|err| {
                panic!("snapshot failed: {err:#}; full log: {}", log_path.display())
            })
            .unwrap_or_else(|| panic!("diff event missing; full log: {}", log_path.display()));

        let diff = match diff_event {
            SessionEvent::Diff(d) => d,
            _ => panic!("expected diff variant"),
        };

        assert_eq!(
            String::from_utf8_lossy(&diff.old_text.clone().expect("old text")),
            "first line",
            "full log: {}",
            log_path.display()
        );
        assert!(
            String::from_utf8_lossy(&diff.new_text.clone().expect("new text")).contains("second"),
            "full log: {}",
            log_path.display()
        );
        assert!(!diff.truncated, "full log: {}", log_path.display());
    }
}

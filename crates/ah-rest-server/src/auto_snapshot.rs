// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Automatic filesystem snapshot hooks.
//!
//! Milestone 6 requires taking a filesystem snapshot after every file edit and
//! after every terminal command execution. We reuse the same helper that backs
//! the `ah agent fs snapshot` CLI (`ah-snapshot-service::take_snapshot`) so the
//! logic lives in a lower-layer crate and can be shared by other entrypoints.

use ah_fs_snapshots::{SnapshotOptions, SnapshotProviderKind, SnapshotRef, provider_for_kind};
use ah_rest_api_contract::{
    ContinuousSnapshots, Session, SessionDiffEvent, SessionEvent, SessionToolStatus, WorkspaceInfo,
};
use ah_snapshot_service::{SnapshotRequest, delete_snapshot, take_snapshot};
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
    creator: SessionCreator,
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
    let Some(provider) = session_snapshot_provider(session, creator) else {
        debug!(
            session_id = %session.id,
            "Skipping auto snapshot: the session did not opt into continuous snapshots"
        );
        return Ok(None);
    };
    request.provider = provider;
    // Automatic snapshots are rollback points for a mutable session workspace,
    // not source-only checkpoints. New and ignored files must be retained so a
    // later diff or restore observes exactly what the agent observed.
    request.options = SnapshotOptions::all_files();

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
            SnapshotProviderKind::Zfs => {
                delete_snapshot(workspace, &snapshot).await?;
                deleted += 1;
            }
            SnapshotProviderKind::Btrfs => {
                let provider = provider_for_kind(workspace, snapshot.provider.clone())?;
                provider.delete_snapshot(&snapshot)?;
                deleted += 1;
            }
            // Git snapshots are commits in a provider-owned shadow repository,
            // while AgentHarborFS snapshots are reclaimed with their branch. Neither
            // provider exposes individual deletion through FsSnapshotProvider.
            SnapshotProviderKind::AgentHarborFs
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
                if let Err(err) = provider.release_readonly_mount(previous_snapshot, &mount) {
                    warn!(
                        error = %err,
                        snapshot_id = %previous_snapshot.id,
                        mount_path = %mount.display(),
                        "Failed to release previous snapshot mount after diff inspection"
                    );
                }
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

/// Who created a session, as the server's automatic per-event snapshots ask it
/// ([`session_snapshot_provider`]; `crate::models::InternalSession::creator`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionCreator {
    /// This server created the session from a request (a task, a session, a
    /// branch or sub-session it launches through its executor).
    Request,
    /// A launcher started the session and registered it (a direct launch, a
    /// `--branch` launch, an ACP launch), or nothing recorded who created it.
    Launch,
}

impl SessionCreator {
    /// `Request` when the session's record says this server created it from
    /// a request, `Launch` otherwise.
    #[must_use]
    pub fn of(created_from_request: bool) -> Self {
        if created_from_request {
            Self::Request
        } else {
            Self::Launch
        }
    }
}

/// The provider a session's automatic (per-event) snapshots use, or `None`
/// when the session takes none.
///
/// The rule (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Continuous
/// snapshots are opt-in"; the manager's reading of it, 2026-12-01): this
/// server takes automatic per-event snapshots only of a session it created
/// itself from a request ([`SessionCreator::Request`]), and only when the
/// session's workspace record says `continuousSnapshots: on`
/// ([`WorkspaceInfo::continuous_snapshots_on`]; the server records `on` when
/// the request names a provider, [`requested_continuous_snapshots`]).
///
/// - Every launch that records its own workspace (a direct ZFS/Btrfs or
///   AgentHarborFS launch, a `--branch` launch, an ACP launch in place or in a
///   clone at its own path) takes its continuous snapshots through its own
///   agent's snapshot hook when it opted in, so the server takes none of it:
///   its snapshots on top would double them.
/// - The opt-in is never inferred from `snapshotProvider`, which names the
///   provider that made the workspace, and a record without
///   `continuousSnapshots` is off.
/// - The agent the executor launches for a session the server created
///   records its own workspace afterwards; it keeps the server's opt-in
///   (a launcher writes its decision only where the record has none), and
///   the session stays the server's to snapshot.
///
/// For a session that takes them, `snapshotProvider` selects the provider;
/// one that names none leaves the choice to the snapshot service's
/// detection, and `disable` takes none.
pub fn session_snapshot_provider(
    session: &Session,
    creator: SessionCreator,
) -> Option<SnapshotProviderKind> {
    if creator != SessionCreator::Request || !session.workspace.continuous_snapshots_on() {
        return None;
    }
    let provider = session.workspace.snapshot_provider.trim();
    if provider.eq_ignore_ascii_case("disable") {
        return None;
    }
    Some(parse_named_snapshot_provider(provider).unwrap_or(SnapshotProviderKind::Auto))
}

/// The `continuousSnapshots` the server records for a session it creates from
/// a request whose workspace `snapshot_provider` is `snapshot_provider`: `on`
/// when it names a provider (`zfs`, `btrfs`, `agentharborfs`, `git`), `off`
/// for a working-copy mode (`isolated`, `in_place`, …), `auto`, `disable` or
/// nothing (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Continuous
/// snapshots are opt-in").
pub fn requested_continuous_snapshots(snapshot_provider: &str) -> ContinuousSnapshots {
    ContinuousSnapshots::from_opted_in(parse_named_snapshot_provider(snapshot_provider).is_some())
}

/// The `continuousSnapshots` the server records for a session it derives from
/// `parent` (a child, a branch or a template's copy) with `snapshot_provider`
/// as its own: `on` only when the parent's record says `on` and the
/// session's provider still names one, so a session never opts in where the
/// one it came from did not.
pub fn inherited_continuous_snapshots(
    parent: &WorkspaceInfo,
    snapshot_provider: &str,
) -> ContinuousSnapshots {
    ContinuousSnapshots::from_opted_in(
        parent.continuous_snapshots_on()
            && requested_continuous_snapshots(snapshot_provider) == ContinuousSnapshots::On,
    )
}

fn parse_named_snapshot_provider(value: &str) -> Option<SnapshotProviderKind> {
    match value.trim().to_ascii_lowercase().as_str() {
        "zfs" => Some(SnapshotProviderKind::Zfs),
        "btrfs" => Some(SnapshotProviderKind::Btrfs),
        "agentharborfs" | "agent_harbor_fs" | "agent-harbor-fs" => {
            Some(SnapshotProviderKind::AgentHarborFs)
        }
        "git" => Some(SnapshotProviderKind::Git),
        _ => None,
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
    use ah_process_output::ReliableOutput;
    use ah_repo::test_helpers::create_git_repo;
    use ah_rest_api_contract::{Session, SessionEvent};
    use serde_json::json;
    use std::{
        fs,
        io::Write,
        process::{Command, Output},
        sync::atomic::{AtomicU64, Ordering},
    };
    use tokio::time::{Duration, timeout};

    static AUTO_SNAPSHOT_TEST_LOG_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    fn write_test_log(test_name: &str, body: &str) -> PathBuf {
        use std::time::{SystemTime, UNIX_EPOCH};

        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before UNIX_EPOCH")
            .as_nanos();
        let log_dir =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-rest-server");
        fs::create_dir_all(&log_dir).expect("create auto-snapshot test log directory");
        let sequence = AUTO_SNAPSHOT_TEST_LOG_SEQUENCE.fetch_add(1, Ordering::Relaxed);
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
                    "create unique auto-snapshot test log {}: {err}",
                    log_path.display()
                )
            });
        log.write_all(body.as_bytes()).unwrap_or_else(|err| {
            panic!(
                "initialize auto-snapshot test log {}: {err}",
                log_path.display()
            )
        });
        log_path
    }

    fn append_test_log(log_path: &Path, body: &str) {
        let mut log = fs::OpenOptions::new().append(true).open(log_path).unwrap_or_else(|err| {
            panic!("open auto-snapshot test log {}: {err}", log_path.display())
        });
        writeln!(log, "{body}").unwrap_or_else(|err| {
            panic!(
                "append auto-snapshot test log {}: {err}",
                log_path.display()
            )
        });
    }

    fn run_git(repo: &Path, args: &[&str], log_path: &Path) -> Output {
        let output = Command::new("git")
            .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
            .args(args)
            .current_dir(repo)
            .env("GIT_TERMINAL_PROMPT", "0")
            .reliable_output()
            .unwrap_or_else(|err| {
                panic!(
                    "failed to execute git {args:?}: {err}; full log: {}",
                    log_path.display()
                )
            });
        append_test_log(
            log_path,
            &format!(
                "git_args={args:?}\ngit_status={}\ngit_stdout={}\ngit_stderr={}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        );
        assert!(
            output.status.success(),
            "git {args:?} failed; full log: {}",
            log_path.display()
        );
        output
    }

    fn test_session(session_id: &str, workspace: &Path, log_path: &Path) -> Session {
        serde_json::from_value(json!({
            "id": session_id,
            "task": { "prompt": "demo" },
            "agent": {
                "agent": { "software": "Claude", "version": "latest" },
                "model": "sonnet"
            },
            "runtime": { "type": "local" },
            "workspace": {
                "snapshotProvider": "git",
                "mountPath": workspace,
                "continuousSnapshots": "on"
            },
            "vcs": { "repoUrl": null, "branch": null, "commit": null },
            "status": "running",
            "createdAt": "2026-01-01T00:00:00Z",
            "updatedAt": "2026-01-01T00:00:00Z",
            "links": {
                "self": format!("/sessions/{session_id}"),
                "events": format!("/sessions/{session_id}/events"),
                "logs": format!("/sessions/{session_id}/logs")
            }
        }))
        .unwrap_or_else(|err| {
            panic!(
                "deserialize test session: {err}; full log: {}",
                log_path.display()
            )
        })
    }

    struct TestSessionStateGuard {
        session_id: String,
    }

    impl TestSessionStateGuard {
        fn new(session_id: &str, log_path: &Path) -> Self {
            assert!(
                !snapshot_state()
                    .lock()
                    .expect("snapshot state poisoned")
                    .contains_key(session_id),
                "test session state was not isolated; full log: {}",
                log_path.display()
            );
            Self {
                session_id: session_id.to_string(),
            }
        }
    }

    impl Drop for TestSessionStateGuard {
        fn drop(&mut self) {
            let mut state =
                snapshot_state().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            state.remove(&self.session_id);
        }
    }

    fn snapshot_contents(
        workspace: &Path,
        snapshot: &SnapshotRef,
        relative_path: &Path,
        log_path: &Path,
    ) -> (Option<Vec<u8>>, PathBuf) {
        let provider =
            provider_for_kind(workspace, snapshot.provider.clone()).unwrap_or_else(|err| {
                panic!(
                    "select provider for snapshot {}: {err}; full log: {}",
                    snapshot.id,
                    log_path.display()
                )
            });
        let mount = provider.mount_readonly(snapshot).unwrap_or_else(|err| {
            panic!(
                "mount snapshot {}: {err}; full log: {}",
                snapshot.id,
                log_path.display()
            )
        });
        // The snapshot's own shadow repository: the readonly worktrees
        // registered there are this test's alone (see
        // `assert_no_test_readonly_mounts`).
        let shadow_repo =
            snapshot.meta.get("shadow_repo").map(PathBuf::from).unwrap_or_else(|| {
                panic!(
                    "snapshot {} names no shadow repository; full log: {}",
                    snapshot.id,
                    log_path.display()
                )
            });
        let candidate = mount.join(relative_path);
        let contents = fs::read(&candidate);
        let cleanup = provider.release_readonly_mount(snapshot, &mount);
        append_test_log(
            log_path,
            &format!(
                "snapshot_id={}\nsnapshot_path={}\nsnapshot_contents={contents:?}\nmount_cleanup={cleanup:?}",
                snapshot.id,
                candidate.display()
            ),
        );
        cleanup.unwrap_or_else(|err| {
            panic!(
                "clean read-only snapshot mount {}: {err}; full log: {}",
                mount.display(),
                log_path.display()
            )
        });
        assert!(
            !mount.exists(),
            "read-only snapshot mount was leaked at {}; full log: {}",
            mount.display(),
            log_path.display()
        );
        let contents = match contents {
            Ok(contents) => Some(contents),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => panic!(
                "read snapshot path {}: {err}; full log: {}",
                candidate.display(),
                log_path.display()
            ),
        };
        (contents, shadow_repo)
    }

    /// Require that no readonly worktree of the test's snapshots is left on
    /// disk.
    ///
    /// Readonly worktrees live in the user-wide `git-worktrees` cache, which
    /// every test of this process (a plain `cargo test` runs them all in one)
    /// and every other process on the machine shares, and their names carry
    /// only the process id. A sibling test's in-flight diff mount is not this
    /// test's leak, so the worktrees are found where Git registers them: in the
    /// shadow repository of this test's own workspace.
    fn assert_no_test_readonly_mounts(shadow_repo: &Path, log_path: &Path) {
        let output = Command::new("git")
            .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
            .args(["worktree", "list", "--porcelain"])
            .current_dir(shadow_repo)
            .env("GIT_TERMINAL_PROMPT", "0")
            .reliable_output()
            .unwrap_or_else(|err| {
                panic!(
                    "list the worktrees of {}: {err}; full log: {}",
                    shadow_repo.display(),
                    log_path.display()
                )
            });
        assert!(
            output.status.success(),
            "list the worktrees of {}: {}; full log: {}",
            shadow_repo.display(),
            String::from_utf8_lossy(&output.stderr),
            log_path.display()
        );
        let listing = String::from_utf8_lossy(&output.stdout);
        let leaked: Vec<PathBuf> = listing
            .lines()
            .filter_map(|line| line.strip_prefix("worktree "))
            .map(PathBuf::from)
            .filter(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().ends_with("_readonly"))
                    && path.exists()
            })
            .collect();
        append_test_log(
            log_path,
            &format!(
                "shadow_worktrees={listing}
leaked_readonly_mounts={leaked:?}"
            ),
        );
        assert!(
            leaked.is_empty(),
            "automatic diff inspection leaked read-only Git worktrees: {leaked:?}; full log: {}",
            log_path.display()
        );
    }

    async fn cleanup_test_session(session_id: &str, workspace: &Path, log_path: &Path) {
        let cleanup = cleanup_session_snapshots(session_id, workspace).await;
        append_test_log(log_path, &format!("session_cleanup={cleanup:?}"));
        assert_eq!(
            cleanup.unwrap_or_else(|err| {
                panic!(
                    "clean test session snapshots: {err:#}; full log: {}",
                    log_path.display()
                )
            }),
            0,
            "Git snapshots should not report provider-level deletions; full log: {}",
            log_path.display()
        );
        assert!(
            last_snapshot(session_id).is_none(),
            "test session retained its last snapshot after cleanup; full log: {}",
            log_path.display()
        );
    }

    fn expect_diff(event: Option<SessionEvent>, log_path: &Path) -> SessionDiffEvent {
        match event {
            Some(SessionEvent::Diff(diff)) => diff,
            Some(other) => panic!(
                "expected diff event, got {other:?}; full log: {}",
                log_path.display()
            ),
            None => panic!("diff event missing; full log: {}", log_path.display()),
        }
    }

    /// A session takes automatic snapshots only when its record says
    /// `continuousSnapshots: on` (`specs/FS-Snapshots/FS-Snapshots-Overview.md`
    /// § "Continuous snapshots are opt-in"). The recorded `snapshotProvider`
    /// never decides: with the key `off` or absent, a record naming any
    /// provider — the one an `auto` launch resolved to included — takes none.
    /// With it `on`, the provider selects the snapshot provider, and one that
    /// names none leaves the choice to detection.
    #[test]
    #[serial_test::parallel(env)]
    fn automatic_snapshots_follow_the_recorded_opt_in_never_the_provider() {
        let log_path = write_test_log(
            "automatic_snapshots_follow_the_recorded_opt_in_never_the_provider",
            "REST auto-snapshot opt-in\n",
        );
        for (provider, when_on) in [
            ("zfs", Some(SnapshotProviderKind::Zfs)),
            ("ZFS", Some(SnapshotProviderKind::Zfs)),
            ("btrfs", Some(SnapshotProviderKind::Btrfs)),
            ("git", Some(SnapshotProviderKind::Git)),
            ("agentharborfs", Some(SnapshotProviderKind::AgentHarborFs)),
            ("in_place", Some(SnapshotProviderKind::Auto)),
            ("isolated", Some(SnapshotProviderKind::Auto)),
            ("", Some(SnapshotProviderKind::Auto)),
            ("disable", None),
        ] {
            let mut session = test_session("opt-in", Path::new("/w"), &log_path);
            session.workspace.snapshot_provider = provider.to_string();
            for (recorded, expected) in [
                (None, None),
                (Some(ContinuousSnapshots::Off), None),
                (Some(ContinuousSnapshots::On), when_on.clone()),
            ] {
                session.workspace.continuous_snapshots = recorded;
                assert_eq!(
                    session_snapshot_provider(&session, SessionCreator::Request),
                    expected,
                    "{provider:?} recorded {recorded:?}; full log: {}",
                    log_path.display()
                );
            }
        }
    }

    /// A record read back from the database: no `continuousSnapshots` key, or
    /// one that is neither `on` nor `off`, is off and leaves the rest of the
    /// record readable.
    #[test]
    #[serial_test::parallel(env)]
    fn a_record_without_the_opt_in_key_takes_no_automatic_snapshots() {
        for (record, expected) in [
            (
                json!({ "snapshotProvider": "zfs", "mountPath": "/w" }),
                None,
            ),
            (
                json!({ "snapshotProvider": "zfs", "mountPath": "/w", "continuousSnapshots": "maybe" }),
                None,
            ),
            (
                json!({ "snapshotProvider": "zfs", "mountPath": "/w", "continuousSnapshots": 1 }),
                None,
            ),
            (
                json!({ "snapshotProvider": "zfs", "mountPath": "/w", "continuousSnapshots": "off" }),
                Some(ContinuousSnapshots::Off),
            ),
            (
                json!({ "snapshotProvider": "zfs", "mountPath": "/w", "continuousSnapshots": "on" }),
                Some(ContinuousSnapshots::On),
            ),
        ] {
            let workspace: WorkspaceInfo =
                serde_json::from_value(record.clone()).expect("the record stays readable");
            assert_eq!(workspace.snapshot_provider, "zfs", "{record}");
            assert_eq!(workspace.continuous_snapshots, expected, "{record}");
        }
    }

    /// What the server records for a session it creates from a request: `on`
    /// only when the request names a provider in `snapshot_provider`. The
    /// defaults the task handlers store (`isolated`, `in_place`), `auto`,
    /// `disable` and nothing are off. A derived session opts in only where
    /// the one it came from did.
    #[test]
    #[serial_test::parallel(env)]
    fn a_request_opts_in_by_naming_a_provider() {
        for (value, expected) in [
            ("isolated", ContinuousSnapshots::Off),
            ("in_place", ContinuousSnapshots::Off),
            ("in-place", ContinuousSnapshots::Off),
            ("overlay_interpose", ContinuousSnapshots::Off),
            ("", ContinuousSnapshots::Off),
            ("auto", ContinuousSnapshots::Off),
            ("disable", ContinuousSnapshots::Off),
            ("git", ContinuousSnapshots::On),
            ("ZFS", ContinuousSnapshots::On),
            ("btrfs", ContinuousSnapshots::On),
            ("agentharborfs", ContinuousSnapshots::On),
        ] {
            assert_eq!(requested_continuous_snapshots(value), expected, "{value:?}");
        }
        let log_path = write_test_log(
            "a_request_opts_in_by_naming_a_provider",
            "REST auto-snapshot inheritance\n",
        );
        let mut parent = test_session("parent", Path::new("/w"), &log_path).workspace;
        assert_eq!(
            inherited_continuous_snapshots(&parent, "git"),
            ContinuousSnapshots::On
        );
        assert_eq!(
            inherited_continuous_snapshots(&parent, "in_place"),
            ContinuousSnapshots::Off,
            "a child that runs in place takes none"
        );
        for recorded in [None, Some(ContinuousSnapshots::Off)] {
            parent.continuous_snapshots = recorded;
            assert_eq!(
                inherited_continuous_snapshots(&parent, "git"),
                ContinuousSnapshots::Off,
                "a parent recorded {recorded:?} passes on no opt-in"
            );
        }
    }

    /// Only a session this server created from a request takes automatic
    /// snapshots. A session a launcher recorded takes none even recorded
    /// `on`, whatever its workspace: a direct ZFS/Btrfs clone bound over its
    /// source path, a ZFS clone at its own path, a direct AgentHarborFS
    /// branch, an ACP launch in place, a `--branch` launch's branch. Its own
    /// hook takes its continuous snapshots. The same records created from a
    /// request take them when `on`.
    #[test]
    #[serial_test::parallel(env)]
    fn only_a_session_created_from_a_request_takes_automatic_snapshots() {
        let log_path = write_test_log(
            "only_a_session_created_from_a_request_takes_automatic_snapshots",
            "REST auto-snapshot creator rule\n",
        );
        let bound = |clone_path: &str| {
            Some(ah_rest_api_contract::BoundClone {
                clone_path: clone_path.to_string(),
                dataset: "pool/w-ah_branch_x".to_string(),
            })
        };
        // (what the launch recorded, provider, mountPath, bound clone, transport, expected kind)
        let cases = [
            (
                "direct ZFS clone bound over its source",
                "zfs",
                "/w/repo",
                bound("/tmp/ah-zfs-clones/pool-w-ah_branch_x"),
                None,
                SnapshotProviderKind::Zfs,
            ),
            (
                "ZFS clone at its own path",
                "zfs",
                "/w/clone",
                bound("/w/clone"),
                None,
                SnapshotProviderKind::Zfs,
            ),
            (
                "direct AgentHarborFS branch",
                "agentharborfs",
                "/run/user/1000/agentharborfs-d2d91b8d/branches/b1",
                None,
                Some("fuse"),
                SnapshotProviderKind::AgentHarborFs,
            ),
            (
                "ACP launch in place",
                "in_place",
                "/w/repo",
                None,
                None,
                SnapshotProviderKind::Auto,
            ),
            (
                "--branch launch",
                "btrfs",
                "/w/branch",
                None,
                None,
                SnapshotProviderKind::Btrfs,
            ),
        ];
        for (what, provider, mount_path, bound_clone, transport, kind) in cases {
            let mut session = test_session("creator", Path::new(mount_path), &log_path);
            session.workspace.snapshot_provider = provider.to_string();
            session.workspace.bound_clone = bound_clone;
            session.workspace.transport = transport.map(str::to_string);
            session.workspace.continuous_snapshots = Some(ContinuousSnapshots::On);
            assert_eq!(
                session_snapshot_provider(&session, SessionCreator::Launch),
                None,
                "{what}, recorded on by its launch: none; full log: {}",
                log_path.display()
            );
            assert_eq!(
                session_snapshot_provider(&session, SessionCreator::Request),
                Some(kind),
                "{what}, created from a request and on; full log: {}",
                log_path.display()
            );
            session.workspace.continuous_snapshots = Some(ContinuousSnapshots::Off);
            assert_eq!(
                session_snapshot_provider(&session, SessionCreator::Request),
                None,
                "{what}, created from a request but off; full log: {}",
                log_path.display()
            );
        }
        assert_eq!(SessionCreator::of(true), SessionCreator::Request);
        assert_eq!(SessionCreator::of(false), SessionCreator::Launch);
    }

    /// The end of `create_snapshot` that the opt-in governs: a completed tool
    /// event on a session recorded `off`, or with no record of the opt-in,
    /// takes no snapshot of its workspace; the same event on a session
    /// recorded `on` takes one. Runs the real Git provider in a temporary
    /// repository.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_session_recorded_off_or_absent_gets_no_per_event_snapshot() {
        let log_path = write_test_log(
            "a_session_recorded_off_or_absent_gets_no_per_event_snapshot",
            "REST per-event snapshots follow the recorded opt-in\n",
        );
        let repo = create_git_repo(None).await.unwrap_or_else(|err| {
            panic!(
                "create Git repository: {err:#}; full log: {}",
                log_path.display()
            )
        });
        append_test_log(&log_path, &format!("workspace={}", repo.path.display()));
        fs::write(repo.path.join("foo.txt"), "edited").unwrap_or_else(|err| {
            panic!(
                "write the edited file: {err}; full log: {}",
                log_path.display()
            )
        });
        let event = SessionEvent::file_edit("foo.txt".into(), 1, 0, None, 1);
        assert!(
            should_snapshot(&event),
            "vacuity: the event is one that snapshots"
        );
        for (index, recorded) in [None, Some(ContinuousSnapshots::Off)].into_iter().enumerate() {
            let session_id = format!(
                "per-event-off-{index}-{}",
                ah_fs_snapshots::generate_unique_id()
            );
            let _guard = TestSessionStateGuard::new(&session_id, &log_path);
            let mut session = test_session(&session_id, &repo.path, &log_path);
            session.workspace.continuous_snapshots = recorded;
            let result = create_snapshot(&session, SessionCreator::Request, &event).await;
            append_test_log(&log_path, &format!("recorded {recorded:?}: {result:#?}"));
            assert!(
                matches!(result, Ok(None)) && last_snapshot(&session_id).is_none(),
                "recorded {recorded:?}: no per-event snapshot; full log: {}",
                log_path.display()
            );
        }
        // A session a launcher recorded `on` takes none: its own hook does.
        let launched_id = format!(
            "per-event-launch-on-{}",
            ah_fs_snapshots::generate_unique_id()
        );
        let _launched_guard = TestSessionStateGuard::new(&launched_id, &log_path);
        let launched = test_session(&launched_id, &repo.path, &log_path);
        let result = create_snapshot(&launched, SessionCreator::Launch, &event).await;
        append_test_log(&log_path, &format!("launch-recorded on: {result:#?}"));
        assert!(
            matches!(result, Ok(None)) && last_snapshot(&launched_id).is_none(),
            "a launch-recorded session recorded on: no per-event snapshot; full log: {}",
            log_path.display()
        );
        let session_id = format!("per-event-on-{}", ah_fs_snapshots::generate_unique_id());
        let _guard = TestSessionStateGuard::new(&session_id, &log_path);
        let session = test_session(&session_id, &repo.path, &log_path);
        assert!(
            session.workspace.continuous_snapshots_on(),
            "vacuity: recorded on"
        );
        let result = create_snapshot(&session, SessionCreator::Request, &event).await;
        append_test_log(&log_path, &format!("recorded on: {result:#?}"));
        assert!(
            result.is_ok() && last_snapshot(&session_id).is_some(),
            "recorded on: a per-event snapshot is taken; full log: {}",
            log_path.display()
        );
        cleanup_test_session(&session_id, &repo.path, &log_path).await;
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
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

    /// Verifies a newly-created file survives the first automatic snapshot and
    /// becomes the old side of the next edit's diff.
    ///
    /// The test explicitly requests `snapshotProvider: "git"`, which
    /// `take_snapshot` honours via its short-circuit for `Git` (it skips
    /// capability detection and uses `GitProvider` directly) — so the test
    /// works regardless of whether AgentHarborFS is also available on the host.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn automatic_snapshot_diff_captures_new_untracked_file() {
        let session_id = format!(
            "auto-snapshot-untracked-{}",
            ah_fs_snapshots::generate_unique_id()
        );
        let log_path = write_test_log(
            "automatic-snapshot-diff-captures-new-untracked-file",
            &format!("session_id={session_id}\n"),
        );
        let _state_guard = TestSessionStateGuard::new(&session_id, &log_path);
        let repo = create_git_repo(None).await.unwrap_or_else(|err| {
            panic!(
                "create Git repository: {err:#}; full log: {}",
                log_path.display()
            )
        });
        append_test_log(&log_path, &format!("workspace={}", repo.path.display()));
        let file_path = repo.path.join("foo.txt");
        fs::write(&file_path, "first line").unwrap_or_else(|err| {
            panic!(
                "write first untracked file version: {err}; full log: {}",
                log_path.display()
            )
        });
        let session = test_session(&session_id, &repo.path, &log_path);

        let ts = 1;
        let first_edit = SessionEvent::file_edit("foo.txt".into(), 1, 0, None, ts);
        let initial_result = create_snapshot(&session, SessionCreator::Request, &first_edit).await;
        append_test_log(&log_path, &format!("initial_result={initial_result:#?}"));
        assert!(
            initial_result
                .unwrap_or_else(|err| {
                    panic!(
                        "initial snapshot failed: {err:#}; full log: {}",
                        log_path.display()
                    )
                })
                .is_none(),
            "first snapshot should not emit diff; full log: {}",
            log_path.display()
        );

        let first_snapshot = last_snapshot(&session.id).unwrap_or_else(|| {
            panic!(
                "initial automatic snapshot missing; full log: {}",
                log_path.display()
            )
        });
        let (first_contents, shadow_repo) =
            snapshot_contents(&repo.path, &first_snapshot, Path::new("foo.txt"), &log_path);
        assert_eq!(
            first_contents.as_deref(),
            Some(b"first line".as_slice()),
            "automatic snapshot omitted the new untracked file; full log: {}",
            log_path.display()
        );

        fs::write(&file_path, "second line\nmore").unwrap_or_else(|err| {
            panic!(
                "write second untracked file version: {err}; full log: {}",
                log_path.display()
            )
        });
        let second_edit = SessionEvent::file_edit("foo.txt".into(), 1, 1, None, ts + 1);
        let second_result = create_snapshot(&session, SessionCreator::Request, &second_edit).await;
        append_test_log(&log_path, &format!("second_result={second_result:#?}"));
        let diff = expect_diff(
            second_result.unwrap_or_else(|err| {
                panic!("snapshot failed: {err:#}; full log: {}", log_path.display())
            }),
            &log_path,
        );

        assert_eq!(
            String::from_utf8_lossy(diff.old_text.as_deref().unwrap_or_else(|| {
                panic!("old text missing; full log: {}", log_path.display())
            })),
            "first line",
            "full log: {}",
            log_path.display()
        );
        assert_eq!(
            String::from_utf8_lossy(diff.new_text.as_deref().unwrap_or_else(|| {
                panic!("new text missing; full log: {}", log_path.display())
            })),
            "second line\nmore",
            "full log: {}",
            log_path.display()
        );
        assert!(!diff.truncated, "full log: {}", log_path.display());
        assert_no_test_readonly_mounts(&shadow_repo, &log_path);
        cleanup_test_session(&session.id, &repo.path, &log_path).await;
    }

    /// Ordinary source-state requests stay tracked-only, while automatic
    /// snapshots override that policy and retain ignored mutable state.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn automatic_snapshot_diff_captures_ignored_file_without_changing_default_scope() {
        let session_id = format!(
            "auto-snapshot-ignored-{}",
            ah_fs_snapshots::generate_unique_id()
        );
        let log_path = write_test_log(
            "automatic-snapshot-diff-captures-ignored-file",
            &format!("session_id={session_id}\n"),
        );
        let _state_guard = TestSessionStateGuard::new(&session_id, &log_path);
        let repo = create_git_repo(None).await.unwrap_or_else(|err| {
            panic!(
                "create Git repository: {err:#}; full log: {}",
                log_path.display()
            )
        });
        append_test_log(&log_path, &format!("workspace={}", repo.path.display()));

        fs::write(repo.path.join(".gitignore"), "ignored/\n").unwrap_or_else(|err| {
            panic!(
                "write ignore rules: {err}; full log: {}",
                log_path.display()
            )
        });
        run_git(&repo.path, &["add", ".gitignore"], &log_path);
        run_git(
            &repo.path,
            &["commit", "--quiet", "-m", "ignore mutable test state"],
            &log_path,
        );

        let ignored_path = Path::new("ignored/state.txt");
        let ignored_file = repo.path.join(ignored_path);
        fs::create_dir_all(ignored_file.parent().expect("ignored file parent")).unwrap_or_else(
            |err| {
                panic!(
                    "create ignored directory: {err}; full log: {}",
                    log_path.display()
                )
            },
        );
        fs::write(&ignored_file, "ignored before").unwrap_or_else(|err| {
            panic!(
                "write ignored file: {err}; full log: {}",
                log_path.display()
            )
        });
        run_git(
            &repo.path,
            &["check-ignore", "--quiet", "ignored/state.txt"],
            &log_path,
        );

        let mut ordinary_request = SnapshotRequest::from_workspace(&repo.path);
        ordinary_request.provider = SnapshotProviderKind::Git;
        ordinary_request.recorder_socket = None;
        assert_eq!(
            ordinary_request.options,
            SnapshotOptions::default(),
            "ordinary requests must retain provider-default scope; full log: {}",
            log_path.display()
        );
        let ordinary_snapshot = take_snapshot(ordinary_request)
            .await
            .unwrap_or_else(|err| {
                panic!(
                    "ordinary snapshot failed: {err:#}; full log: {}",
                    log_path.display()
                )
            })
            .snapshot;
        let (ordinary_contents, _) =
            snapshot_contents(&repo.path, &ordinary_snapshot, ignored_path, &log_path);
        assert_eq!(
            ordinary_contents,
            None,
            "provider-default snapshot unexpectedly captured ignored state; full log: {}",
            log_path.display()
        );

        let session = test_session(&session_id, &repo.path, &log_path);
        let first_edit =
            SessionEvent::file_edit(ignored_path.to_string_lossy().into_owned(), 1, 0, None, 1);
        let first_result = create_snapshot(&session, SessionCreator::Request, &first_edit).await;
        append_test_log(&log_path, &format!("first_result={first_result:#?}"));
        assert!(
            first_result
                .unwrap_or_else(|err| {
                    panic!(
                        "initial automatic snapshot failed: {err:#}; full log: {}",
                        log_path.display()
                    )
                })
                .is_none(),
            "first automatic snapshot should not emit a diff; full log: {}",
            log_path.display()
        );
        let first_snapshot = last_snapshot(&session.id).unwrap_or_else(|| {
            panic!(
                "initial automatic snapshot missing; full log: {}",
                log_path.display()
            )
        });
        let (first_contents, shadow_repo) =
            snapshot_contents(&repo.path, &first_snapshot, ignored_path, &log_path);
        assert_eq!(
            first_contents.as_deref(),
            Some(b"ignored before".as_slice()),
            "automatic snapshot omitted ignored state; full log: {}",
            log_path.display()
        );

        fs::write(&ignored_file, "ignored after").unwrap_or_else(|err| {
            panic!(
                "update ignored file: {err}; full log: {}",
                log_path.display()
            )
        });
        let second_edit =
            SessionEvent::file_edit(ignored_path.to_string_lossy().into_owned(), 1, 1, None, 2);
        let second_result = create_snapshot(&session, SessionCreator::Request, &second_edit).await;
        append_test_log(&log_path, &format!("second_result={second_result:#?}"));
        let diff = expect_diff(
            second_result.unwrap_or_else(|err| {
                panic!(
                    "second automatic snapshot failed: {err:#}; full log: {}",
                    log_path.display()
                )
            }),
            &log_path,
        );
        assert_eq!(
            diff.old_text.as_deref(),
            Some(b"ignored before".as_slice()),
            "ignored state was missing from the previous automatic snapshot; full log: {}",
            log_path.display()
        );
        assert_eq!(
            diff.new_text.as_deref(),
            Some(b"ignored after".as_slice()),
            "ignored state diff has the wrong new content; full log: {}",
            log_path.display()
        );
        assert!(!diff.truncated, "full log: {}", log_path.display());
        assert_no_test_readonly_mounts(&shadow_repo, &log_path);
        cleanup_test_session(&session.id, &repo.path, &log_path).await;
    }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Recorder-side native session-file ingestion (FM1: Recorder → EventFusionBuffer).
//!
//! The passthrough recorder (`ah agent record`) owns the agent's PTY child, so it
//! is the correct place to watch the agent's *native* session file (codex rollout
//! JSONL, claude JSONL, …) and feed the parsed [`SessionFileEvent`]s into the
//! recorder's [`EventFusionBuffer`](../../../ah_recorder/event_fusion) — exactly
//! the pipeline `specs/Public/AHR-Event-Fusion.md` describes (source #4, the
//! session file watcher).
//!
//! Unlike the REST executor's watcher wiring
//! (`crates/ah-rest-server/src/executor.rs`), which assumes the AH-managed
//! devcontainer home layout (`$AH_HOME/.agent-harbor/agents/<name>/…`), the
//! recorder discovers the session file from the **child agent's own
//! environment** — the `--env KEY=VALUE` overrides the recorder applies to the
//! PTY child. So we honour each agent's native config-home variable
//! (`CODEX_HOME`, `CLAUDE_CONFIG_DIR`, …) first, then a plain `HOME`-based native
//! layout, then the AH-managed layout as a final fallback. All candidate roots
//! are polled, so whichever layout the launcher chose is found.
//!
//! [`SessionFileEvent`]: crate::session_watchers::SessionFileEvent

use std::collections::{HashMap, HashSet};
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ah_core::observed_events::AgentType;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use crate::session_watchers::{
    ClaudeCodeSessionWatcher, CodexSessionWatcher, GooseSessionWatcher, GrokSessionWatcher,
    OpenCodeSessionWatcher, SessionFileEvent, SessionFileWatcher,
};

/// Poll interval while waiting for the agent's native session file to appear.
const DISCOVERY_POLL_INTERVAL: Duration = Duration::from_millis(150);

/// Files present before the recorded child starts, with enough identity to
/// distinguish untouched history from a resumed session that begins changing.
///
/// A recorder must not start one persistent watcher per historical session.
/// Large Codex homes can contain thousands of rollout files; opening all of
/// them exhausts the recorder's descriptor limit and takes down unrelated IPC
/// listeners. Only files absent from this baseline, or files whose state later
/// changes, can belong to the current recording.
#[derive(Clone, Debug, Default)]
pub struct NativeSessionWatchBaseline {
    files: HashMap<PathBuf, NativeSessionFileState>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct NativeSessionFileState {
    len: u64,
    modified: Option<std::time::SystemTime>,
    identity: NativeSessionFileIdentity,
}

/// Filesystem-assigned identity of a session file, used *only* for equality:
/// an inequality means the path now names a different byte stream (log
/// rotation / atomic replace) rather than an appended-to one. `len` and
/// `modified` are deliberately kept out of it — a rotation can reproduce both.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct NativeSessionFileIdentity {
    primary: u64,
    secondary: u64,
}

impl NativeSessionFileState {
    /// The path is required in addition to the metadata because the Windows
    /// identity can only be obtained from an open handle (see
    /// [`native_session_file_identity`]).
    fn from_path_and_metadata(path: &Path, metadata: &Metadata) -> Self {
        Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            identity: native_session_file_identity(path, metadata),
        }
    }
}

#[cfg(unix)]
fn native_session_file_identity(_path: &Path, metadata: &Metadata) -> NativeSessionFileIdentity {
    use std::os::unix::fs::MetadataExt as _;

    // `(st_dev, st_ino)` is already carried by the `stat` we performed, so no
    // extra syscall is needed here.
    NativeSessionFileIdentity {
        primary: metadata.dev(),
        secondary: metadata.ino(),
    }
}

/// Windows counterpart of `(st_dev, st_ino)`:
/// `(dwVolumeSerialNumber, nFileIndexHigh:nFileIndexLow)` from
/// [`GetFileInformationByHandle`].
///
/// # Why the raw Win32 call instead of `std::os::windows::fs::MetadataExt`
///
/// `MetadataExt::volume_serial_number()` and `MetadataExt::file_index()` expose
/// exactly these fields, but both are nightly-only behind the
/// `windows_by_handle` library feature (tracking issue
/// <https://github.com/rust-lang/rust/issues/63010>, open since 2019 — they
/// return `None` unless the `Metadata` came from an open handle, which
/// `std::fs::metadata` does not guarantee). Using them makes the whole crate
/// fail to compile on stable with `error[E0658]`. Do **not** "simplify" this
/// back to `MetadataExt`; go through the documented Win32 API instead.
/// <https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getfileinformationbyhandle>
///
/// The handle is opened with zero desired access (metadata query only, so no
/// read permission is required) and `FILE_FLAG_BACKUP_SEMANTICS`, which is what
/// permits opening directories as well as regular files. `std`'s default share
/// mode (read | write | delete) is kept so the observed agent can still rotate
/// or delete the file while we look at it.
///
/// On any failure we fall back to a zeroed identity, which reproduces the
/// previous `unwrap_or_default()` behaviour exactly.
#[cfg(windows)]
fn native_session_file_identity(path: &Path, _metadata: &Metadata) -> NativeSessionFileIdentity {
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::AsRawHandle as _;

    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, GetFileInformationByHandle,
    };

    let Ok(file) = std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path)
    else {
        return NativeSessionFileIdentity::default();
    };

    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `file` owns the handle and outlives the call, and `info` is a
    // live, correctly sized, properly aligned out-parameter.
    let queried =
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle() as isize), &raw mut info) };
    if queried.is_err() {
        return NativeSessionFileIdentity::default();
    }

    NativeSessionFileIdentity {
        primary: u64::from(info.dwVolumeSerialNumber),
        secondary: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    }
}

#[cfg(not(any(unix, windows)))]
fn native_session_file_identity(_path: &Path, metadata: &Metadata) -> NativeSessionFileIdentity {
    let created = metadata
        .created()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok());
    NativeSessionFileIdentity {
        primary: created.map(|duration| duration.as_secs()).unwrap_or_default(),
        secondary: created.map(|duration| u64::from(duration.subsec_nanos())).unwrap_or_default(),
    }
}

fn minimum_forwarded_offset(
    agent: &AgentType,
    previous: &NativeSessionFileState,
    current: &NativeSessionFileState,
) -> u64 {
    // OpenCode's SQLite and multi-file watchers expose a logical event index,
    // not a byte position in the database/session metadata file. Comparing that
    // index with Metadata::len() would suppress every event from a resumed
    // store. Its watcher performs its own seen-event tracking, so retain that
    // native cursor domain. The append-only JSONL watchers use byte offsets.
    if matches!(agent, AgentType::OpenCode) || current.identity != previous.identity {
        0
    } else if current.len >= previous.len {
        previous.len
    } else {
        0
    }
}

/// Whether the recorder knows how to watch a native session file for this agent.
pub fn agent_has_recorder_session_watcher(agent: &AgentType) -> bool {
    matches!(
        agent,
        AgentType::ClaudeCode
            | AgentType::Codex
            | AgentType::Goose
            | AgentType::OpenCode
            | AgentType::Grok
    )
}

/// Look up an environment value from the recorder's `--env KEY=VALUE` overrides,
/// falling back to the recorder process's own environment.
fn env_lookup(env: &[(String, String)], key: &str) -> Option<String> {
    env.iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.clone())
        .or_else(|| std::env::var(key).ok())
        .filter(|v| !v.trim().is_empty())
}

fn home_dir(env: &[(String, String)]) -> Option<PathBuf> {
    env_lookup(env, "HOME")
        .or_else(|| env_lookup(env, "USERPROFILE"))
        .map(PathBuf::from)
}

/// AH-managed native home (`$AH_HOME|$HOME/.agent-harbor/agents/<name>`), matching
/// the REST executor's `native_agent_home_dir`.
fn ah_managed_native_home(agent: &AgentType, env: &[(String, String)]) -> Option<PathBuf> {
    let base = env_lookup(env, "AH_HOME")
        .map(PathBuf::from)
        .or_else(|| home_dir(env).map(|home| home.join(".agent-harbor")))?;
    let name = match agent {
        AgentType::ClaudeCode => "claude",
        AgentType::Codex => "codex",
        AgentType::Goose => "goose",
        AgentType::OpenCode => "opencode",
        AgentType::Grok => "grok",
        _ => return None,
    };
    Some(base.join("agents").join(name))
}

/// All candidate native session-file watch roots for `agent`, derived from the
/// child agent's environment. Ordered by preference; duplicates removed.
pub fn native_session_watch_roots(agent: &AgentType, env: &[(String, String)]) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut push = |p: Option<PathBuf>| {
        if let Some(p) = p {
            if !roots.contains(&p) {
                roots.push(p);
            }
        }
    };

    match agent {
        AgentType::Codex => {
            // Native: `$CODEX_HOME/sessions` (CODEX_HOME defaults to `$HOME/.codex`).
            let codex_home = env_lookup(env, "CODEX_HOME")
                .map(PathBuf::from)
                .or_else(|| home_dir(env).map(|h| h.join(".codex")));
            push(codex_home.map(|h| h.join("sessions")));
            push(ah_managed_native_home(agent, env).map(|h| h.join(".codex").join("sessions")));
        }
        AgentType::ClaudeCode => {
            let claude_home = env_lookup(env, "CLAUDE_CONFIG_DIR")
                .map(PathBuf::from)
                .or_else(|| home_dir(env).map(|h| h.join(".claude")));
            push(claude_home.map(|h| h.join("projects")));
            push(ah_managed_native_home(agent, env).map(|h| h.join(".claude").join("projects")));
        }
        AgentType::Goose => {
            push(
                home_dir(env)
                    .map(|h| h.join(".local").join("share").join("goose").join("sessions")),
            );
            push(
                ah_managed_native_home(agent, env)
                    .map(|h| h.join(".local").join("share").join("goose").join("sessions")),
            );
        }
        AgentType::OpenCode => {
            push(home_dir(env).map(|h| h.join(".local").join("share").join("opencode")));
            push(
                ah_managed_native_home(agent, env)
                    .map(|h| h.join(".local").join("share").join("opencode")),
            );
        }
        AgentType::Grok => {
            push(home_dir(env).map(|h| h.join(".grok").join("sessions")));
            push(ah_managed_native_home(agent, env).map(|h| h.join(".grok").join("sessions")));
        }
        _ => {}
    }
    roots
}

/// Does `path` look like a native session file for `agent`? Mirrors the REST
/// executor's `is_native_session_file`.
fn is_native_session_file(path: &Path, agent: &AgentType) -> bool {
    let path_str = path.to_string_lossy().replace('\\', "/");
    match agent {
        AgentType::ClaudeCode | AgentType::Goose => {
            path.extension().is_some_and(|ext| ext == "jsonl")
        }
        AgentType::Codex => {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                return false;
            };
            (name.starts_with("rollout-") && name.ends_with(".jsonl"))
                || name.ends_with(".rollout.jsonl")
        }
        AgentType::OpenCode => {
            path.extension().is_some_and(|ext| ext == "db")
                || (path.extension().is_some_and(|ext| ext == "json")
                    && path_str.contains("/storage/session/"))
        }
        AgentType::Grok => path.file_name().is_some_and(|name| name == "chat_history.jsonl"),
        _ => false,
    }
}

fn collect_native_session_files(root: &Path, agent: &AgentType, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.is_dir() {
            collect_native_session_files(&path, agent, out);
        } else if is_native_session_file(&path, agent) {
            out.push(path);
        }
    }
}

/// Capture the native session files that predate a recorded child launch.
///
/// Callers capture this before spawning the child and pass it back to
/// [`spawn_recorder_session_watcher_from_baseline`]. Discovery then opens only
/// files created or changed by the current recording.
pub fn capture_native_session_watch_baseline(
    agent: &AgentType,
    env: &[(String, String)],
) -> NativeSessionWatchBaseline {
    let mut found = Vec::new();
    for root in native_session_watch_roots(agent, env) {
        collect_native_session_files(&root, agent, &mut found);
    }
    let files = found
        .into_iter()
        .filter_map(|path| {
            let metadata = std::fs::metadata(&path).ok()?;
            let state = NativeSessionFileState::from_path_and_metadata(&path, &metadata);
            Some((path, state))
        })
        .collect();
    NativeSessionWatchBaseline { files }
}

fn make_watcher(agent: &AgentType, path: PathBuf) -> Option<Box<dyn SessionFileWatcher>> {
    Some(match agent {
        AgentType::ClaudeCode => Box::new(ClaudeCodeSessionWatcher::new(path)),
        AgentType::Codex => Box::new(CodexSessionWatcher::new(path)),
        AgentType::Goose => Box::new(GooseSessionWatcher::new(path)),
        AgentType::OpenCode => Box::new(OpenCodeSessionWatcher::new(path)),
        AgentType::Grok => Box::new(GrokSessionWatcher::new(path)),
        _ => return None,
    })
}

/// Spawn a background task that discovers the agent's native session file(s)
/// under its watch roots, starts the per-agent [`SessionFileWatcher`], and
/// forwards every parsed [`SessionFileEvent`] onto the returned channel until
/// `stop` is set.
///
/// The returned receiver is drained by the recorder's main loop, which feeds
/// each event into the [`EventFusionBuffer`] via
/// `RecordingSession::feed_session_event`.
///
/// Returns `None` when the agent has no native session-file watcher.
pub fn spawn_recorder_session_watcher(
    agent: AgentType,
    env: Vec<(String, String)>,
    stop: Arc<AtomicBool>,
) -> Option<mpsc::Receiver<SessionFileEvent>> {
    // Preserve the original public API contract: callers that do not opt into
    // launch-time isolation receive every event already present in discovered
    // session files. Recorder launchers that need to exclude historical files
    // capture a pre-spawn baseline explicitly and use the companion function.
    spawn_recorder_session_watcher_from_baseline(
        agent,
        env,
        NativeSessionWatchBaseline::default(),
        stop,
    )
}

/// Spawn recorder-side ingestion using a baseline captured before child launch.
pub fn spawn_recorder_session_watcher_from_baseline(
    agent: AgentType,
    env: Vec<(String, String)>,
    baseline: NativeSessionWatchBaseline,
    stop: Arc<AtomicBool>,
) -> Option<mpsc::Receiver<SessionFileEvent>> {
    if !agent_has_recorder_session_watcher(&agent) {
        return None;
    }
    let (tx, rx) = mpsc::channel(512);
    tokio::spawn(async move {
        run_watch_loop(agent, env, baseline, stop, tx).await;
    });
    Some(rx)
}

async fn run_watch_loop(
    agent: AgentType,
    env: Vec<(String, String)>,
    baseline: NativeSessionWatchBaseline,
    stop: Arc<AtomicBool>,
    tx: mpsc::Sender<SessionFileEvent>,
) {
    let roots = native_session_watch_roots(&agent, &env);
    if roots.is_empty() {
        debug!(?agent, "recorder session watcher: no candidate watch roots");
        return;
    }
    debug!(
        ?agent,
        roots = ?roots,
        "recorder session watcher: polling for native session file"
    );

    let mut watched_files: HashSet<PathBuf> = HashSet::new();

    loop {
        if stop.load(Ordering::Relaxed) || tx.is_closed() {
            break;
        }

        let mut found: Vec<PathBuf> = Vec::new();
        for root in &roots {
            if root.exists() {
                collect_native_session_files(root, &agent, &mut found);
            }
        }
        found.sort();

        for session_file in found {
            if watched_files.contains(&session_file) {
                continue;
            }
            let Ok(metadata) = std::fs::metadata(&session_file) else {
                continue;
            };
            let current = NativeSessionFileState::from_path_and_metadata(&session_file, &metadata);
            let minimum_offset = match baseline.files.get(&session_file) {
                None => 0,
                Some(previous) if previous != &current => {
                    minimum_forwarded_offset(&agent, previous, &current)
                }
                Some(_) => continue,
            };
            let Some(mut watcher) = make_watcher(&agent, session_file.clone()) else {
                continue;
            };
            info!(
                ?agent,
                session_file = %session_file.display(),
                "recorder session watcher: found native session file, starting watcher"
            );
            // `start_from_end = false`: also process entries already written
            // before we discovered the file (the agent may finish a short turn
            // before the recorder's poll notices the file).
            let rx = match watcher.start(false).await {
                Ok(rx) => rx,
                Err(e) => {
                    warn!(
                        ?agent,
                        error = %e,
                        session_file = %session_file.display(),
                        "recorder session watcher: failed to start watcher"
                    );
                    continue;
                }
            };
            watched_files.insert(session_file);
            let tx = tx.clone();
            let stop = stop.clone();
            tokio::spawn(async move {
                forward_events(watcher, rx, tx, stop, minimum_offset).await;
            });
        }

        tokio::time::sleep(DISCOVERY_POLL_INTERVAL).await;
    }
}

async fn forward_events(
    mut watcher: Box<dyn SessionFileWatcher>,
    mut rx: mpsc::Receiver<SessionFileEvent>,
    tx: mpsc::Sender<SessionFileEvent>,
    stop: Arc<AtomicBool>,
    minimum_offset: u64,
) {
    loop {
        tokio::select! {
            event = rx.recv() => {
                match event {
                    Some(ev) => {
                        if ev.file_offset < minimum_offset {
                            continue;
                        }
                        if tx.send(ev).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(250)) => {
                if stop.load(Ordering::Relaxed) || tx.is_closed() {
                    break;
                }
            }
        }
    }
    let _ = watcher.stop().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_watchers::SessionEntryType;
    use anyhow::{Context, Result};

    struct RecorderIngestTestLog {
        path: PathBuf,
    }

    impl RecorderIngestTestLog {
        fn new(test_name: &str) -> Result<Self> {
            let directory =
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/recorder-ingest");
            std::fs::create_dir_all(&directory).with_context(|| {
                format!(
                    "create recorder-ingest log directory {}",
                    directory.display()
                )
            })?;
            let path = directory.join(format!(
                "{test_name}-{}-{}.log",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            std::fs::write(&path, format!("test={test_name}\n"))
                .with_context(|| format!("initialize recorder-ingest log {}", path.display()))?;
            Ok(Self { path })
        }

        fn append(&self, line: impl AsRef<str>) -> Result<()> {
            use std::io::Write as _;

            let mut log = std::fs::OpenOptions::new()
                .append(true)
                .open(&self.path)
                .with_context(|| format!("open recorder-ingest log {}", self.path.display()))?;
            writeln!(log, "{}", line.as_ref())
                .with_context(|| format!("append recorder-ingest log {}", self.path.display()))
        }

        fn failure_hint(&self) -> String {
            let size = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            format!("log={} ({size} bytes)", self.path.display())
        }
    }

    #[cfg(target_os = "linux")]
    fn open_descriptors_below(root: &Path) -> Result<Vec<PathBuf>> {
        let mut descriptors = Vec::new();
        for entry in std::fs::read_dir("/proc/self/fd").context("read /proc/self/fd")? {
            let entry = entry.context("read /proc/self/fd entry")?;
            let Ok(target) = std::fs::read_link(entry.path()) else {
                continue;
            };
            if target.starts_with(root) {
                descriptors.push(target);
            }
        }
        descriptors.sort();
        Ok(descriptors)
    }

    fn codex_user_message(content: &str) -> String {
        serde_json::json!({
            "timestamp": "2026-05-07T02:15:00.000Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": content }]
            }
        })
        .to_string()
            + "\n"
    }

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn codex_watch_root_prefers_codex_home() {
        let roots =
            native_session_watch_roots(&AgentType::Codex, &env(&[("CODEX_HOME", "/w/.codex")]));
        assert!(
            roots.contains(&PathBuf::from("/w/.codex/sessions")),
            "roots={roots:?}"
        );
    }

    #[test]
    fn codex_watch_root_falls_back_to_home() {
        let roots = native_session_watch_roots(&AgentType::Codex, &env(&[("HOME", "/home/u")]));
        assert!(
            roots.contains(&PathBuf::from("/home/u/.codex/sessions")),
            "roots={roots:?}"
        );
    }

    #[test]
    fn claude_watch_root_uses_config_dir_then_home() {
        let roots = native_session_watch_roots(
            &AgentType::ClaudeCode,
            &env(&[("HOME", "/home/u"), ("CLAUDE_CONFIG_DIR", "/cfg/.claude")]),
        );
        assert!(
            roots.contains(&PathBuf::from("/cfg/.claude/projects")),
            "roots={roots:?}"
        );
    }

    #[test]
    fn native_file_classification() {
        assert!(is_native_session_file(
            Path::new("/x/rollout-2026-01-01-abc.jsonl"),
            &AgentType::Codex
        ));
        assert!(is_native_session_file(
            Path::new("/x/abc.rollout.jsonl"),
            &AgentType::Codex
        ));
        assert!(is_native_session_file(
            Path::new("/x/projects/-w/sess.jsonl"),
            &AgentType::ClaudeCode
        ));
        assert!(!is_native_session_file(
            Path::new("/x/notes.txt"),
            &AgentType::Codex
        ));
    }

    #[test]
    fn no_watcher_for_unwatched_agent() {
        assert!(!agent_has_recorder_session_watcher(&AgentType::MockAgent));
        assert!(agent_has_recorder_session_watcher(&AgentType::Codex));
    }

    /// The original watcher entry point is intentionally history-aware. Only
    /// recorder launchers that capture a pre-spawn baseline may exclude files
    /// that already exist when the watcher starts.
    #[tokio::test]
    async fn legacy_watcher_replays_existing_session_file() -> Result<()> {
        let log = RecorderIngestTestLog::new("legacy-watcher-replays-existing-session-file")?;
        let temp = tempfile::TempDir::new().context("create isolated Codex home")?;
        let codex_home = temp.path().join(".codex");
        let sessions = codex_home.join("sessions/2026/07/29");
        std::fs::create_dir_all(&sessions).context("create Codex sessions directory")?;
        let session_path = sessions.join("rollout-existing.jsonl");
        std::fs::write(&session_path, codex_user_message("existing recording"))
            .with_context(|| format!("write existing rollout {}", session_path.display()))?;
        let watcher_env = env(&[
            (
                "CODEX_HOME",
                codex_home.to_str().context("UTF-8 Codex home")?,
            ),
            ("HOME", temp.path().to_str().context("UTF-8 test home")?),
        ]);
        log.append(format!("existing_session={}", session_path.display()))?;

        let stop = Arc::new(AtomicBool::new(false));
        let mut events =
            spawn_recorder_session_watcher(AgentType::Codex, watcher_env, stop.clone())
                .context("Codex recorder watcher unavailable")?;
        let event = tokio::time::timeout(Duration::from_secs(3), events.recv())
            .await
            .with_context(|| format!("wait for existing rollout event; {}", log.failure_hint()))?
            .with_context(|| format!("recorder watcher closed; {}", log.failure_hint()))?;
        log.append(format!(
            "event_offset={} event={:?}",
            event.file_offset, event.entry_type
        ))?;
        anyhow::ensure!(
            matches!(
                &event.entry_type,
                SessionEntryType::UserMessage { content } if content == "existing recording"
            ),
            "legacy watcher did not replay the existing rollout: {:?}; {}",
            event.entry_type,
            log.failure_hint()
        );

        stop.store(true, Ordering::Relaxed);
        drop(events);
        log.append("result=ok")?;
        Ok(())
    }

    /// OpenCode watcher offsets are logical event indices. They must never be
    /// compared with the byte length of its SQLite or metadata file.
    #[test]
    fn opencode_baseline_preserves_native_event_offset_domain() -> Result<()> {
        let log =
            RecorderIngestTestLog::new("opencode-baseline-preserves-native-event-offset-domain")?;
        let previous = NativeSessionFileState {
            len: 64 * 1024,
            modified: None,
            identity: NativeSessionFileIdentity {
                primary: 1,
                secondary: 1,
            },
        };
        let current = NativeSessionFileState {
            len: 72 * 1024,
            modified: None,
            identity: previous.identity,
        };
        let opencode_offset = minimum_forwarded_offset(&AgentType::OpenCode, &previous, &current);
        let codex_offset = minimum_forwarded_offset(&AgentType::Codex, &previous, &current);
        log.append(format!(
            "previous_len={} current_len={} opencode_offset={} codex_offset={}",
            previous.len, current.len, opencode_offset, codex_offset
        ))?;
        anyhow::ensure!(
            opencode_offset == 0,
            "OpenCode logical event index was filtered by file byte length: {opencode_offset}; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            codex_offset == previous.len,
            "Codex append-only byte cursor lost its baseline: {codex_offset}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// The filesystem identity is the only thing standing between "the agent
    /// appended to its rollout" and "the rollout was rotated away and a new
    /// file took its name". It must therefore be *discriminating* (two distinct
    /// files never collide) and *stable* (the same file observed twice compares
    /// equal). This pins both halves on every platform, and in particular
    /// guards the Windows `GetFileInformationByHandle` path against silently
    /// degrading to a constant — which would disable rotation detection.
    #[test]
    fn native_file_identity_distinguishes_files_and_is_stable() -> Result<()> {
        let log =
            RecorderIngestTestLog::new("native-file-identity-distinguishes-files-and-is-stable")?;
        let temp = tempfile::TempDir::new().context("create identity fixture directory")?;
        let first_path = temp.path().join("rollout-first.jsonl");
        let second_path = temp.path().join("rollout-second.jsonl");
        // Byte-identical contents, written back to back: `len` and `modified`
        // may well coincide, so only a real filesystem identity can tell these
        // two files apart.
        let contents = codex_user_message("identity fixture");
        std::fs::write(&first_path, &contents).context("write first identity fixture")?;
        std::fs::write(&second_path, &contents).context("write second identity fixture")?;

        let identity = |path: &Path| -> Result<NativeSessionFileIdentity> {
            let metadata =
                std::fs::metadata(path).with_context(|| format!("stat {}", path.display()))?;
            Ok(NativeSessionFileState::from_path_and_metadata(path, &metadata).identity)
        };

        let first = identity(&first_path)?;
        let first_again = identity(&first_path)?;
        let second = identity(&second_path)?;
        log.append(format!(
            "first={first:?} first_again={first_again:?} second={second:?}"
        ))?;

        anyhow::ensure!(
            first != NativeSessionFileIdentity::default(),
            "native file identity is unavailable (zeroed) for {}: {first:?}; {}",
            first_path.display(),
            log.failure_hint()
        );
        anyhow::ensure!(
            first == first_again,
            "the same file yielded two identities: {first:?} vs {first_again:?}; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            first != second,
            "two distinct files share a filesystem identity, so a rotated \
             session file would be mistaken for an appended one: {first:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// Atomic replacement is a new byte stream even when the path and length
    /// resemble a baseline file. Its events must be forwarded from byte zero.
    #[test]
    fn replaced_codex_rollout_restarts_forwarding_at_zero() -> Result<()> {
        let log = RecorderIngestTestLog::new("replaced-codex-rollout-restarts-forwarding-at-zero")?;
        let temp = tempfile::TempDir::new().context("create replacement fixture directory")?;
        let baseline_path = temp.path().join("rollout.jsonl");
        let replacement_path = temp.path().join("replacement.jsonl");
        std::fs::write(&baseline_path, vec![b'a'; 4096]).context("write baseline rollout")?;
        std::fs::write(&replacement_path, vec![b'b'; 8192]).context("write replacement rollout")?;
        let previous = NativeSessionFileState::from_path_and_metadata(
            &baseline_path,
            &std::fs::metadata(&baseline_path).context("baseline metadata")?,
        );
        let replacement = NativeSessionFileState::from_path_and_metadata(
            &replacement_path,
            &std::fs::metadata(&replacement_path).context("replacement metadata")?,
        );
        anyhow::ensure!(
            previous.identity != replacement.identity,
            "fixture files unexpectedly share identity; {}",
            log.failure_hint()
        );
        let offset = minimum_forwarded_offset(&AgentType::Codex, &previous, &replacement);
        log.append(format!(
            "previous={previous:?} replacement={replacement:?} offset={offset}"
        ))?;
        anyhow::ensure!(
            offset == 0,
            "replacement inherited stale baseline offset {offset}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// A recorder must not replay or retain one open descriptor per historical
    /// Codex rollout. Only a file created or changed after the pre-spawn baseline
    /// belongs to the recorded child.
    #[tokio::test]
    async fn codex_baseline_ignores_historical_rollouts_and_bounds_descriptors() -> Result<()> {
        const HISTORICAL_FILES: usize = 256;
        let log = RecorderIngestTestLog::new(
            "codex-baseline-ignores-historical-rollouts-and-bounds-descriptors",
        )?;
        let temp = tempfile::TempDir::new().context("create isolated Codex home")?;
        let codex_home = temp.path().join(".codex");
        let sessions = codex_home.join("sessions/2026/07/29");
        std::fs::create_dir_all(&sessions).context("create isolated Codex sessions directory")?;

        for index in 0..HISTORICAL_FILES {
            let path = sessions.join(format!("rollout-{index:04}-historical.jsonl"));
            std::fs::write(&path, codex_user_message("historical recording"))
                .with_context(|| format!("write historical rollout {}", path.display()))?;
        }
        let watcher_env = env(&[
            (
                "CODEX_HOME",
                codex_home.to_str().context("UTF-8 Codex home")?,
            ),
            ("HOME", temp.path().to_str().context("UTF-8 test home")?),
        ]);
        let baseline = capture_native_session_watch_baseline(&AgentType::Codex, &watcher_env);
        log.append(format!(
            "sessions={} historical_files={} baseline_files={}",
            sessions.display(),
            HISTORICAL_FILES,
            baseline.files.len()
        ))?;
        anyhow::ensure!(
            baseline.files.len() == HISTORICAL_FILES,
            "pre-spawn baseline missed historical rollouts: expected {HISTORICAL_FILES}, got {}; {}",
            baseline.files.len(),
            log.failure_hint()
        );

        let stop = Arc::new(AtomicBool::new(false));
        let mut events = spawn_recorder_session_watcher_from_baseline(
            AgentType::Codex,
            watcher_env,
            baseline,
            stop.clone(),
        )
        .context("Codex recorder watcher unavailable")?;
        let current_path = sessions.join("rollout-zzzz-current.jsonl");
        std::fs::write(&current_path, codex_user_message("current recording"))
            .with_context(|| format!("write current rollout {}", current_path.display()))?;

        let event = tokio::time::timeout(Duration::from_secs(3), events.recv())
            .await
            .with_context(|| format!("wait for current rollout event; {}", log.failure_hint()))?
            .with_context(|| format!("recorder watcher closed; {}", log.failure_hint()))?;
        log.append(format!(
            "first_event_offset={} first_event={:?}",
            event.file_offset, event.entry_type
        ))?;
        anyhow::ensure!(
            matches!(
                &event.entry_type,
                SessionEntryType::UserMessage { content } if content == "current recording"
            ),
            "historical rollout was replayed before the current recording: {:?}; {}",
            event.entry_type,
            log.failure_hint()
        );

        #[cfg(target_os = "linux")]
        {
            let descriptors = open_descriptors_below(&sessions)?;
            log.append(format!("open_session_descriptors={descriptors:?}"))?;
            anyhow::ensure!(
                descriptors.len() <= 2,
                "recorder retained descriptors for historical rollouts: {descriptors:?}; {}",
                log.failure_hint()
            );
        }

        stop.store(true, Ordering::Relaxed);
        drop(events);
        #[cfg(target_os = "linux")]
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if open_descriptors_below(&sessions)?.is_empty() {
                    return Result::<()>::Ok(());
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .with_context(|| {
            format!(
                "watcher descriptors were not released; {}",
                log.failure_hint()
            )
        })??;
        log.append("result=ok")?;
        Ok(())
    }
}

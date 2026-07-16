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

use std::collections::HashSet;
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
    if !agent_has_recorder_session_watcher(&agent) {
        return None;
    }
    let (tx, rx) = mpsc::channel(512);
    tokio::spawn(async move {
        run_watch_loop(agent, env, stop, tx).await;
    });
    Some(rx)
}

async fn run_watch_loop(
    agent: AgentType,
    env: Vec<(String, String)>,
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
            if !watched_files.insert(session_file.clone()) {
                continue;
            }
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
            let tx = tx.clone();
            let stop = stop.clone();
            tokio::spawn(async move {
                forward_events(watcher, rx, tx, stop).await;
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
) {
    loop {
        tokio::select! {
            event = rx.recv() => {
                match event {
                    Some(ev) => {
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
}

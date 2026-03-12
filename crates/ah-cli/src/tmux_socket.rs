// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug, PartialEq, Eq)]
struct SocketCandidate {
    socket: String,
    repo_match: bool,
    attached: bool,
    named: bool,
}

impl SocketCandidate {
    fn priority(&self) -> (u8, u8, u8) {
        (
            u8::from(self.repo_match),
            u8::from(self.attached),
            u8::from(self.named),
        )
    }
}

pub(crate) fn candidate_agent_harbor_tmux_sockets(preferred_socket: Option<&str>) -> Vec<String> {
    let mut sockets = Vec::new();

    if let Some(socket) = preferred_socket {
        push_unique_socket(&mut sockets, socket);
    }

    push_unique_socket(&mut sockets, ah_mux::tmux::DEFAULT_TMUX_SOCKET);

    for socket in active_agent_harbor_tmux_sockets() {
        push_unique_socket(&mut sockets, &socket);
    }

    sockets
}

pub(crate) fn task_launch_tmux_socket_for_repo(repo_root: &Path) -> String {
    let inherited_socket = std::env::var("AH_TMUX_SOCKET")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());

    // Named instance flows must stay pinned to the explicit instance socket so
    // dashboard focus/discovery operates in a single tmux namespace.
    if let Some(pinned_socket) = pinned_named_instance_socket(
        std::env::var("AH_INSTANCE_NAME").ok().as_deref(),
        inherited_socket.as_deref(),
    ) {
        return pinned_socket;
    }

    let inherited_valid = inherited_socket
        .as_deref()
        .map(|socket| socket_is_valid_task_launch_target(socket, repo_root))
        .unwrap_or(false);
    let auto_selected_socket = select_active_tmux_socket_for_repo(repo_root);

    choose_task_launch_socket(
        inherited_socket.as_deref(),
        inherited_valid,
        auto_selected_socket.as_deref(),
    )
}

fn pinned_named_instance_socket(
    instance_name: Option<&str>,
    inherited_socket: Option<&str>,
) -> Option<String> {
    let instance_name = instance_name.map(str::trim).filter(|value| !value.is_empty())?;
    let inherited_socket = inherited_socket.map(str::trim).filter(|value| !value.is_empty())?;
    let expected_instance_socket = crate::tui::derive_instance_socket(Some(instance_name));
    (inherited_socket == expected_instance_socket).then(|| inherited_socket.to_string())
}

fn select_active_tmux_socket_for_repo(repo_root: &Path) -> Option<String> {
    let active_sockets = active_agent_harbor_tmux_sockets();
    if active_sockets.is_empty() {
        return None;
    }

    if active_sockets.len() == 1 {
        return active_sockets.into_iter().next();
    }

    let candidates = build_socket_candidates(repo_root, &active_sockets);
    select_best_socket(candidates)
}

fn push_unique_socket(sockets: &mut Vec<String>, socket: &str) {
    let trimmed = socket.trim();
    if trimmed.is_empty() || sockets.iter().any(|candidate| candidate == trimmed) {
        return;
    }
    sockets.push(trimmed.to_string());
}

fn build_socket_candidates(repo_root: &Path, sockets: &[String]) -> Vec<SocketCandidate> {
    sockets
        .iter()
        .map(|socket| SocketCandidate {
            socket: socket.clone(),
            repo_match: socket_matches_repo(socket, repo_root),
            attached: socket_has_attached_clients(socket),
            named: socket != ah_mux::tmux::DEFAULT_TMUX_SOCKET,
        })
        .collect()
}

fn select_best_socket(candidates: Vec<SocketCandidate>) -> Option<String> {
    let mut best: Option<SocketCandidate> = None;
    let mut ambiguous = false;

    for candidate in candidates {
        match &best {
            None => {
                ambiguous = false;
                best = Some(candidate);
            }
            Some(current) if candidate.priority() > current.priority() => {
                ambiguous = false;
                best = Some(candidate);
            }
            Some(current) if candidate.priority() == current.priority() => {
                ambiguous = true;
            }
            Some(_) => {}
        }
    }

    let best = best?;
    if ambiguous || best.priority() == (0, 0, 0) {
        return None;
    }

    Some(best.socket)
}

fn socket_matches_repo(socket: &str, repo_root: &Path) -> bool {
    list_tmux_pane_paths(socket)
        .iter()
        .any(|pane_path| path_matches_repo_root(pane_path, repo_root))
}

fn socket_is_valid_task_launch_target(socket: &str, repo_root: &Path) -> bool {
    socket_matches_repo(socket, repo_root) || current_tmux_socket_name().as_deref() == Some(socket)
}

fn path_matches_repo_root(pane_path: &Path, repo_root: &Path) -> bool {
    let pane = pane_path.components().collect::<Vec<_>>();
    let repo = repo_root.components().collect::<Vec<_>>();
    pane.starts_with(&repo) || repo.starts_with(&pane)
}

fn current_tmux_socket_name() -> Option<String> {
    let tmux_value = std::env::var("TMUX").ok()?;
    let socket_path = tmux_value.split(',').next()?.trim();
    let socket_name = Path::new(socket_path).file_name()?.to_str()?.trim();
    if socket_name.is_empty() {
        None
    } else {
        Some(socket_name.to_string())
    }
}

fn choose_task_launch_socket(
    inherited_socket: Option<&str>,
    inherited_valid: bool,
    auto_selected_socket: Option<&str>,
) -> String {
    if inherited_valid {
        return inherited_socket.unwrap_or(ah_mux::tmux::DEFAULT_TMUX_SOCKET).to_string();
    }
    if let Some(socket) = auto_selected_socket {
        return socket.to_string();
    }
    ah_mux::tmux::DEFAULT_TMUX_SOCKET.to_string()
}

fn list_tmux_pane_paths(socket: &str) -> Vec<PathBuf> {
    let output = Command::new("tmux")
        .args([
            "-L",
            socket,
            "list-panes",
            "-a",
            "-F",
            "#{pane_current_path}",
        ])
        .output();

    let Ok(output) = output else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }

    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect()
}

fn socket_has_attached_clients(socket: &str) -> bool {
    let output = Command::new("tmux")
        .args(["-L", socket, "list-sessions", "-F", "#{session_attached}"])
        .output();

    let Ok(output) = output else {
        return false;
    };
    if !output.status.success() {
        return false;
    }

    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.trim().parse::<u32>().ok())
        .any(|count| count > 0)
}

fn active_agent_harbor_tmux_sockets() -> Vec<String> {
    let mut sockets = Vec::new();
    let mut seen = HashSet::new();

    for socket in discovered_tmux_socket_names() {
        if !socket.starts_with("agent-harbor") {
            continue;
        }
        if !ah_mux::tmux::has_session_on_socket(&socket) {
            continue;
        }
        if seen.insert(socket.clone()) {
            sockets.push(socket);
        }
    }

    sockets
}

#[cfg(unix)]
fn discovered_tmux_socket_names() -> Vec<String> {
    use std::fs;
    use std::os::unix::fs::FileTypeExt;

    let uid = unsafe { libc::getuid() };
    let socket_dir = std::env::var("TMUX_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp"))
        .join(format!("tmux-{uid}"));

    let Ok(entries) = fs::read_dir(socket_dir) else {
        return Vec::new();
    };

    entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let metadata = path.metadata().ok()?;
            if !metadata.file_type().is_socket() {
                return None;
            }
            path.file_name().and_then(|name| name.to_str()).map(ToOwned::to_owned)
        })
        .collect()
}

#[cfg(not(unix))]
fn discovered_tmux_socket_names() -> Vec<String> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::{
        SocketCandidate, choose_task_launch_socket, path_matches_repo_root,
        pinned_named_instance_socket, select_best_socket,
    };
    use std::path::Path;

    #[test]
    fn path_matches_repo_root_accepts_repo_and_nested_paths() {
        let repo_root = Path::new("/workspace/repo");
        assert!(path_matches_repo_root(
            Path::new("/workspace/repo"),
            repo_root
        ));
        assert!(path_matches_repo_root(
            Path::new("/workspace/repo/src"),
            repo_root
        ));
        assert!(path_matches_repo_root(Path::new("/workspace"), repo_root));
        assert!(!path_matches_repo_root(Path::new("/other/repo"), repo_root));
    }

    #[test]
    fn select_best_socket_prefers_repo_match_then_attached_then_named() {
        let selected = select_best_socket(vec![
            SocketCandidate {
                socket: "agent-harbor".to_string(),
                repo_match: false,
                attached: true,
                named: false,
            },
            SocketCandidate {
                socket: "agent-harbor-dev".to_string(),
                repo_match: true,
                attached: false,
                named: true,
            },
        ]);

        assert_eq!(selected.as_deref(), Some("agent-harbor-dev"));
    }

    #[test]
    fn select_best_socket_rejects_ambiguous_candidates() {
        let selected = select_best_socket(vec![
            SocketCandidate {
                socket: "agent-harbor-a".to_string(),
                repo_match: true,
                attached: true,
                named: true,
            },
            SocketCandidate {
                socket: "agent-harbor-b".to_string(),
                repo_match: true,
                attached: true,
                named: true,
            },
        ]);

        assert!(selected.is_none());
    }

    #[test]
    fn choose_task_launch_socket_rejects_unrelated_inherited_socket() {
        let selected =
            choose_task_launch_socket(Some("agent-harbor-api123"), false, Some("agent-harbor-2"));
        assert_eq!(selected, "agent-harbor-2");
    }

    #[test]
    fn choose_task_launch_socket_falls_back_to_default_when_needed() {
        let selected = choose_task_launch_socket(Some("agent-harbor-api123"), false, None);
        assert_eq!(selected, ah_mux::tmux::DEFAULT_TMUX_SOCKET);
    }

    #[test]
    fn pinned_named_instance_socket_keeps_matching_instance_socket() {
        let pinned =
            pinned_named_instance_socket(Some("focus-repro"), Some("agent-harbor-focus-repro"));
        assert_eq!(pinned.as_deref(), Some("agent-harbor-focus-repro"));
    }

    #[test]
    fn pinned_named_instance_socket_ignores_non_matching_socket() {
        let pinned = pinned_named_instance_socket(Some("focus-repro"), Some("agent-harbor-api123"));
        assert!(pinned.is_none());
    }
}

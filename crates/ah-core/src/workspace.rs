// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Workspace detection and configuration.
//!
//! A workspace is a directory containing one or more VCS repositories.
//! See `specs/Public/Workspaces.md` for the full specification.

use std::path::{Path, PathBuf};
use tracing::debug;

/// Detected workspace information.
#[derive(Debug, Clone)]
pub struct Workspace {
    /// The workspace root directory.
    pub root: PathBuf,
    /// How the workspace was detected.
    pub detection_method: DetectionMethod,
    /// Configuration from .ah-workspace file (if present).
    pub config: Option<WorkspaceConfig>,
    /// Stable workspace ID (SHA-256 of canonical path).
    pub id: String,
}

/// How the workspace was detected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetectionMethod {
    /// Explicit .ah-workspace file found.
    ExplicitMarker,
    /// .ah/ directory found in ancestor.
    ImplicitAhState,
    /// Highest ancestor containing VCS-root children.
    TopMostVcsParent,
    /// Single VCS repo is its own workspace.
    SingleRepoFallback,
    /// CWD fallback.
    CwdFallback,
}

/// Configuration from .ah-workspace file.
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
pub struct WorkspaceConfig {
    /// Friendly name for the workspace.
    pub name: Option<String>,
    /// Explicit list of repository directory names (overrides auto-discovery).
    pub repos: Option<Vec<String>>,
    /// Server URL override.
    pub server: Option<String>,
}

/// VCS markers to look for when detecting repository roots.
const VCS_MARKERS: &[&str] = &[".git", ".hg", ".bzr", ".fossil"];

/// Detect the workspace root from the given working directory.
pub fn detect_workspace(cwd: &Path) -> Option<Workspace> {
    let cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());

    // Step 1: Explicit .ah-workspace marker
    if let Some(ws) = find_ancestor_with(&cwd, ".ah-workspace") {
        let config = load_workspace_config(&ws);
        return Some(make_workspace(ws, DetectionMethod::ExplicitMarker, config));
    }

    // Step 2: Implicit .ah/ directory
    if let Some(ws) = find_ancestor_with(&cwd, ".ah") {
        // Only accept if .ah is a directory (not a file)
        if ws.join(".ah").is_dir() {
            return Some(make_workspace(ws, DetectionMethod::ImplicitAhState, None));
        }
    }

    // Step 3: Top-most VCS parent
    if let Some(ws) = find_top_most_vcs_parent(&cwd) {
        return Some(make_workspace(ws, DetectionMethod::TopMostVcsParent, None));
    }

    // Step 4: Single-repo fallback
    if let Some(repo_root) = find_single_vcs_root(&cwd) {
        return Some(make_workspace(
            repo_root,
            DetectionMethod::SingleRepoFallback,
            None,
        ));
    }

    // Step 5: CWD fallback — not applicable if no VCS root at all
    None
}

/// Enumerate VCS repositories within a workspace.
pub fn enumerate_repos(workspace_root: &Path) -> Vec<PathBuf> {
    let mut repos = Vec::new();
    if let Ok(entries) = std::fs::read_dir(workspace_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && is_vcs_root(&path) {
                repos.push(path);
            }
        }
    }
    // If no child repos found, the workspace root itself might be a repo
    if repos.is_empty() && is_vcs_root(workspace_root) {
        repos.push(workspace_root.to_path_buf());
    }
    repos
}

fn make_workspace(
    root: PathBuf,
    method: DetectionMethod,
    config: Option<WorkspaceConfig>,
) -> Workspace {
    let id = workspace_id(&root);
    debug!(root = %root.display(), method = ?method, id = %id, "Detected workspace");
    Workspace {
        root,
        detection_method: method,
        config,
        id,
    }
}

fn workspace_id(root: &Path) -> String {
    use sha2::{Digest, Sha256};
    let canonical = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut hasher = Sha256::new();
    hasher.update(canonical.to_string_lossy().as_bytes());
    format!("{:x}", hasher.finalize())[..16].to_string()
}

fn find_ancestor_with(start: &Path, marker: &str) -> Option<PathBuf> {
    let mut current = Some(start.to_path_buf());
    while let Some(dir) = current {
        if is_system_root_or_child(&dir) {
            // Do not treat the user home / filesystem root / temp dir itself
            // as a workspace root — markers there (e.g. a global `~/.ah`
            // config dir) must not be mistaken for a project marker.
            return None;
        }
        if dir.join(marker).exists() {
            return Some(dir);
        }
        current = dir.parent().map(|p| p.to_path_buf());
    }
    None
}

fn find_top_most_vcs_parent(start: &Path) -> Option<PathBuf> {
    // Walk up from CWD to find the nearest ancestor that directly contains multiple
    // VCS-root children (i.e. a multi-repo workspace root).
    //
    // We return the first (nearest) match rather than the highest to avoid false
    // positives from system directories (e.g. /tmp, temp dirs) that may contain
    // unrelated VCS repos from concurrent processes.
    let mut current = start.parent().map(|p| p.to_path_buf());

    while let Some(dir) = current {
        // Don't consider filesystem root, user home, or its direct children as
        // workspace candidates.
        if is_system_root_or_child(&dir) {
            break;
        }
        // Check if this directory directly contains multiple VCS-root children
        if has_vcs_root_children(&dir) && count_vcs_root_children(&dir) > 1 {
            return Some(dir);
        }
        current = dir.parent().map(|p| p.to_path_buf());
    }

    None
}

/// Returns true if `dir` is a directory we must not treat as a workspace root.
///
/// These include:
/// * the filesystem root and its direct children (e.g. `/`, `/tmp`, `/home`,
///   `C:\`, `C:\Users`),
/// * the system temp directory itself (on macOS this is deeply nested under
///   `/private/var/folders/...` and concurrent test processes populate it
///   with unrelated VCS repos),
/// * the current user's home directory (which typically contains a global
///   `~/.ah` config directory and other unrelated markers).
fn is_system_root_or_child(dir: &Path) -> bool {
    match dir.parent() {
        None => return true,                                      // filesystem root
        Some(parent) if parent.parent().is_none() => return true, // e.g. /tmp, /home, C:\Users
        _ => {}
    }
    let canonical_dir = dir.canonicalize().ok();
    // On macOS the per-user temp dir is deeply nested (e.g.
    // /private/var/folders/XX/.../T) and concurrent test processes
    // populate it with VCS repos, causing false multi-repo detection.
    if let Ok(tmp) = std::env::temp_dir().canonicalize() {
        if let Some(canonical) = &canonical_dir {
            if canonical == &tmp {
                return true;
            }
        }
    }
    // The user's home directory typically contains a global `~/.ah` marker
    // used for shared config and other unrelated VCS-tracked dot-directories.
    // Treat it as a hard boundary so a project deep under `~` never gets
    // mis-detected as living under a "workspace" rooted at `~`.
    if let Some(home) = dirs::home_dir() {
        if let Ok(canonical_home) = home.canonicalize() {
            if let Some(canonical) = &canonical_dir {
                if canonical == &canonical_home {
                    return true;
                }
            }
        }
    }
    false
}

fn find_single_vcs_root(start: &Path) -> Option<PathBuf> {
    let mut current = Some(start.to_path_buf());
    while let Some(dir) = current {
        if is_vcs_root(&dir) {
            return Some(dir);
        }
        current = dir.parent().map(|p| p.to_path_buf());
    }
    None
}

fn is_vcs_root(dir: &Path) -> bool {
    VCS_MARKERS.iter().any(|marker| dir.join(marker).exists())
}

fn has_vcs_root_children(dir: &Path) -> bool {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && is_vcs_root(&path) {
                return true;
            }
        }
    }
    false
}

fn count_vcs_root_children(dir: &Path) -> usize {
    let mut count = 0;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && is_vcs_root(&path) {
                count += 1;
            }
        }
    }
    count
}

fn load_workspace_config(workspace_root: &Path) -> Option<WorkspaceConfig> {
    let config_path = workspace_root.join(".ah-workspace");
    if config_path.is_file() {
        let content = std::fs::read_to_string(&config_path).ok()?;
        toml::from_str(&content).ok()
    } else if config_path.is_dir() {
        // .ah-workspace is a directory; check for config.toml inside it
        let inner = config_path.join("config.toml");
        let content = std::fs::read_to_string(&inner).ok()?;
        toml::from_str(&content).ok()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn create_dir(base: &Path, name: &str) -> PathBuf {
        let dir = base.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn create_file(base: &Path, name: &str, content: &str) {
        let path = base.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn test_workspace_single_repo() {
        let tmp = TempDir::new().unwrap();
        let repo = create_dir(tmp.path(), "my-repo");
        create_dir(&repo, ".git");

        let ws = detect_workspace(&repo).unwrap();
        assert_eq!(ws.root, std::fs::canonicalize(&repo).unwrap());
        assert_eq!(ws.detection_method, DetectionMethod::SingleRepoFallback);
    }

    #[test]
    fn test_workspace_multi_repo() {
        let tmp = TempDir::new().unwrap();
        let parent = create_dir(tmp.path(), "workspace");
        create_dir(&parent, "repo-a/.git");
        create_dir(&parent, "repo-b/.git");

        // Detect from inside repo-a
        let repo_a = parent.join("repo-a");
        let ws = detect_workspace(&repo_a).unwrap();
        assert_eq!(ws.root, std::fs::canonicalize(&parent).unwrap());
        assert_eq!(ws.detection_method, DetectionMethod::TopMostVcsParent);
    }

    #[test]
    fn test_workspace_explicit_marker() {
        let tmp = TempDir::new().unwrap();
        let ws_root = create_dir(tmp.path(), "my-workspace");
        create_file(&ws_root, ".ah-workspace", "name = \"test-ws\"\n");
        let sub = create_dir(&ws_root, "sub/deep");

        let ws = detect_workspace(&sub).unwrap();
        assert_eq!(ws.root, std::fs::canonicalize(&ws_root).unwrap());
        assert_eq!(ws.detection_method, DetectionMethod::ExplicitMarker);
        assert_eq!(ws.config.as_ref().unwrap().name.as_deref(), Some("test-ws"));
    }

    #[test]
    fn test_workspace_implicit_ah_state() {
        let tmp = TempDir::new().unwrap();
        let ws_root = create_dir(tmp.path(), "project");
        create_dir(&ws_root, ".ah");
        let sub = create_dir(&ws_root, "sub");

        let ws = detect_workspace(&sub).unwrap();
        assert_eq!(ws.root, std::fs::canonicalize(&ws_root).unwrap());
        assert_eq!(ws.detection_method, DetectionMethod::ImplicitAhState);
    }

    #[test]
    fn test_workspace_enumerate_repos() {
        let tmp = TempDir::new().unwrap();
        create_dir(tmp.path(), "repo-a/.git");
        create_dir(tmp.path(), "repo-b/.git");
        create_dir(tmp.path(), "not-a-repo");

        let repos = enumerate_repos(tmp.path());
        assert_eq!(repos.len(), 2);
    }

    #[test]
    fn test_workspace_id_stable() {
        let tmp = TempDir::new().unwrap();
        let id1 = workspace_id(tmp.path());
        let id2 = workspace_id(tmp.path());
        assert_eq!(id1, id2);
        assert_eq!(id1.len(), 16); // Truncated hex
    }

    #[test]
    fn test_no_workspace_in_empty_dir() {
        let tmp = TempDir::new().unwrap();
        let sub = create_dir(tmp.path(), "empty");
        assert!(detect_workspace(&sub).is_none());
    }
}

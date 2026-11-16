// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Workspace detection and configuration.
//!
//! A workspace is a directory containing one or more VCS repositories.
//! See `specs/Workspaces.md` for the full specification.

use std::fmt;
use std::path::{Path, PathBuf};
use tracing::debug;

pub use crate::workspace_source::WorkspaceSourceDecl;

/// The file (or directory holding `config.toml`) that marks a workspace root
/// explicitly and carries its identity and configuration-source declaration.
pub const WORKSPACE_MARKER: &str = ".ah-workspace";

/// Detected workspace information.
#[derive(Debug, Clone)]
pub struct Workspace {
    /// The workspace root directory.
    pub root: PathBuf,
    /// How the workspace was detected.
    pub detection_method: DetectionMethod,
    /// Configuration from .ah-workspace file (if present and valid).
    pub config: Option<WorkspaceConfig>,
    /// Why `.ah-workspace` could not be used, when it is present and is not a
    /// valid declaration. Reported by `ah workspace show` and
    /// `ah config --explain`; no configuration source is selected while it is set.
    pub config_error: Option<String>,
    /// The workspace ID: the enrolled `ws_<ULID>` when `.ah-workspace` carries
    /// one, otherwise the path-derived local ID (see [`WorkspaceIdKind`]).
    pub id: String,
    /// Which of the two kinds of ID [`Self::id`] is.
    pub id_kind: WorkspaceIdKind,
}

/// How a workspace is identified.
///
/// `specs/Workspace-Repositories.md` §"Identity": an enrolled workspace carries
/// an opaque `ws_<ULID>` that survives moving the checkout; an unenrolled one has
/// no `ws_` ID and is identified locally by a hash of its root path, which
/// changes when the checkout moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceIdKind {
    /// The `id` recorded in `.ah-workspace`.
    Enrolled,
    /// The first 16 hex characters of the SHA-256 of the canonical root path.
    PathDerived,
}

impl fmt::Display for WorkspaceIdKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Enrolled => "enrolled (.ah-workspace id; stable when the checkout moves)",
            Self::PathDerived => "path-derived (unenrolled; changes when the checkout moves)",
        })
    }
}

/// How the workspace was detected.
///
/// There is deliberately no "`.ah/` directory" method: `.ah/` is untracked
/// runtime state, and every repository that has run AH commands has one (its
/// semantic index), so it marks a member as often as a root
/// (`specs/Workspaces.md` §"Auto-Detection Algorithm").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetectionMethod {
    /// Explicit .ah-workspace file found.
    ExplicitMarker,
    /// Highest ancestor that groups VCS repositories.
    TopMostVcsParent,
    /// Single VCS repo is its own workspace.
    SingleRepoFallback,
}

/// Configuration from .ah-workspace file.
#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct WorkspaceConfig {
    /// The workspace's enrolled identity (`ws_<ULID>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<WorkspaceUid>,
    /// `true` while `id` comes from an offline enrollment that is not yet
    /// registered with a server (`specs/Workspace-Repositories.md`
    /// §"Identity"). Registration adopts the identity unchanged and clears it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub provisional: bool,
    /// Friendly name for the workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Explicit list of repository directory names (overrides auto-discovery).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repos: Option<Vec<String>>,
    /// Server URL override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// The workspace's configuration source. Absent means the root checkout
    /// (`specs/Workspace-Repositories.md` §"Configuration source and precedence").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<WorkspaceSourceDecl>,
}

/// An enrolled workspace identity: `ws_` followed by a
/// [ULID](https://github.com/ulid/spec) in its canonical 26-character Crockford
/// base32 form.
///
/// Opaque by design: no part of it is derived from paths, remotes or names, so
/// moving a checkout, changing membership or selecting a session subset never
/// changes it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct WorkspaceUid(String);

/// Crockford's base32 alphabet, the ULID encoding
/// (<https://www.crockford.com/base32.html>).
const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

impl WorkspaceUid {
    /// The prefix every workspace ID carries.
    pub const PREFIX: &'static str = "ws_";

    /// Parse `ws_<ULID>`. Accepts only the canonical upper-case form, so one
    /// workspace has one spelling.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let Some(ulid) = raw.strip_prefix(Self::PREFIX) else {
            return Err(format!("workspace id {raw:?} does not start with `ws_`"));
        };
        let valid = ulid.len() == 26
            && ulid.bytes().all(|b| CROCKFORD.contains(&b))
            // 26 base32 digits carry 130 bits; a ULID is 128, so the first digit
            // holds at most 3 bits.
            && ulid.as_bytes()[0] <= b'7';
        if valid {
            Ok(Self(raw.to_string()))
        } else {
            Err(format!(
                "workspace id {raw:?} is not `ws_` followed by a 26-character canonical ULID"
            ))
        }
    }

    /// A fresh identity: the current time in milliseconds and 80 random bits,
    /// encoded as a ULID.
    pub fn generate() -> Self {
        let millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as u64)
            .unwrap_or(0)
            & ((1u64 << 48) - 1);
        // UUIDv4 fixes six bits in bytes 6 and 8; bytes 0..6 and 10..16 are
        // fully random, which is 96 bits for the 80 a ULID needs.
        let random = uuid::Uuid::new_v4();
        let bytes = random.as_bytes();
        let mut entropy: u128 = 0;
        for byte in bytes[0..6].iter().chain(&bytes[10..14]) {
            entropy = (entropy << 8) | u128::from(*byte);
        }
        let value: u128 = (u128::from(millis) << 80) | entropy;
        let mut ulid = String::with_capacity(26);
        for index in 0..26 {
            let shift = 125 - 5 * index;
            ulid.push(CROCKFORD[((value >> shift) & 0x1f) as usize] as char);
        }
        Self(format!("{}{ulid}", Self::PREFIX))
    }

    /// The ID as written.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for WorkspaceUid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for WorkspaceUid {
    type Error = String;
    fn try_from(raw: String) -> Result<Self, Self::Error> {
        Self::parse(&raw)
    }
}

impl From<WorkspaceUid> for String {
    fn from(uid: WorkspaceUid) -> Self {
        uid.0
    }
}

/// VCS markers to look for when detecting repository roots.
const VCS_MARKERS: &[&str] = &[".git", ".hg", ".bzr", ".fossil"];

/// Detect the workspace root from the given working directory.
///
/// `specs/Workspaces.md` §"Auto-Detection Algorithm": an explicit
/// `.ah-workspace` marker, then the highest ancestor that groups repositories,
/// then the nearest repository. An `.ah/` directory is not a marker — a member
/// repository's own `.ah/` (its semantic index, committed recipes) must not make
/// that member its own workspace.
pub fn detect_workspace(cwd: &Path) -> Option<Workspace> {
    let cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());

    // Step 1: Explicit .ah-workspace marker
    if let Some(ws) = find_ancestor_with(&cwd, WORKSPACE_MARKER) {
        let (config, config_error) = match load_workspace_config(&ws) {
            Ok(config) => (Some(config), None),
            Err(error) => (None, Some(error)),
        };
        return Some(make_workspace(
            ws,
            DetectionMethod::ExplicitMarker,
            config,
            config_error,
        ));
    }

    // Step 2: The highest ancestor that groups repositories
    if let Some(ws) = find_top_most_vcs_parent(&cwd) {
        return Some(make_workspace(
            ws,
            DetectionMethod::TopMostVcsParent,
            None,
            None,
        ));
    }

    // Step 3: Single-repo fallback
    if let Some(repo_root) = find_single_vcs_root(&cwd) {
        return Some(make_workspace(
            repo_root,
            DetectionMethod::SingleRepoFallback,
            None,
            None,
        ));
    }

    // No VCS root at all: not a workspace.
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
    repos.sort();
    repos
}

/// The legacy `.ah/config.toml` files present in a workspace: the root's and
/// each member repository's.
///
/// No loader ever read these (`specs/Workspace-Repositories.md` §"Current
/// State"), and they are not read now: they are reported as unread and offered
/// for an explicit import, so that configuration a user wrote there neither
/// silently starts applying nor stays silently ignored.
pub fn legacy_ah_configs(workspace: &Workspace) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::iter::once(workspace.root.clone())
        .chain(enumerate_repos(&workspace.root))
        .map(|dir| dir.join(".ah").join("config.toml"))
        .filter(|path| path.is_file())
        .collect();
    found.sort();
    found.dedup();
    found
}

/// Write `.ah-workspace` at `root`, replacing any previous declaration.
///
/// The serializer for the marker's whole format — identity, name, repository
/// filter, server and configuration source — so every writer produces the same
/// file the detector parses. A marker that is a directory keeps being one: its
/// `config.toml` is written.
pub fn write_workspace_config(root: &Path, config: &WorkspaceConfig) -> anyhow::Result<PathBuf> {
    let marker = root.join(WORKSPACE_MARKER);
    let path = if marker.is_dir() {
        marker.join("config.toml")
    } else {
        marker
    };
    std::fs::write(&path, render_workspace_config(config)?)?;
    Ok(path)
}

/// The text [`write_workspace_config`] writes for `config`. Exposed so a writer
/// that must not go through a path (the descriptor-relative template apply in
/// `ah-workspace-template`) produces byte-identical files.
pub fn render_workspace_config(config: &WorkspaceConfig) -> anyhow::Result<String> {
    let rendered = toml::to_string_pretty(config)?;
    // An all-default declaration renders as nothing; a header keeps the file
    // clearly intentional and human-editable.
    Ok(if rendered.trim().is_empty() {
        "# Agent Harbor workspace configuration\n# See: ah workspace show\n".to_string()
    } else {
        rendered
    })
}

fn make_workspace(
    root: PathBuf,
    method: DetectionMethod,
    config: Option<WorkspaceConfig>,
    config_error: Option<String>,
) -> Workspace {
    let (id, id_kind) = match config.as_ref().and_then(|config| config.id.as_ref()) {
        Some(uid) => (uid.to_string(), WorkspaceIdKind::Enrolled),
        None => (workspace_id(&root), WorkspaceIdKind::PathDerived),
    };
    debug!(root = %root.display(), method = ?method, id = %id, "Detected workspace");
    Workspace {
        root,
        detection_method: method,
        config,
        config_error,
        id,
        id_kind,
    }
}

/// The path-derived local ID of an unenrolled workspace.
pub fn workspace_id(root: &Path) -> String {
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

/// The highest ancestor of `start` (inclusive) that **groups repositories**: it
/// directly contains a VCS-root child, and it either is itself a VCS root (a
/// workspace repository whose members are checked out inside it) or directly
/// contains at least two VCS roots.
///
/// "Highest" so every working directory inside one workspace — the root, a
/// member, a member's `.ah/`, a submodule nested in a member — resolves to the
/// same root. A member that has its own nested repository (a submodule) also
/// groups repositories, and only the highest grouping ancestor is the
/// workspace. A lone repository in an ordinary directory is not grouped by that
/// directory; it is its own workspace (the single-repo fallback).
///
/// The walk stops at the filesystem root and its children, the user's home and
/// the system temporary directory, so unrelated repositories beside them —
/// concurrent test fixtures in a shared temp directory in particular — never
/// join a workspace.
fn find_top_most_vcs_parent(start: &Path) -> Option<PathBuf> {
    let mut highest = None;
    let mut current = Some(start.to_path_buf());
    while let Some(dir) = current {
        if is_system_root_or_child(&dir) {
            break;
        }
        let children = count_vcs_root_children(&dir);
        if children > 0 && (children > 1 || is_vcs_root(&dir)) {
            highest = Some(dir.clone());
        }
        current = dir.parent().map(|p| p.to_path_buf());
    }
    highest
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

pub(crate) fn is_vcs_root(dir: &Path) -> bool {
    VCS_MARKERS.iter().any(|marker| dir.join(marker).exists())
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

/// Parse `.ah-workspace` (a TOML file, or a directory holding `config.toml`).
///
/// Errors are returned rather than swallowed: a declaration that does not parse
/// would otherwise silently drop the workspace's identity and configuration
/// source, and the next command would resolve a different workspace without
/// saying so.
fn load_workspace_config(workspace_root: &Path) -> Result<WorkspaceConfig, String> {
    let marker = workspace_root.join(WORKSPACE_MARKER);
    let path = if marker.is_dir() {
        marker.join("config.toml")
    } else {
        marker
    };
    let content = match std::fs::read_to_string(&path) {
        Ok(content) => content,
        // A marker directory without `config.toml` declares a root and nothing else.
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound && path.ends_with("config.toml") =>
        {
            return Ok(WorkspaceConfig::default());
        }
        Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
    };
    parse_workspace_config(&content)
        .map_err(|message| format!("{} is invalid: {message}", path.display()))
}

/// Parse the text of a `.ah-workspace` declaration. Exposed so a reader that
/// must not go through a path (the handle-relative template planner in
/// `ah-workspace-template`) parses exactly what the detector parses. The error
/// is the parser's message, without a file name.
pub fn parse_workspace_config(content: &str) -> Result<WorkspaceConfig, String> {
    toml::from_str(content).map_err(|error| error.message().to_string())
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
    #[serial_test::parallel(env)]
    fn test_workspace_single_repo() {
        let tmp = TempDir::new().unwrap();
        let repo = create_dir(tmp.path(), "my-repo");
        create_dir(&repo, ".git");

        let ws = detect_workspace(&repo).unwrap();
        assert_eq!(ws.root, std::fs::canonicalize(&repo).unwrap());
        assert_eq!(ws.detection_method, DetectionMethod::SingleRepoFallback);
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    /// `.ah/` is runtime state, not a workspace marker: a directory holding one
    /// is not promoted to a workspace root (regression for the 2026-10-09 issue
    /// in which a member's `.ah/` made it its own workspace).
    #[test]
    #[serial_test::parallel(env)]
    fn test_ah_directory_is_not_a_workspace_marker() {
        let tmp = TempDir::new().unwrap();
        let project = create_dir(tmp.path(), "project");
        create_dir(&project, ".ah");
        let sub = create_dir(&project, "sub");
        assert!(detect_workspace(&sub).is_none());

        // ... and once it is a repository, the repository is the workspace,
        // found as a repository rather than through its `.ah/`.
        create_dir(&project, ".git");
        let ws = detect_workspace(&sub).unwrap();
        assert_eq!(ws.root, std::fs::canonicalize(&project).unwrap());
        assert_eq!(ws.detection_method, DetectionMethod::SingleRepoFallback);
    }

    /// A workspace repository with members checked out inside it, one member
    /// carrying its own `.ah/` and a nested repository: every working directory
    /// resolves to the workspace root.
    #[test]
    #[serial_test::parallel(env)]
    fn test_member_ah_directories_do_not_split_the_workspace() {
        let tmp = TempDir::new().unwrap();
        let root = create_dir(tmp.path(), "ws");
        create_dir(&root, ".git");
        create_dir(&root, "member-a/.git");
        create_dir(&root, "member-a/.ah");
        create_dir(&root, "member-a/nested/.git");
        create_dir(&root, "member-b/.git");
        create_dir(&root, "member-b/.ah");
        let canonical_root = std::fs::canonicalize(&root).unwrap();
        for dir in [
            root.clone(),
            root.join("member-a"),
            root.join("member-a/.ah"),
            root.join("member-a/nested"),
            root.join("member-b/.ah"),
        ] {
            let ws = detect_workspace(&dir).unwrap();
            assert_eq!(ws.root, canonical_root, "from {}", dir.display());
            assert_eq!(ws.id_kind, WorkspaceIdKind::PathDerived);
        }
    }

    /// A lone repository is not grouped by the ordinary directory it sits in.
    #[test]
    #[serial_test::parallel(env)]
    fn test_lone_repository_is_its_own_workspace() {
        let tmp = TempDir::new().unwrap();
        let parent = create_dir(tmp.path(), "projects");
        let repo = create_dir(&parent, "app");
        create_dir(&repo, ".git");
        let ws = detect_workspace(&repo).unwrap();
        assert_eq!(ws.root, std::fs::canonicalize(&repo).unwrap());
        assert_eq!(ws.detection_method, DetectionMethod::SingleRepoFallback);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_enrolled_id_comes_from_the_marker() {
        let tmp = TempDir::new().unwrap();
        let root = create_dir(tmp.path(), "ws");
        let uid = WorkspaceUid::generate();
        write_workspace_config(
            &root,
            &WorkspaceConfig {
                id: Some(uid.clone()),
                ..WorkspaceConfig::default()
            },
        )
        .unwrap();
        let ws = detect_workspace(&root).unwrap();
        assert_eq!(ws.id, uid.as_str());
        assert_eq!(ws.id_kind, WorkspaceIdKind::Enrolled);
        assert!(ws.config_error.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_invalid_marker_is_reported_not_ignored() {
        let tmp = TempDir::new().unwrap();
        let root = create_dir(tmp.path(), "ws");
        create_file(&root, ".ah-workspace", "id = \"ws_not-a-ulid\"\n");
        let ws = detect_workspace(&root).unwrap();
        assert!(ws.config.is_none());
        let error = ws.config_error.expect("the invalid id is reported");
        assert!(error.contains("ULID"), "{error}");
        assert_eq!(ws.id_kind, WorkspaceIdKind::PathDerived);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_workspace_uid_round_trip_and_validation() {
        let uid = WorkspaceUid::generate();
        assert!(uid.as_str().starts_with("ws_"));
        assert_eq!(uid.as_str().len(), 3 + 26);
        assert_eq!(WorkspaceUid::parse(uid.as_str()).unwrap(), uid);
        assert_ne!(WorkspaceUid::generate(), uid, "two identities collided");
        for bad in [
            "01J9Z3K7Q8M2N4P6R8S0T2V4W6",
            "ws_01J9Z3K7Q8M2N4P6R8S0T2V4W",
            "ws_01j9z3k7q8m2n4p6r8s0t2v4w6",
            "ws_81J9Z3K7Q8M2N4P6R8S0T2V4W6",
            "ws_01J9Z3K7Q8M2N4P6R8S0T2V4WU",
        ] {
            assert!(WorkspaceUid::parse(bad).is_err(), "{bad} parsed");
        }
        assert!(WorkspaceUid::parse("ws_01J9Z3K7Q8M2N4P6R8S0T2V4W6").is_ok());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_workspace_enumerate_repos() {
        let tmp = TempDir::new().unwrap();
        create_dir(tmp.path(), "repo-a/.git");
        create_dir(tmp.path(), "repo-b/.git");
        create_dir(tmp.path(), "not-a-repo");

        let repos = enumerate_repos(tmp.path());
        assert_eq!(repos.len(), 2);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_workspace_id_stable() {
        let tmp = TempDir::new().unwrap();
        let id1 = workspace_id(tmp.path());
        let id2 = workspace_id(tmp.path());
        assert_eq!(id1, id2);
        assert_eq!(id1.len(), 16); // Truncated hex
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_no_workspace_in_empty_dir() {
        let tmp = TempDir::new().unwrap();
        let sub = create_dir(tmp.path(), "empty");
        assert!(detect_workspace(&sub).is_none());
    }
}

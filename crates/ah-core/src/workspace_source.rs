// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The workspace's **configuration source**: which one repository's
//! `.agents/workspace.toml` becomes the workspace-file configuration layer, at
//! which revision, and with which trust tier.
//!
//! `specs/Workspace-Repositories.md` §"Configuration source and precedence".
//! Exactly one source is selected:
//!
//! - **root** (the default when `.ah-workspace` declares none) — the root
//!   checkout's working-tree `.agents/workspace.toml`;
//! - **dedicated** — a named repository inside the workspace, at a pinned commit
//!   and path, read from the Git object store rather than the working tree;
//! - **db-only** — no file at all: the workspace's configuration lives in the
//!   DB workspace scope.
//!
//! No member's `.agents/workspace.toml` is ever discovered. `.agents/config.toml`
//! stays the *repo* scope, a different layer, even when both files live in the
//! one repository of a single-repo workspace.
//!
//! # The enrollment seam
//!
//! The trust tier of the loaded file depends on the workspace's enrollment
//! ([`config_core::workspace_file::EnrolledSource`]). The resolver takes it as an
//! argument and never reads it from the checkout: an accepted revision recorded
//! in a file the checkout carries would let any repository enroll itself.
//! Enrollment storage is a separate deliverable; until it exists callers pass
//! `None`, which is the truthful answer, and every loaded revision is untrusted.

use crate::workspace::{Workspace, is_vcs_root};
use ah_process_output::ReliableOutput;
use config_core::workspace_file::{
    EnrolledSource, LoadedRevision, SourceLocator, SourceRevision, WORKSPACE_FILE_PATH,
    WorkspaceFileLayer,
};
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

/// The `[source]` table of `.ah-workspace`.
///
/// ```toml
/// [source]
/// kind = "dedicated"
/// repo = "workspace-config"   # repository path, relative to the workspace root
/// rev = "<full commit id>"    # pinned
/// path = "agents/workspace.toml"
/// ```
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(try_from = "RawSourceDecl", into = "RawSourceDecl")]
pub enum WorkspaceSourceDecl {
    /// The root checkout's `.agents/workspace.toml`.
    Root,
    /// A dedicated repository at a pinned commit and path.
    Dedicated {
        /// The repository, relative to the workspace root.
        repo: String,
        /// The pinned commit: a full commit id.
        rev: String,
        /// The file, relative to that repository.
        path: String,
    },
    /// No workspace file: configuration comes from the DB workspace scope only.
    DbOnly,
}

/// The `[source]` table as written, before its shape is checked.
///
/// serde's internally tagged enums do not honour `deny_unknown_fields` for
/// unit variants, so `kind = "root"` with a stray `repo` would be accepted and
/// the stray key silently ignored. A declaration that says more than its kind
/// allows is a mistake worth reporting, so the table is read flat and checked.
#[derive(serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct RawSourceDecl {
    kind: RawSourceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path: Option<String>,
}

#[derive(Clone, Copy, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
enum RawSourceKind {
    Root,
    Dedicated,
    DbOnly,
}

impl TryFrom<RawSourceDecl> for WorkspaceSourceDecl {
    type Error = String;

    fn try_from(raw: RawSourceDecl) -> Result<Self, Self::Error> {
        match (raw.kind, raw.repo, raw.rev, raw.path) {
            (RawSourceKind::Root, None, None, None) => Ok(Self::Root),
            (RawSourceKind::DbOnly, None, None, None) => Ok(Self::DbOnly),
            (RawSourceKind::Dedicated, Some(repo), Some(rev), Some(path)) => {
                Ok(Self::Dedicated { repo, rev, path })
            }
            (RawSourceKind::Dedicated, ..) => {
                Err("a dedicated [source] needs `repo`, `rev` and `path`".to_string())
            }
            (RawSourceKind::Root | RawSourceKind::DbOnly, ..) => {
                Err("`repo`, `rev` and `path` apply only to a dedicated [source]".to_string())
            }
        }
    }
}

impl From<WorkspaceSourceDecl> for RawSourceDecl {
    fn from(decl: WorkspaceSourceDecl) -> Self {
        let (kind, repo, rev, path) = match decl {
            WorkspaceSourceDecl::Root => (RawSourceKind::Root, None, None, None),
            WorkspaceSourceDecl::DbOnly => (RawSourceKind::DbOnly, None, None, None),
            WorkspaceSourceDecl::Dedicated { repo, rev, path } => {
                (RawSourceKind::Dedicated, Some(repo), Some(rev), Some(path))
            }
        };
        Self {
            kind,
            repo,
            rev,
            path,
        }
    }
}

/// Which of the three sources is selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceSourceKind {
    /// The root checkout.
    Root,
    /// A dedicated repository at a pinned revision.
    Dedicated,
    /// The DB workspace scope only.
    DbOnly,
}

impl fmt::Display for WorkspaceSourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Root => "root",
            Self::Dedicated => "dedicated",
            Self::DbOnly => "db-only",
        })
    }
}

/// Why that source is the selected one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceOrigin {
    /// Declared by the `[source]` table of this `.ah-workspace`.
    Declared(PathBuf),
    /// No declaration: the root checkout is the source by default.
    Default,
}

impl fmt::Display for SourceOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Declared(marker) => write!(f, "declared by [source] in {}", marker.display()),
            Self::Default => f.write_str("default (no [source] declared in .ah-workspace)"),
        }
    }
}

/// What came of reading the selected source.
#[derive(Debug, Clone)]
pub enum SourceOutcome {
    /// The workspace file was read; this is the layer to merge.
    Loaded(WorkspaceFileLayer),
    /// The root source has no `.agents/workspace.toml`. Not an error.
    Absent,
    /// The DB-only source has no file.
    ///
    /// The DB workspace scope is where its configuration lives: client-side
    /// resolution merges that layer, keyed by the workspace's enrolled identity,
    /// at `Scope::DbWorkspace` (`ah_cli::workspace_db_layer`). Nothing is read
    /// here.
    DatabaseOnly,
    /// The source could not be read. Nothing is merged for it, and the reason is
    /// reported rather than replaced by another source.
    Failed(String),
}

/// The resolved configuration source of a workspace.
#[derive(Debug, Clone)]
pub struct WorkspaceSource {
    /// Which source is selected.
    pub kind: WorkspaceSourceKind,
    /// Why it is the selected one.
    pub origin: SourceOrigin,
    /// The repository holding the file, when the source has one.
    pub repository: Option<PathBuf>,
    /// The file's path inside that repository, when the source has one.
    pub path: Option<String>,
    /// What came of reading it.
    pub outcome: SourceOutcome,
}

impl WorkspaceSource {
    /// The layer to merge at the workspace-file scope, if one was read.
    pub fn layer(&self) -> Option<&WorkspaceFileLayer> {
        match &self.outcome {
            SourceOutcome::Loaded(layer) => Some(layer),
            _ => None,
        }
    }

    /// The revision the file was read at, if one was read.
    pub fn revision(&self) -> Option<&LoadedRevision> {
        self.layer().map(|layer| &layer.loaded_revision)
    }
}

/// Resolve `workspace`'s configuration source.
///
/// Never fails: a source that cannot be read is reported as
/// [`SourceOutcome::Failed`] and contributes no layer. Falling back to another
/// source would load configuration from a file nobody selected.
pub fn resolve_workspace_source(
    workspace: &Workspace,
    enrolled: Option<&EnrolledSource>,
) -> WorkspaceSource {
    let marker = workspace.root.join(crate::workspace::WORKSPACE_MARKER);
    if let Some(error) = &workspace.config_error {
        return WorkspaceSource {
            kind: WorkspaceSourceKind::Root,
            origin: SourceOrigin::Declared(marker),
            repository: None,
            path: None,
            outcome: SourceOutcome::Failed(format!(
                "no configuration source is selected because .ah-workspace is invalid: {error}"
            )),
        };
    }
    let declared = workspace.config.as_ref().and_then(|config| config.source.clone());
    let origin = match declared {
        Some(_) => SourceOrigin::Declared(marker),
        None => SourceOrigin::Default,
    };
    match declared.unwrap_or(WorkspaceSourceDecl::Root) {
        WorkspaceSourceDecl::Root => resolve_root(&workspace.root, origin, enrolled),
        WorkspaceSourceDecl::Dedicated { repo, rev, path } => {
            resolve_dedicated(&workspace.root, origin, &repo, &rev, &path, enrolled)
        }
        WorkspaceSourceDecl::DbOnly => WorkspaceSource {
            kind: WorkspaceSourceKind::DbOnly,
            origin,
            repository: None,
            path: None,
            outcome: SourceOutcome::DatabaseOnly,
        },
    }
}

/// The root checkout's working-tree `.agents/workspace.toml`.
///
/// The bytes read are the working tree's, because that is what the developer
/// edits. Their revision is `HEAD` only when they are byte-for-byte the file at
/// `HEAD`; an uncommitted edit, an untracked file or a root outside version
/// control is [`LoadedRevision::Uncommitted`], which no enrollment trusts.
fn resolve_root(
    root: &Path,
    origin: SourceOrigin,
    enrolled: Option<&EnrolledSource>,
) -> WorkspaceSource {
    let file = root.join(WORKSPACE_FILE_PATH);
    let source = |outcome| WorkspaceSource {
        kind: WorkspaceSourceKind::Root,
        origin: origin.clone(),
        repository: Some(root.to_path_buf()),
        path: Some(WORKSPACE_FILE_PATH.to_string()),
        outcome,
    };
    match file.try_exists() {
        Ok(false) => return source(SourceOutcome::Absent),
        Ok(true) => {}
        Err(error) => {
            return source(SourceOutcome::Failed(format!(
                "cannot inspect {}: {error}",
                file.display()
            )));
        }
    }
    let contents = match std::fs::read_to_string(&file) {
        Ok(contents) => contents,
        Err(error) => {
            return source(SourceOutcome::Failed(format!(
                "cannot read {}: {error}",
                file.display()
            )));
        }
    };
    let loaded_revision = committed_revision_of(root, WORKSPACE_FILE_PATH, contents.as_bytes());
    source(SourceOutcome::Loaded(WorkspaceFileLayer {
        locator: SourceLocator {
            repository: ".".to_string(),
            path: WORKSPACE_FILE_PATH.to_string(),
        },
        origin: file.display().to_string(),
        contents,
        loaded_revision,
        enrolled: enrolled.cloned(),
    }))
}

/// `HEAD` when `contents` is exactly `path`'s blob at `HEAD` in `repo`, else
/// [`LoadedRevision::Uncommitted`]. Any Git failure — no repository, no commits,
/// the path not tracked — is the uncommitted answer: it can only ever cost trust.
fn committed_revision_of(repo: &Path, path: &str, contents: &[u8]) -> LoadedRevision {
    if !is_vcs_root(repo) {
        return LoadedRevision::Uncommitted;
    }
    let Ok(head) = git_stdout(repo, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]) else {
        return LoadedRevision::Uncommitted;
    };
    let Ok(head) = SourceRevision::parse(String::from_utf8_lossy(&head).trim()) else {
        return LoadedRevision::Uncommitted;
    };
    match git_stdout(repo, &["cat-file", "blob", &format!("{head}:{path}")]) {
        Ok(committed) if committed == contents => LoadedRevision::Commit(head),
        _ => LoadedRevision::Uncommitted,
    }
}

/// A dedicated repository's file at its pinned commit, read from the object
/// store. The working tree is not consulted, so a checkout of a different
/// revision — or uncommitted edits — never changes what is loaded.
fn resolve_dedicated(
    root: &Path,
    origin: SourceOrigin,
    repo: &str,
    rev: &str,
    path: &str,
    enrolled: Option<&EnrolledSource>,
) -> WorkspaceSource {
    let repository = relative_path(repo).map(|relative| root.join(relative));
    let mut source = WorkspaceSource {
        kind: WorkspaceSourceKind::Dedicated,
        origin,
        repository: repository.clone().ok(),
        path: Some(path.to_string()),
        outcome: SourceOutcome::Absent,
    };
    let loaded = (|| -> Result<WorkspaceFileLayer, String> {
        let repository = repository.map_err(|error| format!("[source] repo: {error}"))?;
        relative_path(path).map_err(|error| format!("[source] path: {error}"))?;
        let revision = SourceRevision::parse(rev)
            .map_err(|error| format!("[source] rev must pin a commit: {error}"))?;
        if !is_vcs_root(&repository) {
            return Err(format!(
                "[source] repo {} is not a repository checked out in the workspace",
                repository.display()
            ));
        }
        git_stdout(
            &repository,
            &["cat-file", "-e", &format!("{revision}^{{commit}}")],
        )
        .map_err(|_| {
            format!(
                "the pinned commit {revision} is not present in {}; fetch it first",
                repository.display()
            )
        })?;
        let bytes = git_stdout(
            &repository,
            &["cat-file", "blob", &format!("{revision}:{path}")],
        )
        .map_err(|_| {
            format!(
                "{path} does not exist at the pinned commit {revision} of {}",
                repository.display()
            )
        })?;
        let contents = String::from_utf8(bytes).map_err(|_| {
            format!(
                "{path} at {revision} of {} is not UTF-8",
                repository.display()
            )
        })?;
        Ok(WorkspaceFileLayer {
            locator: SourceLocator {
                repository: repo.trim_end_matches('/').to_string(),
                path: path.to_string(),
            },
            origin: format!("{}@{revision}:{path}", repository.display()),
            contents,
            loaded_revision: LoadedRevision::Commit(revision),
            enrolled: enrolled.cloned(),
        })
    })();
    source.outcome = match loaded {
        Ok(layer) => SourceOutcome::Loaded(layer),
        Err(error) => SourceOutcome::Failed(error),
    };
    source
}

/// A `/`-separated relative path with only normal components: no root, no
/// `..`, no `.`-only path. Keeps a declared source inside the workspace.
fn relative_path(raw: &str) -> Result<PathBuf, String> {
    let path = Path::new(raw);
    if raw.is_empty() {
        return Err("is empty".to_string());
    }
    let mut normal = 0usize;
    for component in path.components() {
        match component {
            Component::Normal(_) => normal += 1,
            Component::CurDir => {}
            _ => {
                return Err(format!(
                    "{raw:?} must be a relative path inside the workspace"
                ));
            }
        }
    }
    if normal == 0 {
        return Err(format!("{raw:?} names no file or directory"));
    }
    Ok(path.to_path_buf())
}

/// Run `git -C repo <args>` and return its stdout, or an error on any failure.
///
/// Only plumbing that reads objects and refs (`rev-parse`, `cat-file`) is run,
/// so no repository-configured hook, filter or fsmonitor executes.
///
/// The variables that relocate a repository are removed: `ah` run from a Git
/// hook (or under any wrapper that exports `GIT_DIR`) would otherwise read the
/// exported repository's objects instead of `repo`'s.
fn git_stdout(repo: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_NAMESPACE")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .reliable_output()
        .map_err(|error| format!("cannot run git: {error}"))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn source_declarations_parse_and_reject_unknown_keys() {
        let parse = |text: &str| toml::from_str::<crate::workspace::WorkspaceConfig>(text);
        assert_eq!(
            parse("[source]\nkind = \"root\"\n").unwrap().source,
            Some(WorkspaceSourceDecl::Root)
        );
        assert_eq!(
            parse("[source]\nkind = \"db-only\"\n").unwrap().source,
            Some(WorkspaceSourceDecl::DbOnly)
        );
        assert_eq!(
            parse(
                "[source]\nkind = \"dedicated\"\nrepo = \"cfg\"\nrev = \"abc\"\npath = \"w.toml\"\n"
            )
            .unwrap()
            .source,
            Some(WorkspaceSourceDecl::Dedicated {
                repo: "cfg".to_string(),
                rev: "abc".to_string(),
                path: "w.toml".to_string(),
            })
        );
        assert!(parse("[source]\nkind = \"root\"\nrepo = \"x\"\n").is_err());
        assert!(parse("[source]\nkind = \"sibling\"\n").is_err());
        assert!(parse("[source]\nkind = \"dedicated\"\nrepo = \"cfg\"\n").is_err());
        assert!(parse("[source]\nkind = \"db-only\"\nunknown = 1\n").is_err());
        // What the writer emits, the reader reads back.
        for decl in [
            WorkspaceSourceDecl::Root,
            WorkspaceSourceDecl::DbOnly,
            WorkspaceSourceDecl::Dedicated {
                repo: "cfg".to_string(),
                rev: "abc".to_string(),
                path: "w.toml".to_string(),
            },
        ] {
            let config = crate::workspace::WorkspaceConfig {
                source: Some(decl.clone()),
                ..Default::default()
            };
            let text = toml::to_string_pretty(&config).expect("serialize");
            assert_eq!(
                parse(&text).expect("round trip").source,
                Some(decl),
                "{text}"
            );
        }
    }

    /// A dedicated source that cannot be read loads nothing and says why —
    /// for an unpinned revision, a commit the repository lacks, and a path the
    /// pinned tree lacks — and never falls back to the root's file.
    #[test]
    #[serial_test::parallel(env)]
    fn unreadable_dedicated_sources_are_reported_not_substituted() {
        use ah_repo::test_helpers::multi_repo::WorkspaceFixture;
        let fixture = WorkspaceFixture::builder().member("cfg").build().expect("fixture");
        let cfg = fixture.member("cfg").expect("cfg");
        let pinned = fixture
            .commit_files(&cfg, &[("ws.toml", "editor = \"x\"\n")], "ws")
            .expect("commit");
        fixture
            .commit_files(
                &fixture.root,
                &[(WORKSPACE_FILE_PATH, "editor = \"root\"\n")],
                "root",
            )
            .expect("root file");
        let missing_commit = "0".repeat(40);
        let cases = [
            (pinned[..12].to_string(), "ws.toml", "must pin a commit"),
            (missing_commit, "ws.toml", "is not present"),
            (
                pinned.clone(),
                "absent.toml",
                "does not exist at the pinned commit",
            ),
        ];
        for (rev, path, expected) in cases {
            crate::workspace::write_workspace_config(
                &fixture.root,
                &crate::workspace::WorkspaceConfig {
                    source: Some(WorkspaceSourceDecl::Dedicated {
                        repo: "cfg".to_string(),
                        rev: rev.clone(),
                        path: path.to_string(),
                    }),
                    ..Default::default()
                },
            )
            .expect("marker");
            let workspace = crate::workspace::detect_workspace(&fixture.root).expect("workspace");
            let source = resolve_workspace_source(&workspace, None);
            match &source.outcome {
                SourceOutcome::Failed(reason) => {
                    assert!(reason.contains(expected), "{rev} {path}: {reason}")
                }
                other => panic!("{rev} {path}: expected a failure, got {other:?}"),
            }
            assert!(source.layer().is_none());
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn declared_paths_must_stay_inside_the_workspace() {
        assert!(relative_path("cfg").is_ok());
        assert!(relative_path("nested/cfg/").is_ok());
        for bad in ["", ".", "../cfg", "cfg/../../x", "/etc/agent-harbor"] {
            assert!(relative_path(bad).is_err(), "{bad:?} accepted");
        }
    }
}

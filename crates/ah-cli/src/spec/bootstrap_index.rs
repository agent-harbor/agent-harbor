// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah spec bootstrap-index` — the deterministic Workspace Index generator.
//!
//! The normative contract is `specs/Spec-Index-Agent.md` § "Workspace Index"
//! and § "ah spec bootstrap-index"; the file it writes is Group 1 of the
//! Manager's three-part context (`specs/Manager-Agent.md` `FM-AREQ22`, § "The
//! Manager's Three-Part Context"), and the standing-state file it initialises is
//! the header of Group 3, the Manager Journal.
//!
//! The work splits into three pure-ish stages so each can be reused and tested
//! on its own:
//!
//! 1. [`discover_workspace`] walks the workspace (real directories only, never a
//!    symlink, never a VCS, tool-state or dependency directory, a Git
//!    bare-layout directory, or anything the repository's Git ignore rules
//!    exclude) and returns an inventory: every repository, the `README*` files
//!    at its root and the Markdown files under its `specs/` and
//!    `ah-lib/specs/`, each with a title and first prose paragraph.
//! 2. [`render_workspace_index`] turns the inventory into the index bytes. The
//!    output depends only on the inventory and on where the index is written
//!    (its links are relative to that directory): no timestamp, absolute host
//!    path or directory name of the checkout, so sibling checkouts of one
//!    workspace produce the same bytes and a rerun over unchanged inputs is
//!    byte-identical.
//! 3. [`bootstrap_index`] resolves and checks both output paths, prepares both
//!    outputs, and only then publishes them: the standing state is created
//!    exclusively when absent (never rewritten), and the index is renamed into
//!    place from a same-directory temporary file, so a failure never leaves a
//!    partial index behind. The standing state is published before the index
//!    is renamed (operator decision 2026-11-15, stated in the spec), so a
//!    standing-state creation failure leaves the previous index in place; a
//!    rename failure after the standing state was created fails the run, and
//!    a rerun retains that standing state.
//!
//! Every failure is a [`BootstrapIndexError`] naming the path involved; nothing
//! here prints or exits, so the CLI in `spec.rs` is a thin wrapper.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use ignore::gitignore::{Gitignore, GitignoreBuilder};

/// First line of Part 1 (`specs/Spec-Index-Agent.md` § "Workspace Index").
pub const PART1_HEADING: &str = "# Part 1 — Workspace & Project Overview";
/// First line of Part 2.
pub const PART2_HEADING: &str = "# Part 2 — Specification Index";
/// The single headline of an initial standing-state file.
pub const STANDING_STATE_HEADLINE: &str = "* Standing State";

/// How the workspace root's group is labelled: its workspace-relative path.
/// The root's directory name is not used, since it differs between sibling
/// checkouts of the same workspace and the index must not depend on the host.
pub const WORKSPACE_ROOT_LABEL: &str = "`.`";

/// Directory names discovery never enters, exactly the ones
/// `specs/Spec-Index-Agent.md` § "Workspace Index" names (VCS metadata and
/// object stores, workspace-tool state, dependency trees). They are skipped
/// whatever the ignore rules say; every other cache or build-output directory
/// is skipped when the repository's Git ignore rules exclude it (operator
/// decision 2026-11-15), so no further names are listed here.
pub const SKIPPED_DIRECTORIES: &[&str] = &[
    ".git",
    ".repo",
    ".repro",
    ".direnv",
    ".yarn",
    "node_modules",
    "target",
    "vendor",
];

/// The directories, relative to a repository root, whose Markdown files are
/// that repository's specifications.
const SPEC_DIRECTORIES: &[&[&str]] = &[&["specs"], &["ah-lib", "specs"]];

/// The file-name extensions of a Markdown file, compared ASCII
/// case-insensitively (`.md`, `.MD`, `.markdown`, …).
pub const MARKDOWN_EXTENSIONS: &[&str] = &["md", "markdown"];

/// The prefix of a repository's root README files (case-sensitive).
const README_PREFIX: &str = "README";

/// A failure of the generator. Each variant names the path it concerns.
#[derive(Debug, thiserror::Error)]
pub enum BootstrapIndexError {
    /// The workspace root does not exist, is not a directory, or cannot be
    /// resolved.
    #[error("invalid workspace {}: {reason}", path.display())]
    InvalidWorkspace { path: PathBuf, reason: String },
    /// A directory could not be listed (or an entry of it inspected).
    #[error("cannot traverse {}: {source}", path.display())]
    Traverse { path: PathBuf, source: io::Error },
    /// An owned input (README or specification) could not be read.
    #[error("cannot read {}: {source}", path.display())]
    Read { path: PathBuf, source: io::Error },
    /// An owned input's content, or the name of a repository or owned file,
    /// is not UTF-8.
    #[error("{} is not valid UTF-8 ({what})", path.display())]
    NotUtf8 { path: PathBuf, what: &'static str },
    /// The index output path is not acceptable.
    #[error("refusing to write the Workspace Index to {}: {reason}", path.display())]
    InvalidOutput { path: PathBuf, reason: String },
    /// Writing an output failed.
    #[error("cannot write {}: {source}", path.display())]
    Write { path: PathBuf, source: io::Error },
    /// The standing-state file cannot be initialised.
    #[error("cannot initialize the standing state {}: {reason}", path.display())]
    StandingState { path: PathBuf, reason: String },
    /// A Git ignore file's patterns could not be compiled into a matcher.
    #[error("cannot use the ignore rules of {}: {reason}", path.display())]
    IgnoreRules { path: PathBuf, reason: String },
}

type Result<T> = std::result::Result<T, BootstrapIndexError>;

/// A path relative to the workspace root, held as UTF-8 components so it
/// orders component by component (`a/b` before `a-b`, the root first) and
/// renders with `/` on every host.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct WorkspacePath(pub Vec<String>);

impl WorkspacePath {
    /// Whether this is the workspace root itself.
    pub fn is_root(&self) -> bool {
        self.0.is_empty()
    }

    /// The `/`-joined form (`""` for the root).
    pub fn joined(&self) -> String {
        self.0.join("/")
    }
}

/// One README or specification file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexedDocument {
    /// Workspace-relative path.
    pub path: WorkspacePath,
    /// The first heading, reduced to plain inline text.
    pub title: Option<String>,
    /// The first prose paragraph, reduced to plain inline text.
    pub summary: Option<String>,
}

/// One discovered repository and the files it owns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepositoryInventory {
    /// Workspace-relative path; empty for the workspace root.
    pub path: WorkspacePath,
    /// Root `README*` files, ordered by path.
    pub readmes: Vec<IndexedDocument>,
    /// Markdown files under `specs/` and `ah-lib/specs/`, ordered by path.
    pub specs: Vec<IndexedDocument>,
}

/// Everything the index is rendered from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceInventory {
    /// Repositories ordered by path, the workspace root first.
    pub repositories: Vec<RepositoryInventory>,
}

impl WorkspaceInventory {
    /// Total number of indexed specifications.
    pub fn specification_count(&self) -> usize {
        self.repositories.iter().map(|repo| repo.specs.len()).sum()
    }
}

/// Discovery inputs beyond the workspace root.
#[derive(Clone, Debug, Default)]
pub struct DiscoveryOptions {
    /// Git's global excludes file (`core.excludesFile`), applied to every
    /// repository below its `$GIT_DIR/info/exclude` and `.gitignore` files.
    /// `None`, or a path that does not exist, adds no rule. The CLI passes
    /// [`global_excludes_path`]; a library caller passes it explicitly, so the
    /// result never depends on whoever happens to run a test.
    pub global_excludes: Option<PathBuf>,
    /// Real file paths that are never discovered. [`bootstrap_index`] puts the
    /// index output here, so an index written under a spec directory is not
    /// indexed as a specification (or a README) on the next run.
    pub excluded_files: Vec<PathBuf>,
}

/// Git's global excludes file for the current user: `core.excludesFile` from
/// `~/.gitconfig` or `$XDG_CONFIG_HOME/git/config`, else
/// `$XDG_CONFIG_HOME/git/ignore` (https://git-scm.com/docs/gitignore#_description,
/// https://git-scm.com/docs/git-config#Documentation/git-config.txt-coreexcludesFile).
pub fn global_excludes_path() -> Option<PathBuf> {
    ignore::gitignore::gitconfig_excludes_path()
}

/// Walk `root` and inventory its repositories.
///
/// `root` should be canonical, so the paths the walk builds by joining entry
/// names onto it are the real ones (and compare equal to
/// [`DiscoveryOptions::excluded_files`]).
pub fn discover_workspace(root: &Path, options: &DiscoveryOptions) -> Result<WorkspaceInventory> {
    let metadata = fs::metadata(root).map_err(|source| BootstrapIndexError::InvalidWorkspace {
        path: root.to_path_buf(),
        reason: source.to_string(),
    })?;
    if !metadata.is_dir() {
        return Err(BootstrapIndexError::InvalidWorkspace {
            path: root.to_path_buf(),
            reason: "not a directory".into(),
        });
    }
    let global_excludes = match &options.global_excludes {
        Some(path) => read_ignore_file(path)?.map(|text| (path.clone(), text)),
        None => None,
    };
    let mut walker = Walker {
        repositories: vec![RepositoryInventory {
            path: WorkspacePath::default(),
            readmes: Vec::new(),
            specs: Vec::new(),
        }],
        excluded_files: &options.excluded_files,
        global_excludes,
    };
    // The selected root is a repository even without Git metadata, so its
    // `.gitignore` files apply like any other repository's.
    let root_rules = walker.repository_rules(root)?;
    walker.walk(root, &[], 0, &root_rules)?;
    let mut repositories = walker.repositories;
    for repo in &mut repositories {
        repo.readmes.sort_by(|a, b| a.path.cmp(&b.path));
        repo.specs.sort_by(|a, b| a.path.cmp(&b.path));
    }
    repositories.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(WorkspaceInventory { repositories })
}

struct Walker<'a> {
    repositories: Vec<RepositoryInventory>,
    excluded_files: &'a [PathBuf],
    /// The global excludes file and its text, read once per run.
    global_excludes: Option<(PathBuf, String)>,
}

/// The Git ignore rules in effect in one directory of one repository, with
/// Git's precedence (https://git-scm.com/docs/gitignore#_description): the
/// `.gitignore` files from the repository root down to the directory, a deeper
/// file overriding a shallower one, then `$GIT_DIR/info/exclude`, then
/// `core.excludesFile`. Within one matcher the last matching pattern wins,
/// and a `!` pattern re-includes. A directory that is excluded is never
/// entered, so (as in Git) nothing below it can be re-included.
#[derive(Clone)]
struct IgnoreRules {
    /// One matcher per `.gitignore`, shallowest first.
    gitignores: Vec<Rc<Gitignore>>,
    /// `core.excludesFile` patterns followed by `info/exclude` patterns, so
    /// the latter take precedence.
    repository: Rc<Gitignore>,
}

impl IgnoreRules {
    /// Whether `path` (absolute, below the repository root) is excluded.
    fn excludes(&self, path: &Path, is_dir: bool) -> bool {
        for matcher in self.gitignores.iter().rev() {
            let matched = matcher.matched(path, is_dir);
            if matched.is_ignore() {
                return true;
            }
            if matched.is_whitelist() {
                return false;
            }
        }
        self.repository.matched(path, is_dir).is_ignore()
    }
}

impl Walker<'_> {
    /// Visit `dir` (whose workspace-relative components are `rel`), whose
    /// files belong to `self.repositories[owner]` and are filtered by
    /// `inherited` plus `dir`'s own `.gitignore`.
    fn walk(
        &mut self,
        dir: &Path,
        rel: &[OsString],
        owner: usize,
        inherited: &IgnoreRules,
    ) -> Result<()> {
        let traverse = |source| BootstrapIndexError::Traverse {
            path: dir.to_path_buf(),
            source,
        };
        let mut entries = Vec::new();
        for entry in fs::read_dir(dir).map_err(traverse)? {
            let entry = entry.map_err(traverse)?;
            // `file_type` does not follow symlinks.
            let file_type = entry.file_type().map_err(|source| BootstrapIndexError::Traverse {
                path: entry.path(),
                source,
            })?;
            entries.push((entry.file_name(), file_type));
        }
        // Sorted so the walk (and any error it stops at) is the same on every
        // run; the inventory is sorted again by component afterwards.
        entries.sort_by(|a, b| a.0.cmp(&b.0));

        // This directory's own `.gitignore`, read only when it is a regular
        // file: Git does not follow a symlinked `.gitignore` in the working
        // tree either (https://git-scm.com/docs/gitignore#_notes).
        let mut rules = inherited.clone();
        if entries
            .iter()
            .any(|(name, file_type)| name == ".gitignore" && file_type.is_file())
        {
            let path = dir.join(".gitignore");
            if let Some(text) = read_ignore_file(&path)? {
                rules.gitignores.push(Rc::new(compile_ignore_rules(
                    dir,
                    &[(path.as_path(), text.as_str())],
                )?));
            }
        }

        for (name, file_type) in entries {
            if file_type.is_symlink() {
                continue;
            }
            let path = dir.join(&name);
            let mut child_rel = rel.to_vec();
            child_rel.push(name.clone());
            if file_type.is_dir() {
                if name.to_str().is_some_and(|name| SKIPPED_DIRECTORIES.contains(&name))
                    || rules.excludes(&path, true)
                    || is_bare_layout(&path)?
                {
                    continue;
                }
                if has_git_marker(&path)? {
                    self.repositories.push(RepositoryInventory {
                        path: utf8_path(&path, &child_rel, "repository path")?,
                        readmes: Vec::new(),
                        specs: Vec::new(),
                    });
                    let child_owner = self.repositories.len() - 1;
                    // A nested repository has its own rules; the enclosing
                    // repository's rules decided only whether it is entered.
                    let child_rules = self.repository_rules(&path)?;
                    self.walk(&path, &child_rel, child_owner, &child_rules)?;
                } else {
                    self.walk(&path, &child_rel, owner, &rules)?;
                }
            } else if file_type.is_file() {
                if self.excluded_files.contains(&path) || rules.excludes(&path, false) {
                    continue;
                }
                self.visit_file(&path, &name, &child_rel, owner)?;
            }
        }
        Ok(())
    }

    fn visit_file(
        &mut self,
        path: &Path,
        name: &OsStr,
        rel: &[OsString],
        owner: usize,
    ) -> Result<()> {
        let owner_depth = self.repositories[owner].path.0.len();
        // Components between the owning repository's root and the file.
        let within = &rel[owner_depth..rel.len() - 1];
        let is_readme =
            within.is_empty() && name.as_encoded_bytes().starts_with(README_PREFIX.as_bytes());
        let is_spec = is_markdown(name)
            && SPEC_DIRECTORIES.iter().any(|dir| {
                within.len() >= dir.len()
                    && within.iter().zip(dir.iter()).all(|(have, want)| have == want)
            });
        if !(is_readme || is_spec) {
            return Ok(());
        }
        let document = if is_readme && !is_summarized_readme(name) {
            // Linked in Part 1 but never read: it need not be Markdown, UTF-8
            // or even readable (a `README.pdf`).
            IndexedDocument {
                path: utf8_path(path, rel, "file name")?,
                title: None,
                summary: None,
            }
        } else {
            read_document(path, rel)?
        };
        let repo = &mut self.repositories[owner];
        if is_readme {
            repo.readmes.push(document);
        } else {
            repo.specs.push(document);
        }
        Ok(())
    }

    /// The rules a repository rooted at `repo` starts with: its
    /// `$GIT_DIR/info/exclude` over the global excludes. Its `.gitignore`
    /// files are added as the walk enters each directory.
    fn repository_rules(&self, repo: &Path) -> Result<IgnoreRules> {
        let mut sources: Vec<(&Path, &str)> = Vec::new();
        if let Some((path, text)) = &self.global_excludes {
            sources.push((path.as_path(), text.as_str()));
        }
        let info_exclude = match info_exclude_path(repo)? {
            Some(path) => read_ignore_file(&path)?.map(|text| (path, text)),
            None => None,
        };
        if let Some((path, text)) = &info_exclude {
            sources.push((path.as_path(), text.as_str()));
        }
        Ok(IgnoreRules {
            gitignores: Vec::new(),
            repository: Rc::new(compile_ignore_rules(repo, &sources)?),
        })
    }
}

/// Read a Git ignore file; `None` when it does not exist. Git reads these as
/// bytes; a pattern that is not UTF-8 is decoded lossily, which can only
/// make it fail to match (and a non-UTF-8 name fails the run anyway). Any
/// other read failure fails the run naming the file, since silently dropping
/// its rules would index what the repository excludes.
///
/// A file that is neither a regular file nor a directory (a FIFO, or
/// `/dev/null` as `core.excludesFile`) holds no rules: Git reads only as many
/// bytes as `fstat` reports, which is none for these (`add_patterns` in Git's
/// `dir.c`). It is opened without blocking and never read, so a FIFO named by
/// a `.git` file's `gitdir:` cannot stall the run. A directory still fails the
/// run as unreadable.
fn read_ignore_file(path: &Path) -> Result<Option<String>> {
    let read_error = |source| BootstrapIndexError::Read {
        path: path.to_path_buf(),
        source,
    };
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Opening a FIFO for reading would otherwise wait for a writer.
        options.custom_flags(libc::O_NONBLOCK);
    }
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        Err(source) => return Err(read_error(source)),
    };
    let metadata = file.metadata().map_err(read_error)?;
    if !metadata.is_file() && !metadata.is_dir() {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    io::Read::read_to_end(&mut file, &mut bytes).map_err(read_error)?;
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

/// Compile ignore-file texts, in increasing precedence, into one matcher
/// whose patterns are relative to `base`. Like Git, which never rejects an
/// ignore file, a pattern the matcher cannot compile is skipped.
fn compile_ignore_rules(base: &Path, sources: &[(&Path, &str)]) -> Result<Gitignore> {
    let mut builder = GitignoreBuilder::new(base);
    for (path, text) in sources {
        for (number, line) in text.lines().enumerate() {
            // Git skips a leading UTF-8 byte-order mark.
            let line = if number == 0 {
                line.trim_start_matches('\u{feff}')
            } else {
                line
            };
            let _skipped = builder.add_line(Some(path.to_path_buf()), line);
        }
    }
    builder.build().map_err(|error| BootstrapIndexError::IgnoreRules {
        path: sources
            .last()
            .map_or_else(|| base.to_path_buf(), |(path, _)| path.to_path_buf()),
        reason: error.to_string(),
    })
}

/// The `info/exclude` file of the repository at `repo`, if it has Git
/// metadata (https://git-scm.com/docs/gitrepository-layout): under a `.git`
/// directory, or the directory a `.git` symlink names (the retired repo
/// tool's layout); for a `.git` file, under its `gitdir:`, or for a linked
/// worktree under the common directory its `commondir` names.
fn info_exclude_path(repo: &Path) -> Result<Option<PathBuf>> {
    let marker = repo.join(".git");
    let metadata = match fs::symlink_metadata(&marker) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(BootstrapIndexError::Traverse {
                path: repo.to_path_buf(),
                source,
            });
        }
    };
    let git_dir = if metadata.is_file() {
        let text = read_ignore_file(&marker)?.unwrap_or_default();
        match text.lines().next().and_then(|line| line.strip_prefix("gitdir:")) {
            Some(dir) => repo.join(dir.trim()),
            // Not a gitfile Git could use: no repository excludes.
            None => return Ok(None),
        }
    } else {
        marker
    };
    let common_dir = match read_ignore_file(&git_dir.join("commondir"))? {
        Some(common) => git_dir.join(common.trim()),
        None => git_dir,
    };
    Ok(Some(common_dir.join("info").join("exclude")))
}

/// Whether `dir` is a repository: it holds a `.git` directory, the `.git`
/// file of a worktree or submodule, or a `.git` symlink (the retired repo
/// tool's layout), recognised without following it.
fn has_git_marker(dir: &Path) -> Result<bool> {
    let marker = dir.join(".git");
    match fs::symlink_metadata(&marker) {
        Ok(metadata) => {
            let file_type = metadata.file_type();
            Ok(file_type.is_dir() || file_type.is_file() || file_type.is_symlink())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        // The directory itself cannot be searched: name it, not its marker.
        Err(source) => Err(BootstrapIndexError::Traverse {
            path: dir.to_path_buf(),
            source,
        }),
    }
}

/// Whether `dir` has Git's bare repository layout: a `HEAD` entry that is not
/// a directory, and `objects/` and `refs/` directories
/// (https://git-scm.com/docs/gitrepository-layout). Such an object store is
/// never traversed. Nothing is followed.
fn is_bare_layout(dir: &Path) -> Result<bool> {
    let probe = |name: &str, want_dir: bool| -> Result<bool> {
        match fs::symlink_metadata(dir.join(name)) {
            Ok(metadata) => Ok(metadata.is_dir() == want_dir),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            // The directory itself cannot be searched: name it.
            Err(source) => Err(BootstrapIndexError::Traverse {
                path: dir.to_path_buf(),
                source,
            }),
        }
    };
    Ok(probe("HEAD", false)? && probe("objects", true)? && probe("refs", true)?)
}

/// A Markdown file: an extension in [`MARKDOWN_EXTENSIONS`], compared ASCII
/// case-insensitively (`.md`, `.MD`, `.markdown`).
fn is_markdown(name: &OsStr) -> bool {
    Path::new(name).extension().and_then(OsStr::to_str).is_some_and(|extension| {
        MARKDOWN_EXTENSIONS
            .iter()
            .any(|markdown| extension.eq_ignore_ascii_case(markdown))
    })
}

/// A root README that is read and summarised by the Markdown rules: exactly
/// `README`, or `README` with the `.md` extension in any ASCII case
/// (`README.md`, `README.MD`). The `README` name itself is case-sensitive, as
/// for every `README*` file. Every other `README*` (`README.org`,
/// `README.markdown`, `README.pdf`) is linked but not read.
fn is_summarized_readme(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    name == README_PREFIX
        || name
            .strip_prefix(README_PREFIX)
            .and_then(|rest| rest.strip_prefix('.'))
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}

fn utf8_path(path: &Path, rel: &[OsString], what: &'static str) -> Result<WorkspacePath> {
    rel.iter()
        .map(|component| {
            component
                .to_str()
                .map(str::to_owned)
                .ok_or_else(|| BootstrapIndexError::NotUtf8 {
                    path: path.to_path_buf(),
                    what,
                })
        })
        .collect::<Result<Vec<_>>>()
        .map(WorkspacePath)
}

fn read_document(path: &Path, rel: &[OsString]) -> Result<IndexedDocument> {
    let workspace_path = utf8_path(path, rel, "file name")?;
    let bytes = fs::read(path).map_err(|source| BootstrapIndexError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    let text = String::from_utf8(bytes).map_err(|_| BootstrapIndexError::NotUtf8 {
        path: path.to_path_buf(),
        what: "content",
    })?;
    let (title, summary) = summarize_markdown(&text);
    Ok(IndexedDocument {
        path: workspace_path,
        title,
        summary,
    })
}

/// The first heading and the first prose paragraph of a Markdown document,
/// each reduced to plain inline text (`specs/Spec-Index-Agent.md` § "Workspace
/// Index": a prose paragraph is not a heading, list, table, block quote, HTML
/// or fenced code, and leading `---` front matter is skipped).
pub fn summarize_markdown(text: &str) -> (Option<String>, Option<String>) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let lines: Vec<&str> = text.lines().collect();
    let mut start = 0;
    if lines.first().is_some_and(|line| line.trim_end() == "---") {
        if let Some(end) =
            lines.iter().skip(1).position(|line| matches!(line.trim_end(), "---" | "..."))
        {
            start = end + 2;
        }
    }

    let mut title: Option<String> = None;
    let mut paragraph: Option<String> = None;
    let mut block: Vec<&str> = Vec::new();
    let mut fence: Option<(char, usize)> = None;

    let mut flush = |block: &mut Vec<&str>, title: &mut Option<String>| {
        if block.is_empty() {
            return;
        }
        // A setext heading: a text line underlined by `===` or `---`.
        if block.len() >= 2 && is_setext_underline(block[1]) {
            if title.is_none() {
                *title = non_empty(reduce_inline(block[0].trim()));
            }
        } else if paragraph.is_none() && is_prose_start(block[0]) {
            let joined = block.iter().map(|line| line.trim()).collect::<Vec<_>>().join(" ");
            paragraph = non_empty(reduce_inline(&joined));
        }
        block.clear();
    };

    for line in &lines[start.min(lines.len())..] {
        if let Some((marker, length)) = fence {
            if fence_marker(line).is_some_and(|(m, l)| m == marker && l >= length) {
                fence = None;
            }
            continue;
        }
        if let Some(opened) = fence_marker(line) {
            flush(&mut block, &mut title);
            fence = Some(opened);
            continue;
        }
        if line.trim().is_empty() {
            flush(&mut block, &mut title);
            continue;
        }
        if let Some(heading) = atx_heading(line) {
            flush(&mut block, &mut title);
            if title.is_none() {
                title = non_empty(reduce_inline(heading));
            }
            continue;
        }
        block.push(line);
    }
    flush(&mut block, &mut title);
    (title, paragraph)
}

fn non_empty(text: String) -> Option<String> {
    (!text.is_empty()).then_some(text)
}

/// The opening/closing fence of a fenced code block (CommonMark §4.5,
/// https://spec.commonmark.org/0.31.2/#fenced-code-blocks): up to three spaces
/// of indentation, then three or more backticks or tildes.
fn fence_marker(line: &str) -> Option<(char, usize)> {
    let trimmed = strip_indent(line)?;
    let marker = trimmed.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let length = trimmed.chars().take_while(|&c| c == marker).count();
    (length >= 3).then_some((marker, length))
}

/// An ATX heading's text (CommonMark §4.2,
/// https://spec.commonmark.org/0.31.2/#atx-headings), closing `#`s removed.
fn atx_heading(line: &str) -> Option<&str> {
    let trimmed = strip_indent(line)?;
    let level = trimmed.chars().take_while(|&c| c == '#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = &trimmed[level..];
    if !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    let rest = rest.trim();
    let without_closing = rest.trim_end_matches('#');
    if without_closing.len() == rest.len() {
        return Some(rest);
    }
    if without_closing.is_empty() {
        return Some("");
    }
    if without_closing.ends_with([' ', '\t']) {
        Some(without_closing.trim_end())
    } else {
        Some(rest)
    }
}

/// A line with at most three leading spaces, those spaces removed.
fn strip_indent(line: &str) -> Option<&str> {
    let indent = line.chars().take_while(|&c| c == ' ').count();
    (indent <= 3).then(|| &line[indent..])
}

fn is_setext_underline(line: &str) -> bool {
    let trimmed = line.trim();
    !trimmed.is_empty() && (trimmed.chars().all(|c| c == '=') || trimmed.chars().all(|c| c == '-'))
}

/// Whether a block starting with `line` is a prose paragraph.
fn is_prose_start(line: &str) -> bool {
    let Some(trimmed) = strip_indent(line) else {
        // Four spaces of indentation: an indented code block.
        return false;
    };
    if trimmed.starts_with(['>', '|', '<'])
        || trimmed.starts_with("![")
        || trimmed.starts_with("[![")
        || trimmed.starts_with('\t')
    {
        return false;
    }
    // Bullet list items and thematic breaks.
    let mut chars = trimmed.chars();
    if let Some(first @ ('-' | '*' | '+')) = chars.next() {
        if matches!(chars.next(), None | Some(' ' | '\t'))
            || trimmed.chars().all(|c| c == first || c == ' ')
        {
            return false;
        }
    }
    // Ordered list items: digits then `.` or `)` and a space.
    let digits = trimmed.chars().take_while(char::is_ascii_digit).count();
    if (1..=9).contains(&digits) {
        let rest = &trimmed[digits..];
        if (rest.starts_with('.') || rest.starts_with(')'))
            && matches!(rest[1..].chars().next(), None | Some(' ' | '\t'))
        {
            return false;
        }
    }
    // A link reference definition (`[label]: destination`).
    if trimmed.starts_with('[') && trimmed.contains("]:") {
        return false;
    }
    true
}

/// Reduce inline Markdown to text that is safe to place in a list item of
/// the index: links and images become their text (a relative destination
/// would be wrong relative to the index), HTML tags are dropped, code spans
/// are kept verbatim, remaining brackets and angle brackets are escaped, and
/// whitespace is collapsed.
pub fn reduce_inline(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\\' if i + 1 < chars.len() => {
                out.push('\\');
                out.push(chars[i + 1]);
                i += 2;
            }
            '`' => {
                let run = chars[i..].iter().take_while(|&&c| c == '`').count();
                if let Some(close) = find_backtick_run(&chars, i + run, run) {
                    out.extend(&chars[i..close + run]);
                    i = close + run;
                } else {
                    out.extend(std::iter::repeat_n('`', run));
                    i += run;
                }
            }
            '!' if chars.get(i + 1) == Some(&'[') => {
                if let Some((label, next)) = link_at(&chars, i + 1) {
                    out.push_str(&reduce_inline(&label));
                    i = next;
                } else {
                    out.push('!');
                    i += 1;
                }
            }
            '[' => {
                if let Some((label, next)) = link_at(&chars, i) {
                    out.push_str(&reduce_inline(&label));
                    i = next;
                } else {
                    out.push_str("\\[");
                    i += 1;
                }
            }
            ']' => {
                out.push_str("\\]");
                i += 1;
            }
            '<' => {
                if let Some(close) = chars[i..].iter().position(|&c| c == '>') {
                    let inner: String = chars[i + 1..i + close].iter().collect();
                    if inner.starts_with("http://") || inner.starts_with("https://") {
                        // An autolink: keep its URL as text.
                        out.push_str(&inner);
                        i += close + 1;
                        continue;
                    }
                    if inner.starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!')
                    {
                        // An HTML tag or comment: dropped.
                        i += close + 1;
                        continue;
                    }
                }
                out.push_str("\\<");
                i += 1;
            }
            '>' => {
                out.push_str("\\>");
                i += 1;
            }
            c if c.is_whitespace() => {
                if !out.ends_with(' ') && !out.is_empty() {
                    out.push(' ');
                }
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.trim_end().to_owned()
}

fn find_backtick_run(chars: &[char], from: usize, run: usize) -> Option<usize> {
    let mut i = from;
    while i < chars.len() {
        if chars[i] == '`' {
            let length = chars[i..].iter().take_while(|&&c| c == '`').count();
            if length == run {
                return Some(i);
            }
            i += length;
        } else {
            i += 1;
        }
    }
    None
}

/// A link starting at the `[` at `open`: `[label](destination)`,
/// `[label][ref]` or `[label][]`. Returns the label and the index after it.
fn link_at(chars: &[char], open: usize) -> Option<(String, usize)> {
    let mut depth = 0usize;
    let mut close = None;
    let mut i = open;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 1,
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(i);
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    let close = close?;
    let label: String = chars[open + 1..close].iter().collect();
    let (opener, closer) = match chars.get(close + 1) {
        Some('(') => ('(', ')'),
        Some('[') => ('[', ']'),
        _ => return None,
    };
    let mut depth = 0usize;
    let mut i = close + 1;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' {
            i += 2;
            continue;
        }
        if c == opener {
            depth += 1;
        } else if c == closer {
            depth -= 1;
            if depth == 0 {
                return Some((label, i + 1));
            }
        }
        i += 1;
    }
    None
}

/// Render the index for `inventory`, linking files relative to `index_dir`
/// (the real directory the index is written to), given as the path from that
/// directory to the workspace root (`../` for the default `.ah/`).
pub fn render_workspace_index(
    inventory: &WorkspaceInventory,
    root_from_index: &[String],
) -> String {
    let link = |path: &WorkspacePath| -> String {
        let mut parts: Vec<&str> = root_from_index.iter().map(String::as_str).collect();
        parts.extend(path.0.iter().map(String::as_str));
        let destination = percent_escape(&parts.join("/"));
        format!("[{}]({destination})", link_text(&path.joined()))
    };

    let mut out = String::new();
    out.push_str(PART1_HEADING);
    out.push('\n');
    for repo in &inventory.repositories {
        out.push('\n');
        out.push_str(&format!("## {}\n\n", repository_label(&repo.path)));
        let title = repo.readmes.iter().find_map(|readme| readme.title.clone());
        let summary = repo.readmes.iter().find_map(|readme| readme.summary.clone());
        match (title, summary) {
            (Some(title), Some(summary)) => out.push_str(&format!("**{title}** — {summary}\n\n")),
            (Some(title), None) => out.push_str(&format!("**{title}**\n\n")),
            (None, Some(summary)) => out.push_str(&format!("{summary}\n\n")),
            (None, None) => {}
        }
        if repo.readmes.is_empty() {
            out.push_str("- README: none\n");
        } else {
            let links: Vec<String> = repo.readmes.iter().map(|readme| link(&readme.path)).collect();
            out.push_str(&format!("- README: {}\n", links.join(", ")));
        }
        if repo.specs.is_empty() {
            out.push_str("- Specifications: none\n");
        } else {
            out.push_str(&format!(
                "- Specifications: {} (Part 2)\n",
                repo.specs.len()
            ));
        }
    }

    out.push('\n');
    out.push_str(PART2_HEADING);
    out.push('\n');
    for repo in &inventory.repositories {
        out.push('\n');
        out.push_str(&format!("## {}\n\n", repository_label(&repo.path)));
        if repo.specs.is_empty() {
            out.push_str("_No specifications._\n");
            continue;
        }
        for spec in &repo.specs {
            let mut line = format!("- {}", link(&spec.path));
            if let Some(title) = &spec.title {
                line.push_str(&format!(" — **{title}**"));
            }
            if let Some(summary) = &spec.summary {
                line.push_str(&format!(" — {summary}"));
            }
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

fn repository_label(path: &WorkspacePath) -> String {
    if path.is_root() {
        WORKSPACE_ROOT_LABEL.to_owned()
    } else {
        link_text(&path.joined())
    }
}

/// A workspace path as Markdown text: a code span, unless the path itself
/// contains a backtick, in which case every Markdown punctuation character is
/// backslash-escaped.
fn link_text(path: &str) -> String {
    if !path.contains('`') {
        return format!("`{path}`");
    }
    let mut out = String::new();
    for c in path.chars() {
        if c.is_ascii_punctuation() && c != '/' && c != '.' && c != '-' {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Percent-encode every byte of a link destination outside the RFC 3986
/// unreserved set and `/` (https://www.rfc-editor.org/rfc/rfc3986#section-2.3),
/// so spaces, parentheses and other punctuation cannot end or reshape the
/// destination (https://spec.commonmark.org/0.31.2/#link-destination).
pub fn percent_escape(destination: &str) -> String {
    let mut out = String::new();
    for byte in destination.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The body of a freshly initialised standing-state file whose `:REFS:` names
/// the index at `index_coordinate` (`specs/Spec-Index-Agent.md` § "ah spec
/// bootstrap-index"). Two body lines, within the journal schema's 2–6.
pub fn render_standing_state(index_coordinate: &str) -> String {
    format!(
        "{STANDING_STATE_HEADLINE}\n\
         :PROPERTIES:\n\
         :SCOPE: fleet\n\
         :REFS: {index_coordinate}\n\
         :END:\n\
         Active initiatives, campaign owners and open fleet-wide blockers of this workspace; none recorded yet.\n\
         Initialized by `ah spec bootstrap-index` with the Workspace Index at {index_coordinate}.\n"
    )
}

/// Inputs of [`bootstrap_index`].
pub struct BootstrapIndexRequest<'a> {
    /// The workspace root to scan.
    pub workspace: PathBuf,
    /// The explicit `--output`, relative to the workspace root unless
    /// absolute; `None` uses `context.workspace_index_path`.
    pub output: Option<PathBuf>,
    /// The effective `[manager_agent.context]` configuration.
    pub context: &'a ah_config_types::manager::ManagerContextConfig,
    /// Resolves and compiles the runtime manager-journal schema. Called only
    /// when the standing state has to be created, so an unrelated overlay
    /// fault cannot block a refresh that writes no journal state.
    pub journal_schema: &'a dyn Fn() -> std::result::Result<oq_core::Schema, String>,
    /// Git's global excludes file (see [`DiscoveryOptions::global_excludes`]);
    /// the CLI passes [`global_excludes_path`].
    pub global_excludes: Option<PathBuf>,
}

/// What happened to the index file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexWrite {
    /// The file did not exist.
    Created,
    /// The file existed and was replaced by the freshly rendered bytes
    /// (identical bytes when no input changed).
    Replaced,
}

/// What happened to the standing-state file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StandingStateWrite {
    /// It was absent and was created.
    Created,
    /// It existed and was left byte for byte as it was.
    Retained,
}

/// The result of a successful run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootstrapOutcome {
    /// Where the index was written (real path).
    pub index_path: PathBuf,
    /// What happened to it.
    pub index: IndexWrite,
    /// The standing-state file (real path).
    pub standing_state_path: PathBuf,
    /// What happened to it.
    pub standing_state: StandingStateWrite,
    /// Number of repositories indexed.
    pub repositories: usize,
    /// Number of specifications indexed.
    pub specifications: usize,
}

/// Generate or refresh the Workspace Index and initialise the standing state.
pub fn bootstrap_index(request: &BootstrapIndexRequest<'_>) -> Result<BootstrapOutcome> {
    let root = fs::canonicalize(&request.workspace).map_err(|source| {
        BootstrapIndexError::InvalidWorkspace {
            path: request.workspace.clone(),
            reason: source.to_string(),
        }
    })?;
    if !root.is_dir() {
        return Err(BootstrapIndexError::InvalidWorkspace {
            path: request.workspace.clone(),
            reason: "not a directory".into(),
        });
    }

    let requested_output = request
        .output
        .clone()
        .unwrap_or_else(|| PathBuf::from(&request.context.workspace_index_path));
    let output = real_location(&root.join(&requested_output)).map_err(|reason| {
        BootstrapIndexError::InvalidOutput {
            path: root.join(&requested_output),
            reason,
        }
    })?;
    let journal_dir_requested = root.join(&request.context.manager_journal_dir);
    let journal_dir = real_directory(&journal_dir_requested).map_err(|reason| {
        BootstrapIndexError::StandingState {
            path: journal_dir_requested.clone(),
            reason,
        }
    })?;
    let standing_state_path =
        journal_dir.join(ah_domain_types::manager_journal::STANDING_STATE_FILE);

    check_output(&output, &journal_dir)?;
    let output_dir = output.parent().map(Path::to_path_buf).ok_or_else(|| {
        BootstrapIndexError::InvalidOutput {
            path: output.clone(),
            reason: "it has no parent directory".into(),
        }
    })?;
    let root_from_index = relative_components(&output_dir, &root).ok_or_else(|| {
        BootstrapIndexError::InvalidOutput {
            path: output.clone(),
            reason: "no relative path leads from it to the workspace".into(),
        }
    })?;
    let coordinate = index_coordinate(&root, &output)?;

    // Stage 1 and 2: discovery and rendering, entirely in memory. The output
    // itself is never an input, wherever it lies.
    let inventory = discover_workspace(
        &root,
        &DiscoveryOptions {
            global_excludes: request.global_excludes.clone(),
            excluded_files: vec![output.clone()],
        },
    )?;
    let rendered = render_workspace_index(&inventory, &root_from_index);

    // Prepare the standing state: decide whether it exists, and if not render
    // and validate it before anything is published.
    let standing_state_content = match fs::symlink_metadata(&standing_state_path) {
        // Whatever exists there is journal state the command never rewrites.
        Ok(_) => None,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let content = render_standing_state(&coordinate);
            validate_standing_state(&content, request.journal_schema).map_err(|reason| {
                BootstrapIndexError::StandingState {
                    path: standing_state_path.clone(),
                    reason,
                }
            })?;
            Some(content)
        }
        Err(source) => {
            return Err(BootstrapIndexError::Read {
                path: standing_state_path,
                source,
            });
        }
    };

    // Prepare the index: the new bytes go to a same-directory temporary file,
    // which carries the permissions of the file it replaces.
    let (index_write, existing_permissions) = match fs::symlink_metadata(&output) {
        Ok(metadata) => (IndexWrite::Replaced, Some(metadata.permissions())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (IndexWrite::Created, None),
        Err(source) => {
            return Err(BootstrapIndexError::Read {
                path: output,
                source,
            });
        }
    };
    let temporary = prepare_temporary(&output_dir, &rendered, existing_permissions)?;

    // Publish: the standing state first (exclusive), then the index. This
    // order is the contract (operator decision 2026-11-15): a standing-state
    // creation failure leaves the previous index in place.
    let standing_state = match standing_state_content {
        None => StandingStateWrite::Retained,
        Some(content) => create_exclusively(&journal_dir, &standing_state_path, &content)?,
    };
    temporary.persist(&output).map_err(|error| BootstrapIndexError::Write {
        path: output.clone(),
        source: error.error,
    })?;

    Ok(BootstrapOutcome {
        index_path: output,
        index: index_write,
        standing_state_path,
        standing_state,
        repositories: inventory.repositories.len(),
        specifications: inventory.specification_count(),
    })
}

/// Resolve `path` (which may not exist) to a real location without following
/// its final component: the nearest existing ancestor of its parent is
/// canonicalized and the remaining components, which must be plain names, are
/// appended.
fn real_location(path: &Path) -> std::result::Result<PathBuf, String> {
    let name = match path.components().next_back() {
        Some(Component::Normal(name)) => name.to_os_string(),
        _ => return Err("it does not name a file".into()),
    };
    let parent = path.parent().ok_or("it has no parent directory")?;
    Ok(real_directory(parent)?.join(name))
}

/// Resolve a directory that may not exist yet (see [`real_location`]).
fn real_directory(path: &Path) -> std::result::Result<PathBuf, String> {
    let mut missing: Vec<OsString> = Vec::new();
    let mut current = path;
    loop {
        match fs::canonicalize(current) {
            Ok(real) => {
                let mut real = real;
                for component in missing.iter().rev() {
                    real.push(component);
                }
                return Ok(real);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match current.components().next_back() {
                    Some(Component::Normal(name)) => missing.push(name.to_os_string()),
                    _ => {
                        return Err(format!(
                            "{} cannot be resolved below a missing directory",
                            current.display()
                        ));
                    }
                }
                current = current.parent().ok_or("no existing ancestor directory")?;
            }
            Err(error) => return Err(format!("{}: {error}", current.display())),
        }
    }
}

/// The output must be (or become) a regular file, and must be neither a
/// symlink, the standing state, nor an existing Manager Journal file.
fn check_output(output: &Path, journal_dir: &Path) -> Result<()> {
    let refuse = |reason: &str| {
        Err(BootstrapIndexError::InvalidOutput {
            path: output.to_path_buf(),
            reason: reason.to_owned(),
        })
    };
    // The command never rewrites the standing state (even one it is about to
    // create in this run) or any existing journal file.
    if output == journal_dir.join(ah_domain_types::manager_journal::STANDING_STATE_FILE) {
        return refuse(
            "it is the Manager Journal standing state, which the command never rewrites",
        );
    }
    match fs::symlink_metadata(output) {
        Ok(metadata) if metadata.file_type().is_symlink() => refuse("it is a symlink"),
        Ok(_) if output.starts_with(journal_dir) => {
            refuse("it is existing Manager Journal state, which the command never rewrites")
        }
        // A directory or special file cannot be replaced by the index:
        // unwritable output, refused before anything is published.
        Ok(metadata) if !metadata.is_file() => refuse("it is not a regular file"),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(BootstrapIndexError::Read {
            path: output.to_path_buf(),
            source,
        }),
    }
}

/// The components leading from directory `from` to `to` (both real,
/// absolute), using `..` to climb; `None` when they share no root (different
/// Windows volumes).
fn relative_components(from: &Path, to: &Path) -> Option<Vec<String>> {
    let from: Vec<Component> = from.components().collect();
    let to: Vec<Component> = to.components().collect();
    if from.first() != to.first() {
        return None;
    }
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<String> =
        std::iter::repeat_n("..".to_owned(), from.len() - common).collect();
    for component in &to[common..] {
        parts.push(component.as_os_str().to_str()?.to_owned());
    }
    Some(parts)
}

/// The `:REFS:` coordinate of the index: its path relative to the workspace
/// root with `/` separators. For an explicit output outside the workspace the
/// path climbs out with `..`, the only workspace-relative form such a path has.
///
/// A coordinate containing a comma is refused: the Manager Journal splits
/// `:REFS:` on commas (`ah-lib/specs/manager-journal.schema.toml`), so it
/// would read as two coordinates. A coordinate containing a line break is
/// refused too, since it would end the `:REFS:` line. Each refusal comes
/// before anything is written, and applies whether or not the standing state
/// already exists.
fn index_coordinate(root: &Path, output: &Path) -> Result<String> {
    let parent = output.parent().unwrap_or(output);
    let mut parts =
        relative_components(root, parent).ok_or_else(|| BootstrapIndexError::InvalidOutput {
            path: output.to_path_buf(),
            reason: "no relative path leads to it from the workspace".into(),
        })?;
    let name =
        output
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or_else(|| BootstrapIndexError::NotUtf8 {
                path: output.to_path_buf(),
                what: "index file name",
            })?;
    parts.push(name.to_owned());
    let coordinate = parts.join("/");
    if coordinate.contains(',') {
        return Err(BootstrapIndexError::InvalidOutput {
            path: output.to_path_buf(),
            reason: format!(
                "its workspace-relative :REFS: coordinate `{coordinate}` contains a comma, \
                 which the Manager Journal reads as a separator between two coordinates"
            ),
        });
    }
    // A line break would end the `:REFS:` property line of the standing
    // state's drawer. Refused here, like the comma, so a refresh (which writes
    // no standing state and so validates none) refuses it too.
    if coordinate.contains(['\n', '\r']) {
        return Err(BootstrapIndexError::InvalidOutput {
            path: output.to_path_buf(),
            reason: format!(
                "its workspace-relative :REFS: coordinate {coordinate:?} contains a line break, \
                 which would end the standing state's :REFS: property line"
            ),
        });
    }
    Ok(coordinate)
}

fn validate_standing_state(
    content: &str,
    schema: &dyn Fn() -> std::result::Result<oq_core::Schema, String>,
) -> std::result::Result<(), String> {
    let schema = schema()?;
    let report = ah_domain_types::manager_journal::validate_journal_entry(content, &schema)
        .map_err(|error| format!("the manager-journal schema could not be evaluated: {error}"))?;
    if report.validation.is_valid() {
        return Ok(());
    }
    let diagnostics: Vec<String> = report
        .validation
        .diagnostics
        .iter()
        .map(|d| match d.line {
            Some(line) => format!("line {line}: {} [{}]", d.message, d.rule_id),
            None => format!("{} [{}]", d.message, d.rule_id),
        })
        .collect();
    Err(format!(
        "the manager-journal schema rejects the initial standing state: {}",
        diagnostics.join("; ")
    ))
}

/// Write `content` to a new temporary file in `dir`, ready to be renamed
/// over the index.
///
/// A rename publishes the temporary file's own mode, and `tempfile` creates
/// files private to the owner (0600) by default, which would make every
/// generated index unreadable to the rest of the team on a shared host. So on
/// Unix the file is created like any ordinary file (0666 less the umask) and,
/// when it replaces an existing index, takes that file's permissions, so a
/// refresh changes the index's content and never its mode.
fn prepare_temporary(
    dir: &Path,
    content: &str,
    existing_permissions: Option<fs::Permissions>,
) -> Result<tempfile::NamedTempFile> {
    let write_error = |source| BootstrapIndexError::Write {
        path: dir.to_path_buf(),
        source,
    };
    fs::create_dir_all(dir).map_err(write_error)?;
    let mut builder = tempfile::Builder::new();
    builder.prefix(".workspace-index.").suffix(".tmp");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // The mode is passed to open(2), which applies the umask.
        builder.permissions(fs::Permissions::from_mode(0o666));
    }
    let mut temporary = builder.tempfile_in(dir).map_err(write_error)?;
    #[cfg(unix)]
    {
        if let Some(permissions) = existing_permissions {
            temporary.as_file().set_permissions(permissions).map_err(write_error)?;
        }
    }
    // Windows has only the read-only attribute, and a read-only index could
    // not be replaced by the rename anyway, so there is nothing to carry over.
    #[cfg(not(unix))]
    let _ = existing_permissions;
    temporary.write_all(content.as_bytes()).map_err(write_error)?;
    temporary.as_file().sync_all().map_err(write_error)?;
    Ok(temporary)
}

/// Create `path` with `content` only if it does not exist. A file that
/// appeared since it was checked is retained, never overwritten.
fn create_exclusively(dir: &Path, path: &Path, content: &str) -> Result<StandingStateWrite> {
    let write_error = |source| BootstrapIndexError::Write {
        path: path.to_path_buf(),
        source,
    };
    fs::create_dir_all(dir).map_err(|source| BootstrapIndexError::Write {
        path: dir.to_path_buf(),
        source,
    })?;
    let mut file = match fs::OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return Ok(StandingStateWrite::Retained);
        }
        Err(source) => return Err(write_error(source)),
    };
    if let Err(source) = file.write_all(content.as_bytes()).and_then(|()| file.sync_all()) {
        drop(file);
        // Never leave a partial standing state that a rerun would retain.
        let _ = fs::remove_file(path);
        return Err(write_error(source));
    }
    Ok(StandingStateWrite::Created)
}

#[cfg(test)]
mod tests {
    //! Unit tests of the Workspace Index generator over real temporary
    //! directory trees. No mocks: discovery, rendering and publication run
    //! against the real filesystem, and the standing state is validated by the
    //! shipped `ah-lib/specs/manager-journal.schema.toml` through `oq_core`.

    use super::*;
    use ah_config_types::manager::ManagerContextConfig;

    fn shipped_schema() -> std::result::Result<oq_core::Schema, String> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../ah-lib")
            .join(ah_domain_types::manager_journal::SCHEMA_ASSET);
        let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        ah_domain_types::manager_journal::load_schema(&text).map_err(|e| e.to_string())
    }

    fn write(root: &Path, relative: &str, content: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn mkdir(root: &Path, relative: &str) {
        fs::create_dir_all(root.join(relative)).unwrap();
    }

    /// A multi-repo workspace exercising every ownership and skip rule.
    fn fixture(root: &Path) {
        mkdir(root, ".git");
        write(
            root,
            "README.md",
            "# Demo Workspace\n\nThe [workspace](docs/x.md) root.\n",
        );
        write(
            root,
            "specs/Alpha-Overview.md",
            "# Alpha Overview\n\nDescribes alpha.\n",
        );
        write(
            root,
            "specs/sub/Deep.md",
            "---\nstatus: Draft\n---\n# Deep\n\n> Status\n\nDeep prose.\n",
        );
        write(
            root,
            "specs/My Spec (draft).md",
            "# My Spec\n\nSpaces and parentheses.\n",
        );
        write(root, "specs/notes.txt", "not markdown\n");
        write(
            root,
            "ah-lib/specs/Library.md",
            "# Library\n\nLibrary spec.\n",
        );
        write(root, "docs/x.md", "# Not owned\n");
        // A nested repository with its own README and specs.
        mkdir(root, "alpha/.git");
        write(
            root,
            "alpha/README",
            "Alpha plain readme first paragraph.\n",
        );
        write(root, "alpha/specs/A.md", "# A\n\nAlpha spec.\n");
        write(root, "alpha/specs/node_modules/Skipped.md", "# Skipped\n");
        // A repository nested inside another: its files are its own.
        mkdir(root, "alpha/inner/.git");
        write(root, "alpha/inner/specs/Inner.md", "# Inner\n");
        // A worktree/submodule-style `.git` file.
        write(root, "beta/.git", "gitdir: ../.git/modules/beta\n");
        write(root, "beta/README.md", "Beta\n====\n\nBeta paragraph.\n");
        // A repository with neither README nor specs.
        mkdir(root, "gamma/.git");
        // A skipped dependency tree hiding a repository with specs.
        mkdir(root, "node_modules/pkg/.git");
        write(root, "node_modules/pkg/specs/Dep.md", "# Dep\n");
        // Markdown: the extension is compared case-insensitively.
        write(root, "specs/Upper.MD", "# Upper\n");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("Alpha-Overview.md", root.join("specs/Link.md")).unwrap();
            std::os::unix::fs::symlink("alpha", root.join("alpha-link")).unwrap();
            std::os::unix::fs::symlink("alpha/.git", root.join("delta-git-target")).unwrap();
            mkdir(root, "delta");
            std::os::unix::fs::symlink("../alpha/.git", root.join("delta/.git")).unwrap();
            // A `.git` symlink (the retired repo tool's layout) marks a
            // repository without being followed.
            write(root, "delta/README.md", "# Delta is a repository\n");
        }
    }

    const FIXTURE_SPECS: &[&str] = &[
        "ah-lib/specs/Library.md",
        "alpha/inner/specs/Inner.md",
        "alpha/specs/A.md",
        "specs/Alpha-Overview.md",
        "specs/My Spec (draft).md",
        "specs/Upper.MD",
        "specs/sub/Deep.md",
    ];

    fn request<'a>(
        workspace: &Path,
        output: Option<PathBuf>,
        context: &'a ManagerContextConfig,
    ) -> BootstrapIndexRequest<'a> {
        BootstrapIndexRequest {
            workspace: workspace.to_path_buf(),
            output,
            context,
            journal_schema: &shipped_schema,
            global_excludes: None,
        }
    }

    fn percent_decode(text: &str) -> String {
        let bytes = text.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                out.push(u8::from_str_radix(&text[i + 1..i + 3], 16).unwrap());
                i += 3;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        String::from_utf8(out).unwrap()
    }

    /// Every `](destination)` of `index`, decoded.
    fn destinations(index: &str) -> Vec<String> {
        index
            .match_indices("](")
            .map(|(at, _)| {
                let rest = &index[at + 2..];
                percent_decode(&rest[..rest.find(')').unwrap()])
            })
            .collect()
    }

    /// Discovery finds exactly the owned files of every repository, honours
    /// nested ownership, and skips symlinks, dependency trees,
    /// non-Markdown files and unowned Markdown.
    #[test]
    fn test_bootstrap_index_discovers_repositories_and_owned_specs() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fixture(&root);
        let inventory = discover_workspace(&root, &DiscoveryOptions::default()).unwrap();

        let repos: Vec<String> = inventory.repositories.iter().map(|r| r.path.joined()).collect();
        #[cfg(unix)]
        assert_eq!(
            repos,
            ["", "alpha", "alpha/inner", "beta", "delta", "gamma"]
        );
        #[cfg(not(unix))]
        assert_eq!(repos, ["", "alpha", "alpha/inner", "beta", "gamma"]);
        let specs: Vec<String> = inventory
            .repositories
            .iter()
            .flat_map(|r| r.specs.iter().map(|s| s.path.joined()))
            .collect();
        assert_eq!(specs.len(), FIXTURE_SPECS.len(), "{specs:?}");
        for spec in FIXTURE_SPECS {
            assert!(
                specs.contains(&spec.to_string()),
                "{spec} missing from {specs:?}"
            );
        }
        let root_repo = &inventory.repositories[0];
        assert_eq!(
            root_repo.specs.iter().map(|s| s.path.joined()).collect::<Vec<_>>(),
            [
                "ah-lib/specs/Library.md",
                "specs/Alpha-Overview.md",
                "specs/My Spec (draft).md",
                "specs/Upper.MD",
                "specs/sub/Deep.md"
            ]
        );
        assert_eq!(
            root_repo.readmes[0].title.as_deref(),
            Some("Demo Workspace")
        );
        // The inline link is reduced to its text.
        assert_eq!(
            root_repo.readmes[0].summary.as_deref(),
            Some("The workspace root.")
        );
        let deep = root_repo.specs.iter().find(|s| s.path.joined() == "specs/sub/Deep.md").unwrap();
        assert_eq!(deep.title.as_deref(), Some("Deep"));
        assert_eq!(deep.summary.as_deref(), Some("Deep prose."));
        let alpha = &inventory.repositories[1];
        assert_eq!(alpha.readmes[0].path.joined(), "alpha/README");
        assert_eq!(
            alpha.readmes[0].summary.as_deref(),
            Some("Alpha plain readme first paragraph.")
        );
        assert_eq!(
            inventory.repositories[2].specs[0].path.joined(),
            "alpha/inner/specs/Inner.md"
        );
        let beta = &inventory.repositories[3];
        assert_eq!(beta.readmes[0].title.as_deref(), Some("Beta"));
        assert_eq!(beta.readmes[0].summary.as_deref(), Some("Beta paragraph."));
        let gamma = inventory.repositories.last().unwrap();
        assert_eq!(gamma.path.joined(), "gamma");
        assert!(gamma.readmes.is_empty() && gamma.specs.is_empty());
        #[cfg(unix)]
        {
            let delta = &inventory.repositories[4];
            assert_eq!(delta.path.joined(), "delta");
            assert_eq!(delta.readmes[0].path.joined(), "delta/README.md");
            assert!(root_repo.readmes.iter().all(|r| !r.path.joined().starts_with("delta")));
        }
    }

    /// The rendered index has both parts, links every spec once with a
    /// destination that resolves from the index directory, keeps a repository
    /// without README or specs visible, and contains no host path: two copies
    /// of the fixture in different directories render the same bytes.
    #[test]
    fn test_bootstrap_index_render_is_deterministic_and_links_every_spec() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let context = ManagerContextConfig::default();
        let mut rendered = Vec::new();
        for dir in [&first, &second] {
            let root = fs::canonicalize(dir.path()).unwrap();
            fixture(&root);
            let outcome = bootstrap_index(&request(&root, None, &context)).unwrap();
            assert_eq!(outcome.index_path, root.join(".ah/workspace-index.md"));
            // `delta` (a `.git` symlink) is a repository where symlinks exist.
            let repositories = if cfg!(unix) { 6 } else { 5 };
            assert_eq!(
                (outcome.repositories, outcome.specifications),
                (repositories, FIXTURE_SPECS.len())
            );
            let index = fs::read_to_string(&outcome.index_path).unwrap();
            assert!(
                !index.contains(&*root.to_string_lossy()),
                "host path leaked:\n{index}"
            );
            assert!(index.starts_with(&format!("{PART1_HEADING}\n")), "{index}");
            assert_eq!(
                index.matches(&format!("\n{PART2_HEADING}\n")).count(),
                1,
                "{index}"
            );
            let (part1, part2) = index.split_once(PART2_HEADING).unwrap();
            for spec in FIXTURE_SPECS {
                let destination = format!("../{spec}");
                assert_eq!(
                    destinations(part2).iter().filter(|d| **d == destination).count(),
                    1,
                    "{spec} must be linked exactly once in Part 2:\n{index}"
                );
            }
            assert!(
                part2.contains("[`specs/My Spec (draft).md`](../specs/My%20Spec%20%28draft%29.md)"),
                "{index}"
            );
            for destination in destinations(&index) {
                assert!(
                    root.join(".ah").join(&destination).is_file(),
                    "{destination} does not resolve from the index directory"
                );
            }
            assert!(
                part1.contains("## `gamma`\n\n- README: none\n- Specifications: none\n"),
                "{index}"
            );
            assert!(
                part2.contains("## `gamma`\n\n_No specifications._\n"),
                "{index}"
            );
            assert!(
                part1.contains("## `.`\n\n**Demo Workspace** — The workspace root.\n"),
                "{index}"
            );
            assert!(!index.contains("Dep.md") && !index.contains("Link.md"));
            assert!(
                !index.contains("docs/x.md")
                    && !index.contains("notes.txt")
                    && !index.contains("delta-git-target")
                    && !index.contains("alpha-link")
            );
            #[cfg(unix)]
            assert!(
                part1.contains("## `delta`\n\n**Delta is a repository**\n\n- README: [`delta/README.md`](../delta/README.md)\n"),
                "{index}"
            );
            rendered.push(index);
        }
        assert_eq!(rendered[0], rendered[1]);
    }

    /// A rerun over unchanged inputs leaves both files byte-identical; a
    /// refresh after a spec is added replaces the index (dropping manual
    /// edits) but retains existing standing state byte for byte, even state
    /// the entry schema would reject.
    #[test]
    fn test_bootstrap_index_refresh_retains_standing_state_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fixture(&root);
        let context = ManagerContextConfig::default();

        let first = bootstrap_index(&request(&root, None, &context)).unwrap();
        assert_eq!(first.index, IndexWrite::Created);
        assert_eq!(first.standing_state, StandingStateWrite::Created);
        let index = fs::read(&first.index_path).unwrap();
        let standing = fs::read(&first.standing_state_path).unwrap();
        assert_eq!(
            first.standing_state_path,
            root.join(".ah/manager-journal/standing-state.org")
        );

        let second = bootstrap_index(&request(&root, None, &context)).unwrap();
        assert_eq!(second.index, IndexWrite::Replaced);
        assert_eq!(second.standing_state, StandingStateWrite::Retained);
        assert_eq!(fs::read(&second.index_path).unwrap(), index);
        assert_eq!(fs::read(&second.standing_state_path).unwrap(), standing);

        // The rename publishes the temporary file's mode: a new index gets the
        // mode of any ordinary new file (not tempfile's private 0600), and a
        // refresh keeps the mode the existing index has.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            let reference = root.join(".ah/reference-file");
            fs::write(&reference, "x").unwrap();
            assert_eq!(mode(&first.index_path), mode(&reference));
            fs::remove_file(&reference).unwrap();
            fs::set_permissions(&first.index_path, fs::Permissions::from_mode(0o640)).unwrap();
            bootstrap_index(&request(&root, None, &context)).unwrap();
            assert_eq!(mode(&first.index_path), 0o640);
            fs::set_permissions(&first.index_path, fs::Permissions::from_mode(0o644)).unwrap();
        }

        let manual = b"* Hand-written standing state\nnot a valid entry\n\xF0\x9F\x93\x8C\r\n";
        fs::write(&first.standing_state_path, manual).unwrap();
        let mut edited = index.clone();
        edited.extend_from_slice(b"\nmanual line\n");
        fs::write(&first.index_path, &edited).unwrap();
        write(&root, "gamma/specs/New.md", "# New\n\nNew spec.\n");
        let third = bootstrap_index(&request(&root, None, &context)).unwrap();
        assert_eq!(third.index, IndexWrite::Replaced);
        assert_eq!(third.standing_state, StandingStateWrite::Retained);
        assert_eq!(fs::read(&third.standing_state_path).unwrap(), manual);
        let refreshed = fs::read_to_string(&third.index_path).unwrap();
        assert!(
            refreshed
                .contains("[`gamma/specs/New.md`](../gamma/specs/New.md) — **New** — New spec.")
        );
        assert!(!refreshed.contains("manual line"));
        // No temporary file is left beside the index.
        let leftovers: Vec<_> = fs::read_dir(root.join(".ah"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|n| n.to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    /// The initial standing state is the proposal's shape and is accepted by
    /// the shipped entry schema, while `ah lint`'s routing does not treat it as
    /// an entry; a schema that rejects it fails the run before either output
    /// is published.
    #[test]
    fn test_bootstrap_index_standing_state_is_schema_valid_and_gated() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fixture(&root);
        let context = ManagerContextConfig::default();
        let outcome = bootstrap_index(&request(&root, None, &context)).unwrap();
        let standing = fs::read_to_string(&outcome.standing_state_path).unwrap();
        assert_eq!(standing, render_standing_state(".ah/workspace-index.md"));
        let report = ah_domain_types::manager_journal::validate_journal_entry(
            &standing,
            &shipped_schema().unwrap(),
        )
        .unwrap();
        let entry = report.entry.expect("the shipped schema accepts the standing state");
        assert_eq!(entry.title, "Standing State");
        assert_eq!(entry.scope, "fleet");
        assert_eq!(entry.refs, [".ah/workspace-index.md"]);
        assert_eq!(entry.body.len(), 2);
        assert!(!ah_domain_types::manager_journal::is_entry_path(Path::new(
            ah_domain_types::manager_journal::STANDING_STATE_FILE
        )));

        // Rejection twin: an overlay-like schema that requires a :CAMPAIGN:
        // on every entry rejects the same standing state.
        let strict = || -> std::result::Result<oq_core::Schema, String> {
            let text = format!(
                "{}\n[[rules]]\nid = \"overlay.campaign\"\nselect = \".children[]\"\nassert = \".properties.campaign != null\"\nmessage = \"overlay requires :CAMPAIGN:\"\nline = \".line\"\n",
                fs::read_to_string(
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../../ah-lib/specs/manager-journal.schema.toml")
                )
                .unwrap()
            );
            ah_domain_types::manager_journal::load_schema(&text).map_err(|e| e.to_string())
        };
        let fresh = tempfile::tempdir().unwrap();
        let fresh_root = fs::canonicalize(fresh.path()).unwrap();
        fixture(&fresh_root);
        let error = bootstrap_index(&BootstrapIndexRequest {
            journal_schema: &strict,
            ..request(&fresh_root, None, &context)
        })
        .unwrap_err();
        assert!(
            matches!(&error, BootstrapIndexError::StandingState { reason, .. } if reason.contains("overlay requires :CAMPAIGN: [overlay.campaign]")),
            "{error}"
        );
        assert!(
            !fresh_root.join(".ah").exists(),
            "nothing may be published on failure"
        );
    }

    /// Rejection twins of the workspace: a missing path and a regular file.
    #[test]
    fn test_bootstrap_index_rejects_an_invalid_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let context = ManagerContextConfig::default();
        let missing = dir.path().join("missing");
        let error = bootstrap_index(&request(&missing, None, &context)).unwrap_err();
        assert!(
            matches!(&error, BootstrapIndexError::InvalidWorkspace { path, .. } if *path == missing),
            "{error}"
        );
        let file = dir.path().join("file");
        fs::write(&file, "x").unwrap();
        let error = bootstrap_index(&request(&file, None, &context)).unwrap_err();
        assert!(
            matches!(&error, BootstrapIndexError::InvalidWorkspace { path, .. } if *path == file),
            "{error}"
        );
        assert!(error.to_string().contains("not a directory"), "{error}");
        assert!(!missing.exists());
    }

    /// Rejection twins of the output: a symlink, a directory, the standing
    /// state and a path inside the journal directory are refused, and the
    /// existing index and journal files keep their bytes; the control arm
    /// (the same workspace with the default output) succeeds.
    #[test]
    fn test_bootstrap_index_rejects_output_collisions() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fixture(&root);
        let context = ManagerContextConfig::default();
        let control = bootstrap_index(&request(&root, None, &context)).unwrap();
        let index = fs::read(&control.index_path).unwrap();
        let standing = fs::read(&control.standing_state_path).unwrap();
        write(
            &root,
            ".ah/manager-journal/2026/11/2026-11-15T00-00-00Z-entry.org",
            "entry bytes\n",
        );

        mkdir(&root, "out-dir");
        // Extended only by the Unix-only symlink case below.
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut refused = vec![
            ("out-dir", "it is not a regular file"),
            (
                ".ah/manager-journal/standing-state.org",
                "it is the Manager Journal standing state",
            ),
            (
                ".ah/manager-journal/2026/11/2026-11-15T00-00-00Z-entry.org",
                "it is existing Manager Journal state",
            ),
        ];
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("specs/Alpha-Overview.md", root.join("index-link.md"))
                .unwrap();
            refused.push(("index-link.md", "it is a symlink"));
            // The default output itself replaced by a symlink.
            fs::remove_file(&control.index_path).unwrap();
            std::os::unix::fs::symlink("../specs/Alpha-Overview.md", &control.index_path).unwrap();
            let error = bootstrap_index(&request(&root, None, &context)).unwrap_err();
            assert!(error.to_string().contains("it is a symlink"), "{error}");
            fs::remove_file(&control.index_path).unwrap();
            fs::write(&control.index_path, &index).unwrap();
        }
        let overview = fs::read(root.join("specs/Alpha-Overview.md")).unwrap();
        for (output, reason) in refused {
            let error = bootstrap_index(&request(&root, Some(PathBuf::from(output)), &context))
                .unwrap_err();
            assert!(
                matches!(&error, BootstrapIndexError::InvalidOutput { .. })
                    && error.to_string().contains(reason),
                "{output}: {error}"
            );
        }
        assert_eq!(fs::read(&control.index_path).unwrap(), index);
        assert_eq!(fs::read(&control.standing_state_path).unwrap(), standing);
        assert_eq!(
            fs::read(root.join("specs/Alpha-Overview.md")).unwrap(),
            overview
        );
        assert_eq!(
            fs::read(root.join(".ah/manager-journal/2026/11/2026-11-15T00-00-00Z-entry.org"))
                .unwrap(),
            b"entry bytes\n"
        );
    }

    /// An explicit `--output` outside the workspace is written with links that
    /// resolve from its own directory, its parents are created, and the
    /// standing state's coordinate climbs out of the workspace.
    #[test]
    fn test_bootstrap_index_explicit_output_outside_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap().join("ws");
        mkdir(&root, "");
        fixture(&root);
        let context = ManagerContextConfig::default();
        let outside = root.parent().unwrap().join("elsewhere/deeper/index.md");
        let outcome = bootstrap_index(&request(&root, Some(outside.clone()), &context)).unwrap();
        assert_eq!(outcome.index_path, outside);
        let index = fs::read_to_string(&outside).unwrap();
        assert!(
            index.contains("](../../ws/specs/Alpha-Overview.md)"),
            "{index}"
        );
        for destination in destinations(&index) {
            assert!(
                outside.parent().unwrap().join(&destination).is_file(),
                "{destination}"
            );
        }
        let standing = fs::read_to_string(&outcome.standing_state_path).unwrap();
        assert!(
            standing.contains(":REFS: ../elsewhere/deeper/index.md\n"),
            "{standing}"
        );
    }

    /// A workspace whose repositories have no specs still indexes every
    /// repository in Part 1 and states that each has none in Part 2.
    #[test]
    fn test_bootstrap_index_repository_without_specs() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        // The workspace root has no Git metadata and is still included.
        mkdir(&root, "only/.git");
        write(&root, "only/README.md", "# Only\n");
        let context = ManagerContextConfig::default();
        let outcome = bootstrap_index(&request(&root, None, &context)).unwrap();
        assert_eq!((outcome.repositories, outcome.specifications), (2, 0));
        let index = fs::read_to_string(&outcome.index_path).unwrap();
        assert!(
            index.contains("## `.`\n\n- README: none\n- Specifications: none\n"),
            "{index}"
        );
        assert!(
            index.contains(
                "## `only`\n\n**Only**\n\n- README: [`only/README.md`](../only/README.md)\n"
            ),
            "{index}"
        );
        assert_eq!(index.matches("_No specifications._").count(), 2, "{index}");
    }

    /// Malformed and unreadable owned inputs fail naming the path, and an
    /// existing index keeps its bytes; the same file outside any spec
    /// directory is not an input and does not fail the run.
    #[test]
    fn test_bootstrap_index_fails_on_malformed_or_unreadable_input() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fixture(&root);
        let context = ManagerContextConfig::default();
        write(&root, "docs/binary.md", "");
        fs::write(root.join("docs/binary.md"), b"\xFF\xFE not utf-8").unwrap();
        let control = bootstrap_index(&request(&root, None, &context)).unwrap();
        let index = fs::read(&control.index_path).unwrap();

        let bad = root.join("specs/Binary.md");
        fs::write(&bad, b"\xFF\xFE not utf-8").unwrap();
        let error = bootstrap_index(&request(&root, None, &context)).unwrap_err();
        assert!(
            matches!(&error, BootstrapIndexError::NotUtf8 { path, .. } if *path == bad),
            "{error}"
        );
        assert_eq!(fs::read(&control.index_path).unwrap(), index);
        fs::remove_file(&bad).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::PermissionsExt;
            let odd = root.join("specs").join(OsStr::from_bytes(b"bad-\xFF.md"));
            // APFS (macOS) refuses a file name that is not valid UTF-8 with
            // EILSEQ, so discovery can never meet one there and the case has
            // nothing to check. Any other failure to create the fixture is a
            // test failure; ext4, btrfs and the like accept the name.
            match fs::write(&odd, "# Odd\n") {
                Err(create) if create.raw_os_error() == Some(libc::EILSEQ) => {}
                created => {
                    created.unwrap();
                    let error = bootstrap_index(&request(&root, None, &context)).unwrap_err();
                    assert!(
                        matches!(&error, BootstrapIndexError::NotUtf8 { path, .. } if *path == odd),
                        "{error}"
                    );
                    fs::remove_file(&odd).unwrap();
                }
            }

            let locked = root.join("specs/Locked.md");
            fs::write(&locked, "# Locked\n").unwrap();
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
            // Root (or a capability) reads through mode 000; the check is only
            // meaningful when the permission actually denies reading.
            if fs::read(&locked).is_err() {
                let error = bootstrap_index(&request(&root, None, &context)).unwrap_err();
                assert!(
                    matches!(&error, BootstrapIndexError::Read { path, .. } if *path == locked),
                    "{error}"
                );
                let sealed = root.join("alpha/specs/sealed");
                fs::remove_file(&locked).unwrap();
                mkdir(&root, "alpha/specs/sealed");
                fs::set_permissions(&sealed, fs::Permissions::from_mode(0o000)).unwrap();
                let error = bootstrap_index(&request(&root, None, &context)).unwrap_err();
                fs::set_permissions(&sealed, fs::Permissions::from_mode(0o755)).unwrap();
                assert!(
                    matches!(&error, BootstrapIndexError::Traverse { path, .. } if *path == sealed),
                    "{error}"
                );
            } else {
                fs::set_permissions(&locked, fs::Permissions::from_mode(0o644)).unwrap();
            }
            assert_eq!(fs::read(&control.index_path).unwrap(), index);
        }
    }

    /// Summary extraction: front matter, block quotes, lists, tables, HTML and
    /// fences are not prose; setext titles are read; links and images become
    /// text; a long paragraph is kept whole.
    #[test]
    fn test_bootstrap_index_markdown_summaries() {
        let text = "---\ntitle: x\n---\n<a id=\"top\"></a>\n\n# Title with [link](a.md) ##\n\n> **Status:** draft\n\n- list\n\n| a | b |\n\n```\nnot prose\n```\n\n[![badge](b.svg)](c)\n\nFirst `[code]` prose ![img](i.png) with <https://x.y> and [ref][r] <b>bold</b>\ncontinued.\n\nSecond.\n";
        let (title, summary) = summarize_markdown(text);
        assert_eq!(title.as_deref(), Some("Title with link"));
        assert_eq!(
            summary.as_deref(),
            Some("First `[code]` prose img with https://x.y and ref bold continued.")
        );
        assert_eq!(
            summarize_markdown("Setext\n---\n\nProse [unclosed\n"),
            (Some("Setext".into()), Some("Prose \\[unclosed".into()))
        );
        let long = format!("# T\n\n{}\n", "word ".repeat(100));
        let summary = summarize_markdown(&long).1.unwrap();
        assert_eq!(summary, "word ".repeat(100).trim_end());
        assert_eq!(
            summarize_markdown("```\n# not a title\n```\n"),
            (None, None)
        );
        assert_eq!(percent_escape("a b/(c)ä.md"), "a%20b/%28c%29%C3%A4.md");
    }

    /// Every specification of `inventory`, workspace-relative, in inventory
    /// order (repositories by path, then specifications by path).
    fn spec_paths(inventory: &WorkspaceInventory) -> Vec<String> {
        inventory
            .repositories
            .iter()
            .flat_map(|repo| repo.specs.iter().map(|spec| spec.path.joined()))
            .collect()
    }

    fn repository_paths(inventory: &WorkspaceInventory) -> Vec<String> {
        inventory.repositories.iter().map(|repo| repo.path.joined()).collect()
    }

    /// Operator decision 1: besides the named skip list, discovery honours
    /// each repository's Git ignore rules — `.gitignore` files (a deeper one
    /// and a later `!` pattern override), `$GIT_DIR/info/exclude` (also
    /// through a `.git` file's `gitdir:` and a linked worktree's `commondir`)
    /// and the global excludes file. An ignored directory hides its README,
    /// specs and nested repositories; a nested repository's files follow only
    /// its own rules; a symlinked `.gitignore` is not read. The negative
    /// control removes every rule from the same tree and discovers every
    /// planted file, so each exclusion is the rules' doing.
    #[test]
    fn test_bootstrap_index_honours_git_ignore_rules() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let global = elsewhere.path().join("global-ignore");
        fs::write(&global, "*.global.md\n").unwrap();

        mkdir(&root, ".git/info");
        write(
            &root,
            ".gitignore",
            "\u{feff}# build output\nbuild/\n*.draft.md\n!specs/Keep.draft.md\nREADME.local.md\nPrivate.md\n[unclosed\n",
        );
        write(&root, ".git/info/exclude", "cache-dir/\n");
        write(&root, "specs/.gitignore", "Local.md\n");
        write(&root, "README.md", "# Root\n");
        write(&root, "README.local.md", "# Local readme\n");
        write(&root, "specs/Kept.md", "# Kept\n");
        write(&root, "specs/Skip.draft.md", "# Draft\n");
        write(&root, "specs/Keep.draft.md", "# Re-included draft\n");
        write(&root, "specs/Local.md", "# Local\n");
        write(&root, "specs/sub/Local.md", "# Local below\n");
        write(&root, "specs/Private.md", "# Private\n");
        write(&root, "specs/Wip.global.md", "# Global\n");
        write(&root, "specs/cache-dir/Cached.md", "# Cached\n");
        // An ignored directory hides a repository, its README and its specs.
        mkdir(&root, "build/generated/.git");
        write(&root, "build/generated/README.md", "# Generated\n");
        write(&root, "build/generated/specs/Gen.md", "# Gen\n");
        // A submodule-style repository: the enclosing rules do not apply
        // inside it, its gitdir's info/exclude does.
        write(&root, "nested/.git", "gitdir: ../.git/modules/nested\n");
        write(&root, ".git/modules/nested/info/exclude", "Excluded.md\n");
        write(&root, "nested/specs/Private.md", "# Nested private\n");
        write(&root, "nested/specs/Skip.draft.md", "# Nested draft\n");
        write(&root, "nested/specs/Excluded.md", "# Excluded\n");
        // A linked worktree: its excludes live in the common directory.
        write(&root, "worktree/.git", "gitdir: ../.git/worktrees/wt\n");
        write(&root, ".git/worktrees/wt/commondir", "../..\n");
        write(&root, "worktree/specs/Wt.md", "# Worktree\n");
        write(&root, "worktree/specs/cache-dir/Wt-Cached.md", "# Cached\n");
        #[cfg(unix)]
        {
            // Read, this would exclude every nested spec.
            fs::write(elsewhere.path().join("everything"), "*.md\n").unwrap();
            std::os::unix::fs::symlink(
                elsewhere.path().join("everything"),
                root.join("nested/.gitignore"),
            )
            .unwrap();
        }

        let options = DiscoveryOptions {
            global_excludes: Some(global.clone()),
            excluded_files: Vec::new(),
        };
        let inventory = discover_workspace(&root, &options).unwrap();
        assert_eq!(repository_paths(&inventory), ["", "nested", "worktree"]);
        assert_eq!(
            spec_paths(&inventory),
            [
                "specs/Keep.draft.md",
                "specs/Kept.md",
                "nested/specs/Private.md",
                "nested/specs/Skip.draft.md",
                "worktree/specs/Wt.md",
            ]
        );
        let readmes: Vec<String> =
            inventory.repositories[0].readmes.iter().map(|r| r.path.joined()).collect();
        assert_eq!(readmes, ["README.md"]);

        // Without the global excludes file only its pattern stops applying.
        let without_global = discover_workspace(&root, &DiscoveryOptions::default()).unwrap();
        assert_eq!(
            spec_paths(&without_global),
            [
                "specs/Keep.draft.md",
                "specs/Kept.md",
                "specs/Wip.global.md",
                "nested/specs/Private.md",
                "nested/specs/Skip.draft.md",
                "worktree/specs/Wt.md",
            ]
        );

        // An unreadable ignore file fails the run naming it, rather than
        // silently indexing what it excludes.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let rules = root.join("specs/.gitignore");
            fs::set_permissions(&rules, fs::Permissions::from_mode(0o000)).unwrap();
            if fs::read(&rules).is_err() {
                let error = discover_workspace(&root, &options).unwrap_err();
                assert!(
                    matches!(&error, BootstrapIndexError::Read { path, .. } if *path == rules),
                    "{error}"
                );
            }
            fs::set_permissions(&rules, fs::Permissions::from_mode(0o644)).unwrap();
        }

        // Negative control: the same tree without any rule discovers every
        // planted repository and file.
        for rules in [
            ".gitignore",
            "specs/.gitignore",
            ".git/info/exclude",
            ".git/modules/nested/info/exclude",
            "nested/.gitignore",
        ] {
            let _ = fs::remove_file(root.join(rules));
        }
        let everything = discover_workspace(&root, &DiscoveryOptions::default()).unwrap();
        assert_eq!(
            repository_paths(&everything),
            ["", "build/generated", "nested", "worktree"]
        );
        assert_eq!(
            spec_paths(&everything),
            [
                "specs/Keep.draft.md",
                "specs/Kept.md",
                "specs/Local.md",
                "specs/Private.md",
                "specs/Skip.draft.md",
                "specs/Wip.global.md",
                "specs/cache-dir/Cached.md",
                "specs/sub/Local.md",
                "build/generated/specs/Gen.md",
                "nested/specs/Excluded.md",
                "nested/specs/Private.md",
                "nested/specs/Skip.draft.md",
                "worktree/specs/Wt.md",
                "worktree/specs/cache-dir/Wt-Cached.md",
            ]
        );
        assert_eq!(everything.repositories[0].readmes.len(), 2);
    }

    /// Operator decision 2: a directory with Git's bare layout (a `HEAD`
    /// entry, `objects/` and `refs/` directories) is not traversed, wherever
    /// it lies. Rejection twins: a directory missing any one of the three, or
    /// whose `HEAD` is a directory or whose `refs` is a file, is an ordinary
    /// directory and is traversed.
    #[test]
    fn test_bootstrap_index_skips_bare_layout_directories() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let bare = |relative: &str| {
            write(&root, &format!("{relative}/HEAD"), "ref: refs/heads/main\n");
            mkdir(&root, &format!("{relative}/objects/pack"));
            mkdir(&root, &format!("{relative}/refs/heads"));
        };
        bare("specs/mirror.git");
        write(
            &root,
            "specs/mirror.git/Inside.md",
            "# Inside a bare store\n",
        );
        // A bare store at the top level hiding a would-be repository.
        bare("store");
        mkdir(&root, "store/checkout/.git");
        write(&root, "store/checkout/specs/Hidden.md", "# Hidden\n");

        write(&root, "specs/no-refs/HEAD", "x\n");
        mkdir(&root, "specs/no-refs/objects");
        write(&root, "specs/no-refs/Inside.md", "# No refs\n");
        mkdir(&root, "specs/no-head/objects");
        mkdir(&root, "specs/no-head/refs");
        write(&root, "specs/no-head/Inside.md", "# No head\n");
        write(&root, "specs/no-objects/HEAD", "x\n");
        mkdir(&root, "specs/no-objects/refs");
        write(&root, "specs/no-objects/Inside.md", "# No objects\n");
        mkdir(&root, "specs/head-dir/HEAD");
        mkdir(&root, "specs/head-dir/objects");
        mkdir(&root, "specs/head-dir/refs");
        write(&root, "specs/head-dir/Inside.md", "# HEAD is a directory\n");
        write(&root, "specs/refs-file/HEAD", "x\n");
        mkdir(&root, "specs/refs-file/objects");
        write(&root, "specs/refs-file/refs", "x\n");
        write(&root, "specs/refs-file/Inside.md", "# refs is a file\n");

        let inventory = discover_workspace(&root, &DiscoveryOptions::default()).unwrap();
        assert_eq!(repository_paths(&inventory), [""]);
        assert_eq!(
            spec_paths(&inventory),
            [
                "specs/head-dir/Inside.md",
                "specs/no-head/Inside.md",
                "specs/no-objects/Inside.md",
                "specs/no-refs/Inside.md",
                "specs/refs-file/Inside.md",
            ]
        );
    }

    /// Operator decision 3: Markdown is `.md` or `.markdown` in any ASCII
    /// case. Rejection twins: `.mdx`, `.md.txt`, a bare `md` name and a
    /// dot-file named `.md` are not Markdown.
    #[test]
    fn test_bootstrap_index_markdown_extensions() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        for name in [
            "Lower.md",
            "Upper.MD",
            "Mixed.Md",
            "Long.markdown",
            "Long-Upper.MARKDOWN",
            "Component.mdx",
            "Notes.md.txt",
            "md",
            ".md",
            "Plain.txt",
        ] {
            write(&root, &format!("specs/{name}"), "# T\n\nProse.\n");
        }
        let inventory = discover_workspace(&root, &DiscoveryOptions::default()).unwrap();
        let mut specs = spec_paths(&inventory);
        specs.sort();
        assert_eq!(
            specs,
            [
                "specs/Long-Upper.MARKDOWN",
                "specs/Long.markdown",
                "specs/Lower.md",
                "specs/Mixed.Md",
                "specs/Upper.MD",
            ]
        );
        for spec in &inventory.repositories[0].specs {
            assert_eq!(spec.title.as_deref(), Some("T"), "{spec:?}");
            assert_eq!(spec.summary.as_deref(), Some("Prose."), "{spec:?}");
        }
    }

    /// Operator decision 4: an index written under a spec directory is never
    /// indexed, so a rerun is byte-identical instead of linking the previous
    /// index. Negative control: the same bytes at another path in that
    /// directory are a specification.
    #[test]
    fn test_bootstrap_index_output_under_a_spec_directory_is_not_indexed() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fixture(&root);
        let context = ManagerContextConfig::default();
        let output = Some(PathBuf::from("specs/Workspace-Index.md"));
        let first = bootstrap_index(&request(&root, output.clone(), &context)).unwrap();
        assert_eq!(first.index_path, root.join("specs/Workspace-Index.md"));
        assert_eq!(first.specifications, FIXTURE_SPECS.len());
        let index = fs::read(&first.index_path).unwrap();
        let second = bootstrap_index(&request(&root, output.clone(), &context)).unwrap();
        assert_eq!(second.specifications, FIXTURE_SPECS.len());
        assert_eq!(fs::read(&second.index_path).unwrap(), index);
        assert!(!String::from_utf8(index.clone()).unwrap().contains("Workspace-Index.md"));

        fs::write(root.join("specs/Copy-Of-Index.md"), &index).unwrap();
        let third = bootstrap_index(&request(&root, output, &context)).unwrap();
        assert_eq!(third.specifications, FIXTURE_SPECS.len() + 1);
        let refreshed = fs::read_to_string(&third.index_path).unwrap();
        assert!(
            refreshed.contains("[`specs/Copy-Of-Index.md`](../specs/Copy-Of-Index.md)"),
            "{refreshed}"
        );
        assert!(
            !refreshed.contains("specs/Workspace-Index.md"),
            "{refreshed}"
        );
    }

    /// Operator decision 5: a `.git` symlink marks a repository and is not
    /// followed — a dangling one counts too, and the directory it names is
    /// never entered through it. Rejection twin: a symlink to a repository
    /// directory is not traversed, so it adds no repository.
    #[cfg(unix)]
    #[test]
    fn test_bootstrap_index_git_symlink_is_a_repository_marker() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        mkdir(&root, "repo-tool");
        std::os::unix::fs::symlink(
            "../.repo/projects/repo-tool.git",
            root.join("repo-tool/.git"),
        )
        .unwrap();
        write(&root, "repo-tool/README.md", "# Repo tool checkout\n");
        write(&root, "repo-tool/specs/Owned.md", "# Owned\n");
        mkdir(&root, ".repo/projects/repo-tool.git/specs");
        write(
            &root,
            ".repo/projects/repo-tool.git/specs/Store.md",
            "# Store\n",
        );
        mkdir(&root, "dangling");
        std::os::unix::fs::symlink(
            "/nonexistent/agent-harbor/test.git",
            root.join("dangling/.git"),
        )
        .unwrap();
        write(&root, "dangling/specs/Dangling.md", "# Dangling\n");
        std::os::unix::fs::symlink("repo-tool", root.join("repo-tool-link")).unwrap();

        let inventory = discover_workspace(&root, &DiscoveryOptions::default()).unwrap();
        assert_eq!(repository_paths(&inventory), ["", "dangling", "repo-tool"]);
        assert_eq!(
            spec_paths(&inventory),
            ["dangling/specs/Dangling.md", "repo-tool/specs/Owned.md"]
        );
        assert_eq!(
            inventory.repositories[2].readmes[0].title.as_deref(),
            Some("Repo tool checkout")
        );
    }

    /// Operator decision 6: an output whose workspace-relative `:REFS:`
    /// coordinate would contain a comma is refused naming the path, before
    /// anything is written — inside the workspace, outside it (the `../`
    /// form), and from the configured default. Negative control: a comma in
    /// a directory the workspace and the output share is not part of the
    /// coordinate, so that output is accepted.
    #[test]
    fn test_bootstrap_index_refuses_a_comma_in_the_index_coordinate() {
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap().join("shared,dir");
        let root = base.join("ws");
        mkdir(&root, "");
        fixture(&root);
        let context = ManagerContextConfig::default();
        let before: Vec<_> = fs::read_dir(&base).unwrap().map(|e| e.unwrap().file_name()).collect();

        let inside = root.join("specs,v2/index.md");
        let outside = base.join("a,b/index.md");
        for (output, context) in [
            (Some(PathBuf::from("specs,v2/index.md")), context.clone()),
            (Some(outside.clone()), context.clone()),
            (
                None,
                ManagerContextConfig {
                    workspace_index_path: "specs,v2/index.md".into(),
                    ..context.clone()
                },
            ),
        ] {
            let error = bootstrap_index(&request(&root, output.clone(), &context)).unwrap_err();
            let expected = if output.as_deref() == Some(outside.as_path()) {
                &outside
            } else {
                &inside
            };
            assert!(
                matches!(&error, BootstrapIndexError::InvalidOutput { path, reason }
                    if path == expected && reason.contains("contains a comma")),
                "{output:?}: {error}"
            );
            assert!(
                error.to_string().contains(&*expected.to_string_lossy()),
                "{error}"
            );
        }
        assert!(!root.join(".ah").exists() && !root.join("specs,v2").exists());
        let after: Vec<_> = fs::read_dir(&base).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(before, after, "nothing may be written beside the workspace");

        let accepted = base.join("out/index.md");
        let outcome = bootstrap_index(&request(&root, Some(accepted.clone()), &context)).unwrap();
        assert_eq!(outcome.index_path, accepted);
        let standing = fs::read_to_string(&outcome.standing_state_path).unwrap();
        assert!(standing.contains(":REFS: ../out/index.md\n"), "{standing}");
    }

    /// An ignore file that is a FIFO (here the `info/exclude` a submodule's
    /// `gitdir:` names) or `/dev/null` (a common `core.excludesFile`) holds no
    /// rules, as in Git, and never blocks the run on a reader-less FIFO. The
    /// control arm replaces the FIFO with a regular file and its pattern
    /// applies.
    #[cfg(unix)]
    #[test]
    fn test_bootstrap_index_non_regular_ignore_files_hold_no_rules() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        write(&root, "nested/.git", "gitdir: ../.git/modules/nested\n");
        mkdir(&root, ".git/modules/nested/info");
        let fifo = root.join(".git/modules/nested/info/exclude");
        let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: `name` is a valid NUL-terminated path for the call's duration.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o644) }, 0);
        write(&root, "nested/specs/Excluded.md", "# Excluded\n");
        write(&root, "nested/specs/Kept.md", "# Kept\n");
        let options = DiscoveryOptions {
            global_excludes: Some(PathBuf::from("/dev/null")),
            excluded_files: Vec::new(),
        };

        // Run on a thread so a regression that blocks on the FIFO fails the
        // test instead of hanging it.
        let (sender, receiver) = std::sync::mpsc::channel();
        let (thread_root, thread_options) = (root.clone(), options.clone());
        std::thread::spawn(move || {
            let _ = sender
                .send(discover_workspace(&thread_root, &thread_options).map(|i| spec_paths(&i)));
        });
        let specs = receiver
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("discovery blocked on the FIFO")
            .unwrap();
        assert_eq!(specs, ["nested/specs/Excluded.md", "nested/specs/Kept.md"]);

        fs::remove_file(&fifo).unwrap();
        fs::write(&fifo, "Excluded.md\n").unwrap();
        let inventory = discover_workspace(&root, &options).unwrap();
        assert_eq!(spec_paths(&inventory), ["nested/specs/Kept.md"]);
    }

    /// A line break in the index coordinate would end the standing state's
    /// `:REFS:` property line, so an output whose coordinate holds a newline
    /// or a carriage return is refused like a comma: naming the path, before
    /// anything is written, whether or not the standing state already exists.
    /// The control arm shows the same refresh with a plain name succeeds.
    #[cfg(unix)]
    #[test]
    fn test_bootstrap_index_refuses_a_line_break_in_the_index_coordinate() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fixture(&root);
        let context = ManagerContextConfig::default();

        for (exists, name) in [
            (false, "specs\nv2/index.md"),
            (false, "index\r.md"),
            (true, "specs\nv2/index.md"),
            (true, "index\n.md"),
        ] {
            if exists {
                bootstrap_index(&request(&root, None, &context)).unwrap();
            }
            let before = fs::read_dir(&root).unwrap().count();
            let error =
                bootstrap_index(&request(&root, Some(PathBuf::from(name)), &context)).unwrap_err();
            let expected = root.join(name);
            assert!(
                matches!(&error, BootstrapIndexError::InvalidOutput { path, reason }
                    if *path == expected && reason.contains("line break")),
                "{name:?}: {error}"
            );
            assert_eq!(fs::read_dir(&root).unwrap().count(), before, "{name:?}");
            assert!(!root.join(name).exists() && !root.join("specs\nv2").exists());
            assert_eq!(root.join(".ah").exists(), exists, "{name:?}");
        }

        let outcome = bootstrap_index(&request(
            &root,
            Some(PathBuf::from("specs/v2/index.md")),
            &context,
        ))
        .unwrap();
        assert!(outcome.index_path.exists());
    }

    /// Operator decision 7: the standing state is published before the index
    /// is renamed into place, so when creating the standing state fails the
    /// previous index keeps its bytes and no temporary file remains. The
    /// control arm shows the same refresh replaces the index once the
    /// standing state can be created.
    #[cfg(unix)]
    #[test]
    fn test_bootstrap_index_publishes_the_standing_state_before_the_index() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fixture(&root);
        let context = ManagerContextConfig::default();
        let first = bootstrap_index(&request(&root, None, &context)).unwrap();
        let index = fs::read(&first.index_path).unwrap();
        fs::remove_file(&first.standing_state_path).unwrap();
        write(&root, "gamma/specs/New.md", "# New\n");
        let journal = root.join(".ah/manager-journal");
        fs::set_permissions(&journal, fs::Permissions::from_mode(0o555)).unwrap();
        let probe = journal.join("probe");
        let denied = fs::write(&probe, "x").is_err();
        let _ = fs::remove_file(&probe);
        if denied {
            let error = bootstrap_index(&request(&root, None, &context)).unwrap_err();
            assert!(
                matches!(&error, BootstrapIndexError::Write { path, .. } if *path == first.standing_state_path),
                "{error}"
            );
            assert_eq!(fs::read(&first.index_path).unwrap(), index);
            let leftovers: Vec<_> = fs::read_dir(root.join(".ah"))
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .filter(|n| n.to_string_lossy().ends_with(".tmp"))
                .collect();
            assert!(leftovers.is_empty(), "{leftovers:?}");
        }
        fs::set_permissions(&journal, fs::Permissions::from_mode(0o755)).unwrap();
        let control = bootstrap_index(&request(&root, None, &context)).unwrap();
        assert_eq!(control.standing_state, StandingStateWrite::Created);
        assert!(fs::read_to_string(&control.index_path).unwrap().contains("gamma/specs/New.md"));
    }

    /// Operator decision 8: only `README` and `README.md` (the extension in
    /// any ASCII case) are read and summarised; every other root `README*`
    /// is linked in Part 1 without being read, so a non-UTF-8 `README.pdf`
    /// or an unreadable `README.txt` no longer fails the run, and a
    /// `README.org` contributes no summary. Rejection twins: a non-UTF-8
    /// `README.md` still fails naming it, and `Readme.md` is not a README.
    #[test]
    fn test_bootstrap_index_links_but_does_not_read_other_readmes() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        write(&root, "README.md", "# Root\n\nRoot prose.\n");
        write(&root, "README.org", "#+TITLE: Org title\n\nOrg prose.\n");
        fs::write(root.join("README.pdf"), b"%PDF-1.7\n\xFF\xFE\x00binary").unwrap();
        write(&root, "README.markdown", "# Long form\n");
        // `Readme.md` lives in a repository of its own: on a case-insensitive
        // file system (APFS, NTFS) it and `README.md` are one file, and the
        // later write would replace the root README's content.
        mkdir(&root, "mixed/.git");
        write(&root, "mixed/Readme.md", "# Not a README\n");
        mkdir(&root, "org-only/.git");
        write(
            &root,
            "org-only/README.org",
            "#+TITLE: Only org\n\nOrg prose.\n",
        );
        mkdir(&root, "upper/.git");
        write(&root, "upper/README.MD", "# Upper\n\nUpper prose.\n");
        mkdir(&root, "plain/.git");
        write(&root, "plain/README", "Plain prose.\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            write(&root, "README.txt", "locked\n");
            fs::set_permissions(root.join("README.txt"), fs::Permissions::from_mode(0o000))
                .unwrap();
        }
        let context = ManagerContextConfig::default();
        let outcome = bootstrap_index(&request(&root, None, &context)).unwrap();
        let index = fs::read_to_string(&outcome.index_path).unwrap();
        let readme_line = if cfg!(unix) {
            "- README: [`README.markdown`](../README.markdown), [`README.md`](../README.md), [`README.org`](../README.org), [`README.pdf`](../README.pdf), [`README.txt`](../README.txt)\n"
        } else {
            "- README: [`README.markdown`](../README.markdown), [`README.md`](../README.md), [`README.org`](../README.org), [`README.pdf`](../README.pdf)\n"
        };
        assert!(
            index.contains(&format!(
                "## `.`\n\n**Root** — Root prose.\n\n{readme_line}"
            )),
            "{index}"
        );
        assert!(
            index.contains(
                "## `org-only`\n\n- README: [`org-only/README.org`](../org-only/README.org)\n"
            ),
            "{index}"
        );
        assert!(
            index.contains("## `upper`\n\n**Upper** — Upper prose.\n\n- README: [`upper/README.MD`](../upper/README.MD)\n"),
            "{index}"
        );
        assert!(
            index.contains(
                "## `plain`\n\nPlain prose.\n\n- README: [`plain/README`](../plain/README)\n"
            ),
            "{index}"
        );
        assert!(
            !index.contains("Org title")
                && !index.contains("Only org")
                && !index.contains("Org prose"),
            "{index}"
        );
        assert!(index.contains("## `mixed`\n\n- README: none\n"), "{index}");
        assert!(
            !index.contains("Readme.md")
                && !index.contains("Not a README")
                && !index.contains("Long form"),
            "{index}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(root.join("README.txt"), fs::Permissions::from_mode(0o644))
                .unwrap();
        }

        let bad = root.join("upper/README.MD");
        fs::write(&bad, b"\xFF\xFE not utf-8").unwrap();
        let error = bootstrap_index(&request(&root, None, &context)).unwrap_err();
        assert!(
            matches!(&error, BootstrapIndexError::NotUtf8 { path, .. } if *path == bad),
            "{error}"
        );
    }
}

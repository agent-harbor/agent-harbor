// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Git fallback for the session start/end snapshot contract in REST-Service/API.md.
//! The manifest belongs to one session in one workspace. Each member repository
//! keeps immutable trees under private refs, so committing or running another
//! session later cannot move either endpoint of a finished session's diff.

use ah_rest_api_contract::SnapshotDiffFileStat;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Component, Path, PathBuf},
    process::Command,
};

const DIRECTORY: &str = ".ah/session-git";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Repository {
    path: PathBuf,
    /// HEAD at launch is retained even when a dirty launch needs a different tree.
    head: Option<String>,
    start: String,
    end: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Inspection {
    workspace: PathBuf,
    repositories: Vec<Repository>,
}

pub(crate) struct Diff {
    pub diff: String,
    pub stat: String,
    pub files: Vec<SnapshotDiffFileStat>,
}

fn key(session_id: &str) -> String {
    format!("{:x}", Sha256::digest(session_id.as_bytes()))
}

fn manifest_path(workspace: &Path, session_id: &str) -> PathBuf {
    workspace.join(DIRECTORY).join(format!("{}.json", key(session_id)))
}

fn command(repo: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .args([
            "-c",
            "core.quotePath=false",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .arg("-C")
        .arg(repo);
    for name in [
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_COMMON_DIR",
        "GIT_DIR",
        "GIT_INDEX_FILE",
        "GIT_NAMESPACE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_QUARANTINE_PATH",
        "GIT_WORK_TREE",
    ] {
        command.env_remove(name);
    }
    command.env("GIT_WORK_TREE", repo);
    command
}

fn git(repo: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = command(repo).args(args).output()?;
    ensure!(
        output.status.success(),
        "git {} in {}: {}",
        args.join(" "),
        repo.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}

fn text(repo: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8_lossy(&git(repo, args)?).into_owned())
}

fn repo_path(workspace: &Path, relative: &Path) -> Result<PathBuf> {
    ensure!(
        relative.components().all(|c| matches!(c, Component::Normal(_))),
        "invalid session repository path"
    );
    let path = dunce::canonicalize(workspace.join(relative))?;
    ensure!(
        path.starts_with(workspace),
        "session repository escaped its workspace"
    );
    Ok(path)
}

/// Capture before work starts; a launcher registering the same session again
/// keeps the original baseline. A copied manifest from another branch does not.
pub fn start(workspace: &Path, session_id: &str) -> Result<()> {
    if !workspace.is_dir() {
        return Ok(());
    }
    let workspace = dunce::canonicalize(workspace)?;
    if let Some(existing) = load(&workspace, session_id)? {
        if existing.workspace == workspace {
            return Ok(());
        }
    }
    // The supplied mount is the session's own branch. Do not walk upward
    // from it and accidentally select a host workspace outside that branch.
    let mut paths = ah_core::workspace::enumerate_repos(&workspace);
    if workspace.join(".git").exists() {
        paths.push(workspace.clone());
    }
    paths.retain(|p| p.join(".git").exists());
    paths = paths
        .into_iter()
        .map(dunce::canonicalize)
        .collect::<std::io::Result<Vec<_>>>()?;
    ensure!(
        paths.iter().all(|path| path.starts_with(&workspace)),
        "repository escaped session workspace"
    );
    paths.sort();
    paths.dedup();
    // Follow repository boundaries within the workspace set, including
    // submodules and untracked nested checkouts. Git enumerates these without
    // walking ignored build outputs, and none becomes an added gitlink.
    let mut cursor = 0;
    while cursor < paths.len() {
        let repo = paths[cursor].clone();
        let untracked = text(&repo, &["ls-files", "--others", "--exclude-standard", "-z"])?;
        let staged = text(&repo, &["ls-files", "--stage", "-z"])?;
        let nested = untracked.split('\0').filter(|path| path.ends_with('/')).chain(
            staged.split('\0').filter_map(|entry| {
                entry
                    .strip_prefix("160000 ")
                    .and_then(|entry| entry.split_once('\t').map(|(_, path)| path))
            }),
        );
        for path in nested {
            let path = repo.join(path);
            if !path.join(".git").exists() {
                continue;
            }
            let path = dunce::canonicalize(path)?;
            if !paths.contains(&path) {
                ensure!(
                    dunce::canonicalize(&path)?.starts_with(&workspace),
                    "nested repository escaped workspace"
                );
                paths.push(path);
            }
        }
        cursor += 1;
    }
    paths.sort();
    if paths.is_empty() {
        return Ok(());
    }
    let _lock = lock_manifest(&workspace, session_id)?;
    if load(&workspace, session_id)?.is_some_and(|saved| saved.workspace == workspace) {
        return Ok(());
    }
    let mut inspection = Inspection {
        workspace: workspace.clone(),
        repositories: Vec::new(),
    };
    for path in paths {
        let relative = path.strip_prefix(&workspace)?.to_path_buf();
        repo_path(&workspace, &relative)?;
        let head = command(&path).args(["rev-parse", "--verify", "--quiet", "HEAD"]).output()?;
        let head = if head.status.success() {
            Some(String::from_utf8(head.stdout)?.trim().to_owned())
        } else {
            None
        };
        inspection.repositories.push(Repository {
            path: relative,
            head,
            start: String::new(),
            end: None,
        });
    }
    for index in 0..inspection.repositories.len() {
        let tree = inspection.capture(index)?;
        let repo = repo_path(&workspace, &inspection.repositories[index].path)?;
        git(
            &repo,
            &[
                "update-ref",
                &format!("refs/ah/session-git/{}/start", key(session_id)),
                &tree,
            ],
        )?;
        inspection.repositories[index].start = tree;
    }
    inspection.save(session_id)
}

/// Freeze the end before publishing terminal status. Replayed terminal writes
/// retain the first snapshot instead of absorbing later sessions' changes.
pub fn finish(workspace: &Path, session_id: &str) -> Result<()> {
    if load(workspace, session_id)?.is_none() {
        return Ok(());
    }
    let _lock = lock_manifest(workspace, session_id)?;
    let Some(mut inspection) = load(workspace, session_id)? else {
        return Ok(());
    };
    ensure!(
        inspection.workspace == dunce::canonicalize(workspace)?,
        "session workspace changed without a launch baseline"
    );
    for index in 0..inspection.repositories.len() {
        if inspection.repositories[index].end.is_some() {
            continue;
        }
        let tree = inspection.capture(index)?;
        let repo = repo_path(&inspection.workspace, &inspection.repositories[index].path)?;
        git(
            &repo,
            &[
                "update-ref",
                &format!("refs/ah/session-git/{}/end", key(session_id)),
                &tree,
            ],
        )?;
        inspection.repositories[index].end = Some(tree);
    }
    inspection.save(session_id)
}

pub(crate) fn load(workspace: &Path, session_id: &str) -> Result<Option<Inspection>> {
    match fs::read(manifest_path(workspace, session_id)) {
        Ok(bytes) => {
            let inspection: Inspection = serde_json::from_slice(&bytes)?;
            for repo in &inspection.repositories {
                for oid in std::iter::once(&repo.start).chain(repo.end.iter()) {
                    ensure!(
                        matches!(oid.len(), 40 | 64)
                            && oid.bytes().all(|byte| byte.is_ascii_hexdigit()),
                        "invalid session Git tree id"
                    );
                }
            }
            Ok(Some(inspection))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

// The launcher, recorder wrapper and operator stop may all publish for one
// session. Serialize their captures so the first complete endpoint wins even
// when two processes attempt settlement together.
fn lock_manifest(workspace: &Path, session_id: &str) -> Result<fs::File> {
    let path = manifest_path(workspace, session_id).with_extension("lock");
    fs::create_dir_all(path.parent().context("manifest parent")?)?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    fs2::FileExt::lock_exclusive(&file)?;
    Ok(file)
}

impl Inspection {
    fn save(&self, session_id: &str) -> Result<()> {
        let path = manifest_path(&self.workspace, session_id);
        let parent = path.parent().context("manifest parent")?;
        fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(file.as_file_mut(), self)?;
        file.persist(path)?;
        Ok(())
    }

    fn exclusions(&self, repository: &Repository) -> Vec<String> {
        let mut exclusions = vec![format!(":(exclude){DIRECTORY}")];
        for child in &self.repositories {
            if child.path != repository.path {
                if let Ok(relative) = child.path.strip_prefix(&repository.path) {
                    exclusions.push(format!(
                        ":(exclude,literal){}",
                        relative.to_string_lossy().replace('\\', "/")
                    ));
                }
            }
        }
        exclusions
    }

    fn capture(&self, index: usize) -> Result<String> {
        let repository = &self.repositories[index];
        let repo = repo_path(&self.workspace, &repository.path)?;
        let temporary = tempfile::tempdir()?;
        let index = temporary.path().join("index");
        // Inspection must not execute repository-selected clean/process
        // filters outside the agent sandbox. Snapshot the file bytes themselves.
        let filters = command(&repo)
            .args([
                "config",
                "--null",
                "--name-only",
                "--get-regexp",
                r"^filter\..*\.(clean|process|required)$",
            ])
            .output()?;
        ensure!(
            filters.status.success() || filters.status.code() == Some(1),
            "could not enumerate Git filters"
        );
        let filters = String::from_utf8(filters.stdout)?;
        let run = |args: &[String]| -> Result<String> {
            let mut command = command(&repo);
            for key in filters.split('\0').filter(|key| !key.is_empty()) {
                command.arg("-c").arg(format!(
                    "{key}={}",
                    if key.ends_with(".required") {
                        "false"
                    } else {
                        ""
                    }
                ));
            }
            let output = command.env("GIT_INDEX_FILE", &index).args(args).output()?;
            ensure!(
                output.status.success(),
                "git snapshot in {}: {}",
                repo.display(),
                String::from_utf8_lossy(&output.stderr)
            );
            Ok(String::from_utf8(output.stdout)?.trim().to_owned())
        };
        // HEAD supplies the tracked-file set, but the worktree supplies bytes.
        // The real index is never modified, including its staged/unstaged split.
        let current_head =
            command(&repo).args(["rev-parse", "--verify", "--quiet", "HEAD"]).output()?;
        if current_head.status.success() {
            run(&["read-tree".into(), "HEAD".into()])?;
        } else {
            run(&["read-tree".into(), "--empty".into()])?;
        }
        let mut args = vec!["add".into(), "-A".into(), "--".into(), ".".into()];
        args.extend(self.exclusions(repository));
        // A repository created after launch has no baseline in this session.
        // Exclude its boundary too instead of manufacturing a one-line gitlink.
        let untracked = text(&repo, &["ls-files", "--others", "--exclude-standard", "-z"])?;
        for path in untracked.split('\0').filter(|path| path.ends_with('/')) {
            if repo.join(path).join(".git").exists() {
                args.push(format!(":(exclude,literal){}", path.trim_end_matches('/')));
            }
        }
        run(&args)?;
        run(&["write-tree".into()])
    }

    pub(crate) fn diff(&self, workspace: &Path, terminal: bool) -> Result<Diff> {
        ensure!(
            self.workspace == dunce::canonicalize(workspace)?,
            "session baseline belongs to a different workspace"
        );
        let mut result = Diff {
            diff: String::new(),
            stat: String::new(),
            files: Vec::new(),
        };
        for (index, repository) in self.repositories.iter().enumerate() {
            ensure!(
                !terminal || repository.end.is_some(),
                "terminal session has no captured ending snapshot"
            );
            let repo = repo_path(&self.workspace, &repository.path)?;
            let end = match &repository.end {
                Some(end) => end.clone(),
                None => self.capture(index)?,
            };
            if end == repository.start {
                continue;
            }
            let prefix = if repository.path.as_os_str().is_empty() {
                String::new()
            } else {
                format!("{}/", repository.path.to_string_lossy().replace('\\', "/"))
            };
            let source = format!("--src-prefix=a/{prefix}");
            let destination = format!("--dst-prefix=b/{prefix}");
            let common = [
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--ignore-submodules=all",
                "--find-renames=20%",
            ];
            let exclusions = self.exclusions(repository);
            let run = |extra: &[&str]| -> Result<String> {
                let mut args = common.to_vec();
                args.extend_from_slice(extra);
                args.extend([repository.start.as_str(), end.as_str(), "--", "."]);
                args.extend(exclusions.iter().map(String::as_str));
                text(&repo, &args)
            };
            result.diff.push_str(&run(&["--binary", &source, &destination])?);
            if !prefix.is_empty() {
                result.stat.push_str(&format!("{prefix}\n"));
            }
            result.stat.push_str(&run(&["--stat"])?);
            // NUL-delimited names preserve whitespace and avoid Git's quoted
            // path format. Join statuses and counts by the unquoted destination.
            let numstat = run(&["--numstat", "-z"])?;
            let mut counts_by_path = std::collections::HashMap::new();
            let mut records = numstat.split('\0').filter(|part| !part.is_empty());
            while let Some(record) = records.next() {
                let mut fields = record.splitn(3, '\t');
                let added = fields.next().context("missing additions")?;
                let removed = fields.next().context("missing deletions")?;
                let path = fields.next().context("missing numstat path")?;
                let path = if path.is_empty() {
                    records.next().context("missing old numstat path")?;
                    records.next().context("missing new numstat path")?
                } else {
                    path
                };
                counts_by_path.insert(path, (added, removed));
            }
            let names = run(&["--name-status", "-z"])?;
            let mut names = names.split('\0').filter(|part| !part.is_empty());
            while let Some(code) = names.next() {
                let first = names.next().context("missing changed path")?;
                let (path, old_path) = if code.starts_with('R') {
                    (
                        names.next().context("missing rename destination")?,
                        Some(format!("{prefix}{first}")),
                    )
                } else {
                    (first, None)
                };
                let status = match code.as_bytes()[0] {
                    b'A' => "added",
                    b'D' => "deleted",
                    b'R' => "renamed",
                    b'T' => "typeChanged",
                    _ => "modified",
                };
                let (added, removed) =
                    counts_by_path.get(path).copied().context("changed path has no numstat")?;
                result.files.push(SnapshotDiffFileStat {
                    path: format!("{prefix}{path}"),
                    old_path,
                    status: status.into(),
                    lines_added: if added == "-" { 0 } else { added.parse()? },
                    lines_removed: if removed == "-" { 0 } else { removed.parse()? },
                    binary: added == "-" || removed == "-",
                });
            }
        }
        result.files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(result)
    }

    /// Read the frozen end tree. Git symlink blobs are deliberately refused,
    /// matching the REST fallback's no-follow rule for live files.
    pub(crate) fn terminal_content(&self, path: &str) -> Result<Option<Vec<u8>>> {
        for repository in self.repositories.iter().rev() {
            let Some(end) = repository.end.as_ref() else {
                continue;
            };
            let Ok(relative) = Path::new(path).strip_prefix(&repository.path) else {
                continue;
            };
            ensure!(
                relative.components().all(|c| matches!(c, Component::Normal(_))),
                "invalid file path"
            );
            let repo = repo_path(&self.workspace, &repository.path)?;
            let relative = relative.to_str().context("file path is not UTF-8")?;
            let entry = text(&repo, &["ls-tree", end, "--", relative])?;
            if !entry.starts_with("100644 ") && !entry.starts_with("100755 ") {
                return Ok(None);
            }
            return Ok(Some(git(&repo, &["show", &format!("{end}:{relative}")])?));
        }
        Ok(None)
    }
}

/// Run Git work on the blocking pool; launch and terminal publication await the
/// capture so neither can race ahead of its inspection boundary.
pub async fn record_start(workspace: &Path, session_id: &str) -> Result<()> {
    let workspace = workspace.to_path_buf();
    let session_id = session_id.to_owned();
    tokio::task::spawn_blocking(move || start(&workspace, &session_id)).await?
}

/// Freeze the fallback before publishing a terminal session status.
pub async fn record_end(workspace: &Path, session_id: &str) -> Result<()> {
    let workspace = workspace.to_path_buf();
    let session_id = session_id.to_owned();
    tokio::task::spawn_blocking(move || finish(&workspace, &session_id)).await?
}

pub(crate) async fn record_session(session: &ah_rest_api_contract::Session) {
    if session.base_snapshot.is_some()
        || session.workspace.host.is_some()
        || matches!(
            session.workspace.snapshot_provider.as_str(),
            "vm" | "remote-vm" | "devcontainer" | "remote-devcontainer"
        )
    {
        return;
    }
    let workspace = Path::new(&session.workspace.mount_path);
    if !workspace.is_absolute() {
        return;
    }
    let result = if session.status.is_terminal() {
        record_end(workspace, &session.id).await
    } else {
        record_start(workspace, &session.id).await
    };
    if let Err(error) = result {
        tracing::warn!(session_id = %session.id, "could not capture session Git inspection: {error:#}");
    }
}

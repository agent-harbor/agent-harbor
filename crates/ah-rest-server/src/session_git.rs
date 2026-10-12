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

const DIRECTORY: &str = "session-git";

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
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    finalized: bool,
}

#[derive(Clone)]
pub(crate) struct Diff {
    pub diff: String,
    pub stat: String,
    pub files: Vec<SnapshotDiffFileStat>,
}

fn key(session_id: &str) -> String {
    format!("{:x}", Sha256::digest(session_id.as_bytes()))
}

fn manifest_path(_workspace: &Path, session_id: &str) -> Result<PathBuf> {
    Ok(ah_core::user_home::ah_base_config_dir()
        .context("Agent Harbor state directory unavailable")?
        .join(DIRECTORY)
        .join(format!("{}.json", key(session_id))))
}

/// Remove inspection state when its session record is deleted.
pub(crate) fn remove(session_id: &str) -> Result<()> {
    let path = manifest_path(Path::new(""), session_id)?;
    for path in [path.clone(), path.with_extension("lock")] {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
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
    // Never let Git walk up to a parent repository after this member loses
    // its metadata; that would capture the wrong worktree and overwrite refs.
    ensure!(
        path.join(".git").exists(),
        "session repository metadata disappeared"
    );
    Ok(path)
}

fn discover(workspace: &Path) -> Vec<PathBuf> {
    // The supplied mount is the session's own branch. Do not walk upward
    // from it and accidentally select a host workspace outside that branch.
    let mut paths = ah_core::workspace::enumerate_repos(workspace);
    if workspace.join(".git").exists() {
        paths.push(workspace.to_path_buf());
    }
    paths.retain(|p| p.join(".git").exists());
    paths = paths
        .into_iter()
        .filter_map(|p| dunce::canonicalize(p).ok())
        .filter(|p| p.starts_with(workspace))
        .collect();
    paths.sort();
    paths.dedup();
    // Follow repository boundaries within the workspace set, including
    // submodules and untracked nested checkouts. Git enumerates these without
    // walking ignored build outputs, and none becomes an added gitlink.
    let mut cursor = 0;
    while cursor < paths.len() {
        let repo = paths[cursor].clone();
        let untracked =
            text(&repo, &["ls-files", "--others", "--exclude-standard", "-z"]).unwrap_or_default();
        let staged = text(&repo, &["ls-files", "--stage", "-z"]).unwrap_or_default();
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
            let Ok(path) = dunce::canonicalize(path) else {
                continue;
            };
            if path.starts_with(workspace) && !paths.contains(&path) {
                paths.push(path);
            }
        }
        cursor += 1;
    }
    paths.sort();
    paths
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
    let paths = discover(&workspace);
    let _lock = lock_manifest(&workspace, session_id)?;
    if load(&workspace, session_id)?.is_some_and(|saved| saved.workspace == workspace) {
        return Ok(());
    }
    let mut inspection = Inspection {
        workspace: workspace.clone(),
        repositories: Vec::new(),
        session_id: session_id.to_owned(),
        finalized: false,
    };
    for path in paths {
        let relative = path.strip_prefix(&workspace)?.to_path_buf();
        if repo_path(&workspace, &relative).is_err() {
            continue;
        }
        let head = match command(&path).args(["rev-parse", "--verify", "--quiet", "HEAD"]).output()
        {
            Ok(head) => head,
            Err(error) => {
                tracing::warn!(%error, "unavailable repository at launch");
                continue;
            }
        };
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
    let mut valid = Vec::new();
    for index in 0..inspection.repositories.len() {
        match inspection.capture(index) {
            Ok(tree) => {
                let mut repository = inspection.repositories[index].clone();
                repository.start = tree;
                let repo = workspace.join(&repository.path);
                if let Err(error) = git(
                    &repo,
                    &[
                        "update-ref",
                        &format!("refs/ah/session-git/{}/start", key(session_id)),
                        &repository.start,
                    ],
                ) {
                    tracing::warn!(%error, "could not retain repository baseline");
                    continue;
                }
                valid.push(repository);
            }
            Err(error) => {
                tracing::warn!(%error, "skipping unavailable session repository baseline")
            }
        }
    }
    inspection.repositories = valid;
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
    if inspection.finalized {
        return Ok(());
    }
    inspection.refresh(true)?;
    inspection.finalized = true;
    inspection.save(session_id)
}

pub(crate) fn load(workspace: &Path, session_id: &str) -> Result<Option<Inspection>> {
    match fs::read(manifest_path(workspace, session_id)?) {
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
    let path = manifest_path(workspace, session_id)?.with_extension("lock");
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
    fn refresh(&mut self, retain: bool) -> Result<()> {
        for path in discover(&self.workspace) {
            let relative = path.strip_prefix(&self.workspace)?.to_path_buf();
            if !self.repositories.iter().any(|r| r.path == relative) {
                let Ok(empty) = text(&path, &["mktree"]) else {
                    continue;
                };
                self.repositories.push(Repository {
                    path: relative,
                    head: None,
                    start: empty.trim().to_owned(),
                    end: None,
                });
            }
        }
        for index in 0..self.repositories.len() {
            if self.repositories[index].end.is_some() {
                continue;
            }
            let tree = self.capture(index).and_then(|tree| {
                if retain {
                    let repo = repo_path(&self.workspace, &self.repositories[index].path)?;
                    // Newly discovered repositories start at the empty tree;
                    // retain that endpoint too so Git GC cannot erase the diff.
                    git(
                        &repo,
                        &[
                            "update-ref",
                            &format!("refs/ah/session-git/{}/start", key(&self.session_id)),
                            &self.repositories[index].start,
                        ],
                    )?;
                    git(
                        &repo,
                        &[
                            "update-ref",
                            &format!("refs/ah/session-git/{}/end", key(&self.session_id)),
                            &tree,
                        ],
                    )?;
                }
                Ok(tree)
            });
            self.repositories[index].end = Some(match tree {
                Ok(tree) => tree,
                Err(error) => {
                    tracing::warn!(%error, path = ?self.repositories[index].path, "session repository unavailable; preserving other repository diffs");
                    self.repositories[index].start.clone()
                }
            });
        }
        Ok(())
    }

    fn save(&self, session_id: &str) -> Result<()> {
        let path = manifest_path(&self.workspace, session_id)?;
        let parent = path.parent().context("manifest parent")?;
        fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(file.as_file_mut(), self)?;
        file.persist(path)?;
        Ok(())
    }

    fn exclusions(&self, repository: &Repository) -> Vec<String> {
        let mut exclusions = Vec::new();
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
        // Copy the real index to retain Git's stat cache without changing staging.
        let real_index = text(
            &repo,
            &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        )?;
        let seeded = Path::new(real_index.trim()).is_file();
        if seeded {
            fs::copy(real_index.trim(), &index)?;
            // Preserve the racy-clean boundary: a newer index timestamp could
            // make same-timestamp worktree edits look safely cached to Git.
            let modified = fs::metadata(real_index.trim())?.modified()?;
            fs::OpenOptions::new()
                .write(true)
                .open(&index)?
                .set_times(fs::FileTimes::new().set_modified(modified))?;
        }
        let run = |args: &[String]| -> Result<String> {
            let mut command = command(&repo);
            let output = command.env("GIT_INDEX_FILE", &index).args(args).output()?;
            ensure!(
                output.status.success(),
                "git snapshot in {}: {}",
                repo.display(),
                String::from_utf8_lossy(&output.stderr)
            );
            Ok(String::from_utf8(output.stdout)?.trim().to_owned())
        };
        // The index (or HEAD for an index-less checkout) supplies tracked paths.
        // The real index is never modified, including its staged/unstaged split.
        let current_head =
            command(&repo).args(["rev-parse", "--verify", "--quiet", "HEAD"]).output()?;
        if seeded {
            // The copied index already supplies the tracked set and cached stats.
        } else if current_head.status.success() {
            run(&["read-tree".into(), "HEAD".into()])?;
        } else {
            run(&["read-tree".into(), "--empty".into()])?;
        }
        let mut args = vec!["add".into(), "-A".into(), "--".into(), ".".into()];
        args.extend(self.exclusions(repository));
        // Exclude boundaries discovered after the repository list was read too,
        // so concurrent checkout creation never stages a synthetic gitlink.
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
        if !terminal {
            // Serialize and throttle live captures, including concurrent HTTP requests.
            // Terminal settlement always captures freshly and bypasses this cache.
            type Cache = std::collections::HashMap<(PathBuf, String), (std::time::Instant, Diff)>;
            static CACHE: std::sync::OnceLock<std::sync::Mutex<Cache>> = std::sync::OnceLock::new();
            let mut cache = CACHE
                .get_or_init(Default::default)
                .lock()
                .map_err(|_| anyhow::anyhow!("capture cache poisoned"))?;
            cache.retain(|_, (time, _)| time.elapsed() < std::time::Duration::from_secs(2));
            if let Some((_, diff)) = cache.get(&(self.workspace.clone(), self.session_id.clone())) {
                return Ok(diff.clone());
            }
            let mut inspection = self.clone();
            inspection.refresh(false)?;
            let diff = inspection.diff(workspace, true)?;
            cache.insert(
                (self.workspace.clone(), self.session_id.clone()),
                (std::time::Instant::now(), diff.clone()),
            );
            return Ok(diff);
        }
        let mut result = Diff {
            diff: String::new(),
            stat: String::new(),
            files: Vec::new(),
        };
        for (index, repository) in self.repositories.iter().enumerate() {
            let per_repo = (|| -> Result<Diff> {
                let mut result = Diff {
                    diff: String::new(),
                    stat: String::new(),
                    files: Vec::new(),
                };
                ensure!(
                    !terminal || repository.end.is_some(),
                    "terminal session has no captured ending snapshot"
                );
                let end = match &repository.end {
                    Some(end) => end.clone(),
                    None => self.capture(index)?,
                };
                if end == repository.start {
                    return Ok(result);
                }
                let Ok(repo) = repo_path(&self.workspace, &repository.path) else {
                    return Ok(result);
                };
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
                Ok(result)
            })();
            match per_repo {
                Ok(diff) => {
                    result.diff.push_str(&diff.diff);
                    result.stat.push_str(&diff.stat);
                    result.files.extend(diff.files);
                }
                Err(error) => {
                    tracing::warn!(%error, path = ?repository.path, "skipping unavailable repository diff")
                }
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
            let Ok(repo) = repo_path(&self.workspace, &repository.path) else {
                return Ok(None);
            };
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

#[cfg(test)]
mod tests {
    // Real Git and filesystem boundaries; no agent or Git adapter is mocked.
    use super::*;
    use std::io::Write;

    struct Fixture {
        directory: tempfile::TempDir,
        session: String,
        log: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                directory: tempfile::tempdir().unwrap(),
                session: uuid::Uuid::new_v4().to_string(),
                log: tempfile::NamedTempFile::new().unwrap().keep().unwrap().1,
            }
        }
        fn repo(&self, name: &str) -> PathBuf {
            let path = self.directory.path().join(name);
            fs::create_dir_all(&path).unwrap();
            let initialized = command(&path)
                .env_remove("GIT_WORK_TREE")
                .args(["init", "-q"])
                .output()
                .unwrap();
            fs::write(&self.log, format!("git init: {initialized:?}\n")).unwrap();
            assert!(initialized.status.success(), "{}", self.log.display());
            git(&path, &["config", "user.email", "test@example.org"]).unwrap();
            git(&path, &["config", "user.name", "Test"]).unwrap();
            fs::write(path.join("file"), "baseline\n").unwrap();
            git(&path, &["add", "."]).unwrap();
            git(&path, &["commit", "-qm", "baseline"]).unwrap();
            path
        }
        fn start(&self) {
            start(self.directory.path(), &self.session).unwrap();
        }
        fn diff(&self, terminal: bool) -> Diff {
            let inspection = load(self.directory.path(), &self.session).unwrap().unwrap();
            let diff = inspection.diff(self.directory.path(), terminal).unwrap();
            fs::write(&self.log, &diff.diff).unwrap();
            diff
        }
        fn finish(&self) {
            finish(self.directory.path(), &self.session).unwrap();
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = remove(&self.session);
            if std::thread::panicking() {
                let size = fs::metadata(&self.log).map(|metadata| metadata.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.log.display()
                );
            }
        }
    }

    #[test]
    fn session_git_removed_member_preserves_other_diffs() {
        let f = Fixture::new();
        let removed = f.repo("removed");
        let kept = f.repo("kept");
        f.start();
        fs::remove_dir_all(removed).unwrap();
        fs::write(kept.join("file"), "changed\n").unwrap();
        assert!(f.diff(false).files.iter().any(|file| file.path == "kept/file"));
        f.finish();
        assert!(f.diff(true).files.iter().any(|file| file.path == "kept/file"));
        // Replaying settlement must not capture repositories from a later session.
        f.repo("later");
        f.finish();
        assert!(!f.diff(true).files.iter().any(|file| file.path.starts_with("later/")));
    }

    #[test]
    fn session_git_missing_member_metadata_does_not_capture_parent() {
        let f = Fixture::new();
        let root = f.repo("");
        let member = f.repo("member");
        f.start();
        fs::remove_dir_all(member.join(".git")).unwrap();
        fs::write(root.join("file"), "root change\n").unwrap();
        fs::write(member.join("file"), "former member change\n").unwrap();
        f.finish();
        let diff = f.diff(true);
        assert_eq!(diff.files.len(), 1);
        assert_eq!(diff.files[0].path, "file");
    }

    #[cfg(unix)]
    #[test]
    fn session_git_bad_member_does_not_block_start() {
        let f = Fixture::new();
        let kept = f.repo("kept");
        let outside = Fixture::new();
        let external = outside.repo("external");
        std::os::unix::fs::symlink(external, f.directory.path().join("escape")).unwrap();
        f.start();
        fs::write(kept.join("file"), "changed\n").unwrap();
        f.finish();
        assert_eq!(f.diff(true).files[0].path, "kept/file");
    }

    #[test]
    fn session_git_new_nested_repository_is_all_added() {
        let f = Fixture::new();
        f.repo("parent");
        f.start();
        f.repo("parent/new");
        assert!(
            f.diff(false)
                .files
                .iter()
                .any(|file| file.path == "parent/new/file" && file.status == "added")
        );
        f.finish();
        assert!(
            f.diff(true)
                .files
                .iter()
                .any(|file| file.path == "parent/new/file" && file.status == "added")
        );
    }

    #[test]
    fn session_git_overlapping_in_place_sessions_share_attribution() {
        let f = Fixture::new();
        let repo = f.repo("repo");
        f.start();
        fs::write(repo.join("before_second"), "first session in flight\n").unwrap();
        let second = uuid::Uuid::new_v4().to_string();
        start(f.directory.path(), &second).unwrap();
        fs::write(repo.join("overlap"), "shared interval\n").unwrap();
        f.finish();
        finish(f.directory.path(), &second).unwrap();
        let other = load(f.directory.path(), &second)
            .unwrap()
            .unwrap()
            .diff(f.directory.path(), true)
            .unwrap();
        assert!(f.diff(true).files.iter().any(|file| file.path == "repo/overlap"));
        assert!(other.files.iter().any(|file| file.path == "repo/overlap"));
        assert!(!other.files.iter().any(|file| file.path == "repo/before_second"));
        remove(&second).unwrap();
    }

    #[test]
    fn session_git_live_cache_and_state_cleanup() {
        let f = Fixture::new();
        let repo = f.repo("repo");
        f.start();
        assert!(!f.directory.path().join(".ah/session-git").exists());
        assert!(f.diff(false).files.is_empty());
        fs::write(repo.join("file"), "changed\n").unwrap();
        assert!(
            f.diff(false).files.is_empty(),
            "live GET must reuse recent capture"
        );
        f.finish();
        assert_eq!(
            f.diff(true).files.len(),
            1,
            "terminal capture bypasses cache"
        );
        let manifest = manifest_path(f.directory.path(), &f.session).unwrap();
        remove(&f.session).unwrap();
        assert!(!manifest.exists());
        assert!(!manifest.with_extension("lock").exists());
    }

    #[test]
    fn session_git_respects_clean_filters_and_preserves_index() {
        let f = Fixture::new();
        let repo = f.repo("repo");
        // A deterministic real Git clean filter exercises the same capture
        // boundary as LFS, without requiring an LFS server or network access.
        git(
            &repo,
            &["config", "filter.pointer.clean", "printf 'pointer\\n'"],
        )
        .unwrap();
        git(&repo, &["config", "filter.pointer.required", "true"]).unwrap();
        fs::write(repo.join(".gitattributes"), "*.large filter=pointer\n").unwrap();
        f.start();
        fs::write(repo.join("asset.large"), "full asset bytes\n").unwrap();
        let index = fs::read(repo.join(".git/index")).unwrap();
        f.finish();
        assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index);
        let inspection = load(f.directory.path(), &f.session).unwrap().unwrap();
        assert_eq!(
            inspection.terminal_content("repo/asset.large").unwrap().unwrap(),
            b"pointer\n"
        );
    }
}

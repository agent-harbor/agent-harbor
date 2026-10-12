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

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Repository {
    path: PathBuf,
    /// HEAD at launch is retained even when a dirty launch needs a different tree.
    head: Option<String>,
    start: String,
    end: Option<String>,
    #[serde(default)]
    capture_error: Option<String>,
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

/// Public-safe inspection failures. Git stderr and host paths stay in logs.
#[derive(Debug, thiserror::Error)]
pub(crate) enum IncompleteInspection {
    #[error("terminal session has no captured ending snapshot (manifest not finalized)")]
    Unfinalized,
    #[error("terminal session has no captured ending snapshot for {0}")]
    MissingEnd(PathBuf),
    #[error("repository {0}: capture failed at end")]
    CaptureFailed(PathBuf),
    #[error("repository {0}: inspection incomplete")]
    Unavailable(PathBuf),
}

type LiveCapture = std::sync::Mutex<Option<(std::time::Instant, Diff)>>;

fn live_capture(workspace: &Path, session_id: &str) -> Result<std::sync::Arc<LiveCapture>> {
    type Cache = std::collections::HashMap<(PathBuf, String), std::sync::Arc<LiveCapture>>;
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Cache>> = std::sync::OnceLock::new();
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| anyhow::anyhow!("capture cache poisoned"))?;
    // In-flight callers retain their slot even before they acquire its lock.
    // Never wait on a session lock while holding the process-wide map lock.
    cache.retain(|_, entry| {
        std::sync::Arc::strong_count(entry) > 1
            || entry.try_lock().map_or(true, |cached| {
                cached
                    .as_ref()
                    .is_some_and(|(time, _)| time.elapsed() < std::time::Duration::from_secs(2))
            })
    });
    Ok(cache
        .entry((workspace.to_path_buf(), session_id.to_owned()))
        .or_default()
        .clone())
}

// https://github.com/git-lfs/git-lfs/blob/main/docs/spec.md
fn valid_lfs_pointer(bytes: &[u8]) -> bool {
    // LFS passes empty files through and preserves unknown extension keys.
    if bytes.is_empty() {
        return true;
    }
    if bytes.len() >= 1024 || !bytes.ends_with(b"\n") {
        return false;
    }
    let Ok(pointer) = std::str::from_utf8(bytes) else {
        return false;
    };
    let mut lines = pointer.split_terminator('\n');
    if !matches!(
        lines.next(),
        Some(
            "version https://git-lfs.github.com/spec/v1"
                | "version https://hawser.github.com/spec/v1"
        )
    ) {
        return false;
    }
    let mut previous = "";
    let mut oid = false;
    let mut size = false;
    for line in lines {
        let Some((key, value)) = line.split_once(' ') else {
            return false;
        };
        if key <= previous
            || value.is_empty()
            || value.contains('\r')
            || !key
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        {
            return false;
        }
        previous = key;
        match key {
            "oid" => {
                oid = value.strip_prefix("sha256:").is_some_and(|hash| {
                    hash.len() == 64
                        && hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                })
            }
            "size" => size = value.parse::<u64>().is_ok_and(|n| n.to_string() == value),
            "version" => return false,
            _ => {}
        }
    }
    oid && size
}

fn manifest_path(workspace: &Path, session_id: &str) -> Result<PathBuf> {
    Ok(ah_local_db::session_git_state::manifest_path(
        workspace, session_id,
    ))
}

/// Remove inspection state and retained trees for a deleted session.
pub(crate) fn remove(workspace: &Path, session_id: &str) -> Result<()> {
    ah_local_db::session_git_state::remove(workspace, session_id)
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
    command.env("GIT_WORK_TREE", repo).env("GIT_NO_LAZY_FETCH", "1");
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
            capture_error: None,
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
                        &format!(
                            "refs/ah/session-git/{}/start",
                            ah_local_db::session_git_state::ref_key(&workspace, session_id)
                        ),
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
                    capture_error: None,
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
                            &format!(
                                "refs/ah/session-git/{}/start",
                                ah_local_db::session_git_state::ref_key(
                                    &self.workspace,
                                    &self.session_id
                                )
                            ),
                            &self.repositories[index].start,
                        ],
                    )?;
                    git(
                        &repo,
                        &[
                            "update-ref",
                            &format!(
                                "refs/ah/session-git/{}/end",
                                ah_local_db::session_git_state::ref_key(
                                    &self.workspace,
                                    &self.session_id
                                )
                            ),
                            &tree,
                        ],
                    )?;
                }
                Ok(tree)
            });
            match tree {
                Ok(tree) => {
                    self.repositories[index].end = Some(tree);
                    self.repositories[index].capture_error = None;
                }
                Err(error) => {
                    self.repositories[index].capture_error = Some(format!("{error:#}"));
                }
            }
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
        use std::io::{Read, Seek, Write};
        use std::process::Stdio;

        let repository = &self.repositories[index];
        let repo = repo_path(&self.workspace, &repository.path)?;
        let temporary = tempfile::tempdir()?;
        let index = temporary.path().join("index");
        let run = |args: &[&str], input: &[u8]| -> Result<String> {
            let mut child = command(&repo)
                .env("GIT_INDEX_FILE", &index)
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?;
            child.stdin.take().context("Git stdin")?.write_all(input)?;
            let output = child.wait_with_output()?;
            ensure!(
                output.status.success(),
                "git snapshot in {}: {}",
                repo.display(),
                String::from_utf8_lossy(&output.stderr)
            );
            Ok(String::from_utf8(output.stdout)?.trim().to_owned())
        };
        // Read the tracked set through Git so split indexes resolve relative to
        // their real directory. Rebuilding from empty discards assume-unchanged,
        // skip-worktree and stat-cache flags without touching the user's index.
        let mut args = vec![
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
            ".",
        ];
        let exclusions = self.exclusions(repository);
        args.extend(exclusions.iter().map(String::as_str));
        let mut paths = text(&repo, &args)?
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        // An index-less checkout still has tracked paths in HEAD.
        let real_index = text(
            &repo,
            &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        )?;
        if !Path::new(real_index.trim()).exists() {
            if let Ok(tracked) = text(&repo, &["ls-tree", "-r", "--name-only", "-z", "HEAD"]) {
                paths.extend(tracked.split('\0').filter(|p| !p.is_empty()).map(str::to_owned));
            }
        }
        // core.filemode=false (notably Windows) means the index, rather than
        // filesystem permission bits, is authoritative for executable modes.
        let index_modes = if Path::new(real_index.trim()).exists() {
            text(&repo, &["ls-files", "--stage", "-z"])?
        } else {
            text(&repo, &["ls-tree", "-r", "-z", "HEAD"]).unwrap_or_default()
        };
        let index_modes = index_modes
            .split('\0')
            .filter_map(|entry| {
                let (metadata, path) = entry.split_once('\t')?;
                Some((path, metadata.split_once(' ')?.0))
            })
            .collect::<std::collections::HashMap<_, _>>();
        let trust_file_mode = text(&repo, &["config", "--bool", "core.filemode"])
            .map_or(true, |value| value.trim() != "false");
        paths.sort();
        paths.dedup();
        run(&["read-tree", "--empty"], &[])?;
        let mut entries = Vec::new();
        for path in paths {
            let relative = repository.path.join(&path);
            if relative.ancestors().any(|ancestor| {
                ancestor.file_name().is_some_and(|name| name == "session-git")
                    && ancestor.parent().and_then(Path::file_name).is_some_and(|name| name == ".ah")
            }) || self.repositories.iter().any(|child| {
                child.path != repository.path
                    && child.path.starts_with(&repository.path)
                    && relative.starts_with(&child.path)
            }) {
                continue;
            }
            let full = repo.join(&path);
            let metadata = match fs::symlink_metadata(&full) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            if metadata.is_dir() {
                continue;
            }
            let (mode, oid) = if metadata.file_type().is_symlink() {
                let target = fs::read_link(&full)?;
                (
                    "120000",
                    run(
                        &["hash-object", "-w", "--no-filters", "--stdin"],
                        target.as_os_str().as_encoded_bytes(),
                    )?,
                )
            } else {
                ensure!(
                    metadata.is_file(),
                    "unsupported snapshot file {}",
                    full.display()
                );
                ensure!(
                    dunce::canonicalize(&full)?.starts_with(&repo),
                    "snapshot file escaped repository"
                );
                let mut options = fs::OpenOptions::new();
                options.read(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.custom_flags(libc::O_NOFOLLOW);
                }
                let mut file = options.open(&full)?;
                // check-attr only parses attributes; it never runs a filter.
                let attrs = git(&repo, &["check-attr", "-z", "filter", "--", &path])?;
                let lfs = attrs.split(|b| *b == 0).nth(2) == Some(b"lfs".as_slice());
                let oid = if lfs {
                    let mut prefix = Vec::new();
                    Read::by_ref(&mut file).take(1025).read_to_end(&mut prefix)?;
                    if valid_lfs_pointer(&prefix) {
                        run(&["hash-object", "-w", "--no-filters", "--stdin"], &prefix)?
                    } else {
                        file.rewind()?;
                        let mut digest = Sha256::new();
                        let mut size = 0u64;
                        let mut buffer = [0; 65536];
                        loop {
                            let count = file.read(&mut buffer)?;
                            if count == 0 {
                                break;
                            }
                            digest.update(&buffer[..count]);
                            size += count as u64;
                        }
                        let pointer = format!(
                            "version https://git-lfs.github.com/spec/v1\noid sha256:{:x}\nsize {size}\n",
                            digest.finalize()
                        );
                        run(
                            &["hash-object", "-w", "--no-filters", "--stdin"],
                            pointer.as_bytes(),
                        )?
                    }
                } else {
                    // No path is passed to hash-object and --no-filters is
                    // explicit: neither clean nor process commands can execute.
                    let child = command(&repo)
                        .args(["hash-object", "-w", "--no-filters", "--stdin"])
                        .stdin(Stdio::from(file))
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped())
                        .spawn()?;
                    let output = child.wait_with_output()?;
                    ensure!(
                        output.status.success(),
                        "hash worktree bytes: {}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                    String::from_utf8(output.stdout)?.trim().to_owned()
                };
                #[cfg(unix)]
                let executable = {
                    use std::os::unix::fs::PermissionsExt;
                    metadata.permissions().mode() & 0o111 != 0
                };
                #[cfg(not(unix))]
                let executable = false;
                let mode = if trust_file_mode {
                    if executable { "100755" } else { "100644" }
                } else {
                    index_modes.get(path.as_str()).copied().unwrap_or("100644")
                };
                (mode, oid)
            };
            entries.extend_from_slice(format!("{mode} {oid}\t{path}\0").as_bytes());
        }
        run(&["update-index", "-z", "--index-info"], &entries)?;
        run(&["write-tree"], &[])
    }

    pub(crate) fn diff(&self, workspace: &Path, terminal: bool) -> Result<Diff> {
        ensure!(
            self.workspace == dunce::canonicalize(workspace)?,
            "session baseline belongs to a different workspace"
        );
        if !terminal {
            // Only the short lookup holds the process-wide map lock. Git work
            // and cache refresh serialize solely with this session's requests.
            let entry = live_capture(&self.workspace, &self.session_id)?;
            let mut cached =
                entry.lock().map_err(|_| anyhow::anyhow!("session capture cache poisoned"))?;
            if let Some((time, diff)) = cached.as_ref() {
                if time.elapsed() < std::time::Duration::from_secs(2) {
                    return Ok(diff.clone());
                }
            }
            let mut inspection = self.clone();
            inspection.refresh(false)?;
            inspection.finalized = true;
            let diff = inspection.diff(workspace, true)?;
            *cached = Some((std::time::Instant::now(), diff.clone()));
            return Ok(diff);
        }
        if !self.finalized {
            return Err(IncompleteInspection::Unfinalized.into());
        }
        for repository in &self.repositories {
            if let Some(error) = &repository.capture_error {
                tracing::warn!(%error, path = ?repository.path, "session repository capture failed");
                return Err(IncompleteInspection::CaptureFailed(repository.path.clone()).into());
            }
            if repository.end.is_none() {
                return Err(IncompleteInspection::MissingEnd(repository.path.clone()).into());
            }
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
                let end = match &repository.end {
                    Some(end) => end.clone(),
                    None => self.capture(index)?,
                };
                if end == repository.start {
                    return Ok(result);
                }
                let repo = repo_path(&self.workspace, &repository.path)?;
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
                    tracing::warn!(%error, path = ?repository.path, "session repository diff unavailable");
                    return Err(IncompleteInspection::Unavailable(repository.path.clone()).into());
                }
            }
        }
        result.files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(result)
    }

    /// Read the frozen end tree. Git symlink blobs are deliberately refused,
    /// matching the REST fallback's no-follow rule for live files.
    pub(crate) fn terminal_content(&self, path: &str) -> Result<Option<Vec<u8>>> {
        ensure!(
            self.finalized,
            "terminal session has no captured ending snapshot"
        );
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
            let _ = remove(self.directory.path(), &self.session);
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
    fn session_git_removed_member_reports_failure_and_preserves_other_captures() {
        let f = Fixture::new();
        let removed = f.repo("removed");
        let kept = f.repo("kept");
        f.start();
        fs::remove_dir_all(removed).unwrap();
        fs::write(kept.join("file"), "changed\n").unwrap();
        let live = load(f.directory.path(), &f.session).unwrap().unwrap();
        assert!(
            live.diff(f.directory.path(), false)
                .err()
                .unwrap()
                .to_string()
                .contains("removed: capture failed at end")
        );
        f.finish();
        let saved = load(f.directory.path(), &f.session).unwrap().unwrap();
        assert!(
            saved
                .diff(f.directory.path(), true)
                .err()
                .unwrap()
                .to_string()
                .contains("removed: capture failed at end")
        );
        assert_eq!(
            saved.terminal_content("kept/file").unwrap().unwrap(),
            b"changed\n"
        );
        // Replaying settlement must not capture repositories from a later session.
        f.repo("later");
        f.finish();
        let saved = load(f.directory.path(), &f.session).unwrap().unwrap();
        assert!(!saved.repositories.iter().any(|repo| repo.path.starts_with("later")));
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
        let saved = load(f.directory.path(), &f.session).unwrap().unwrap();
        assert!(
            saved
                .diff(f.directory.path(), true)
                .err()
                .unwrap()
                .to_string()
                .contains("member: capture failed at end")
        );
        assert_eq!(
            saved.terminal_content("file").unwrap().unwrap(),
            b"root change\n"
        );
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
        remove(f.directory.path(), &second).unwrap();
    }

    #[test]
    fn session_git_live_cache_and_state_cleanup() {
        let f = Fixture::new();
        let repo = f.repo("repo");
        f.start();
        assert!(f.directory.path().join(".ah/session-git").exists());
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
        remove(f.directory.path(), &f.session).unwrap();
        assert!(!manifest.exists());
        assert!(text(&repo, &["for-each-ref", "refs/ah/session-git"]).unwrap().is_empty());
        assert!(
            manifest.with_extension("lock").exists(),
            "keep stable lock inode"
        );
    }

    #[test]
    fn session_git_rejects_repository_filter_execution() {
        let f = Fixture::new();
        let repo = f.repo("repo");
        git(
            &repo,
            &[
                "config",
                "filter.attack.clean",
                "touch filter-executed; cat",
            ],
        )
        .unwrap();
        git(&repo, &["config", "filter.attack.required", "true"]).unwrap();
        fs::write(repo.join(".gitattributes"), "*.large filter=attack\n").unwrap();
        f.start();
        fs::write(repo.join("asset.large"), "full asset bytes\n").unwrap();
        let index = fs::read(repo.join(".git/index")).unwrap();
        f.finish();
        assert!(
            !repo.join("filter-executed").exists(),
            "inspection executed agent-selected code"
        );
        assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index);
        let inspection = load(f.directory.path(), &f.session).unwrap().unwrap();
        assert_eq!(
            inspection.terminal_content("repo/asset.large").unwrap().unwrap(),
            b"full asset bytes\n"
        );
    }

    #[test]
    fn session_git_terminal_requires_finalized_manifest() {
        let f = Fixture::new();
        f.repo("repo");
        f.start();
        let inspection = load(f.directory.path(), &f.session).unwrap().unwrap();
        assert!(
            inspection.diff(f.directory.path(), true).is_err(),
            "unfinished terminal capture must not report no changes"
        );
    }
    #[test]
    fn session_git_lfs_is_native_and_never_stores_full_content() {
        let f = Fixture::new();
        let repo = f.repo("repo");
        git(
            &repo,
            &["config", "filter.lfs.process", "touch lfs-executed; exit 1"],
        )
        .unwrap();
        git(&repo, &["config", "filter.lfs.required", "true"]).unwrap();
        fs::write(repo.join(".gitattributes"), "*.large filter=lfs\n").unwrap();
        f.start();
        let bytes = vec![42u8; 1024 * 1024];
        fs::write(repo.join("asset.large"), &bytes).unwrap();
        let pointer = format!(
            "version https://git-lfs.github.com/spec/v1\noid sha256:{:x}\nsize {}\n",
            Sha256::digest(&bytes),
            bytes.len()
        );
        fs::write(repo.join("existing.large"), &pointer).unwrap();
        let extended = pointer.replace(
            "oid sha256:",
            &format!("ext-0-example sha256:{}\noid sha256:", "a".repeat(64)),
        );
        fs::write(repo.join("extended.large"), &extended).unwrap();
        fs::write(repo.join("empty.large"), "").unwrap();
        f.finish();
        assert!(!repo.join("lfs-executed").exists());
        let inspection = load(f.directory.path(), &f.session).unwrap().unwrap();
        for path in ["repo/asset.large", "repo/existing.large"] {
            assert_eq!(
                inspection.terminal_content(path).unwrap().unwrap(),
                pointer.as_bytes()
            );
        }
        assert_eq!(
            inspection.terminal_content("repo/extended.large").unwrap().unwrap(),
            extended.as_bytes()
        );
        assert!(inspection.terminal_content("repo/empty.large").unwrap().unwrap().is_empty());
        let full_oid = text(&repo, &["hash-object", "--no-filters", "asset.large"]).unwrap();
        assert!(
            !command(&repo)
                .args(["cat-file", "-e", full_oid.trim()])
                .output()
                .unwrap()
                .status
                .success(),
            "full LFS bytes entered object DB"
        );
    }

    #[test]
    fn session_git_index_flags_and_split_index_cannot_hide_edits() {
        for flag in ["--assume-unchanged", "--skip-worktree"] {
            let f = Fixture::new();
            let repo = f.repo("repo");
            git(&repo, &["update-index", "--split-index"]).unwrap();
            git(&repo, &["update-index", flag, "file"]).unwrap();
            let index = fs::read(repo.join(".git/index")).unwrap();
            f.start();
            fs::write(repo.join("file"), "hidden change\n").unwrap();
            f.finish();
            assert!(f.diff(true).diff.contains("+hidden change"));
            assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index);
        }
    }

    #[test]
    fn session_git_workspace_scopes_reused_session_ids() {
        let first = Fixture::new();
        let mut second = Fixture::new();
        second.session = first.session.clone();
        let repo = first.repo("repo");
        second.repo("repo");
        first.start();
        second.start();
        fs::write(repo.join("file"), "first workspace\n").unwrap();
        first.finish();
        second.finish();
        assert!(first.diff(true).diff.contains("+first workspace"));
        assert!(second.diff(true).files.is_empty());
    }

    #[test]
    fn session_git_cross_home_processes_share_manifest() {
        if let Ok(action) = std::env::var("AH_SESSION_GIT_TEST_ACTION") {
            let workspace =
                PathBuf::from(std::env::var_os("AH_SESSION_GIT_TEST_WORKSPACE").unwrap());
            let session = std::env::var("AH_SESSION_GIT_TEST_SESSION").unwrap();
            match action.as_str() {
                "start" => start(&workspace, &session).unwrap(),
                "finish" => finish(&workspace, &session).unwrap(),
                _ => panic!("unknown helper action"),
            }
            return;
        }
        let f = Fixture::new();
        let repo = f.repo("repo");
        for action in ["start", "finish"] {
            let home = tempfile::tempdir().unwrap();
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "session_git::tests::session_git_cross_home_processes_share_manifest",
                    "--nocapture",
                ])
                .env("AH_HOME", home.path())
                .env("AH_SESSION_GIT_TEST_ACTION", action)
                .env("AH_SESSION_GIT_TEST_WORKSPACE", f.directory.path())
                .env("AH_SESSION_GIT_TEST_SESSION", &f.session)
                .output()
                .unwrap();
            fs::OpenOptions::new()
                .append(true)
                .open(&f.log)
                .unwrap()
                .write_all(&output.stderr)
                .unwrap();
            assert!(output.status.success(), "{}", f.log.display());
            if action == "start" {
                fs::write(repo.join("file"), "different home\n").unwrap();
            }
        }
        assert!(f.diff(true).diff.contains("+different home"));
    }

    #[tokio::test]
    async fn session_git_reaps_orphaned_manifest_and_refs() {
        let f = Fixture::new();
        let repo = f.repo("repo");
        f.start();
        f.finish();
        let path = manifest_path(f.directory.path(), &f.session).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(
                fs::FileTimes::new().set_modified(
                    std::time::SystemTime::now() - std::time::Duration::from_secs(3601),
                ),
            )
            .unwrap();
        let db = ah_local_db::Database::open_in_memory().await.unwrap();
        let tenant = ah_local_db::TenantContext::default();
        ah_local_db::models::test_insert_minimal_session_row(
            db.pool(),
            &f.session,
            tenant.org_id().as_str(),
        )
        .await
        .unwrap();
        ah_local_db::session_git_state::reap(db.pool(), f.directory.path(), &tenant)
            .await
            .unwrap();
        assert!(path.exists(), "a durable session must retain its captures");
        sqlx::query("DELETE FROM sessions WHERE id = ?")
            .bind(&f.session)
            .execute(db.pool())
            .await
            .unwrap();
        fs::write(path.with_extension("owner"), "another-tenant").unwrap();
        ah_local_db::session_git_state::reap(db.pool(), f.directory.path(), &tenant)
            .await
            .unwrap();
        assert!(
            path.exists(),
            "tenant-scoped absence cannot reap another owner's capture"
        );
        fs::remove_file(path.with_extension("owner")).unwrap();
        ah_local_db::session_git_state::register_owner(f.directory.path(), &f.session, &tenant)
            .unwrap();
        ah_local_db::session_git_state::reap(db.pool(), f.directory.path(), &tenant)
            .await
            .unwrap();
        assert!(!path.exists());
        assert!(text(&repo, &["for-each-ref", "refs/ah/session-git"]).unwrap().is_empty());
    }

    #[test]
    fn session_git_live_capture_lock_is_scoped_to_session() {
        let first = Fixture::new();
        first.repo("repo");
        first.start();
        let second = Fixture::new();
        second.repo("repo");
        second.start();
        let slot = live_capture(first.directory.path(), &first.session).unwrap();
        let held = slot.lock().unwrap();
        assert!(std::sync::Arc::ptr_eq(
            &slot,
            &live_capture(first.directory.path(), &first.session).unwrap()
        ));
        let (send, receive) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let diff = second.diff(false);
            send.send(diff.files.len()).unwrap();
        });
        let completed = receive.recv_timeout(std::time::Duration::from_secs(5));
        drop(held);
        worker.join().unwrap();
        assert_eq!(
            completed.unwrap(),
            0,
            "another session must not wait for this capture"
        );
    }

    #[tokio::test]
    async fn session_git_database_deletion_removes_refs_without_rest_store() {
        let f = Fixture::new();
        let repo = f.repo("repo");
        f.start();
        f.finish();
        let db = ah_local_db::Database::open_in_memory().await.unwrap();
        let tenant = ah_local_db::TenantContext::default();
        ah_local_db::models::test_insert_minimal_session_row(
            db.pool(),
            &f.session,
            tenant.org_id().as_str(),
        )
        .await
        .unwrap();
        sqlx::query("UPDATE sessions SET workspace_path = ? WHERE id = ?")
            .bind(f.directory.path().to_str().unwrap())
            .bind(&f.session)
            .execute(db.pool())
            .await
            .unwrap();
        ah_local_db::SessionStore::new(db.pool(), &tenant)
            .delete(&f.session)
            .await
            .unwrap();
        assert!(load(f.directory.path(), &f.session).unwrap().is_none());
        assert!(text(&repo, &["for-each-ref", "refs/ah/session-git"]).unwrap().is_empty());
    }
    #[test]
    fn session_git_retains_index_modes_when_filemode_is_disabled() {
        let f = Fixture::new();
        let repo = f.repo("repo");
        git(&repo, &["config", "core.filemode", "false"]).unwrap();
        git(&repo, &["update-index", "--chmod=+x", "file"]).unwrap();
        f.start();
        let saved = load(f.directory.path(), &f.session).unwrap().unwrap();
        assert!(
            text(&repo, &["ls-tree", &saved.repositories[0].start, "file"])
                .unwrap()
                .starts_with("100755 ")
        );
    }
    #[test]
    fn session_git_nested_workspace_metadata_is_not_a_user_change() {
        let f = Fixture::new();
        let repo = f.repo("repo");
        f.start();
        let child = uuid::Uuid::new_v4().to_string();
        start(&repo, &child).unwrap();
        finish(&repo, &child).unwrap();
        f.finish();
        assert!(
            f.diff(true).files.is_empty(),
            "nested workspace inspection state leaked into the session diff"
        );
        remove(&repo, &child).unwrap();
    }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reading the Git facts a badge attribution needs, through Git's plumbing.
//!
//! Every command runs with the same hardening as `session_git`'s capture
//! (`crates/ah-rest-server/src/session_git.rs`): no system or global config,
//! no hooks, no fsmonitor, no replacement objects, no lazy fetch, and none of
//! the caller's `GIT_*` environment — so neither the session's agent nor the
//! user's configuration can redirect what is read. Commands only *read*: no
//! object or ref is written.
//!
//! Only metadata leaves this module: object ids, timestamps, line counts and
//! digests. A commit's message is read only to be reduced to its private
//! digest ([`commit_message_digest`]) and dropped; author names, branch names
//! and file contents are never read into a returned value.
//!
//! The per-commit reads are batched: listing a range carries each commit's
//! committer date, so commits committed before the session are dropped
//! before anything else is read about them, and the commits kept are read in
//! a constant number of Git processes however many there are
//! ([`range_commits`], [`commits_created_since`]).

use crate::identity::{
    RepoIdentity, canonicalize_remote, commit_message_digest, is_object_id, patch_id_digest,
};
use crate::paths::{
    INVENTORY_DOC_PATHSPECS, VENDORED_EXCLUDE_PATHSPECS, inventory_doc_exclusions,
    is_commit_doc_path,
};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// The most commits one attribution reads. A session that rewrote more
/// history than this in one repository is attributed its newest commits
/// only; the bound keeps a pathological range from stalling finalization.
pub const MAX_ATTRIBUTED_COMMITS: usize = 10_000;

/// Errors reading a repository.
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    /// Git could not be started or its I/O failed.
    #[error("git {command}: {source}")]
    Io {
        command: String,
        #[source]
        source: std::io::Error,
    },
    /// Git exited unsuccessfully.
    #[error("git {command} exited with {status}: {stderr}")]
    Failed {
        command: String,
        status: String,
        stderr: String,
    },
    /// Git printed something this module does not understand.
    #[error("git {command}: unexpected output: {detail}")]
    Parse { command: String, detail: String },
    /// Git did not finish within its deadline ([`GIT_DEADLINE`]), and was
    /// killed.
    #[error("git {command} did not finish within {deadline:?}; it was killed")]
    TimedOut { command: String, deadline: Duration },
}

/// Start a Git child with [`ah_process_output::spawn`]. Under test its pid
/// is recorded for the calling thread, so a test can tell that no child it
/// started is left behind ([`SPAWNED`]).
fn spawn(command: &mut Command) -> std::io::Result<std::process::Child> {
    let child = ah_process_output::spawn(command)?;
    #[cfg(test)]
    SPAWNED.with(|pids| pids.borrow_mut().push(child.id()));
    Ok(child)
}

#[cfg(test)]
thread_local! {
    /// The pids of the Git children this thread started ([`spawn`]).
    static SPAWNED: std::cell::RefCell<Vec<u32>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A hardened `git -C <repo>` command (see the module documentation).
fn command(repo: &Path) -> Command {
    let mut command = Command::new("git");
    // Run under a server, Git is the server's child: it gets none of the
    // server's secrets (`ah_proc_contain::server_secrets`), and keeps the rest.
    ah_proc_contain::server_secrets::scrub_std(&mut command);
    command.stdin(Stdio::null());
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "-c",
            "core.quotePath=false",
            "-c",
            "core.fsmonitor=false",
            "-c",
            if cfg!(windows) {
                "core.hooksPath=NUL"
            } else {
                "core.hooksPath=/dev/null"
            },
        ])
        .arg("-C")
        .arg(repo);
    command
}

/// The outcome of one Git command: its stdout, and whether it succeeded.
#[derive(Debug)]
pub(crate) struct Output {
    pub(crate) stdout: String,
    pub(crate) status: std::process::ExitStatus,
    pub(crate) stderr: String,
}

/// How long one Git command may run before it is killed: the per-command
/// deadline `ah_local_db::session_git_state::git_output` gives the session
/// Git capture's own commands. Badge attribution runs while the `ah` wrapper
/// exits and while a session is finalized, and neither may wait without a
/// bound (`specs/CLI/session.md` SESSEND-AREQ1): a Git that never returns
/// (a hung filesystem, a FIFO where a file should be) would otherwise hold
/// both. A pipeline of two commands ([`patch_ids`], [`diff_patch_id`]) has
/// one deadline for both.
const GIT_DEADLINE: Duration = Duration::from_secs(30);

/// The longest pause between two checks of whether Git has exited
/// ([`wait_within`]). The first check comes after 1 ms and the pause doubles
/// up to this, so a quick command is seen almost at once and a slow one costs
/// at most this much after it exits.
const EXIT_POLL_CEILING: Duration = Duration::from_millis(20);

/// Run one Git command to completion, writing `stdin` (when given) to it,
/// and kill it if it is still running after [`GIT_DEADLINE`]
/// ([`GitError::TimedOut`]).
///
/// The input is written by a helper thread while other threads read the
/// command's output: `diff-tree --stdin` and `log --stdin` print as they
/// read, so writing a long input before reading could fill the stdout pipe
/// and deadlock both sides.
pub(crate) fn run(repo: &Path, args: &[&str], stdin: Option<&[u8]>) -> Result<Output, GitError> {
    run_within(repo, args, stdin, GIT_DEADLINE)
}

/// [`run`], with the deadline as a parameter so tests can use a short one.
fn run_within(
    repo: &Path,
    args: &[&str],
    stdin: Option<&[u8]>,
    deadline: Duration,
) -> Result<Output, GitError> {
    let name = args.first().copied().unwrap_or_default().to_string();
    let mut command = command(repo);
    command.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    if stdin.is_some() {
        command.stdin(Stdio::piped());
    }
    let io = |source| GitError::Io {
        command: name.clone(),
        source,
    };
    let started = Instant::now();
    let mut child = spawn(&mut command).map_err(io)?;
    let (pipe, out, err) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let (status, stdout, stderr, wrote) = std::thread::scope(|scope| {
        // Each pipe has its own thread, and this one waits for Git with the
        // deadline. A thread that cannot start drops the pipe it was given,
        // so Git sees its input end early or a closed output and exits (or
        // is killed at the deadline); the start failure is reported below.
        let writer = match (stdin, pipe) {
            (Some(input), Some(mut pipe)) => Some(
                helper_thread("ah-badge-git-stdin")
                    .spawn_scoped(scope, move || pipe.write_all(input)),
            ),
            _ => None,
        };
        let stdout =
            helper_thread("ah-badge-git-stdout").spawn_scoped(scope, move || read_all(out));
        let stderr =
            helper_thread("ah-badge-git-stderr").spawn_scoped(scope, move || read_all(err));
        let status = wait_within(&mut [(name.as_str(), &mut child)], started, deadline);
        let wrote = match writer {
            None => Ok(()),
            Some(writer) => writer.and_then(join),
        };
        (status, stdout.and_then(join), stderr.and_then(join), wrote)
    });
    let [status] = status?;
    let (stdout, stderr) = (stdout.map_err(io)?, stderr.map_err(io)?);
    // A write that fails (Git exited early) is reported only if Git says it
    // succeeded: otherwise Git's own status and stderr say why.
    if status.success() {
        wrote.map_err(io)?;
    }
    Ok(Output {
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        status,
        stderr: String::from_utf8_lossy(&stderr).trim().to_string(),
    })
}

/// A named helper thread of this module, to start with `spawn_scoped`.
fn helper_thread(name: &str) -> std::thread::Builder {
    std::thread::Builder::new().name(name.to_string())
}

/// All of `pipe` (nothing when there is none), read with plain blocking
/// reads. Not `Child::wait_with_output`, which reads stdout and stderr
/// through poll(2) and panics when poll fails with EAGAIN, as it does while
/// the kernel is short of memory: that aborted the `ah` wrapper (#679). The
/// pipe is dropped when this returns, so after a failed read Git gets EPIPE
/// on its next write instead of blocking on a full pipe.
fn read_all(pipe: Option<impl Read>) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut bytes)?;
    }
    Ok(bytes)
}

/// Wait for every one of `children` (each with the command name errors
/// report) to exit, until `deadline` has passed since `started`, and return
/// their exit statuses in order.
///
/// When the deadline passes ([`GitError::TimedOut`], naming the first child
/// still running) or a wait fails ([`GitError::Io`]), every child not yet
/// reaped is killed and reaped before this returns. A child is killed only
/// while it is unreaped, so it still owns its pid: the signal cannot reach
/// another process that reused it. Killing Git closes its end of every pipe,
/// so the threads that read or write them end too.
///
/// std has no wait with a timeout, so this polls `try_wait` (`waitpid` with
/// `WNOHANG`), pausing between checks up to [`EXIT_POLL_CEILING`].
fn wait_within<const N: usize>(
    children: &mut [(&str, &mut std::process::Child); N],
    started: Instant,
    deadline: Duration,
) -> Result<[ExitStatus; N], GitError> {
    let until = started + deadline;
    let mut statuses: [Option<ExitStatus>; N] = [None; N];
    let mut pause = Duration::from_millis(1);
    let failure = 'wait: loop {
        for ((name, child), status) in children.iter_mut().zip(statuses.iter_mut()) {
            if status.is_none() {
                match child.try_wait() {
                    Ok(exited) => *status = exited,
                    Err(source) => {
                        break 'wait GitError::Io {
                            command: name.to_string(),
                            source,
                        };
                    }
                }
            }
        }
        if statuses.iter().all(Option::is_some) {
            // Every slot is `Some`, so the default is never used.
            return Ok(statuses.map(Option::unwrap_or_default));
        }
        let now = Instant::now();
        if now >= until {
            let running = children.iter().zip(&statuses).find(|(_, status)| status.is_none());
            break GitError::TimedOut {
                command: running.map(|((name, _), _)| name.to_string()).unwrap_or_default(),
                deadline,
            };
        }
        std::thread::sleep(pause.min(until - now));
        pause = (pause * 2).min(EXIT_POLL_CEILING);
    };
    for ((_, child), status) in children.iter_mut().zip(&statuses) {
        if status.is_none() {
            // Killing fails only for a child that has already exited, and
            // reaping it then returns at once; either way it is reaped.
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    Err(failure)
}

/// Join a helper thread that returns an I/O result; a panic is an error.
fn join<T>(handle: std::thread::ScopedJoinHandle<'_, std::io::Result<T>>) -> std::io::Result<T> {
    handle
        .join()
        .unwrap_or_else(|_| Err(std::io::Error::other("a git I/O thread panicked")))
}

/// Run a command that must succeed.
pub(crate) fn checked(
    repo: &Path,
    args: &[&str],
    stdin: Option<&[u8]>,
) -> Result<String, GitError> {
    let output = run(repo, args, stdin)?;
    if !output.status.success() {
        return Err(GitError::Failed {
            command: args.first().copied().unwrap_or_default().to_string(),
            status: output.status.to_string(),
            stderr: output.stderr,
        });
    }
    Ok(output.stdout)
}

/// The commit `HEAD` names, or `None` on an unborn branch or outside a
/// repository.
pub fn head(repo: &Path) -> Option<String> {
    let output = run(
        repo,
        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
        None,
    )
    .ok()?;
    let head = output.stdout.trim();
    (output.status.success() && is_object_id(head)).then(|| head.to_string())
}

/// The working-tree root of the repository containing `path`.
pub fn toplevel(path: &Path) -> Option<std::path::PathBuf> {
    let output = run(path, &["rev-parse", "--show-toplevel"], None).ok()?;
    let top = output.stdout.trim();
    (output.status.success() && !top.is_empty()).then(|| std::path::PathBuf::from(top))
}

/// The repository's identity: its `origin` remote, else its first other
/// remote (by name) with a network URL, canonicalized; else its root commit
/// (the smallest id when the history has several roots). `None` for a
/// repository with neither — an unborn repository with no remote.
///
/// The remote is read from the repository's own config (`remote.<name>.url`),
/// not through `url.<base>.insteadOf` rewriting, which is user configuration
/// this module does not load.
pub fn repository_identity(repo: &Path) -> Option<RepoIdentity> {
    if let Some(remote) = remote_urls(repo).iter().find_map(|(_, url)| canonicalize_remote(url)) {
        return Some(RepoIdentity::Remote(remote));
    }
    let roots = checked(repo, &["rev-list", "--max-parents=0", "HEAD"], None).ok()?;
    roots
        .lines()
        .map(str::trim)
        .filter(|id| is_object_id(id))
        .min()
        .map(|root| RepoIdentity::RootCommit(root.to_string()))
}

/// The repository's remotes as its own config names them
/// (`remote.<name>.url`, no `insteadOf` rewriting): `(name, url)`, `origin`
/// first, then the others by name. The order is stable so the same
/// repository always yields the same fingerprint ([`repository_identity`])
/// and the same deciding remote (`crate::merge`). A repository whose config
/// cannot be read has none.
pub(crate) fn remote_urls(repo: &Path) -> Vec<(String, String)> {
    let remotes = checked(
        repo,
        &["config", "--get-regexp", r"^remote\..*\.url$"],
        None,
    )
    .unwrap_or_default();
    let mut urls: Vec<(String, String)> = remotes
        .lines()
        .filter_map(|line| {
            let (key, url) = line.split_once(' ')?;
            let name = key.strip_prefix("remote.")?.strip_suffix(".url")?;
            Some((name.to_string(), url.to_string()))
        })
        .collect();
    urls.sort_by(|(a, _), (b, _)| (a != "origin", a).cmp(&(b != "origin", b)));
    urls
}

/// The commits every ref of the repository points at (peeling annotated
/// tags), deduplicated: the "history that already existed" a session's
/// attribution range excludes. Refs to trees or blobs (such as the session
/// inspection's own `refs/ah/session-git/*` endpoint refs) are skipped.
pub fn ref_tips(repo: &Path) -> Result<Vec<String>, GitError> {
    let listing = checked(
        repo,
        &[
            "for-each-ref",
            "--format=%(objecttype) %(objectname) %(*objecttype) %(*objectname)",
        ],
        None,
    )?;
    let mut tips: Vec<String> = listing
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(' ');
            let kind = fields.next()?;
            let id = fields.next()?;
            let peeled_kind = fields.next().unwrap_or_default();
            let peeled_id = fields.next().unwrap_or_default();
            match (kind, peeled_kind) {
                ("commit", _) => Some(id.to_string()),
                ("tag", "commit") => Some(peeled_id.to_string()),
                _ => None,
            }
        })
        .filter(|id| is_object_id(id))
        .collect();
    tips.sort();
    tips.dedup();
    Ok(tips)
}

/// One attributed commit's metadata and line counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitStats {
    /// The commit id.
    pub sha: String,
    /// Its parents, in order.
    pub parents: Vec<String>,
    /// The author date, RFC 3339 (`%aI`).
    pub authored_at: String,
    /// The committer date, Unix seconds (`%ct`).
    pub committed_at: i64,
    /// Added lines against the first parent (the empty tree for a root
    /// commit); 0 for a merge (see [`commit_stats`]).
    pub lines_added: u64,
    /// Removed lines, likewise.
    pub lines_removed: u64,
    /// Net added minus removed lines in documentation paths.
    pub doc_lines_delta: i64,
    /// The blinded patch id of the commit's change ([`patch_id`]); `None`
    /// for a merge or a commit that changes nothing.
    pub patch_id_sha256: Option<String>,
    /// The private digest of the commit's message
    /// ([`commit_message_digest`]); `None` for an empty message.
    pub message_digest_sha256: Option<String>,
}

/// Read one commit's metadata and `git diff-tree --numstat` line counts.
///
/// Counts follow `git diff-tree -r -M --numstat --root`: binary files
/// (`-` counts) are excluded, renames are detected so a moved file counts
/// only its edits, and a root commit counts its whole tree as added. A merge
/// commit counts **zero** lines: `diff-tree` prints no diff for a merge
/// without `-m`/`-c`, and diffing it against its first parent would count
/// every line the merged branch brought in — lines its own commits already
/// count, or lines written outside the session.
///
/// This is [`range_commits`]'s per-commit reading applied to one commit; it
/// runs the same batched passes (`commits_stats`).
pub fn commit_stats(repo: &Path, sha: &str) -> Result<CommitStats, GitError> {
    if !is_object_id(sha) {
        return Err(GitError::Parse {
            command: "log".into(),
            detail: "not an object id".into(),
        });
    }
    commits_stats(repo, &[sha.to_string()])?.pop().ok_or_else(|| GitError::Parse {
        command: "log".into(),
        detail: "commit not printed".into(),
    })
}

/// [`commit_stats`] for each of `shas` (valid, distinct object ids), in the
/// order given, in a constant number of Git processes however many commits
/// there are: one `git log` for the metadata and messages
/// ([`commit_headers`]), and — for the commits that are not merges — one
/// `git diff-tree --stdin --numstat` for the line counts ([`line_counts`])
/// and one `git diff-tree --stdin -p` piped into one `git patch-id` for the
/// patch ids ([`patch_ids`]).
///
/// A merge is given to neither `diff-tree`: it prints nothing for a merge
/// (see [`commit_stats`]), so a merge's counts stay zero and it has no
/// patch id, exactly as if it had been.
fn commits_stats(repo: &Path, shas: &[String]) -> Result<Vec<CommitStats>, GitError> {
    if shas.is_empty() {
        return Ok(Vec::new());
    }
    let mut commits = commit_headers(repo, shas)?;
    let changes: Vec<&str> = commits
        .iter()
        .filter(|commit| commit.parents.len() <= 1)
        .map(|commit| commit.sha.as_str())
        .collect();
    if changes.is_empty() {
        return Ok(commits);
    }
    let mut counts = line_counts(repo, &changes)?;
    let mut ids = patch_ids(repo, &changes)?;
    for commit in commits.iter_mut().filter(|commit| commit.parents.len() <= 1) {
        if let Some(count) = counts.remove(&commit.sha) {
            commit.lines_added = count.added;
            commit.lines_removed = count.removed;
            commit.doc_lines_delta = count.doc_delta;
        }
        commit.patch_id_sha256 = ids.remove(&commit.sha);
    }
    Ok(commits)
}

/// Every commit's id, parents, dates and message digest, in the order of
/// `shas`, from one `git log --no-walk=unsorted --stdin -z` pass. Line
/// counts and patch ids are left zero and `None`.
///
/// Each record is `%H NUL %P NUL %aI NUL %ct NUL %B` followed by the NUL
/// `-z` terminates it with. Git refuses a NUL in a commit message
/// (<https://git-scm.com/docs/git-commit-tree>), so the raw message (`%B`)
/// cannot split a record; a record that does not parse is an error, not a
/// guess. The message is reduced to its digest and dropped. `-z` replaces
/// the newline a one-commit `git show` printed after `%B`; trailing newlines
/// are not part of the canonical message ([`commit_message_digest`]), so
/// the digest is the same.
fn commit_headers(repo: &Path, shas: &[String]) -> Result<Vec<CommitStats>, GitError> {
    let input: String = shas.iter().flat_map(|sha| [sha.as_str(), "\n"]).collect();
    let listing = checked(
        repo,
        &[
            "log",
            "--no-walk=unsorted",
            "--stdin",
            "-z",
            "--no-show-signature",
            "--format=%H%x00%P%x00%aI%x00%ct%x00%B",
            "--",
        ],
        Some(input.as_bytes()),
    )?;
    let parse = |detail: &str| GitError::Parse {
        command: "log".into(),
        detail: detail.into(),
    };
    let records = listing.strip_suffix('\0').unwrap_or(&listing);
    let fields: Vec<&str> = if records.is_empty() {
        Vec::new()
    } else {
        records.split('\0').collect()
    };
    if !fields.len().is_multiple_of(5) {
        return Err(parse(&format!("{} header fields", fields.len())));
    }
    let mut by_id = HashMap::with_capacity(shas.len());
    for record in fields.chunks_exact(5) {
        let [id, parents, authored_at, committed_at, message] = record else {
            return Err(parse("header record"));
        };
        let id = id.trim();
        if !is_object_id(id) {
            return Err(parse("commit id"));
        }
        let committed_at =
            committed_at.trim().parse::<i64>().map_err(|_| parse("committer date"))?;
        by_id.insert(
            id.to_string(),
            CommitStats {
                sha: id.to_string(),
                parents: parents.split_whitespace().map(str::to_string).collect(),
                authored_at: authored_at.trim().to_string(),
                committed_at,
                lines_added: 0,
                lines_removed: 0,
                doc_lines_delta: 0,
                patch_id_sha256: None,
                message_digest_sha256: commit_message_digest(message),
            },
        );
    }
    shas.iter()
        .map(|sha| by_id.remove(sha).ok_or_else(|| parse("commit not printed")))
        .collect()
}

/// One commit's `--numstat` totals.
#[derive(Debug, Default)]
struct LineCounts {
    added: u64,
    removed: u64,
    doc_delta: i64,
}

/// The `--numstat` totals of each of `shas` (non-merge commits) that
/// changes anything, from one `git diff-tree --stdin --numstat -z` pass
/// (see [`commit_stats`] for what is counted). A commit that changes nothing
/// prints nothing and is absent: zero lines.
///
/// With `--stdin`, `diff-tree` prints each commit's id as its own
/// NUL-terminated field before that commit's records. A record always holds
/// two tabs and an id field none, so the two cannot be confused; the paths
/// of a rename follow its record as two more fields and are consumed with it.
fn line_counts(repo: &Path, shas: &[&str]) -> Result<HashMap<String, LineCounts>, GitError> {
    let input: String = shas.iter().flat_map(|sha| [*sha, "\n"]).collect();
    let numstat = checked(
        repo,
        &[
            "diff-tree",
            "--stdin",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=all",
            "-r",
            "-M",
            "--root",
            "--numstat",
            "-z",
            "--",
        ],
        Some(input.as_bytes()),
    )?;
    let parse = |detail: &str| GitError::Parse {
        command: "diff-tree".into(),
        detail: detail.into(),
    };
    let requested: HashSet<&str> = shas.iter().copied().collect();
    let mut counts: HashMap<String, LineCounts> = HashMap::new();
    let mut current: Option<&str> = None;
    let mut fields = numstat.split('\0').filter(|part| !part.is_empty());
    while let Some(field) = fields.next() {
        let mut columns = field.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) =
            (columns.next(), columns.next(), columns.next())
        else {
            // No tabs: the id of the commit whose records follow.
            if !requested.contains(field) {
                return Err(parse("numstat record"));
            }
            current = Some(field);
            continue;
        };
        let commit = current.ok_or_else(|| parse("numstat record before a commit id"))?;
        // A rename prints an empty path, then the old and new paths as
        // separate NUL-terminated fields (`git diff --numstat -z`).
        let path = if path.is_empty() {
            let _old = fields.next();
            fields.next().unwrap_or_default()
        } else {
            path
        };
        let (Ok(added), Ok(removed)) = (added.parse::<u64>(), removed.parse::<u64>()) else {
            // `-` / `-`: a binary file, excluded from line counts.
            continue;
        };
        let count = counts.entry(commit.to_string()).or_default();
        count.added = count.added.saturating_add(added);
        count.removed = count.removed.saturating_add(removed);
        if is_commit_doc_path(path) {
            let delta = i64::try_from(added).unwrap_or(i64::MAX)
                - i64::try_from(removed).unwrap_or(i64::MAX);
            count.doc_delta = count.doc_delta.saturating_add(delta);
        }
    }
    Ok(counts)
}

/// The blinded patch id of a non-merge commit's change:
/// [`patch_id_digest`] of what `git patch-id --stable` prints for the
/// commit's `git diff-tree -p -M --root` patch, or `None` when the commit
/// changes nothing (no patch, no id).
///
/// `--stable` makes the id independent of the order of files within the
/// patch, and `patch-id` ignores whitespace and line numbers, so the same
/// change replayed onto another parent — `git rebase`, `git cherry-pick`,
/// `git am` — keeps its id while its commit id changes
/// (<https://git-scm.com/docs/git-patch-id>). Only the id leaves this
/// function; the patch itself is read and dropped.
pub fn patch_id(repo: &Path, sha: &str) -> Result<Option<String>, GitError> {
    if !is_object_id(sha) {
        return Err(GitError::Parse {
            command: "diff-tree".into(),
            detail: "not an object id".into(),
        });
    }
    Ok(patch_ids(repo, &[sha])?.remove(sha))
}

/// [`patch_id`] for each of `shas` (distinct object ids), keyed by commit
/// id; a commit that changes nothing (or a merge) is absent. Two processes
/// however many commits there are: `git diff-tree --stdin -p` writes every
/// commit's patch, each preceded by a line holding only its commit id, and
/// `git patch-id --stable` reads that stream and prints one
/// `<patch id> <commit id>` line per patch — the stream `patch-id` is
/// documented to take (<https://git-scm.com/docs/git-patch-id>).
///
/// The patches are relayed from one process to the other through this one
/// ([`relay_patches`]) rather than piped directly, so the relay sees which
/// commits printed a non-blank patch, and a patch Git printed but
/// `patch-id` gave no id for is an error rather than a silent `None`. The
/// relay copies the patch bytes unchanged: `patch-id` hashes exactly the
/// bytes Git wrote, so a patch of non-UTF-8 text (a Latin-1 source file,
/// say) gets the id `git patch-id --stable` gives the commit, as
/// `specs/Public-Telemetry-Badges.md` § "Session-Level Git & PR Attribution
/// in `.ahr` Recordings", item 4, requires. (Ids recorded before 2026-11-14
/// came from a lossily converted patch for such commits; fixed in
/// 59b30bd00ea.)
/// Patches stream through and are never held whole.
pub(crate) fn patch_ids(repo: &Path, shas: &[&str]) -> Result<HashMap<String, String>, GitError> {
    patch_ids_within(repo, shas, GIT_DEADLINE)
}

fn patch_ids_within(
    repo: &Path,
    shas: &[&str],
    deadline: Duration,
) -> Result<HashMap<String, String>, GitError> {
    let io = |command: &str| {
        let command = command.to_string();
        move |source| GitError::Io { command, source }
    };
    let mut diff_command = command(repo);
    diff_command
        .args([
            "diff-tree",
            "--stdin",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--ignore-submodules=all",
            "-r",
            "-M",
            "--root",
            "-p",
            "--",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut id_command = command(repo);
    id_command
        .args(["patch-id", "--stable"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let started = Instant::now();
    let mut diff = spawn(&mut diff_command).map_err(io("diff-tree"))?;
    let mut ids = match spawn(&mut id_command) {
        Ok(child) => child,
        Err(source) => {
            let _ = diff.kill();
            let _ = diff.wait();
            return Err(io("patch-id")(source));
        }
    };
    let input: String = shas.iter().flat_map(|sha| [*sha, "\n"]).collect();
    let requested: HashSet<&str> = shas.iter().copied().collect();
    let (diff_in, diff_out, diff_err) = (diff.stdin.take(), diff.stdout.take(), diff.stderr.take());
    let (ids_in, ids_out, ids_err) = (ids.stdin.take(), ids.stdout.take(), ids.stderr.take());
    // Each pipe has its own thread, so none can fill while another is being
    // written, and this thread waits for both processes with the deadline. A
    // thread that cannot start drops the pipes it was given, which ends both
    // processes (end of input, or a closed output), so the wait below still
    // returns; the start failure is then reported.
    let (statuses, wrote, relayed, diff_stderr, printed, ids_stderr) =
        std::thread::scope(|scope| {
            let requested = &requested;
            let writer =
                helper_thread("ah-badge-git-stdin").spawn_scoped(scope, move || match diff_in {
                    Some(mut pipe) => pipe.write_all(input.as_bytes()),
                    None => Err(std::io::Error::other("diff-tree has no stdin")),
                });
            let relay = helper_thread("ah-badge-git-relay")
                .spawn_scoped(scope, move || relay_patches(diff_out, ids_in, requested));
            let errors = helper_thread("ah-badge-git-stderr")
                .spawn_scoped(scope, move || read_all(diff_err));
            let printed =
                helper_thread("ah-badge-git-stdout").spawn_scoped(scope, move || read_all(ids_out));
            let ids_errors =
                helper_thread("ah-badge-git-stderr").spawn_scoped(scope, move || read_all(ids_err));
            let statuses = wait_within(
                &mut [("diff-tree", &mut diff), ("patch-id", &mut ids)],
                started,
                deadline,
            );
            (
                statuses,
                writer.and_then(join),
                relay.and_then(join),
                errors.and_then(join),
                printed.and_then(join),
                ids_errors.and_then(join),
            )
        });
    let [diff_status, ids_status] = statuses?;
    if !diff_status.success() {
        return Err(GitError::Failed {
            command: "diff-tree".into(),
            status: diff_status.to_string(),
            stderr: diff_stderr
                .map(|stderr| String::from_utf8_lossy(&stderr).trim().to_string())
                .unwrap_or_default(),
        });
    }
    if !ids_status.success() {
        return Err(GitError::Failed {
            command: "patch-id".into(),
            status: ids_status.to_string(),
            stderr: ids_stderr
                .map(|stderr| String::from_utf8_lossy(&stderr).trim().to_string())
                .unwrap_or_default(),
        });
    }
    let printed = printed.map_err(io("patch-id"))?;
    ids_stderr.map_err(io("patch-id"))?;
    wrote.map_err(io("diff-tree"))?;
    diff_stderr.map_err(io("diff-tree"))?;
    let with_patch = relayed.map_err(io("patch-id"))?;
    let parse = |detail: &str| GitError::Parse {
        command: "patch-id".into(),
        detail: detail.into(),
    };
    let mut printed_ids = HashMap::new();
    for line in String::from_utf8_lossy(&printed).lines() {
        let mut columns = line.split_whitespace();
        let (Some(id), Some(commit)) = (columns.next(), columns.next()) else {
            continue;
        };
        if !is_object_id(id) || !is_object_id(commit) {
            return Err(parse("unexpected output line"));
        }
        printed_ids.insert(commit.to_string(), patch_id_digest(id));
    }
    with_patch
        .into_iter()
        .map(|commit| {
            let id = printed_ids.remove(&commit).ok_or_else(|| parse("no patch id printed"))?;
            Ok((commit, id))
        })
        .collect()
}

/// Copy `diff-tree --stdin -p` output from `source` to `patch-id`'s `sink`
/// byte for byte (no text conversion; see [`patch_ids`]), and return the
/// commits whose patch holds a non-blank line (one holding anything but
/// ASCII whitespace). A line that is exactly one of `requested`, without its
/// newline, starts that commit's patch: no patch line can be one, as every
/// patch line starts with a marker (`diff`, `index`, `@@`, ` `, `+`, `-`,
/// …). The comparison is on bytes, so a patch line that is not UTF-8 is
/// simply not a commit line.
fn relay_patches(
    source: Option<std::process::ChildStdout>,
    sink: Option<std::process::ChildStdin>,
    requested: &HashSet<&str>,
) -> std::io::Result<HashSet<String>> {
    let (Some(source), Some(sink)) = (source, sink) else {
        return Err(std::io::Error::other("a patch pipe is missing"));
    };
    let mut source = BufReader::new(source);
    let mut sink = BufWriter::new(sink);
    let mut line = Vec::new();
    let mut current: Option<&str> = None;
    let mut with_patch = HashSet::new();
    loop {
        line.clear();
        if source.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        let bare = line.strip_suffix(b"\n").unwrap_or(&line);
        // A requested id is ASCII, so a line equal to it as bytes is valid
        // UTF-8; checking that first keeps the lookup hashed.
        let commit = std::str::from_utf8(bare).ok().and_then(|bare| requested.get(bare).copied());
        if let Some(commit) = commit {
            current = Some(commit);
        } else if !line.iter().all(u8::is_ascii_whitespace) {
            if let Some(commit) = current {
                with_patch.insert(commit.to_string());
            }
        }
        sink.write_all(&line)?;
    }
    // Flushing and dropping the pipe is `patch-id`'s end of input.
    sink.flush()?;
    Ok(with_patch)
}

/// The blinded patch id ([`patch_id_digest`]) of the whole change from
/// commit `from` to commit `to`: `git patch-id --stable` over `git diff-tree
/// -p -r -M from to`, the same plumbing and options [`patch_ids`] reads a
/// commit's own patch with, so a commit whose patch is exactly that change
/// (a squash of `from..to` onto `from`, or onto a parent that changed none
/// of the same lines) has the same id. `None` when the two trees are equal.
///
/// The diff streams from one process into the other unchanged (Git's own
/// pipe between them, no text conversion), so a patch of non-UTF-8 text has
/// the id Git gives it, as for a commit's.
pub(crate) fn diff_patch_id(repo: &Path, from: &str, to: &str) -> Result<Option<String>, GitError> {
    diff_patch_id_within(repo, from, to, GIT_DEADLINE)
}

fn diff_patch_id_within(
    repo: &Path,
    from: &str,
    to: &str,
    deadline: Duration,
) -> Result<Option<String>, GitError> {
    if !is_object_id(from) || !is_object_id(to) {
        return Err(GitError::Parse {
            command: "diff-tree".into(),
            detail: "not an object id".into(),
        });
    }
    let io = |command: &str| {
        let command = command.to_string();
        move |source| GitError::Io { command, source }
    };
    let mut diff_command = command(repo);
    diff_command
        .args([
            "diff-tree",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--ignore-submodules=all",
            "-r",
            "-M",
            "-p",
            from,
            to,
            "--",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let started = Instant::now();
    let mut diff = spawn(&mut diff_command).map_err(io("diff-tree"))?;
    let Some(patch) = diff.stdout.take() else {
        let _ = diff.kill();
        let _ = diff.wait();
        return Err(io("diff-tree")(std::io::Error::other(
            "diff-tree has no stdout",
        )));
    };
    let mut id_command = command(repo);
    id_command
        .args(["patch-id", "--stable"])
        .stdin(Stdio::from(patch))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut ids = match spawn(&mut id_command) {
        Ok(child) => child,
        Err(source) => {
            let _ = diff.kill();
            let _ = diff.wait();
            return Err(io("patch-id")(source));
        }
    };
    let diff_err = diff.stderr.take();
    let (ids_out, ids_err) = (ids.stdout.take(), ids.stderr.take());
    // Each output pipe is read on its own thread so none can fill while this
    // thread waits for both processes with the deadline. A reader that cannot
    // start drops its pipe, so the process writing it exits on EPIPE.
    let (statuses, diff_stderr, printed, ids_stderr) = std::thread::scope(|scope| {
        let errors =
            helper_thread("ah-badge-git-stderr").spawn_scoped(scope, move || read_all(diff_err));
        let printed =
            helper_thread("ah-badge-git-stdout").spawn_scoped(scope, move || read_all(ids_out));
        let ids_errors =
            helper_thread("ah-badge-git-stderr").spawn_scoped(scope, move || read_all(ids_err));
        let statuses = wait_within(
            &mut [("diff-tree", &mut diff), ("patch-id", &mut ids)],
            started,
            deadline,
        );
        (
            statuses,
            errors.and_then(join),
            printed.and_then(join),
            ids_errors.and_then(join),
        )
    });
    let [diff_status, ids_status] = statuses?;
    if !diff_status.success() {
        return Err(GitError::Failed {
            command: "diff-tree".into(),
            status: diff_status.to_string(),
            stderr: diff_stderr
                .map(|stderr| String::from_utf8_lossy(&stderr).trim().to_string())
                .unwrap_or_default(),
        });
    }
    if !ids_status.success() {
        return Err(GitError::Failed {
            command: "patch-id".into(),
            status: ids_status.to_string(),
            stderr: ids_stderr
                .map(|stderr| String::from_utf8_lossy(&stderr).trim().to_string())
                .unwrap_or_default(),
        });
    }
    diff_stderr.map_err(io("diff-tree"))?;
    let printed = printed.map_err(io("patch-id"))?;
    ids_stderr.map_err(io("patch-id"))?;
    // One `<patch id> <commit id>` line, the commit id all zeros since a
    // tree diff names no commit; nothing for an empty diff.
    let stdout = String::from_utf8_lossy(&printed);
    let Some(line) = stdout.lines().find(|line| !line.trim().is_empty()) else {
        return Ok(None);
    };
    let id = line.split_whitespace().next().unwrap_or_default();
    if !is_object_id(id) {
        return Err(GitError::Parse {
            command: "patch-id".into(),
            detail: "unexpected output line".into(),
        });
    }
    Ok(Some(patch_id_digest(id)))
}

/// Parse `git rev-list --format=%H %ct` output: each commit's id and
/// committer date (Unix seconds), in Git's order. `rev-list` precedes each
/// formatted line with a `commit <id>` line, which is skipped.
fn dated_listing(listing: &str) -> Result<Vec<(String, i64)>, GitError> {
    let parse = |detail: &str| GitError::Parse {
        command: "rev-list".into(),
        detail: detail.into(),
    };
    let mut commits = Vec::new();
    for line in listing.lines().map(str::trim) {
        if line.is_empty() || line.starts_with("commit ") {
            continue;
        }
        let (sha, committed_at) = line.split_once(' ').ok_or_else(|| parse("listing line"))?;
        if !is_object_id(sha) {
            return Err(parse("commit id"));
        }
        let committed_at =
            committed_at.trim().parse::<i64>().map_err(|_| parse("committer date"))?;
        commits.push((sha.to_string(), committed_at));
    }
    Ok(commits)
}

/// The commits reachable from `include` and from none of `exclude`, oldest
/// first, whose committer date is at or after `since` (Unix seconds) when
/// given — at most [`MAX_ATTRIBUTED_COMMITS`] of them (the newest).
///
/// This is the session's `start..end` range
/// (`specs/Public-Telemetry-Badges.md` § "Session-Level Git & PR
/// Attribution"): `exclude` holds the launch `HEAD` and every ref tip that
/// existed at launch, so no commit that already existed when the session
/// started — on any branch, tag or remote-tracking ref — is ever attributed;
/// `since` additionally drops commits another party created before the
/// session started and the session merely fetched.
///
/// The listing carries each commit's committer date, so the commits
/// `since` drops are dropped before anything else is read about them: a
/// session that fetched and merged a busy upstream reads its own commits,
/// not the hundreds it merged in. The bound applies to the listing, before
/// the date filter, as it always has: the newest
/// [`MAX_ATTRIBUTED_COMMITS`] commits of the range, of which those
/// committed since the start. (`git rev-list --since` is not used: it stops
/// walking a line of history at its first older commit instead of filtering,
/// so a commit with a skewed older date would hide the session's commits
/// behind it.) The commits kept are then read in a constant number of Git
/// processes (`commits_stats`).
pub fn range_commits(
    repo: &Path,
    include: &str,
    exclude: &[String],
    since: Option<i64>,
) -> Result<Vec<CommitStats>, GitError> {
    if !is_object_id(include) {
        return Ok(Vec::new());
    }
    let mut input = format!("{include}\n");
    for tip in exclude.iter().filter(|tip| is_object_id(tip)) {
        input.push('^');
        input.push_str(tip);
        input.push('\n');
    }
    let max_count = format!("--max-count={MAX_ATTRIBUTED_COMMITS}");
    let listing = checked(
        repo,
        &["rev-list", &max_count, "--format=%H %ct", "--stdin"],
        Some(input.as_bytes()),
    )?;
    let mut kept: Vec<String> = dated_listing(&listing)?
        .into_iter()
        .filter(|(_, committed_at)| since.is_none_or(|since| *committed_at >= since))
        .map(|(sha, _)| sha)
        .collect();
    kept.reverse();
    commits_stats(repo, &kept)
}

/// The commits a single traced Git command created: `HEAD`'s first-parent
/// chain, newest back to the first commit committed before `since` (the
/// command's start, Unix seconds), oldest first. A command that created no
/// commit (a fast-forward `git merge`, a failed `git commit`) yields none:
/// the commits `HEAD` moved onto were committed before the command ran.
///
/// The walk itself stops there: `git rev-list --first-parent
/// --max-age=<since>` stops a line of history at its first commit committed
/// before `since` (unlike a filter, it does not look past it), which on a
/// first-parent chain is exactly this cut. So a traced command lists only
/// the commits it may have created, not [`MAX_ATTRIBUTED_COMMITS`] of the
/// branch's history; the dates are checked again here, so the result does
/// not depend on that Git behaviour. The commits are then read in a constant
/// number of Git processes (`commits_stats`).
pub fn commits_created_since(repo: &Path, since: i64) -> Result<Vec<CommitStats>, GitError> {
    let Some(head) = head(repo) else {
        return Ok(Vec::new());
    };
    let max_count = format!("--max-count={MAX_ATTRIBUTED_COMMITS}");
    let max_age = format!("--max-age={since}");
    let mut args = vec!["rev-list", "--first-parent", &max_count, "--format=%H %ct"];
    // Git's commit dates are never negative, so a bound at or below zero
    // cuts nothing (and `-1` would mean "no bound" to Git anyway).
    if since > 0 {
        args.push(&max_age);
    }
    args.extend([head.as_str(), "--"]);
    let listing = checked(repo, &args, None)?;
    let mut created = Vec::new();
    for (sha, committed_at) in dated_listing(&listing)? {
        if committed_at < since {
            break;
        }
        created.push(sha);
    }
    created.reverse();
    commits_stats(repo, &created)
}

/// A repository's tracked size at one tree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Inventory {
    /// Non-blank lines outside documentation and vendored paths.
    pub code_loc: u64,
    /// Non-blank documentation lines (outside vendored paths).
    pub doc_loc: u64,
    /// The repository's test count, when a test catalog or the session's
    /// test runner reported one. [`inventory`] never fills it: a count read
    /// off the source text (lines that look like test declarations) would be
    /// a guess presented as a measurement, so until one of those producers
    /// reports a real count it is unknown (`None`), which is not zero
    /// (`specs/Public-Telemetry-Badges.md` § "Recorded `.ahr` Event
    /// Payloads").
    pub test_count: Option<u64>,
}

/// Measure the tree `tree` of `repo`: non-blank tracked lines in code and in
/// documentation. Binary files are skipped (`-I`). The test count is left
/// unknown ([`Inventory::test_count`]).
pub fn inventory(repo: &Path, tree: &str) -> Result<Inventory, GitError> {
    if !is_object_id(tree) {
        return Err(GitError::Parse {
            command: "grep".into(),
            detail: "not an object id".into(),
        });
    }
    let doc_exclusions = inventory_doc_exclusions();
    let mut code_specs: Vec<&str> = vec!["."];
    code_specs.extend(doc_exclusions.iter().map(String::as_str));
    code_specs.extend(VENDORED_EXCLUDE_PATHSPECS.iter().copied());
    let mut doc_specs: Vec<&str> = INVENTORY_DOC_PATHSPECS.to_vec();
    doc_specs.extend(VENDORED_EXCLUDE_PATHSPECS.iter().copied());
    let non_blank = r"[^[:space:]]";
    Ok(Inventory {
        code_loc: grep_count(repo, tree, non_blank, &code_specs)?,
        doc_loc: grep_count(repo, tree, non_blank, &doc_specs)?,
        test_count: None,
    })
}

/// Sum `git grep -c` over a tree: the number of lines matching `pattern`.
/// Exit status 1 is "no line matched", which is a count of zero.
fn grep_count(repo: &Path, tree: &str, pattern: &str, pathspecs: &[&str]) -> Result<u64, GitError> {
    let mut args = vec![
        "grep",
        "--no-color",
        "--no-textconv",
        "-I",
        "-c",
        "-E",
        "-e",
        pattern,
        tree,
        "--",
    ];
    args.extend_from_slice(pathspecs);
    let output = run(repo, &args, None)?;
    match output.status.code() {
        Some(0) => {}
        Some(1) if output.stderr.is_empty() => return Ok(0),
        _ => {
            return Err(GitError::Failed {
                command: "grep".into(),
                status: output.status.to_string(),
                stderr: output.stderr,
            });
        }
    }
    // Each line is `<tree>:<path>:<count>`; the count is the last field.
    Ok(output
        .stdout
        .lines()
        .filter_map(|line| line.rsplit_once(':')?.1.trim().parse::<u64>().ok())
        .fold(0u64, u64::saturating_add))
}

#[cfg(test)]
mod scrub_tests {
    use super::*;
    use ah_process_output::ReliableOutput as _;

    /// A real Git child of this process, started by [`command`]: an alias that
    /// runs `env` prints the environment Git was started with. The server's
    /// secrets planted in this process's environment do not reach it; a name
    /// that is not one does. Runs in a process of its own (nextest), so the
    /// planted values reach no other test.
    #[test]
    fn a_git_child_inherits_no_server_secret() {
        let repo = tempfile::tempdir().unwrap();
        let init = Command::new("git")
            .args(["init", "-q"])
            .arg(repo.path())
            .reliable_output()
            .unwrap();
        assert!(init.status.success());
        std::env::set_var("AH_VAULT_PASSPHRASE", "planted-passphrase");
        std::env::set_var("AH_SHIELD_SECRET", "planted-shield");
        std::env::set_var("AH_SESSION_ID", "kept-session");
        let output = command(repo.path())
            .args(["-c", "alias.environment=!env", "environment"])
            .reliable_output()
            .unwrap();
        let seen = String::from_utf8_lossy(&output.stdout);
        assert!(
            seen.contains("AH_SESSION_ID=kept-session"),
            "vacuity: {seen}"
        );
        assert!(!seen.contains("planted"), "{seen}");
    }
}

/// The per-command deadline (SESSEND-AREQ1), against a Git that blocks.
/// Unix only: the blocking repository is made with `mkfifo`.
#[cfg(test)]
#[cfg(unix)]
mod deadline_tests {
    use super::*;
    use ah_process_output::ReliableOutput as _;
    use std::time::{Duration, Instant};

    /// The deadline the deadline tests give Git: short, so they finish fast.
    const SHORT_DEADLINE: Duration = Duration::from_millis(300);

    /// How much longer than its deadline a call may take to kill and reap
    /// Git and end its threads; generous, for a loaded host.
    const MARGIN: Duration = Duration::from_secs(10);

    /// A repository every Git command blocks on: its `HEAD` is a FIFO nobody
    /// writes, and Git opens `HEAD` to recognise the repository, so the open
    /// never returns.
    fn blocking_repository() -> tempfile::TempDir {
        let repo = tempfile::tempdir().unwrap();
        let init = Command::new("git")
            .args(["init", "-q"])
            .arg(repo.path())
            .reliable_output()
            .unwrap();
        assert!(init.status.success());
        let head = repo.path().join(".git").join("HEAD");
        std::fs::remove_file(&head).unwrap();
        let fifo = Command::new("mkfifo").arg(&head).reliable_output().unwrap();
        assert!(fifo.status.success(), "mkfifo: {fifo:?}");
        repo
    }

    /// Whether process `pid` still exists, running or unreaped (`kill -0`
    /// succeeds for a zombie too).
    fn exists(pid: u32) -> bool {
        Command::new("sh")
            .args(["-c", "kill -0 \"$1\" 2>/dev/null", "sh", &pid.to_string()])
            .reliable_output()
            .map(|output| output.status.success())
            .unwrap_or(false)
    }

    /// Run `call` on a thread of its own, and return what it returned, how
    /// long it took, and the pids of the Git children it started. Panics
    /// when it has not returned within [`SHORT_DEADLINE`] plus [`MARGIN`]:
    /// a call that ignores its deadline never returns from a blocking
    /// repository, and the test must fail rather than hang.
    fn spawned<T: Send + 'static>(
        call: impl FnOnce() -> T + Send + 'static,
    ) -> (T, Duration, Vec<u32>) {
        let (sender, receiver) = std::sync::mpsc::channel();
        let started = Instant::now();
        std::thread::spawn(move || {
            let result = call();
            let _ = sender.send((result, SPAWNED.with(|pids| pids.take())));
        });
        let (result, pids) = receiver.recv_timeout(SHORT_DEADLINE + MARGIN).unwrap_or_else(|_| {
            panic!(
                "Git was still waited for {:?} after a {SHORT_DEADLINE:?} deadline",
                started.elapsed()
            )
        });
        (result, started.elapsed(), pids)
    }

    /// The checks every deadline test makes: the call failed with
    /// [`GitError::TimedOut`] naming one of `commands`, not before its
    /// deadline, it started Git, and every Git child it started is gone.
    fn assert_stopped_at_deadline<T: std::fmt::Debug>(
        outcome: (Result<T, GitError>, Duration, Vec<u32>),
        commands: &[&str],
    ) {
        let (result, elapsed, pids) = outcome;
        match result {
            Err(GitError::TimedOut { command, deadline }) => {
                assert!(commands.contains(&command.as_str()), "{command}");
                assert_eq!(deadline, SHORT_DEADLINE);
            }
            other => panic!("expected a timeout, got {other:?}"),
        }
        assert!(elapsed >= SHORT_DEADLINE, "returned after {elapsed:?}");
        assert!(!pids.is_empty(), "vacuity: no Git child was started");
        let left: Vec<u32> = pids.into_iter().filter(|pid| exists(*pid)).collect();
        assert!(left.is_empty(), "Git children left behind: {left:?}");
    }

    /// `run` kills, reaps and reports a Git command that outlives its
    /// deadline (SESSEND-AREQ1).
    #[test]
    fn run_stops_git_at_its_deadline() {
        let repo = blocking_repository();
        let path = repo.path().to_path_buf();
        let outcome =
            spawned(move || run_within(&path, &["rev-parse", "HEAD"], None, SHORT_DEADLINE));
        assert_stopped_at_deadline(outcome, &["rev-parse"]);
    }

    /// The same with input Git never reads: more than a pipe holds, so the
    /// writer thread is blocked on a full pipe when the deadline passes,
    /// and must still end.
    #[test]
    fn run_with_unread_input_stops_git_at_its_deadline() {
        let repo = blocking_repository();
        let path = repo.path().to_path_buf();
        let input = "0".repeat(40).repeat(1 << 15).into_bytes();
        let outcome = spawned(move || {
            run_within(
                &path,
                &["cat-file", "--batch-check"],
                Some(&input),
                SHORT_DEADLINE,
            )
        });
        assert_stopped_at_deadline(outcome, &["cat-file"]);
    }

    /// `patch_ids` stops both commands of its pipeline at the deadline.
    #[test]
    fn patch_ids_stops_git_at_its_deadline() {
        let repo = blocking_repository();
        let path = repo.path().to_path_buf();
        let sha = "1".repeat(40);
        let outcome = spawned(move || patch_ids_within(&path, &[&sha], SHORT_DEADLINE));
        assert_stopped_at_deadline(outcome, &["diff-tree", "patch-id"]);
    }

    /// `diff_patch_id` stops both commands of its pipeline at the deadline.
    #[test]
    fn diff_patch_id_stops_git_at_its_deadline() {
        let repo = blocking_repository();
        let path = repo.path().to_path_buf();
        let (from, to) = ("1".repeat(40), "2".repeat(40));
        let outcome = spawned(move || diff_patch_id_within(&path, &from, &to, SHORT_DEADLINE));
        assert_stopped_at_deadline(outcome, &["diff-tree", "patch-id"]);
    }
}

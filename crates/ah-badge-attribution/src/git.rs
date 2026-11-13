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

use crate::identity::{
    RepoIdentity, canonicalize_remote, commit_message_digest, is_object_id, patch_id_digest,
};
use crate::paths::{
    INVENTORY_DOC_PATHSPECS, VENDORED_EXCLUDE_PATHSPECS, inventory_doc_exclusions,
    is_commit_doc_path,
};
use std::io::{ErrorKind, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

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
}

/// A hardened `git -C <repo>` command (see the module documentation).
fn command(repo: &Path) -> Command {
    let mut command = Command::new("git");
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
struct Output {
    stdout: String,
    status: std::process::ExitStatus,
    stderr: String,
}

fn run(repo: &Path, args: &[&str], stdin: Option<&[u8]>) -> Result<Output, GitError> {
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
    let mut child = retry_transient(|| command.spawn(), std::thread::sleep).map_err(io)?;
    // rev-list reads all of stdin before it prints, so writing first cannot
    // deadlock against a full stdout pipe. A write that fails (Git exited
    // early) is reported only if Git says it succeeded: otherwise Git's own
    // status and stderr say why, and either way the child is waited for.
    let wrote = match (stdin, child.stdin.take()) {
        (Some(input), Some(mut pipe)) => pipe.write_all(input),
        _ => Ok(()),
    };
    // Stdout and stderr are read on two threads rather than by
    // `Child::wait_with_output`, which reads both through poll(2) and
    // panics when poll fails with EAGAIN, as it does while the kernel is
    // short of memory: that aborted the `ah` wrapper (#679).
    // Shared with the reader thread, so a failed start keeps the pipe.
    let stderr = std::sync::Arc::new(std::sync::Mutex::new(child.stderr.take()));
    let stderr_reader = retry_transient(
        || {
            let stderr = std::sync::Arc::clone(&stderr);
            std::thread::Builder::new()
                .name("git-stderr".to_string())
                .spawn(move || read_all(stderr.lock().ok().and_then(|mut pipe| pipe.take())))
        },
        std::thread::sleep,
    );
    let stderr_reader = match stderr_reader {
        Ok(reader) => reader,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io(error));
        }
    };
    let stdout = read_all(child.stdout.take());
    let stderr = stderr_reader
        .join()
        .unwrap_or_else(|_| Err(std::io::Error::other("the stderr reader stopped")));
    let status = child.wait().map_err(io)?;
    if status.success() {
        wrote.map_err(io)?;
    }
    Ok(Output {
        stdout: String::from_utf8_lossy(&stdout.map_err(io)?).into_owned(),
        status,
        stderr: String::from_utf8_lossy(&stderr.map_err(io)?).trim().to_string(),
    })
}

/// All of `pipe`, if there is one.
fn read_all(pipe: Option<impl Read>) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut bytes)?;
    }
    Ok(bytes)
}

/// How many times a process or thread is started before a transient
/// failure is reported.
const START_ATTEMPTS: u32 = 6;

/// A fraction in [0, 1), different from call to call and process to process.
fn jitter() -> f64 {
    use std::hash::{BuildHasher, Hasher};
    let random = std::collections::hash_map::RandomState::new().build_hasher().finish();
    (random >> 11) as f64 / (1_u64 << 53) as f64
}

/// Whether `error` is one the system recovers from by itself: EAGAIN, out
/// of processes or threads for a moment, or ENOMEM.
fn transient(error: &std::io::Error) -> bool {
    matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::OutOfMemory)
}

/// Run `attempt` until it succeeds, fails for good, or has failed
/// transiently [`START_ATTEMPTS`] times, passing `pause` a jittered
/// exponential backoff (10 ms doubling, plus up to half again: under half a
/// second in all) between attempts (#679).
fn retry_transient<T>(
    mut attempt: impl FnMut() -> std::io::Result<T>,
    mut pause: impl FnMut(Duration),
) -> std::io::Result<T> {
    let mut failures = 0;
    loop {
        match attempt() {
            Err(error) if transient(&error) && failures + 1 < START_ATTEMPTS => {
                let base = Duration::from_millis(10) * 2_u32.pow(failures);
                pause(base + base.mul_f64(jitter() / 2.0));
                failures += 1;
            }
            outcome => return outcome,
        }
    }
}

/// Run a command that must succeed.
fn checked(repo: &Path, args: &[&str], stdin: Option<&[u8]>) -> Result<String, GitError> {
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
    // `origin` first, then the others by name: the choice must be stable so
    // the same repository always yields the same fingerprint.
    urls.sort_by(|(a, _), (b, _)| (a != "origin", a).cmp(&(b != "origin", b)));
    if let Some(remote) = urls.iter().find_map(|(_, url)| canonicalize_remote(url)) {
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
pub fn commit_stats(repo: &Path, sha: &str) -> Result<CommitStats, GitError> {
    if !is_object_id(sha) {
        return Err(GitError::Parse {
            command: "show".into(),
            detail: "not an object id".into(),
        });
    }
    let header = checked(
        repo,
        &[
            "show",
            "-s",
            "--no-show-signature",
            // The raw message (`%B`, subject and body) last, so the split
            // below leaves whatever it holds in one field.
            "--format=%H%x00%P%x00%aI%x00%ct%x00%B",
            sha,
            "--",
        ],
        None,
    )?;
    let fields: Vec<&str> = header.splitn(5, '\0').collect();
    let [id, parents, authored_at, committed_at, message] = fields.as_slice() else {
        return Err(GitError::Parse {
            command: "show".into(),
            detail: format!("{} header fields", fields.len()),
        });
    };
    let committed_at = committed_at.trim().parse::<i64>().map_err(|_| GitError::Parse {
        command: "show".into(),
        detail: "committer date".into(),
    })?;
    let parents: Vec<String> = parents.split_whitespace().map(str::to_string).collect();
    let mut stats = CommitStats {
        sha: id.trim().to_string(),
        parents,
        authored_at: authored_at.trim().to_string(),
        committed_at,
        lines_added: 0,
        lines_removed: 0,
        doc_lines_delta: 0,
        patch_id_sha256: None,
        message_digest_sha256: commit_message_digest(message),
    };
    // A merge has no patch of its own (see above): no patch id, so the
    // ledger never matches two merges by an empty change.
    if stats.parents.len() <= 1 {
        stats.patch_id_sha256 = patch_id(repo, sha)?;
    }
    let numstat = checked(
        repo,
        &[
            "diff-tree",
            "--no-commit-id",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=all",
            "-r",
            "-M",
            "--root",
            "--numstat",
            "-z",
            sha,
            "--",
        ],
        None,
    )?;
    let mut records = numstat.split('\0').filter(|part| !part.is_empty());
    while let Some(record) = records.next() {
        let mut columns = record.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) =
            (columns.next(), columns.next(), columns.next())
        else {
            return Err(GitError::Parse {
                command: "diff-tree".into(),
                detail: "numstat record".into(),
            });
        };
        // A rename prints an empty path, then the old and new paths as
        // separate NUL-terminated fields (`git diff --numstat -z`).
        let path = if path.is_empty() {
            let _old = records.next();
            records.next().unwrap_or_default()
        } else {
            path
        };
        let (Ok(added), Ok(removed)) = (added.parse::<u64>(), removed.parse::<u64>()) else {
            // `-` / `-`: a binary file, excluded from line counts.
            continue;
        };
        stats.lines_added = stats.lines_added.saturating_add(added);
        stats.lines_removed = stats.lines_removed.saturating_add(removed);
        if is_commit_doc_path(path) {
            let delta = i64::try_from(added).unwrap_or(i64::MAX)
                - i64::try_from(removed).unwrap_or(i64::MAX);
            stats.doc_lines_delta = stats.doc_lines_delta.saturating_add(delta);
        }
    }
    Ok(stats)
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
    let patch = checked(
        repo,
        &[
            "diff-tree",
            "--no-commit-id",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--ignore-submodules=all",
            "-r",
            "-M",
            "--root",
            "-p",
            sha,
            "--",
        ],
        None,
    )?;
    if patch.trim().is_empty() {
        return Ok(None);
    }
    // `patch-id` prints one short `<patch id> <commit id>` line once its
    // input ends, so writing the whole patch first cannot deadlock.
    let printed = checked(repo, &["patch-id", "--stable"], Some(patch.as_bytes()))?;
    let Some(id) = printed.split_whitespace().next().filter(|id| is_object_id(id)) else {
        return Err(GitError::Parse {
            command: "patch-id".into(),
            detail: "no patch id printed".into(),
        });
    };
    Ok(Some(patch_id_digest(id)))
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
        &["rev-list", &max_count, "--stdin"],
        Some(input.as_bytes()),
    )?;
    let mut commits = Vec::new();
    for sha in listing.lines().map(str::trim).filter(|sha| is_object_id(sha)) {
        let stats = commit_stats(repo, sha)?;
        if since.is_none_or(|since| stats.committed_at >= since) {
            commits.push(stats);
        }
    }
    commits.reverse();
    Ok(commits)
}

/// The commits a single traced Git command created: `HEAD`'s first-parent
/// chain, newest back to the first commit committed before `since` (the
/// command's start, Unix seconds), oldest first. A command that created no
/// commit (a fast-forward `git merge`, a failed `git commit`) yields none:
/// the commits `HEAD` moved onto were committed before the command ran.
pub fn commits_created_since(repo: &Path, since: i64) -> Result<Vec<CommitStats>, GitError> {
    let Some(head) = head(repo) else {
        return Ok(Vec::new());
    };
    let max_count = format!("--max-count={MAX_ATTRIBUTED_COMMITS}");
    let listing = checked(
        repo,
        &["rev-list", "--first-parent", &max_count, &head, "--"],
        None,
    )?;
    let mut commits = Vec::new();
    for sha in listing.lines().map(str::trim).filter(|sha| is_object_id(sha)) {
        let stats = commit_stats(repo, sha)?;
        if stats.committed_at < since {
            break;
        }
        commits.push(stats);
    }
    commits.reverse();
    Ok(commits)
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
mod transient_tests {
    use super::*;

    fn eagain() -> std::io::Error {
        std::io::Error::from_raw_os_error(11)
    }

    /// A start that fails with EAGAIN a few times, then succeeds, succeeds
    /// after a growing pause each time.
    #[test]
    fn a_start_failing_with_eagain_then_succeeding_succeeds() {
        let mut calls = 0;
        let mut pauses = Vec::new();
        let outcome = retry_transient(
            || {
                calls += 1;
                if calls <= 3 { Err(eagain()) } else { Ok(calls) }
            },
            |pause| pauses.push(pause),
        );
        assert_eq!(outcome.expect("the fourth attempt"), 4);
        assert_eq!(pauses.len(), 3, "{pauses:?}");
        assert!(
            pauses.windows(2).all(|pair| pair[0] < pair[1]),
            "backing off: {pauses:?}"
        );
        assert!(pauses[0] >= Duration::from_millis(10), "{pauses:?}");
    }

    /// A start that keeps failing with EAGAIN is reported as that error,
    /// after a bounded number of attempts.
    #[test]
    fn a_start_that_keeps_failing_is_reported() {
        let mut calls = 0;
        let mut pauses = Vec::new();
        let outcome: std::io::Result<()> = retry_transient(
            || {
                calls += 1;
                Err(eagain())
            },
            |pause| pauses.push(pause),
        );
        assert_eq!(
            outcome.expect_err("still failing").kind(),
            ErrorKind::WouldBlock
        );
        assert_eq!(calls, START_ATTEMPTS);
        assert!(
            pauses.iter().all(|pause| *pause <= Duration::from_millis(1500)),
            "{pauses:?}"
        );
    }

    /// Any other failure is reported at once.
    #[test]
    fn a_lasting_failure_is_not_retried() {
        let mut calls = 0;
        let outcome: std::io::Result<()> = retry_transient(
            || {
                calls += 1;
                Err(std::io::Error::from(ErrorKind::NotFound))
            },
            |_| panic!("no pause for a lasting failure"),
        );
        assert_eq!(outcome.expect_err("not found").kind(), ErrorKind::NotFound);
        assert_eq!(calls, 1);
    }
}

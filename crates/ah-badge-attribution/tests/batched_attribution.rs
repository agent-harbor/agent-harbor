// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The batched commit reads attribute exactly what the per-commit reads
//! did, in a number of Git processes that does not grow with the range.
//!
//! A session that fetches and merges a busy upstream used to have every
//! commit of its `start..end` range diffed and patch-id'd — four Git
//! processes per commit — before the ones committed before the session were
//! dropped (`issues/2026-11-13-badge-commit-attribution-spawns-four-git-processes-per-commit-of-a-fetched-range.org`).
//! This test builds that session for real: an upstream of hundreds of
//! commits made before the session, fetched and merged during it, around
//! session commits that cover every edge the attribution handles (empty,
//! root, merge, binary, rename, mode-only, non-UTF-8 text, messages that
//! need canonicalizing, an empty message, a commit with a skewed older
//! date). It checks two things:
//!
//! 1. **Equivalence.** [`git::range_commits`] and
//!    [`git::commits_created_since`] return exactly what the per-commit
//!    algorithm they replaced returns on the same repository. That
//!    algorithm is kept below, verbatim apart from its imports, as the
//!    test-only [`reference`] module: an oracle computed independently of
//!    the code under test, by the code that defined the expected output.
//!    One field is the exception, by design: the reference converted each
//!    patch lossily to UTF-8 before `git patch-id` hashed it, and the
//!    crate now relays the patch byte for byte
//!    (`issues/2026-11-13-badge-patch-ids-of-non-utf-8-patches-are-computed-from-a-lossily-converted-patch.org`).
//!    So the non-UTF-8 commit's patch id must instead equal what the real
//!    `git diff-tree ... -p <commit> | git patch-id --stable` pipeline
//!    prints ([`git_patch_id`]), and must differ from the reference's lossy
//!    id; every other commit, and every other field, must equal the
//!    reference exactly ([`expect_reference`]).
//! 2. **Process count.** Each call starts a small, fixed number of Git
//!    processes, while the reference starts four per listed commit.
//!
//! **Why a `PATH` shim counts the processes.** The crate starts Git by name
//! (`git` resolved on `PATH`). The test puts a directory first on `PATH`
//! whose `git` is a two-line shell script that appends its arguments to a
//! log and `exec`s the real Git. The shim is the only stand-in here, and it
//! changes nothing Git does: every command still runs the real Git on a real
//! repository. It is preferred over a counter in the crate's command builder
//! because it counts the processes that actually started, whatever code path
//! started them, and needs no test-only hook in production code. `PATH` is
//! process-wide, so this file holds a single test (its own test binary), and
//! counts are taken as the log's growth across one call. The shim is a POSIX
//! shell script, so the file is Unix-only; the equivalence it checks does not
//! depend on the platform.

#![cfg(unix)]

use ah_badge_attribution::{CommitStats, git, patch_id_digest};
use ah_process_output::{ReliableOutput, ReliableWaitWithOutput};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The per-commit algorithm the batched reads replaced, as it was, so the
/// test compares against its output rather than against expectations
/// re-derived by hand. Only the imports differ.
mod reference {
    use ah_badge_attribution::git::{GitError, MAX_ATTRIBUTED_COMMITS};
    use ah_badge_attribution::paths::is_commit_doc_path;
    use ah_badge_attribution::{CommitStats, commit_message_digest, is_object_id, patch_id_digest};
    use ah_process_output::ReliableWaitWithOutput;
    use std::io::Write;
    use std::path::Path;
    use std::process::{Command, Stdio};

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
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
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
        command
    }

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
        let mut child = ah_process_output::spawn(&mut command).map_err(io)?;
        let wrote = match (stdin, child.stdin.take()) {
            (Some(input), Some(mut pipe)) => pipe.write_all(input),
            _ => Ok(()),
        };
        let output = child.reliable_wait_with_output().map_err(io)?;
        if output.status.success() {
            wrote.map_err(io)?;
        }
        Ok(Output {
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            status: output.status,
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        })
    }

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

    fn head(repo: &Path) -> Option<String> {
        let output = run(
            repo,
            &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
            None,
        )
        .ok()?;
        let head = output.stdout.trim();
        (output.status.success() && is_object_id(head)).then(|| head.to_string())
    }

    pub fn commit_stats(repo: &Path, sha: &str) -> Result<CommitStats, GitError> {
        let header = checked(
            repo,
            &[
                "show",
                "-s",
                "--no-show-signature",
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
            let path = if path.is_empty() {
                let _old = records.next();
                records.next().unwrap_or_default()
            } else {
                path
            };
            let (Ok(added), Ok(removed)) = (added.parse::<u64>(), removed.parse::<u64>()) else {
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

    fn patch_id(repo: &Path, sha: &str) -> Result<Option<String>, GitError> {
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
        let printed = checked(repo, &["patch-id", "--stable"], Some(patch.as_bytes()))?;
        let Some(id) = printed.split_whitespace().next().filter(|id| is_object_id(id)) else {
            return Err(GitError::Parse {
                command: "patch-id".into(),
                detail: "no patch id printed".into(),
            });
        };
        Ok(Some(patch_id_digest(id)))
    }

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
}

const BEFORE: i64 = 1_700_000_000;
const SESSION_START: i64 = 1_700_100_000;
const DURING: i64 = 1_700_100_500;
/// Upstream commits made before the session and merged during it.
const UPSTREAM_COMMITS: usize = 300;
/// The most Git processes one batched call may start: the listing, the
/// metadata pass, the numstat pass, and the patch pass piped into
/// `patch-id` — plus `rev-parse HEAD` for a traced command.
const MAX_RANGE_SPAWNS: usize = 5;
const MAX_TRACE_SPAWNS: usize = 6;

/// Builds repositories with the real Git (not through the shim's log, which
/// is read only around the calls under test).
struct Sandbox {
    dir: tempfile::TempDir,
}

impl Sandbox {
    fn git(&self, repo: &Path, at: i64, args: &[&str]) -> String {
        let date = format!("@{at} +0000");
        let output = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["-c", "user.name=Session Agent"])
            .args(["-c", "user.email=agent@example.invalid"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date)
            .reliable_output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// Stage everything in `repo` and commit it at `at` with `message`
    /// stored verbatim (`--cleanup=verbatim`, so the reads, not Git's
    /// cleanup, canonicalize it); `extra` adds `git commit` options.
    fn commit(&self, repo: &Path, at: i64, message: &str, extra: &[&str]) -> String {
        self.git(repo, at, &["add", "-A"]);
        let message_file = self.dir.path().join("message");
        std::fs::write(&message_file, message).expect("message file");
        let message_path = message_file.to_string_lossy().into_owned();
        let mut args = vec!["commit", "-q", "--cleanup=verbatim", "-F", &message_path];
        args.extend_from_slice(extra);
        self.git(repo, at, &args);
        self.git(repo, at, &["rev-parse", "HEAD"])
    }

    fn write(&self, repo: &Path, file: &str, contents: impl AsRef<[u8]>) {
        let path = repo.join(file);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(path, contents).expect("write");
    }
}

/// The `git` shim: every invocation's arguments, one line each, in `log`.
struct Shim {
    log: PathBuf,
}

impl Shim {
    /// Install the shim first on this process's `PATH`.
    fn install(dir: &Path) -> Self {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let real = std::env::split_paths(&path)
            .map(|dir| dir.join("git"))
            .find(|candidate| candidate.is_file())
            .expect("a git on PATH");
        let bin = dir.join("shim-bin");
        std::fs::create_dir_all(&bin).expect("shim dir");
        let log = dir.join("git-spawns.log");
        std::fs::write(&log, "").expect("shim log");
        let script = bin.join("git");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
                log.display(),
                real.display()
            ),
        )
        .expect("shim script");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("shim mode");
        let mut dirs = vec![bin];
        dirs.extend(std::env::split_paths(&path));
        // Edition 2021: `set_var` is safe. This file is its own test binary
        // with one test, so no other thread reads `PATH` meanwhile.
        std::env::set_var("PATH", std::env::join_paths(dirs).expect("PATH"));
        Self { log }
    }

    fn lines(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .expect("shim log")
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// Run `call` and return its result and the Git commands it started.
    fn count<T>(&self, call: impl FnOnce() -> T) -> (T, Vec<String>) {
        let before = self.lines().len();
        let result = call();
        let started = self.lines().split_off(before);
        (result, started)
    }
}

/// What the real Git prints for `sha`'s patch, blinded as the badge records
/// it: `git diff-tree --no-commit-id -r -M --root -p <sha> -- | git patch-id
/// --stable`, the patch bytes relayed unchanged by this test.
fn git_patch_id(repo: &Path, sha: &str) -> String {
    let git = |args: &[&str]| {
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(repo)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        command
    };
    let patch = git(&[
        "diff-tree",
        "--no-commit-id",
        "-r",
        "-M",
        "--root",
        "-p",
        sha,
        "--",
    ])
    .reliable_output()
    .expect("diff-tree");
    assert!(patch.status.success(), "diff-tree failed");
    let mut id_command = git(&["patch-id", "--stable"]);
    id_command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = ah_process_output::spawn(&mut id_command).expect("spawn patch-id");
    {
        let mut stdin = child.stdin.take().expect("patch-id stdin");
        stdin.write_all(&patch.stdout).expect("write the patch");
    }
    let printed = child.reliable_wait_with_output().expect("patch-id");
    assert!(printed.status.success(), "patch-id failed");
    let printed = String::from_utf8(printed.stdout).expect("patch-id prints hex");
    patch_id_digest(printed.split_whitespace().next().expect("a patch id"))
}

/// Assert `batched` equals the reference's `per_commit` output, except that
/// the non-UTF-8 commit `latin1` (when listed) carries Git's own patch id
/// `git_id` where the reference carries its lossy one, which must differ.
/// Returns how many listed commits were `latin1`.
fn expect_reference(
    batched: &[CommitStats],
    mut per_commit: Vec<CommitStats>,
    latin1: &str,
    git_id: &str,
    context: &str,
) -> usize {
    let mut reconciled = 0;
    for (ours, theirs) in batched.iter().zip(per_commit.iter_mut()) {
        if ours.sha == latin1 && theirs.sha == latin1 {
            assert_eq!(
                ours.patch_id_sha256.as_deref(),
                Some(git_id),
                "{context}: the non-UTF-8 patch id is Git's"
            );
            assert_ne!(
                theirs.patch_id_sha256.as_deref(),
                Some(git_id),
                "{context}: the old lossy id differs from Git's"
            );
            theirs.patch_id_sha256 = ours.patch_id_sha256.clone();
            reconciled += 1;
        }
    }
    assert_eq!(batched, per_commit.as_slice(), "{context} differs");
    reconciled
}

fn shas(commits: &[CommitStats]) -> Vec<&str> {
    commits.iter().map(|commit| commit.sha.as_str()).collect()
}

// The test prints the process counts it measures (stderr, shown with
// `--no-capture` or on failure): they are the figures the issue records, and a
// test's own diagnostic output is not the product logging the lint polices.
#[allow(clippy::disallowed_methods)]
#[test]
fn batched_reads_match_the_per_commit_reads_in_a_constant_number_of_git_processes() {
    let sandbox = Sandbox {
        dir: tempfile::tempdir().expect("tempdir"),
    };
    let shim = Shim::install(sandbox.dir.path());

    // ── before the session: an upstream with a busy history ──
    let upstream = sandbox.dir.path().join("upstream");
    std::fs::create_dir_all(&upstream).expect("mkdir");
    sandbox.git(&upstream, BEFORE, &["init", "-q"]);
    sandbox.write(&upstream, "src/lib.rs", "fn a() {}\n");
    sandbox.commit(&upstream, BEFORE, "Start\n", &[]);
    let repo = sandbox.dir.path().join("work");
    sandbox.git(
        sandbox.dir.path(),
        BEFORE,
        &[
            "clone",
            "-q",
            upstream.to_str().expect("utf8"),
            repo.to_str().expect("utf8"),
        ],
    );
    for index in 0..UPSTREAM_COMMITS {
        let at = BEFORE + 10 + i64::try_from(index).expect("index");
        let file = if index % 7 == 0 {
            format!("docs/page{}.md", index % 13)
        } else {
            format!("src/up{}.rs", index % 17)
        };
        sandbox.write(
            &upstream,
            &file,
            format!("// upstream {index}\nfn u{index}() {{}}\n"),
        );
        sandbox.commit(&upstream, at, &format!("Upstream change {index}\n"), &[]);
    }

    let start_head = git::head(&repo).expect("start head");
    let start_tips = git::ref_tips(&repo).expect("start tips");

    // ── the session ──
    let mut at = DURING;
    let mut tick = || {
        at += 1;
        at
    };
    sandbox.write(&repo, "src/lib.rs", "fn a() {}\nfn b() {}\n\n");
    sandbox.commit(
        &repo,
        tick(),
        "\r\nAdd b  \r\n\r\n\r\nIt was missing.\t\r\n",
        &[],
    );
    sandbox.commit(
        &repo,
        tick(),
        "",
        &["--allow-empty", "--allow-empty-message"],
    );
    sandbox.write(&repo, "docs/guide.md", "# Guide\n\ntext\n");
    sandbox.commit(
        &repo,
        tick(),
        "Document it\n\nSigned-off-by: A <a@b.invalid>\n",
        &[],
    );
    sandbox.write(&repo, "assets/blob.bin", [0u8, 1, 2, 0, 255, 254]);
    sandbox.commit(&repo, tick(), "Add a binary\n", &[]);
    sandbox.write(
        &repo,
        "src/latin1.txt",
        b"caf\xe9 cr\xe8me\n\xff\xfe\n".as_slice(),
    );
    let latin1 = sandbox.commit(&repo, tick(), "Non-UTF-8 text\n", &[]);
    let latin1_id = git_patch_id(&repo, &latin1);
    std::fs::rename(repo.join("docs/guide.md"), repo.join("docs/moved.md")).expect("rename");
    sandbox.write(&repo, "docs/moved.md", "# Guide\n\ntext\nmore\n");
    sandbox.commit(&repo, tick(), "Move the guide\n", &[]);
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            repo.join("src/lib.rs"),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("chmod");
    }
    sandbox.commit(&repo, tick(), "Make it executable\n", &[]);
    // A root commit the session created on an orphan branch, merged in.
    sandbox.git(&repo, 0, &["checkout", "-q", "--orphan", "fresh"]);
    sandbox.git(&repo, 0, &["rm", "-rq", "--cached", "."]);
    for entry in std::fs::read_dir(&repo).expect("read work") {
        let entry = entry.expect("entry");
        if entry.file_name() != ".git" {
            let path = entry.path();
            if path.is_dir() {
                std::fs::remove_dir_all(path).expect("clear");
            } else {
                std::fs::remove_file(path).expect("clear");
            }
        }
    }
    sandbox.write(&repo, "fresh/README.md", "fresh\n");
    let root = sandbox.commit(&repo, tick(), "A fresh root\n", &[]);
    sandbox.git(&repo, 0, &["checkout", "-q", "-f", "main"]);
    let merged_root_at = tick();
    sandbox.git(
        &repo,
        merged_root_at,
        &[
            "merge",
            "-q",
            "--no-edit",
            "--allow-unrelated-histories",
            "fresh",
        ],
    );
    // A commit with a skewed clock: dated before the session, never the
    // session's; the commit after it is.
    sandbox.write(&repo, "src/skew.rs", "// skewed\n");
    let skewed = sandbox.commit(&repo, BEFORE + 5, "Skewed clock\n", &[]);
    sandbox.write(&repo, "src/after.rs", "// after the skew\n");
    sandbox.commit(&repo, tick(), "After the skew\n", &[]);
    // The busy upstream, fetched and merged.
    sandbox.git(&repo, tick(), &["fetch", "-q", "origin"]);
    let merge_upstream_at = tick();
    sandbox.git(
        &repo,
        merge_upstream_at,
        &["merge", "-q", "--no-edit", "origin/main"],
    );
    sandbox.write(&repo, "src/lib.rs", "fn a() {}\nfn c() {}\n");
    let end_head = sandbox.commit(&repo, tick(), "Replace b\n", &[]);

    // ── finalization: start..end ──
    let mut exclude = start_tips.clone();
    exclude.push(start_head.clone());
    let (batched, batched_spawns) = shim.count(|| {
        git::range_commits(&repo, &end_head, &exclude, Some(SESSION_START)).expect("batched range")
    });
    let (per_commit, per_commit_spawns) = shim.count(|| {
        reference::range_commits(&repo, &end_head, &exclude, Some(SESSION_START))
            .expect("reference range")
    });
    assert_eq!(
        expect_reference(
            &batched,
            per_commit,
            &latin1,
            &latin1_id,
            "the batched range"
        ),
        1,
        "the range holds the non-UTF-8 commit"
    );

    // Independent sanity checks on what both agree on.
    let listed = sandbox.git(
        &repo,
        0,
        &["rev-list", "--count", &end_head, "--not", &start_head],
    );
    let listed: usize = listed.parse().expect("count");
    assert!(
        listed > UPSTREAM_COMMITS,
        "the range holds the upstream: {listed}"
    );
    assert_eq!(
        batched.len(),
        12,
        "the session's commits: {:?}",
        shas(&batched)
    );
    assert!(batched.iter().all(|commit| commit.committed_at >= SESSION_START));
    assert!(!shas(&batched).contains(&skewed.as_str()), "skewed commit");
    assert!(
        shas(&batched).contains(&root.as_str()),
        "the session's root"
    );
    let root_stats = batched.iter().find(|commit| commit.sha == root).expect("root");
    assert!(root_stats.parents.is_empty());
    assert_eq!((root_stats.lines_added, root_stats.doc_lines_delta), (1, 1));
    let merges: Vec<&CommitStats> = batched.iter().filter(|c| c.parents.len() > 1).collect();
    assert_eq!(merges.len(), 2);
    assert!(
        merges.iter().all(|merge| (merge.lines_added, merge.lines_removed) == (0, 0)
            && merge.patch_id_sha256.is_none()
            && merge.message_digest_sha256.is_some())
    );
    let empty = &batched[1];
    assert_eq!(
        (
            empty.lines_added,
            &empty.patch_id_sha256,
            &empty.message_digest_sha256
        ),
        (0, &None, &None),
        "the empty commit with an empty message"
    );
    assert_eq!(
        batched[0].message_digest_sha256,
        ah_badge_attribution::commit_message_digest("Add b\n\nIt was missing.\n"),
        "the message is canonicalized"
    );
    assert_eq!(batched[3].lines_added, 0, "binary lines are not counted");
    assert!(batched[3].patch_id_sha256.is_some());
    assert_eq!(
        (batched[5].lines_added, batched[5].doc_lines_delta),
        (1, 1),
        "rename"
    );
    assert_eq!(batched[6].lines_added, 0, "mode-only change");
    assert!(batched[6].patch_id_sha256.is_some());

    eprintln!(
        "start..end over {listed} listed commits: batched {} git processes, per-commit {}",
        batched_spawns.len(),
        per_commit_spawns.len()
    );
    assert!(
        batched_spawns.len() <= MAX_RANGE_SPAWNS,
        "batched range started {} git processes: {batched_spawns:#?}",
        batched_spawns.len()
    );
    assert!(
        per_commit_spawns.len() > 4 * UPSTREAM_COMMITS,
        "the reference read each commit"
    );

    // ── the command trace: one traced command after a fast-forward ──
    // A fast-forward onto the whole upstream makes `HEAD`'s first-parent
    // chain hundreds of commits long; then the traced command commits.
    sandbox.git(&repo, 0, &["checkout", "-q", "-b", "traced", "origin/main"]);
    let command_start = DURING + 1_000;
    sandbox.write(&repo, "src/traced.rs", "// one\n");
    sandbox.commit(&repo, command_start, "Traced one\n", &[]);
    sandbox.write(&repo, "src/traced.rs", "// one\n// skewed\n");
    sandbox.commit(&repo, command_start - 2_000, "Traced skew\n", &[]);
    sandbox.write(&repo, "src/traced.rs", "// one\n// skewed\n// two\n");
    let traced_last = sandbox.commit(&repo, command_start + 1, "Traced two\n", &[]);

    for since in [command_start, command_start + 1, command_start + 2, 0] {
        let (batched, batched_spawns) =
            shim.count(|| git::commits_created_since(&repo, since).expect("batched trace"));
        let (per_commit, per_commit_spawns) =
            shim.count(|| reference::commits_created_since(&repo, since).expect("reference trace"));
        expect_reference(
            &batched,
            per_commit,
            &latin1,
            &latin1_id,
            &format!("the batched trace (since {since})"),
        );
        eprintln!(
            "trace since {since}: {} commits, batched {} git processes, per-commit {}",
            batched.len(),
            batched_spawns.len(),
            per_commit_spawns.len()
        );
        assert!(
            batched_spawns.len() <= MAX_TRACE_SPAWNS,
            "batched trace started {} git processes: {batched_spawns:#?}",
            batched_spawns.len()
        );
        if since > 0 {
            // The listing itself is bounded by the command's start.
            let listing = batched_spawns
                .iter()
                .find(|line| line.contains("rev-list"))
                .expect("a rev-list");
            assert!(listing.contains(&format!("--max-age={since}")), "{listing}");
        }
        match since {
            // The skewed commit stops the walk: only the newest is created.
            s if s == command_start || s == command_start + 1 => {
                assert_eq!(shas(&batched), vec![traced_last.as_str()]);
            }
            s if s == command_start + 2 => assert!(batched.is_empty()),
            // No bound: the whole first-parent chain, capped.
            _ => assert!(batched.len() > UPSTREAM_COMMITS),
        }
    }

    // One commit read on its own, as the other callers do, agrees too.
    for sha in [&root, &skewed, &end_head, &traced_last, &latin1] {
        let reconciled = expect_reference(
            &[git::commit_stats(&repo, sha).expect("batched one")],
            vec![reference::commit_stats(&repo, sha).expect("reference one")],
            &latin1,
            &latin1_id,
            "one commit",
        );
        assert_eq!(reconciled, usize::from(*sha == latin1));
    }
}

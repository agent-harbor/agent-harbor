// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Badge attribution against real Git repositories.
//!
//! No mocks: every test builds real repositories in a temporary directory
//! with the system `git` and reads them back through the crate's hardened
//! plumbing. Commit dates are set explicitly (`GIT_AUTHOR_DATE` /
//! `GIT_COMMITTER_DATE`) so "before the session" and "during the session" are
//! deterministic instead of depending on wall-clock seconds.
//!
//! Each test writes its git transcript to a log file under the temporary
//! directory and prints the path only on failure.

use ah_badge_attribution::{
    RangeBaseline, RepoFingerprints, finalize_repository, git, is_fingerprint, patch_id_digest,
};
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::SessionEvent;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A temporary directory with a transcript log of every git command run.
struct Sandbox {
    dir: tempfile::TempDir,
    log: PathBuf,
}

impl Sandbox {
    fn new(test: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = dir.path().join(format!("{test}.log"));
        std::fs::write(&log, "").expect("log");
        Self { dir, log }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Run git in `repo` with commits dated `at` (Unix seconds).
    fn git_at(&self, repo: &Path, at: i64, args: &[&str]) -> String {
        let date = format!("@{at} +0000");
        let output = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args([
                "-c",
                "user.name=Session Agent",
                "-c",
                "user.email=agent@example.invalid",
            ])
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
        let transcript = format!(
            "$ git {}\n{}{}\n",
            args.join(" "),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let mut log = std::fs::read_to_string(&self.log).unwrap_or_default();
        log.push_str(&transcript);
        std::fs::write(&self.log, log).expect("append log");
        assert!(
            output.status.success(),
            "git {args:?} failed; log: {} ({} bytes)",
            self.log.display(),
            std::fs::metadata(&self.log).map(|m| m.len()).unwrap_or(0)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn init(&self, name: &str) -> PathBuf {
        let repo = self.path(name);
        std::fs::create_dir_all(&repo).expect("mkdir");
        self.git_at(&repo, 0, &["init", "-q"]);
        repo
    }

    fn commit_file(&self, repo: &Path, at: i64, file: &str, contents: &str) -> String {
        let path = repo.join(file);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&path, contents).expect("write");
        self.git_at(repo, at, &["add", "-A"]);
        self.git_at(
            repo,
            at,
            &[
                "commit",
                "-q",
                "-m",
                &format!("private message about {file}"),
            ],
        );
        self.git_at(repo, at, &["rev-parse", "HEAD"])
    }
}

const BEFORE: i64 = 1_700_000_000;
const SESSION_START: i64 = 1_700_100_000;
const DURING: i64 = 1_700_100_500;

fn commits(events: &[SessionEvent]) -> Vec<(String, u64, u64, i64)> {
    events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::SessionGitCommitAttributed(e) => Some((
                String::from_utf8_lossy(&e.commit_sha).into_owned(),
                e.lines_added,
                e.lines_removed,
                e.doc_lines_delta,
            )),
            _ => None,
        })
        .collect()
}

#[test]
fn ssh_and_https_remotes_of_one_repository_share_a_fingerprint() {
    let sandbox = Sandbox::new("ssh_and_https");
    let ssh = sandbox.init("ssh");
    sandbox.git_at(
        &ssh,
        0,
        &["remote", "add", "origin", "git@github.com:Acme/Widgets.git"],
    );
    let https = sandbox.init("https");
    sandbox.git_at(
        &https,
        0,
        &["remote", "add", "origin", "https://github.com/acme/widgets"],
    );
    // A different `upstream` must not change the choice: `origin` wins.
    sandbox.git_at(
        &https,
        0,
        &["remote", "add", "aaa", "https://example.com/other/repo"],
    );

    let a = RepoFingerprints::of(&ssh, None).expect("ssh identity");
    let b = RepoFingerprints::of(&https, None).expect("https identity");
    assert_eq!(a, b);
    assert!(is_fingerprint(&a.repo) && is_fingerprint(&a.project));
    assert!(!a.repo.contains("widgets"));
}

#[test]
fn a_repository_without_a_remote_is_identified_by_its_root_commit() {
    let sandbox = Sandbox::new("root_commit");
    let original = sandbox.init("original");
    assert_eq!(
        RepoFingerprints::of(&original, None),
        None,
        "unborn, no remote"
    );
    sandbox.commit_file(&original, BEFORE, "a.txt", "one\n");
    let clone = sandbox.path("clone");
    sandbox.git_at(
        sandbox.dir.path(),
        0,
        &[
            "clone",
            "-q",
            original.to_str().expect("utf8"),
            clone.to_str().expect("utf8"),
        ],
    );
    // The clone's `origin` is a local path, which has no canonical form, so
    // both fall back to the shared root commit.
    let a = RepoFingerprints::of(&original, None).expect("original");
    let b = RepoFingerprints::of(&clone, None).expect("clone");
    assert_eq!(a.repo, b.repo);
}

#[test]
fn workspace_root_repository_is_the_project_of_its_members() {
    let sandbox = Sandbox::new("project");
    let root = sandbox.init("workspace");
    sandbox.git_at(
        &root,
        0,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/workspace",
        ],
    );
    let member = root.join("member");
    std::fs::create_dir_all(&member).expect("mkdir");
    sandbox.git_at(&member, 0, &["init", "-q"]);
    sandbox.git_at(
        &member,
        0,
        &["remote", "add", "origin", "https://github.com/acme/member"],
    );
    let in_project = RepoFingerprints::of(&member, Some(&root)).expect("member");
    let alone = RepoFingerprints::of(&member, None).expect("member alone");
    let root_fps = RepoFingerprints::of(&root, Some(&root)).expect("root");
    assert_eq!(in_project.repo, alone.repo);
    assert_eq!(in_project.project, root_fps.project);
    assert_ne!(in_project.project, alone.project);
}

#[test]
fn range_excludes_pre_existing_and_fetched_history_and_counts_lines() {
    let sandbox = Sandbox::new("range");
    let upstream = sandbox.init("upstream");
    sandbox.commit_file(&upstream, BEFORE, "src/lib.rs", "fn a() {}\n");
    let repo = sandbox.path("work");
    sandbox.git_at(
        sandbox.dir.path(),
        0,
        &[
            "clone",
            "-q",
            upstream.to_str().expect("utf8"),
            repo.to_str().expect("utf8"),
        ],
    );
    // Pre-existing local history on another branch, merged during the
    // session: never attributed even though it is in `start..end`.
    sandbox.git_at(&repo, BEFORE, &["checkout", "-q", "-b", "old-topic"]);
    let old = sandbox.commit_file(&repo, BEFORE + 10, "old.txt", "old\n");
    sandbox.git_at(&repo, BEFORE, &["checkout", "-q", "main"]);
    // Upstream work committed before the session, fetched during it.
    let fetched = sandbox.commit_file(&upstream, BEFORE + 20, "src/up.rs", "fn up() {}\n");

    let start_head = git::head(&repo).expect("start head");
    let start_tips = git::ref_tips(&repo).expect("tips");
    assert!(start_tips.contains(&old));

    // ── the session ──
    let first = sandbox.commit_file(&repo, DURING, "src/lib.rs", "fn a() {}\nfn b() {}\n\n");
    let docs = sandbox.commit_file(&repo, DURING + 1, "docs/guide.md", "# Guide\n\ntext\n");
    sandbox.git_at(&repo, DURING + 2, &["fetch", "-q", "origin"]);
    sandbox.git_at(
        &repo,
        DURING + 3,
        &["merge", "-q", "--no-edit", "origin/main"],
    );
    let merge = git::head(&repo).expect("merge head");
    sandbox.git_at(
        &repo,
        DURING + 4,
        &["merge", "-q", "--no-edit", "old-topic"],
    );
    let merge_old = git::head(&repo).expect("second merge");
    std::fs::write(repo.join("blob.bin"), [0u8, 1, 2, 0, 255]).expect("binary");
    std::fs::rename(repo.join("docs/guide.md"), repo.join("docs/renamed.md")).expect("rename");
    std::fs::write(repo.join("docs/renamed.md"), "# Guide\n\ntext\nmore\n").expect("edit");
    sandbox.git_at(&repo, DURING + 5, &["add", "-A"]);
    sandbox.git_at(
        &repo,
        DURING + 5,
        &["commit", "-q", "-m", "binary and rename"],
    );
    let last = git::head(&repo).expect("end head");
    let end_tree = sandbox.git_at(&repo, 0, &["rev-parse", "HEAD^{tree}"]);

    let baseline = RangeBaseline {
        start_head: Some(&start_head),
        start_tips: &start_tips,
        started_at: Some(SESSION_START),
    };
    let events = finalize_repository(
        "ses-range",
        &repo,
        None,
        Some(&baseline),
        Some(&last),
        Some(&end_tree),
        DURING as u64 + 10,
    )
    .expect("finalize");
    let attributed = commits(&events);
    let shas: Vec<&str> = attributed.iter().map(|(sha, ..)| sha.as_str()).collect();
    assert_eq!(
        shas,
        vec![
            first.as_str(),
            docs.as_str(),
            merge.as_str(),
            merge_old.as_str(),
            last.as_str()
        ]
    );
    assert!(!shas.contains(&old.as_str()), "pre-existing branch commit");
    assert!(!shas.contains(&fetched.as_str()), "fetched external commit");
    assert!(!shas.contains(&start_head.as_str()), "launch HEAD");
    // first: +2 lines (one blank counts: numstat counts lines), -0.
    assert_eq!(attributed[0].1, 2);
    assert_eq!(attributed[0].2, 0);
    assert_eq!(attributed[0].3, 0);
    // docs: three added lines, all documentation.
    assert_eq!(
        (attributed[1].1, attributed[1].2, attributed[1].3),
        (3, 0, 3)
    );
    // merges count zero lines.
    assert_eq!((attributed[2].1, attributed[2].2), (0, 0));
    assert_eq!((attributed[3].1, attributed[3].2), (0, 0));
    // binary excluded; the rename counts only its one added line.
    assert_eq!(
        (attributed[4].1, attributed[4].2, attributed[4].3),
        (1, 0, 1)
    );

    let inventory = events
        .iter()
        .find_map(|event| match event {
            SessionEvent::SessionRepoInventorySample(e) => Some(e.clone()),
            _ => None,
        })
        .expect("inventory sample");
    // src/lib.rs: 2 non-blank, src/up.rs: 1, old.txt: 1; docs/renamed.md: 3.
    assert_eq!(inventory.tracked_code_loc, 4);
    assert_eq!(inventory.tracked_doc_loc, 3);
    // No test catalog or runner reported a count: the sample says unknown,
    // and its JSON carries no `tracked_test_count` (absent, not 0).
    assert_eq!(inventory.tracked_test_count, None);
    let sample_json = serde_json::to_value(&inventory).expect("inventory json");
    assert!(
        sample_json.get("tracked_test_count").is_none(),
        "unknown test count must not serialize as a number: {sample_json}"
    );

    // No raw names anywhere in the encoded frames.
    for event in &events {
        let json = serde_json::to_string(event).expect("json");
        for secret in [
            "upstream",
            "work",
            "lib.rs",
            "guide",
            "private message",
            "Session Agent",
            "main",
        ] {
            assert!(!json.contains(secret), "{secret} leaked in {json}");
        }
    }
}

#[test]
fn a_repository_that_appeared_during_the_session_attributes_no_range() {
    let sandbox = Sandbox::new("appeared");
    let repo = sandbox.init("cloned");
    sandbox.git_at(
        &repo,
        0,
        &["remote", "add", "origin", "https://github.com/acme/cloned"],
    );
    let head = sandbox.commit_file(&repo, DURING, "a.rs", "fn a() {}\n");
    let tree = sandbox.git_at(&repo, 0, &["rev-parse", "HEAD^{tree}"]);
    let events = finalize_repository("ses", &repo, None, None, Some(&head), Some(&tree), 1)
        .expect("finalize");
    assert!(commits(&events).is_empty());
    assert_eq!(events.len(), 1, "inventory only");
}

#[test]
fn unborn_at_launch_attributes_every_commit_of_the_session() {
    let sandbox = Sandbox::new("unborn");
    let repo = sandbox.init("fresh");
    let start_tips = git::ref_tips(&repo).expect("tips");
    assert!(start_tips.is_empty());
    let one = sandbox.commit_file(&repo, DURING, "a.rs", "fn a() {}\n");
    let two = sandbox.commit_file(&repo, DURING + 1, "b.rs", "fn b() {}\n");
    let baseline = RangeBaseline {
        start_head: None,
        start_tips: &start_tips,
        started_at: Some(SESSION_START),
    };
    let events = finalize_repository("ses", &repo, None, Some(&baseline), Some(&two), None, 1)
        .expect("finalize");
    let shas: Vec<String> = commits(&events).into_iter().map(|(sha, ..)| sha).collect();
    assert_eq!(shas, vec![one, two]);
}

#[test]
fn commits_created_since_stops_at_history_older_than_the_command() {
    let sandbox = Sandbox::new("since");
    let repo = sandbox.init("repo");
    sandbox.commit_file(&repo, BEFORE, "a.rs", "a\n");
    let topic_old = {
        sandbox.git_at(&repo, BEFORE, &["checkout", "-q", "-b", "topic"]);
        let sha = sandbox.commit_file(&repo, BEFORE + 1, "t.rs", "t\n");
        sandbox.git_at(&repo, BEFORE, &["checkout", "-q", "main"]);
        sha
    };
    // A fast-forward merge creates nothing.
    sandbox.git_at(&repo, DURING, &["merge", "-q", "--ff-only", "topic"]);
    assert!(git::commits_created_since(&repo, DURING).expect("ff").is_empty());
    assert_eq!(git::head(&repo).as_deref(), Some(topic_old.as_str()));
    // Two commits and a cherry-pick during the command window.
    let c1 = sandbox.commit_file(&repo, DURING + 1, "b.rs", "b\n");
    let c2 = sandbox.commit_file(&repo, DURING + 2, "c.rs", "c\nc\n");
    let created = git::commits_created_since(&repo, DURING + 1).expect("created");
    let shas: Vec<&str> = created.iter().map(|c| c.sha.as_str()).collect();
    assert_eq!(shas, vec![c1.as_str(), c2.as_str()]);
    assert_eq!(created[1].lines_added, 2);
}

#[test]
fn inventory_counts_lines_skips_vendored_trees_and_leaves_tests_unknown() {
    let sandbox = Sandbox::new("inventory");
    let repo = sandbox.init("inv");
    std::fs::create_dir_all(repo.join("src")).expect("mkdir");
    std::fs::create_dir_all(repo.join("vendor/dep")).expect("mkdir");
    std::fs::create_dir_all(repo.join("milestones")).expect("mkdir");
    std::fs::write(
        repo.join("src/lib.rs"),
        "#[test]\nfn a() {}\n\n#[tokio::test]\nasync fn b() {}\n",
    )
    .expect("write");
    std::fs::write(repo.join("src/t.py"), "def test_x():\n    pass\n").expect("write");
    std::fs::write(repo.join("vendor/dep/lib.rs"), "#[test]\nfn v() {}\n").expect("write");
    std::fs::write(repo.join("milestones/plan.txt"), "one\ntwo\n").expect("write");
    std::fs::write(repo.join("NOTES.org"), "* note\n").expect("write");
    sandbox.git_at(&repo, DURING, &["add", "-A"]);
    sandbox.git_at(&repo, DURING, &["commit", "-q", "-m", "x"]);
    let tree = sandbox.git_at(&repo, 0, &["rev-parse", "HEAD^{tree}"]);
    let inventory = git::inventory(&repo, &tree).expect("inventory");
    assert_eq!(inventory.code_loc, 6, "src only; vendor excluded");
    assert_eq!(inventory.doc_loc, 3, "milestones/ and *.org");
    // The tree declares three tests, but no test catalog or test runner
    // reported a count, so the count is unknown, not three (a guess from the
    // source text) and not zero.
    assert_eq!(inventory.test_count, None, "no reported count: unknown");
}

/// The blinded patch id the per-user ledger deduplicates rebases and
/// cherry-picks on (`specs/Public-Telemetry-Badges.md` § "Commit & PR
/// Deduplication Ledger"): a change replayed onto another parent keeps its
/// patch id while its commit id changes; a different change, a merge and an
/// empty commit do not share it.
/// What `git patch-id --stable` prints for `sha`'s patch as Git writes it
/// (`git diff-tree --no-commit-id -r -M --root -p <sha> -- | git patch-id
/// --stable`), with the patch bytes first passed through `convert`, then
/// blinded as the badge records it ([`patch_id_digest`]). Computed here with
/// the real Git, independently of the crate's relay.
fn git_patch_id(repo: &Path, sha: &str, convert: impl FnOnce(Vec<u8>) -> Vec<u8>) -> String {
    use ah_process_output::ReliableWaitWithOutput;
    use std::io::Write;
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
        stdin.write_all(&convert(patch.stdout)).expect("write the patch");
    }
    let printed = child.reliable_wait_with_output().expect("patch-id");
    assert!(printed.status.success(), "patch-id failed");
    let printed = String::from_utf8(printed.stdout).expect("patch-id prints hex");
    let id = printed.split_whitespace().next().expect("a patch id");
    patch_id_digest(id)
}

/// The patch reaches `git patch-id` byte for byte: two changes that differ
/// only in bytes that are not UTF-8 get different ids, each the one Git
/// computes for the commit. A lossy UTF-8 conversion (what the badge did
/// before 2026-11-14) maps both to U+FFFD and so gave them one id; that is
/// checked too, so the test shows the difference it guards.
#[test]
fn non_utf8_changes_differing_only_in_their_invalid_bytes_get_different_patch_ids() {
    let sandbox = Sandbox::new("non_utf8_patch_ids");
    let mut ids = Vec::new();
    let mut lossy_ids = Vec::new();
    for (name, contents) in [("e9", b"caf\xe9 cr\xe8me\n"), ("e8", b"caf\xe8 cr\xe8me\n")] {
        let repo = sandbox.init(name);
        std::fs::write(repo.join("latin1.txt"), contents).expect("write");
        sandbox.git_at(&repo, 1_000, &["add", "-A"]);
        sandbox.git_at(&repo, 1_000, &["commit", "-q", "-m", "latin-1 text"]);
        let sha = sandbox.git_at(&repo, 1_000, &["rev-parse", "HEAD"]);
        let id = git::commit_stats(&repo, &sha)
            .expect("stats")
            .patch_id_sha256
            .expect("a change has a patch id");
        assert_eq!(
            git::patch_id(&repo, &sha).expect("patch id").as_deref(),
            Some(id.as_str())
        );
        assert_eq!(id, git_patch_id(&repo, &sha, |patch| patch), "Git's own id");
        lossy_ids.push(git_patch_id(&repo, &sha, |patch| {
            String::from_utf8_lossy(&patch).into_owned().into_bytes()
        }));
        ids.push(id);
    }
    assert_ne!(ids[0], ids[1], "the invalid bytes are part of the change");
    assert_eq!(
        lossy_ids[0], lossy_ids[1],
        "a lossy conversion would have merged them"
    );
}

#[test]
fn rebased_and_cherry_picked_commits_keep_their_patch_id() {
    let sandbox = Sandbox::new("rebased_and_cherry_picked_commits_keep_their_patch_id");
    let repo = sandbox.init("repo");
    sandbox.commit_file(&repo, 1_000, "base.txt", "base\n");
    sandbox.git_at(&repo, 1_000, &["checkout", "-q", "-b", "feature"]);
    let original = sandbox.commit_file(&repo, 2_000, "lib.rs", "fn a() {}\nfn b() {}\n");
    sandbox.git_at(&repo, 2_000, &["checkout", "-q", "main"]);
    sandbox.commit_file(&repo, 3_000, "other.txt", "upstream moved on\n");
    // Rebase the feature onto the new main: same change, new parent.
    sandbox.git_at(&repo, 4_000, &["checkout", "-q", "feature"]);
    sandbox.git_at(&repo, 4_000, &["rebase", "-q", "main"]);
    let rebased = sandbox.git_at(&repo, 4_000, &["rev-parse", "HEAD"]);
    assert_ne!(original, rebased, "a rebase changes the commit id");

    let original_stats = git::commit_stats(&repo, &original).expect("original stats");
    let rebased_stats = git::commit_stats(&repo, &rebased).expect("rebased stats");
    let patch = original_stats.patch_id_sha256.clone().expect("a change has a patch id");
    assert!(is_fingerprint(&patch), "64 lowercase hex: {patch}");
    assert_eq!(
        rebased_stats.patch_id_sha256.as_deref(),
        Some(patch.as_str())
    );
    assert_eq!(
        (rebased_stats.lines_added, rebased_stats.lines_removed),
        (original_stats.lines_added, original_stats.lines_removed)
    );

    // A cherry-pick onto another branch keeps it too.
    sandbox.git_at(&repo, 5_000, &["checkout", "-q", "-b", "picked", "main"]);
    sandbox.git_at(&repo, 5_000, &["cherry-pick", &original]);
    let picked = sandbox.git_at(&repo, 5_000, &["rev-parse", "HEAD"]);
    let picked_stats = git::commit_stats(&repo, &picked).expect("picked stats");
    assert_ne!(picked, original);
    assert_eq!(
        picked_stats.patch_id_sha256.as_deref(),
        Some(patch.as_str())
    );

    // A different change has a different id.
    let other = sandbox.commit_file(&repo, 6_000, "lib.rs", "fn a() {}\nfn c() {}\n");
    let other_stats = git::commit_stats(&repo, &other).expect("other stats");
    assert_ne!(other_stats.patch_id_sha256.as_deref(), Some(patch.as_str()));

    // A merge and an empty commit have none.
    sandbox.git_at(&repo, 6_500, &["checkout", "-q", "-b", "side", "main"]);
    sandbox.commit_file(&repo, 6_500, "side.txt", "side\n");
    sandbox.git_at(&repo, 7_000, &["checkout", "-q", "picked"]);
    sandbox.git_at(
        &repo,
        7_000,
        &["merge", "-q", "--no-ff", "-m", "merge", "side"],
    );
    let merge = sandbox.git_at(&repo, 7_000, &["rev-parse", "HEAD"]);
    assert_eq!(
        git::commit_stats(&repo, &merge).expect("merge").patch_id_sha256,
        None
    );
    sandbox.git_at(
        &repo,
        8_000,
        &["commit", "-q", "--allow-empty", "-m", "empty"],
    );
    let empty = sandbox.git_at(&repo, 8_000, &["rev-parse", "HEAD"]);
    assert_eq!(
        git::commit_stats(&repo, &empty).expect("empty").patch_id_sha256,
        None
    );

    // The commit's events are the commit, in the layout older builds
    // decode, then its patch id as the digest, never the raw `git patch-id`
    // output (`specs/Live-Upgrades.md` LU-AREQ7).
    let fingerprints = RepoFingerprints {
        repo: "a".repeat(64),
        project: "b".repeat(64),
    };
    let events = ah_badge_attribution::commit_events("ses", &fingerprints, &rebased_stats, 4_000);
    let [
        SessionEvent::SessionGitCommitAttributed(commit),
        SessionEvent::SessionGitCommitPatchId(patch_id),
        SessionEvent::SessionGitCommitMessageDigest(_),
    ] = events.as_slice()
    else {
        panic!("a commit event, then its patch id and message digest: {events:?}");
    };
    assert_eq!(patch_id.commit_sha, commit.commit_sha);
    assert_eq!(patch_id.repo_fingerprint, commit.repo_fingerprint);
    assert_eq!(patch_id.patch_id_sha256, patch.as_bytes());
    let merge_stats = git::commit_stats(&repo, &merge).expect("merge");
    let merge_events =
        ah_badge_attribution::commit_events("ses", &fingerprints, &merge_stats, 4_000);
    assert!(
        matches!(
            merge_events.as_slice(),
            [
                SessionEvent::SessionGitCommitAttributed(_),
                SessionEvent::SessionGitCommitMessageDigest(_)
            ]
        ),
        "a commit without a patch has no patch id event: {merge_events:?}"
    );
}

/// The private message digest the ledger matches commits without a patch
/// id by (`specs/Public-Telemetry-Badges.md` § "Commit & PR Deduplication
/// Ledger", "Commits without a patch id"), read from real commits: a
/// message written with CRLF endings, trailing whitespace and extra blank
/// lines (kept verbatim by `--cleanup=verbatim`) has the digest of its
/// canonical form; a rebase that re-creates a merge (`--rebase-merges`)
/// keeps the merge's digest though neither has a patch id; another message,
/// or the same with a trailer added, has another; an empty message has
/// none; and the producers' events carry the digest in their own event,
/// after the commit and patch id, never the message.
#[test]
fn commit_message_digests_from_real_commits() {
    let sandbox = Sandbox::new("commit_message_digests_from_real_commits");
    let repo = sandbox.init("repo");
    sandbox.commit_file(&repo, 1_000, "base.txt", "base\n");
    let canonical = "Fix the parser\n\nIt dropped the last token.\n";
    let expected = ah_badge_attribution::commit_message_digest(canonical).expect("a digest");

    let commit_with_message = |at: i64, file: &str, message: &str, extra: &[&str]| {
        std::fs::write(repo.join(file), format!("{file} {at}\n")).expect("write");
        sandbox.git_at(&repo, at, &["add", "-A"]);
        let message_file = sandbox.path(&format!("message-{at}"));
        std::fs::write(&message_file, message).expect("message file");
        let message_path = message_file.to_string_lossy().into_owned();
        let mut args = vec!["commit", "-q", "-F", message_path.as_str()];
        args.extend_from_slice(extra);
        sandbox.git_at(&repo, at, &args);
        sandbox.git_at(&repo, at, &["rev-parse", "HEAD"])
    };
    let messy = commit_with_message(
        2_000,
        "lib.rs",
        "\r\nFix the parser  \r\n\r\n\r\nIt dropped the last token.\t\r\n\r\n",
        &["--cleanup=verbatim"],
    );
    let clean = commit_with_message(3_000, "lib2.rs", canonical, &[]);
    let trailer = commit_with_message(
        4_000,
        "lib3.rs",
        "Fix the parser\n\nIt dropped the last token.\n\nSigned-off-by: A <a@b.invalid>\n",
        &[],
    );
    let other = commit_with_message(5_000, "lib4.rs", "Fix the lexer\n", &[]);
    let unnamed = commit_with_message(6_000, "lib5.rs", "", &["--allow-empty-message"]);
    let digest = |sha: &str| git::commit_stats(&repo, sha).expect("stats").message_digest_sha256;
    assert_eq!(
        digest(&messy).as_deref(),
        Some(expected.as_str()),
        "normalized"
    );
    assert_eq!(digest(&clean).as_deref(), Some(expected.as_str()));
    assert_ne!(
        digest(&trailer).as_deref(),
        Some(expected.as_str()),
        "trailers are kept"
    );
    assert_ne!(digest(&other).as_deref(), Some(expected.as_str()));
    assert_eq!(digest(&unnamed), None, "an empty message has no digest");

    // A merge, then its re-creation by `git rebase --rebase-merges` onto a
    // moved base: another id, no patch id, the same message digest.
    sandbox.git_at(&repo, 7_000, &["checkout", "-q", "-b", "side", "HEAD~2"]);
    sandbox.commit_file(&repo, 7_000, "side.txt", "side\n");
    sandbox.git_at(&repo, 7_100, &["checkout", "-q", "-b", "topic", "main"]);
    sandbox.git_at(
        &repo,
        7_200,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Merge the side work",
            "side",
        ],
    );
    let merge = sandbox.git_at(&repo, 7_200, &["rev-parse", "HEAD"]);
    sandbox.git_at(&repo, 7_300, &["checkout", "-q", "main"]);
    sandbox.commit_file(&repo, 7_300, "upstream.txt", "upstream moved on\n");
    sandbox.git_at(&repo, 7_400, &["checkout", "-q", "topic"]);
    sandbox.git_at(&repo, 7_400, &["rebase", "-q", "--rebase-merges", "main"]);
    let recreated = sandbox.git_at(&repo, 7_400, &["rev-parse", "HEAD"]);
    assert_ne!(merge, recreated, "the rebase re-created the merge");
    let merge_stats = git::commit_stats(&repo, &merge).expect("merge");
    let recreated_stats = git::commit_stats(&repo, &recreated).expect("recreated");
    assert_eq!(recreated_stats.parents.len(), 2, "still a merge");
    assert_eq!(
        (
            merge_stats.patch_id_sha256.as_deref(),
            recreated_stats.patch_id_sha256.as_deref()
        ),
        (None, None)
    );
    assert!(merge_stats.message_digest_sha256.is_some());
    assert_eq!(
        merge_stats.message_digest_sha256,
        recreated_stats.message_digest_sha256
    );

    // The events: the digest in its own event, bound to the commit, and no
    // trace of the message anywhere.
    let fingerprints = RepoFingerprints {
        repo: "a".repeat(64),
        project: "b".repeat(64),
    };
    let clean_stats = git::commit_stats(&repo, &clean).expect("clean");
    let events = ah_badge_attribution::commit_events("ses", &fingerprints, &clean_stats, 9_000);
    let Some(SessionEvent::SessionGitCommitMessageDigest(event)) = events.last() else {
        panic!("the message digest event comes last: {events:?}");
    };
    assert_eq!(event.commit_sha, clean.as_bytes());
    assert_eq!(event.repo_fingerprint, fingerprints.repo.as_bytes());
    assert_eq!(event.message_digest_sha256, expected.as_bytes());
    assert_eq!(event.timestamp, 9_000);
    for event in &events {
        let json = serde_json::to_string(event).expect("json");
        assert!(
            !json.contains("parser") && !json.contains("token"),
            "{json}"
        );
    }
    let unnamed_stats = git::commit_stats(&repo, &unnamed).expect("unnamed");
    assert!(
        !ah_badge_attribution::commit_events("ses", &fingerprints, &unnamed_stats, 9_000)
            .iter()
            .any(|event| matches!(event, SessionEvent::SessionGitCommitMessageDigest(_))),
        "an empty message has no digest event"
    );
}

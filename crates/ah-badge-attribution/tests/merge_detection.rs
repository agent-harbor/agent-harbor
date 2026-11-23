// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Merges observed in Git (`specs/Public-Telemetry-Badges.md` § "Merges
//! observed in Git"), against real repositories.
//!
//! # Mocks
//!
//! None. Each test builds a bare "forge" repository, a session's clone of it
//! and a second clone that merges the request the way a forge would (a merge
//! commit, a fast-forward, a rebase, a squash), all with the system `git`, in
//! a temporary directory, and reads the session's clone back through the
//! crate's hardened plumbing. No network is used: the session's remote has a
//! forge URL (which gives the request's fingerprint) that the clone's own
//! `url.<bare>.insteadOf` setting points at the local bare repository for
//! the test's `git fetch` and `git push`; the crate reads
//! `remote.<name>.url` without `insteadOf` rewriting and never fetches.
//!
//! Each test writes its Git transcript to a log file under the temporary
//! directory and names it only on failure.

use ah_badge_attribution::merge::{MergeCandidate, deciding_commit, merge_observations};
use ah_badge_attribution::{RepoIdentity, merge_evidence};
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::{BadgeForgeKind, BadgeMergeEvidence, SessionEvent};
use std::path::{Path, PathBuf};
use std::process::Command;

const FORGE_URL: &str = "https://github.com/acme-private/secret-widgets";
const FORK_URL: &str = "https://github.com/someone/secret-widgets-fork";

/// Names that must never reach an event.
const PRIVATE_NAMES: &[&str] = &[
    "acme-private",
    "secret-widgets",
    "someone",
    "feature-branch",
    "origin",
    "upstream",
];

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

    fn hint(&self) -> String {
        format!(
            "log: {} ({} bytes)",
            self.log.display(),
            std::fs::metadata(&self.log).map(|m| m.len()).unwrap_or(0)
        )
    }

    /// Run git in `repo`; panics (naming the log) when it fails.
    fn git(&self, repo: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args([
                "-c",
                "user.name=Merge Tester",
                "-c",
                "user.email=merge@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
                "-c",
                "advice.detachedHead=false",
            ])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .reliable_output()
            .expect("run git");
        let mut log = std::fs::read_to_string(&self.log).unwrap_or_default();
        log.push_str(&format!(
            "$ git -C {} {}\n{}{}\n",
            repo.display(),
            args.join(" "),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        std::fs::write(&self.log, log).expect("append log");
        assert!(
            output.status.success(),
            "git {args:?} failed; {}",
            self.hint()
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn commit(&self, repo: &Path, file: &str, contents: &str, message: &str) -> String {
        std::fs::write(repo.join(file), contents).expect("write");
        self.git(repo, &["add", "-A"]);
        self.git(repo, &["commit", "-q", "-m", message]);
        self.git(repo, &["rev-parse", "HEAD"])
    }

    /// A bare repository standing for the forge's copy of `url`, with one
    /// commit on `main`.
    fn forge(&self, name: &str, url: &str) -> PathBuf {
        let bare = self.path(&format!("{name}.git"));
        self.git(
            self.dir.path(),
            &["init", "-q", "--bare", bare.to_str().expect("utf8")],
        );
        let seed = self.clone_of(&bare, &format!("{name}-seed"), url);
        self.commit(&seed, "lib.rs", "fn base() {}\n", "base");
        self.git(&seed, &["push", "-q", "origin", "HEAD:main"]);
        // The bare repository's HEAD names `main`, so a clone's
        // `refs/remotes/origin/HEAD` does too.
        self.git(&bare, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        bare
    }

    /// A clone of `bare` whose `origin` has the forge `url` (rewritten to the
    /// bare repository for this clone's own fetches and pushes).
    fn clone_of(&self, bare: &Path, name: &str, url: &str) -> PathBuf {
        let clone = self.path(name);
        self.git(
            self.dir.path(),
            &[
                "clone",
                "-q",
                bare.to_str().expect("utf8"),
                clone.to_str().expect("utf8"),
            ],
        );
        self.point(&clone, "origin", bare, url);
        clone
    }

    /// Give `remote` of `repo` the forge `url`, fetched from `bare`.
    fn point(&self, repo: &Path, remote: &str, bare: &Path, url: &str) {
        self.git(repo, &["remote", "set-url", remote, url]);
        let key = format!("url.{}.insteadOf", bare.display());
        self.git(repo, &["config", "--add", &key, url]);
    }
}

fn fingerprint(url: &str) -> String {
    let canonical = ah_badge_attribution::canonicalize_remote(url).expect("canonical");
    RepoIdentity::Remote(canonical).repo_fingerprint()
}

fn candidate(url: &str, number: u64, head: &str) -> MergeCandidate {
    MergeCandidate {
        repo_fingerprint: fingerprint(url),
        forge_kind: BadgeForgeKind::Github,
        number,
        head_sha: head.to_string(),
        base_branch: None,
    }
}

/// The forge, a session clone that pushed a two-commit request branch, and
/// a merger clone that has fetched it.
struct Request {
    sandbox: Sandbox,
    session: PathBuf,
    merger: PathBuf,
    first: String,
    head: String,
}

fn open_request(test: &str) -> Request {
    let sandbox = Sandbox::new(test);
    let bare = sandbox.forge("forge", FORGE_URL);
    let session = sandbox.clone_of(&bare, "session", FORGE_URL);
    sandbox.git(&session, &["checkout", "-q", "-b", "feature-branch"]);
    let first = sandbox.commit(
        &session,
        "parser.rs",
        "fn parse() {}\n",
        "agent wrote the parser",
    );
    let head = sandbox.commit(
        &session,
        "lib.rs",
        "fn base() {}\nfn more() {}\n",
        "agent extended the base",
    );
    sandbox.git(&session, &["push", "-q", "origin", "feature-branch"]);
    let merger = sandbox.clone_of(&bare, "merger", FORGE_URL);
    sandbox.git(&merger, &["fetch", "-q", "origin"]);
    Request {
        sandbox,
        session,
        merger,
        first,
        head,
    }
}

impl Request {
    /// Move the forge's `main` ahead of the request's base with an
    /// unrelated commit, as other merges would.
    fn advance_main(&self) {
        self.sandbox.commit(&self.merger, "README.md", "# widgets\n", "unrelated");
    }

    /// Push the merger's `main` and fetch it into the session clone.
    fn publish_and_fetch(&self) {
        self.sandbox.git(&self.merger, &["push", "-q", "origin", "HEAD:main"]);
        self.sandbox.git(&self.session, &["fetch", "-q", "origin"]);
    }

    fn observe(&self) -> Vec<SessionEvent> {
        self.observe_with_base(None)
    }

    /// The observations for request 42 whose recorded base branch is
    /// `base` (`None`: no command named one).
    fn observe_with_base(&self, base: Option<&str>) -> Vec<SessionEvent> {
        let request = MergeCandidate {
            base_branch: base.map(str::to_string),
            ..candidate(FORGE_URL, 42, &self.head)
        };
        merge_observations("ses-merge", &self.session, &[request], 1_800_000_000)
            .unwrap_or_else(|error| panic!("merge observations: {error}; {}", self.sandbox.hint()))
    }

    /// Create the forge's `release` branch at the merger's current `main`.
    fn branch_release(&self) {
        self.sandbox.git(&self.merger, &["branch", "release"]);
        self.sandbox.git(&self.merger, &["push", "-q", "origin", "release"]);
    }
}

/// The one observation `events` holds: its evidence, after checking every
/// field and that no private name is in it.
fn observed(request: &Request, events: &[SessionEvent]) -> BadgeMergeEvidence {
    assert_eq!(
        events.len(),
        1,
        "one observation: {events:?}; {}",
        request.sandbox.hint()
    );
    let SessionEvent::SessionPullRequestMergeObserved(event) = &events[0] else {
        panic!("not a merge observation: {:?}", events[0]);
    };
    assert_eq!(event.session_id, b"ses-merge");
    assert_eq!(event.repo_fingerprint, fingerprint(FORGE_URL).into_bytes());
    assert_eq!(event.forge_kind, BadgeForgeKind::Github);
    assert_eq!(event.pr_number, 42);
    assert_eq!(event.head_sha, request.head.as_bytes());
    assert_eq!(event.timestamp, 1_800_000_000);
    let json = serde_json::to_string(&events[0]).expect("json");
    for name in PRIVATE_NAMES {
        assert!(!json.contains(name), "the event leaked {name:?}: {json}");
    }
    event.evidence
}

#[test]
fn merge_detection_merge_commit_counts_the_request() {
    let request = open_request("merge_commit");
    request.advance_main();
    request.sandbox.git(
        &request.merger,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Merge request 42",
            "origin/feature-branch",
        ],
    );
    request.publish_and_fetch();
    assert_eq!(
        observed(&request, &request.observe()),
        BadgeMergeEvidence::Ancestor
    );
}

#[test]
fn merge_detection_fast_forward_counts_the_request() {
    let request = open_request("fast_forward");
    request.sandbox.git(
        &request.merger,
        &["merge", "-q", "--ff-only", "origin/feature-branch"],
    );
    request.publish_and_fetch();
    assert_eq!(
        observed(&request, &request.observe()),
        BadgeMergeEvidence::Ancestor
    );
}

#[test]
fn merge_detection_rebase_merge_matches_every_commit_patch_id() {
    let request = open_request("rebase_merge");
    request.advance_main();
    // A rebase merge: each of the request's commits replayed on the moved
    // `main`, new ids, same patches.
    request.sandbox.git(
        &request.merger,
        &["cherry-pick", request.first.as_str(), request.head.as_str()],
    );
    request.publish_and_fetch();
    assert_eq!(
        observed(&request, &request.observe()),
        BadgeMergeEvidence::PatchIds
    );
}

#[test]
fn merge_detection_partial_cherry_pick_is_not_a_merge() {
    let request = open_request("partial_cherry_pick");
    request.advance_main();
    request.sandbox.git(&request.merger, &["cherry-pick", request.first.as_str()]);
    request.publish_and_fetch();
    let events = request.observe();
    assert!(
        events.is_empty(),
        "one of two commits landed: {events:?}; {}",
        request.sandbox.hint()
    );
}

#[test]
fn merge_detection_squash_merge_matches_the_combined_patch_id() {
    let request = open_request("squash_merge");
    request.advance_main();
    request.sandbox.git(
        &request.merger,
        &["merge", "-q", "--squash", "origin/feature-branch"],
    );
    request.sandbox.git(
        &request.merger,
        &["commit", "-q", "-m", "Request 42 (squashed)"],
    );
    request.publish_and_fetch();
    assert_eq!(
        observed(&request, &request.observe()),
        BadgeMergeEvidence::CombinedPatchId
    );
}

#[test]
fn merge_detection_unmerged_request_stays_open() {
    // Not merged anywhere, though `main` moved.
    let request = open_request("unmerged");
    request.advance_main();
    request.publish_and_fetch();
    assert!(request.observe().is_empty(), "{}", request.sandbox.hint());

    // Merged only in the session's own `main`, never pushed: local branches
    // are never read.
    let local = open_request("merged_locally");
    local.sandbox.git(&local.session, &["checkout", "-q", "main"]);
    local.sandbox.git(
        &local.session,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "local merge",
            "feature-branch",
        ],
    );
    assert!(local.observe().is_empty(), "{}", local.sandbox.hint());

    // Merged on the forge, not fetched by the session.
    let unfetched = open_request("merged_not_fetched");
    unfetched.sandbox.git(
        &unfetched.merger,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Merge",
            "origin/feature-branch",
        ],
    );
    unfetched.sandbox.git(&unfetched.merger, &["push", "-q", "origin", "HEAD:main"]);
    assert!(
        unfetched.observe().is_empty(),
        "{}",
        unfetched.sandbox.hint()
    );

    // A head the checkout does not have.
    let missing = merge_observations(
        "ses-merge",
        &unfetched.session,
        &[candidate(FORGE_URL, 42, &"9".repeat(40))],
        1,
    )
    .expect("missing head");
    assert!(missing.is_empty());
    assert_eq!(
        merge_evidence(&unfetched.session, &"9".repeat(40), &unfetched.head).expect("evidence"),
        None
    );

    // Merged and fetched, but the checkout has no remote HEAD: no default
    // branch to decide by.
    let headless = open_request("no_remote_head");
    headless.sandbox.git(
        &headless.merger,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Merge",
            "origin/feature-branch",
        ],
    );
    headless.publish_and_fetch();
    assert_eq!(
        observed(&headless, &headless.observe()),
        BadgeMergeEvidence::Ancestor,
        "merged while the remote HEAD is there"
    );
    headless.sandbox.git(&headless.session, &["remote", "set-head", "origin", "-d"]);
    assert!(headless.observe().is_empty(), "{}", headless.sandbox.hint());

    // A request of another repository is not this checkout's to judge.
    let other = merge_observations(
        "ses-merge",
        &headless.session,
        &[candidate(
            "https://github.com/acme-private/elsewhere",
            42,
            &headless.head,
        )],
        1,
    )
    .expect("other repository");
    assert!(other.is_empty());
}

#[test]
fn default_branch_is_that_of_the_remote_the_request_names() {
    // The session works in a fork (`origin`) and opened the request on the
    // upstream repository (`upstream`), as `gh pr create -R` does.
    let sandbox = Sandbox::new("fork");
    let upstream = sandbox.forge("upstream", FORGE_URL);
    // The fork starts as a copy of the upstream's history, as a forge fork
    // does.
    let fork = sandbox.path("fork.git");
    sandbox.git(
        sandbox.dir.path(),
        &[
            "clone",
            "-q",
            "--bare",
            upstream.to_str().expect("utf8"),
            fork.to_str().expect("utf8"),
        ],
    );
    let session = sandbox.clone_of(&fork, "session", FORK_URL);
    sandbox.git(&session, &["remote", "add", "upstream", FORGE_URL]);
    sandbox.point(&session, "upstream", &upstream, FORGE_URL);
    sandbox.git(&session, &["fetch", "-q", "upstream"]);
    sandbox.git(&session, &["remote", "set-head", "upstream", "-a"]);
    sandbox.git(
        &session,
        &["checkout", "-q", "-b", "feature-branch", "upstream/main"],
    );
    let head = sandbox.commit(&session, "parser.rs", "fn parse() {}\n", "agent change");
    sandbox.git(&session, &["push", "-q", "upstream", "feature-branch"]);

    let upstream_request = candidate(FORGE_URL, 7, &head);
    let fork_request = candidate(FORK_URL, 7, &head);
    let upstream_main = sandbox.git(&session, &["rev-parse", "refs/remotes/upstream/HEAD"]);
    assert_eq!(
        deciding_commit(&session, &upstream_request.repo_fingerprint, None).expect("upstream"),
        Some(upstream_main),
        "the upstream's default branch decides the upstream's request"
    );

    // Merged into the fork's main only: the upstream request stays open.
    sandbox.git(&session, &["push", "-q", "origin", "feature-branch:main"]);
    sandbox.git(&session, &["fetch", "-q", "origin"]);
    let events = merge_observations(
        "ses-merge",
        &session,
        &[upstream_request.clone(), fork_request.clone()],
        5,
    )
    .expect("fork merge");
    assert_eq!(
        events
            .iter()
            .map(|event| match event {
                SessionEvent::SessionPullRequestMergeObserved(e) => e.repo_fingerprint.clone(),
                other => panic!("{other:?}"),
            })
            .collect::<Vec<_>>(),
        vec![fork_request.repo_fingerprint.clone().into_bytes()],
        "only the fork's own request is in the fork's main; {}",
        sandbox.hint()
    );

    // Merged upstream and fetched: the upstream request counts.
    let maintainer = sandbox.clone_of(&upstream, "maintainer", FORGE_URL);
    sandbox.git(&maintainer, &["fetch", "-q", "origin"]);
    sandbox.git(
        &maintainer,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Merge 7",
            "origin/feature-branch",
        ],
    );
    sandbox.git(&maintainer, &["push", "-q", "origin", "HEAD:main"]);
    sandbox.git(&session, &["fetch", "-q", "upstream"]);
    let events = merge_observations(
        "ses-merge",
        &session,
        std::slice::from_ref(&upstream_request),
        6,
    )
    .expect("upstream merge");
    match events.as_slice() {
        [SessionEvent::SessionPullRequestMergeObserved(e)] => {
            assert_eq!(
                e.repo_fingerprint,
                upstream_request.repo_fingerprint.as_bytes()
            );
            assert_eq!(e.evidence, BadgeMergeEvidence::Ancestor);
        }
        other => panic!(
            "expected one upstream observation: {other:?}; {}",
            sandbox.hint()
        ),
    }
}

/// The request's recorded base (target) branch decides (operator decision
/// 2026-11-19): merged into `release` while the default branch `main` moved
/// on without it, the request is observed when its base is `release` and
/// not when its base is unknown (then the default branch decides). A base the
/// checkout has no remote-tracking ref for counts as unknown, and so does a
/// base that is not a plain ref name: neither reaches `git`.
#[test]
fn target_branch_decides_a_request_merged_into_it() {
    let request = open_request("target_branch");
    request.branch_release();
    request.advance_main();
    let git = |args: &[&str]| request.sandbox.git(&request.merger, args);
    git(&["checkout", "-q", "release"]);
    git(&[
        "merge",
        "-q",
        "--no-ff",
        "-m",
        "Merge request 42 into release",
        "origin/feature-branch",
    ]);
    git(&["push", "-q", "origin", "release"]);
    git(&["checkout", "-q", "main"]);
    request.publish_and_fetch();

    let session = &request.session;
    let repo = fingerprint(FORGE_URL);
    let release = request.sandbox.git(session, &["rev-parse", "refs/remotes/origin/release"]);
    let main = request.sandbox.git(session, &["rev-parse", "refs/remotes/origin/HEAD"]);
    assert_ne!(release, main);
    assert_eq!(
        deciding_commit(session, &repo, Some("release")).expect("release"),
        Some(release),
        "the recorded base decides"
    );
    for unknown in [
        None,
        Some("no-such-branch"),
        Some("release^"),
        Some("-x"),
        Some("release/../main"),
    ] {
        assert_eq!(
            deciding_commit(session, &repo, unknown).expect("default"),
            Some(main.clone()),
            "{unknown:?} counts as an unknown base: the default branch decides"
        );
    }

    let events = request.observe_with_base(Some("release"));
    assert_eq!(observed(&request, &events), BadgeMergeEvidence::Ancestor);
    let json = serde_json::to_string(&events[0]).expect("json");
    assert!(
        !json.contains("release"),
        "the event names no branch: {json}"
    );
    for unknown in [None, Some("no-such-branch"), Some("release^")] {
        assert!(
            request.observe_with_base(unknown).is_empty(),
            "{unknown:?}: the default branch does not contain the request; {}",
            request.sandbox.hint()
        );
    }
}

/// A request whose base is `release` is not merged when only the default
/// branch contains it; with no recorded base, or a base the checkout never
/// fetched, the default branch decides and it is.
#[test]
fn target_branch_without_the_request_is_not_a_merge() {
    let request = open_request("target_branch_not_merged");
    request.branch_release();
    request.sandbox.git(
        &request.merger,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Merge request 42",
            "origin/feature-branch",
        ],
    );
    request.publish_and_fetch();
    assert!(
        request.observe_with_base(Some("release")).is_empty(),
        "release does not contain the request; {}",
        request.sandbox.hint()
    );
    for unknown in [None, Some("never-fetched")] {
        assert_eq!(
            observed(&request, &request.observe_with_base(unknown)),
            BadgeMergeEvidence::Ancestor,
            "{unknown:?}"
        );
    }
}

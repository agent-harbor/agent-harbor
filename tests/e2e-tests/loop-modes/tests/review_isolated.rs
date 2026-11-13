// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The loop-mode matrix's isolated-review case: `ah review` with
//! `--working-copy worktree`, the real `ah` binary, the real ah-lib review loop
//! (`ah-lib/loops/review-fan-out.ts`), the real daemon-provisioned workspace and
//! the REAL agent CLI — only the LLM provider is mocked, exactly as in
//! `loop_modes.rs`.
//!
//! ## Why the matrix needs it
//!
//! Every other case in this package that reaches a reviewer reviews IN PLACE
//! (`implement-campaign.yaml` names no `--working-copy`). An in-place reviewer
//! commits straight onto the caller's branch, so no in-place case can tell a run
//! that COLLECTS reviewer work from one that silently drops it — which is how
//! `ah review` shipped without branch collection and a reviewer's fix was lost
//! (issue `2026-09-28-ah-review-never-collects-reviewer-branches-from-isolated-workspaces`, closed in `cbbdd10930`;
//! `milestones/2026-09-28-ah-review-as-an-ah-lib-workflow.milestones.org`, M3).
//!
//! ## Why a worktree, and why a detached HEAD
//!
//! A worktree is the isolated working copy every platform this matrix runs on
//! has: it needs only git, where `cow-overlay` needs a copy-on-write filesystem
//! and a privileged snapshots daemon and would SKIP on any host without them.
//! But a worktree shares the caller's object store and refs, so a commit made on
//! the reviewer's attached task branch is on a caller branch the moment it is
//! made — collected or not. The scenario's reviewer therefore detaches HEAD
//! before committing (as a real agent does when it checks out a commit by id or
//! abandons a rebase): its task branch stays at the base commit, and the only
//! way its fix reaches a caller branch is the run collecting the reviewer's HEAD
//! (`collectBranches` in `ah-lib/loops/review-isolation.ts`). Remove that step
//! and this case fails; the M1 conformance suite pins the same contract with a
//! scripted agent (`worktree-reviewer-commits-on-a-detached-head`).
//!
//! ## What the case checks before it trusts its own result
//!
//! The reviewer's commit command prints the commit it made, whether HEAD was
//! left detached and the git dir it committed through, and the agent sends that
//! output back upstream as its tool result. The case reads it off the mock's
//! request log, so the premise — this reviewer ran in a linked worktree, not in
//! the caller's checkout, and did detach — is asserted, not assumed. A case
//! whose reviewer never committed, or committed attached, would otherwise pass
//! or fail for reasons unrelated to collection.

use ah_process_output::ReliableOutput;
use loop_modes_e2e::{LoopModeTest, Seam, workspace_root};
use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Skip — loudly — when `ah`, the agent CLI or the mock provider is absent.
///
/// The same rule as `loop_modes.rs`: a skip is RECORDED through
/// `ci-skip-tracker`, never only printed, so a host that skipped this case
/// cannot report it as a pass. The skip is for a missing BINARY only; nothing
/// about the working copy can skip it, because a worktree needs only git.
macro_rules! require_agent {
    ($agent:expr, $seam:expr) => {
        if let Some(unavailable) = loop_modes_e2e::unavailable_for($agent, $seam) {
            ci_skip_tracker::record_skipped_test(
                concat!(module_path!(), "::", line!()),
                &unavailable.reason(),
            );
            return Default::default();
        }
    };
}

/// The reviewer the scenario scripts. `architecture` rather than `security`:
/// a passing security report must cite automated verification for every fix,
/// which is a different gate from the one this case is about.
const REVIEWER: &str = "architecture";

/// The file the reviewer's fix creates, and its content, as the scenario's
/// commit command writes them.
const FIX_PATH: &str = "src/review_fix_architecture.rs";
const FIX_CONTENT: &str =
    "// Layering fix committed on a detached HEAD by the architecture reviewer.\n";

/// The marker the scenario's commit command prints in front of its evidence.
const COMMIT_MARKER: &str = "loop-mode-reviewer-commit=";

/// The run id, which is the `--output-dir`'s final component.
const RUN_ID: &str = "loop-mode-review-isolated";

/// One unique log per invocation, holding the full child output. A passing run
/// prints nothing; a failing assertion names this file and its size rather than
/// pasting the output into the runner's console.
struct TestLog {
    file: File,
    path: PathBuf,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let directory = workspace_root().join("target/test-logs/loop-modes");
        fs::create_dir_all(&directory).expect("create the loop-mode test log directory");
        let path = directory.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()));
        let file = File::create(&path).expect("create a unique loop-mode test log");
        let mut log = Self { file, path };
        log.append(&format!("test={test_name}"));
        log
    }

    fn append(&mut self, text: &str) {
        writeln!(self.file, "{text}").expect("append to the loop-mode test log");
        self.file.flush().expect("flush the loop-mode test log");
    }

    fn section(&mut self, label: &str, body: &str) {
        self.append(&format!("=== {label} ===\n{body}\n=== end {label} ==="));
    }

    fn hint(&self) -> String {
        let size = fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("full log: {} ({size} bytes)", self.path.display())
    }
}

/// `git <args>` in `repo`, returning trimmed stdout, or `None` when git fails.
fn git(repo: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git").arg("-C").arg(repo).args(args).reliable_output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// `git <args>` in `repo`, failing the test with the log hint when git fails.
fn git_ok(repo: &Path, args: &[&str], log: &TestLog) -> String {
    git(repo, args).unwrap_or_else(|| panic!("`git {}` failed; {}", args.join(" "), log.hint()))
}

/// Give the harness's empty repository a first commit with something to review.
fn seed_repository(repo: &Path, log: &TestLog) {
    fs::create_dir_all(repo.join("src")).expect("create src/");
    fs::write(
        repo.join("src/lib.rs"),
        "pub mod storage {\n    pub fn save() {}\n}\n",
    )
    .expect("write src/lib.rs");
    git_ok(repo, &["add", "--", "src/lib.rs"], log);
    git_ok(
        repo,
        &["commit", "-q", "-m", "seed the reviewed module"],
        log,
    );
}

/// Every string anywhere inside a JSON value.
fn collect_strings<'a>(value: &'a serde_json::Value, out: &mut Vec<&'a str>) {
    match value {
        serde_json::Value::String(text) => out.push(text),
        serde_json::Value::Array(items) => items.iter().for_each(|item| collect_strings(item, out)),
        serde_json::Value::Object(map) => map.values().for_each(|item| collect_strings(item, out)),
        _ => {}
    }
}

/// What the reviewer's commit command reported about itself.
#[derive(Debug)]
struct ReviewerEvidence {
    commit: String,
    head: String,
    git_dir: String,
}

/// The reviewer's own account of its commit, read off the tool result the agent
/// sent upstream. `None` when no request carries it — the command never ran or
/// failed before printing.
///
/// The command's TEXT also contains the marker (followed by `$(git rev-parse`),
/// so only an occurrence followed by a full hexadecimal object id counts.
fn reviewer_evidence(t: &LoopModeTest) -> Option<ReviewerEvidence> {
    for request in t.upstream_requests() {
        let mut strings = Vec::new();
        collect_strings(&request.body, &mut strings);
        for text in strings {
            for (index, _) in text.match_indices(COMMIT_MARKER) {
                let line = text[index + COMMIT_MARKER.len()..].lines().next().unwrap_or_default();
                // `git-dir=` is printed LAST and taken to the end of the line,
                // so a git dir whose path has a space in it (a Windows profile
                // directory can) is read whole rather than cut at the space.
                let (fields, git_dir) = match line.split_once(" git-dir=") {
                    Some((fields, git_dir)) => (fields, git_dir.trim().replace('\\', "/")),
                    None => (line, String::new()),
                };
                let mut fields = fields.split_whitespace();
                let commit = fields.next().unwrap_or_default();
                if commit.len() != 40 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
                    continue;
                }
                let head = fields
                    .find_map(|field| field.strip_prefix("head="))
                    .unwrap_or_default()
                    .to_string();
                return Some(ReviewerEvidence {
                    commit: commit.to_string(),
                    head,
                    git_dir,
                });
            }
        }
    }
    None
}

/// `ah review codebase --working-copy worktree` under `agent`, and every
/// assertion about where the reviewer's commit ended up.
///
/// Written per agent like every `loop_modes.rs` driver, so the case can join
/// more columns; it runs under `claude` today (see the milestone's M3 notes).
fn drive_review_isolated(agent: &str) {
    require_agent!(agent, Seam::SessionEdit);
    let mut log = TestLog::new(&format!("review-isolated-{agent}"));
    let t = LoopModeTest::new(agent, "review-isolated.yaml").expect("prepare loop-mode test");
    let repo = t.workspace().to_path_buf();
    seed_repository(&repo, &log);
    let caller_head = git_ok(&repo, &["rev-parse", "HEAD"], &log);
    let caller_branch = git_ok(&repo, &["symbolic-ref", "--short", "HEAD"], &log);

    // Outside the reviewed repository, so the run's archive cannot be mistaken
    // for anything a reviewer left in the caller's tree.
    let run_dir = repo
        .parent()
        .expect("the workspace has a parent")
        .join("review-runs")
        .join(RUN_ID);
    let run_dir_arg = run_dir.display().to_string();
    let args = [
        "review",
        "codebase",
        "--agent",
        agent,
        "--reviewers",
        REVIEWER,
        "--working-copy",
        "worktree",
        "--no-sandbox",
        "--no-detach",
        "--path",
        "src",
        "--output-dir",
        run_dir_arg.as_str(),
    ];
    let (stdout, stderr, ok) = t.run_ah(&args);
    log.section("ah review stdout", &stdout);
    log.section("ah review stderr", &stderr);
    log.section("prompts sent upstream", &t.prompt_trace());
    log.section("provider log", &t.provider_log());

    // The run itself. A run that lost the fix used to exit 0, so this alone
    // proves nothing about collection; it is checked first because nothing
    // below means anything about a run that did not finish.
    assert!(
        ok,
        "`ah {}` failed under `{agent}`; {}",
        args.join(" "),
        log.hint()
    );

    // ── The premise, from the reviewer's own account ──────────────────────
    let evidence = reviewer_evidence(&t).unwrap_or_else(|| {
        panic!(
            "no tool result carried `{COMMIT_MARKER}<commit>`: the {REVIEWER} reviewer never ran \
             its commit command, or it failed before committing; {}",
            log.hint()
        )
    });
    log.append(&format!("reviewer evidence: {evidence:?}"));
    assert_eq!(
        evidence.head,
        "detached",
        "the {REVIEWER} reviewer committed on an attached HEAD, so its task branch holds the fix \
         by itself and this case cannot tell a run that collects from one that does not; {}",
        log.hint()
    );
    assert!(
        evidence.git_dir.contains("/worktrees/"),
        "the {REVIEWER} reviewer committed through {:?}, which is not a linked worktree's git \
         dir — it did not run in an isolated working copy; {}",
        evidence.git_dir,
        log.hint()
    );
    // A worktree shares the caller's object store, so the commit is there
    // whether or not it was collected — that is what makes "is it on a BRANCH"
    // the question below, rather than "does it exist".
    assert!(
        git(
            &repo,
            &["cat-file", "-e", &format!("{}^{{commit}}", evidence.commit)]
        )
        .is_some(),
        "the {REVIEWER} reviewer's commit {} is not in the caller's object store at all; a \
         worktree shares it, so the reviewer did not run in one of the caller's worktrees; {}",
        evidence.commit,
        log.hint()
    );
    assert_eq!(
        git(&repo, &["rev-parse", &format!("{}^", evidence.commit)]).as_deref(),
        Some(caller_head.as_str()),
        "the {REVIEWER} reviewer's commit {} does not sit directly on the reviewed commit \
         {caller_head}; {}",
        evidence.commit,
        log.hint()
    );
    // The run's own tally: the one reviewer ran and its report passed every
    // gate (report schema, fix-without-commit, hallucinated paths — the last
    // two read `<base>..HEAD` in the reviewer's workspace, so they saw the
    // detached commit).
    let tally = format!("review {RUN_ID} succeeded: 1 reviewers, 1 passed, 0 failed");
    assert!(
        stdout.contains(&tally),
        "the run did not report {tally:?}; {}",
        log.hint()
    );

    // ── Collection: the reviewer's commit reaches the caller ──────────────
    //
    // Without collection the commit exists only as an object no ref names: the
    // task branch stayed at the base commit when the reviewer detached, and the
    // worktree whose HEAD held it has been released. The next `git gc` would
    // drop the fix.
    let holders = git_ok(
        &repo,
        &[
            "for-each-ref",
            "--contains",
            &evidence.commit,
            "--format=%(refname)",
            "refs/heads",
        ],
        &log,
    );
    log.append(&format!(
        "branches containing the reviewer's commit: {holders:?}"
    ));
    assert!(
        !holders.is_empty(),
        "the {REVIEWER} reviewer's commit {} is in the caller's object store but no branch \
         reaches it: the run did not collect the reviewer's work from its isolated workspace; {}",
        evidence.commit,
        log.hint()
    );

    // …and it reached the coordinator branch the run hands to the caller.
    let coordinator = format!("ah-review/{RUN_ID}");
    assert!(
        git(
            &repo,
            &[
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/heads/{coordinator}")
            ]
        )
        .is_some(),
        "{coordinator} was not created; {}",
        log.hint()
    );
    assert!(
        git(
            &repo,
            &[
                "merge-base",
                "--is-ancestor",
                &evidence.commit,
                &coordinator
            ]
        )
        .is_some(),
        "the {REVIEWER} reviewer's commit {} was not merged into {coordinator}; {}",
        evidence.commit,
        log.hint()
    );
    let merged = git_ok(&repo, &["show", &format!("{coordinator}:{FIX_PATH}")], &log);
    assert_eq!(
        format!("{merged}\n"),
        FIX_CONTENT,
        "{coordinator}:{FIX_PATH} is not the {REVIEWER} reviewer's fix; {}",
        log.hint()
    );

    // ── The caller's checkout was respected ───────────────────────────────
    assert_eq!(
        git_ok(&repo, &["rev-parse", "HEAD"], &log),
        caller_head,
        "the caller's HEAD moved; with the default --merge-policy manual the coordinator branch \
         is handed off, not landed; {}",
        log.hint()
    );
    assert_eq!(
        git_ok(&repo, &["symbolic-ref", "--short", "HEAD"], &log),
        caller_branch,
        "the caller was moved off its branch; {}",
        log.hint()
    );
    assert!(
        !repo.join(FIX_PATH).exists(),
        "the {REVIEWER} reviewer's fix appeared in the caller's working tree, so it did not work \
         in isolation; {}",
        log.hint()
    );

    // The report the reviewer wrote inside its workspace outlived it.
    let archived = run_dir.join("reports").join(format!("ah-review-{REVIEWER}.json"));
    let report: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&archived).unwrap_or_else(|error| {
            panic!(
                "the {REVIEWER} report was not archived at {}: {error}; {}",
                archived.display(),
                log.hint()
            )
        }))
        .unwrap_or_else(|error| {
            panic!(
                "{} is not JSON: {error}; {}",
                archived.display(),
                log.hint()
            )
        });
    assert_eq!(
        report["verdict"].as_str(),
        Some("pass"),
        "{}'s verdict; {}",
        archived.display(),
        log.hint()
    );

    t.assert_only_the_named_agent_spoke();
}

/// A matrix case runs with an isolated working copy (`--working-copy
/// worktree`) and fails if a reviewer's commit does not reach the caller.
///
/// Mutation control: with collection removed from the review loop
/// (`collectBranches` in `ah-lib/loops/review-isolation.ts`), the reviewer's
/// detached commit is left on no branch and this case fails — see the M3
/// verification entry for the recorded run.
///
/// @tag review
/// @tag e2e
/// @spec specs/Long-Horizon-Task-Execution.md
#[test]
fn test_the_matrix_exercises_an_isolated_working_copy() {
    drive_review_isolated("claude");
}

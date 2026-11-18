// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Landing an approved AREQ's spec edit (`specs/Manager-Agent.md` § Approving,
//! rewording and rejecting): "the AREQ, as worded, written into its governing
//! spec file with `[status:approved]` and its assigned number. The edit lands
//! the way any change to that repository lands: through the landing queue for
//! a repository with an `agents` branch, or as a pull request to `latest` for
//! a spec repository." Never a direct commit to a mainline.
//!
//! Two steps, because they need different environments:
//!
//! 1. [`prepare`] builds the edit as one commit on a branch
//!    `areq/approve-<id>` on top of the repository's integration branch. It
//!    uses git plumbing against a temporary index (`read-tree`,
//!    `hash-object`, `update-index`, `write-tree`, `commit-tree`,
//!    `update-ref`): no checkout is touched and no hook runs, because no
//!    porcelain command is run. The server does this when the operator
//!    approves.
//! 2. [`land`] hands the branch to the repository's landing route: it
//!    registers it with the landing queue and pushes it, or pushes it and
//!    opens a pull request. Pushing runs the repository's pre-push gate and
//!    needs credentials, so it runs where a developer would push: `ah agent
//!    areq land` in a dev shell, not the daemon.
//!
//! Each step records its outcome in the proposal's record (`LANDING_*`), and
//! the ledger reports `landed` once the card is on the integration branch,
//! computed like every stage.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ah_process_output::{ReliableOutput, ReliableWaitWithOutput};

use crate::card::parse_cards;
use crate::ledger::LedgerInput;
use crate::ops::OpError;
use crate::record::{
    AreqRecord, RecordKey, RecordLanding, RecordState, lock_records, read_record, write_record,
};

/// The landing queue's script, relative to a repository's root.
pub const LAND_QUEUE_SCRIPT: &str = "scripts/land_queue.py";
/// The remote a prepared branch is pushed to.
pub const PUSH_REMOTE: &str = "origin";

/// How a repository's change lands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LandingRoute {
    /// Register the branch with the landing queue, which merges it into `base`.
    LandQueue { base: String },
    /// Open a pull request into `base`.
    PullRequest { base: String },
}

impl LandingRoute {
    fn via(&self) -> &'static str {
        match self {
            LandingRoute::LandQueue { .. } => "land_queue",
            LandingRoute::PullRequest { .. } => "pull_request",
        }
    }
}

/// A prepared spec edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    pub repo_path: PathBuf,
    pub branch: String,
    pub commit: String,
    pub route: LandingRoute,
}

/// The branch an approved AREQ's edit is prepared on.
pub fn branch_name(id: &str) -> String {
    format!("areq/approve-{}", id.to_ascii_lowercase())
}

/// `spec` with the card `### <id>: <title> [status:approved]` and `text`
/// inserted after the last card of `namespace`, before whatever heading
/// follows that card; appended at the end when the file has no card of the
/// namespace.
pub fn insert_card(spec: &str, namespace: &str, id: &str, title: &str, text: &str) -> String {
    let card = format!(
        "### {id}: {} [status:approved]\n\n{}\n",
        title.trim(),
        text.trim()
    );
    let lines: Vec<&str> = spec.split_inclusive('\n').collect();
    // The line after the last card of the namespace ends: the next heading.
    let last_card = parse_cards(spec)
        .iter()
        .rev()
        .find(|c| c.namespace == namespace)
        .map(|c| c.id.clone());
    let insert_at = last_card.and_then(|last| {
        let start = lines.iter().position(|l| {
            l.strip_prefix("### ").is_some_and(|rest| {
                rest.split(|c: char| c == ':' || c.is_whitespace()).next() == Some(last.as_str())
            })
        })?;
        Some(
            lines[start + 1..]
                .iter()
                .position(|l| l.starts_with('#'))
                .map_or(lines.len(), |offset| start + 1 + offset),
        )
    });
    match insert_at {
        Some(at) if at < lines.len() => {
            let mut out: String = lines[..at].concat();
            out.push_str(&card);
            out.push('\n');
            out.push_str(&lines[at..].concat());
            out
        }
        _ => {
            let mut out = spec.trim_end_matches('\n').to_string();
            out.push_str("\n\n");
            out.push_str(&card);
            out
        }
    }
}

/// Run git in `repo` with `env` and `stdin`, returning trimmed stdout.
fn git(
    repo: &Path,
    args: &[&str],
    env: &[(&str, &Path)],
    stdin: Option<&[u8]>,
) -> Result<String, String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(repo).args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    let output = match stdin {
        None => command.stdin(Stdio::null()).reliable_output(),
        Some(bytes) => {
            command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
            let mut child = ah_process_output::spawn(&mut command)
                .map_err(|e| format!("could not run git {}: {e}", args.join(" ")))?;
            let mut pipe = child.stdin.take().ok_or("git has no stdin")?;
            let bytes = bytes.to_vec();
            let writer = std::thread::spawn(move || pipe.write_all(&bytes));
            let output = child.reliable_wait_with_output();
            writer
                .join()
                .map_err(|_| "git stdin writer panicked".to_string())?
                .map_err(|e| e.to_string())?;
            output
        }
    }
    .map_err(|e| format!("could not run git {}: {e}", args.join(" ")))?;
    if !output.status.success() {
        return Err(format!(
            "`git {}` failed in {}: {}",
            args.join(" "),
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn load_approved(root: &Path, key: &RecordKey) -> Result<AreqRecord, OpError> {
    let record = read_record(root, key)
        .map_err(OpError::Io)?
        .ok_or_else(|| OpError::NotFound(key.ledger_key()))?;
    if record.state != RecordState::Approved {
        return Err(OpError::Conflict(format!(
            "`{}` is not approved",
            key.ledger_key()
        )));
    }
    Ok(record)
}

fn set_landing(root: &Path, key: &RecordKey, landing: RecordLanding) -> Result<(), OpError> {
    let _lock = lock_records(root).map_err(|e| OpError::Io(e.to_string()))?;
    let mut record = read_record(root, key)
        .map_err(OpError::Io)?
        .ok_or_else(|| OpError::NotFound(key.ledger_key()))?;
    record.landing = Some(landing);
    write_record(root, &record).map(|_| ()).map_err(|e| OpError::Io(e.to_string()))
}

/// Build the approved AREQ's spec edit as one commit on
/// [`branch_name`]`(id)`, on top of its repository's integration branch,
/// and record it (`LANDING_STATE pending`). A branch that already exists is
/// reused as it is.
pub fn prepare(root: &Path, input: &LedgerInput, key: &RecordKey) -> Result<Prepared, OpError> {
    let record = load_approved(root, key)?;
    let (Some(id), Some(spec), Some(namespace)) = (
        record.assigned_id.clone(),
        record.spec.clone(),
        record.namespace.clone(),
    ) else {
        return Err(OpError::Conflict(format!(
            "`{}` has no assigned id, spec file or namespace",
            key.ledger_key()
        )));
    };
    let repo = input.repos.iter().find(|r| r.roles.name == record.repo).ok_or_else(|| {
        OpError::Conflict(format!(
            "repository `{}` is not in the workspace",
            record.repo
        ))
    })?;
    let (base_tree, route) = match (&repo.unstable, &repo.mainline) {
        (Some(unstable), _) => (
            unstable,
            LandingRoute::LandQueue {
                base: unstable.branch.clone(),
            },
        ),
        (None, Some(mainline)) => (
            mainline,
            LandingRoute::PullRequest {
                base: mainline.branch.clone(),
            },
        ),
        (None, None) => {
            return Err(OpError::Conflict(format!(
                "repository `{}` has no branch to land on",
                record.repo
            )));
        }
    };
    let repo_path = repo.roles.path.clone();
    let branch = branch_name(&id);
    let fail = |message: String| OpError::Io(message);

    let existing = git(
        &repo_path,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
        &[],
        None,
    )
    .ok();
    let commit = match existing.filter(|c| !c.is_empty()) {
        Some(commit) => commit,
        None => {
            let base = base_tree.commit.as_str();
            let current = git(
                &repo_path,
                &["cat-file", "-p", &format!("{base}:{spec}")],
                &[],
                None,
            )
            .unwrap_or_default();
            let edited = insert_card(&current, &namespace, &id, &record.title, &record.text);
            let index_dir = tempfile::tempdir().map_err(|e| fail(e.to_string()))?;
            let index = index_dir.path().join("index");
            let env: [(&str, &Path); 1] = [("GIT_INDEX_FILE", index.as_path())];
            git(&repo_path, &["read-tree", base], &env, None).map_err(fail)?;
            let blob = git(
                &repo_path,
                &["hash-object", "-w", "--stdin"],
                &env,
                Some(edited.as_bytes()),
            )
            .map_err(fail)?;
            git(
                &repo_path,
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("100644,{blob},{spec}"),
                ],
                &env,
                None,
            )
            .map_err(fail)?;
            let tree = git(&repo_path, &["write-tree"], &env, None).map_err(fail)?;
            let message = format!(
                "spec(areq): approve {id}: {}\n\nThe operator approved {id} in the changes sidebar.\nIts record: .ah/areqs/{}\n",
                record.title,
                key.relative_path().display()
            );
            let commit = git(
                &repo_path,
                &["commit-tree", &tree, "-p", base, "-F", "-"],
                &env,
                Some(message.as_bytes()),
            )
            .map_err(fail)?;
            // Create only: an all-zero old value refuses to move an existing branch.
            git(
                &repo_path,
                &[
                    "update-ref",
                    &format!("refs/heads/{branch}"),
                    &commit,
                    "0000000000000000000000000000000000000000",
                ],
                &[],
                None,
            )
            .map_err(fail)?;
            commit
        }
    };
    set_landing(
        root,
        key,
        RecordLanding {
            state: "pending".into(),
            branch: Some(branch.clone()),
            via: Some(route.via().into()),
            url: None,
            message: Some(format!(
                "prepared {branch} at {}; `ah agent areq land {}` registers and pushes it",
                &commit[..commit.len().min(10)],
                key.ledger_key()
            )),
        },
    )?;
    Ok(Prepared {
        repo_path,
        branch,
        commit,
        route,
    })
}

/// Record that preparing or landing `key`'s edit failed, with why. The
/// approval itself stands.
pub fn note_failure(root: &Path, key: &RecordKey, message: &str) -> Result<(), OpError> {
    set_landing(
        root,
        key,
        RecordLanding {
            state: "failed".into(),
            message: Some(message.to_string()),
            ..RecordLanding::default()
        },
    )
}

/// Hand the prepared branch to its route: register it with the landing queue
/// (as `session`, the handle the queue's notices go to) and push it, or push
/// it and open a pull request with `gh`. The outcome, success or failure, is
/// recorded on the proposal.
pub fn land(
    root: &Path,
    input: &LedgerInput,
    key: &RecordKey,
    session: &str,
) -> Result<RecordLanding, OpError> {
    let prepared = prepare(root, input, key)?;
    let record = load_approved(root, key)?;
    let outcome = run_route(&prepared, &record, session);
    let landing = match outcome {
        Ok((state, url, message)) => RecordLanding {
            state: state.into(),
            branch: Some(prepared.branch.clone()),
            via: Some(prepared.route.via().into()),
            url,
            message: Some(message),
        },
        Err(message) => RecordLanding {
            state: "failed".into(),
            branch: Some(prepared.branch.clone()),
            via: Some(prepared.route.via().into()),
            url: None,
            message: Some(message),
        },
    };
    set_landing(root, key, landing.clone())?;
    if landing.state == "failed" {
        return Err(OpError::Conflict(landing.message.unwrap_or_default()));
    }
    Ok(landing)
}

fn run_route(
    prepared: &Prepared,
    record: &AreqRecord,
    session: &str,
) -> Result<(&'static str, Option<String>, String), String> {
    let repo = &prepared.repo_path;
    let branch = prepared.branch.as_str();
    match &prepared.route {
        LandingRoute::LandQueue { base } => {
            if !repo.join(LAND_QUEUE_SCRIPT).is_file() {
                return Err(format!(
                    "{} has no {LAND_QUEUE_SCRIPT}; land {branch} into {base} the way that repository lands changes",
                    repo.display()
                ));
            }
            run(
                repo,
                "python3",
                &[
                    LAND_QUEUE_SCRIPT,
                    "register",
                    "--branch",
                    branch,
                    "--session",
                    session,
                ],
            )?;
            git(repo, &["push", PUSH_REMOTE, branch], &[], None)?;
            Ok((
                "queued",
                None,
                format!(
                    "{branch} registered with the landing queue and pushed; it lands in {base}"
                ),
            ))
        }
        LandingRoute::PullRequest { base } => {
            git(repo, &["push", PUSH_REMOTE, branch], &[], None)?;
            let title = format!(
                "spec(areq): approve {}: {}",
                record.assigned_id.as_deref().unwrap_or(""),
                record.title
            );
            let url = run(
                repo,
                "gh",
                &[
                    "pr",
                    "create",
                    "--base",
                    base,
                    "--head",
                    branch,
                    "--title",
                    &title,
                    "--body",
                    "Approved by the operator in the changes sidebar.",
                ],
            )?;
            let url = url.lines().last().unwrap_or_default().trim().to_string();
            Ok((
                "pr_open",
                Some(url.clone()),
                format!("pull request {url} into {base}"),
            ))
        }
    }
}

fn run(dir: &Path, program: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(program)
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .reliable_output()
        .map_err(|e| format!("could not run {program}: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "`{program} {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

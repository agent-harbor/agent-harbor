// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! One commit that changes one spec file, built on top of a given commit and
//! put on a new branch, without touching any checkout.
//!
//! Every AREQ write is such a commit (`crate::card_edit` makes the text): a
//! proposal on `areq/propose-<id>`, an approval on `areq/approve-<id>`, and
//! so on. The commit is built with git plumbing against a temporary index
//! (`read-tree`, `hash-object`, `update-index`, `write-tree`,
//! `commit-tree`, `update-ref`), so no working tree, no index of the
//! repository and no hook is involved: those run when the branch is pushed,
//! where a developer would push (`crate::landing`).

use std::ffi::OsStr;
use std::io::Write as _;
use std::path::Path;

use chrono::{DateTime, Utc};
use std::process::{Command, Stdio};

use ah_process_output::{ReliableOutput, ReliableWaitWithOutput};

/// The prefix of every branch an AREQ write is prepared on.
pub const BRANCH_PREFIX: &str = "areq/";

/// What an AREQ write does, which names its branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditKind {
    Propose,
    Approve,
    Reject,
    Withdraw,
    Edit,
}

impl EditKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EditKind::Propose => "propose",
            EditKind::Approve => "approve",
            EditKind::Reject => "reject",
            EditKind::Withdraw => "withdraw",
            EditKind::Edit => "edit",
        }
    }

    /// The kind a branch name's `areq/<kind>-<id>` names.
    pub fn of_branch(branch: &str) -> Option<(EditKind, &str)> {
        let rest = branch.strip_prefix(BRANCH_PREFIX)?;
        [
            EditKind::Propose,
            EditKind::Approve,
            EditKind::Reject,
            EditKind::Withdraw,
            EditKind::Edit,
        ]
        .into_iter()
        .find_map(|kind| {
            rest.strip_prefix(kind.as_str())
                .and_then(|r| r.strip_prefix('-'))
                .filter(|id| !id.is_empty())
                .map(|id| (kind, id))
        })
    }
}

/// The branch an AREQ write of `kind` on `id` is prepared on:
/// `areq/<kind>-<id, lowercase>`.
pub fn branch_name(kind: EditKind, id: &str) -> String {
    format!(
        "{BRANCH_PREFIX}{}-{}",
        kind.as_str(),
        id.to_ascii_lowercase()
    )
}

/// Run git in `repo` with `env` and `stdin`, returning trimmed stdout.
pub(crate) fn git(
    repo: &Path,
    args: &[&str],
    env: &[(&str, &OsStr)],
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

/// The commit `refs/heads/<branch>` names, if it exists.
pub fn branch_commit(repo: &Path, branch: &str) -> Option<String> {
    git(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}^{{commit}}"),
        ],
        &[],
        None,
    )
    .ok()
    .filter(|c| !c.is_empty())
}

/// The text of `path` at `commit`, or `None` when it does not exist there.
pub fn file_at(repo: &Path, commit: &str, path: &str) -> Option<String> {
    git(
        repo,
        &["cat-file", "-p", &format!("{commit}:{path}")],
        &[],
        None,
    )
    .ok()
}

/// One commit on top of `base` whose only change is `path` holding
/// `content`, dated `at` (when the write was decided, which the ledger shows
/// as the write's time), put on the new branch `branch`. A branch of that
/// name that already exists is refused (an all-zero old value in
/// `update-ref`), so a prepared write is never overwritten.
pub fn commit_on_new_branch(
    repo: &Path,
    base: &str,
    path: &str,
    content: &str,
    branch: &str,
    message: &str,
    at: DateTime<Utc>,
) -> Result<String, String> {
    let index_dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let index = index_dir.path().join("index");
    // Git's internal date format: seconds since the epoch and a zone.
    let date = format!("@{} +0000", at.timestamp());
    let date = OsStr::new(&date);
    let env: [(&str, &OsStr); 3] = [
        ("GIT_INDEX_FILE", index.as_os_str()),
        ("GIT_AUTHOR_DATE", date),
        ("GIT_COMMITTER_DATE", date),
    ];
    git(repo, &["read-tree", base], &env, None)?;
    let blob = git(
        repo,
        &["hash-object", "-w", "--stdin"],
        &env,
        Some(content.as_bytes()),
    )?;
    git(
        repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("100644,{blob},{path}"),
        ],
        &env,
        None,
    )?;
    let tree = git(repo, &["write-tree"], &env, None)?;
    let commit = git(
        repo,
        &["commit-tree", &tree, "-p", base, "-F", "-"],
        &env,
        Some(message.as_bytes()),
    )?;
    git(
        repo,
        &[
            "update-ref",
            &format!("refs/heads/{branch}"),
            &commit,
            "0000000000000000000000000000000000000000",
        ],
        &[],
        None,
    )?;
    Ok(commit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_names_round_trip_their_kind_and_id() {
        assert_eq!(
            branch_name(EditKind::Approve, "FM-AREQ50"),
            "areq/approve-fm-areq50"
        );
        assert_eq!(
            EditKind::of_branch("areq/propose-fm-areq51"),
            Some((EditKind::Propose, "fm-areq51"))
        );
        assert_eq!(EditKind::of_branch("areq/approve-"), None);
        assert_eq!(EditKind::of_branch("areq/other-x"), None);
        assert_eq!(EditKind::of_branch("agents"), None);
    }
}

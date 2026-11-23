// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`BranchGit`] over the `git` command line: a branch's commits, its net change
//! against its base, the spec files' before/after text (for the AREQ cards) and the
//! milestones its milestones files declare (`milestone_parser`).
//!
//! The base is the first existing of `origin/agents`, `agents`, `origin/dev`, `dev`,
//! `origin/main`, `main` (the integration branch of this workspace's branching
//! model); a branch is *landed* when it is already an ancestor of the base. Every
//! git call is a plain subprocess (no network, no prompt, no pager), run off the
//! async runtime's threads.

use crate::{
    changes_source::{BranchDiff, BranchGit},
    milestone_parser::parse_milestone_file,
    review_record::{
        ChangedFile, CommitChange, FileCategory, MilestoneRef, SpecSnapshot, classify,
        parse_name_status,
    },
};
use ah_process_output::ReliableOutput;
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Candidate base branches, most integrated first.
pub const BASE_CANDIDATES: [&str; 6] = [
    "origin/agents",
    "agents",
    "origin/dev",
    "dev",
    "origin/main",
    "main",
];

/// Largest spec file read for AREQ before/after text; a larger one yields no snapshot.
const MAX_SNAPSHOT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub struct GitCli;

/// The `git` command for `args` in `workspace`. It runs the workspace's own
/// repository configuration (hooks, filters, credential and diff helpers), so
/// it inherits none of the server's secrets (`server_secrets::scrub_std`; the
/// spawn audit in `spawn_audit.rs` checks every server spawn does this).
fn git_command(workspace: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    ah_core::server_secrets::scrub_std(&mut command);
    command
        .arg("-C")
        .arg(workspace)
        .args(["-c", "core.quotepath=off", "--no-pager"])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0");
    command
}

fn run_git(workspace: &Path, args: &[&str]) -> Result<std::process::Output> {
    git_command(workspace, args)
        .reliable_output()
        .with_context(|| format!("running git {args:?}"))
}

fn git_ok(workspace: &Path, args: &[&str]) -> Result<String> {
    let out = run_git(workspace, args)?;
    if !out.status.success() {
        bail!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The text of `path` at `rev`, `None` when the path does not exist there or is too large.
fn show(workspace: &Path, rev: &str, path: &str) -> Option<String> {
    let out = run_git(workspace, &["show", &format!("{rev}:{path}")]).ok()?;
    (out.status.success() && out.stdout.len() <= MAX_SNAPSHOT_BYTES)
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn base_of(workspace: &Path, branch: &str) -> Result<Option<String>> {
    for candidate in BASE_CANDIDATES {
        if candidate == branch {
            continue;
        }
        let ok = run_git(
            workspace,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{candidate}^{{commit}}"),
            ],
        )?
        .status
        .success();
        if ok {
            return Ok(Some(candidate.to_string()));
        }
    }
    Ok(None)
}

fn is_spec_markdown(path: &str) -> bool {
    classify(path) == FileCategory::Spec && path.ends_with(".md")
}

/// The spec files' before/after text between `before_rev` and `after_rev`.
fn snapshots(
    workspace: &Path,
    before_rev: &str,
    after_rev: &str,
    changed: &[ChangedFile],
) -> Vec<SpecSnapshot> {
    changed
        .iter()
        .filter(|f| is_spec_markdown(&f.path))
        .map(|f| SpecSnapshot {
            path: f.path.clone(),
            before: show(workspace, before_rev, &f.path),
            after: show(workspace, after_rev, &f.path),
        })
        .collect()
}

fn milestones_of(workspace: &Path, branch: &str, changed: &[ChangedFile]) -> Vec<MilestoneRef> {
    let mut out = Vec::new();
    for file in changed.iter().filter(|f| f.path.ends_with(".milestones.org")) {
        if let Some(content) = show(workspace, branch, &file.path) {
            for m in parse_milestone_file(&file.path, &content).milestones {
                out.push(MilestoneRef {
                    id: m.id,
                    title: m.title,
                });
            }
        }
    }
    out
}

fn diff_blocking(workspace: &Path, branch: &str) -> Result<BranchDiff> {
    let Some(base) = base_of(workspace, branch)? else {
        // A repository with no integration branch: nothing to compare the branch with.
        return Ok(BranchDiff::default());
    };
    let range = format!("{base}..{branch}");
    let landed = run_git(workspace, &["merge-base", "--is-ancestor", branch, &base])?
        .status
        .success();
    let merge_base = git_ok(workspace, &["merge-base", &base, branch])?.trim().to_string();

    let net_changed = parse_name_status(&git_ok(
        workspace,
        &["diff", "--name-status", "-M", &format!("{base}...{branch}")],
    )?)?;
    let net_snapshots = snapshots(workspace, &merge_base, branch, &net_changed);

    let log = git_ok(
        workspace,
        &[
            "log",
            "--reverse",
            "--no-merges",
            "--format=%H%x1f%s",
            &range,
        ],
    )?;
    let mut commits = Vec::new();
    for line in log.lines() {
        let Some((sha, subject)) = line.split_once('\u{1f}') else {
            continue;
        };
        let changed = parse_name_status(&git_ok(
            workspace,
            &[
                "diff-tree",
                "--no-commit-id",
                "--name-status",
                "-r",
                "-M",
                "--root",
                sha,
            ],
        )?)?;
        let parent = format!("{sha}^");
        commits.push(CommitChange {
            sha: sha.to_string(),
            subject: subject.to_string(),
            snapshots: snapshots(workspace, &parent, sha, &changed),
            changed,
        });
    }
    Ok(BranchDiff {
        milestones: milestones_of(workspace, branch, &net_changed),
        net_changed,
        net_snapshots,
        commits,
        landed,
    })
}

#[async_trait]
impl BranchGit for GitCli {
    fn repo_name(&self, workspace: &Path) -> String {
        workspace
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    async fn diff(&self, workspace: &Path, branch: &str) -> Result<BranchDiff> {
        let (workspace, branch): (PathBuf, String) = (workspace.to_path_buf(), branch.to_string());
        tokio::task::spawn_blocking(move || diff_blocking(&workspace, &branch))
            .await
            .context("the git task panicked")?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review_record::ChangeStatus;

    /// The `git` a branch review runs inherits none of the server's secrets:
    /// it runs the workspace's own hooks, filters and helpers. The built
    /// command removes every listed name (`command_is_scrubbed`), so dropping
    /// the scrub goes red without a running server.
    #[test]
    fn a_branch_review_git_command_inherits_no_server_secret() {
        let command = git_command(Path::new("/srv/workspace"), &["log", "--oneline"]);
        assert!(ah_core::server_secrets::command_is_scrubbed(&command));
        assert_eq!(command.get_program(), "git");
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .reliable_output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn write(dir: &Path, path: &str, text: &str) {
        let full = dir.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }

    /// `agents` with one spec, and `feat` with two commits (the first cites FM16).
    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        git(p, &["init", "-q", "-b", "agents"]);
        write(p, "specs/S.md", "### X-AREQ1: one\nbody\n");
        write(p, "src/lib.rs", "fn a() {}\n");
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "base"]);
        git(p, &["checkout", "-q", "-b", "feat"]);
        write(
            p,
            "specs/S.md",
            "### X-AREQ1: one\nbody\n\n### X-AREQ2: two\nnew\n",
        );
        write(
            p,
            "milestones/P.milestones.org",
            "#+TITLE: Plan\n* Milestones\n** FM16: The sidebar\n   :PROPERTIES:\n   :status: planned\n   :END:\n",
        );
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "FM16: spec the sidebar"]);
        write(p, "src/lib.rs", "fn a() {}\nfn b() {}\n");
        git(p, &["add", "-A"]);
        git(p, &["commit", "-q", "-m", "chore: tidy"]);
        dir
    }

    #[tokio::test]
    async fn a_branch_yields_its_commits_net_change_snapshots_and_milestones() {
        let repo = fixture();
        let diff = GitCli.diff(repo.path(), "feat").await.unwrap();
        assert!(!diff.landed);
        let subjects: Vec<&str> = diff.commits.iter().map(|c| c.subject.as_str()).collect();
        assert_eq!(
            subjects,
            ["FM16: spec the sidebar", "chore: tidy"],
            "oldest first"
        );
        let net: Vec<(&str, ChangeStatus)> =
            diff.net_changed.iter().map(|f| (f.path.as_str(), f.status)).collect();
        assert!(net.contains(&("specs/S.md", ChangeStatus::Modified)));
        assert!(net.contains(&("src/lib.rs", ChangeStatus::Modified)));
        assert!(net.contains(&("milestones/P.milestones.org", ChangeStatus::Added)));
        let spec = diff.net_snapshots.iter().find(|s| s.path == "specs/S.md").unwrap();
        assert!(!spec.before.as_deref().unwrap().contains("X-AREQ2"));
        assert!(spec.after.as_deref().unwrap().contains("X-AREQ2"));
        assert_eq!(diff.milestones.len(), 1);
        assert_eq!(diff.milestones[0].id, "FM16");
        // the first commit alone carries the spec snapshot and the milestone commit's paths
        assert_eq!(diff.commits[0].snapshots.len(), 1);
        assert!(diff.commits[1].snapshots.is_empty());
    }

    #[tokio::test]
    async fn a_branch_already_in_the_base_is_landed_and_one_without_a_base_is_empty() {
        let repo = fixture();
        git(repo.path(), &["checkout", "-q", "agents"]);
        git(repo.path(), &["merge", "-q", "--ff-only", "feat"]);
        assert!(GitCli.diff(repo.path(), "feat").await.unwrap().landed);
        let lone = tempfile::tempdir().unwrap();
        git(lone.path(), &["init", "-q", "-b", "topic"]);
        write(lone.path(), "a", "x");
        git(lone.path(), &["add", "-A"]);
        git(lone.path(), &["commit", "-q", "-m", "x"]);
        let diff = GitCli.diff(lone.path(), "topic").await.unwrap();
        assert!(diff.commits.is_empty() && !diff.landed);
    }

    #[tokio::test]
    async fn a_missing_branch_is_an_error_not_an_empty_record() {
        let repo = fixture();
        assert!(GitCli.diff(repo.path(), "no-such-branch").await.is_err());
    }
}

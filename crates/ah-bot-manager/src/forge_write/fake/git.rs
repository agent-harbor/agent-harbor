// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Git plumbing the fake forge runs against its bare repository.
//!
//! Every ref the fake reports or changes and every merge commit it creates is
//! a real Git object in the bare repository, so tests that push to and fetch
//! from it observe exactly what a client of a real forge would.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::process::Command;

/// Output of one `git` invocation.
pub(crate) struct GitOutput {
    pub success: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// A bare repository the fake serves.
#[derive(Debug, Clone)]
pub(crate) struct BareRepo {
    path: PathBuf,
}

impl BareRepo {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Run `git` in the bare repository with automatic maintenance and
    /// signing disabled, so the fake neither leaves background processes
    /// behind nor depends on the host's signing setup
    /// (<https://git-scm.com/docs/git-config#Documentation/git-config.txt-gcauto>).
    pub async fn run(&self, args: &[&str]) -> std::io::Result<GitOutput> {
        let out = Command::new("git")
            .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&self.path)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_NAME", "Fake Forge")
            .env("GIT_AUTHOR_EMAIL", "fake-forge@agent-harbor.invalid")
            .env("GIT_COMMITTER_NAME", "Fake Forge")
            .env("GIT_COMMITTER_EMAIL", "fake-forge@agent-harbor.invalid")
            .stdin(Stdio::null())
            .output()
            .await?;
        Ok(GitOutput {
            success: out.status.success(),
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).trim().to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        })
    }

    /// Tip of `refs/heads/<branch>`, or `None` when absent.
    pub async fn branch_tip(&self, branch: &str) -> std::io::Result<Option<String>> {
        let refname = format!("refs/heads/{branch}");
        self.resolve_commit(&refname).await
    }

    /// Resolve a revision to a commit SHA, or `None` when it names nothing.
    pub async fn resolve_commit(&self, rev: &str) -> std::io::Result<Option<String>> {
        let spec = format!("{rev}^{{commit}}");
        let out = self.run(&["rev-parse", "--verify", "--quiet", &spec]).await?;
        Ok(if out.success && !out.stdout.is_empty() {
            Some(out.stdout)
        } else {
            None
        })
    }

    /// Resolve a branch name first, then a raw object id.
    pub async fn resolve_branch_or_sha(&self, rev: &str) -> std::io::Result<Option<String>> {
        if let Some(sha) = self.branch_tip(rev).await? {
            return Ok(Some(sha));
        }
        if rev.len() >= 7 && rev.bytes().all(|b| b.is_ascii_hexdigit()) {
            return self.resolve_commit(rev).await;
        }
        Ok(None)
    }

    /// All branches with their tips, sorted by name.
    pub async fn branches(&self) -> std::io::Result<Vec<(String, String)>> {
        let out = self
            .run(&[
                "for-each-ref",
                "--sort=refname",
                "--format=%(refname:strip=2) %(objectname)",
                "refs/heads/",
            ])
            .await?;
        Ok(out
            .stdout
            .lines()
            .filter_map(|l| l.rsplit_once(' '))
            .map(|(n, s)| (n.to_string(), s.to_string()))
            .collect())
    }

    /// Create `refs/heads/<branch>` at `sha` only if absent: `update-ref` with
    /// the all-zero old value fails when the ref exists
    /// (<https://git-scm.com/docs/git-update-ref>).
    pub async fn create_branch(&self, branch: &str, sha: &str) -> std::io::Result<bool> {
        let zero = "0".repeat(sha.len());
        let refname = format!("refs/heads/{branch}");
        Ok(self.run(&["update-ref", &refname, sha, &zero]).await?.success)
    }

    /// Move `refs/heads/<branch>` from `old` to `new` atomically.
    pub async fn move_branch(&self, branch: &str, new: &str, old: &str) -> std::io::Result<bool> {
        let refname = format!("refs/heads/{branch}");
        Ok(self.run(&["update-ref", &refname, new, old]).await?.success)
    }

    /// Delete `refs/heads/<branch>`.
    pub async fn delete_branch(&self, branch: &str) -> std::io::Result<bool> {
        let refname = format!("refs/heads/{branch}");
        Ok(self.run(&["update-ref", "-d", &refname]).await?.success)
    }

    /// `(behind_by, ahead_by)` of `head` relative to `base`.
    pub async fn behind_ahead(&self, base: &str, head: &str) -> std::io::Result<(u32, u32)> {
        let range = format!("{base}...{head}");
        let out = self.run(&["rev-list", "--left-right", "--count", &range]).await?;
        let mut it = out.stdout.split_whitespace().map(|n| n.parse::<u32>().unwrap_or(0));
        Ok((it.next().unwrap_or(0), it.next().unwrap_or(0)))
    }

    /// Whether `ancestor` is an ancestor of (or equal to) `descendant`.
    pub async fn is_ancestor(&self, ancestor: &str, descendant: &str) -> std::io::Result<bool> {
        Ok(self.run(&["merge-base", "--is-ancestor", ancestor, descendant]).await?.success)
    }

    /// Merge base of two commits.
    pub async fn merge_base(&self, a: &str, b: &str) -> std::io::Result<Option<String>> {
        let out = self.run(&["merge-base", a, b]).await?;
        Ok(if out.success { Some(out.stdout) } else { None })
    }

    /// Create a two-parent merge commit of `head` into `base` without a
    /// worktree, as a forge does server-side: `merge-tree --write-tree`
    /// computes the merged tree (exit 1 on conflicts,
    /// <https://git-scm.com/docs/git-merge-tree>), `commit-tree` records it with
    /// parents `base` then `head`. Returns `None` on conflict.
    pub async fn merge_commit(
        &self,
        base: &str,
        head: &str,
        message: &str,
    ) -> std::io::Result<Option<String>> {
        let tree = self.run(&["merge-tree", "--write-tree", base, head]).await?;
        if !tree.success {
            if tree.code == Some(1) {
                return Ok(None);
            }
            return Err(std::io::Error::other(format!(
                "git merge-tree: {}",
                tree.stderr
            )));
        }
        let tree_sha = tree.stdout.lines().next().unwrap_or_default().to_string();
        let commit = self
            .run(&[
                "commit-tree",
                &tree_sha,
                "-p",
                base,
                "-p",
                head,
                "-m",
                message,
            ])
            .await?;
        if !commit.success {
            return Err(std::io::Error::other(format!(
                "git commit-tree: {}",
                commit.stderr
            )));
        }
        Ok(Some(commit.stdout))
    }
}

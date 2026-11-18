// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A fixture workspace of real git repositories for the ledger tests.
//!
//! No mocks: the ledger reads these repositories through the same `git`
//! commands it runs on a real workspace. Two repositories, as FM15's
//! verification asks: `product` (mainline `dev`, unstable `agents`) and
//! `spec-repo` (mainline `latest`).

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ah_areq_ledger::source::RepoRoles;
use ah_areq_ledger::{RolesSource, WorkspaceReader};
use ah_process_output::ReliableOutput;

pub struct Fixture {
    pub dir: tempfile::TempDir,
}

impl Fixture {
    /// The two repositories, each with one commit on its branches.
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let fixture = Self { dir };
        for (repo, branch) in [("product", "dev"), ("spec-repo", "latest")] {
            let path = fixture.repo(repo);
            std::fs::create_dir_all(&path).unwrap();
            fixture.git(repo, &["init", "-q", "-b", branch]);
            fixture.git(repo, &["config", "user.email", "fixture@example.invalid"]);
            fixture.git(repo, &["config", "user.name", "Fixture"]);
            fixture.git(repo, &["config", "commit.gpgsign", "false"]);
            fixture.git(repo, &["config", "tag.gpgsign", "false"]);
            fixture.git(repo, &["config", "core.hooksPath", "/dev/null"]);
        }
        fixture.commit_file(
            "product",
            "dev",
            "specs/Product.md",
            "# Product\n\n### P-AREQ1: Ledger works\n\nThe ledger works.\n\n### P-AREQ2: Maybe later [status:proposed]\n\nA proposal in a file.\n\n### P-AREQ3: Old idea [status:superseded by P-AREQ1]\n\nReplaced.\n",
        );
        fixture.git("product", &["branch", "agents", "dev"]);
        fixture.commit_file(
            "spec-repo",
            "latest",
            "specs/S.md",
            "# S\n\n### S-AREQ1: Spec repo requirement\n\nText.\n",
        );
        fixture
    }

    pub fn root(&self) -> &Path {
        self.dir.path()
    }

    pub fn repo(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub fn roles(&self) -> Vec<RepoRoles> {
        vec![
            RepoRoles {
                name: "product".into(),
                path: self.repo("product"),
                mainline: "dev".into(),
                unstable: Some("agents".into()),
                has_latest: false,
            },
            RepoRoles {
                name: "spec-repo".into(),
                path: self.repo("spec-repo"),
                mainline: "latest".into(),
                unstable: None,
                has_latest: true,
            },
        ]
    }

    pub fn reader(&self) -> WorkspaceReader {
        WorkspaceReader::new(self.root(), RolesSource::Fixed(self.roles()))
    }

    pub fn git(&self, repo: &str, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(self.repo(repo))
            .args(args)
            .stdin(Stdio::null())
            .reliable_output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// Write `content` to `path` on `branch` and commit it there.
    pub fn commit_file(&self, repo: &str, branch: &str, path: &str, content: &str) {
        // A new repository's branch is unborn until its first commit, and
        // cannot be checked out; HEAD already names it.
        if self.git(repo, &["symbolic-ref", "--short", "HEAD"]).trim() != branch {
            self.git(repo, &["checkout", "-q", branch]);
        }
        let file = self.repo(repo).join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, content).unwrap();
        self.git(repo, &["add", path]);
        self.git(repo, &["commit", "-q", "-m", &format!("edit {path}")]);
    }

    /// Fast-forward or merge `from` into `into`.
    pub fn merge(&self, repo: &str, from: &str, into: &str) {
        self.git(repo, &["checkout", "-q", into]);
        self.git(repo, &["merge", "-q", "--no-edit", from]);
    }

    pub fn plan(milestone_status: &str, cites: &str) -> String {
        format!(
            "#+TITLE: Plan\n* Milestones\n** M1: Build the ledger\n   :PROPERTIES:\n   :status: {milestone_status}\n   :END:\n\n   Delivers {cites}.\n"
        )
    }
}

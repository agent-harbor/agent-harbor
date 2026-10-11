// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A real **multi-repository workspace** for tests: a root checkout with member
//! repositories checked out inside it, nested submodules, and every repository
//! cloned from a local bare `file://` remote.
//!
//! The shared harness of the Workspace Repositories campaign
//! (`milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org`,
//! "Shared test harness"): later milestones extend it with project closures and
//! the two Git layouts rather than building their own.
//!
//! Every Git command the fixture runs uses an isolated global configuration
//! inside the fixture directory (`GIT_CONFIG_GLOBAL`, `GIT_CONFIG_NOSYSTEM`), so
//! the developer's own `~/.gitconfig` — signing, hooks, templates, URL rewrites —
//! cannot change what a test builds, and `protocol.file.allow=always` lets
//! submodules clone from the local remotes.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use tempfile::TempDir;

/// Errors from building or driving the fixture.
pub type FixtureError = Box<dyn std::error::Error + Send + Sync>;

/// A bare repository the fixture's checkouts clone from and push to.
#[derive(Debug, Clone)]
pub struct BareRemote {
    /// The bare repository directory.
    pub path: PathBuf,
    /// Its `file://` URL.
    pub url: String,
}

/// A built multi-repository workspace.
pub struct WorkspaceFixture {
    _dir: TempDir,
    /// The fixture's private directory (canonical). Holds `remotes/`, the
    /// workspace root, and anything a test adds beside it.
    pub base: PathBuf,
    /// The workspace root.
    pub root: PathBuf,
    /// Member checkouts, by name, in declaration order.
    pub members: Vec<(String, PathBuf)>,
    /// Nested submodules, as `(member, submodule path)` pairs.
    pub submodules: Vec<(String, PathBuf)>,
    /// The bare remote of every repository, by name.
    pub remotes: Vec<(String, BareRemote)>,
    git_config: PathBuf,
}

/// Builds a [`WorkspaceFixture`].
#[derive(Debug, Clone)]
pub struct WorkspaceFixtureBuilder {
    root_name: String,
    members: Vec<String>,
    submodules: Vec<(String, String)>,
}

impl Default for WorkspaceFixtureBuilder {
    fn default() -> Self {
        Self {
            root_name: "workspace".to_string(),
            members: Vec::new(),
            submodules: Vec::new(),
        }
    }
}

impl WorkspaceFixtureBuilder {
    /// The workspace root's directory name (default `workspace`).
    pub fn root_name(mut self, name: impl Into<String>) -> Self {
        self.root_name = name.into();
        self
    }

    /// A member repository checked out at `<root>/<name>`.
    pub fn member(mut self, name: impl Into<String>) -> Self {
        self.members.push(name.into());
        self
    }

    /// A submodule `name` nested in `member`, at `<root>/<member>/<name>`.
    pub fn nested_submodule(mut self, member: impl Into<String>, name: impl Into<String>) -> Self {
        self.submodules.push((member.into(), name.into()));
        self
    }

    /// Create the remotes, clone the root and the members, and add the
    /// submodules. The root ignores its members (they are separate repositories
    /// checked out inside it, not submodules of it).
    pub fn build(self) -> Result<WorkspaceFixture, FixtureError> {
        let dir = TempDir::new()?;
        let base = dunce::canonicalize(dir.path())?;
        let git_config = base.join("gitconfig");
        std::fs::write(
            &git_config,
            "[user]\n\tname = AH Fixture\n\temail = fixture@example.invalid\n\
             [commit]\n\tgpgsign = false\n[tag]\n\tgpgsign = false\n\
             [init]\n\tdefaultBranch = main\n[protocol \"file\"]\n\tallow = always\n\
             [gc]\n\tauto = 0\n[maintenance]\n\tauto = false\n",
        )?;
        let mut fixture = WorkspaceFixture {
            root: base.join(&self.root_name),
            _dir: dir,
            base,
            members: Vec::new(),
            submodules: Vec::new(),
            remotes: Vec::new(),
            git_config,
        };

        let root_remote = fixture.create_remote(&self.root_name)?;
        fixture.clone_into(&root_remote, &fixture.root.clone())?;
        if !self.members.is_empty() {
            let ignore: String = self.members.iter().map(|m| format!("/{m}/\n")).collect();
            fixture.commit_files(
                &fixture.root.clone(),
                &[(".gitignore", ignore.as_str())],
                "ignore member checkouts",
            )?;
        }

        for member in &self.members {
            let remote = fixture.create_remote(member)?;
            let path = fixture.root.join(member);
            fixture.clone_into(&remote, &path)?;
            fixture.members.push((member.clone(), path));
        }

        for (member, name) in &self.submodules {
            let member_path = fixture.member(member)?;
            let remote = fixture.create_remote(name)?;
            fixture.git(
                &member_path,
                &["submodule", "add", "--quiet", &remote.url, name],
            )?;
            fixture.git(
                &member_path,
                &["commit", "--quiet", "-m", &format!("add {name}")],
            )?;
            fixture.submodules.push((member.clone(), member_path.join(name)));
        }
        Ok(fixture)
    }
}

impl WorkspaceFixture {
    /// Start building a fixture.
    pub fn builder() -> WorkspaceFixtureBuilder {
        WorkspaceFixtureBuilder::default()
    }

    /// The checkout of member `name`.
    pub fn member(&self, name: &str) -> Result<PathBuf, FixtureError> {
        self.members
            .iter()
            .find(|(member, _)| member == name)
            .map(|(_, path)| path.clone())
            .ok_or_else(|| format!("no member named {name}").into())
    }

    /// The bare remote of repository `name`.
    pub fn remote(&self, name: &str) -> Result<&BareRemote, FixtureError> {
        self.remotes
            .iter()
            .find(|(remote, _)| remote == name)
            .map(|(_, remote)| remote)
            .ok_or_else(|| format!("no remote named {name}").into())
    }

    /// Run `git -C dir <args>` with the fixture's isolated configuration and
    /// return its trimmed stdout.
    pub fn git(&self, dir: &Path, args: &[&str]) -> Result<String, FixtureError> {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", &self.git_config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .output()?;
        if !output.status.success() {
            return Err(format!(
                "git -C {} {} failed: {}",
                dir.display(),
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            )
            .into());
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    /// Write `files` (paths relative to `repo`), commit them, and return the new
    /// commit id.
    pub fn commit_files(
        &self,
        repo: &Path,
        files: &[(&str, &str)],
        message: &str,
    ) -> Result<String, FixtureError> {
        for (relative, content) in files {
            let path = repo.join(relative);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path, content)?;
            self.git(repo, &["add", "--", relative])?;
        }
        self.git(repo, &["commit", "--quiet", "-m", message])?;
        self.git(repo, &["rev-parse", "HEAD"])
    }

    /// Clone repository `name`'s remote to `dest` — an independent checkout of the
    /// same repository, e.g. an unrelated sibling of the workspace.
    pub fn clone_remote(&self, name: &str, dest: &Path) -> Result<(), FixtureError> {
        let remote = self.remote(name)?.clone();
        self.clone_into(&remote, dest)
    }

    /// Move the workspace root to `new_root` (created parents included), and
    /// repoint every recorded path. The checkouts move as directories, as a user
    /// moving a workspace would; nothing is re-cloned.
    pub fn move_root(&mut self, new_root: &Path) -> Result<(), FixtureError> {
        if let Some(parent) = new_root.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::rename(&self.root, new_root)?;
        let old_root = std::mem::replace(&mut self.root, new_root.to_path_buf());
        let rebase = |path: &PathBuf| -> PathBuf {
            path.strip_prefix(&old_root)
                .map(|rest| new_root.join(rest))
                .unwrap_or(path.clone())
        };
        for (_, path) in &mut self.members {
            *path = rebase(path);
        }
        for (_, path) in &mut self.submodules {
            *path = rebase(path);
        }
        Ok(())
    }

    /// Create `remotes/<name>.git`, seeded with one commit on `main`.
    fn create_remote(&mut self, name: &str) -> Result<BareRemote, FixtureError> {
        let remotes = self.base.join("remotes");
        std::fs::create_dir_all(&remotes)?;
        let path = remotes.join(format!("{name}.git"));
        self.git(
            &remotes,
            &[
                "init",
                "--quiet",
                "--bare",
                "-b",
                "main",
                &format!("{name}.git"),
            ],
        )?;
        let url = format!("file://{}", path.display());

        let seed = self.base.join("seed").join(name);
        std::fs::create_dir_all(&seed)?;
        self.git(&seed, &["init", "--quiet", "-b", "main"])?;
        self.commit_files(
            &seed,
            &[("README.md", &format!("# {name}\n"))],
            "initial commit",
        )?;
        self.git(&seed, &["push", "--quiet", &url, "main"])?;
        std::fs::remove_dir_all(&seed)?;

        let remote = BareRemote { path, url };
        self.remotes.push((name.to_string(), remote.clone()));
        Ok(remote)
    }

    fn clone_into(&self, remote: &BareRemote, dest: &Path) -> Result<(), FixtureError> {
        let parent = dest.parent().ok_or("clone destination has no parent")?;
        std::fs::create_dir_all(parent)?;
        let name = dest
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("clone destination has no name")?;
        self.git(parent, &["clone", "--quiet", &remote.url, name])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fixture really is what it says: separate repositories with `file://`
    /// origins, members inside the root, and a submodule inside a member.
    #[test]
    fn builds_a_root_with_members_and_a_nested_submodule() {
        if !super::super::git_available() {
            panic!("git is required to build the multi-repository fixture");
        }
        let fixture = WorkspaceFixture::builder()
            .member("alpha")
            .member("beta")
            .nested_submodule("alpha", "vendored")
            .build()
            .expect("build fixture");
        assert!(fixture.root.join(".git").is_dir());
        for (name, path) in &fixture.members {
            assert!(path.join(".git").is_dir(), "{name} is a repository");
            let origin = fixture.git(path, &["remote", "get-url", "origin"]).expect("origin");
            assert!(origin.starts_with("file://"), "{name}: {origin}");
        }
        let (_, submodule) = &fixture.submodules[0];
        assert!(
            submodule.join(".git").is_file(),
            "a submodule's .git is a file"
        );
        // The root does not track its members.
        let status = fixture.git(&fixture.root, &["status", "--porcelain"]).expect("status");
        assert!(status.is_empty(), "root is clean: {status}");
    }
}

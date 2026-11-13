// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A real **multi-repository workspace** for tests: a root checkout with member
//! repositories checked out inside it, nested submodules, and every repository
//! cloned from a local bare `file://` remote.
//!
//! The shared harness of the Workspace Repositories campaign
//! (`milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org`,
//! "Shared test harness"). Beyond independent clones it builds:
//!
//! - a **project closure**: projects grouping members, and dependencies between
//!   members, rendered as the plain Git materializer's membership file
//!   ([`WorkspaceFixture::membership_toml`]) and committed to the root;
//! - the **two supported Git layouts** of a multi-repository checkout
//!   ([`GitLayout`]): each member's `.git` alternated by an *absolute* path into a
//!   host-wide clones cache (the layout `repro` creates), or each member's `.git`
//!   a symlink into `.repo/projects/` with its objects in `.repo/project-objects/`
//!   (the layout of the retired `repo` tool).
//!
//! Every Git command the fixture runs uses an isolated global configuration
//! inside the fixture directory (`GIT_CONFIG_GLOBAL`, `GIT_CONFIG_NOSYSTEM`), so
//! the developer's own `~/.gitconfig` — signing, hooks, templates, URL rewrites —
//! cannot change what a test builds, and `protocol.file.allow=always` lets
//! submodules clone from the local remotes.

use ah_process_output::ReliableOutput;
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

/// How the members' Git directories are laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GitLayout {
    /// Each member is an ordinary, self-contained clone.
    #[default]
    Independent,
    /// Each member has a real `.git` whose `objects/info/alternates` holds an
    /// absolute path into `<base>/clones-cache/localhost/fixture/<name>.git`,
    /// a bare clone that also carries the workspace's branch under
    /// `refs/cache/<workspace>/<branch>`.
    ClonesCache,
    /// Each member's `.git` is a symlink to `<root>/.repo/projects/<name>.git`,
    /// whose objects are alternated into `<root>/.repo/project-objects/<name>.git`.
    LegacyRepo,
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
    /// The members' Git layout.
    pub layout: GitLayout,
    /// The clones cache ([`GitLayout::ClonesCache`] only).
    pub clones_cache: Option<PathBuf>,
    /// Projects and their members, in declaration order.
    pub projects: Vec<(String, Vec<String>)>,
    /// Dependencies between members, as `(member, dependency)` pairs.
    pub dependencies: Vec<(String, String)>,
    git_config: PathBuf,
}

/// Builds a [`WorkspaceFixture`].
#[derive(Debug, Clone)]
pub struct WorkspaceFixtureBuilder {
    root_name: String,
    members: Vec<String>,
    submodules: Vec<(String, String)>,
    layout: GitLayout,
    projects: Vec<(String, Vec<String>)>,
    dependencies: Vec<(String, String)>,
}

impl Default for WorkspaceFixtureBuilder {
    fn default() -> Self {
        Self {
            root_name: "workspace".to_string(),
            members: Vec::new(),
            submodules: Vec::new(),
            layout: GitLayout::Independent,
            projects: Vec::new(),
            dependencies: Vec::new(),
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

    /// Lay the members' Git directories out as `layout`.
    pub fn git_layout(mut self, layout: GitLayout) -> Self {
        self.layout = layout;
        self
    }

    /// A project grouping `members` (each must also be declared with
    /// [`member`](Self::member)).
    pub fn project(mut self, name: impl Into<String>, members: &[&str]) -> Self {
        self.projects
            .push((name.into(), members.iter().map(|m| m.to_string()).collect()));
        self
    }

    /// Member `member` depends on member `dependency`.
    pub fn depends_on(mut self, member: impl Into<String>, dependency: impl Into<String>) -> Self {
        self.dependencies.push((member.into(), dependency.into()));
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
            layout: self.layout,
            clones_cache: None,
            projects: self.projects.clone(),
            dependencies: self.dependencies.clone(),
            git_config,
        };
        for (project, members) in &self.projects {
            for member in members {
                if !self.members.contains(member) {
                    return Err(
                        format!("project {project} lists undeclared member {member}").into(),
                    );
                }
            }
        }
        for (member, dependency) in &self.dependencies {
            if !self.members.contains(member) || !self.members.contains(dependency) {
                return Err(format!(
                    "dependency {member} -> {dependency} names an undeclared member"
                )
                .into());
            }
        }

        let root_remote = fixture.create_remote(&self.root_name)?;
        fixture.clone_into(&root_remote, &fixture.root.clone())?;
        if !self.members.is_empty() {
            let mut ignore: String = self.members.iter().map(|m| format!("/{m}/\n")).collect();
            if self.layout == GitLayout::LegacyRepo {
                ignore.push_str("/.repo/\n");
            }
            fixture.commit_files(
                &fixture.root.clone(),
                &[(".gitignore", ignore.as_str())],
                "ignore member checkouts",
            )?;
        }

        for member in &self.members {
            let remote = fixture.create_remote(member)?;
            let path = fixture.root.join(member);
            match self.layout {
                GitLayout::Independent => fixture.clone_into(&remote, &path)?,
                GitLayout::ClonesCache => fixture.clone_through_cache(member, &remote, &path)?,
                GitLayout::LegacyRepo => fixture.clone_legacy_repo(member, &remote, &path)?,
            }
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

    /// The isolated global Git configuration every fixture command uses. A
    /// test that runs Git in other processes (a materializer, `ah`) points
    /// `GIT_CONFIG_GLOBAL` at it, with `GIT_CONFIG_NOSYSTEM=1`, so the
    /// developer's own configuration cannot change what they do.
    pub fn git_config(&self) -> &Path {
        &self.git_config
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
        let mut command = std::process::Command::new("git");
        super::isolate_from_ambient_repository(&mut command);
        let output = command
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", &self.git_config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .reliable_output()?;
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

    /// The plain Git materializer's membership file for this fixture: every
    /// member at `<name>`, fetched from its bare remote at `main`, with the
    /// declared dependencies and projects.
    pub fn membership_toml(&self) -> Result<String, FixtureError> {
        let mut text = String::new();
        for (name, _) in &self.members {
            let remote = self.remote(name)?;
            text.push_str(&format!(
                "[repositories.{name}]\npath = \"{name}\"\nurl = \"{}\"\nref = \"main\"\n",
                remote.url
            ));
            let dependencies: Vec<String> = self
                .dependencies
                .iter()
                .filter(|(member, _)| member == name)
                .map(|(_, dependency)| format!("\"{dependency}\""))
                .collect();
            if !dependencies.is_empty() {
                text.push_str(&format!("depends-on = [{}]\n", dependencies.join(", ")));
            }
            text.push('\n');
        }
        for (project, members) in &self.projects {
            let members: Vec<String> = members.iter().map(|m| format!("\"{m}\"")).collect();
            text.push_str(&format!(
                "[projects.{project}]\nrepositories = [{}]\n\n",
                members.join(", ")
            ));
        }
        Ok(text)
    }

    /// Commit [`membership_toml`](Self::membership_toml) at `path` in the root,
    /// push it to the root's remote, and return the commit.
    pub fn commit_membership(&self, path: &str) -> Result<String, FixtureError> {
        let text = self.membership_toml()?;
        let commit = self.commit_files(&self.root, &[(path, text.as_str())], "membership")?;
        self.git(&self.root, &["push", "--quiet", "origin", "HEAD:main"])?;
        Ok(commit)
    }

    /// Commit `files` in member `name`, push to its remote's `main`, and
    /// return the commit.
    pub fn commit_and_push(
        &self,
        name: &str,
        files: &[(&str, &str)],
        message: &str,
    ) -> Result<String, FixtureError> {
        let path = self.member(name)?;
        let commit = self.commit_files(&path, files, message)?;
        self.git(&path, &["push", "--quiet", "origin", "HEAD:main"])?;
        Ok(commit)
    }

    /// [`GitLayout::ClonesCache`]: a bare clone in the clones cache, then the
    /// member cloned with `--reference` to it (an absolute alternates path),
    /// and the member's branch recorded in the cache under
    /// `refs/cache/<workspace>/<branch>`.
    fn clone_through_cache(
        &mut self,
        name: &str,
        remote: &BareRemote,
        dest: &Path,
    ) -> Result<(), FixtureError> {
        let cache = self.base.join("clones-cache").join("localhost").join("fixture");
        std::fs::create_dir_all(&cache)?;
        let bare = cache.join(format!("{name}.git"));
        self.git(
            &cache,
            &[
                "clone",
                "--quiet",
                "--bare",
                &remote.url,
                &bare.display().to_string(),
            ],
        )?;
        let parent = dest.parent().ok_or("clone destination has no parent")?;
        self.git(
            parent,
            &[
                "clone",
                "--quiet",
                "--reference",
                &bare.display().to_string(),
                &remote.url,
                &dest.display().to_string(),
            ],
        )?;
        let workspace = self
            .root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.git(
            dest,
            &[
                "push",
                "--quiet",
                &bare.display().to_string(),
                &format!("HEAD:refs/cache/{workspace}/main"),
            ],
        )?;
        self.clones_cache = Some(self.base.join("clones-cache"));
        Ok(())
    }

    /// [`GitLayout::LegacyRepo`]: objects in `.repo/project-objects/<name>.git`,
    /// the Git directory in `.repo/projects/<name>.git` alternated into it, and
    /// the member's `.git` a relative symlink to that Git directory.
    fn clone_legacy_repo(
        &self,
        name: &str,
        remote: &BareRemote,
        dest: &Path,
    ) -> Result<(), FixtureError> {
        let repo_dir = self.root.join(".repo");
        let objects = repo_dir.join("project-objects").join(format!("{name}.git"));
        let projects = repo_dir.join("projects");
        std::fs::create_dir_all(objects.parent().ok_or("no parent")?)?;
        std::fs::create_dir_all(&projects)?;
        self.git(
            &repo_dir,
            &[
                "clone",
                "--quiet",
                "--bare",
                &remote.url,
                &objects.display().to_string(),
            ],
        )?;
        let staging = repo_dir.join(format!("staging-{name}"));
        self.git(
            &repo_dir,
            &[
                "clone",
                "--quiet",
                "--no-checkout",
                "--reference",
                &objects.display().to_string(),
                &remote.url,
                &staging.display().to_string(),
            ],
        )?;
        let gitdir = projects.join(format!("{name}.git"));
        std::fs::rename(staging.join(".git"), &gitdir)?;
        std::fs::remove_dir_all(&staging)?;
        std::fs::create_dir_all(dest)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(format!("../.repo/projects/{name}.git"), dest.join(".git"))?;
        #[cfg(not(unix))]
        return Err("the legacy .repo/ layout needs symlinks".into());
        #[cfg(unix)]
        {
            self.git(dest, &["checkout", "--quiet", "-f", "main"])?;
            Ok(())
        }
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

    /// The clones-cache layout: each member's `.git` is a real directory whose
    /// alternates file holds an absolute path into the cache, and the cache
    /// carries the workspace's branch under `refs/cache/`.
    #[test]
    fn builds_the_clones_cache_layout() {
        let fixture = WorkspaceFixture::builder()
            .member("alpha")
            .member("beta")
            .git_layout(GitLayout::ClonesCache)
            .build()
            .expect("build fixture");
        let cache = fixture.clones_cache.clone().expect("a clones cache");
        for (name, path) in &fixture.members {
            assert!(path.join(".git").is_dir(), "{name}: a real .git");
            let alternates = std::fs::read_to_string(path.join(".git/objects/info/alternates"))
                .expect("alternates");
            let target = PathBuf::from(alternates.trim());
            assert!(
                target.is_absolute(),
                "{name}: absolute alternates {target:?}"
            );
            assert!(
                target.starts_with(&cache),
                "{name}: into the cache {target:?}"
            );
            let cached = fixture
                .git(
                    &target.join(".."),
                    &["rev-parse", "refs/cache/workspace/main"],
                )
                .expect("cache ref");
            let head = fixture.git(path, &["rev-parse", "HEAD"]).expect("head");
            assert_eq!(cached, head, "{name}: the cache carries the branch");
            let status = fixture.git(path, &["status", "--porcelain"]).expect("status");
            assert!(status.is_empty(), "{name}: clean checkout");
        }
    }

    /// The legacy `.repo/` layout: each member's `.git` is a symlink into
    /// `.repo/projects/`, whose objects come from `.repo/project-objects/`, and
    /// Git works in the member.
    #[test]
    fn builds_the_legacy_repo_layout() {
        let fixture = WorkspaceFixture::builder()
            .member("alpha")
            .git_layout(GitLayout::LegacyRepo)
            .build()
            .expect("build fixture");
        let path = fixture.member("alpha").expect("alpha");
        let link = std::fs::read_link(path.join(".git")).expect(".git is a symlink");
        assert_eq!(link, PathBuf::from("../.repo/projects/alpha.git"));
        let alternates = std::fs::read_to_string(
            fixture.root.join(".repo/projects/alpha.git/objects/info/alternates"),
        )
        .expect("alternates");
        assert!(alternates.trim().ends_with(".repo/project-objects/alpha.git/objects"));
        assert!(
            path.join("README.md").is_file(),
            "the worktree is checked out"
        );
        let status = fixture.git(&path, &["status", "--porcelain"]).expect("status");
        assert!(status.is_empty(), "clean member: {status}");
        let root_status = fixture.git(&fixture.root, &["status", "--porcelain"]).expect("status");
        assert!(
            root_status.is_empty(),
            "the root ignores .repo/: {root_status}"
        );
    }

    /// Projects and dependencies render as a membership file naming each
    /// member's remote, and undeclared members are refused.
    #[test]
    fn renders_the_project_closure_as_membership() {
        let fixture = WorkspaceFixture::builder()
            .member("app")
            .member("lib")
            .project("web", &["app"])
            .depends_on("app", "lib")
            .build()
            .expect("build fixture");
        let text = fixture.membership_toml().expect("membership");
        assert!(text.contains("[repositories.app]"), "{text}");
        assert!(text.contains("depends-on = [\"lib\"]"), "{text}");
        assert!(
            text.contains("[projects.web]\nrepositories = [\"app\"]"),
            "{text}"
        );
        assert!(
            text.contains(&fixture.remote("lib").expect("lib").url),
            "{text}"
        );
        let refused = WorkspaceFixture::builder().member("a").project("p", &["b"]).build();
        assert!(refused.is_err());
    }
}

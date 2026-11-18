// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Git repository test helpers for unit and integration testing.
//!
//! This module provides utilities for creating and managing Git repositories
//! for testing purposes, similar to the Ruby `setup_repo` method but tailored
//! for Rust testing needs.

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tempfile::TempDir;
use tokio::process::Command;

pub mod git_http;
pub mod multi_repo;
pub mod reprobuild;

fn git_runtime_config_args() -> [&'static str; 4] {
    ["-c", "gc.auto=0", "-c", "maintenance.auto=false"]
}

/// The environment variables that tell Git *which* repository, index, object
/// store or ref namespace to operate on, overriding the working directory and
/// `-C`. They are the repository-locating variables of git(1), "ENVIRONMENT
/// VARIABLES" -> "The Git Repository":
/// <https://git-scm.com/docs/git#_the_git_repository>.
///
/// Git exports some of them to the processes it starts: hooks run with
/// `GIT_DIR` set (and `GIT_INDEX_FILE` in `pre-commit`), and a
/// `git bisect run` script inherits the environment of the shell that started
/// it. A test started from there that runs `git init` in a temporary directory
/// re-initializes the exported repository instead, without a work tree — that
/// is how a bisect of this repository set `core.bare=true` in the real
/// checkout's `.git/config`. Fixtures that build their own repositories must
/// never inherit these.
pub const REPOSITORY_LOCATING_GIT_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_CEILING_DIRECTORIES",
];

/// Remove every [`REPOSITORY_LOCATING_GIT_ENV`] variable from `command`, so
/// the Git it runs finds its repository from its working directory (or `-C`)
/// alone. Every Git invocation a test fixture makes should go through this.
pub fn isolate_from_ambient_repository(
    command: &mut std::process::Command,
) -> &mut std::process::Command {
    for variable in REPOSITORY_LOCATING_GIT_ENV {
        command.env_remove(variable);
    }
    command
}

fn std_git_command() -> std::process::Command {
    let mut command = std::process::Command::new("git");
    isolate_from_ambient_repository(&mut command);
    // Test repositories are short-lived and frequently created in parallel.
    // Disable automatic Git maintenance so helper calls do not leave detached
    // `git maintenance`/`git gc --auto` processes behind after a test returns.
    //
    // Git config reference:
    // https://git-scm.com/docs/git-config#Documentation/git-config.txt-gcauto
    // https://git-scm.com/docs/git-config#Documentation/git-config.txt-maintenanceauto
    command.args(git_runtime_config_args());
    command.env("GIT_TERMINAL_PROMPT", "0");
    command
}

fn git_command() -> Command {
    let mut command = Command::new("git");
    isolate_from_ambient_repository(command.as_std_mut());
    command.args(git_runtime_config_args());
    command.env("GIT_TERMINAL_PROMPT", "0");
    command
}

/// Check if git is available on the system.
pub fn git_available() -> bool {
    std_git_command()
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Configuration options for git repository creation.
#[derive(Debug, Clone)]
pub struct GitRepoConfig {
    /// Git user email (default: "test@example.com")
    pub user_email: String,
    /// Git user name (default: "Test User")
    pub user_name: String,
    /// Whether to disable GPG signing (default: true)
    pub disable_gpg_signing: bool,
    /// Whether to create an initial commit with README.md (default: true)
    pub create_initial_commit: bool,
    /// Initial commit message (default: "Initial commit")
    pub initial_commit_message: String,
}

impl GitRepoConfig {
    /// Create a new GitRepoConfig with default values, allowing fluent configuration.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ah_repo::test_helpers::GitRepoConfig;
    ///
    /// // Use all defaults
    /// let config = GitRepoConfig::new();
    ///
    /// // Customize specific fields with fluent API
    /// let config = GitRepoConfig::new()
    ///     .user_email("custom@example.com")
    ///     .user_name("Custom User")
    ///     .create_initial_commit(false);
    /// ```
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the git user email.
    pub fn user_email(mut self, email: impl Into<String>) -> Self {
        self.user_email = email.into();
        self
    }

    /// Set the git user name.
    pub fn user_name(mut self, name: impl Into<String>) -> Self {
        self.user_name = name.into();
        self
    }

    /// Set whether to disable GPG signing (default: true).
    pub fn disable_gpg_signing(mut self, disable: bool) -> Self {
        self.disable_gpg_signing = disable;
        self
    }

    /// Set whether to create an initial commit (default: true).
    pub fn create_initial_commit(mut self, create: bool) -> Self {
        self.create_initial_commit = create;
        self
    }

    /// Set the initial commit message.
    pub fn initial_commit_message(mut self, message: impl Into<String>) -> Self {
        self.initial_commit_message = message.into();
        self
    }
}

impl Default for GitRepoConfig {
    fn default() -> Self {
        Self {
            user_email: "test@example.com".to_string(),
            user_name: "Test User".to_string(),
            disable_gpg_signing: true,
            create_initial_commit: true,
            initial_commit_message: "Initial commit".to_string(),
        }
    }
}

/// A Git test repository with local and remote setup.
pub struct GitTestRepo {
    /// Temporary directory containing the local repository
    pub local_repo: TempDir,
    /// Temporary directory containing the bare remote repository
    pub remote_repo: TempDir,
    /// Path to the local repository
    pub local_path: PathBuf,
    /// Path to the remote repository
    pub remote_path: PathBuf,
}

/// Information about a simple git repository (no remote).
pub struct SimpleGitRepo {
    /// Temporary directory containing the repository
    pub repo: TempDir,
    /// Path to the repository
    pub path: PathBuf,
}

/// Create a new git test repository with local and remote setup.
///
/// This is similar to the Ruby `setup_repo(:git)` method but returns
/// structured data for easier testing.
pub async fn create_git_repo_with_remote(
    config: Option<GitRepoConfig>,
) -> Result<GitTestRepo, Box<dyn std::error::Error>> {
    let config = config.unwrap_or_default();
    let remote_repo = TempDir::new()?;
    let local_repo = TempDir::new()?;

    let remote_path = remote_repo.path().to_path_buf();
    let local_path = local_repo.path().to_path_buf();

    // Create bare remote repository
    let status = git_command()
        .args(["init", "--bare"])
        .current_dir(&remote_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await?;

    if !status.success() {
        return Err("Failed to create bare remote repository".into());
    }

    // Create local repository and commit
    initialize_git_repo_with_config(&local_path, &config)?;

    // Add remote
    let status = git_command()
        .args(["remote", "add", "origin", &remote_path.to_string_lossy()])
        .current_dir(&local_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await?;

    if !status.success() {
        return Err("Failed to add remote".into());
    }

    Ok(GitTestRepo {
        local_repo,
        remote_repo,
        local_path,
        remote_path,
    })
}

/// Create a simple git repository in a temporary directory.
pub async fn create_git_repo(
    config: Option<GitRepoConfig>,
) -> Result<SimpleGitRepo, Box<dyn std::error::Error>> {
    let config = config.unwrap_or_default();
    let repo = TempDir::new()?;
    let path = repo.path().to_path_buf();

    initialize_git_repo_with_config(&path, &config)?;

    Ok(SimpleGitRepo { repo, path })
}

/// Initialize git repository on an existing directory with the given configuration.
pub fn initialize_git_repo_with_config(
    repo_path: &Path,
    config: &GitRepoConfig,
) -> Result<(), Box<dyn std::error::Error>> {
    // Initialize git repo
    let status = std_git_command()
        .args(["init", "-b", "main"])
        .current_dir(repo_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;

    if !status.success() {
        return Err("Failed to initialize git repository".into());
    }

    // Configure git
    let mut config_commands = vec![
        vec!["config", "user.email", &config.user_email],
        vec!["config", "user.name", &config.user_name],
    ];

    if config.disable_gpg_signing {
        config_commands.push(vec!["config", "commit.gpgsign", "false"]);
        config_commands.push(vec!["config", "tag.gpgsign", "false"]);
    }

    for args in config_commands {
        let status = std_git_command()
            .args(&args)
            .current_dir(repo_path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;

        if !status.success() {
            return Err(format!("Failed to configure git: {:?}", args).into());
        }
    }

    // Create initial commit if requested
    if config.create_initial_commit {
        std::fs::write(repo_path.join("README.md"), "Initial content")?;
        let status = std_git_command()
            .args(["add", "README.md"])
            .current_dir(repo_path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;

        if !status.success() {
            return Err("Failed to stage initial file".into());
        }

        let output = std_git_command()
            .args(["commit", "-m", &config.initial_commit_message])
            .current_dir(repo_path)
            .reliable_output()?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("Failed to create initial commit: {}", stderr).into());
        }
    }

    Ok(())
}

/// Initialize git repository on an existing directory with default configuration.
pub fn initialize_git_repo(repo_path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    initialize_git_repo_with_config(repo_path, &GitRepoConfig::default())
}

/// Create a commit in an existing git repository.
pub async fn create_commit(
    repo_path: &Path,
    filename: &str,
    content: &str,
    message: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    tokio::fs::write(repo_path.join(filename), content).await?;

    let status = git_command()
        .args(["add", filename])
        .current_dir(repo_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await?;

    if !status.success() {
        return Err(format!("Failed to stage {}", filename).into());
    }

    let status = git_command()
        .args(["commit", "-m", message])
        .current_dir(repo_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await?;

    if !status.success() {
        return Err(format!("Failed to commit: {}", message).into());
    }

    // Get the commit hash
    let output = git_command()
        .args(["rev-parse", "HEAD"])
        .current_dir(repo_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await?;

    if !output.status.success() {
        return Err("Failed to get commit hash".into());
    }

    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Stage a file in an existing git repository without committing.
pub async fn stage_file(
    repo_path: &Path,
    filename: &str,
    content: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    tokio::fs::write(repo_path.join(filename), content).await?;

    let status = git_command()
        .args(["add", filename])
        .current_dir(repo_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await?;

    if !status.success() {
        return Err(format!("Failed to stage {}", filename).into());
    }

    Ok(())
}

/// Create an uncommitted file in an existing git repository.
pub async fn create_uncommitted_file(
    repo_path: &Path,
    filename: &str,
    content: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    tokio::fs::write(repo_path.join(filename), content).await?;
    Ok(())
}

/// Get the current git status (porcelain format) for an existing repository.
pub async fn git_status(repo_path: &Path) -> Result<String, Box<dyn std::error::Error>> {
    let output = git_command()
        .args(["status", "--porcelain"])
        .current_dir(repo_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await?;

    if !output.status.success() {
        return Err("Failed to get git status".into());
    }

    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// Push the current branch to the remote.
pub async fn push_to_remote(repo_path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let status = git_command()
        .args(["push", "-u", "origin", "main"])
        .current_dir(repo_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await?;

    if !status.success() {
        return Err("Failed to push to remote".into());
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies test Git helpers cannot spawn automatic maintenance helpers.
    #[test]
    fn test_git_helpers_disable_auto_maintenance() {
        let command = std_git_command();

        assert_eq!(command.get_program().to_string_lossy(), "git");

        let args: Vec<_> =
            command.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        let expected_args: Vec<_> =
            git_runtime_config_args().into_iter().map(str::to_string).collect();
        assert_eq!(args, expected_args);

        let terminal_prompt = command
            .get_envs()
            .find_map(|(key, value)| {
                (key == std::ffi::OsStr::new("GIT_TERMINAL_PROMPT"))
                    .then(|| value.map(|value| value.to_string_lossy().into_owned()))
            })
            .flatten();
        assert_eq!(terminal_prompt.as_deref(), Some("0"));
    }

    /// Set in the child process of
    /// [`fixtures_ignore_an_inherited_repository_environment`]; the child test
    /// [`ambient_git_env_child`] does its work only when it is present.
    const AMBIENT_GIT_ENV_CHILD: &str = "AH_REPO_TEST_AMBIENT_GIT_ENV_CHILD";
    /// Printed by the child once all of its work succeeded, so the parent can
    /// tell "ran and passed" from "the filter matched nothing".
    const AMBIENT_GIT_ENV_CHILD_DONE: &str = "ambient-git-env-child: done";

    /// Everything a Git command run in the sentinel could have changed: its
    /// configuration (`core.bare` is what a stray `git init` flips), `HEAD`,
    /// index, and every ref.
    fn sentinel_state(sentinel: &Path) -> (Vec<u8>, Vec<u8>, Vec<u8>, String) {
        let git_dir = sentinel.join(".git");
        let refs = std_git_command()
            .args(["for-each-ref", "--format=%(refname) %(objectname)"])
            .current_dir(sentinel)
            .reliable_output()
            .expect("list sentinel refs");
        assert!(refs.status.success(), "for-each-ref in the sentinel");
        (
            std::fs::read(git_dir.join("config")).expect("sentinel config"),
            std::fs::read(git_dir.join("HEAD")).expect("sentinel HEAD"),
            std::fs::read(git_dir.join("index")).expect("sentinel index"),
            String::from_utf8_lossy(&refs.stdout).into_owned(),
        )
    }

    /// Re-run this test binary's [`ambient_git_env_child`] with `ambient` set,
    /// then check `sentinel` came out byte-for-byte unchanged and the child did
    /// all of its work.
    fn run_child_against_sentinel(case: &str, sentinel: &Path, ambient: &[(&str, PathBuf)]) {
        let before = sentinel_state(sentinel);
        let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
        command
            .args([
                "test_helpers::tests::ambient_git_env_child",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(AMBIENT_GIT_ENV_CHILD, "1")
            .stdin(Stdio::null());
        for (variable, value) in ambient {
            command.env(variable, value);
        }
        let output = command.reliable_output().expect("run the child test");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        // The sentinel first: it is the claim under test, and a fixture that
        // followed the inherited variables usually also fails the child, which
        // would otherwise hide what it did to the sentinel.
        assert_eq!(
            sentinel_state(sentinel),
            before,
            "{case}: a fixture wrote into the repository named by the inherited \
             environment\nchild stderr:\n{stderr}"
        );
        assert!(
            output.status.success(),
            "{case}: child failed: {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status
        );
        assert!(
            stdout.contains(AMBIENT_GIT_ENV_CHILD_DONE),
            "{case}: the child test did not run its body\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }

    /// Regression: the fixtures used to inherit `GIT_DIR` and friends, so a
    /// test run from a Git hook or `git bisect run` re-initialized and
    /// committed into the exported repository (and set `core.bare=true` in it)
    /// instead of its temporary one.
    ///
    /// The ambient environment is process-global, so it is set on a child
    /// re-execution of this test binary rather than with `set_var` here, where
    /// it would leak into concurrently running tests. Two cases: `GIT_DIR`
    /// alone, which is what a hook exports and what flipped `core.bare` (a
    /// `git init` with no work tree), and every repository-locating variable
    /// at once.
    #[test]
    fn fixtures_ignore_an_inherited_repository_environment() {
        let sentinel_dir = TempDir::new().expect("sentinel dir");
        let sentinel = sentinel_dir.path();
        initialize_git_repo(sentinel).expect("sentinel repository");
        let git_dir = sentinel.join(".git");

        run_child_against_sentinel("GIT_DIR alone", sentinel, &[("GIT_DIR", git_dir.clone())]);
        run_child_against_sentinel(
            "every repository-locating variable",
            sentinel,
            &[
                ("GIT_DIR", git_dir.clone()),
                ("GIT_WORK_TREE", sentinel.to_path_buf()),
                ("GIT_INDEX_FILE", git_dir.join("index")),
                ("GIT_COMMON_DIR", git_dir.clone()),
                ("GIT_OBJECT_DIRECTORY", git_dir.join("objects")),
                ("GIT_NAMESPACE", PathBuf::from("ambient")),
            ],
        );
    }

    /// The child half of [`fixtures_ignore_an_inherited_repository_environment`]:
    /// drives every fixture entry point with the repository-locating variables
    /// set to the parent's sentinel, and checks each fixture landed in its own
    /// temporary repository. A no-op unless the parent started it.
    #[tokio::test]
    async fn ambient_git_env_child() {
        if std::env::var_os(AMBIENT_GIT_ENV_CHILD).is_none() {
            return;
        }
        assert!(
            std::env::var_os("GIT_DIR").is_some(),
            "the parent exports GIT_DIR to the child"
        );

        let rev_of = |repo: &Path, rev: &str| {
            let output = std_git_command()
                .args(["rev-parse", rev])
                .current_dir(repo)
                .reliable_output()
                .expect("rev-parse");
            assert!(
                output.status.success(),
                "rev-parse {rev} in {}",
                repo.display()
            );
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };

        let simple = create_git_repo(None).await.expect("create_git_repo");
        let commit = create_commit(&simple.path, "a.txt", "a", "add a").await.expect("commit");
        assert_eq!(
            rev_of(&simple.path, "HEAD"),
            commit,
            "the commit is in the fixture"
        );
        stage_file(&simple.path, "b.txt", "b").await.expect("stage");
        let status = git_status(&simple.path).await.expect("status");
        assert_eq!(status.trim(), "A  b.txt", "the fixture's own index");

        let with_remote = create_git_repo_with_remote(None).await.expect("with remote");
        push_to_remote(&with_remote.local_path).await.expect("push");
        assert_eq!(
            rev_of(&with_remote.remote_path, "refs/heads/main"),
            rev_of(&with_remote.local_path, "HEAD"),
            "the push reached the fixture's own remote"
        );

        let workspace = multi_repo::WorkspaceFixture::builder()
            .member("alpha")
            .build()
            .expect("workspace fixture");
        let alpha = workspace.member("alpha").expect("alpha");
        let alpha_commit = workspace
            .commit_files(&alpha, &[("c.txt", "c")], "add c")
            .expect("commit_files");
        assert_eq!(
            rev_of(&alpha, "HEAD"),
            alpha_commit,
            "the member's own commit"
        );

        // Straight to stdout: the parent reads it, and `--nocapture` passes it through.
        let mut stdout = std::io::stdout().lock();
        std::io::Write::write_all(
            &mut stdout,
            format!("{AMBIENT_GIT_ENV_CHILD_DONE}\n").as_bytes(),
        )
        .expect("report completion to the parent");
    }

    /// Verifies that create_git_repo creates a valid git repo with initial commit.
    #[tokio::test]
    async fn test_simple_git_repo_creation() {
        if !git_available() {
            tracing::warn!("skipping git test: git command not available");
            return;
        }

        let repo = create_git_repo(None).await.unwrap();

        // Verify it's a git repo
        assert!(repo.path.join(".git").exists());

        // Verify initial commit exists
        let output = git_command()
            .args(["log", "--oneline", "-1"])
            .current_dir(&repo.path)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .await
            .unwrap();

        assert!(output.status.success());
        let log = String::from_utf8_lossy(&output.stdout);
        assert!(log.contains("Initial commit"));
    }

    /// Verifies that create_git_repo_with_remote sets up local and bare remote.
    #[tokio::test]
    async fn test_git_test_repo_creation() {
        if !git_available() {
            tracing::warn!("skipping git test: git command not available");
            return;
        }

        let repo = create_git_repo_with_remote(None).await.unwrap();

        // Verify local repo exists
        assert!(repo.local_path.join(".git").exists());

        // Verify remote repo exists and is bare
        assert!(repo.remote_path.join("HEAD").exists());

        // Verify remote is configured
        let output = git_command()
            .args(["remote", "-v"])
            .current_dir(&repo.local_path)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .await
            .unwrap();

        assert!(output.status.success());
        let remotes = String::from_utf8_lossy(&output.stdout);
        assert!(remotes.contains("origin"));
    }

    /// Verifies that create_commit adds and commits a file correctly.
    #[tokio::test]
    async fn test_simple_git_repo_commit_creation() {
        if !git_available() {
            tracing::warn!("skipping git test: git command not available");
            return;
        }

        let repo = create_git_repo(None).await.unwrap();

        let commit_hash = create_commit(&repo.path, "test.txt", "test content", "Test commit")
            .await
            .unwrap();

        // Verify commit exists
        let output = git_command()
            .args(["show", "--name-only", &commit_hash])
            .current_dir(&repo.path)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .await
            .unwrap();

        assert!(output.status.success());
        let show_output = String::from_utf8_lossy(&output.stdout);
        assert!(show_output.contains("test.txt"));
        assert!(show_output.contains("Test commit"));
    }

    /// Verifies that stage_file adds file to git staging area.
    #[tokio::test]
    async fn test_simple_git_repo_staging() {
        if !git_available() {
            tracing::warn!("skipping git test: git command not available");
            return;
        }

        let repo = create_git_repo(None).await.unwrap();

        stage_file(&repo.path, "staged.txt", "staged content").await.unwrap();

        let status = git_status(&repo.path).await.unwrap();
        assert!(status.contains("A  staged.txt"));
    }

    /// Verifies that create_uncommitted_file creates untracked file.
    #[tokio::test]
    async fn test_simple_git_repo_uncommitted() {
        if !git_available() {
            tracing::warn!("skipping git test: git command not available");
            return;
        }

        let repo = create_git_repo(None).await.unwrap();

        create_uncommitted_file(&repo.path, "uncommitted.txt", "uncommitted content")
            .await
            .unwrap();

        let status = git_status(&repo.path).await.unwrap();
        assert!(status.contains("?? uncommitted.txt"));
    }

    /// Verifies that GitRepoConfig has correct defaults and builder works.
    #[test]
    fn test_git_repo_config_builder() {
        // Test default config
        let default_config = GitRepoConfig::default();
        assert_eq!(default_config.user_email, "test@example.com");
        assert_eq!(default_config.user_name, "Test User");
        assert!(default_config.disable_gpg_signing);
        assert!(default_config.create_initial_commit);
        assert_eq!(default_config.initial_commit_message, "Initial commit");

        // Test new() with all defaults
        let new_config = GitRepoConfig::new();
        assert_eq!(new_config.user_email, default_config.user_email);
        assert_eq!(new_config.user_name, default_config.user_name);
        assert_eq!(
            new_config.disable_gpg_signing,
            default_config.disable_gpg_signing
        );
        assert_eq!(
            new_config.create_initial_commit,
            default_config.create_initial_commit
        );
        assert_eq!(
            new_config.initial_commit_message,
            default_config.initial_commit_message
        );

        // Test fluent API with customizations
        let custom_config = GitRepoConfig::new()
            .user_email("custom@example.com")
            .user_name("Custom User")
            .disable_gpg_signing(false)
            .create_initial_commit(false)
            .initial_commit_message("Custom initial commit");

        assert_eq!(custom_config.user_email, "custom@example.com");
        assert_eq!(custom_config.user_name, "Custom User");
        assert!(!custom_config.disable_gpg_signing);
        assert!(!custom_config.create_initial_commit);
        assert_eq!(
            custom_config.initial_commit_message,
            "Custom initial commit"
        );

        // Test partial customization (other fields should remain default)
        let partial_config = GitRepoConfig::new().user_email("partial@example.com");

        assert_eq!(partial_config.user_email, "partial@example.com");
        assert_eq!(partial_config.user_name, "Test User"); // default
        assert!(partial_config.disable_gpg_signing); // default
        assert!(partial_config.create_initial_commit); // default
        assert_eq!(partial_config.initial_commit_message, "Initial commit"); // default
    }
}

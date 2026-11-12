// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_process_output::{ReliableOutput, ReliableWaitWithOutput};
use futures::Stream;
use regex::Regex;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::branch::{VcsBranchInfo, VcsBranchState};
use crate::error::{VcsError, VcsResult};
use crate::vcs_types::VcsType;

/// Stream type for VCS files
pub type FileStream = Pin<Box<dyn Stream<Item = Result<String, VcsError>> + Send>>;

#[derive(Debug)]
pub struct VcsRepo {
    pub root: PathBuf,
    pub vcs_type: VcsType,
}

impl VcsRepo {
    /// Create a new VCS repository instance by finding the repository root from the given path
    pub fn new<P: AsRef<Path>>(path_in_repo: P) -> VcsResult<Self> {
        let root = Self::find_repo_root(path_in_repo.as_ref())?;
        let vcs_type = Self::determine_vcs_type(&root)?;

        Ok(Self { root, vcs_type })
    }

    /// Get the repository root path
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Get the VCS type
    pub fn vcs_type(&self) -> VcsType {
        self.vcs_type
    }

    /// Get the current branch name
    pub fn current_branch(&self) -> VcsResult<String> {
        let cmd = self.get_current_branch_command();
        let output = self.run_command(&cmd)?;
        let branch = output.trim().to_string();

        if branch.is_empty() {
            return Err(VcsError::Other(
                "Could not determine current branch".to_string(),
            ));
        }

        Ok(branch)
    }

    /// Validate a branch name
    pub fn valid_branch_name(name: &str) -> bool {
        // Branch name validation: alphanumeric, dots, underscores, hyphens only
        let re = Regex::new(r"^[A-Za-z0-9._-]+$").unwrap();
        re.is_match(name)
    }

    /// Check if a branch name is protected
    pub fn is_protected_branch(&self, branch_name: &str) -> bool {
        self.vcs_type.protected_branches().contains(&branch_name)
    }

    /// Start a new branch
    pub fn start_branch(&self, branch_name: &str) -> VcsResult<()> {
        if !Self::valid_branch_name(branch_name) {
            return Err(VcsError::InvalidBranchName(branch_name.to_string()));
        }

        if self.is_protected_branch(branch_name) {
            return Err(VcsError::ProtectedBranch(branch_name.to_string()));
        }

        let commands = self.get_start_branch_commands(branch_name);
        for cmd in commands {
            self.run_command(&cmd)?;
        }

        Ok(())
    }

    /// Commit a file with a message
    pub fn commit_file(&self, file_path: &str, message: &str) -> VcsResult<()> {
        let commands = self.get_commit_file_commands(file_path, message);
        for cmd in commands {
            self.run_command(&cmd)?;
        }
        Ok(())
    }

    /// Push current branch to remote
    pub fn push_current_branch(&self, branch_name: &str, remote: &str) -> VcsResult<()> {
        let cmd = self.get_push_branch_command(branch_name, remote);
        self.run_command(&cmd)?;
        Ok(())
    }

    /// Force push current branch to remote
    pub fn force_push_current_branch(&self, remote: &str, branch: &str) -> VcsResult<()> {
        let cmd = self.get_force_push_branch_command(remote, branch);
        self.run_command(&cmd)?;
        Ok(())
    }

    /// Checkout a branch
    pub fn checkout_branch(&self, branch_name: &str) -> VcsResult<()> {
        if branch_name.trim().is_empty() {
            return Ok(());
        }

        let cmd = self.get_checkout_branch_command(branch_name);
        self.run_command(&cmd)?;
        Ok(())
    }

    /// Create a local branch
    pub fn create_local_branch(&self, branch_name: &str) -> VcsResult<()> {
        let commands = self.get_create_local_branch_commands(branch_name)?;
        for cmd in commands {
            self.run_command(&cmd)?;
        }
        Ok(())
    }

    /// Create a new branch from a specified base branch or commit.
    ///
    /// Unlike `create_local_branch` which creates from the current HEAD,
    /// this method creates a branch from a specified starting point.
    ///
    /// # Arguments
    ///
    /// * `branch_name` - The name of the new branch to create
    /// * `from_ref` - The base branch, tag, or commit to create from
    ///
    /// # Errors
    ///
    /// Returns `VcsError::InvalidBranchName` if the branch name is invalid.
    /// Returns `VcsError::BranchExists` if the branch already exists.
    /// Returns `VcsError::Other` for unsupported VCS types.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let repo = VcsRepo::new(".")?;
    /// repo.create_branch_from("feature/new", "main")?;
    /// ```
    pub fn create_branch_from(&self, branch_name: &str, from_ref: &str) -> VcsResult<()> {
        if !Self::valid_branch_name(branch_name) {
            return Err(VcsError::InvalidBranchName(branch_name.to_string()));
        }

        if self.branch_exists(branch_name)? {
            return Err(VcsError::BranchExists(branch_name.to_string()));
        }

        match self.vcs_type {
            VcsType::Git => {
                let cmd = vec![
                    "git".to_string(),
                    "branch".to_string(),
                    branch_name.to_string(),
                    from_ref.to_string(),
                ];
                self.run_command(&cmd)?;
            }
            _ => {
                return Err(VcsError::Other(format!(
                    "create_branch_from not implemented for {}",
                    self.vcs_type
                )));
            }
        }

        Ok(())
    }

    /// Delete a local branch.
    ///
    /// By default, this performs a safe delete which fails if the branch
    /// has unmerged changes. Use `force=true` to force deletion regardless
    /// of merge status.
    ///
    /// # Arguments
    ///
    /// * `branch_name` - The name of the branch to delete
    /// * `force` - If true, force deletion even if the branch has unmerged changes
    ///
    /// # Errors
    ///
    /// Returns `VcsError::BranchNotFound` if the branch doesn't exist.
    /// Returns `VcsError::ProtectedBranch` if trying to delete a protected branch.
    /// Returns `VcsError::CommandFailed` if the branch has unmerged changes and force=false.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let repo = VcsRepo::new(".")?;
    /// // Safe delete (fails if unmerged)
    /// repo.delete_branch("feature/old", false)?;
    /// // Force delete
    /// repo.delete_branch("feature/abandoned", true)?;
    /// ```
    pub fn delete_branch(&self, branch_name: &str, force: bool) -> VcsResult<()> {
        if !self.branch_exists(branch_name)? {
            return Err(VcsError::BranchNotFound(branch_name.to_string()));
        }

        if self.is_protected_branch(branch_name) && !force {
            return Err(VcsError::ProtectedBranch(branch_name.to_string()));
        }

        match self.vcs_type {
            VcsType::Git => {
                let flag = if force { "-D" } else { "-d" };
                let cmd = vec![
                    "git".to_string(),
                    "branch".to_string(),
                    flag.to_string(),
                    branch_name.to_string(),
                ];
                self.run_command(&cmd)?;
            }
            _ => {
                return Err(VcsError::Other(format!(
                    "delete_branch not implemented for {}",
                    self.vcs_type
                )));
            }
        }

        Ok(())
    }

    /// Rename a local branch.
    ///
    /// # Arguments
    ///
    /// * `old_name` - The current name of the branch
    /// * `new_name` - The new name for the branch
    ///
    /// # Errors
    ///
    /// Returns `VcsError::BranchNotFound` if the old branch doesn't exist.
    /// Returns `VcsError::BranchExists` if the new branch name already exists.
    /// Returns `VcsError::InvalidBranchName` if the new name is invalid.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let repo = VcsRepo::new(".")?;
    /// repo.rename_branch("feature/old-name", "feature/new-name")?;
    /// ```
    pub fn rename_branch(&self, old_name: &str, new_name: &str) -> VcsResult<()> {
        if !Self::valid_branch_name(new_name) {
            return Err(VcsError::InvalidBranchName(new_name.to_string()));
        }

        if !self.branch_exists(old_name)? {
            return Err(VcsError::BranchNotFound(old_name.to_string()));
        }

        if self.branch_exists(new_name)? {
            return Err(VcsError::BranchExists(new_name.to_string()));
        }

        match self.vcs_type {
            VcsType::Git => {
                let cmd = vec![
                    "git".to_string(),
                    "branch".to_string(),
                    "-m".to_string(),
                    old_name.to_string(),
                    new_name.to_string(),
                ];
                self.run_command(&cmd)?;
            }
            _ => {
                return Err(VcsError::Other(format!(
                    "rename_branch not implemented for {}",
                    self.vcs_type
                )));
            }
        }

        Ok(())
    }

    /// Check if the working directory has uncommitted changes.
    ///
    /// Returns true if there are staged, unstaged, or untracked changes.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let repo = VcsRepo::new(".")?;
    /// if repo.has_uncommitted_changes()? {
    ///     println!("Warning: You have uncommitted changes");
    /// }
    /// ```
    pub fn has_uncommitted_changes(&self) -> VcsResult<bool> {
        let status = self.working_copy_status()?;
        Ok(!status.is_empty())
    }

    /// Get the default branch name
    pub fn default_branch(&self) -> &'static str {
        self.vcs_type.default_branch()
    }

    /// Add a file to VCS
    pub fn add_file(&self, file_path: &str) -> VcsResult<()> {
        let cmd = self.get_add_file_command(file_path);
        self.run_command(&cmd)?;
        Ok(())
    }

    /// Get working copy status
    pub fn working_copy_status(&self) -> VcsResult<String> {
        let cmd = self.get_status_command();
        let output = self.run_command(&cmd)?;
        Ok(output.trim().to_string())
    }

    /// Get commit hash for a branch tip
    pub fn tip_commit(&self, branch: &str) -> VcsResult<String> {
        let cmd = self.get_tip_commit_command(branch);
        let output = self.run_command(&cmd)?;
        Ok(output.trim().to_string())
    }

    /// Get commit count between two branches
    pub fn commit_count(&self, base_branch: &str, branch: &str) -> VcsResult<usize> {
        let cmd = self.get_commit_count_command(base_branch, branch);
        let output = self.run_command(&cmd)?;
        output
            .trim()
            .parse()
            .map_err(|_| VcsError::Other("Invalid commit count".to_string()))
    }

    /// Check if branch exists
    pub fn branch_exists(&self, branch_name: &str) -> VcsResult<bool> {
        let branches = self.branches()?;
        Ok(branches.contains(&branch_name.to_string()))
    }

    /// List all branches
    pub fn branches(&self) -> VcsResult<Vec<String>> {
        let cmd = self.get_branches_command();
        let output = self.run_command(&cmd)?;
        let branches = output
            .lines()
            .map(|line| line.trim_start_matches(['*', ' ']).trim().to_string())
            .filter(|line| !line.is_empty())
            .collect();
        Ok(branches)
    }

    // =========================================================================
    // Branch Metadata Methods
    // =========================================================================
    //
    // These methods provide detailed branch information for repository
    // management and UI display. They are currently implemented for Git only.
    // Mercurial, Bazaar, and Fossil implementations are planned for future
    // releases.
    //
    // See: https://git-scm.com/docs/git-for-each-ref
    // See: https://git-scm.com/docs/git-rev-list

    /// Get detailed information about a specific branch.
    ///
    /// Returns comprehensive metadata about the named branch including its tip
    /// commit, tracking information, and ahead/behind counts relative to its
    /// upstream branch.
    ///
    /// # Arguments
    ///
    /// * `name` - The branch name to look up (e.g., "main", "feature/new-ui")
    ///
    /// # Errors
    ///
    /// Returns `VcsError::BranchNotFound` if the branch doesn't exist.
    /// Returns `VcsError::Other` for unsupported VCS types (Hg, Bzr, Fossil).
    ///
    /// # Example
    ///
    /// ```ignore
    /// let repo = VcsRepo::new(".")?;
    /// let branch_info = repo.get_branch_info("main")?;
    /// println!("Tip commit: {:?}", branch_info.tip_commit);
    /// ```
    pub fn get_branch_info(&self, name: &str) -> VcsResult<VcsBranchInfo> {
        match self.vcs_type {
            VcsType::Git => self.git_get_branch_info(name),
            _ => Err(VcsError::Other(format!(
                "get_branch_info not implemented for {}",
                self.vcs_type
            ))),
        }
    }

    /// List all branches with detailed metadata.
    ///
    /// Returns a list of all local branches with comprehensive metadata
    /// including tip commits, tracking information, and ahead/behind counts.
    /// Remote-tracking branches are not included by default.
    ///
    /// # Performance Note
    ///
    /// This method makes multiple git commands for each branch to gather
    /// full metadata. For repositories with many branches, consider using
    /// the simpler `branches()` method if you only need branch names.
    ///
    /// # Errors
    ///
    /// Returns `VcsError::Other` for unsupported VCS types (Hg, Bzr, Fossil).
    ///
    /// # Example
    ///
    /// ```ignore
    /// let repo = VcsRepo::new(".")?;
    /// for branch in repo.list_branches_with_info()? {
    ///     println!("{}: {:?}", branch.name, branch.ahead_behind_display());
    /// }
    /// ```
    pub fn list_branches_with_info(&self) -> VcsResult<Vec<VcsBranchInfo>> {
        match self.vcs_type {
            VcsType::Git => self.git_list_branches_with_info(),
            _ => Err(VcsError::Other(format!(
                "list_branches_with_info not implemented for {}",
                self.vcs_type
            ))),
        }
    }

    /// Get the number of commits a branch is ahead and behind relative to a base.
    ///
    /// Returns a tuple of (ahead, behind) counts:
    /// - `ahead`: commits in `branch` that are not in `base`
    /// - `behind`: commits in `base` that are not in `branch`
    ///
    /// # Arguments
    ///
    /// * `branch` - The branch to compare
    /// * `base` - The base branch to compare against (e.g., "main", "origin/main")
    ///
    /// # Errors
    ///
    /// Returns an error if either branch doesn't exist or is not reachable.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let repo = VcsRepo::new(".")?;
    /// let (ahead, behind) = repo.get_ahead_behind("feature/foo", "main")?;
    /// println!("Feature is {} commits ahead and {} behind main", ahead, behind);
    /// ```
    pub fn get_ahead_behind(&self, branch: &str, base: &str) -> VcsResult<(usize, usize)> {
        match self.vcs_type {
            VcsType::Git => self.git_get_ahead_behind(branch, base),
            _ => Err(VcsError::Other(format!(
                "get_ahead_behind not implemented for {}",
                self.vcs_type
            ))),
        }
    }

    /// Get a list of branches that have been merged into the default branch.
    ///
    /// Merged branches are typically safe to delete as their commits are
    /// already part of the main development line.
    ///
    /// # Note
    ///
    /// This checks which branches are merged into the repository's default
    /// branch (e.g., "main" for Git). Remote-tracking branches are excluded.
    ///
    /// # Errors
    ///
    /// Returns `VcsError::Other` for unsupported VCS types (Hg, Bzr, Fossil).
    ///
    /// # Example
    ///
    /// ```ignore
    /// let repo = VcsRepo::new(".")?;
    /// for branch in repo.get_merged_branches()? {
    ///     println!("Merged branch: {}", branch);
    /// }
    /// ```
    pub fn get_merged_branches(&self) -> VcsResult<Vec<String>> {
        match self.vcs_type {
            VcsType::Git => self.git_get_merged_branches(),
            _ => Err(VcsError::Other(format!(
                "get_merged_branches not implemented for {}",
                self.vcs_type
            ))),
        }
    }

    /// Check if a branch is stale (hasn't been updated in the specified number of days).
    ///
    /// A stale branch is one whose tip commit is older than the specified threshold.
    /// This helps identify branches that may have been abandoned and could be
    /// candidates for cleanup.
    ///
    /// # Arguments
    ///
    /// * `name` - The branch name to check
    /// * `days` - Number of days after which a branch is considered stale
    ///
    /// # Errors
    ///
    /// Returns `VcsError::BranchNotFound` if the branch doesn't exist.
    /// Returns `VcsError::Other` for unsupported VCS types.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let repo = VcsRepo::new(".")?;
    /// if repo.is_branch_stale("old-feature", 30)? {
    ///     println!("Branch hasn't been updated in 30 days");
    /// }
    /// ```
    pub fn is_branch_stale(&self, name: &str, days: u32) -> VcsResult<bool> {
        match self.vcs_type {
            VcsType::Git => self.git_is_branch_stale(name, days),
            _ => Err(VcsError::Other(format!(
                "is_branch_stale not implemented for {}",
                self.vcs_type
            ))),
        }
    }

    // =========================================================================
    // Commit Ancestry Methods
    // =========================================================================
    //
    // These methods support traversing commit history for ancestor search,
    // which is used by the cross-environment delta application feature
    // (ah-workspace-delta crate) to find the nearest ancestor commit
    // with a cached starting point.
    //
    // See: https://git-scm.com/docs/git-rev-parse (parent notation)
    // See: https://git-scm.com/docs/git-rev-list

    /// List the immediate parent commits of a given commit.
    ///
    /// Returns the parent commit hashes. For regular commits this is a
    /// single parent. For merge commits, returns multiple parents (the
    /// first parent is the branch being merged into, subsequent parents
    /// are the branches being merged in). For the root commit, returns
    /// an empty vec.
    ///
    /// # Arguments
    ///
    /// * `commit` - A commit hash (full or abbreviated) or ref name
    ///
    /// # Errors
    ///
    /// Returns `VcsError::CommandFailed` if the commit does not exist.
    /// Returns `VcsError::Other` for unsupported VCS types.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let repo = VcsRepo::new(".")?;
    /// let parents = repo.parent_commits("HEAD")?;
    /// println!("HEAD has {} parent(s)", parents.len());
    /// ```
    pub fn parent_commits(&self, commit: &str) -> VcsResult<Vec<String>> {
        match self.vcs_type {
            VcsType::Git => self.git_parent_commits(commit),
            _ => Err(VcsError::Other(format!(
                "parent_commits not implemented for {}",
                self.vcs_type
            ))),
        }
    }

    /// Walk ancestor commits in reverse chronological order using BFS.
    ///
    /// Returns a list of commit hashes starting from (and including)
    /// `from_commit`, walking backwards through history. For merge commits,
    /// both parents are explored (breadth-first traversal). Each commit
    /// appears at most once even if reachable through multiple paths.
    ///
    /// The `max_depth` parameter limits how many commits to return.
    /// Passing 0 returns an empty vec. Passing 1 returns only `from_commit`
    /// itself.
    ///
    /// # Arguments
    ///
    /// * `from_commit` - The starting commit hash or ref name
    /// * `max_depth` - Maximum number of commits to return
    ///
    /// # Errors
    ///
    /// Returns `VcsError::CommandFailed` if the starting commit does not exist.
    /// Returns `VcsError::Other` for unsupported VCS types.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let repo = VcsRepo::new(".")?;
    /// // Get up to 100 ancestors of HEAD
    /// let ancestors = repo.ancestor_commits("HEAD", 100)?;
    /// for commit in &ancestors {
    ///     println!("  {}", commit);
    /// }
    /// ```
    pub fn ancestor_commits(&self, from_commit: &str, max_depth: usize) -> VcsResult<Vec<String>> {
        if max_depth == 0 {
            return Ok(vec![]);
        }

        match self.vcs_type {
            VcsType::Git => self.git_ancestor_commits(from_commit, max_depth),
            _ => Err(VcsError::Other(format!(
                "ancestor_commits not implemented for {}",
                self.vcs_type
            ))),
        }
    }

    /// Get commit message for a hash
    pub fn commit_message(&self, commit_hash: &str) -> VcsResult<Option<String>> {
        if commit_hash.trim().is_empty() {
            return Ok(None);
        }

        let cmd = self.get_commit_message_command(commit_hash);
        match self.run_command(&cmd) {
            Ok(output) => Ok(Some(output.trim().to_string())),
            Err(VcsError::CommandFailed { exit_code, .. }) if exit_code != 0 => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Get default remote HTTP URL
    pub fn default_remote_http_url(&self) -> VcsResult<Option<String>> {
        let cmd = self.get_default_remote_command();
        match self.run_command(&cmd) {
            Ok(output) => {
                let url = output.trim();
                if url.is_empty() {
                    return Ok(None);
                }
                Ok(Some(self.convert_ssh_to_http(url)))
            }
            Err(VcsError::CommandFailed { exit_code, .. }) if exit_code != 0 => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Get the first commit in current branch
    pub fn first_commit_in_current_branch(&self) -> VcsResult<Option<String>> {
        let current_branch = self.current_branch()?;
        let commands = self.get_first_commit_commands(&current_branch);

        for cmd in commands {
            match self.run_command(&cmd) {
                Ok(output) => {
                    let commit = output.trim().to_string();
                    if !commit.is_empty() {
                        return Ok(Some(commit));
                    }
                }
                Err(_) => continue,
            }
        }

        Ok(None)
    }

    /// Get files in a commit
    pub fn files_in_commit(&self, commit_hash: &str) -> VcsResult<Vec<String>> {
        if commit_hash.trim().is_empty() {
            return Ok(vec![]);
        }

        let cmd = self.get_files_in_commit_command(commit_hash);
        match self.run_command(&cmd) {
            Ok(output) => {
                let files = output
                    .lines()
                    .map(|line| line.trim().to_string())
                    .filter(|line| !line.is_empty())
                    .map(|line| line.replace('\\', "/"))
                    .collect();
                Ok(files)
            }
            Err(VcsError::CommandFailed { exit_code, .. }) if exit_code != 0 => Ok(vec![]),
            Err(e) => Err(e),
        }
    }

    /// Find the most recent commit starting with 'Start-Agent-Branch:'
    pub fn latest_agent_branch_commit(&self) -> VcsResult<String> {
        let cmd = self.get_latest_agent_branch_commit_command();
        let output = self.run_command(&cmd)?;
        Ok(output.trim().to_string())
    }

    /// Setup autopush for a target remote and branch
    pub fn setup_autopush(&self, target_remote_url: &str, target_branch: &str) -> VcsResult<()> {
        let commands = self.get_setup_autopush_commands(target_remote_url, target_branch);
        for cmd in commands {
            self.run_command(&cmd)?;
        }
        Ok(())
    }

    /// Stream tracked files incrementally as they are discovered
    pub async fn stream_tracked_files(&self) -> VcsResult<FileStream> {
        // Check if this is actually a VCS repository
        let cmd = self.get_tracked_files_command();

        // Spawn the command with piped stdout
        let mut child = tokio::process::Command::new(&cmd[0])
            .args(&cmd[1..])
            .current_dir(&self.root)
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| VcsError::CommandFailed {
                command: cmd.join(" "),
                exit_code: -1,
                stderr: e.to_string(),
            })?;

        // Get the stdout handle
        let stdout = child.stdout.take().ok_or_else(|| VcsError::CommandFailed {
            command: cmd.join(" "),
            exit_code: -1,
            stderr: "Failed to capture stdout".to_string(),
        })?;

        // Create a buffered reader for incremental line reading
        let reader = BufReader::new(stdout);

        // Create the stream using unfold
        let stream = futures::stream::unfold(
            (reader, child, String::new()),
            |(mut reader, mut child, mut buffer)| async move {
                loop {
                    // Clear the buffer for reuse
                    buffer.clear();

                    // Try to read the next line
                    match reader.read_line(&mut buffer).await {
                        Ok(0) => {
                            // EOF reached, check process status
                            match child.wait().await {
                                Ok(status) if !status.success() => {
                                    // Process failed - for corrupted repos, treat as empty rather than error
                                    // This allows the method to succeed and return an empty stream
                                    return None;
                                }
                                Ok(_) => return None, // Process completed successfully
                                Err(e) => {
                                    return Some((
                                        Err(VcsError::CommandFailed {
                                            command: "tracked files command".to_string(),
                                            exit_code: -1,
                                            stderr: format!("Wait error: {}", e),
                                        }),
                                        (reader, child, buffer),
                                    ));
                                }
                            }
                        }
                        Ok(_) => {
                            // Got a line, trim it
                            let line = buffer.trim();
                            if !line.is_empty() {
                                return Some((Ok(line.to_string()), (reader, child, buffer)));
                            }
                            // Empty line, continue to next iteration
                        }
                        Err(e) => {
                            return Some((Err(VcsError::Io(e)), (reader, child, buffer)));
                        }
                    }
                }
            },
        );

        Ok(Box::pin(stream))
    }

    // Private helper methods

    fn find_repo_root<P: AsRef<Path>>(start_path: P) -> VcsResult<PathBuf> {
        // `dunce::canonicalize`, NOT `Path::canonicalize`. This root is the
        // repository IDENTITY: callers key starting-point records, repository
        // catalogs and session paths on `root().display()`. On Windows the std
        // call returns the `\\?\C:\...` verbatim form, which nothing else in
        // the tree produces — so a record written from a plain path
        // (`repo_dir.display()`) could never be found by a lookup that went
        // through here. Identical to the std call off Windows.
        let mut current_dir = dunce::canonicalize(start_path.as_ref())
            .map_err(|_| VcsError::RepositoryNotFound(start_path.as_ref().display().to_string()))?;

        // If the start path is a file, get its parent directory
        if current_dir.is_file() {
            current_dir = current_dir
                .parent()
                .ok_or_else(|| {
                    VcsError::RepositoryNotFound(start_path.as_ref().display().to_string())
                })?
                .to_path_buf();
        }

        loop {
            // Check for VCS directories
            if current_dir.join(".git").exists()
                || current_dir.join(".hg").exists()
                || current_dir.join(".bzr").exists()
                || current_dir.join(".fslckout").exists()
                || current_dir.join("_FOSSIL_").exists()
            {
                return Ok(current_dir);
            }

            // Move up to parent
            let parent = current_dir.parent().ok_or_else(|| {
                VcsError::RepositoryNotFound(start_path.as_ref().display().to_string())
            })?;

            if parent == current_dir {
                break;
            }

            current_dir = parent.to_path_buf();
        }

        Err(VcsError::RepositoryNotFound(
            start_path.as_ref().display().to_string(),
        ))
    }

    fn determine_vcs_type(root_path: &Path) -> VcsResult<VcsType> {
        if root_path.join(".git").exists() {
            Ok(VcsType::Git)
        } else if root_path.join(".hg").exists() {
            Ok(VcsType::Hg)
        } else if root_path.join(".bzr").exists() {
            Ok(VcsType::Bzr)
        } else if root_path.join(".fslckout").exists() || root_path.join("_FOSSIL_").exists() {
            Ok(VcsType::Fossil)
        } else {
            Err(VcsError::VcsTypeNotFound(root_path.display().to_string()))
        }
    }

    fn run_command(&self, cmd: &[String]) -> VcsResult<String> {
        use std::process::Stdio;

        let output = Command::new(&cmd[0])
            .args(&cmd[1..])
            .current_dir(&self.root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ASKPASS", "echo")
            .env("SSH_ASKPASS", "echo")
            .stdin(Stdio::null())
            .reliable_output()
            .map_err(|e| VcsError::CommandFailed {
                command: cmd.join(" "),
                exit_code: -1,
                stderr: e.to_string(),
            })?;

        if output.status.success() {
            String::from_utf8(output.stdout).map_err(VcsError::Utf8)
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            Err(VcsError::CommandFailed {
                command: cmd.join(" "),
                exit_code: output.status.code().unwrap_or(-1),
                stderr: stderr.to_string(),
            })
        }
    }

    fn convert_ssh_to_http(&self, url: &str) -> String {
        // Convert SSH URL to HTTPS format
        if let Some(captures) = Regex::new(r"^git@([^:]+):(.+)$").unwrap().captures(url) {
            // Standard SSH format: git@host:path
            format!("https://{}/{}", &captures[1], &captures[2])
        } else if let Some(captures) =
            Regex::new(r"^ssh://git@([^/]+?)(?::\d+)?/(.+)$").unwrap().captures(url)
        {
            // SSH protocol format: ssh://git@host[:port]/path
            format!("https://{}/{}", &captures[1], &captures[2])
        } else {
            url.to_string()
        }
    }

    // Command builders for each VCS type

    fn get_current_branch_command(&self) -> Vec<String> {
        match self.vcs_type {
            VcsType::Git => vec![
                "git".to_string(),
                "rev-parse".to_string(),
                "--abbrev-ref".to_string(),
                "HEAD".to_string(),
            ],
            VcsType::Hg => vec!["hg".to_string(), "branch".to_string()],
            VcsType::Bzr => vec!["bzr".to_string(), "nick".to_string()],
            VcsType::Fossil => vec![
                "sh".to_string(),
                "-c".to_string(),
                "fossil branch list | grep '*' | sed 's/* //'".to_string(),
            ],
        }
    }

    fn get_start_branch_commands(&self, branch_name: &str) -> Vec<Vec<String>> {
        match self.vcs_type {
            VcsType::Git => vec![vec![
                "git".to_string(),
                "checkout".to_string(),
                "-b".to_string(),
                branch_name.to_string(),
            ]],
            VcsType::Hg => vec![vec![
                "hg".to_string(),
                "branch".to_string(),
                branch_name.to_string(),
            ]],
            VcsType::Bzr => vec![vec![
                "bzr".to_string(),
                "switch".to_string(),
                "-b".to_string(),
                branch_name.to_string(),
            ]],
            VcsType::Fossil => vec![
                vec![
                    "fossil".to_string(),
                    "branch".to_string(),
                    "new".to_string(),
                    branch_name.to_string(),
                    "trunk".to_string(),
                ],
                vec![
                    "fossil".to_string(),
                    "update".to_string(),
                    branch_name.to_string(),
                ],
            ],
        }
    }

    fn get_commit_file_commands(&self, file_path: &str, message: &str) -> Vec<Vec<String>> {
        match self.vcs_type {
            VcsType::Git => vec![
                vec![
                    "git".to_string(),
                    "add".to_string(),
                    "--".to_string(),
                    file_path.to_string(),
                ],
                vec![
                    "git".to_string(),
                    "commit".to_string(),
                    "-m".to_string(),
                    message.to_string(),
                    "--".to_string(),
                    file_path.to_string(),
                ],
            ],
            VcsType::Hg => vec![
                vec!["hg".to_string(), "add".to_string(), file_path.to_string()],
                vec![
                    "hg".to_string(),
                    "commit".to_string(),
                    "-m".to_string(),
                    message.to_string(),
                    file_path.to_string(),
                ],
            ],
            VcsType::Bzr => vec![
                vec!["bzr".to_string(), "add".to_string(), file_path.to_string()],
                vec![
                    "bzr".to_string(),
                    "commit".to_string(),
                    "-m".to_string(),
                    message.to_string(),
                ],
            ],
            VcsType::Fossil => vec![
                vec![
                    "fossil".to_string(),
                    "add".to_string(),
                    file_path.to_string(),
                ],
                vec![
                    "fossil".to_string(),
                    "commit".to_string(),
                    "-m".to_string(),
                    message.to_string(),
                    "--".to_string(),
                    file_path.to_string(),
                ],
            ],
        }
    }

    fn get_push_branch_command(&self, branch_name: &str, remote: &str) -> Vec<String> {
        match self.vcs_type {
            VcsType::Git => vec![
                "git".to_string(),
                "push".to_string(),
                "-u".to_string(),
                remote.to_string(),
                branch_name.to_string(),
            ],
            VcsType::Hg => vec![
                "hg".to_string(),
                "push".to_string(),
                "--new-branch".to_string(),
                "--rev".to_string(),
                branch_name.to_string(),
            ],
            VcsType::Bzr => vec!["bzr".to_string(), "push".to_string()],
            VcsType::Fossil => vec!["fossil".to_string(), "push".to_string()],
        }
    }

    fn get_force_push_branch_command(&self, remote: &str, branch: &str) -> Vec<String> {
        match self.vcs_type {
            VcsType::Git => vec![
                "git".to_string(),
                "push".to_string(),
                remote.to_string(),
                format!("HEAD:{}", branch),
                "--force".to_string(),
            ],
            VcsType::Hg => vec![
                "hg".to_string(),
                "push".to_string(),
                remote.to_string(),
                "--force".to_string(),
                "-b".to_string(),
                branch.to_string(),
            ],
            VcsType::Bzr => vec![
                "bzr".to_string(),
                "push".to_string(),
                remote.to_string(),
                "--overwrite".to_string(),
            ],
            VcsType::Fossil => vec!["fossil".to_string(), "push".to_string(), remote.to_string()],
        }
    }

    fn get_checkout_branch_command(&self, branch_name: &str) -> Vec<String> {
        match self.vcs_type {
            VcsType::Git => vec![
                "git".to_string(),
                "checkout".to_string(),
                branch_name.to_string(),
            ],
            VcsType::Hg => vec![
                "hg".to_string(),
                "update".to_string(),
                branch_name.to_string(),
            ],
            VcsType::Bzr => vec![
                "bzr".to_string(),
                "switch".to_string(),
                branch_name.to_string(),
            ],
            VcsType::Fossil => vec![
                "fossil".to_string(),
                "update".to_string(),
                branch_name.to_string(),
            ],
        }
    }

    fn get_create_local_branch_commands(&self, branch_name: &str) -> VcsResult<Vec<Vec<String>>> {
        match self.vcs_type {
            VcsType::Git => Ok(vec![vec![
                "git".to_string(),
                "checkout".to_string(),
                "-b".to_string(),
                branch_name.to_string(),
            ]]),
            VcsType::Hg => Ok(vec![
                vec![
                    "hg".to_string(),
                    "bookmark".to_string(),
                    branch_name.to_string(),
                ],
                vec![
                    "hg".to_string(),
                    "update".to_string(),
                    branch_name.to_string(),
                ],
            ]),
            VcsType::Fossil => {
                let current_branch = self.current_branch()?;
                Ok(vec![
                    vec![
                        "fossil".to_string(),
                        "branch".to_string(),
                        "new".to_string(),
                        branch_name.to_string(),
                        current_branch,
                    ],
                    vec![
                        "fossil".to_string(),
                        "update".to_string(),
                        branch_name.to_string(),
                    ],
                ])
            }
            VcsType::Bzr => Ok(vec![vec![
                "bzr".to_string(),
                "switch".to_string(),
                "-b".to_string(),
                branch_name.to_string(),
            ]]), // Bzr doesn't have local-only branches
        }
    }

    fn get_add_file_command(&self, file_path: &str) -> Vec<String> {
        match self.vcs_type {
            VcsType::Git => vec![
                "git".to_string(),
                "add".to_string(),
                "--".to_string(),
                file_path.to_string(),
            ],
            VcsType::Hg => vec!["hg".to_string(), "add".to_string(), file_path.to_string()],
            VcsType::Fossil => vec![
                "fossil".to_string(),
                "add".to_string(),
                file_path.to_string(),
            ],
            VcsType::Bzr => vec!["bzr".to_string(), "add".to_string(), file_path.to_string()],
        }
    }

    fn get_status_command(&self) -> Vec<String> {
        match self.vcs_type {
            VcsType::Git => vec![
                "git".to_string(),
                "status".to_string(),
                "--porcelain".to_string(),
            ],
            VcsType::Hg => vec!["hg".to_string(), "status".to_string()],
            VcsType::Fossil => vec!["fossil".to_string(), "changes".to_string()],
            VcsType::Bzr => vec!["bzr".to_string(), "status".to_string()],
        }
    }

    fn get_tip_commit_command(&self, branch: &str) -> Vec<String> {
        match self.vcs_type {
            VcsType::Git => vec![
                "git".to_string(),
                "rev-parse".to_string(),
                branch.to_string(),
            ],
            VcsType::Hg => vec![
                "hg".to_string(),
                "log".to_string(),
                "-r".to_string(),
                branch.to_string(),
                "--template".to_string(),
                "{node}".to_string(),
            ],
            VcsType::Fossil => vec![
                "sh".to_string(),
                "-c".to_string(),
                format!(
                    "fossil sql \"SELECT blob.uuid FROM tag JOIN tagxref ON tag.tagid=tagxref.tagid JOIN tagxref ON tag.tagid=tagxref.tagid JOIN blob ON blob.rid=tagxref.rid WHERE tag.tagname='sym-{}' ORDER BY tagxref.mtime DESC LIMIT 1\" | head -n 1",
                    branch
                ),
            ],
            VcsType::Bzr => vec![
                "bzr".to_string(),
                "revno".to_string(),
                "--revision".to_string(),
                format!("branch:{}", branch),
            ],
        }
    }

    fn get_commit_count_command(&self, base_branch: &str, branch: &str) -> Vec<String> {
        match self.vcs_type {
            VcsType::Git => vec![
                "git".to_string(),
                "rev-list".to_string(),
                format!("{}..{}", base_branch, branch),
                "--count".to_string(),
            ],
            VcsType::Hg => vec![
                "sh".to_string(),
                "-c".to_string(),
                format!(
                    "hg log -r \"branch({}) and not ancestors({})\" --template '{{node}}\\n' | wc -l",
                    branch, base_branch
                ),
            ],
            VcsType::Fossil => vec![
                "sh".to_string(),
                "-c".to_string(),
                format!(
                    "fossil sql \"SELECT count(*) FROM tag JOIN tagxref ON tag.tagid=tagxref.tagid WHERE tag.tagname='sym-{}\'\" | tail -n 1",
                    branch
                ),
            ],
            VcsType::Bzr => vec![
                "bzr".to_string(),
                "log".to_string(),
                "--revision".to_string(),
                format!("..branch:{}", branch),
                "--count-only".to_string(),
            ],
        }
    }

    fn get_branches_command(&self) -> Vec<String> {
        match self.vcs_type {
            VcsType::Git => vec![
                "git".to_string(),
                "branch".to_string(),
                "--list".to_string(),
            ],
            VcsType::Hg => vec!["hg".to_string(), "branches".to_string()],
            VcsType::Bzr => vec!["bzr".to_string(), "branches".to_string()],
            VcsType::Fossil => vec![
                "fossil".to_string(),
                "branch".to_string(),
                "list".to_string(),
            ],
        }
    }

    fn get_commit_message_command(&self, commit_hash: &str) -> Vec<String> {
        match self.vcs_type {
            VcsType::Git => vec![
                "git".to_string(),
                "log".to_string(),
                "-1".to_string(),
                "--pretty=format:%B".to_string(),
                commit_hash.to_string(),
            ],
            VcsType::Hg => vec![
                "hg".to_string(),
                "log".to_string(),
                "-r".to_string(),
                commit_hash.to_string(),
                "--template".to_string(),
                "{desc}".to_string(),
            ],
            VcsType::Bzr => vec![
                "bzr".to_string(),
                "log".to_string(),
                "-r".to_string(),
                commit_hash.to_string(),
                "--show-ids".to_string(),
            ],
            VcsType::Fossil => vec![
                "sh".to_string(),
                "-c".to_string(),
                format!(
                    "fossil sql \"SELECT event.comment FROM event JOIN blob ON event.objid=blob.rid WHERE blob.uuid='{}' AND event.type='ci' LIMIT 1\"",
                    commit_hash
                ),
            ],
        }
    }

    fn get_default_remote_command(&self) -> Vec<String> {
        match self.vcs_type {
            VcsType::Git => vec![
                "git".to_string(),
                "remote".to_string(),
                "get-url".to_string(),
                "origin".to_string(),
            ],
            VcsType::Hg => vec!["hg".to_string(), "paths".to_string(), "default".to_string()],
            VcsType::Bzr => vec![
                "bzr".to_string(),
                "config".to_string(),
                "parent_location".to_string(),
            ],
            VcsType::Fossil => vec![
                "sh".to_string(),
                "-c".to_string(),
                "fossil remote | head -n 1".to_string(),
            ],
        }
    }

    fn get_first_commit_commands(&self, current_branch: &str) -> Vec<Vec<String>> {
        match self.vcs_type {
            VcsType::Git => {
                let is_primary_branch = self.is_protected_branch(current_branch);
                if is_primary_branch {
                    vec![vec![
                        "git".to_string(),
                        "rev-list".to_string(),
                        "--max-parents=0".to_string(),
                        "HEAD".to_string(),
                        "--pretty=%H".to_string(),
                    ]]
                } else {
                    // For feature branches, find merge base and get first commit after it
                    vec![
                        vec![
                            "sh".to_string(),
                            "-c".to_string(),
                            format!("git merge-base {} HEAD", self.default_branch()),
                        ],
                        vec![
                            "sh".to_string(),
                            "-c".to_string(),
                            "git log --reverse --pretty=%H $1..HEAD | head -n 1".to_string(),
                        ],
                    ]
                }
            }
            VcsType::Hg => vec![vec![
                "hg".to_string(),
                "log".to_string(),
                "-r".to_string(),
                format!("min(branch('{}'))", current_branch),
                "--template".to_string(),
                "{node}\\n".to_string(),
            ]],
            VcsType::Bzr => vec![vec![
                "bzr".to_string(),
                "log".to_string(),
                "-r".to_string(),
                format!("first(branch('{}'))", current_branch),
                "--format=rev_id".to_string(),
            ]],
            VcsType::Fossil => vec![vec![
                "sh".to_string(),
                "-c".to_string(),
                format!(
                    "fossil sql \"SELECT blob.uuid FROM tag JOIN tagxref ON tag.tagid=tagxref.tagid JOIN event ON tagxref.rid=event.objid JOIN blob ON blob.rid=tagxref.rid WHERE tag.tagname='sym-{}' AND event.comment NOT LIKE 'Create new branch named%' ORDER BY tagxref.mtime ASC LIMIT 1\"",
                    current_branch
                ),
            ]],
        }
    }

    fn get_files_in_commit_command(&self, commit_hash: &str) -> Vec<String> {
        match self.vcs_type {
            VcsType::Git => vec![
                "git".to_string(),
                "diff-tree".to_string(),
                "--no-commit-id".to_string(),
                "--name-only".to_string(),
                "-r".to_string(),
                commit_hash.to_string(),
            ],
            VcsType::Hg => vec![
                "hg".to_string(),
                "status".to_string(),
                "--change".to_string(),
                commit_hash.to_string(),
                "--no-status".to_string(),
            ],
            VcsType::Bzr => vec![
                "bzr".to_string(),
                "whatchanged".to_string(),
                "-r".to_string(),
                commit_hash.to_string(),
                "--short".to_string(),
            ],
            VcsType::Fossil => vec![
                "sh".to_string(),
                "-c".to_string(),
                format!(
                    "fossil sql \"SELECT filename.name FROM filename JOIN mlink ON filename.fnid=mlink.fnid JOIN mlink ON filename.fnid=mlink.fnid JOIN blob ON mlink.mid=blob.rid WHERE blob.uuid='{}'\"",
                    commit_hash
                ),
            ],
        }
    }

    fn get_tracked_files_command(&self) -> Vec<String> {
        match self.vcs_type {
            VcsType::Git => vec!["git".to_string(), "ls-files".to_string()],
            VcsType::Hg => vec!["hg".to_string(), "files".to_string()],
            VcsType::Fossil => vec!["fossil".to_string(), "ls".to_string()],
            VcsType::Bzr => vec!["bzr".to_string(), "ls".to_string()],
        }
    }

    fn get_latest_agent_branch_commit_command(&self) -> Vec<String> {
        match self.vcs_type {
            VcsType::Git => vec!["git".to_string(), "log".to_string(), "HEAD".to_string(), "-E".to_string(), "--grep=^Start-Agent-Branch:".to_string(), "-n".to_string(), "1".to_string(), "--pretty=%H".to_string()],
            VcsType::Hg => vec!["hg".to_string(), "log".to_string(), "-r".to_string(), "reverse(grep('^Start-Agent-Branch:'))".to_string(), "--limit".to_string(), "1".to_string(), "--template".to_string(), "{node}\\n".to_string()],
            VcsType::Fossil => vec![
                "sh".to_string(), "-c".to_string(),
                "fossil sql \"SELECT blob.uuid FROM event JOIN blob ON event.objid=blob.rid WHERE event.type='ci' AND event.comment LIKE 'Start-Agent-Branch:%' ORDER BY event.mtime DESC LIMIT 1\"".to_string()
            ],
            VcsType::Bzr => vec!["bzr".to_string(), "log".to_string(), "--grep=^Start-Agent-Branch:".to_string(), "--limit=1".to_string(), "--format=commit".to_string()],
        }
    }

    fn get_setup_autopush_commands(
        &self,
        target_remote_url: &str,
        target_branch: &str,
    ) -> Vec<Vec<String>> {
        match self.vcs_type {
            VcsType::Git => vec![
                vec!["git".to_string(), "config".to_string(), "--local".to_string(), "user.name".to_string(), "Agent".to_string()],
                vec!["git".to_string(), "config".to_string(), "--local".to_string(), "user.email".to_string(), "agent@example.com".to_string()],
                vec!["sh".to_string(), "-c".to_string(), format!("git remote add target_remote {} 2>/dev/null || true", target_remote_url)],
                vec!["sh".to_string(), "-c".to_string(), format!("echo '#!/bin/sh\ngit push target_remote HEAD:{} --force' > .git/hooks/post-commit", target_branch)],
                vec!["chmod".to_string(), "755".to_string(), ".git/hooks/post-commit".to_string()],
            ],
            VcsType::Hg => vec![
                vec!["sh".to_string(), "-c".to_string(), "hg log -r . --template '{author}' | head -n 1".to_string()],
                vec!["sh".to_string(), "-c".to_string(), format!("echo '[ui]\nusername = Agent <agent@example.com>\n[paths]\ntarget_remote = {}\n[hooks]\ncommit = hg push target_remote -b {} 2>/dev/null || true' >> .hg/hgrc", target_remote_url, target_branch)],
            ],
            VcsType::Bzr => vec![
                vec!["bzr".to_string(), "whoami".to_string(), "Agent <agent@example.com>".to_string()],
                vec!["sh".to_string(), "-c".to_string(), format!("echo 'push_location = {}' >> .bzr/branch/branch.conf", target_remote_url)],
                vec!["sh".to_string(), "-c".to_string(), "mkdir -p .bzr/hooks && echo '#!/usr/bin/env python\nimport subprocess\nsubprocess.call([\"bzr\", \"push\", \"--quiet\"])' > .bzr/hooks/post_commit.py && chmod 755 .bzr/hooks/post_commit.py".to_string()],
            ],
            VcsType::Fossil => vec![
                vec!["fossil".to_string(), "user".to_string(), "default".to_string(), "Agent".to_string()],
                vec!["sh".to_string(), "-c".to_string(), format!("fossil remote add target_remote {} 2>/dev/null || true", target_remote_url)],
                vec!["fossil".to_string(), "set".to_string(), "autosync".to_string(), "on".to_string()],
            ],
        }
    }

    // =========================================================================
    // Diff and Working Copy Methods
    // =========================================================================
    //
    // These methods support computing workspace deltas for the
    // cross-environment delta application feature (ah-workspace-delta crate).
    // They provide access to committed diffs, staging area diffs, unstaged
    // changes, untracked file enumeration, and file content retrieval at
    // specific commits.
    //
    // See: https://git-scm.com/docs/git-diff
    // See: https://git-scm.com/docs/git-ls-files

    /// Compute a unified diff between two commits.
    ///
    /// Returns the diff output as a string. If the commits are identical
    /// (or no files differ between them), returns an empty string.
    ///
    /// # Arguments
    ///
    /// * `from` - The base commit hash or ref (older state)
    /// * `to` - The target commit hash or ref (newer state)
    ///
    /// # Errors
    ///
    /// Returns `VcsError::CommandFailed` if either commit does not exist.
    /// Returns `VcsError::Other` for unsupported VCS types.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let repo = VcsRepo::new(".")?;
    /// let diff = repo.diff_commits("abc123", "HEAD")?;
    /// println!("Changes:\n{}", diff);
    /// ```
    pub fn diff_commits(&self, from: &str, to: &str) -> VcsResult<String> {
        match self.vcs_type {
            VcsType::Git => self.git_diff_commits(from, to),
            _ => Err(VcsError::Other(format!(
                "diff_commits not implemented for {}",
                self.vcs_type
            ))),
        }
    }

    /// Compute a unified diff of staged (index) changes relative to HEAD.
    ///
    /// Returns the diff output for changes that have been `git add`-ed but
    /// not yet committed. Returns an empty string if the staging area matches
    /// HEAD exactly.
    ///
    /// # Errors
    ///
    /// Returns `VcsError::Other` for unsupported VCS types.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let repo = VcsRepo::new(".")?;
    /// let staged_diff = repo.diff_staged()?;
    /// if !staged_diff.is_empty() {
    ///     println!("Staged changes:\n{}", staged_diff);
    /// }
    /// ```
    pub fn diff_staged(&self) -> VcsResult<String> {
        match self.vcs_type {
            VcsType::Git => self.git_diff_staged(),
            _ => Err(VcsError::Other(format!(
                "diff_staged not implemented for {}",
                self.vcs_type
            ))),
        }
    }

    /// Compute a unified diff of unstaged changes in tracked files.
    ///
    /// Returns the diff output for modifications to tracked files that have
    /// NOT been `git add`-ed. Untracked files are excluded. Returns an empty
    /// string if the working tree matches the index exactly.
    ///
    /// # Errors
    ///
    /// Returns `VcsError::Other` for unsupported VCS types.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let repo = VcsRepo::new(".")?;
    /// let unstaged_diff = repo.diff_unstaged()?;
    /// if !unstaged_diff.is_empty() {
    ///     println!("Unstaged changes:\n{}", unstaged_diff);
    /// }
    /// ```
    pub fn diff_unstaged(&self) -> VcsResult<String> {
        match self.vcs_type {
            VcsType::Git => self.git_diff_unstaged(),
            _ => Err(VcsError::Other(format!(
                "diff_unstaged not implemented for {}",
                self.vcs_type
            ))),
        }
    }

    /// List untracked, non-ignored files in the working copy.
    ///
    /// Returns file paths relative to the repository root. Files matched by
    /// `.gitignore` (or equivalent) are excluded. Directories are NOT listed
    /// — only leaf files are returned.
    ///
    /// # Errors
    ///
    /// Returns `VcsError::Other` for unsupported VCS types.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let repo = VcsRepo::new(".")?;
    /// for path in repo.list_untracked_files()? {
    ///     println!("Untracked: {}", path);
    /// }
    /// ```
    pub fn list_untracked_files(&self) -> VcsResult<Vec<String>> {
        match self.vcs_type {
            VcsType::Git => self.git_list_untracked_files(),
            _ => Err(VcsError::Other(format!(
                "list_untracked_files not implemented for {}",
                self.vcs_type
            ))),
        }
    }

    /// Read a file's contents at a specific commit.
    ///
    /// Returns the raw bytes of the file as it existed at the given commit.
    /// This is useful for capturing binary file contents that cannot be
    /// represented as unified diffs.
    ///
    /// # Arguments
    ///
    /// * `commit` - A commit hash or ref
    /// * `path` - The file path relative to the repository root
    ///
    /// # Errors
    ///
    /// Returns `VcsError::CommandFailed` if the commit or path does not exist.
    /// Returns `VcsError::Other` for unsupported VCS types.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let repo = VcsRepo::new(".")?;
    /// let content = repo.read_file_at_commit("HEAD", "src/main.rs")?;
    /// println!("File size: {} bytes", content.len());
    /// ```
    pub fn read_file_at_commit(&self, commit: &str, path: &str) -> VcsResult<Vec<u8>> {
        match self.vcs_type {
            VcsType::Git => self.git_read_file_at_commit(commit, path),
            _ => Err(VcsError::Other(format!(
                "read_file_at_commit not implemented for {}",
                self.vcs_type
            ))),
        }
    }

    /// Check whether a file at a given path appears to contain binary content.
    ///
    /// Uses git's built-in binary detection for tracked files. For untracked
    /// files, inspects the file content for null bytes (a common heuristic
    /// for binary data).
    ///
    /// # Arguments
    ///
    /// * `path` - The file path relative to the repository root
    ///
    /// # Errors
    ///
    /// Returns `VcsError::Other` for unsupported VCS types.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let repo = VcsRepo::new(".")?;
    /// if repo.is_binary_file("image.png")? {
    ///     println!("Binary file detected");
    /// }
    /// ```
    pub fn is_binary_file(&self, path: &str) -> VcsResult<bool> {
        match self.vcs_type {
            VcsType::Git => self.git_is_binary_file(path),
            _ => Err(VcsError::Other(format!(
                "is_binary_file not implemented for {}",
                self.vcs_type
            ))),
        }
    }

    // =========================================================================
    // Patch Application Methods
    // =========================================================================
    //
    // These methods support applying workspace deltas by providing patch
    // application and staging operations. They are used by the
    // ah-workspace-delta crate's delta application feature to reconstruct
    // working copy state from a computed delta.
    //
    // See: https://git-scm.com/docs/git-apply
    // See: https://git-scm.com/docs/git-add

    /// Apply a unified diff patch to the working tree.
    ///
    /// Applies the patch content to the working tree files without modifying
    /// the staging area (index). The patch is provided as a string and piped
    /// to the VCS command via stdin.
    ///
    /// Uses `--whitespace=nowarn` to avoid failures from trailing whitespace
    /// differences and `--allow-empty` to handle empty patches gracefully.
    ///
    /// # Arguments
    ///
    /// * `patch` - The unified diff patch content to apply
    ///
    /// # Errors
    ///
    /// Returns `VcsError::CommandFailed` if the patch fails to apply (e.g.,
    /// due to conflicts or missing context lines).
    /// Returns `VcsError::Other` for unsupported VCS types.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let repo = VcsRepo::new(".")?;
    /// let patch = "diff --git a/file.txt b/file.txt\n...";
    /// repo.apply_patch(patch)?;
    /// ```
    pub fn apply_patch(&self, patch: &str) -> VcsResult<()> {
        match self.vcs_type {
            VcsType::Git => self.git_apply_patch(patch, false),
            _ => Err(VcsError::Other(format!(
                "apply_patch not implemented for {}",
                self.vcs_type
            ))),
        }
    }

    /// Apply a unified diff patch to the staging area (index).
    ///
    /// Applies the patch content to the index only, without modifying the
    /// working tree files. This is the equivalent of `git apply --cached`,
    /// which updates the staging area to reflect the patch changes.
    ///
    /// This is used when reconstructing the staged changes layer of a
    /// workspace delta — the index should reflect the staged state while
    /// the working tree may have additional unstaged changes on top.
    ///
    /// # Arguments
    ///
    /// * `patch` - The unified diff patch content to apply to the index
    ///
    /// # Errors
    ///
    /// Returns `VcsError::CommandFailed` if the patch fails to apply.
    /// Returns `VcsError::Other` for unsupported VCS types.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let repo = VcsRepo::new(".")?;
    /// let patch = "diff --git a/file.txt b/file.txt\n...";
    /// repo.apply_patch_to_index(patch)?;
    /// ```
    pub fn apply_patch_to_index(&self, patch: &str) -> VcsResult<()> {
        match self.vcs_type {
            VcsType::Git => self.git_apply_patch(patch, true),
            _ => Err(VcsError::Other(format!(
                "apply_patch_to_index not implemented for {}",
                self.vcs_type
            ))),
        }
    }

    /// Stage a specific file or directory in the VCS index.
    ///
    /// Adds the specified path to the staging area, equivalent to `git add`.
    /// This can be used to stage individual files or entire directories.
    ///
    /// Note: This differs from `add_file` in that it is specifically
    /// designed for the delta application workflow and delegates to
    /// VCS-type-specific implementations.
    ///
    /// # Arguments
    ///
    /// * `path` - The file or directory path to stage, relative to the
    ///   repository root. Use `"."` to stage all changes.
    ///
    /// # Errors
    ///
    /// Returns `VcsError::CommandFailed` if the staging operation fails.
    /// Returns `VcsError::Other` for unsupported VCS types.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let repo = VcsRepo::new(".")?;
    /// repo.stage_file("src/main.rs")?;
    /// ```
    pub fn stage_file(&self, path: &str) -> VcsResult<()> {
        let cmd = self.get_add_file_command(path);
        self.run_command(&cmd)?;
        Ok(())
    }

    /// Reset the staging area to match HEAD without modifying the working tree.
    ///
    /// This is useful after applying committed patches to move the index
    /// back to a clean state before applying staged-only changes.
    ///
    /// # Errors
    ///
    /// Returns `VcsError::CommandFailed` if the reset fails.
    /// Returns `VcsError::Other` for unsupported VCS types.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let repo = VcsRepo::new(".")?;
    /// repo.reset_index()?;
    /// ```
    pub fn reset_index(&self) -> VcsResult<()> {
        match self.vcs_type {
            VcsType::Git => {
                let cmd = vec!["git".to_string(), "reset".to_string(), "HEAD".to_string()];
                self.run_command(&cmd)?;
                Ok(())
            }
            _ => Err(VcsError::Other(format!(
                "reset_index not implemented for {}",
                self.vcs_type
            ))),
        }
    }

    /// Checkout the working tree to match a specific commit.
    ///
    /// Moves HEAD to the specified commit in detached HEAD state and
    /// updates the working tree and index to match.
    ///
    /// # Arguments
    ///
    /// * `commit` - The commit hash or ref to checkout
    ///
    /// # Errors
    ///
    /// Returns `VcsError::CommandFailed` if the checkout fails.
    /// Returns `VcsError::Other` for unsupported VCS types.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let repo = VcsRepo::new(".")?;
    /// repo.checkout_commit("abc1234")?;
    /// ```
    pub fn checkout_commit(&self, commit: &str) -> VcsResult<()> {
        match self.vcs_type {
            VcsType::Git => {
                let cmd = vec![
                    "git".to_string(),
                    "checkout".to_string(),
                    commit.to_string(),
                ];
                self.run_command(&cmd)?;
                Ok(())
            }
            _ => Err(VcsError::Other(format!(
                "checkout_commit not implemented for {}",
                self.vcs_type
            ))),
        }
    }

    // =========================================================================
    // Git-specific Branch Implementations
    // =========================================================================
    //
    // These methods implement the branch metadata APIs for Git repositories.
    // They use `git for-each-ref` for efficient branch enumeration and
    // `git rev-list` for ahead/behind calculations.

    /// Git implementation of get_branch_info.
    ///
    /// Uses `git for-each-ref` to get branch metadata in a single command,
    /// then fetches upstream tracking info separately if available.
    fn git_get_branch_info(&self, name: &str) -> VcsResult<VcsBranchInfo> {
        // Check if branch exists first
        if !self.branch_exists(name)? {
            return Err(VcsError::BranchNotFound(name.to_string()));
        }

        let current_branch = self.current_branch().ok();
        let default_branch_name = self.default_branch();

        // Use git for-each-ref to get branch info in one command
        // Format: commit_hash|commit_time|commit_subject|upstream
        let cmd = vec![
            "git".to_string(),
            "for-each-ref".to_string(),
            "--format=%(objectname)|%(committerdate:unix)|%(subject)|%(upstream:short)".to_string(),
            format!("refs/heads/{}", name),
        ];

        let output = self.run_command(&cmd)?;
        let output = output.trim();

        if output.is_empty() {
            return Err(VcsError::BranchNotFound(name.to_string()));
        }

        let parts: Vec<&str> = output.splitn(4, '|').collect();
        if parts.len() < 3 {
            return Err(VcsError::Other(format!(
                "Unexpected git for-each-ref output: {}",
                output
            )));
        }

        let tip_commit = parts[0].to_string();
        let commit_time =
            parts[1].parse::<u64>().ok().map(|secs| UNIX_EPOCH + Duration::from_secs(secs));
        let commit_message = if parts[2].is_empty() {
            None
        } else {
            Some(parts[2].to_string())
        };
        let upstream = if parts.len() > 3 && !parts[3].is_empty() {
            Some(parts[3].to_string())
        } else {
            None
        };

        let is_current = current_branch.as_deref() == Some(name);
        let is_default = name == default_branch_name;
        let is_protected = self.is_protected_branch(name);

        let mut branch_info = VcsBranchInfo::new(name.to_string())
            .with_tip_commit(tip_commit, commit_message, commit_time)
            .with_current(is_current)
            .with_default(is_default)
            .with_protected(is_protected);

        // If there's an upstream, get ahead/behind counts
        if let Some(ref upstream_ref) = upstream {
            // Extract remote name from upstream (e.g., "origin/main" -> "origin")
            let remote = upstream_ref.split('/').next().map(String::from);
            branch_info = branch_info.with_upstream(upstream_ref.clone(), remote);

            // Get ahead/behind counts relative to upstream
            if let Ok((ahead, behind)) = self.git_get_ahead_behind(name, upstream_ref) {
                branch_info = branch_info.with_ahead_behind(ahead, behind);
            }
        }

        // Determine branch state
        let state = self.determine_git_branch_state(name, commit_time)?;
        branch_info = branch_info.with_state(state);

        Ok(branch_info)
    }

    /// Git implementation of list_branches_with_info.
    ///
    /// Uses `git for-each-ref` with a custom format to get all branch metadata
    /// in a single command, minimizing subprocess invocations.
    fn git_list_branches_with_info(&self) -> VcsResult<Vec<VcsBranchInfo>> {
        let current_branch = self.current_branch().ok();
        let default_branch_name = self.default_branch();

        // Use git for-each-ref to get all local branches with metadata
        // Format: refname:short|commit_hash|commit_time|commit_subject|upstream:short
        let cmd = vec![
            "git".to_string(),
            "for-each-ref".to_string(),
            "--format=%(refname:short)|%(objectname)|%(committerdate:unix)|%(subject)|%(upstream:short)"
                .to_string(),
            "refs/heads".to_string(),
        ];

        let output = self.run_command(&cmd)?;
        let mut branches = Vec::new();

        for line in output.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }

            let parts: Vec<&str> = line.splitn(5, '|').collect();
            if parts.len() < 4 {
                continue;
            }

            let name = parts[0].to_string();
            let tip_commit = parts[1].to_string();
            let commit_time =
                parts[2].parse::<u64>().ok().map(|secs| UNIX_EPOCH + Duration::from_secs(secs));
            let commit_message = if parts[3].is_empty() {
                None
            } else {
                Some(parts[3].to_string())
            };
            let upstream = if parts.len() > 4 && !parts[4].is_empty() {
                Some(parts[4].to_string())
            } else {
                None
            };

            let is_current = current_branch.as_deref() == Some(name.as_str());
            let is_default = name == default_branch_name;
            let is_protected = self.is_protected_branch(&name);

            let mut branch_info = VcsBranchInfo::new(name.clone())
                .with_tip_commit(tip_commit, commit_message, commit_time)
                .with_current(is_current)
                .with_default(is_default)
                .with_protected(is_protected);

            // If there's an upstream, get ahead/behind counts
            if let Some(ref upstream_ref) = upstream {
                let remote = upstream_ref.split('/').next().map(String::from);
                branch_info = branch_info.with_upstream(upstream_ref.clone(), remote);

                // Get ahead/behind counts relative to upstream
                if let Ok((ahead, behind)) = self.git_get_ahead_behind(&name, upstream_ref) {
                    branch_info = branch_info.with_ahead_behind(ahead, behind);
                }
            }

            // Determine branch state
            if let Ok(state) = self.determine_git_branch_state(&name, commit_time) {
                branch_info = branch_info.with_state(state);
            }

            branches.push(branch_info);
        }

        Ok(branches)
    }

    /// Git implementation of get_ahead_behind.
    ///
    /// Uses `git rev-list --left-right --count` to efficiently count commits
    /// in a single command.
    fn git_get_ahead_behind(&self, branch: &str, base: &str) -> VcsResult<(usize, usize)> {
        // Use git rev-list --left-right --count to get both counts at once
        // Output format: "ahead\tbehind"
        let cmd = vec![
            "git".to_string(),
            "rev-list".to_string(),
            "--left-right".to_string(),
            "--count".to_string(),
            format!("{}...{}", base, branch),
        ];

        match self.run_command(&cmd) {
            Ok(output) => {
                let parts: Vec<&str> = output.trim().split('\t').collect();
                if parts.len() != 2 {
                    return Err(VcsError::Other(format!(
                        "Unexpected rev-list output: {}",
                        output
                    )));
                }

                let behind = parts[0]
                    .parse::<usize>()
                    .map_err(|_| VcsError::Other("Invalid behind count".to_string()))?;
                let ahead = parts[1]
                    .parse::<usize>()
                    .map_err(|_| VcsError::Other("Invalid ahead count".to_string()))?;

                Ok((ahead, behind))
            }
            Err(VcsError::CommandFailed { stderr, .. }) if stderr.contains("unknown revision") => {
                // One of the refs doesn't exist (e.g., no upstream configured)
                Err(VcsError::Other(format!(
                    "Cannot compare {} and {}: one or both refs not found",
                    branch, base
                )))
            }
            Err(e) => Err(e),
        }
    }

    /// Git implementation of get_merged_branches.
    ///
    /// Uses `git branch --merged` to find branches whose tips are reachable
    /// from the default branch.
    fn git_get_merged_branches(&self) -> VcsResult<Vec<String>> {
        let default_branch = self.default_branch();

        // Get branches merged into the default branch
        let cmd = vec![
            "git".to_string(),
            "branch".to_string(),
            "--merged".to_string(),
            default_branch.to_string(),
        ];

        match self.run_command(&cmd) {
            Ok(output) => {
                let merged: Vec<String> = output
                    .lines()
                    .map(|line| line.trim_start_matches(['*', ' ']).trim().to_string())
                    .filter(|name| {
                        !name.is_empty()
                            && name != default_branch
                            && !self.is_protected_branch(name)
                    })
                    .collect();
                Ok(merged)
            }
            Err(VcsError::CommandFailed { stderr, .. })
                if stderr.contains("malformed object name") =>
            {
                // Default branch doesn't exist yet (new repo)
                Ok(vec![])
            }
            Err(e) => Err(e),
        }
    }

    /// Git implementation of is_branch_stale.
    ///
    /// Checks if the branch's tip commit is older than the specified number
    /// of days by comparing the commit timestamp to the current time.
    fn git_is_branch_stale(&self, name: &str, days: u32) -> VcsResult<bool> {
        // Get the commit timestamp for the branch tip
        let cmd = vec![
            "git".to_string(),
            "log".to_string(),
            "-1".to_string(),
            "--format=%ct".to_string(),
            name.to_string(),
        ];

        match self.run_command(&cmd) {
            Ok(output) => {
                let timestamp = output
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| VcsError::Other("Invalid commit timestamp".to_string()))?;

                let commit_time = UNIX_EPOCH + Duration::from_secs(timestamp);
                let threshold =
                    SystemTime::now() - Duration::from_secs(u64::from(days) * 24 * 60 * 60);

                Ok(commit_time < threshold)
            }
            Err(VcsError::CommandFailed { stderr, .. }) if stderr.contains("unknown revision") => {
                Err(VcsError::BranchNotFound(name.to_string()))
            }
            Err(e) => Err(e),
        }
    }

    // =========================================================================
    // Git-specific Commit Ancestry Implementations
    // =========================================================================
    //
    // These methods implement the commit ancestry APIs for Git repositories.
    // They use `git rev-parse` for parent lookup and `git rev-list` for
    // efficient ancestor enumeration.

    /// Git implementation of parent_commits.
    ///
    /// Uses `git rev-parse <commit>^@` to list all parents of a commit.
    /// The `^@` suffix is a Git revision suffix that expands to all parents
    /// of the specified commit.
    ///
    /// For a root commit (no parents), `git rev-parse <commit>^@` outputs
    /// nothing and exits successfully, so we return an empty vec.
    ///
    /// See: https://git-scm.com/docs/git-rev-parse#Documentation/git-rev-parse.txt-emltrevgtlaboraliasemaliasaliasemparent
    fn git_parent_commits(&self, commit: &str) -> VcsResult<Vec<String>> {
        // The ^@ suffix expands to all parents of the given commit.
        // For a root commit it produces no output but still succeeds.
        let cmd = vec![
            "git".to_string(),
            "rev-parse".to_string(),
            format!("{}^@", commit),
        ];

        match self.run_command(&cmd) {
            Ok(output) => {
                let parents: Vec<String> = output
                    .lines()
                    .map(|line| line.trim().to_string())
                    .filter(|line| !line.is_empty())
                    .collect();
                Ok(parents)
            }
            // If the commit has no parents (root commit), git rev-parse may
            // return an error. Treat this as an empty parent list.
            Err(VcsError::CommandFailed { stderr, .. }) if stderr.contains("unknown revision") => {
                // The ^@ notation for a root commit might fail in some git versions.
                // Fall back to returning empty.
                Ok(vec![])
            }
            Err(e) => Err(e),
        }
    }

    /// Git implementation of ancestor_commits.
    ///
    /// Uses `git rev-list --max-count=N <commit>` which outputs commit
    /// hashes in reverse chronological order, automatically handling
    /// merge commits by including all reachable ancestors (BFS-like
    /// traversal that `git rev-list` performs internally using a
    /// priority queue ordered by commit timestamp).
    ///
    /// See: https://git-scm.com/docs/git-rev-list
    fn git_ancestor_commits(&self, from_commit: &str, max_depth: usize) -> VcsResult<Vec<String>> {
        let cmd = vec![
            "git".to_string(),
            "rev-list".to_string(),
            format!("--max-count={}", max_depth),
            from_commit.to_string(),
        ];

        let output = self.run_command(&cmd)?;
        let commits: Vec<String> = output
            .lines()
            .map(|line| line.trim().to_string())
            .filter(|line| !line.is_empty())
            .collect();
        Ok(commits)
    }

    /// Determine the lifecycle state of a Git branch.
    ///
    /// Checks if the branch is merged or stale based on its relationship
    /// to the default branch and its commit timestamp.
    fn determine_git_branch_state(
        &self,
        name: &str,
        commit_time: Option<SystemTime>,
    ) -> VcsResult<VcsBranchState> {
        let default_branch = self.default_branch();

        // Check if it's the default branch itself
        if name == default_branch {
            return Ok(VcsBranchState::Active);
        }

        // Check if the branch is merged into the default branch
        // Use git merge-base --is-ancestor to check if branch tip is ancestor of default
        let cmd = vec![
            "git".to_string(),
            "merge-base".to_string(),
            "--is-ancestor".to_string(),
            name.to_string(),
            default_branch.to_string(),
        ];

        match self.run_command(&cmd) {
            Ok(_) => {
                // Command succeeded, branch is an ancestor (merged)
                return Ok(VcsBranchState::Merged);
            }
            Err(VcsError::CommandFailed { exit_code: 1, .. }) => {
                // Exit code 1 means not an ancestor, which is normal
            }
            Err(VcsError::CommandFailed { stderr, .. })
                if stderr.contains("Not a valid commit name") =>
            {
                // Default branch doesn't exist (new repo)
            }
            Err(_) => {
                // Other errors, continue to check staleness
            }
        }

        // Check if the branch is stale (older than 30 days by default)
        const DEFAULT_STALE_DAYS: u64 = 30;
        if let Some(time) = commit_time {
            let threshold =
                SystemTime::now() - Duration::from_secs(DEFAULT_STALE_DAYS * 24 * 60 * 60);
            if time < threshold {
                return Ok(VcsBranchState::Stale);
            }
        }

        Ok(VcsBranchState::Active)
    }

    // =========================================================================
    // Git-specific Diff and Working Copy Implementations
    // =========================================================================
    //
    // These methods implement the diff and working copy inspection APIs for
    // Git repositories. They use `git diff` for patch generation, `git ls-files`
    // for untracked file enumeration, and `git show` for file content retrieval.

    /// Git implementation of diff_commits.
    ///
    /// Uses `git diff <from>..<to>` to produce a unified diff between two
    /// commits. The `..` range notation shows changes from `from` to `to`.
    ///
    /// See: https://git-scm.com/docs/git-diff
    fn git_diff_commits(&self, from: &str, to: &str) -> VcsResult<String> {
        let cmd = vec![
            "git".to_string(),
            "diff".to_string(),
            format!("{}..{}", from, to),
        ];
        let output = self.run_command(&cmd)?;
        Ok(output)
    }

    /// Git implementation of diff_staged.
    ///
    /// Uses `git diff --cached` to show the diff between HEAD and the staging
    /// area (index). The `--cached` flag compares the index against the last
    /// commit rather than the working tree.
    ///
    /// See: https://git-scm.com/docs/git-diff (--cached option)
    fn git_diff_staged(&self) -> VcsResult<String> {
        let cmd = vec![
            "git".to_string(),
            "diff".to_string(),
            "--cached".to_string(),
        ];
        let output = self.run_command(&cmd)?;
        Ok(output)
    }

    /// Git implementation of diff_unstaged.
    ///
    /// Uses `git diff` (with no arguments) to show the diff between the index
    /// (staging area) and the working tree. Only tracked files are included;
    /// untracked files are not shown.
    ///
    /// See: https://git-scm.com/docs/git-diff
    fn git_diff_unstaged(&self) -> VcsResult<String> {
        let cmd = vec!["git".to_string(), "diff".to_string()];
        let output = self.run_command(&cmd)?;
        Ok(output)
    }

    /// Git implementation of list_untracked_files.
    ///
    /// Uses `git ls-files --others --exclude-standard` to list files that are
    /// not tracked by git and not ignored by `.gitignore` or global gitignore
    /// rules. The `--exclude-standard` flag applies all standard exclusion
    /// rules (`.gitignore`, `.git/info/exclude`, and the global gitignore).
    ///
    /// See: https://git-scm.com/docs/git-ls-files
    fn git_list_untracked_files(&self) -> VcsResult<Vec<String>> {
        let cmd = vec![
            "git".to_string(),
            "ls-files".to_string(),
            "--others".to_string(),
            "--exclude-standard".to_string(),
        ];
        let output = self.run_command(&cmd)?;
        let files: Vec<String> = output
            .lines()
            .map(|line| line.trim().to_string())
            .filter(|line| !line.is_empty())
            .collect();
        Ok(files)
    }

    /// Git implementation of read_file_at_commit.
    ///
    /// Uses `git show <commit>:<path>` to retrieve the file content as it
    /// existed at a specific commit. Returns raw bytes to support binary files.
    ///
    /// See: https://git-scm.com/docs/git-show
    fn git_read_file_at_commit(&self, commit: &str, path: &str) -> VcsResult<Vec<u8>> {
        let cmd = vec![
            "git".to_string(),
            "show".to_string(),
            format!("{}:{}", commit, path),
        ];
        // We need raw bytes here, so we use run_command_bytes instead of
        // run_command which converts to UTF-8.
        self.run_command_bytes(&cmd)
    }

    /// Git implementation of is_binary_file.
    ///
    /// Uses `git diff --numstat` with `/dev/null` comparison to detect binary
    /// files. Git reports binary files with `-` in both the additions and
    /// deletions columns. For files not in the index (untracked), falls back
    /// to checking for null bytes in the first 8KB of the file content.
    ///
    /// See: https://git-scm.com/docs/git-diff (--numstat option)
    fn git_is_binary_file(&self, path: &str) -> VcsResult<bool> {
        // First try git's binary detection for tracked/staged files.
        let cmd = vec![
            "git".to_string(),
            "diff".to_string(),
            "--numstat".to_string(),
            "--cached".to_string(),
            "--".to_string(),
            path.to_string(),
        ];

        match self.run_command(&cmd) {
            Ok(output) => {
                let output = output.trim();
                if !output.is_empty() {
                    // Binary files are reported as "-\t-\t<path>"
                    return Ok(output.starts_with("-\t-\t"));
                }
            }
            Err(_) => {
                // Command failed, fall through to content inspection.
            }
        }

        // Fallback: inspect the file content for null bytes (a standard
        // heuristic for binary data, used by git itself).
        let full_path = self.root.join(path);
        if full_path.exists() {
            let content = std::fs::read(&full_path).map_err(VcsError::Io)?;
            // Check the first 8KB for null bytes, matching git's heuristic.
            // See: https://git-scm.com/docs/gitattributes (binary macro)
            let check_len = content.len().min(8192);
            Ok(content[..check_len].contains(&0u8))
        } else {
            // File doesn't exist on disk; cannot determine.
            Ok(false)
        }
    }

    // =========================================================================
    // Git-specific Patch Application Implementations
    // =========================================================================
    //
    // These methods implement patch application for Git repositories.
    // They use `git apply` with stdin piping to apply unified diff patches
    // to the working tree or index.
    //
    // See: https://git-scm.com/docs/git-apply

    /// Git implementation of apply_patch / apply_patch_to_index.
    ///
    /// Uses `git apply` to apply a unified diff patch. When `cached` is true,
    /// the `--cached` flag is passed to apply the patch to the index only
    /// (equivalent to staging the changes without modifying the working tree).
    ///
    /// The patch content is piped via stdin to avoid shell escaping issues
    /// and temporary file management. The `--whitespace=nowarn` flag
    /// suppresses warnings about trailing whitespace that could cause
    /// spurious failures.
    ///
    /// See: https://git-scm.com/docs/git-apply
    fn git_apply_patch(&self, patch: &str, cached: bool) -> VcsResult<()> {
        let mut args = vec![
            "git".to_string(),
            "apply".to_string(),
            "--whitespace=nowarn".to_string(),
        ];

        if cached {
            args.push("--cached".to_string());
        }

        // Read patch from stdin (signified by "-").
        args.push("-".to_string());

        let patch_bytes: std::borrow::Cow<'_, [u8]> = if patch.as_bytes().last() == Some(&b'\n') {
            std::borrow::Cow::Borrowed(patch.as_bytes())
        } else {
            let mut bytes = Vec::with_capacity(patch.len() + 1);
            bytes.extend_from_slice(patch.as_bytes());
            bytes.push(b'\n');
            std::borrow::Cow::Owned(bytes)
        };

        self.run_command_with_stdin(&args, patch_bytes.as_ref())?;
        Ok(())
    }

    /// Run a VCS command and return raw bytes (not decoded to UTF-8).
    ///
    /// This is needed for operations like `git show <commit>:<path>` where
    /// the output may contain binary data that is not valid UTF-8.
    fn run_command_bytes(&self, cmd: &[String]) -> VcsResult<Vec<u8>> {
        let output = Command::new(&cmd[0])
            .args(&cmd[1..])
            .current_dir(&self.root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ASKPASS", "echo")
            .env("SSH_ASKPASS", "echo")
            .stdin(Stdio::null())
            .reliable_output()
            .map_err(|e| VcsError::CommandFailed {
                command: cmd.join(" "),
                exit_code: -1,
                stderr: e.to_string(),
            })?;

        if output.status.success() {
            Ok(output.stdout)
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            Err(VcsError::CommandFailed {
                command: cmd.join(" "),
                exit_code: output.status.code().unwrap_or(-1),
                stderr: stderr.to_string(),
            })
        }
    }

    /// Run a VCS command with data piped to stdin.
    ///
    /// This is needed for operations like `git apply -` where patch content
    /// is provided via stdin rather than as a file argument. The command is
    /// spawned with a piped stdin, the provided data is written, and then
    /// the command's exit status is checked.
    fn run_command_with_stdin(&self, cmd: &[String], stdin_data: &[u8]) -> VcsResult<String> {
        use std::io::Write;

        let mut child = Command::new(&cmd[0])
            .args(&cmd[1..])
            .current_dir(&self.root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ASKPASS", "echo")
            .env("SSH_ASKPASS", "echo")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| VcsError::CommandFailed {
                command: cmd.join(" "),
                exit_code: -1,
                stderr: e.to_string(),
            })?;

        // Write stdin data and drop the handle to signal EOF.
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(stdin_data).map_err(|e| VcsError::CommandFailed {
                command: cmd.join(" "),
                exit_code: -1,
                stderr: format!("failed to write stdin: {}", e),
            })?;
            // stdin is dropped here, closing the pipe.
        }

        let output = child.reliable_wait_with_output().map_err(|e| VcsError::CommandFailed {
            command: cmd.join(" "),
            exit_code: -1,
            stderr: format!("failed to wait for command: {}", e),
        })?;

        if output.status.success() {
            String::from_utf8(output.stdout).map_err(VcsError::Utf8)
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            Err(VcsError::CommandFailed {
                command: cmd.join(" "),
                exit_code: output.status.code().unwrap_or(-1),
                stderr: stderr.to_string(),
            })
        }
    }
}

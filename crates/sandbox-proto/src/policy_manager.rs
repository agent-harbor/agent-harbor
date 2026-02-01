// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Policy manager for loading, merging, and evaluating sandbox policies.
//!
//! The [`PolicyManager`] is the main entry point for working with policies.
//! It handles:
//! - Loading policies from multiple scopes (system, user, project, session)
//! - Merging policies with correct precedence
//! - Evaluating access requests against the merged policy
//! - Recording and persisting runtime approvals
//!
//! ## Usage
//!
//! ```rust,ignore
//! use sandbox_proto::policy_manager::PolicyManager;
//! use sandbox_proto::policy::{PolicyScope, OperationType};
//! use std::path::Path;
//!
//! // Load policies for a project
//! let manager = PolicyManager::load(Some(Path::new("/home/user/project"))).await?;
//!
//! // Check if an operation is allowed
//! let decision = manager.check_access(Path::new("/etc/passwd"), OperationType::Read);
//!
//! if decision.is_allowed() {
//!     // Proceed with operation
//! } else if decision.requires_prompt() {
//!     // Ask user for approval
//! }
//! ```
//!
//! ## Persistence
//!
//! Session approvals can be persisted to disk for future sessions:
//!
//! ```rust,ignore
//! // Record an approval during the session
//! manager.record_approval(Path::new("/home/user/file.txt"), OperationType::Write, PolicyScope::Project);
//!
//! // Save to disk (to project or user scope)
//! manager.save_approvals(PolicyScope::Project).await?;
//! ```

use crate::policy::{OperationType, PolicyDecision, PolicyScope, SandboxPolicy};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

/// Error type for policy operations.
#[derive(Debug)]
pub enum PolicyError {
    /// IO error reading/writing policy files
    Io(io::Error),
    /// TOML parsing error
    TomlParse(toml::de::Error),
    /// TOML serialization error
    TomlSerialize(toml::ser::Error),
    /// Invalid scope for the operation
    InvalidScope(String),
    /// Policy file not found
    NotFound(PathBuf),
}

impl std::fmt::Display for PolicyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PolicyError::Io(e) => write!(f, "IO error: {}", e),
            PolicyError::TomlParse(e) => write!(f, "TOML parse error: {}", e),
            PolicyError::TomlSerialize(e) => write!(f, "TOML serialize error: {}", e),
            PolicyError::InvalidScope(msg) => write!(f, "Invalid scope: {}", msg),
            PolicyError::NotFound(path) => write!(f, "Policy file not found: {}", path.display()),
        }
    }
}

impl std::error::Error for PolicyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            PolicyError::Io(e) => Some(e),
            PolicyError::TomlParse(e) => Some(e),
            PolicyError::TomlSerialize(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for PolicyError {
    fn from(e: io::Error) -> Self {
        PolicyError::Io(e)
    }
}

impl From<toml::de::Error> for PolicyError {
    fn from(e: toml::de::Error) -> Self {
        PolicyError::TomlParse(e)
    }
}

impl From<toml::ser::Error> for PolicyError {
    fn from(e: toml::ser::Error) -> Self {
        PolicyError::TomlSerialize(e)
    }
}

/// Result type for policy operations.
pub type PolicyResult<T> = Result<T, PolicyError>;

/// A recorded approval from a session.
///
/// This tracks individual approvals that were granted during runtime,
/// which can later be persisted to policy files.
#[derive(Debug, Clone)]
pub struct RecordedApproval {
    /// The path that was approved
    pub path: PathBuf,
    /// The operation type that was approved
    pub operation: OperationType,
    /// The scope where this approval should be saved
    pub target_scope: PolicyScope,
}

/// Manager for sandbox policies.
///
/// The PolicyManager handles loading policies from multiple scopes,
/// merging them with correct precedence, and evaluating access requests.
///
/// ## Policy Precedence
///
/// Policies are loaded from multiple scopes with the following precedence
/// (highest to lowest):
///
/// 1. Session (in-memory runtime approvals)
/// 2. Project (`<repo>/.agents/policies/`)
/// 3. User (`~/.config/agent-harbor/policies/`)
/// 4. System (`/etc/agent-harbor/policies/`)
///
/// When evaluating a request:
/// - Denied paths always take precedence (from any scope)
/// - Higher-precedence scopes override lower ones for allows
/// - If no rule matches, the request requires approval
pub struct PolicyManager {
    /// The merged policy from all scopes
    merged_policy: SandboxPolicy,

    /// Individual policies by scope (for debugging/inspection)
    policies_by_scope: HashMap<PolicyScope, SandboxPolicy>,

    /// Session approvals that haven't been persisted yet
    session_approvals: Vec<RecordedApproval>,

    /// The project root, if any
    project_root: Option<PathBuf>,
}

impl PolicyManager {
    /// Creates a new PolicyManager with no loaded policies.
    ///
    /// Use this to build up policies manually, or use [`load`] to
    /// load from filesystem.
    pub fn new() -> Self {
        Self {
            merged_policy: SandboxPolicy::new(),
            policies_by_scope: HashMap::new(),
            session_approvals: Vec::new(),
            project_root: None,
        }
    }

    /// Creates a new PolicyManager with a project root but no loaded policies.
    pub fn with_project_root(project_root: PathBuf) -> Self {
        Self {
            merged_policy: SandboxPolicy::new(),
            policies_by_scope: HashMap::new(),
            session_approvals: Vec::new(),
            project_root: Some(project_root),
        }
    }

    /// Loads policies from all available scopes.
    ///
    /// This scans the policy directories for each scope and loads all
    /// `.toml` files found. Policies are merged with proper precedence.
    ///
    /// # Arguments
    ///
    /// * `project_root` - Optional path to the project root for loading
    ///   project-specific policies
    ///
    /// # Errors
    ///
    /// Returns an error if any policy file cannot be parsed. Missing
    /// directories are silently ignored.
    pub fn load(project_root: Option<&Path>) -> PolicyResult<Self> {
        let mut manager = Self {
            merged_policy: SandboxPolicy::new(),
            policies_by_scope: HashMap::new(),
            session_approvals: Vec::new(),
            project_root: project_root.map(PathBuf::from),
        };

        // Load policies in order of precedence (lowest first)
        for scope in [PolicyScope::System, PolicyScope::User, PolicyScope::Project] {
            if let Some(policy_dir) = scope.policy_dir(project_root) {
                if let Ok(policy) = manager.load_scope_policies(&policy_dir) {
                    manager.policies_by_scope.insert(scope, policy);
                }
            }
        }

        // Rebuild merged policy
        manager.rebuild_merged_policy();

        Ok(manager)
    }

    /// Loads all policy files from a directory.
    fn load_scope_policies(&self, policy_dir: &Path) -> PolicyResult<SandboxPolicy> {
        let mut merged = SandboxPolicy::new();

        // Check if directory exists
        if !policy_dir.exists() {
            return Ok(merged);
        }

        // Read all .toml files in the directory
        let entries = std::fs::read_dir(policy_dir)?;

        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "toml") {
                let content = std::fs::read_to_string(&path)?;
                let policy = SandboxPolicy::from_toml(&content)?;
                merged.merge(&policy);
            }
        }

        Ok(merged)
    }

    /// Rebuilds the merged policy from all scopes.
    fn rebuild_merged_policy(&mut self) {
        self.merged_policy = SandboxPolicy::new();

        // Merge in order of precedence (lowest first, so higher overwrites)
        for scope in [PolicyScope::System, PolicyScope::User, PolicyScope::Project] {
            if let Some(policy) = self.policies_by_scope.get(&scope) {
                self.merged_policy.merge(policy);
            }
        }

        // Apply session approvals on top
        self.apply_session_approvals();
    }

    /// Applies session approvals to the merged policy.
    fn apply_session_approvals(&mut self) {
        for approval in &self.session_approvals {
            let pattern_set = match approval.operation {
                OperationType::Read => &mut self.merged_policy.allowed_read_paths,
                OperationType::Write => &mut self.merged_policy.allowed_write_paths,
                OperationType::Execute => &mut self.merged_policy.allowed_exec_paths,
            };
            pattern_set.exact.push(approval.path.clone());
        }
    }

    /// Checks if an operation is allowed by policy.
    ///
    /// This evaluates the path against the merged policy:
    /// 1. If the path matches any denied pattern, returns Deny
    /// 2. If the path matches an allowed pattern for the operation, returns Allow
    /// 3. Otherwise, returns RequiresApproval
    ///
    /// # Arguments
    ///
    /// * `path` - The filesystem path being accessed
    /// * `operation` - The type of operation being performed
    ///
    /// # Returns
    ///
    /// A [`PolicyDecision`] indicating whether the operation is allowed,
    /// denied, or requires explicit approval.
    pub fn check_access(&self, path: &Path, operation: OperationType) -> PolicyDecision {
        // Denied paths always take precedence
        if self.merged_policy.denied_paths.matches(path) {
            return PolicyDecision::deny_with_reason("Path is denied by policy");
        }

        // Check the appropriate allowed list based on operation
        let is_allowed = match operation {
            OperationType::Read => self.merged_policy.allowed_read_paths.matches(path),
            OperationType::Write => self.merged_policy.allowed_write_paths.matches(path),
            OperationType::Execute => self.merged_policy.allowed_exec_paths.matches(path),
        };

        if is_allowed {
            PolicyDecision::allow()
        } else {
            PolicyDecision::requires_approval()
        }
    }

    /// Checks access using an operation string.
    ///
    /// This is a convenience method that parses the operation string
    /// before checking access.
    ///
    /// # Arguments
    ///
    /// * `path` - The filesystem path being accessed
    /// * `operation` - The operation as a string (e.g., "read", "write", "execute")
    ///
    /// # Returns
    ///
    /// A [`PolicyDecision`], or RequiresApproval if the operation string
    /// is not recognized.
    pub fn check_access_str(&self, path: &Path, operation: &str) -> PolicyDecision {
        match OperationType::parse(operation) {
            Some(op) => self.check_access(path, op),
            None => {
                // Unknown operation type - require approval to be safe
                PolicyDecision::requires_approval()
            }
        }
    }

    /// Records an approval for later persistence.
    ///
    /// This adds the approval to the session and immediately applies it
    /// to the merged policy, so subsequent access checks will allow it.
    ///
    /// # Arguments
    ///
    /// * `path` - The path that was approved
    /// * `operation` - The operation that was approved
    /// * `target_scope` - The scope where this approval should be saved
    ///   when [`save_approvals`] is called
    pub fn record_approval(
        &mut self,
        path: &Path,
        operation: OperationType,
        target_scope: PolicyScope,
    ) {
        let approval = RecordedApproval {
            path: path.to_path_buf(),
            operation,
            target_scope,
        };

        // Add to session approvals
        self.session_approvals.push(approval.clone());

        // Immediately apply to merged policy
        let pattern_set = match operation {
            OperationType::Read => &mut self.merged_policy.allowed_read_paths,
            OperationType::Write => &mut self.merged_policy.allowed_write_paths,
            OperationType::Execute => &mut self.merged_policy.allowed_exec_paths,
        };
        pattern_set.exact.push(path.to_path_buf());
    }

    /// Saves session approvals to a policy file.
    ///
    /// This persists all session approvals that target the given scope
    /// to a new policy file. The approvals are saved as exact path patterns.
    ///
    /// # Arguments
    ///
    /// * `scope` - The scope to save approvals for. Must be User or Project.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The scope is System or Session (cannot save to these)
    /// - The policy directory cannot be created
    /// - The policy file cannot be written
    pub fn save_approvals(&self, scope: PolicyScope) -> PolicyResult<()> {
        // Validate scope
        if scope == PolicyScope::System {
            return Err(PolicyError::InvalidScope(
                "Cannot save approvals to system scope".to_string(),
            ));
        }
        if scope == PolicyScope::Session {
            return Err(PolicyError::InvalidScope(
                "Session scope has no persistent storage".to_string(),
            ));
        }

        // Get the policy directory for this scope
        let policy_dir = scope.policy_dir(self.project_root.as_deref()).ok_or_else(|| {
            PolicyError::InvalidScope(format!(
                "Cannot determine policy directory for scope {:?}",
                scope
            ))
        })?;

        // Collect approvals for this scope
        let approvals: Vec<_> =
            self.session_approvals.iter().filter(|a| a.target_scope == scope).collect();

        if approvals.is_empty() {
            // Nothing to save
            return Ok(());
        }

        // Build a policy from the approvals
        let mut policy = SandboxPolicy::new();
        for approval in approvals {
            let pattern_set = match approval.operation {
                OperationType::Read => &mut policy.allowed_read_paths,
                OperationType::Write => &mut policy.allowed_write_paths,
                OperationType::Execute => &mut policy.allowed_exec_paths,
            };
            pattern_set.exact.push(approval.path.clone());
        }

        // Create the policy directory if it doesn't exist
        std::fs::create_dir_all(&policy_dir)?;

        // Generate a unique filename for session approvals
        let filename = format!("session-approvals-{}.toml", std::process::id());
        let policy_path = policy_dir.join(filename);

        // Write the policy file
        let toml_content = policy.to_toml()?;
        std::fs::write(&policy_path, toml_content)?;

        Ok(())
    }

    /// Adds a policy for a specific scope.
    ///
    /// This is useful for programmatically building up policies
    /// without loading from files.
    pub fn add_policy(&mut self, scope: PolicyScope, policy: SandboxPolicy) {
        self.policies_by_scope.entry(scope).or_default().merge(&policy);
        self.rebuild_merged_policy();
    }

    /// Returns the merged policy.
    pub fn merged_policy(&self) -> &SandboxPolicy {
        &self.merged_policy
    }

    /// Returns the policy for a specific scope, if loaded.
    pub fn policy_for_scope(&self, scope: PolicyScope) -> Option<&SandboxPolicy> {
        self.policies_by_scope.get(&scope)
    }

    /// Returns all recorded session approvals.
    pub fn session_approvals(&self) -> &[RecordedApproval] {
        &self.session_approvals
    }

    /// Clears all session approvals.
    ///
    /// Note: This does not remove approvals that have already been
    /// persisted to disk.
    pub fn clear_session_approvals(&mut self) {
        self.session_approvals.clear();
        self.rebuild_merged_policy();
    }

    /// Returns the project root, if set.
    pub fn project_root(&self) -> Option<&Path> {
        self.project_root.as_deref()
    }
}

impl Default for PolicyManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Builder for constructing policies programmatically.
///
/// This provides a fluent interface for building policies:
///
/// ```rust
/// use sandbox_proto::policy_manager::PolicyBuilder;
/// use std::path::PathBuf;
///
/// let policy = PolicyBuilder::new()
///     .allow_read_exact(PathBuf::from("/etc/passwd"))
///     .allow_read_prefix(PathBuf::from("/home/user"))
///     .deny_glob("**/.git/**".to_string())
///     .build();
/// ```
#[derive(Debug, Default)]
pub struct PolicyBuilder {
    policy: SandboxPolicy,
}

impl PolicyBuilder {
    /// Creates a new empty policy builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds an exact path to the read allow list.
    pub fn allow_read_exact(mut self, path: PathBuf) -> Self {
        self.policy.allowed_read_paths.exact.push(path);
        self
    }

    /// Adds a prefix path to the read allow list.
    pub fn allow_read_prefix(mut self, path: PathBuf) -> Self {
        self.policy.allowed_read_paths.prefix.push(path);
        self
    }

    /// Adds a glob pattern to the read allow list.
    pub fn allow_read_glob(mut self, pattern: String) -> Self {
        self.policy.allowed_read_paths.glob.push(pattern);
        self
    }

    /// Adds an exact path to the write allow list.
    pub fn allow_write_exact(mut self, path: PathBuf) -> Self {
        self.policy.allowed_write_paths.exact.push(path);
        self
    }

    /// Adds a prefix path to the write allow list.
    pub fn allow_write_prefix(mut self, path: PathBuf) -> Self {
        self.policy.allowed_write_paths.prefix.push(path);
        self
    }

    /// Adds a glob pattern to the write allow list.
    pub fn allow_write_glob(mut self, pattern: String) -> Self {
        self.policy.allowed_write_paths.glob.push(pattern);
        self
    }

    /// Adds an exact path to the exec allow list.
    pub fn allow_exec_exact(mut self, path: PathBuf) -> Self {
        self.policy.allowed_exec_paths.exact.push(path);
        self
    }

    /// Adds a prefix path to the exec allow list.
    pub fn allow_exec_prefix(mut self, path: PathBuf) -> Self {
        self.policy.allowed_exec_paths.prefix.push(path);
        self
    }

    /// Adds a glob pattern to the exec allow list.
    pub fn allow_exec_glob(mut self, pattern: String) -> Self {
        self.policy.allowed_exec_paths.glob.push(pattern);
        self
    }

    /// Adds an exact path to the deny list.
    pub fn deny_exact(mut self, path: PathBuf) -> Self {
        self.policy.denied_paths.exact.push(path);
        self
    }

    /// Adds a prefix path to the deny list.
    pub fn deny_prefix(mut self, path: PathBuf) -> Self {
        self.policy.denied_paths.prefix.push(path);
        self
    }

    /// Adds a glob pattern to the deny list.
    pub fn deny_glob(mut self, pattern: String) -> Self {
        self.policy.denied_paths.glob.push(pattern);
        self
    }

    /// Builds the policy.
    pub fn build(self) -> SandboxPolicy {
        self.policy
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // =========================================================================
    // PolicyManager Basic Tests
    // =========================================================================

    /// Verifies PolicyManager creation with default state.
    #[test]
    fn test_policy_manager_new() {
        let manager = PolicyManager::new();
        assert!(manager.merged_policy().allowed_read_paths.is_empty());
        assert!(manager.session_approvals().is_empty());
        assert!(manager.project_root().is_none());
    }

    /// Verifies PolicyManager creation with project root.
    #[test]
    fn test_policy_manager_with_project_root() {
        let manager = PolicyManager::with_project_root(PathBuf::from("/home/user/project"));
        assert_eq!(
            manager.project_root(),
            Some(Path::new("/home/user/project"))
        );
    }

    // =========================================================================
    // Access Checking Tests
    // =========================================================================

    /// Verifies basic read access checking.
    #[test]
    fn test_check_access_read() {
        let mut manager = PolicyManager::new();
        let policy = PolicyBuilder::new().allow_read_prefix(PathBuf::from("/home/user")).build();
        manager.add_policy(PolicyScope::User, policy);

        // Allowed path
        let decision = manager.check_access(Path::new("/home/user/file.txt"), OperationType::Read);
        assert!(decision.is_allowed());

        // Path not in allow list
        let decision = manager.check_access(Path::new("/etc/passwd"), OperationType::Read);
        assert!(decision.requires_prompt());
    }

    /// Verifies write access checking.
    #[test]
    fn test_check_access_write() {
        let mut manager = PolicyManager::new();
        let policy = PolicyBuilder::new()
            .allow_write_exact(PathBuf::from("/tmp/allowed.txt"))
            .build();
        manager.add_policy(PolicyScope::User, policy);

        let decision = manager.check_access(Path::new("/tmp/allowed.txt"), OperationType::Write);
        assert!(decision.is_allowed());

        let decision = manager.check_access(Path::new("/tmp/other.txt"), OperationType::Write);
        assert!(decision.requires_prompt());
    }

    /// Verifies execute access checking.
    #[test]
    fn test_check_access_execute() {
        let mut manager = PolicyManager::new();
        let policy = PolicyBuilder::new().allow_exec_prefix(PathBuf::from("/usr/bin")).build();
        manager.add_policy(PolicyScope::User, policy);

        let decision = manager.check_access(Path::new("/usr/bin/git"), OperationType::Execute);
        assert!(decision.is_allowed());

        let decision =
            manager.check_access(Path::new("/home/user/script.sh"), OperationType::Execute);
        assert!(decision.requires_prompt());
    }

    /// Verifies denied paths take precedence over allows.
    #[test]
    fn test_check_access_deny_precedence() {
        let mut manager = PolicyManager::new();
        let policy = PolicyBuilder::new()
            .allow_read_prefix(PathBuf::from("/home/user"))
            .deny_glob("**/.git/**".to_string())
            .build();
        manager.add_policy(PolicyScope::User, policy);

        // Regular path under /home/user is allowed
        let decision = manager.check_access(Path::new("/home/user/file.txt"), OperationType::Read);
        assert!(decision.is_allowed());

        // .git directory is denied even though it's under /home/user
        let decision = manager.check_access(
            Path::new("/home/user/project/.git/config"),
            OperationType::Read,
        );
        assert!(decision.is_denied());
    }

    /// Verifies check_access_str works with string operations.
    #[test]
    fn test_check_access_str() {
        let mut manager = PolicyManager::new();
        let policy = PolicyBuilder::new().allow_read_exact(PathBuf::from("/etc/passwd")).build();
        manager.add_policy(PolicyScope::User, policy);

        // Various string formats should work
        let decision = manager.check_access_str(Path::new("/etc/passwd"), "read");
        assert!(decision.is_allowed());

        let decision = manager.check_access_str(Path::new("/etc/passwd"), "READ");
        assert!(decision.is_allowed());

        let decision = manager.check_access_str(Path::new("/etc/passwd"), "r");
        assert!(decision.is_allowed());

        // Unknown operation requires approval
        let decision = manager.check_access_str(Path::new("/etc/passwd"), "unknown");
        assert!(decision.requires_prompt());
    }

    // =========================================================================
    // Policy Merging Tests
    // =========================================================================

    /// Verifies policies from multiple scopes are merged correctly.
    #[test]
    fn test_policy_merging() {
        let mut manager = PolicyManager::new();

        // System policy allows /usr
        let system_policy = PolicyBuilder::new().allow_read_prefix(PathBuf::from("/usr")).build();
        manager.add_policy(PolicyScope::System, system_policy);

        // User policy allows /home/user
        let user_policy =
            PolicyBuilder::new().allow_read_prefix(PathBuf::from("/home/user")).build();
        manager.add_policy(PolicyScope::User, user_policy);

        // Both should be allowed in merged policy
        let decision = manager.check_access(Path::new("/usr/bin/git"), OperationType::Read);
        assert!(decision.is_allowed());

        let decision = manager.check_access(Path::new("/home/user/file.txt"), OperationType::Read);
        assert!(decision.is_allowed());

        // Something else requires approval
        let decision = manager.check_access(Path::new("/etc/passwd"), OperationType::Read);
        assert!(decision.requires_prompt());
    }

    /// Verifies higher-precedence scopes override lower ones for denies.
    #[test]
    fn test_policy_scope_precedence() {
        let mut manager = PolicyManager::new();

        // System policy allows /home
        let system_policy = PolicyBuilder::new().allow_read_prefix(PathBuf::from("/home")).build();
        manager.add_policy(PolicyScope::System, system_policy);

        // Project policy denies /home/user/secret
        let project_policy =
            PolicyBuilder::new().deny_prefix(PathBuf::from("/home/user/secret")).build();
        manager.add_policy(PolicyScope::Project, project_policy);

        // Regular /home path is allowed
        let decision = manager.check_access(Path::new("/home/user/file.txt"), OperationType::Read);
        assert!(decision.is_allowed());

        // Secret directory is denied
        let decision =
            manager.check_access(Path::new("/home/user/secret/key.txt"), OperationType::Read);
        assert!(decision.is_denied());
    }

    // =========================================================================
    // Session Approval Tests
    // =========================================================================

    /// Verifies recording approvals adds them to session and merged policy.
    #[test]
    fn test_record_approval() {
        let mut manager = PolicyManager::new();

        // Initially, path requires approval
        let decision = manager.check_access(Path::new("/tmp/new.txt"), OperationType::Write);
        assert!(decision.requires_prompt());

        // Record an approval
        manager.record_approval(
            Path::new("/tmp/new.txt"),
            OperationType::Write,
            PolicyScope::Project,
        );

        // Now it should be allowed
        let decision = manager.check_access(Path::new("/tmp/new.txt"), OperationType::Write);
        assert!(decision.is_allowed());

        // Check that approval is recorded
        assert_eq!(manager.session_approvals().len(), 1);
        assert_eq!(
            manager.session_approvals()[0].path,
            Path::new("/tmp/new.txt")
        );
    }

    /// Verifies clearing session approvals removes them.
    #[test]
    fn test_clear_session_approvals() {
        let mut manager = PolicyManager::new();

        manager.record_approval(
            Path::new("/tmp/new.txt"),
            OperationType::Write,
            PolicyScope::Project,
        );

        assert!(!manager.session_approvals().is_empty());

        manager.clear_session_approvals();

        assert!(manager.session_approvals().is_empty());

        // Path should require approval again
        let decision = manager.check_access(Path::new("/tmp/new.txt"), OperationType::Write);
        assert!(decision.requires_prompt());
    }

    // =========================================================================
    // Policy Persistence Tests
    // =========================================================================

    /// Verifies save_approvals fails for invalid scopes.
    #[test]
    fn test_save_approvals_invalid_scope() {
        let manager = PolicyManager::new();

        let result = manager.save_approvals(PolicyScope::System);
        assert!(result.is_err());

        let result = manager.save_approvals(PolicyScope::Session);
        assert!(result.is_err());
    }

    /// Verifies save_approvals with empty approvals succeeds.
    #[test]
    fn test_save_approvals_empty() {
        let manager = PolicyManager::with_project_root(PathBuf::from("/tmp/test-project"));

        // Should succeed even with no approvals
        let result = manager.save_approvals(PolicyScope::Project);
        assert!(result.is_ok());
    }

    /// Verifies save_approvals creates policy file.
    #[test]
    fn test_save_approvals_creates_file() {
        // Use tempdir for isolation
        let temp_dir = tempfile::tempdir().expect("create temp dir");
        let project_root = temp_dir.path().to_path_buf();

        let mut manager = PolicyManager::with_project_root(project_root.clone());

        manager.record_approval(
            Path::new("/tmp/approved.txt"),
            OperationType::Write,
            PolicyScope::Project,
        );

        let result = manager.save_approvals(PolicyScope::Project);
        assert!(result.is_ok());

        // Check that policy directory was created
        let policy_dir = project_root.join(".agents").join("policies");
        assert!(policy_dir.exists());

        // Check that a policy file was created
        let entries: Vec<_> = std::fs::read_dir(&policy_dir).expect("read dir").collect();
        assert!(!entries.is_empty());

        // Verify the content
        let entry = entries.into_iter().next().unwrap().expect("entry");
        let content = std::fs::read_to_string(entry.path()).expect("read file");
        assert!(content.contains("/tmp/approved.txt"));
    }

    // =========================================================================
    // PolicyBuilder Tests
    // =========================================================================

    /// Verifies PolicyBuilder creates correct policies.
    #[test]
    fn test_policy_builder() {
        let policy = PolicyBuilder::new()
            .allow_read_exact(PathBuf::from("/etc/passwd"))
            .allow_read_prefix(PathBuf::from("/home/user"))
            .allow_read_glob("**/*.txt".to_string())
            .allow_write_exact(PathBuf::from("/tmp/out.txt"))
            .allow_exec_prefix(PathBuf::from("/usr/bin"))
            .deny_glob("**/.git/**".to_string())
            .build();

        assert!(policy.allowed_read_paths.matches(Path::new("/etc/passwd")));
        assert!(policy.allowed_read_paths.matches(Path::new("/home/user/x")));
        assert!(policy.allowed_read_paths.matches(Path::new("/any/path/file.txt")));
        assert!(policy.allowed_write_paths.matches(Path::new("/tmp/out.txt")));
        assert!(policy.allowed_exec_paths.matches(Path::new("/usr/bin/ls")));
        assert!(policy.denied_paths.matches(Path::new("/repo/.git/config")));
    }

    // =========================================================================
    // PolicyError Tests
    // =========================================================================

    /// Verifies PolicyError Display implementation.
    #[test]
    fn test_policy_error_display() {
        let io_err = PolicyError::Io(io::Error::new(io::ErrorKind::NotFound, "test"));
        assert!(io_err.to_string().contains("IO error"));

        let scope_err = PolicyError::InvalidScope("bad scope".to_string());
        assert!(scope_err.to_string().contains("Invalid scope"));

        let not_found_err = PolicyError::NotFound(PathBuf::from("/missing"));
        assert!(not_found_err.to_string().contains("/missing"));
    }

    /// Verifies PolicyError implements std::error::Error.
    #[test]
    fn test_policy_error_is_std_error() {
        fn assert_error<E: std::error::Error>() {}
        assert_error::<PolicyError>();
    }

    // =========================================================================
    // Policy Loading Tests
    // =========================================================================

    /// Verifies loading from non-existent directories succeeds with empty policy.
    #[test]
    fn test_load_nonexistent_dirs() {
        let temp_dir = tempfile::tempdir().expect("create temp dir");
        let project_root = temp_dir.path().join("nonexistent");

        let result = PolicyManager::load(Some(&project_root));
        assert!(result.is_ok());

        let manager = result.unwrap();
        assert!(manager.merged_policy().allowed_read_paths.is_empty());
    }

    /// Verifies loading policies from files works.
    #[test]
    fn test_load_from_files() {
        let temp_dir = tempfile::tempdir().expect("create temp dir");
        let project_root = temp_dir.path().to_path_buf();

        // Create policy directory structure
        let policy_dir = project_root.join(".agents").join("policies");
        std::fs::create_dir_all(&policy_dir).expect("create dir");

        // Write a policy file
        let policy_content = r#"
[allowed_read_paths]
exact = ["/etc/passwd"]
prefix = ["/home/user"]
"#;
        std::fs::write(policy_dir.join("test.toml"), policy_content).expect("write file");

        // Load policies
        let manager = PolicyManager::load(Some(&project_root)).expect("load");

        // Check that policy was loaded
        let decision = manager.check_access(Path::new("/etc/passwd"), OperationType::Read);
        assert!(decision.is_allowed());

        let decision = manager.check_access(Path::new("/home/user/file.txt"), OperationType::Read);
        assert!(decision.is_allowed());
    }

    /// Verifies multiple policy files in a directory are merged.
    #[test]
    fn test_load_multiple_files() {
        let temp_dir = tempfile::tempdir().expect("create temp dir");
        let project_root = temp_dir.path().to_path_buf();

        let policy_dir = project_root.join(".agents").join("policies");
        std::fs::create_dir_all(&policy_dir).expect("create dir");

        // Write first policy file
        let policy1 = r#"
[allowed_read_paths]
exact = ["/a"]
"#;
        std::fs::write(policy_dir.join("policy1.toml"), policy1).expect("write");

        // Write second policy file
        let policy2 = r#"
[allowed_read_paths]
exact = ["/b"]
"#;
        std::fs::write(policy_dir.join("policy2.toml"), policy2).expect("write");

        let manager = PolicyManager::load(Some(&project_root)).expect("load");

        // Both paths should be allowed
        let decision = manager.check_access(Path::new("/a"), OperationType::Read);
        assert!(decision.is_allowed());

        let decision = manager.check_access(Path::new("/b"), OperationType::Read);
        assert!(decision.is_allowed());
    }
}

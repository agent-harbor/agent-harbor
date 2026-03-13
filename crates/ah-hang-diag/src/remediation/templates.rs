// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Remediation action templates for hang diagnosis.
//!
//! This module provides recommended actions for resolving different types
//! of process hangs. Each blocking category has a set of associated
//! remediation actions with varying priorities.
//!
//! # Action Types
//!
//! Actions are categorized by the type of intervention required:
//!
//! - **AddFlag**: Add a command-line flag (e.g., `--yes`, `-y`)
//! - **SetEnvironment**: Set environment variables (e.g., `CI=true`)
//! - **RedirectInput**: Redirect input from `/dev/null`
//! - **AddTimeout**: Add timeout to the command
//! - **RetryWithBackoff**: Retry the command with exponential backoff
//! - **KillProcess**: Terminate the stuck process
//! - **ReduceConcurrency**: Lower parallelism settings
//! - **ProfileCpu**: Profile CPU usage to identify busy loops
//!
//! # Priority
//!
//! Actions are assigned priorities from 1 (highest) to 5 (lowest).
//! Higher-priority actions should be attempted first as they are
//! typically less invasive or more likely to succeed.
//!
//! # Example
//!
//! ```
//! use ah_hang_diag::BlockedCategory;
//! use ah_hang_diag::remediation::get_remediation_actions;
//!
//! let actions = get_remediation_actions(BlockedCategory::Interactive);
//! for action in actions {
//!     println!("{}: {} (priority {})", action.action_type, action.description, action.priority);
//! }
//! ```

use crate::BlockedCategory;
use serde::{Deserialize, Serialize};

/// Types of remediation actions that can be taken.
///
/// Each type represents a class of intervention that can be used
/// to resolve or work around a process hang.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RemediationActionType {
    /// Add a command-line flag to enable non-interactive mode.
    ///
    /// Common flags include `--yes`, `-y`, `--assume-yes`, `--batch`,
    /// `--non-interactive`, `--no-input`, etc.
    ///
    /// # Examples
    /// - `apt-get install -y package`
    /// - `npm install --yes`
    /// - `pip install --yes`
    AddFlag,

    /// Set environment variables to indicate non-interactive context.
    ///
    /// Common variables include:
    /// - `CI=true` - Many tools check for CI environment
    /// - `DEBIAN_FRONTEND=noninteractive` - For Debian/Ubuntu packages
    /// - `NONINTERACTIVE=1` - Generic non-interactive flag
    SetEnvironment,

    /// Redirect standard input from `/dev/null`.
    ///
    /// This prevents processes from blocking on input and often causes
    /// them to use default values or fail gracefully.
    ///
    /// # Example
    /// ```bash
    /// command < /dev/null
    /// ```
    RedirectInput,

    /// Add a timeout to the command.
    ///
    /// This ensures the command will eventually terminate, even if
    /// it gets stuck. Useful for network operations or long-running
    /// tasks.
    ///
    /// # Examples
    /// - `timeout 30s command` (coreutils)
    /// - `curl --max-time 30 url`
    /// - `wget --timeout=30 url`
    AddTimeout,

    /// Retry the command with exponential backoff.
    ///
    /// This is useful for transient failures, especially network-related
    /// issues that may resolve themselves.
    ///
    /// Typical backoff sequence: 1s, 2s, 4s, 8s, 16s (max 5 retries)
    RetryWithBackoff,

    /// Terminate the stuck process.
    ///
    /// This is a last resort when other remediation actions fail.
    /// Should be used with caution as it may leave the system in
    /// an inconsistent state.
    ///
    /// Sequence: SIGTERM first, then SIGKILL after timeout
    KillProcess,

    /// Reduce concurrency or parallelism settings.
    ///
    /// High parallelism can lead to resource contention or deadlocks.
    /// Reducing parallelism may allow the task to complete.
    ///
    /// # Examples
    /// - `make -j1` instead of `make -j8`
    /// - `npm install --jobs=1`
    /// - Setting `GOMAXPROCS=1`
    ReduceConcurrency,

    /// Profile CPU usage to identify busy loops.
    ///
    /// This is a diagnostic action that helps understand why a process
    /// is consuming CPU without making progress.
    ///
    /// # Tools
    /// - `perf record -p PID`
    /// - `py-spy dump --pid PID` (for Python)
    /// - `async-profiler` (for Java)
    ProfileCpu,

    /// Generate a thread dump for deadlock analysis.
    ///
    /// This is a diagnostic action that captures the state of all
    /// threads, useful for identifying deadlocks or lock contention.
    ///
    /// # Methods
    /// - `jstack PID` (for Java)
    /// - `gdb -batch -ex "thread apply all bt" -p PID`
    /// - `kill -SIGQUIT PID` (triggers stack trace in some runtimes)
    ThreadDump,

    /// Check network connectivity.
    ///
    /// Verify that the network is available and the target host
    /// is reachable before retrying network operations.
    ///
    /// # Actions
    /// - Ping the target host
    /// - Check DNS resolution
    /// - Verify firewall rules
    CheckConnectivity,
}

impl std::fmt::Display for RemediationActionType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RemediationActionType::AddFlag => write!(f, "AddFlag"),
            RemediationActionType::SetEnvironment => write!(f, "SetEnvironment"),
            RemediationActionType::RedirectInput => write!(f, "RedirectInput"),
            RemediationActionType::AddTimeout => write!(f, "AddTimeout"),
            RemediationActionType::RetryWithBackoff => write!(f, "RetryWithBackoff"),
            RemediationActionType::KillProcess => write!(f, "KillProcess"),
            RemediationActionType::ReduceConcurrency => write!(f, "ReduceConcurrency"),
            RemediationActionType::ProfileCpu => write!(f, "ProfileCpu"),
            RemediationActionType::ThreadDump => write!(f, "ThreadDump"),
            RemediationActionType::CheckConnectivity => write!(f, "CheckConnectivity"),
        }
    }
}

/// A recommended remediation action for a blocked process.
///
/// Actions include a type, description, optional example, and priority.
/// Higher priority (lower number) actions should be attempted first.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemediationAction {
    /// The type of remediation action.
    pub action_type: RemediationActionType,

    /// Human-readable description of the action.
    pub description: String,

    /// Optional example showing how to implement the action.
    ///
    /// Examples may include command-line snippets, environment variable
    /// settings, or code patterns.
    pub example: Option<String>,

    /// Priority level (1 = highest, 5 = lowest).
    ///
    /// Actions with lower priority numbers should be attempted first
    /// as they are typically less invasive or more likely to succeed.
    pub priority: u8,
}

impl RemediationAction {
    /// Creates a new remediation action.
    ///
    /// # Arguments
    ///
    /// * `action_type` - The type of action.
    /// * `description` - Human-readable description.
    /// * `priority` - Priority level (1-5, 1 = highest).
    pub fn new(
        action_type: RemediationActionType,
        description: impl Into<String>,
        priority: u8,
    ) -> Self {
        Self {
            action_type,
            description: description.into(),
            example: None,
            priority: priority.clamp(1, 5),
        }
    }

    /// Adds an example to the action.
    pub fn with_example(mut self, example: impl Into<String>) -> Self {
        self.example = Some(example.into());
        self
    }
}

/// Returns recommended remediation actions for a blocked category.
///
/// The actions are returned in priority order (highest priority first).
///
/// # Arguments
///
/// * `category` - The blocked category to get actions for.
///
/// # Returns
///
/// A vector of recommended actions, sorted by priority.
///
/// # Example
///
/// ```
/// use ah_hang_diag::BlockedCategory;
/// use ah_hang_diag::remediation::get_remediation_actions;
///
/// let actions = get_remediation_actions(BlockedCategory::Interactive);
/// assert!(!actions.is_empty());
/// assert_eq!(actions[0].priority, 1); // First action has highest priority
/// ```
pub fn get_remediation_actions(category: BlockedCategory) -> Vec<RemediationAction> {
    let mut actions = match category {
        BlockedCategory::Interactive => vec![
            RemediationAction::new(
                RemediationActionType::AddFlag,
                "Add --yes, -y, or equivalent flag to skip prompts",
                1,
            )
            .with_example("apt-get install -y package"),
            RemediationAction::new(
                RemediationActionType::SetEnvironment,
                "Set CI=true or DEBIAN_FRONTEND=noninteractive",
                2,
            )
            .with_example("CI=true npm install"),
            RemediationAction::new(
                RemediationActionType::RedirectInput,
                "Redirect stdin from /dev/null to prevent blocking on input",
                3,
            )
            .with_example("command < /dev/null"),
            RemediationAction::new(
                RemediationActionType::KillProcess,
                "Terminate the process if interactive mode cannot be disabled",
                4,
            )
            .with_example("kill -TERM $PID"),
        ],

        BlockedCategory::Network => vec![
            RemediationAction::new(
                RemediationActionType::AddTimeout,
                "Add --timeout or --max-time flag to limit wait time",
                1,
            )
            .with_example("curl --max-time 30 https://example.com"),
            RemediationAction::new(
                RemediationActionType::CheckConnectivity,
                "Verify network connectivity and DNS resolution",
                2,
            )
            .with_example("ping -c 1 example.com && nslookup example.com"),
            RemediationAction::new(
                RemediationActionType::RetryWithBackoff,
                "Retry the command with exponential backoff",
                3,
            )
            .with_example("for i in 1 2 4 8 16; do command && break; sleep $i; done"),
            RemediationAction::new(
                RemediationActionType::KillProcess,
                "Terminate and restart with timeout if connection appears stuck",
                4,
            ),
        ],

        BlockedCategory::BusyLoop => vec![
            RemediationAction::new(
                RemediationActionType::ProfileCpu,
                "Profile CPU usage to identify the hot path",
                1,
            )
            .with_example("perf record -p $PID -g -- sleep 5 && perf report"),
            RemediationAction::new(
                RemediationActionType::ReduceConcurrency,
                "Reduce parallelism to simplify debugging",
                2,
            )
            .with_example("make -j1 instead of make -j8"),
            RemediationAction::new(
                RemediationActionType::AddTimeout,
                "Add iteration limits or timeouts to loops",
                3,
            ),
            RemediationAction::new(
                RemediationActionType::KillProcess,
                "Terminate the runaway process",
                4,
            )
            .with_example("kill -TERM $PID; sleep 5; kill -KILL $PID"),
        ],

        BlockedCategory::DeadlockOrContention => vec![
            RemediationAction::new(
                RemediationActionType::ThreadDump,
                "Generate thread dump for deadlock analysis",
                1,
            )
            .with_example("gdb -batch -ex 'thread apply all bt' -p $PID"),
            RemediationAction::new(
                RemediationActionType::ReduceConcurrency,
                "Reduce number of concurrent threads to minimize contention",
                2,
            )
            .with_example("Set GOMAXPROCS=1 or use -j1"),
            RemediationAction::new(
                RemediationActionType::KillProcess,
                "Terminate deadlocked process and restart",
                3,
            ),
        ],

        BlockedCategory::FileIO => vec![
            RemediationAction::new(
                RemediationActionType::AddTimeout,
                "Add timeout for file operations",
                1,
            )
            .with_example("timeout 30s command"),
            RemediationAction::new(
                RemediationActionType::KillProcess,
                "Terminate if blocked on unavailable filesystem (e.g., NFS)",
                3,
            ),
        ],

        BlockedCategory::WaitingForEvent => vec![
            RemediationAction::new(
                RemediationActionType::AddTimeout,
                "Verify this is expected behavior; add timeout if waiting too long",
                2,
            ),
            // WaitingForEvent is often normal behavior (event loops, servers)
            // so we don't recommend aggressive intervention
        ],

        BlockedCategory::ResourceWait => vec![
            RemediationAction::new(
                RemediationActionType::ReduceConcurrency,
                "Reduce resource usage to release contended resources",
                1,
            ),
            RemediationAction::new(
                RemediationActionType::AddTimeout,
                "Add timeout for resource acquisition",
                2,
            ),
            RemediationAction::new(
                RemediationActionType::KillProcess,
                "Terminate process if resource is permanently unavailable",
                3,
            ),
        ],

        BlockedCategory::Unknown => vec![
            RemediationAction::new(
                RemediationActionType::ProfileCpu,
                "Profile process to understand what it's doing",
                1,
            ),
            RemediationAction::new(
                RemediationActionType::ThreadDump,
                "Generate thread dump for analysis",
                1,
            ),
            RemediationAction::new(
                RemediationActionType::AddTimeout,
                "Add timeout as a safety measure",
                2,
            ),
            RemediationAction::new(
                RemediationActionType::KillProcess,
                "Terminate process if diagnosis is inconclusive",
                4,
            ),
        ],
    };

    // Sort by priority (lower number = higher priority)
    actions.sort_by_key(|a| a.priority);
    actions
}

/// Returns remediation actions filtered by action type.
///
/// This is useful when you want to find actions of a specific type
/// across multiple categories.
///
/// # Arguments
///
/// * `category` - The blocked category.
/// * `action_type` - The action type to filter for.
///
/// # Returns
///
/// Actions matching the specified type, sorted by priority.
pub fn get_remediation_actions_by_type(
    category: BlockedCategory,
    action_type: RemediationActionType,
) -> Vec<RemediationAction> {
    get_remediation_actions(category)
        .into_iter()
        .filter(|a| a.action_type == action_type)
        .collect()
}

/// Returns the highest-priority remediation action for a category.
///
/// # Arguments
///
/// * `category` - The blocked category.
///
/// # Returns
///
/// The highest-priority action, or `None` if no actions are defined.
pub fn get_primary_action(category: BlockedCategory) -> Option<RemediationAction> {
    get_remediation_actions(category).into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_remediation_interactive() {
        let actions = get_remediation_actions(BlockedCategory::Interactive);

        assert!(
            !actions.is_empty(),
            "Interactive should have remediation actions"
        );

        // Check for expected action types
        let action_types: Vec<_> = actions.iter().map(|a| a.action_type).collect();
        assert!(
            action_types.contains(&RemediationActionType::AddFlag),
            "Should suggest adding --yes flag"
        );
        assert!(
            action_types.contains(&RemediationActionType::SetEnvironment),
            "Should suggest setting CI=true"
        );
        assert!(
            action_types.contains(&RemediationActionType::RedirectInput),
            "Should suggest redirecting input"
        );

        // Verify priority ordering
        for i in 1..actions.len() {
            assert!(
                actions[i].priority >= actions[i - 1].priority,
                "Actions should be sorted by priority"
            );
        }

        // Highest priority should be AddFlag
        assert_eq!(actions[0].action_type, RemediationActionType::AddFlag);
    }

    #[test]
    fn test_remediation_network() {
        let actions = get_remediation_actions(BlockedCategory::Network);

        assert!(
            !actions.is_empty(),
            "Network should have remediation actions"
        );

        // Check for expected action types
        let action_types: Vec<_> = actions.iter().map(|a| a.action_type).collect();
        assert!(
            action_types.contains(&RemediationActionType::AddTimeout),
            "Should suggest adding timeout"
        );
        assert!(
            action_types.contains(&RemediationActionType::CheckConnectivity),
            "Should suggest checking connectivity"
        );
        assert!(
            action_types.contains(&RemediationActionType::RetryWithBackoff),
            "Should suggest retry with backoff"
        );

        // Highest priority should be AddTimeout
        assert_eq!(actions[0].action_type, RemediationActionType::AddTimeout);
    }

    #[test]
    fn test_remediation_busyloop() {
        let actions = get_remediation_actions(BlockedCategory::BusyLoop);

        assert!(
            !actions.is_empty(),
            "BusyLoop should have remediation actions"
        );

        // Check for profiling suggestion
        let action_types: Vec<_> = actions.iter().map(|a| a.action_type).collect();
        assert!(
            action_types.contains(&RemediationActionType::ProfileCpu),
            "Should suggest CPU profiling"
        );
        assert!(
            action_types.contains(&RemediationActionType::ReduceConcurrency),
            "Should suggest reducing concurrency"
        );
    }

    #[test]
    fn test_remediation_deadlock() {
        let actions = get_remediation_actions(BlockedCategory::DeadlockOrContention);

        assert!(
            !actions.is_empty(),
            "Deadlock should have remediation actions"
        );

        // Check for thread dump suggestion
        let action_types: Vec<_> = actions.iter().map(|a| a.action_type).collect();
        assert!(
            action_types.contains(&RemediationActionType::ThreadDump),
            "Should suggest thread dump"
        );
        assert!(
            action_types.contains(&RemediationActionType::ReduceConcurrency),
            "Should suggest reducing concurrency"
        );
    }

    #[test]
    fn test_remediation_all_categories_have_actions() {
        let categories = [
            BlockedCategory::Interactive,
            BlockedCategory::DeadlockOrContention,
            BlockedCategory::Network,
            BlockedCategory::WaitingForEvent,
            BlockedCategory::FileIO,
            BlockedCategory::ResourceWait,
            BlockedCategory::BusyLoop,
            BlockedCategory::Unknown,
        ];

        for category in &categories {
            let actions = get_remediation_actions(*category);
            assert!(
                !actions.is_empty(),
                "{:?} should have at least one remediation action",
                category
            );
        }
    }

    #[test]
    fn test_remediation_action_builder() {
        let action = RemediationAction::new(RemediationActionType::AddFlag, "Test description", 1)
            .with_example("test example");

        assert_eq!(action.action_type, RemediationActionType::AddFlag);
        assert_eq!(action.description, "Test description");
        assert_eq!(action.example, Some("test example".to_string()));
        assert_eq!(action.priority, 1);
    }

    #[test]
    fn test_remediation_priority_clamping() {
        let low = RemediationAction::new(RemediationActionType::AddFlag, "test", 0);
        assert_eq!(low.priority, 1, "Priority should be clamped to minimum 1");

        let high = RemediationAction::new(RemediationActionType::AddFlag, "test", 10);
        assert_eq!(high.priority, 5, "Priority should be clamped to maximum 5");
    }

    #[test]
    fn test_get_actions_by_type() {
        let actions = get_remediation_actions_by_type(
            BlockedCategory::Interactive,
            RemediationActionType::AddFlag,
        );

        assert!(!actions.is_empty());
        for action in &actions {
            assert_eq!(action.action_type, RemediationActionType::AddFlag);
        }
    }

    #[test]
    fn test_get_primary_action() {
        let primary = get_primary_action(BlockedCategory::Interactive);
        assert!(primary.is_some());

        let primary = primary.map(|a| a.priority).unwrap_or(255);
        assert_eq!(primary, 1, "Primary action should have priority 1");
    }

    #[test]
    fn test_remediation_action_serialization() {
        let action =
            RemediationAction::new(RemediationActionType::AddTimeout, "Add timeout flag", 1)
                .with_example("timeout 30s command");

        let json = serde_json::to_string(&action);
        assert!(json.is_ok(), "Failed to serialize action: {:?}", json.err());

        let json_str = match json {
            Ok(s) => s,
            Err(e) => panic!("Serialization failed: {}", e),
        };

        let restored: Result<RemediationAction, _> = serde_json::from_str(&json_str);
        assert!(
            restored.is_ok(),
            "Failed to deserialize action: {:?}",
            restored.err()
        );

        let restored = match restored {
            Ok(a) => a,
            Err(e) => panic!("Deserialization failed: {}", e),
        };
        assert_eq!(restored.action_type, action.action_type);
        assert_eq!(restored.description, action.description);
        assert_eq!(restored.example, action.example);
        assert_eq!(restored.priority, action.priority);
    }

    #[test]
    fn test_action_type_display() {
        assert_eq!(format!("{}", RemediationActionType::AddFlag), "AddFlag");
        assert_eq!(
            format!("{}", RemediationActionType::KillProcess),
            "KillProcess"
        );
        assert_eq!(
            format!("{}", RemediationActionType::ProfileCpu),
            "ProfileCpu"
        );
    }
}

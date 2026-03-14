// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Non-interactive environment detection and configuration.
//!
//! This module provides utilities for detecting when Agent Harbor is running
//! in a non-interactive environment (CI/CD, scripted execution, etc.) and
//! for automatically adjusting command behavior to prevent hangs on prompts.
//!
//! # Overview
//!
//! Many commands prompt for user input in interactive scenarios but support
//! flags to skip those prompts in CI/CD environments. This module:
//!
//! 1. Detects if we're running in a non-interactive environment
//! 2. Provides auto-flag suggestions for common commands
//! 3. Helps prevent agent hangs on unexpected prompts
//!
//! # Environment Detection
//!
//! The module checks for common CI/CD environment variables:
//!
//! - `CI` - Generic CI indicator
//! - `CONTINUOUS_INTEGRATION` - Alternative CI indicator
//! - `GITHUB_ACTIONS` - GitHub Actions
//! - `GITLAB_CI` - GitLab CI
//! - `JENKINS_URL` - Jenkins
//! - `BUILDKITE` - Buildkite
//! - `CIRCLECI` - CircleCI
//! - `TRAVIS` - Travis CI
//! - `TEAMCITY_VERSION` - TeamCity
//! - `AGENT_HARBOR_NON_INTERACTIVE` - Explicit Agent Harbor flag
//!
//! It also checks if stdin is a TTY using the `atty` crate (or `std::io::IsTerminal`).
//!
//! # Auto Flags
//!
//! For commands known to prompt for input, this module suggests flags that
//! suppress those prompts:
//!
//! | Command | Auto Flags | Purpose |
//! |---------|------------|---------|
//! | `npm` | `--yes` | Accept all prompts |
//! | `yarn` | `--non-interactive` | Disable interactive prompts |
//! | `apt`, `apt-get` | `-y`, `--assume-yes` | Assume yes to prompts |
//! | `pip` | `--no-input` | Disable prompts |
//! | `docker` | `--non-interactive` | Disable interactive features |
//! | `git` | (see function) | Various non-interactive flags |
//!
//! # Usage
//!
//! ```
//! use ah_recorder::non_interactive::{is_non_interactive, get_auto_flags};
//!
//! if is_non_interactive() {
//!     println!("Running in CI/CD environment");
//!
//!     // Get flags to add for npm commands
//!     let flags = get_auto_flags("npm");
//!     for flag in flags {
//!         println!("  Add flag: {}", flag);
//!     }
//! }
//! ```

use std::io::IsTerminal;

/// CI/CD environment variable names to check.
const CI_ENV_VARS: &[&str] = &[
    "CI",
    "CONTINUOUS_INTEGRATION",
    "GITHUB_ACTIONS",
    "GITLAB_CI",
    "JENKINS_URL",
    "BUILDKITE",
    "CIRCLECI",
    "TRAVIS",
    "TEAMCITY_VERSION",
    "BITBUCKET_PIPELINES",
    "AZURE_PIPELINES",
    "AWS_CODEBUILD_ID",
    "CODESHIP",
    "DRONE",
    "SEMAPHORE",
    "APPVEYOR",
    "TF_BUILD",                     // Azure DevOps
    "AGENT_HARBOR_NON_INTERACTIVE", // Explicit flag for Agent Harbor
];

/// Detects if running in a non-interactive environment.
///
/// This function checks multiple indicators:
///
/// 1. Common CI/CD environment variables
/// 2. Whether stdin is a TTY
///
/// # Returns
///
/// Returns `true` if running in a non-interactive environment.
///
/// # Examples
///
/// ```
/// use ah_recorder::non_interactive::is_non_interactive;
///
/// if is_non_interactive() {
///     println!("Running in CI/CD - using non-interactive mode");
/// }
/// ```
#[must_use]
pub fn is_non_interactive() -> bool {
    // Check CI environment variables
    for var in CI_ENV_VARS {
        if std::env::var(var).is_ok() {
            return true;
        }
    }

    // Check if stdin is a TTY
    // If stdin is NOT a TTY, we're likely non-interactive
    !std::io::stdin().is_terminal()
}

/// Returns the reason why the environment was detected as non-interactive.
///
/// This is useful for logging and debugging.
///
/// # Returns
///
/// Returns `Some(reason)` if non-interactive, `None` otherwise.
///
/// # Examples
///
/// ```
/// use ah_recorder::non_interactive::non_interactive_reason;
///
/// if let Some(reason) = non_interactive_reason() {
///     println!("Non-interactive mode: {}", reason);
/// }
/// ```
#[must_use]
pub fn non_interactive_reason() -> Option<String> {
    // Check CI environment variables
    for var in CI_ENV_VARS {
        if std::env::var(var).is_ok() {
            return Some(format!("${var} is set"));
        }
    }

    // Check TTY
    if !std::io::stdin().is_terminal() {
        return Some("stdin is not a TTY".to_string());
    }

    None
}

/// Returns flags that should be auto-added for a command in non-interactive mode.
///
/// This helps prevent commands from hanging on prompts by suggesting
/// flags that suppress interactive behavior.
///
/// # Arguments
///
/// * `command` - The base command name (e.g., "npm", "apt", "pip").
///
/// # Returns
///
/// A vector of flag strings to add to the command.
///
/// # Examples
///
/// ```
/// use ah_recorder::non_interactive::get_auto_flags;
///
/// let flags = get_auto_flags("npm");
/// assert!(flags.contains(&"--yes"));
///
/// let flags = get_auto_flags("apt-get");
/// assert!(flags.contains(&"-y"));
///
/// let flags = get_auto_flags("unknown_command");
/// assert!(flags.is_empty());
/// ```
#[must_use]
pub fn get_auto_flags(command: &str) -> Vec<&'static str> {
    // Normalize command name (strip path, get base name)
    let base_command = command.rsplit('/').next().unwrap_or(command);
    let base_command = base_command.rsplit('\\').next().unwrap_or(base_command);

    // Strip common Windows executable extensions
    let base_command = base_command
        .strip_suffix(".exe")
        .or_else(|| base_command.strip_suffix(".cmd"))
        .or_else(|| base_command.strip_suffix(".bat"))
        .or_else(|| base_command.strip_suffix(".com"))
        .unwrap_or(base_command);

    match base_command {
        // Node.js package managers
        "npm" => vec!["--yes"],
        "npx" => vec!["--yes"],
        "yarn" => vec!["--non-interactive"],
        "pnpm" => vec!["--reporter", "silent"],

        // System package managers
        "apt" | "apt-get" => vec!["-y", "--assume-yes"],
        "aptitude" => vec!["-y"],
        "yum" => vec!["-y"],
        "dnf" => vec!["-y"],
        "pacman" => vec!["--noconfirm"],
        "zypper" => vec!["--non-interactive"],
        "brew" => vec![], // Homebrew doesn't need special flags

        // Python
        "pip" | "pip3" => vec!["--no-input"],
        "pipenv" => vec!["--three", "--skip-lock"], // Often hangs waiting for input
        "poetry" => vec!["--no-interaction"],

        // Ruby
        "gem" => vec!["--no-document", "--no-post-install-message"],
        "bundle" | "bundler" => vec!["--no-prune"],

        // Rust
        "cargo" => vec![], // Cargo generally doesn't prompt

        // Docker
        // Note: docker compose subcommand needs special handling - see get_command_auto_flags
        "docker" => vec![],                    // Subcommand dependent
        "docker-compose" => vec!["--no-ansi"], // Older docker-compose

        // Git - many subcommands have different flags
        "git" => vec![], // Handled by get_git_auto_flags

        // SSH/SCP
        "ssh" => vec![
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=accept-new",
        ],
        "scp" => vec![
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=accept-new",
        ],
        "rsync" => vec![], // Generally non-interactive

        // Build tools
        "make" => vec![],
        "cmake" => vec![],
        "ninja" => vec![],

        // Testing
        "pytest" => vec![], // Generally non-interactive
        "jest" => vec!["--ci"],
        "mocha" => vec![],

        // Terraform/Infrastructure
        "terraform" => vec!["-input=false"],
        "tofu" => vec!["-input=false"], // OpenTofu

        // Cloud CLI tools
        "aws" => vec!["--no-cli-pager"],
        "gcloud" => vec!["--quiet"],
        "az" => vec!["--yes"],    // Azure CLI
        "kubectl" => vec![],      // Generally non-interactive
        "helm" => vec!["--wait"], // For helm install

        // Other
        _ => vec![],
    }
}

/// Returns git-specific auto flags based on the subcommand.
///
/// Git has many subcommands with different interactive behaviors.
///
/// # Arguments
///
/// * `subcommand` - The git subcommand (e.g., "clone", "pull", "push").
///
/// # Returns
///
/// A vector of flag strings to add to the git command.
///
/// # Examples
///
/// ```
/// use ah_recorder::non_interactive::get_git_auto_flags;
///
/// let flags = get_git_auto_flags("clone");
/// // May include --progress for better output in CI
///
/// let flags = get_git_auto_flags("push");
/// // May include flags to handle authentication
/// ```
#[must_use]
pub fn get_git_auto_flags(subcommand: &str) -> Vec<&'static str> {
    match subcommand {
        "clone" => vec!["--progress"], // Show progress in CI
        "fetch" => vec!["--progress"],
        "pull" => vec!["--progress"],
        "push" => vec!["--progress"],
        "commit" => vec!["--no-edit"], // For amends, don't open editor
        "merge" => vec!["--no-edit"],  // Don't open merge message editor
        "rebase" => vec![],            // Complex, don't auto-add flags
        "reset" => vec![],             // Dangerous, don't auto-add flags
        "clean" => vec!["-f"],         // Force is usually wanted in CI, but be careful
        "stash" => vec![],
        "tag" => vec![],
        "branch" => vec![],
        "checkout" => vec![],
        "switch" => vec![],
        "restore" => vec![],
        "add" => vec![],
        "rm" => vec![],
        "mv" => vec![],
        "diff" => vec!["--no-pager"],
        "log" => vec!["--no-pager"],
        "show" => vec!["--no-pager"],
        "status" => vec![],
        "init" => vec![],
        _ => vec![],
    }
}

/// Returns flags for a full command with arguments.
///
/// This is more intelligent than [`get_auto_flags`] as it can look at
/// the subcommand for tools like git.
///
/// # Arguments
///
/// * `command` - The full command (e.g., "git clone https://...")
///
/// # Returns
///
/// A vector of flag strings to add.
///
/// # Examples
///
/// ```
/// use ah_recorder::non_interactive::get_command_auto_flags;
///
/// let flags = get_command_auto_flags("git clone https://example.com/repo");
/// // Returns git clone-specific flags
///
/// let flags = get_command_auto_flags("npm install");
/// // Returns npm flags
/// ```
#[must_use]
pub fn get_command_auto_flags(command: &str) -> Vec<&'static str> {
    let parts: Vec<&str> = command.split_whitespace().collect();
    if parts.is_empty() {
        return vec![];
    }

    let base = parts[0];

    // Normalize to base command name
    let base_command = base.rsplit('/').next().unwrap_or(base);
    let base_command = base_command.rsplit('\\').next().unwrap_or(base_command);

    // Special handling for git
    if base_command == "git" && parts.len() > 1 {
        return get_git_auto_flags(parts[1]);
    }

    get_auto_flags(base_command)
}

/// Information about the non-interactive environment.
#[derive(Debug, Clone)]
pub struct NonInteractiveInfo {
    /// Whether the environment is non-interactive.
    pub is_non_interactive: bool,

    /// The reason why (if non-interactive).
    pub reason: Option<String>,

    /// Detected CI/CD platform name, if identifiable.
    pub platform: Option<String>,
}

impl NonInteractiveInfo {
    /// Detects and returns information about the non-interactive environment.
    #[must_use]
    pub fn detect() -> Self {
        let platform = detect_ci_platform();
        let reason = non_interactive_reason();
        let is_non_interactive = reason.is_some();

        Self {
            is_non_interactive,
            reason,
            platform,
        }
    }
}

/// Attempts to identify the specific CI/CD platform.
fn detect_ci_platform() -> Option<String> {
    if std::env::var("GITHUB_ACTIONS").is_ok() {
        return Some("GitHub Actions".to_string());
    }
    if std::env::var("GITLAB_CI").is_ok() {
        return Some("GitLab CI".to_string());
    }
    if std::env::var("JENKINS_URL").is_ok() {
        return Some("Jenkins".to_string());
    }
    if std::env::var("BUILDKITE").is_ok() {
        return Some("Buildkite".to_string());
    }
    if std::env::var("CIRCLECI").is_ok() {
        return Some("CircleCI".to_string());
    }
    if std::env::var("TRAVIS").is_ok() {
        return Some("Travis CI".to_string());
    }
    if std::env::var("TEAMCITY_VERSION").is_ok() {
        return Some("TeamCity".to_string());
    }
    if std::env::var("BITBUCKET_PIPELINES").is_ok() {
        return Some("Bitbucket Pipelines".to_string());
    }
    if std::env::var("AZURE_PIPELINES").is_ok() || std::env::var("TF_BUILD").is_ok() {
        return Some("Azure Pipelines".to_string());
    }
    if std::env::var("AWS_CODEBUILD_ID").is_ok() {
        return Some("AWS CodeBuild".to_string());
    }
    if std::env::var("DRONE").is_ok() {
        return Some("Drone".to_string());
    }
    if std::env::var("SEMAPHORE").is_ok() {
        return Some("Semaphore".to_string());
    }
    if std::env::var("APPVEYOR").is_ok() {
        return Some("AppVeyor".to_string());
    }
    if std::env::var("CODESHIP").is_ok() {
        return Some("Codeship".to_string());
    }

    // Generic CI detection
    if std::env::var("CI").is_ok() || std::env::var("CONTINUOUS_INTEGRATION").is_ok() {
        return Some("Unknown CI".to_string());
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_get_auto_flags_npm() {
        let flags = get_auto_flags("npm");
        assert!(flags.contains(&"--yes"));
    }

    #[test]
    fn test_get_auto_flags_npm_with_path() {
        let flags = get_auto_flags("/usr/local/bin/npm");
        assert!(flags.contains(&"--yes"));
    }

    #[test]
    fn test_get_auto_flags_yarn() {
        let flags = get_auto_flags("yarn");
        assert!(flags.contains(&"--non-interactive"));
    }

    #[test]
    fn test_get_auto_flags_apt() {
        let flags = get_auto_flags("apt");
        assert!(flags.contains(&"-y"));
        assert!(flags.contains(&"--assume-yes"));
    }

    #[test]
    fn test_get_auto_flags_apt_get() {
        let flags = get_auto_flags("apt-get");
        assert!(flags.contains(&"-y"));
    }

    #[test]
    fn test_get_auto_flags_pip() {
        let flags = get_auto_flags("pip");
        assert!(flags.contains(&"--no-input"));

        let flags = get_auto_flags("pip3");
        assert!(flags.contains(&"--no-input"));
    }

    #[test]
    fn test_get_auto_flags_terraform() {
        let flags = get_auto_flags("terraform");
        assert!(flags.contains(&"-input=false"));
    }

    #[test]
    fn test_get_auto_flags_unknown() {
        let flags = get_auto_flags("unknown_command_xyz");
        assert!(flags.is_empty());
    }

    #[test]
    fn test_get_git_auto_flags() {
        let flags = get_git_auto_flags("clone");
        assert!(flags.contains(&"--progress"));

        let flags = get_git_auto_flags("commit");
        assert!(flags.contains(&"--no-edit"));

        let flags = get_git_auto_flags("log");
        assert!(flags.contains(&"--no-pager"));
    }

    #[test]
    fn test_get_command_auto_flags_git() {
        let flags = get_command_auto_flags("git clone https://github.com/user/repo");
        assert!(flags.contains(&"--progress"));
    }

    #[test]
    fn test_get_command_auto_flags_npm() {
        let flags = get_command_auto_flags("npm install lodash");
        assert!(flags.contains(&"--yes"));
    }

    #[test]
    fn test_non_interactive_info() {
        let info = NonInteractiveInfo::detect();
        // Just verify it doesn't panic and returns valid data
        assert!(info.is_non_interactive || info.reason.is_none());
    }

    #[test]
    fn test_ci_env_vars_complete() {
        // Verify all expected CI systems are checked
        assert!(CI_ENV_VARS.contains(&"CI"));
        assert!(CI_ENV_VARS.contains(&"GITHUB_ACTIONS"));
        assert!(CI_ENV_VARS.contains(&"GITLAB_CI"));
        assert!(CI_ENV_VARS.contains(&"JENKINS_URL"));
    }

    #[test]
    fn test_detect_ci_platform_none() {
        // In a test environment without CI vars set, should return None
        // (unless tests are running in CI, which they might be)
        let _platform = detect_ci_platform();
        // Just verify it doesn't panic
    }

    #[test]
    fn test_path_normalization() {
        // Unix-style paths
        let flags = get_auto_flags("/usr/bin/npm");
        assert!(flags.contains(&"--yes"));

        // Windows-style paths - note: on Unix, the backslash stripping
        // may not work as expected since backslash is a valid filename char
        #[cfg(windows)]
        {
            let flags = get_auto_flags("C:\\Program Files\\nodejs\\npm.cmd");
            assert!(flags.contains(&"--yes"));
        }
    }

    #[test]
    fn test_ssh_flags() {
        let flags = get_auto_flags("ssh");
        assert!(flags.contains(&"-o"));
        assert!(flags.contains(&"BatchMode=yes"));
    }

    #[test]
    fn test_cloud_cli_flags() {
        let flags = get_auto_flags("aws");
        assert!(flags.contains(&"--no-cli-pager"));

        let flags = get_auto_flags("gcloud");
        assert!(flags.contains(&"--quiet"));

        let flags = get_auto_flags("az");
        assert!(flags.contains(&"--yes"));
    }

    #[test]
    fn test_jest_ci_flag() {
        let flags = get_auto_flags("jest");
        assert!(flags.contains(&"--ci"));
    }

    #[test]
    fn test_poetry_flags() {
        let flags = get_auto_flags("poetry");
        assert!(flags.contains(&"--no-interaction"));
    }
}

// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Repository catalog and discovery configuration types.
//!
//! This module defines configuration structures for the multi-repository support
//! feature, including local discovery, remote provider integration, and registry
//! management settings.

use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Top-level repository catalog configuration.
///
/// Controls how Agent Harbor discovers, catalogs, and manages multiple repositories.
///
/// # Example
///
/// ```toml
/// [repositories]
/// cache-ttl-seconds = 300
/// max-cached-repos = 10000
///
/// [repositories.local]
/// enabled = true
/// scan-paths = ["~/code", "~/projects"]
/// max-depth = 3
/// exclude-patterns = ["node_modules", "target", ".git"]
///
/// [repositories.github]
/// enabled = false
/// token = "ghp_..."
///
/// [repositories.gitlab]
/// enabled = false
/// url = "https://gitlab.com"
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", default)]
pub struct RepositoriesConfig {
    /// Time-to-live for cached repository metadata (in seconds).
    ///
    /// Default: 300 seconds (5 minutes)
    #[serde(default = "default_cache_ttl_seconds")]
    pub cache_ttl_seconds: u64,

    /// Maximum number of repositories to cache in memory.
    ///
    /// When this limit is reached, the least recently used entries are evicted.
    /// Default: 10,000
    #[serde(default = "default_max_cached_repos")]
    pub max_cached_repos: usize,

    /// Maximum number of VcsRepo instances to cache.
    ///
    /// VcsRepo instances are used for git/hg/bzr/fossil operations and can be
    /// memory-intensive. Default: 100
    #[serde(default = "default_max_cached_vcs_repos")]
    pub max_cached_vcs_repos: usize,

    /// Local filesystem provider configuration.
    #[serde(default)]
    pub local: LocalProviderConfig,

    /// GitHub provider configuration.
    #[serde(default)]
    pub github: GitHubProviderConfig,

    /// GitLab provider configuration.
    #[serde(default)]
    pub gitlab: GitLabProviderConfig,
}

impl Default for RepositoriesConfig {
    fn default() -> Self {
        Self {
            cache_ttl_seconds: default_cache_ttl_seconds(),
            max_cached_repos: default_max_cached_repos(),
            max_cached_vcs_repos: default_max_cached_vcs_repos(),
            local: LocalProviderConfig::default(),
            github: GitHubProviderConfig::default(),
            gitlab: GitLabProviderConfig::default(),
        }
    }
}

impl RepositoriesConfig {
    /// Get cache TTL as a Duration.
    pub fn cache_ttl(&self) -> Duration {
        Duration::from_secs(self.cache_ttl_seconds)
    }

    /// Validate the configuration.
    pub fn validate(&self) -> Result<(), String> {
        if self.cache_ttl_seconds == 0 {
            return Err("cache_ttl_seconds must be greater than 0".to_string());
        }

        if self.max_cached_repos == 0 {
            return Err("max_cached_repos must be greater than 0".to_string());
        }

        if self.max_cached_vcs_repos == 0 {
            return Err("max_cached_vcs_repos must be greater than 0".to_string());
        }

        self.local.validate()?;
        self.github.validate()?;
        self.gitlab.validate()?;

        Ok(())
    }
}

/// Local filesystem repository discovery configuration.
///
/// Configures scanning of local directories for version control repositories.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", default)]
pub struct LocalProviderConfig {
    /// Whether local repository discovery is enabled.
    ///
    /// Default: true
    #[serde(default = "default_true")]
    pub enabled: bool,

    /// Paths to scan for repositories.
    ///
    /// Supports tilde expansion (~/) and environment variables.
    /// Default: current directory
    #[serde(default)]
    pub scan_paths: Vec<String>,

    /// Maximum directory depth for recursive scanning.
    ///
    /// Set to 0 for unlimited depth (not recommended for large filesystems).
    /// Default: 3
    #[serde(default = "default_max_depth")]
    pub max_depth: usize,

    /// Patterns to exclude from scanning (glob patterns).
    ///
    /// Common patterns like `node_modules`, `target`, `.git` are useful to skip
    /// large directories that won't contain repository roots.
    ///
    /// Default: ["node_modules", "target", "build", "dist", ".git", ".hg", ".bzr"]
    #[serde(default = "default_exclude_patterns")]
    pub exclude_patterns: Vec<String>,

    /// Whether to follow symbolic links during scanning.
    ///
    /// Disable this to avoid infinite loops with circular symlinks.
    /// Default: false
    #[serde(default)]
    pub follow_symlinks: bool,

    /// Whether to scan for repositories on startup.
    ///
    /// If disabled, repositories must be added manually or discovered via
    /// explicit scan commands.
    /// Default: true
    #[serde(default = "default_true")]
    pub scan_on_startup: bool,

    /// Interval between automatic background scans (in seconds).
    ///
    /// Set to 0 to disable automatic rescanning.
    /// Default: 3600 (1 hour)
    #[serde(default = "default_scan_interval_seconds")]
    pub scan_interval_seconds: u64,
}

impl Default for LocalProviderConfig {
    fn default() -> Self {
        Self {
            enabled: default_true(),
            scan_paths: Vec::new(),
            max_depth: default_max_depth(),
            exclude_patterns: default_exclude_patterns(),
            follow_symlinks: false,
            scan_on_startup: default_true(),
            scan_interval_seconds: default_scan_interval_seconds(),
        }
    }
}

impl LocalProviderConfig {
    /// Get scan interval as a Duration.
    pub fn scan_interval(&self) -> Option<Duration> {
        if self.scan_interval_seconds == 0 {
            None
        } else {
            Some(Duration::from_secs(self.scan_interval_seconds))
        }
    }

    /// Validate the configuration.
    pub fn validate(&self) -> Result<(), String> {
        for pattern in &self.exclude_patterns {
            if pattern.is_empty() {
                return Err("exclude_patterns cannot contain empty strings".to_string());
            }
        }

        Ok(())
    }
}

/// GitHub provider configuration.
///
/// Enables discovery of repositories from GitHub (user repos, org repos, starred).
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", default)]
pub struct GitHubProviderConfig {
    /// Whether GitHub provider is enabled.
    ///
    /// Default: false (requires authentication)
    #[serde(default)]
    pub enabled: bool,

    /// Personal access token for GitHub API.
    ///
    /// Required if enabled. Can use gh CLI credentials if not specified.
    /// Token needs `repo` scope for private repositories.
    pub token: Option<String>,

    /// Whether to include user's own repositories.
    ///
    /// Default: true
    #[serde(default = "default_true")]
    pub include_user_repos: bool,

    /// Whether to include organization repositories.
    ///
    /// Default: true
    #[serde(default = "default_true")]
    pub include_org_repos: bool,

    /// Whether to include starred repositories.
    ///
    /// Default: false (can be large)
    #[serde(default)]
    pub include_starred: bool,

    /// Specific organizations to include (empty = all accessible orgs).
    #[serde(default)]
    pub organizations: Vec<String>,

    /// Visibility filter: "all", "public", "private".
    ///
    /// Default: "all"
    #[serde(default = "default_visibility")]
    pub visibility: String,

    /// API request timeout in seconds.
    ///
    /// Default: 30
    #[serde(default = "default_api_timeout_seconds")]
    pub timeout_seconds: u64,
}

impl Default for GitHubProviderConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            token: None,
            include_user_repos: default_true(),
            include_org_repos: default_true(),
            include_starred: false,
            organizations: Vec::new(),
            visibility: default_visibility(),
            timeout_seconds: default_api_timeout_seconds(),
        }
    }
}

impl GitHubProviderConfig {
    /// Get API timeout as a Duration.
    pub fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout_seconds)
    }

    /// Validate the configuration.
    pub fn validate(&self) -> Result<(), String> {
        if self.enabled && self.token.is_none() {
            return Err("GitHub provider requires a token when enabled".to_string());
        }

        if !["all", "public", "private"].contains(&self.visibility.as_str()) {
            return Err(format!(
                "Invalid visibility '{}'. Must be 'all', 'public', or 'private'",
                self.visibility
            ));
        }

        if self.timeout_seconds == 0 {
            return Err("timeout_seconds must be greater than 0".to_string());
        }

        Ok(())
    }
}

/// GitLab provider configuration.
///
/// Enables discovery of repositories from GitLab (self-hosted or GitLab.com).
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", default)]
pub struct GitLabProviderConfig {
    /// Whether GitLab provider is enabled.
    ///
    /// Default: false (requires authentication)
    #[serde(default)]
    pub enabled: bool,

    /// GitLab instance URL.
    ///
    /// Default: "https://gitlab.com" (GitLab.com)
    /// For self-hosted: "https://gitlab.example.com"
    #[serde(default = "default_gitlab_url")]
    pub url: String,

    /// Personal access token for GitLab API.
    ///
    /// Required if enabled. Token needs `read_api` scope.
    pub token: Option<String>,

    /// Whether to include user's own projects.
    ///
    /// Default: true
    #[serde(default = "default_true")]
    pub include_user_projects: bool,

    /// Whether to include group projects.
    ///
    /// Default: true
    #[serde(default = "default_true")]
    pub include_group_projects: bool,

    /// Whether to include starred projects.
    ///
    /// Default: false
    #[serde(default)]
    pub include_starred: bool,

    /// Specific groups to include (empty = all accessible groups).
    #[serde(default)]
    pub groups: Vec<String>,

    /// Visibility filter: "all", "public", "private", "internal".
    ///
    /// Default: "all"
    #[serde(default = "default_visibility")]
    pub visibility: String,

    /// API request timeout in seconds.
    ///
    /// Default: 30
    #[serde(default = "default_api_timeout_seconds")]
    pub timeout_seconds: u64,
}

impl Default for GitLabProviderConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            url: default_gitlab_url(),
            token: None,
            include_user_projects: default_true(),
            include_group_projects: default_true(),
            include_starred: false,
            groups: Vec::new(),
            visibility: default_visibility(),
            timeout_seconds: default_api_timeout_seconds(),
        }
    }
}

impl GitLabProviderConfig {
    /// Get API timeout as a Duration.
    pub fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout_seconds)
    }

    /// Validate the configuration.
    pub fn validate(&self) -> Result<(), String> {
        if self.enabled && self.token.is_none() {
            return Err("GitLab provider requires a token when enabled".to_string());
        }

        if !["all", "public", "private", "internal"].contains(&self.visibility.as_str()) {
            return Err(format!(
                "Invalid visibility '{}'. Must be 'all', 'public', 'private', or 'internal'",
                self.visibility
            ));
        }

        if self.url.is_empty() {
            return Err("GitLab URL cannot be empty".to_string());
        }

        if !self.url.starts_with("http://") && !self.url.starts_with("https://") {
            return Err(format!(
                "GitLab URL must start with http:// or https://: {}",
                self.url
            ));
        }

        if self.timeout_seconds == 0 {
            return Err("timeout_seconds must be greater than 0".to_string());
        }

        Ok(())
    }
}

// Default value functions

fn default_cache_ttl_seconds() -> u64 {
    300 // 5 minutes
}

fn default_max_cached_repos() -> usize {
    10_000
}

fn default_max_cached_vcs_repos() -> usize {
    100
}

fn default_true() -> bool {
    true
}

fn default_max_depth() -> usize {
    3
}

fn default_exclude_patterns() -> Vec<String> {
    vec![
        "node_modules".to_string(),
        "target".to_string(),
        "build".to_string(),
        "dist".to_string(),
        ".git".to_string(),
        ".hg".to_string(),
        ".bzr".to_string(),
    ]
}

fn default_scan_interval_seconds() -> u64 {
    3600 // 1 hour
}

fn default_visibility() -> String {
    "all".to_string()
}

fn default_api_timeout_seconds() -> u64 {
    30
}

fn default_gitlab_url() -> String {
    "https://gitlab.com".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_repositories_config() {
        let config = RepositoriesConfig::default();

        assert_eq!(config.cache_ttl_seconds, 300);
        assert_eq!(config.max_cached_repos, 10_000);
        assert_eq!(config.max_cached_vcs_repos, 100);
        assert!(config.local.enabled);
        assert!(!config.github.enabled);
        assert!(!config.gitlab.enabled);
    }

    #[test]
    fn test_cache_ttl_duration() {
        let config = RepositoriesConfig::default();
        assert_eq!(config.cache_ttl(), Duration::from_secs(300));
    }

    #[test]
    fn test_validate_success() {
        let config = RepositoriesConfig::default();
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_validate_zero_cache_ttl() {
        let _config = RepositoriesConfig {
            cache_ttl_seconds: 0,
            ..Default::default()
        };
        let config = RepositoriesConfig {
            cache_ttl_seconds: 0,
            ..Default::default()
        };

        assert!(config.validate().is_err());
        assert!(config.validate().unwrap_err().contains("cache_ttl_seconds"));
    }

    #[test]
    fn test_validate_zero_max_cached_repos() {
        let config = RepositoriesConfig {
            max_cached_repos: 0,
            ..Default::default()
        };

        assert!(config.validate().is_err());
        assert!(config.validate().unwrap_err().contains("max_cached_repos"));
    }

    #[test]
    fn test_local_provider_defaults() {
        let config = LocalProviderConfig::default();

        assert!(config.enabled);
        assert_eq!(config.max_depth, 3);
        assert!(!config.follow_symlinks);
        assert!(config.scan_on_startup);
        assert_eq!(config.scan_interval_seconds, 3600);
        assert!(!config.exclude_patterns.is_empty());
    }

    #[test]
    fn test_local_provider_scan_interval() {
        let config = LocalProviderConfig::default();
        assert_eq!(config.scan_interval(), Some(Duration::from_secs(3600)));

        let config_disabled = LocalProviderConfig {
            scan_interval_seconds: 0,
            ..Default::default()
        };
        assert_eq!(config_disabled.scan_interval(), None);
    }

    #[test]
    fn test_local_provider_validate_empty_exclude_pattern() {
        let mut config = LocalProviderConfig::default();
        config.exclude_patterns.push("".to_string());

        assert!(config.validate().is_err());
        assert!(config.validate().unwrap_err().contains("exclude_patterns"));
    }

    #[test]
    fn test_github_provider_defaults() {
        let config = GitHubProviderConfig::default();

        assert!(!config.enabled);
        assert!(config.token.is_none());
        assert!(config.include_user_repos);
        assert!(config.include_org_repos);
        assert!(!config.include_starred);
        assert_eq!(config.visibility, "all");
        assert_eq!(config.timeout_seconds, 30);
    }

    #[test]
    fn test_github_provider_validate_requires_token() {
        let mut config = GitHubProviderConfig {
            enabled: true,
            ..Default::default()
        };

        assert!(config.validate().is_err());
        assert!(config.validate().unwrap_err().contains("token"));

        config.token = Some("ghp_test".to_string());
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_github_provider_validate_visibility() {
        let mut config = GitHubProviderConfig {
            token: Some("ghp_test".to_string()),
            enabled: true,
            visibility: "invalid".to_string(),
            ..Default::default()
        };

        assert!(config.validate().is_err());
        assert!(config.validate().unwrap_err().contains("visibility"));

        config.visibility = "public".to_string();
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_gitlab_provider_defaults() {
        let config = GitLabProviderConfig::default();

        assert!(!config.enabled);
        assert_eq!(config.url, "https://gitlab.com");
        assert!(config.token.is_none());
        assert!(config.include_user_projects);
        assert!(config.include_group_projects);
        assert_eq!(config.visibility, "all");
        assert_eq!(config.timeout_seconds, 30);
    }

    #[test]
    fn test_gitlab_provider_validate_url() {
        let mut config = GitLabProviderConfig {
            enabled: true,
            token: Some("glpat-test".to_string()),
            url: "invalid-url".to_string(),
            ..Default::default()
        };

        assert!(config.validate().is_err());
        assert!(config.validate().unwrap_err().contains("http"));

        config.url = "https://gitlab.example.com".to_string();
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_gitlab_provider_validate_visibility() {
        let mut config = GitLabProviderConfig {
            enabled: true,
            token: Some("glpat-test".to_string()),
            visibility: "invalid".to_string(),
            ..Default::default()
        };

        assert!(config.validate().is_err());
        assert!(config.validate().unwrap_err().contains("visibility"));

        config.visibility = "internal".to_string();
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_serialization_deserialization() {
        let config = RepositoriesConfig::default();

        let json = serde_json::to_string(&config).expect("Failed to serialize");
        let deserialized: RepositoriesConfig =
            serde_json::from_str(&json).expect("Failed to deserialize");

        assert_eq!(config.cache_ttl_seconds, deserialized.cache_ttl_seconds);
        assert_eq!(config.max_cached_repos, deserialized.max_cached_repos);
    }

    #[test]
    fn test_toml_serialization() {
        let config = RepositoriesConfig::default();

        let toml = toml::to_string(&config).expect("Failed to serialize to TOML");
        let deserialized: RepositoriesConfig =
            toml::from_str(&toml).expect("Failed to deserialize from TOML");

        assert_eq!(config.cache_ttl_seconds, deserialized.cache_ttl_seconds);
    }
}

// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Target selector types for filtering which VMs to run tests on.
//!
//! This module provides the [`TestSelector`] type for specifying which VMs in a fleet
//! should be targeted for test execution. Selectors support filtering by:
//!
//! - **All**: Run on all VMs in the fleet
//! - **Host names**: Run on specific VMs by name
//! - **Tags**: Run on VMs matching specific tags (key=value format)
//!
//! # Selection Priority
//!
//! When multiple criteria are specified, the selection follows this priority:
//! 1. Explicit host names (if any specified)
//! 2. Tag filters (if no hosts but tags specified)
//! 3. All VMs (if `all` flag is set and no hosts/tags)
//!
//! # Example
//!
//! ```rust
//! use ah_fleet_orchestrator::selector::TestSelector;
//!
//! // Select all VMs
//! let all = TestSelector::all();
//!
//! // Select specific hosts
//! let hosts = TestSelector::hosts(vec!["linux-vm".to_string(), "macos-vm".to_string()]);
//!
//! // Select by tag
//! let by_tag = TestSelector::tag("os", "linux");
//! ```

use crate::config::VmConfig;
use serde::{Deserialize, Serialize};

/// Selector for filtering which VMs to run tests on.
///
/// This type provides flexible selection criteria for targeting specific VMs
/// in a fleet. It mirrors the functionality of [`ah_domain_types::TargetSelector`]
/// but is tailored for the fleet orchestrator's test execution use case.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct TestSelector {
    /// Explicit list of host names to target.
    ///
    /// When non-empty, only VMs with names in this list will be selected.
    /// This takes precedence over tag filters and the `all` flag.
    #[serde(default)]
    pub hosts: Vec<String>,

    /// Tag filters in "key=value" format.
    ///
    /// When specified (and no explicit hosts), VMs matching any of these tags
    /// will be selected. Multiple tags are OR-ed together.
    #[serde(default)]
    pub tags: Vec<String>,

    /// Select all VMs in the fleet.
    ///
    /// This is only effective when no hosts or tags are specified.
    #[serde(default)]
    pub all: bool,
}

impl TestSelector {
    /// Create a selector that targets all VMs.
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_fleet_orchestrator::selector::TestSelector;
    ///
    /// let selector = TestSelector::all();
    /// assert!(selector.all);
    /// ```
    pub fn all() -> Self {
        Self {
            hosts: Vec::new(),
            tags: Vec::new(),
            all: true,
        }
    }

    /// Create a selector that targets specific hosts by name.
    ///
    /// # Arguments
    ///
    /// * `hosts` - List of VM names to target.
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_fleet_orchestrator::selector::TestSelector;
    ///
    /// let selector = TestSelector::hosts(vec!["linux-vm".to_string()]);
    /// assert_eq!(selector.hosts, vec!["linux-vm"]);
    /// ```
    pub fn hosts(hosts: Vec<String>) -> Self {
        Self {
            hosts,
            tags: Vec::new(),
            all: false,
        }
    }

    /// Create a selector that targets a single host by name.
    ///
    /// # Arguments
    ///
    /// * `name` - The VM name to target.
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_fleet_orchestrator::selector::TestSelector;
    ///
    /// let selector = TestSelector::host("linux-vm");
    /// assert_eq!(selector.hosts, vec!["linux-vm"]);
    /// ```
    pub fn host(name: impl Into<String>) -> Self {
        Self {
            hosts: vec![name.into()],
            tags: Vec::new(),
            all: false,
        }
    }

    /// Create a selector that targets VMs with a specific tag.
    ///
    /// # Arguments
    ///
    /// * `key` - The tag key.
    /// * `value` - The tag value.
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_fleet_orchestrator::selector::TestSelector;
    ///
    /// let selector = TestSelector::tag("os", "linux");
    /// assert_eq!(selector.tags, vec!["os=linux"]);
    /// ```
    pub fn tag(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            hosts: Vec::new(),
            tags: vec![format!("{}={}", key.into(), value.into())],
            all: false,
        }
    }

    /// Create a selector with multiple tags (OR logic).
    ///
    /// # Arguments
    ///
    /// * `tags` - List of tags in "key=value" format.
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_fleet_orchestrator::selector::TestSelector;
    ///
    /// let selector = TestSelector::tags(vec!["os=linux".to_string(), "os=macos".to_string()]);
    /// assert_eq!(selector.tags.len(), 2);
    /// ```
    pub fn tags(tags: Vec<String>) -> Self {
        Self {
            hosts: Vec::new(),
            tags,
            all: false,
        }
    }

    /// Add a host to the selector.
    ///
    /// # Arguments
    ///
    /// * `name` - The VM name to add.
    pub fn with_host(mut self, name: impl Into<String>) -> Self {
        self.hosts.push(name.into());
        self
    }

    /// Add a tag filter to the selector.
    ///
    /// # Arguments
    ///
    /// * `key` - The tag key.
    /// * `value` - The tag value.
    pub fn with_tag(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.tags.push(format!("{}={}", key.into(), value.into()));
        self
    }

    /// Check if this selector would select any VMs.
    ///
    /// Returns `true` if the selector has any criteria specified.
    pub fn is_valid(&self) -> bool {
        self.all || !self.hosts.is_empty() || !self.tags.is_empty()
    }

    /// Select VMs from a fleet configuration based on this selector.
    ///
    /// Returns a list of VM configurations that match the selector criteria.
    /// Selection follows the priority: hosts > tags > all.
    ///
    /// # Arguments
    ///
    /// * `vms` - The list of VM configurations to filter.
    ///
    /// # Returns
    ///
    /// A vector of references to matching VM configurations.
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_fleet_orchestrator::selector::TestSelector;
    /// use ah_fleet_orchestrator::config::VmConfig;
    /// use ah_domain_types::OperatingSystem;
    ///
    /// let vms = vec![
    ///     VmConfig::new("linux-vm", "192.168.1.100", "user", OperatingSystem::Linux, "/ws")
    ///         .with_tag("os=linux"),
    ///     VmConfig::new("macos-vm", "192.168.1.101", "user", OperatingSystem::Macos, "/ws")
    ///         .with_tag("os=macos"),
    /// ];
    ///
    /// let selector = TestSelector::tag("os", "linux");
    /// let selected = selector.select(&vms);
    /// assert_eq!(selected.len(), 1);
    /// assert_eq!(selected[0].name, "linux-vm");
    /// ```
    pub fn select<'a>(&self, vms: &'a [VmConfig]) -> Vec<&'a VmConfig> {
        // Priority 1: Explicit host names
        if !self.hosts.is_empty() {
            return vms.iter().filter(|vm| self.hosts.contains(&vm.name)).collect();
        }

        // Priority 2: Tag filters
        if !self.tags.is_empty() {
            return vms.iter().filter(|vm| self.matches_tags(vm)).collect();
        }

        // Priority 3: All VMs
        if self.all {
            return vms.iter().collect();
        }

        // No criteria specified - return empty
        Vec::new()
    }

    /// Check if a VM matches any of the tag filters.
    ///
    /// Tags are in "key=value" format. A VM matches if any of its tags
    /// matches any of the selector's tag filters.
    fn matches_tags(&self, vm: &VmConfig) -> bool {
        // For each tag filter, check if the VM has a matching tag
        for filter in &self.tags {
            // Parse the filter "key=value"
            if let Some((key, value)) = filter.split_once('=') {
                // Check if VM has this tag
                // VmConfig stores tags as plain strings, so we need to handle both formats:
                // 1. "key=value" format (full tag string)
                // 2. Just the value (legacy format where key is implicit)
                for vm_tag in &vm.tags {
                    // Check if it's an exact match of the full "key=value" string
                    if vm_tag == filter {
                        return true;
                    }
                    // Also check if the tag is in "key=value" format and matches
                    if let Some((vm_key, vm_value)) = vm_tag.split_once('=') {
                        if vm_key == key && vm_value == value {
                            return true;
                        }
                    }
                    // Check if vm_tag matches just the value (for simple tag format)
                    if vm_tag == value {
                        return true;
                    }
                }
            } else {
                // Filter is just a plain string, check if VM has this tag
                if vm.tags.contains(filter) {
                    return true;
                }
            }
        }
        false
    }

    /// Get a human-readable description of this selector.
    ///
    /// Useful for logging and error messages.
    pub fn description(&self) -> String {
        if !self.hosts.is_empty() {
            format!("hosts: [{}]", self.hosts.join(", "))
        } else if !self.tags.is_empty() {
            format!("tags: [{}]", self.tags.join(", "))
        } else if self.all {
            "all VMs".to_string()
        } else {
            "none".to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::OperatingSystem;

    fn create_test_vms() -> Vec<VmConfig> {
        vec![
            VmConfig::new(
                "linux-vm",
                "192.168.1.100",
                "user",
                OperatingSystem::Linux,
                "/ws",
            )
            .with_tag("os=linux")
            .with_tag("primary"),
            VmConfig::new(
                "macos-vm",
                "192.168.1.101",
                "user",
                OperatingSystem::Macos,
                "/ws",
            )
            .with_tag("os=macos")
            .with_tag("secondary"),
            VmConfig::new(
                "windows-vm",
                "192.168.1.102",
                "admin",
                OperatingSystem::Windows,
                "C:\\ws",
            )
            .with_tag("os=windows")
            .with_tag("secondary"),
        ]
    }

    #[test]
    fn test_selector_all() {
        let vms = create_test_vms();
        let selector = TestSelector::all();

        let selected = selector.select(&vms);
        assert_eq!(selected.len(), 3);
    }

    #[test]
    fn test_selector_hosts() {
        let vms = create_test_vms();
        let selector = TestSelector::hosts(vec!["linux-vm".to_string(), "macos-vm".to_string()]);

        let selected = selector.select(&vms);
        assert_eq!(selected.len(), 2);
        assert!(selected.iter().any(|v| v.name == "linux-vm"));
        assert!(selected.iter().any(|v| v.name == "macos-vm"));
    }

    #[test]
    fn test_selector_single_host() {
        let vms = create_test_vms();
        let selector = TestSelector::host("windows-vm");

        let selected = selector.select(&vms);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].name, "windows-vm");
    }

    #[test]
    fn test_selector_tag() {
        let vms = create_test_vms();
        let selector = TestSelector::tag("os", "linux");

        let selected = selector.select(&vms);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].name, "linux-vm");
    }

    #[test]
    fn test_selector_multiple_tags_or() {
        let vms = create_test_vms();
        let selector = TestSelector::tags(vec!["os=linux".to_string(), "os=macos".to_string()]);

        let selected = selector.select(&vms);
        assert_eq!(selected.len(), 2);
        assert!(selected.iter().any(|v| v.name == "linux-vm"));
        assert!(selected.iter().any(|v| v.name == "macos-vm"));
    }

    #[test]
    fn test_selector_tag_secondary() {
        let vms = create_test_vms();
        // This tests matching tags without "key=" prefix
        let selector = TestSelector {
            hosts: Vec::new(),
            tags: vec!["secondary".to_string()],
            all: false,
        };

        let selected = selector.select(&vms);
        assert_eq!(selected.len(), 2);
        assert!(selected.iter().any(|v| v.name == "macos-vm"));
        assert!(selected.iter().any(|v| v.name == "windows-vm"));
    }

    #[test]
    fn test_selector_host_priority_over_tags() {
        let vms = create_test_vms();
        // Hosts should take priority over tags
        let selector = TestSelector {
            hosts: vec!["linux-vm".to_string()],
            tags: vec!["os=macos".to_string()], // Should be ignored
            all: true,                          // Should also be ignored
        };

        let selected = selector.select(&vms);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].name, "linux-vm");
    }

    #[test]
    fn test_selector_tags_priority_over_all() {
        let vms = create_test_vms();
        // Tags should take priority over all
        let selector = TestSelector {
            hosts: Vec::new(),
            tags: vec!["os=linux".to_string()],
            all: true, // Should be ignored
        };

        let selected = selector.select(&vms);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].name, "linux-vm");
    }

    #[test]
    fn test_selector_empty_returns_nothing() {
        let vms = create_test_vms();
        let selector = TestSelector::default();

        let selected = selector.select(&vms);
        assert!(selected.is_empty());
    }

    #[test]
    fn test_selector_nonexistent_host() {
        let vms = create_test_vms();
        let selector = TestSelector::host("nonexistent-vm");

        let selected = selector.select(&vms);
        assert!(selected.is_empty());
    }

    #[test]
    fn test_selector_nonexistent_tag() {
        let vms = create_test_vms();
        let selector = TestSelector::tag("os", "freebsd");

        let selected = selector.select(&vms);
        assert!(selected.is_empty());
    }

    #[test]
    fn test_selector_is_valid() {
        assert!(TestSelector::all().is_valid());
        assert!(TestSelector::host("vm").is_valid());
        assert!(TestSelector::tag("os", "linux").is_valid());
        assert!(!TestSelector::default().is_valid());
    }

    #[test]
    fn test_selector_description() {
        assert_eq!(TestSelector::all().description(), "all VMs");
        assert_eq!(
            TestSelector::host("linux-vm").description(),
            "hosts: [linux-vm]"
        );
        assert_eq!(
            TestSelector::tag("os", "linux").description(),
            "tags: [os=linux]"
        );
        assert_eq!(TestSelector::default().description(), "none");
    }

    #[test]
    fn test_selector_builder() {
        let selector = TestSelector::default().with_host("linux-vm").with_host("macos-vm");

        assert_eq!(selector.hosts.len(), 2);

        let selector = TestSelector::default().with_tag("os", "linux").with_tag("env", "test");

        assert_eq!(selector.tags.len(), 2);
        assert!(selector.tags.contains(&"os=linux".to_string()));
        assert!(selector.tags.contains(&"env=test".to_string()));
    }

    #[test]
    fn test_selector_serialization() {
        let selector = TestSelector::tag("os", "linux");
        let json = serde_json::to_string(&selector).unwrap();
        let parsed: TestSelector = serde_json::from_str(&json).unwrap();

        assert_eq!(parsed, selector);
    }
}

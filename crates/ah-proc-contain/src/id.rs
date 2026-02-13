// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Container identifier types for the anti-halting system.
//!
//! This module provides the [`ContainerId`] type, which is an opaque
//! identifier for a process container. The identifier can represent
//! different underlying containment mechanisms depending on the platform
//! and available capabilities.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Opaque identifier for a process container.
///
/// This type abstracts over different containment mechanisms:
///
/// - **Linux cgroups**: The identifier is a cgroup path (e.g., `/sys/fs/cgroup/user.slice/...`)
/// - **Windows Job Objects**: The identifier is a job handle or name
/// - **Process groups**: The identifier is a process group ID (PGID)
///
/// The [`ContainerId`] is designed to be:
/// - Serializable for logging and debugging
/// - Hashable for use in collections
/// - Clone and Copy-friendly (wraps a String)
///
/// # Examples
///
/// ```
/// use ah_proc_contain::ContainerId;
///
/// // Create a container ID for a cgroup
/// let cgroup_id = ContainerId::new("/sys/fs/cgroup/user.slice/user-1000.slice/session-1.scope");
///
/// // Create a container ID for a process group
/// let pgid_id = ContainerId::new("pgid:12345");
///
/// // Access the underlying string
/// assert!(cgroup_id.as_str().starts_with("/sys/fs/cgroup"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ContainerId(String);

impl ContainerId {
    /// Creates a new container identifier from a string.
    ///
    /// # Arguments
    ///
    /// * `id` - The identifier string. The format depends on the containment
    ///   mechanism being used.
    ///
    /// # Examples
    ///
    /// ```
    /// use ah_proc_contain::ContainerId;
    ///
    /// let id = ContainerId::new("cgroup:/sys/fs/cgroup/agent-harbor/session-42");
    /// assert_eq!(id.as_str(), "cgroup:/sys/fs/cgroup/agent-harbor/session-42");
    /// ```
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// Returns the identifier as a string slice.
    ///
    /// # Examples
    ///
    /// ```
    /// use ah_proc_contain::ContainerId;
    ///
    /// let id = ContainerId::new("test-container");
    /// assert_eq!(id.as_str(), "test-container");
    /// ```
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the length of the identifier string in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Returns `true` if the identifier string is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Display for ContainerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<String> for ContainerId {
    fn from(s: String) -> Self {
        Self(s)
    }
}

impl From<&str> for ContainerId {
    fn from(s: &str) -> Self {
        Self(s.to_string())
    }
}

impl AsRef<str> for ContainerId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test basic ContainerId creation and access.
    #[test]
    fn test_container_id_basic() {
        let id = ContainerId::new("test-id");
        assert_eq!(id.as_str(), "test-id");
        assert_eq!(id.len(), 7);
        assert!(!id.is_empty());

        let empty_id = ContainerId::new("");
        assert!(empty_id.is_empty());
        assert_eq!(empty_id.len(), 0);
    }

    /// Test that ContainerId implements Display correctly.
    #[test]
    fn test_container_id_display() {
        let id = ContainerId::new("cgroup:/sys/fs/cgroup/user.slice/session-1.scope");
        assert_eq!(
            id.to_string(),
            "cgroup:/sys/fs/cgroup/user.slice/session-1.scope"
        );

        // Test with format string
        let formatted = format!("Container: {id}");
        assert_eq!(
            formatted,
            "Container: cgroup:/sys/fs/cgroup/user.slice/session-1.scope"
        );
    }

    /// Test ContainerId serialization round-trip.
    #[test]
    fn test_container_id_serialization() {
        let original = ContainerId::new("/sys/fs/cgroup/agent-harbor/session-42");

        // Serialize to JSON
        let json = serde_json::to_string(&original);
        assert!(json.is_ok(), "Failed to serialize ContainerId");

        let json_str = match json {
            Ok(s) => s,
            Err(e) => panic!("Serialization failed: {e}"),
        };

        // Deserialize back
        let deserialized: Result<ContainerId, _> = serde_json::from_str(&json_str);
        assert!(deserialized.is_ok(), "Failed to deserialize ContainerId");

        if let Ok(restored) = deserialized {
            assert_eq!(restored, original);
        }
    }

    /// Test ContainerId From implementations.
    #[test]
    fn test_container_id_from() {
        // From String
        let from_string: ContainerId = String::from("owned-string").into();
        assert_eq!(from_string.as_str(), "owned-string");

        // From &str
        let from_str: ContainerId = "borrowed-str".into();
        assert_eq!(from_str.as_str(), "borrowed-str");
    }

    /// Test ContainerId AsRef implementation.
    #[test]
    fn test_container_id_as_ref() {
        let id = ContainerId::new("test-ref");
        let str_ref: &str = id.as_ref();
        assert_eq!(str_ref, "test-ref");
    }

    /// Test ContainerId Hash implementation.
    #[test]
    fn test_container_id_hash() {
        use std::collections::HashSet;

        let mut set = HashSet::new();
        set.insert(ContainerId::new("id-1"));
        set.insert(ContainerId::new("id-2"));
        set.insert(ContainerId::new("id-1")); // Duplicate

        assert_eq!(set.len(), 2);
        assert!(set.contains(&ContainerId::new("id-1")));
        assert!(set.contains(&ContainerId::new("id-2")));
    }

    /// Test ContainerId equality.
    #[test]
    fn test_container_id_equality() {
        let id1 = ContainerId::new("same");
        let id2 = ContainerId::new("same");
        let id3 = ContainerId::new("different");

        assert_eq!(id1, id2);
        assert_ne!(id1, id3);
    }

    /// Test ContainerId Clone.
    #[test]
    fn test_container_id_clone() {
        let original = ContainerId::new("original");
        let cloned = original.clone();

        assert_eq!(original, cloned);
        assert_eq!(original.as_str(), cloned.as_str());
    }
}

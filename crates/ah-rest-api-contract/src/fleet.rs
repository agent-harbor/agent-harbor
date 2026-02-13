// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet shape domain types for REST API fleet task control.
//!
//! These types define the configuration and assignment semantics for multi-OS
//! fleet execution. They are used by the REST API to specify fleet requirements
//! and to report fleet assignments.
//!
//! # Fleet Modes
//!
//! - **Single**: Task runs on a single host (leader only, no followers)
//! - **MultiOs**: Task requires multiple operating systems with specific counts
//!
//! # Fleet Shape
//!
//! The `FleetShape` specifies OS requirements with min/max counts per OS.
//! This allows flexible fleet composition like "1-2 Linux, 1 macOS, 0-1 Windows".
//!
//! # Fleet Assignment
//!
//! After fleet selection, a `FleetAssignment` describes which hosts were chosen
//! and why (required by name, matched by shape, or optional).
//!
//! See: `specs/Public/Multi-OS-Testing.md` for detailed fleet orchestration behavior.

use ah_domain_types::OperatingSystem;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use validator::{Validate, ValidationError};

// =============================================================================
// Fleet Mode
// =============================================================================

/// Fleet execution mode determining single vs multi-OS behavior.
///
/// - `Single`: Execute on a single host (traditional mode)
/// - `MultiOs`: Execute across multiple operating systems with shape requirements
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum FleetMode {
    /// Single-host execution (leader only, no followers)
    #[default]
    Single,
    /// Multi-OS execution with shape-based host selection
    MultiOs,
}

// =============================================================================
// OS Requirement
// =============================================================================

/// Requirement for a specific operating system count.
///
/// Specifies minimum and optional maximum number of hosts for an OS.
/// If `max` is `None`, there is no upper limit.
///
/// # Validation
///
/// - `min` must be >= 0
/// - If `max` is set, `max` must be >= `min`
///
/// # Examples
///
/// ```json
/// { "min": 1, "max": 2 }  // 1-2 hosts required
/// { "min": 1 }            // At least 1 host, no upper limit
/// { "min": 0, "max": 1 }  // Optional: 0 or 1 host
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OsRequirement {
    /// Minimum number of hosts required for this OS
    pub min: u32,
    /// Maximum number of hosts allowed (None = unlimited)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<u32>,
}

impl OsRequirement {
    /// Create a new OS requirement with min and optional max.
    pub fn new(min: u32, max: Option<u32>) -> Self {
        Self { min, max }
    }

    /// Create a requirement for exactly N hosts.
    pub fn exact(count: u32) -> Self {
        Self {
            min: count,
            max: Some(count),
        }
    }

    /// Create a requirement for at least N hosts (no upper limit).
    pub fn at_least(min: u32) -> Self {
        Self { min, max: None }
    }

    /// Create an optional requirement (0 to max).
    pub fn optional(max: u32) -> Self {
        Self {
            min: 0,
            max: Some(max),
        }
    }

    /// Validate that min <= max when max is specified.
    pub fn validate_bounds(&self) -> Result<(), ValidationError> {
        if let Some(max) = self.max {
            if max < self.min {
                let mut err = ValidationError::new("invalid_os_requirement_bounds");
                err.message = Some(format!("max ({}) must be >= min ({})", max, self.min).into());
                return Err(err);
            }
        }
        Ok(())
    }

    /// Check if a count satisfies this requirement.
    pub fn is_satisfied_by(&self, count: u32) -> bool {
        if count < self.min {
            return false;
        }
        if let Some(max) = self.max {
            if count > max {
                return false;
            }
        }
        true
    }
}

// =============================================================================
// Fleet Shape
// =============================================================================

/// Shape requirements for a multi-OS fleet.
///
/// Defines the number of hosts required per operating system. Each field is
/// optional; an absent field means no requirement for that OS.
///
/// # Validation
///
/// - For `FleetMode::MultiOs`, at least one OS must have requirements
/// - Each OS requirement's bounds must be valid (min <= max)
///
/// # Examples
///
/// ```json
/// {
///   "linux": { "min": 1, "max": 2 },
///   "macos": { "min": 1 }
/// }
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct FleetShape {
    /// Linux host requirements
    #[serde(skip_serializing_if = "Option::is_none")]
    #[validate(nested)]
    pub linux: Option<OsRequirement>,

    /// macOS host requirements
    #[serde(skip_serializing_if = "Option::is_none")]
    #[validate(nested)]
    pub macos: Option<OsRequirement>,

    /// Windows host requirements
    #[serde(skip_serializing_if = "Option::is_none")]
    #[validate(nested)]
    pub windows: Option<OsRequirement>,
}

impl FleetShape {
    /// Create a new empty fleet shape.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set Linux requirements.
    pub fn with_linux(mut self, req: OsRequirement) -> Self {
        self.linux = Some(req);
        self
    }

    /// Set macOS requirements.
    pub fn with_macos(mut self, req: OsRequirement) -> Self {
        self.macos = Some(req);
        self
    }

    /// Set Windows requirements.
    pub fn with_windows(mut self, req: OsRequirement) -> Self {
        self.windows = Some(req);
        self
    }

    /// Get the requirement for a specific OS.
    pub fn get(&self, os: OperatingSystem) -> Option<&OsRequirement> {
        match os {
            OperatingSystem::Linux => self.linux.as_ref(),
            OperatingSystem::Macos => self.macos.as_ref(),
            OperatingSystem::Windows => self.windows.as_ref(),
        }
    }

    /// Check if the shape is empty (no OS requirements).
    pub fn is_empty(&self) -> bool {
        self.linux.is_none() && self.macos.is_none() && self.windows.is_none()
    }

    /// Validate all OS requirement bounds.
    pub fn validate_all_bounds(&self) -> Result<(), FleetConfigError> {
        if let Some(ref req) = self.linux {
            req.validate_bounds()
                .map_err(|_| FleetConfigError::InvalidOsRequirementBounds {
                    os: OperatingSystem::Linux,
                    min: req.min,
                    max: req.max,
                })?;
        }
        if let Some(ref req) = self.macos {
            req.validate_bounds()
                .map_err(|_| FleetConfigError::InvalidOsRequirementBounds {
                    os: OperatingSystem::Macos,
                    min: req.min,
                    max: req.max,
                })?;
        }
        if let Some(ref req) = self.windows {
            req.validate_bounds()
                .map_err(|_| FleetConfigError::InvalidOsRequirementBounds {
                    os: OperatingSystem::Windows,
                    min: req.min,
                    max: req.max,
                })?;
        }
        Ok(())
    }
}

// =============================================================================
// Leader Preference
// =============================================================================

/// Preference for leader selection within a fleet.
///
/// Allows specifying a preferred OS or specific host to act as the leader.
/// If both are set, the specific host takes precedence.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LeaderPreference {
    /// Preferred operating system for the leader
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os: Option<OperatingSystem>,

    /// Preferred specific host name for the leader
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

impl LeaderPreference {
    /// Create a new empty leader preference.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set preferred OS.
    pub fn with_os(mut self, os: OperatingSystem) -> Self {
        self.os = Some(os);
        self
    }

    /// Set preferred host.
    pub fn with_host(mut self, host: impl Into<String>) -> Self {
        self.host = Some(host.into());
        self
    }
}

// =============================================================================
// Fleet Config
// =============================================================================

/// Complete fleet configuration for a task.
///
/// Defines how hosts should be selected and what role they play:
/// - **Required hosts**: Must be included (by name)
/// - **Shape**: OS-based requirements for additional hosts
/// - **Optional hosts**: Nice-to-have hosts that can be skipped if unavailable
///
/// # Validation
///
/// - For `MultiOs` mode, shape must not be empty
/// - All OS requirements must have valid bounds (min <= max)
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct FleetConfig {
    /// Fleet execution mode (single vs multi-OS)
    #[serde(default)]
    pub mode: FleetMode,

    /// Shape requirements per OS
    #[serde(default, skip_serializing_if = "FleetShape::is_empty")]
    #[validate(nested)]
    pub shape: FleetShape,

    /// Hosts that must be included (by name)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_hosts: Vec<String>,

    /// Hosts that are nice-to-have but not required
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional_hosts: Vec<String>,

    /// Leader selection preference
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[validate(nested)]
    pub leader: Option<LeaderPreference>,
}

impl FleetConfig {
    /// Create a new single-mode fleet config.
    pub fn single() -> Self {
        Self {
            mode: FleetMode::Single,
            ..Default::default()
        }
    }

    /// Create a new multi-OS fleet config with the given shape.
    pub fn multi_os(shape: FleetShape) -> Self {
        Self {
            mode: FleetMode::MultiOs,
            shape,
            ..Default::default()
        }
    }

    /// Add required hosts.
    pub fn with_required_hosts(mut self, hosts: Vec<String>) -> Self {
        self.required_hosts = hosts;
        self
    }

    /// Add optional hosts.
    pub fn with_optional_hosts(mut self, hosts: Vec<String>) -> Self {
        self.optional_hosts = hosts;
        self
    }

    /// Set leader preference.
    pub fn with_leader(mut self, preference: LeaderPreference) -> Self {
        self.leader = Some(preference);
        self
    }

    /// Validate the fleet configuration.
    ///
    /// Checks that:
    /// - For MultiOs mode, shape is not empty
    /// - All OS requirement bounds are valid
    pub fn validate_config(&self) -> Result<(), FleetConfigError> {
        // Check shape bounds
        self.shape.validate_all_bounds()?;

        // Check MultiOs has non-empty shape
        if self.mode == FleetMode::MultiOs && self.shape.is_empty() {
            return Err(FleetConfigError::EmptyShapeInMultiOsMode);
        }

        Ok(())
    }
}

// =============================================================================
// Assignment Type
// =============================================================================

/// How a host was assigned to the fleet.
///
/// Used in `FleetAssignment` to explain why each host was selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum AssignmentType {
    /// Host was explicitly required by name
    Required,
    /// Host was selected to fulfill shape requirements
    Shape,
    /// Host was added as an optional extra
    Optional,
}

// =============================================================================
// Host Assignment
// =============================================================================

/// Assignment of a specific host to the fleet.
///
/// Records which host was selected, its OS, and why it was chosen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct HostAssignment {
    /// Host name
    #[validate(length(min = 1, message = "host name cannot be empty"))]
    pub name: String,

    /// Operating system of the host
    pub os: OperatingSystem,

    /// Why this host was assigned
    pub assignment: AssignmentType,
}

impl HostAssignment {
    /// Create a new host assignment.
    pub fn new(name: impl Into<String>, os: OperatingSystem, assignment: AssignmentType) -> Self {
        Self {
            name: name.into(),
            os,
            assignment,
        }
    }
}

// =============================================================================
// Fleet Assignment
// =============================================================================

/// Complete fleet assignment result.
///
/// After fleet selection, this describes which hosts were chosen as leader
/// and followers, along with their assignment reasons.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct FleetAssignment {
    /// The leader host assignment
    #[validate(nested)]
    pub leader: HostAssignment,

    /// Follower host assignments
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[validate(nested)]
    pub followers: Vec<HostAssignment>,
}

/// Grouped hosts by operating system.
///
/// Used as the return type for `FleetAssignment::hosts_by_os()` since
/// `OperatingSystem` does not implement `Hash`.
#[derive(Debug, Clone, Default)]
pub struct HostsByOs<'a> {
    /// Linux hosts
    pub linux: Vec<&'a HostAssignment>,
    /// macOS hosts
    pub macos: Vec<&'a HostAssignment>,
    /// Windows hosts
    pub windows: Vec<&'a HostAssignment>,
}

impl<'a> HostsByOs<'a> {
    /// Get hosts for a specific OS.
    pub fn get(&self, os: OperatingSystem) -> &[&'a HostAssignment] {
        match os {
            OperatingSystem::Linux => &self.linux,
            OperatingSystem::Macos => &self.macos,
            OperatingSystem::Windows => &self.windows,
        }
    }
}

impl FleetAssignment {
    /// Create a new fleet assignment with just a leader.
    pub fn leader_only(leader: HostAssignment) -> Self {
        Self {
            leader,
            followers: Vec::new(),
        }
    }

    /// Create a new fleet assignment with leader and followers.
    pub fn with_followers(leader: HostAssignment, followers: Vec<HostAssignment>) -> Self {
        Self { leader, followers }
    }

    /// Total number of hosts in the fleet (leader + followers).
    pub fn total_hosts(&self) -> usize {
        1 + self.followers.len()
    }

    /// Get all hosts grouped by OS.
    pub fn hosts_by_os(&self) -> HostsByOs<'_> {
        let mut result = HostsByOs::default();

        // Add leader
        match self.leader.os {
            OperatingSystem::Linux => result.linux.push(&self.leader),
            OperatingSystem::Macos => result.macos.push(&self.leader),
            OperatingSystem::Windows => result.windows.push(&self.leader),
        }

        // Add followers
        for follower in &self.followers {
            match follower.os {
                OperatingSystem::Linux => result.linux.push(follower),
                OperatingSystem::Macos => result.macos.push(follower),
                OperatingSystem::Windows => result.windows.push(follower),
            }
        }

        result
    }
}

// =============================================================================
// Fleet Requirements Error
// =============================================================================

/// Error when fleet requirements cannot be satisfied.
///
/// Provides detailed information about what requirements were unmet
/// and what hosts were available vs unavailable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct FleetRequirementsError {
    /// Unmet requirements with reasons
    pub unmet: Vec<UnmetRequirement>,

    /// Hosts that were requested but unavailable
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unavailable_hosts: Vec<String>,

    /// Hosts that were available for selection
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub available_hosts: Vec<String>,
}

/// A specific requirement that could not be satisfied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct UnmetRequirement {
    /// What requirement was not met
    pub requirement: String,

    /// Why it could not be met
    pub reason: String,
}

impl FleetRequirementsError {
    /// Create a new empty error.
    pub fn new() -> Self {
        Self {
            unmet: Vec::new(),
            unavailable_hosts: Vec::new(),
            available_hosts: Vec::new(),
        }
    }

    /// Add an unmet requirement.
    pub fn add_unmet(&mut self, requirement: impl Into<String>, reason: impl Into<String>) {
        self.unmet.push(UnmetRequirement {
            requirement: requirement.into(),
            reason: reason.into(),
        });
    }

    /// Add an unavailable host.
    pub fn add_unavailable_host(&mut self, host: impl Into<String>) {
        self.unavailable_hosts.push(host.into());
    }

    /// Add an available host.
    pub fn add_available_host(&mut self, host: impl Into<String>) {
        self.available_hosts.push(host.into());
    }

    /// Check if there are any errors.
    pub fn has_errors(&self) -> bool {
        !self.unmet.is_empty() || !self.unavailable_hosts.is_empty()
    }
}

impl Default for FleetRequirementsError {
    fn default() -> Self {
        Self::new()
    }
}

// =============================================================================
// Fleet Config Error
// =============================================================================

/// Errors that can occur when validating fleet configuration.
#[derive(Debug, Clone, Error)]
pub enum FleetConfigError {
    /// OS requirement has invalid bounds (min > max)
    #[error("invalid OS requirement bounds for {os:?}: min ({min}) > max ({max:?})")]
    InvalidOsRequirementBounds {
        os: OperatingSystem,
        min: u32,
        max: Option<u32>,
    },

    /// MultiOs mode requires non-empty shape
    #[error("MultiOs mode requires a non-empty fleet shape")]
    EmptyShapeInMultiOsMode,
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json;

    // =========================================================================
    // Serde Round-Trip Tests
    // =========================================================================

    /// Verifies FleetMode serializes and deserializes correctly.
    #[test]
    fn test_fleet_mode_serde_roundtrip() {
        for mode in [FleetMode::Single, FleetMode::MultiOs] {
            let json = serde_json::to_string(&mode).unwrap();
            let deserialized: FleetMode = serde_json::from_str(&json).unwrap();
            assert_eq!(mode, deserialized);
        }
    }

    /// Verifies FleetMode JSON representation uses camelCase.
    #[test]
    fn test_fleet_mode_json_representation() {
        assert_eq!(
            serde_json::to_string(&FleetMode::Single).unwrap(),
            "\"single\""
        );
        assert_eq!(
            serde_json::to_string(&FleetMode::MultiOs).unwrap(),
            "\"multiOs\""
        );
    }

    /// Verifies OsRequirement serializes and deserializes correctly.
    #[test]
    fn test_os_requirement_serde_roundtrip() {
        let cases = [
            OsRequirement::new(1, Some(2)),
            OsRequirement::new(0, None),
            OsRequirement::exact(1),
            OsRequirement::at_least(2),
            OsRequirement::optional(3),
        ];

        for req in cases {
            let json = serde_json::to_string(&req).unwrap();
            let deserialized: OsRequirement = serde_json::from_str(&json).unwrap();
            assert_eq!(req, deserialized);
        }
    }

    /// Verifies OsRequirement omits None max in JSON.
    #[test]
    fn test_os_requirement_omits_none_max() {
        let req = OsRequirement::at_least(1);
        let json = serde_json::to_string(&req).unwrap();
        assert!(!json.contains("max"));
        assert!(json.contains("\"min\":1"));
    }

    /// Verifies FleetShape serializes and deserializes correctly.
    #[test]
    fn test_fleet_shape_serde_roundtrip() {
        let shape = FleetShape::new()
            .with_linux(OsRequirement::new(1, Some(2)))
            .with_macos(OsRequirement::exact(1));

        let json = serde_json::to_string(&shape).unwrap();
        let deserialized: FleetShape = serde_json::from_str(&json).unwrap();
        assert_eq!(shape, deserialized);
    }

    /// Verifies FleetShape omits None OS requirements in JSON.
    #[test]
    fn test_fleet_shape_omits_none_requirements() {
        let shape = FleetShape::new().with_linux(OsRequirement::exact(1));
        let json = serde_json::to_string(&shape).unwrap();
        assert!(json.contains("\"linux\""));
        assert!(!json.contains("\"macos\""));
        assert!(!json.contains("\"windows\""));
    }

    /// Verifies LeaderPreference serializes and deserializes correctly.
    #[test]
    fn test_leader_preference_serde_roundtrip() {
        let cases = [
            LeaderPreference::new(),
            LeaderPreference::new().with_os(OperatingSystem::Linux),
            LeaderPreference::new().with_host("my-host"),
            LeaderPreference::new().with_os(OperatingSystem::Macos).with_host("macos-01"),
        ];

        for pref in cases {
            let json = serde_json::to_string(&pref).unwrap();
            let deserialized: LeaderPreference = serde_json::from_str(&json).unwrap();
            assert_eq!(pref, deserialized);
        }
    }

    /// Verifies FleetConfig serializes and deserializes correctly.
    #[test]
    fn test_fleet_config_serde_roundtrip() {
        let config = FleetConfig::multi_os(
            FleetShape::new()
                .with_linux(OsRequirement::new(1, Some(2)))
                .with_macos(OsRequirement::exact(1)),
        )
        .with_required_hosts(vec!["linux-01".to_string()])
        .with_optional_hosts(vec!["windows-01".to_string()])
        .with_leader(LeaderPreference::new().with_os(OperatingSystem::Linux));

        let json = serde_json::to_string(&config).unwrap();
        let deserialized: FleetConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(config, deserialized);
    }

    /// Verifies FleetConfig omits empty collections in JSON.
    #[test]
    fn test_fleet_config_omits_empty_collections() {
        let config = FleetConfig::single();
        let json = serde_json::to_string(&config).unwrap();
        assert!(!json.contains("\"shape\""));
        assert!(!json.contains("\"requiredHosts\""));
        assert!(!json.contains("\"optionalHosts\""));
        assert!(!json.contains("\"leader\""));
    }

    /// Verifies AssignmentType serializes and deserializes correctly.
    #[test]
    fn test_assignment_type_serde_roundtrip() {
        for assignment in [
            AssignmentType::Required,
            AssignmentType::Shape,
            AssignmentType::Optional,
        ] {
            let json = serde_json::to_string(&assignment).unwrap();
            let deserialized: AssignmentType = serde_json::from_str(&json).unwrap();
            assert_eq!(assignment, deserialized);
        }
    }

    /// Verifies HostAssignment serializes and deserializes correctly.
    #[test]
    fn test_host_assignment_serde_roundtrip() {
        let assignment =
            HostAssignment::new("linux-01", OperatingSystem::Linux, AssignmentType::Required);

        let json = serde_json::to_string(&assignment).unwrap();
        let deserialized: HostAssignment = serde_json::from_str(&json).unwrap();
        assert_eq!(assignment, deserialized);
    }

    /// Verifies FleetAssignment serializes and deserializes correctly.
    #[test]
    fn test_fleet_assignment_serde_roundtrip() {
        let leader =
            HostAssignment::new("linux-01", OperatingSystem::Linux, AssignmentType::Required);
        let followers = vec![
            HostAssignment::new("macos-01", OperatingSystem::Macos, AssignmentType::Shape),
            HostAssignment::new(
                "windows-01",
                OperatingSystem::Windows,
                AssignmentType::Optional,
            ),
        ];
        let assignment = FleetAssignment::with_followers(leader, followers);

        let json = serde_json::to_string(&assignment).unwrap();
        let deserialized: FleetAssignment = serde_json::from_str(&json).unwrap();
        assert_eq!(assignment, deserialized);
    }

    /// Verifies FleetRequirementsError serializes and deserializes correctly.
    #[test]
    fn test_fleet_requirements_error_serde_roundtrip() {
        let mut error = FleetRequirementsError::new();
        error.add_unmet("linux >= 2", "only 1 Linux host available");
        error.add_unavailable_host("linux-02");
        error.add_available_host("linux-01");

        let json = serde_json::to_string(&error).unwrap();
        let deserialized: FleetRequirementsError = serde_json::from_str(&json).unwrap();
        assert_eq!(error, deserialized);
    }

    // =========================================================================
    // Validation Tests
    // =========================================================================

    /// Verifies min > max is rejected in OsRequirement.
    #[test]
    fn test_os_requirement_rejects_min_greater_than_max() {
        let req = OsRequirement::new(5, Some(2));
        let result = req.validate_bounds();
        assert!(result.is_err());
    }

    /// Verifies min == max is valid in OsRequirement.
    #[test]
    fn test_os_requirement_accepts_min_equals_max() {
        let req = OsRequirement::exact(3);
        let result = req.validate_bounds();
        assert!(result.is_ok());
    }

    /// Verifies min < max is valid in OsRequirement.
    #[test]
    fn test_os_requirement_accepts_min_less_than_max() {
        let req = OsRequirement::new(1, Some(5));
        let result = req.validate_bounds();
        assert!(result.is_ok());
    }

    /// Verifies unlimited max (None) is valid.
    #[test]
    fn test_os_requirement_accepts_no_max() {
        let req = OsRequirement::at_least(1);
        let result = req.validate_bounds();
        assert!(result.is_ok());
    }

    /// Verifies empty shape with MultiOs mode is rejected.
    #[test]
    fn test_fleet_config_rejects_empty_shape_in_multi_os_mode() {
        let config = FleetConfig {
            mode: FleetMode::MultiOs,
            shape: FleetShape::new(), // Empty shape
            ..Default::default()
        };
        let result = config.validate_config();
        assert!(matches!(
            result,
            Err(FleetConfigError::EmptyShapeInMultiOsMode)
        ));
    }

    /// Verifies empty shape with Single mode is valid.
    #[test]
    fn test_fleet_config_accepts_empty_shape_in_single_mode() {
        let config = FleetConfig::single();
        let result = config.validate_config();
        assert!(result.is_ok());
    }

    /// Verifies FleetConfig rejects invalid OS requirement bounds.
    #[test]
    fn test_fleet_config_rejects_invalid_os_requirement_bounds() {
        let config =
            FleetConfig::multi_os(FleetShape::new().with_linux(OsRequirement::new(5, Some(2))));
        let result = config.validate_config();
        assert!(matches!(
            result,
            Err(FleetConfigError::InvalidOsRequirementBounds { .. })
        ));
    }

    // =========================================================================
    // Helper Method Tests
    // =========================================================================

    /// Verifies is_satisfied_by works correctly.
    #[test]
    fn test_os_requirement_is_satisfied_by() {
        let req = OsRequirement::new(1, Some(3));
        assert!(!req.is_satisfied_by(0)); // Below min
        assert!(req.is_satisfied_by(1)); // At min
        assert!(req.is_satisfied_by(2)); // In range
        assert!(req.is_satisfied_by(3)); // At max
        assert!(!req.is_satisfied_by(4)); // Above max

        let unlimited = OsRequirement::at_least(2);
        assert!(!unlimited.is_satisfied_by(1)); // Below min
        assert!(unlimited.is_satisfied_by(2)); // At min
        assert!(unlimited.is_satisfied_by(100)); // No max
    }

    /// Verifies FleetShape get() returns correct requirements.
    #[test]
    fn test_fleet_shape_get() {
        let shape = FleetShape::new()
            .with_linux(OsRequirement::exact(1))
            .with_macos(OsRequirement::exact(2));

        assert!(shape.get(OperatingSystem::Linux).is_some());
        assert!(shape.get(OperatingSystem::Macos).is_some());
        assert!(shape.get(OperatingSystem::Windows).is_none());
    }

    /// Verifies FleetShape is_empty() works correctly.
    #[test]
    fn test_fleet_shape_is_empty() {
        assert!(FleetShape::new().is_empty());
        assert!(!FleetShape::new().with_linux(OsRequirement::exact(1)).is_empty());
    }

    /// Verifies FleetAssignment total_hosts() counts correctly.
    #[test]
    fn test_fleet_assignment_total_hosts() {
        let leader =
            HostAssignment::new("linux-01", OperatingSystem::Linux, AssignmentType::Required);

        let single = FleetAssignment::leader_only(leader.clone());
        assert_eq!(single.total_hosts(), 1);

        let multi = FleetAssignment::with_followers(
            leader,
            vec![
                HostAssignment::new("macos-01", OperatingSystem::Macos, AssignmentType::Shape),
                HostAssignment::new(
                    "windows-01",
                    OperatingSystem::Windows,
                    AssignmentType::Optional,
                ),
            ],
        );
        assert_eq!(multi.total_hosts(), 3);
    }

    /// Verifies FleetAssignment hosts_by_os() groups correctly.
    #[test]
    fn test_fleet_assignment_hosts_by_os() {
        let assignment = FleetAssignment::with_followers(
            HostAssignment::new("linux-01", OperatingSystem::Linux, AssignmentType::Required),
            vec![
                HostAssignment::new("linux-02", OperatingSystem::Linux, AssignmentType::Shape),
                HostAssignment::new("macos-01", OperatingSystem::Macos, AssignmentType::Shape),
            ],
        );

        let by_os = assignment.hosts_by_os();
        assert_eq!(by_os.get(OperatingSystem::Linux).len(), 2);
        assert_eq!(by_os.get(OperatingSystem::Macos).len(), 1);
        assert!(by_os.get(OperatingSystem::Windows).is_empty());
    }

    /// Verifies FleetRequirementsError has_errors() works correctly.
    #[test]
    fn test_fleet_requirements_error_has_errors() {
        let mut error = FleetRequirementsError::new();
        assert!(!error.has_errors());

        error.add_unmet("linux >= 1", "no Linux hosts available");
        assert!(error.has_errors());

        let mut error2 = FleetRequirementsError::new();
        error2.add_unavailable_host("linux-01");
        assert!(error2.has_errors());
    }
}

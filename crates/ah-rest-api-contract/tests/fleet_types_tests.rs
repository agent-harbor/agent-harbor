// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for Fleet Shape domain types.
//!
//! This module tests the fleet types defined in `ah-rest-api-contract/src/fleet.rs`
//! including:
//! - Serde round-trip tests for all types
//! - JSON Schema generation and validation
//! - Business logic validation (min > max rejection, empty shape in multi-os mode)
//!
//! These types are used by the REST API for fleet task control in multi-OS testing
//! scenarios as specified in `specs/Public/Multi-OS-Testing.md`.
//!
//! @tag ah-rest-api-contract

use ah_domain_types::OperatingSystem;
use ah_rest_api_contract::{
    AssignmentType, FleetAssignment, FleetConfig, FleetConfigError, FleetMode,
    FleetRequirementsError, FleetShape, HostAssignment, LeaderPreference, OsRequirement,
    UnmetRequirement,
};
use jsonschema::validator_for;
use serde_json::{Value, json};

// =============================================================================
// Test Utilities
// =============================================================================

/// Generate JSON Schema for a type and compile it for validation.
fn compile_schema<T: schemars::JsonSchema>() -> jsonschema::Validator {
    let schema = schemars::schema_for!(T);
    let schema_json = serde_json::to_value(&schema).expect("schema to JSON");
    validator_for(&schema_json).expect("compile schema")
}

// =============================================================================
// FleetMode Tests
// =============================================================================

/// Verifies FleetMode JSON Schema accepts valid values.
#[test]
fn test_fleet_mode_schema_accepts_valid() {
    let validator = compile_schema::<FleetMode>();

    // Valid values
    assert!(validator.is_valid(&json!("single")));
    assert!(validator.is_valid(&json!("multiOs")));
}

/// Verifies FleetMode JSON Schema rejects invalid values.
#[test]
fn test_fleet_mode_schema_rejects_invalid() {
    let validator = compile_schema::<FleetMode>();

    // Invalid values
    assert!(!validator.is_valid(&json!("multi_os"))); // Wrong case
    assert!(!validator.is_valid(&json!("MultiOs"))); // Wrong case
    assert!(!validator.is_valid(&json!("unknown")));
    assert!(!validator.is_valid(&json!(123)));
    assert!(!validator.is_valid(&json!(null)));
}

/// Verifies FleetMode serde round-trip preserves values.
#[test]
fn test_fleet_mode_serde_roundtrip() {
    for mode in [FleetMode::Single, FleetMode::MultiOs] {
        let json = serde_json::to_string(&mode).expect("serialize");
        let deserialized: FleetMode = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(mode, deserialized);
    }
}

// =============================================================================
// OsRequirement Tests
// =============================================================================

/// Verifies OsRequirement JSON Schema accepts valid configurations.
#[test]
fn test_os_requirement_schema_accepts_valid() {
    let validator = compile_schema::<OsRequirement>();

    // Valid configurations
    assert!(validator.is_valid(&json!({"min": 0})));
    assert!(validator.is_valid(&json!({"min": 1})));
    assert!(validator.is_valid(&json!({"min": 1, "max": 2})));
    assert!(validator.is_valid(&json!({"min": 0, "max": 5})));
    assert!(validator.is_valid(&json!({"min": 100, "max": 100})));
}

/// Verifies OsRequirement JSON Schema rejects invalid configurations.
#[test]
fn test_os_requirement_schema_rejects_invalid() {
    let validator = compile_schema::<OsRequirement>();

    // Missing required field
    assert!(!validator.is_valid(&json!({})));
    assert!(!validator.is_valid(&json!({"max": 5})));

    // Wrong types
    assert!(!validator.is_valid(&json!({"min": "one"})));
    assert!(!validator.is_valid(&json!({"min": 1, "max": "two"})));
    assert!(!validator.is_valid(&json!({"min": -1})));
}

/// Verifies OsRequirement serde round-trip preserves values.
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
        let json = serde_json::to_string(&req).expect("serialize");
        let deserialized: OsRequirement = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(req, deserialized);
    }
}

/// Verifies OsRequirement validation rejects min > max.
#[test]
fn test_os_requirement_validation_rejects_min_greater_than_max() {
    let invalid = OsRequirement::new(5, Some(2));
    let result = invalid.validate_bounds();
    assert!(result.is_err(), "min > max should be rejected");
}

/// Verifies OsRequirement validation accepts min <= max.
#[test]
fn test_os_requirement_validation_accepts_valid_bounds() {
    // min < max
    assert!(OsRequirement::new(1, Some(5)).validate_bounds().is_ok());

    // min == max
    assert!(OsRequirement::exact(3).validate_bounds().is_ok());

    // No max (unlimited)
    assert!(OsRequirement::at_least(1).validate_bounds().is_ok());
}

// =============================================================================
// FleetShape Tests
// =============================================================================

/// Verifies FleetShape JSON Schema accepts valid configurations.
#[test]
fn test_fleet_shape_schema_accepts_valid() {
    let validator = compile_schema::<FleetShape>();

    // Empty shape (all optional)
    assert!(validator.is_valid(&json!({})));

    // Single OS
    assert!(validator.is_valid(&json!({"linux": {"min": 1}})));
    assert!(validator.is_valid(&json!({"macos": {"min": 1, "max": 2}})));
    assert!(validator.is_valid(&json!({"windows": {"min": 0, "max": 1}})));

    // Multiple OS
    assert!(validator.is_valid(&json!({
        "linux": {"min": 1, "max": 2},
        "macos": {"min": 1}
    })));

    // All OS
    assert!(validator.is_valid(&json!({
        "linux": {"min": 1},
        "macos": {"min": 1},
        "windows": {"min": 0, "max": 1}
    })));
}

/// Verifies FleetShape JSON Schema rejects invalid configurations.
#[test]
fn test_fleet_shape_schema_rejects_invalid() {
    let validator = compile_schema::<FleetShape>();

    // Note: JSON Schema by default allows additional properties, so unknown OS names
    // like "ubuntu" are accepted at the schema level (but ignored during deserialization).
    // This is standard JSON Schema behavior - strict validation happens at the Rust level.

    // Invalid requirement format - these should fail schema validation
    assert!(!validator.is_valid(&json!({"linux": "1"})));
    assert!(!validator.is_valid(&json!({"linux": 1})));
    assert!(!validator.is_valid(&json!({"linux": {"min": "one"}}))); // Wrong type for min
    assert!(!validator.is_valid(&json!({"linux": {}}))); // Missing required min field
}

/// Verifies FleetShape serde round-trip preserves values.
#[test]
fn test_fleet_shape_serde_roundtrip() {
    let shape = FleetShape::new()
        .with_linux(OsRequirement::new(1, Some(2)))
        .with_macos(OsRequirement::exact(1))
        .with_windows(OsRequirement::optional(1));

    let json = serde_json::to_string(&shape).expect("serialize");
    let deserialized: FleetShape = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(shape, deserialized);
}

/// Verifies FleetShape validates all OS requirement bounds.
#[test]
fn test_fleet_shape_validates_all_bounds() {
    // Valid shape
    let valid = FleetShape::new()
        .with_linux(OsRequirement::new(1, Some(2)))
        .with_macos(OsRequirement::exact(1));
    assert!(valid.validate_all_bounds().is_ok());

    // Invalid Linux bounds
    let invalid_linux = FleetShape::new().with_linux(OsRequirement::new(5, Some(2)));
    let result = invalid_linux.validate_all_bounds();
    assert!(matches!(
        result,
        Err(FleetConfigError::InvalidOsRequirementBounds {
            os: OperatingSystem::Linux,
            ..
        })
    ));

    // Invalid macOS bounds
    let invalid_macos = FleetShape::new().with_macos(OsRequirement::new(10, Some(5)));
    let result = invalid_macos.validate_all_bounds();
    assert!(matches!(
        result,
        Err(FleetConfigError::InvalidOsRequirementBounds {
            os: OperatingSystem::Macos,
            ..
        })
    ));

    // Invalid Windows bounds
    let invalid_windows = FleetShape::new().with_windows(OsRequirement::new(3, Some(1)));
    let result = invalid_windows.validate_all_bounds();
    assert!(matches!(
        result,
        Err(FleetConfigError::InvalidOsRequirementBounds {
            os: OperatingSystem::Windows,
            ..
        })
    ));
}

// =============================================================================
// LeaderPreference Tests
// =============================================================================

/// Verifies LeaderPreference JSON Schema accepts valid configurations.
#[test]
fn test_leader_preference_schema_accepts_valid() {
    let validator = compile_schema::<LeaderPreference>();

    // Empty (all optional)
    assert!(validator.is_valid(&json!({})));

    // OS only
    assert!(validator.is_valid(&json!({"os": "linux"})));
    assert!(validator.is_valid(&json!({"os": "macos"})));
    assert!(validator.is_valid(&json!({"os": "windows"})));

    // Host only
    assert!(validator.is_valid(&json!({"host": "my-host"})));

    // Both
    assert!(validator.is_valid(&json!({"os": "linux", "host": "linux-01"})));
}

/// Verifies LeaderPreference serde round-trip preserves values.
#[test]
fn test_leader_preference_serde_roundtrip() {
    let cases = [
        LeaderPreference::new(),
        LeaderPreference::new().with_os(OperatingSystem::Linux),
        LeaderPreference::new().with_host("my-host"),
        LeaderPreference::new().with_os(OperatingSystem::Macos).with_host("macos-01"),
    ];

    for pref in cases {
        let json = serde_json::to_string(&pref).expect("serialize");
        let deserialized: LeaderPreference = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(pref, deserialized);
    }
}

// =============================================================================
// FleetConfig Tests
// =============================================================================

/// Verifies FleetConfig JSON Schema accepts valid configurations.
#[test]
fn test_fleet_config_schema_accepts_valid() {
    let validator = compile_schema::<FleetConfig>();

    // Minimal single mode
    assert!(validator.is_valid(&json!({"mode": "single"})));

    // Multi-OS mode with shape
    assert!(validator.is_valid(&json!({
        "mode": "multiOs",
        "shape": {
            "linux": {"min": 1},
            "macos": {"min": 1}
        }
    })));

    // Full configuration
    assert!(validator.is_valid(&json!({
        "mode": "multiOs",
        "shape": {
            "linux": {"min": 1, "max": 2},
            "macos": {"min": 1}
        },
        "requiredHosts": ["linux-01"],
        "optionalHosts": ["windows-01"],
        "leader": {"os": "linux"}
    })));
}

/// Verifies FleetConfig serde round-trip preserves values.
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

    let json = serde_json::to_string(&config).expect("serialize");
    let deserialized: FleetConfig = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(config, deserialized);
}

/// Verifies FleetConfig validation rejects empty shape with MultiOs mode.
#[test]
fn test_fleet_config_validation_rejects_empty_shape_in_multi_os_mode() {
    let config = FleetConfig {
        mode: FleetMode::MultiOs,
        shape: FleetShape::new(), // Empty
        ..Default::default()
    };

    let result = config.validate_config();
    assert!(
        matches!(result, Err(FleetConfigError::EmptyShapeInMultiOsMode)),
        "MultiOs mode with empty shape should be rejected"
    );
}

/// Verifies FleetConfig validation accepts empty shape with Single mode.
#[test]
fn test_fleet_config_validation_accepts_empty_shape_in_single_mode() {
    let config = FleetConfig::single();
    assert!(
        config.validate_config().is_ok(),
        "Single mode with empty shape should be accepted"
    );
}

/// Verifies FleetConfig validation rejects invalid OS requirement bounds.
#[test]
fn test_fleet_config_validation_rejects_invalid_bounds() {
    let config =
        FleetConfig::multi_os(FleetShape::new().with_linux(OsRequirement::new(5, Some(2))));

    let result = config.validate_config();
    assert!(
        matches!(
            result,
            Err(FleetConfigError::InvalidOsRequirementBounds { .. })
        ),
        "Invalid bounds should be rejected"
    );
}

// =============================================================================
// AssignmentType Tests
// =============================================================================

/// Verifies AssignmentType JSON Schema accepts valid values.
#[test]
fn test_assignment_type_schema_accepts_valid() {
    let validator = compile_schema::<AssignmentType>();

    assert!(validator.is_valid(&json!("required")));
    assert!(validator.is_valid(&json!("shape")));
    assert!(validator.is_valid(&json!("optional")));
}

/// Verifies AssignmentType serde round-trip preserves values.
#[test]
fn test_assignment_type_serde_roundtrip() {
    for assignment in [
        AssignmentType::Required,
        AssignmentType::Shape,
        AssignmentType::Optional,
    ] {
        let json = serde_json::to_string(&assignment).expect("serialize");
        let deserialized: AssignmentType = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(assignment, deserialized);
    }
}

// =============================================================================
// HostAssignment Tests
// =============================================================================

/// Verifies HostAssignment JSON Schema accepts valid configurations.
#[test]
fn test_host_assignment_schema_accepts_valid() {
    let validator = compile_schema::<HostAssignment>();

    assert!(validator.is_valid(&json!({
        "name": "linux-01",
        "os": "linux",
        "assignment": "required"
    })));

    assert!(validator.is_valid(&json!({
        "name": "macos-builder",
        "os": "macos",
        "assignment": "shape"
    })));
}

/// Verifies HostAssignment serde round-trip preserves values.
#[test]
fn test_host_assignment_serde_roundtrip() {
    let assignment =
        HostAssignment::new("linux-01", OperatingSystem::Linux, AssignmentType::Required);

    let json = serde_json::to_string(&assignment).expect("serialize");
    let deserialized: HostAssignment = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(assignment, deserialized);
}

// =============================================================================
// FleetAssignment Tests
// =============================================================================

/// Verifies FleetAssignment JSON Schema accepts valid configurations.
#[test]
fn test_fleet_assignment_schema_accepts_valid() {
    let validator = compile_schema::<FleetAssignment>();

    // Leader only
    assert!(validator.is_valid(&json!({
        "leader": {
            "name": "linux-01",
            "os": "linux",
            "assignment": "required"
        }
    })));

    // Leader with followers
    assert!(validator.is_valid(&json!({
        "leader": {
            "name": "linux-01",
            "os": "linux",
            "assignment": "required"
        },
        "followers": [
            {
                "name": "macos-01",
                "os": "macos",
                "assignment": "shape"
            },
            {
                "name": "windows-01",
                "os": "windows",
                "assignment": "optional"
            }
        ]
    })));
}

/// Verifies FleetAssignment serde round-trip preserves values.
#[test]
fn test_fleet_assignment_serde_roundtrip() {
    let leader = HostAssignment::new("linux-01", OperatingSystem::Linux, AssignmentType::Required);
    let followers = vec![
        HostAssignment::new("macos-01", OperatingSystem::Macos, AssignmentType::Shape),
        HostAssignment::new(
            "windows-01",
            OperatingSystem::Windows,
            AssignmentType::Optional,
        ),
    ];
    let assignment = FleetAssignment::with_followers(leader, followers);

    let json = serde_json::to_string(&assignment).expect("serialize");
    let deserialized: FleetAssignment = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(assignment, deserialized);
}

// =============================================================================
// FleetRequirementsError Tests
// =============================================================================

/// Verifies FleetRequirementsError JSON Schema accepts valid configurations.
#[test]
fn test_fleet_requirements_error_schema_accepts_valid() {
    let validator = compile_schema::<FleetRequirementsError>();

    // Minimal
    assert!(validator.is_valid(&json!({"unmet": []})));

    // With unmet requirements
    assert!(validator.is_valid(&json!({
        "unmet": [
            {"requirement": "linux >= 2", "reason": "only 1 Linux host available"}
        ]
    })));

    // Full
    assert!(validator.is_valid(&json!({
        "unmet": [
            {"requirement": "linux >= 2", "reason": "only 1 Linux host available"}
        ],
        "unavailableHosts": ["linux-02"],
        "availableHosts": ["linux-01", "macos-01"]
    })));
}

/// Verifies FleetRequirementsError serde round-trip preserves values.
#[test]
fn test_fleet_requirements_error_serde_roundtrip() {
    let mut error = FleetRequirementsError::new();
    error.add_unmet("linux >= 2", "only 1 Linux host available");
    error.add_unavailable_host("linux-02");
    error.add_available_host("linux-01");

    let json = serde_json::to_string(&error).expect("serialize");
    let deserialized: FleetRequirementsError = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(error, deserialized);
}

/// Verifies UnmetRequirement serde round-trip preserves values.
#[test]
fn test_unmet_requirement_serde_roundtrip() {
    let req = UnmetRequirement {
        requirement: "macos >= 1".to_string(),
        reason: "no macOS hosts in fleet".to_string(),
    };

    let json = serde_json::to_string(&req).expect("serialize");
    let deserialized: UnmetRequirement = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(req, deserialized);
}

// =============================================================================
// Complex Scenario Tests
// =============================================================================

/// Tests a realistic multi-OS fleet configuration scenario.
#[test]
fn test_realistic_multi_os_config() {
    let config = FleetConfig::multi_os(
        FleetShape::new()
            .with_linux(OsRequirement::new(1, Some(3)))
            .with_macos(OsRequirement::exact(1))
            .with_windows(OsRequirement::optional(1)),
    )
    .with_required_hosts(vec!["linux-builder-01".to_string()])
    .with_optional_hosts(vec!["windows-ci-01".to_string()])
    .with_leader(
        LeaderPreference::new()
            .with_os(OperatingSystem::Linux)
            .with_host("linux-builder-01"),
    );

    // Validation passes
    assert!(config.validate_config().is_ok());

    // Serialize to JSON
    let json = serde_json::to_string_pretty(&config).expect("serialize");
    // Note: JSON output for verification (visible in test logs on failure)
    let _ = &json;

    // Parse back
    let parsed: FleetConfig = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(config, parsed);

    // Validate JSON against schema
    let validator = compile_schema::<FleetConfig>();
    let json_value: Value = serde_json::from_str(&json).expect("to value");
    assert!(validator.is_valid(&json_value));
}

/// Tests a realistic fleet assignment result.
#[test]
fn test_realistic_fleet_assignment() {
    let assignment = FleetAssignment::with_followers(
        HostAssignment::new(
            "linux-builder-01",
            OperatingSystem::Linux,
            AssignmentType::Required,
        ),
        vec![
            HostAssignment::new(
                "linux-runner-02",
                OperatingSystem::Linux,
                AssignmentType::Shape,
            ),
            HostAssignment::new("macos-arm64", OperatingSystem::Macos, AssignmentType::Shape),
            HostAssignment::new(
                "windows-ci-01",
                OperatingSystem::Windows,
                AssignmentType::Optional,
            ),
        ],
    );

    // Check host counts
    assert_eq!(assignment.total_hosts(), 4);

    let by_os = assignment.hosts_by_os();
    assert_eq!(by_os.get(OperatingSystem::Linux).len(), 2);
    assert_eq!(by_os.get(OperatingSystem::Macos).len(), 1);
    assert_eq!(by_os.get(OperatingSystem::Windows).len(), 1);

    // Serialize and validate
    let json = serde_json::to_string_pretty(&assignment).expect("serialize");

    let validator = compile_schema::<FleetAssignment>();
    let json_value: Value = serde_json::from_str(&json).expect("to value");
    assert!(validator.is_valid(&json_value));
}

/// Tests error reporting for unmet requirements.
#[test]
fn test_realistic_requirements_error() {
    let mut error = FleetRequirementsError::new();
    error.add_unmet(
        "linux >= 2",
        "Fleet requires at least 2 Linux hosts but only 1 is available",
    );
    error.add_unmet(
        "macos >= 1",
        "Fleet requires at least 1 macOS host but none are available",
    );
    error.add_unavailable_host("linux-builder-02");
    error.add_unavailable_host("macos-arm64");
    error.add_available_host("linux-builder-01");
    error.add_available_host("windows-ci-01");

    assert!(error.has_errors());
    assert_eq!(error.unmet.len(), 2);
    assert_eq!(error.unavailable_hosts.len(), 2);
    assert_eq!(error.available_hosts.len(), 2);

    // Serialize and validate
    let json = serde_json::to_string_pretty(&error).expect("serialize");

    let validator = compile_schema::<FleetRequirementsError>();
    let json_value: Value = serde_json::from_str(&json).expect("to value");
    assert!(validator.is_valid(&json_value));
}

// =============================================================================
// Edge Case Tests
// =============================================================================

/// Tests zero requirements (optional hosts only).
#[test]
fn test_zero_min_requirements() {
    let shape = FleetShape::new()
        .with_linux(OsRequirement::optional(2))
        .with_macos(OsRequirement::optional(1));

    assert!(shape.validate_all_bounds().is_ok());

    // All counts should satisfy min=0
    assert!(shape.linux.as_ref().unwrap().is_satisfied_by(0));
    assert!(shape.linux.as_ref().unwrap().is_satisfied_by(1));
    assert!(shape.linux.as_ref().unwrap().is_satisfied_by(2));
    assert!(!shape.linux.as_ref().unwrap().is_satisfied_by(3)); // Exceeds max
}

/// Tests unlimited max requirements.
#[test]
fn test_unlimited_max_requirements() {
    let req = OsRequirement::at_least(2);

    assert!(req.validate_bounds().is_ok());
    assert!(!req.is_satisfied_by(0));
    assert!(!req.is_satisfied_by(1));
    assert!(req.is_satisfied_by(2));
    assert!(req.is_satisfied_by(100));
    assert!(req.is_satisfied_by(u32::MAX));
}

/// Tests exact count requirements.
#[test]
fn test_exact_count_requirements() {
    let req = OsRequirement::exact(3);

    assert!(req.validate_bounds().is_ok());
    assert!(!req.is_satisfied_by(0));
    assert!(!req.is_satisfied_by(2));
    assert!(req.is_satisfied_by(3));
    assert!(!req.is_satisfied_by(4));
}

/// Tests empty fleet assignment (leader only).
#[test]
fn test_leader_only_assignment() {
    let leader = HostAssignment::new(
        "solo-host",
        OperatingSystem::Linux,
        AssignmentType::Required,
    );
    let assignment = FleetAssignment::leader_only(leader);

    assert_eq!(assignment.total_hosts(), 1);
    assert!(assignment.followers.is_empty());

    let by_os = assignment.hosts_by_os();
    assert_eq!(by_os.get(OperatingSystem::Linux).len(), 1);
    assert!(by_os.get(OperatingSystem::Macos).is_empty());
    assert!(by_os.get(OperatingSystem::Windows).is_empty());
}

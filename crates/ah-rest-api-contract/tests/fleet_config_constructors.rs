// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `FleetConfig` constructors give the fleet mode their names promise
//! (`specs/Multi-OS-Testing.md`): `FleetConfig::multi_os` a multi-OS fleet,
//! which then needs a non-empty shape, and `FleetConfig::single` a
//! single-host fleet, which needs none.
//!
//! No test doubles: the constructors and `FleetConfig::validate_config` are
//! pure.
//!
//! @tag ah-rest-api-contract
//! @spec specs/Multi-OS-Testing.md

use ah_rest_api_contract::{FleetConfig, FleetConfigError, FleetMode, FleetShape, OsRequirement};
use serde_json::json;

/// Kills `delete field mode from struct Self expression in
/// FleetConfig::multi_os` (which would leave the fleet in the default,
/// single-host mode).
#[test]
fn a_multi_os_config_is_in_multi_os_mode_and_needs_a_shape() {
    let shape = FleetShape::new().with_linux(OsRequirement::exact(2));
    let config = FleetConfig::multi_os(shape.clone());
    assert_eq!(config.mode, FleetMode::MultiOs);
    assert_eq!(config.shape, shape);
    assert_eq!(
        serde_json::to_value(&config).expect("serialize")["mode"],
        json!("multiOs")
    );
    assert!(config.validate_config().is_ok(), "{config:?}");

    let unshaped = FleetConfig::multi_os(FleetShape::new());
    assert!(
        matches!(
            unshaped.validate_config(),
            Err(FleetConfigError::EmptyShapeInMultiOsMode)
        ),
        "a multi-OS fleet without a shape is refused: {unshaped:?}"
    );
}

/// `FleetConfig::single` is a single-host fleet with no shape, which is valid
/// as it is. (Deleting its `mode` field is an equivalent mutant: the default
/// mode is `Single`.)
#[test]
fn a_single_config_is_in_single_mode_and_needs_no_shape() {
    let config = FleetConfig::single();
    assert_eq!(config.mode, FleetMode::Single);
    assert!(config.shape.is_empty(), "{config:?}");
    assert_eq!(
        serde_json::to_value(&config).expect("serialize")["mode"],
        json!("single")
    );
    assert!(config.validate_config().is_ok(), "{config:?}");
}

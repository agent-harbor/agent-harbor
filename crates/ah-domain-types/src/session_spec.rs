// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Minimal [`SessionSpec`] type used by the placement matcher (M8.f).
//!
//! Per [Executor Enrollment §6.8 "Placement matching"], a launch
//! request carries a `required_features` list that the scheduler uses
//! to filter candidate executors. The full session spec (workspace,
//! agent, runtime, …) is currently spread across several legacy
//! request types (e.g. `ah-rest-api-contract::*Request` shapes); this
//! module ships the *minimum* shared spec needed to type the M8.f
//! matcher API and the `placement-dryrun` REST surface.
//!
//! **Partial-by-design**: a follow-up milestone (after M8.g) will
//! consolidate the full `SessionSpec` surface here once the LaunchSession
//! RPC payload (Executor-Enrollment §6.3) is materialized as a typed
//! struct. M8.f only requires `required_features` to exist somewhere
//! shared, so the matcher's input shape can be expressed.
//!
//! [Executor Enrollment §6.8 "Placement matching"]: ../../../../specs/Public/Executor-Enrollment.md

use serde::{Deserialize, Serialize};

use crate::executor_features::RequiredFeature;

/// Capability-aware session specification (M8.f partial).
///
/// Carries the `required_features` list that the placement matcher
/// (`ah-local-db::placement::ExecutorPlacementMatcher`) consumes when
/// filtering candidate executors. Future milestones will extend this
/// type with the rest of the launch-session payload (workspace,
/// agent choice, runtime, fleet shape, …); M8.f only ships the
/// matcher-facing field so the placement API can be typed end-to-end.
///
/// All fields use `#[serde(default)]` so callers that pre-date M8.f
/// (and therefore don't emit the field on the wire) deserialize
/// successfully with an empty `required_features` list — i.e. "any
/// healthy executor will do".
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionSpec {
    /// Capability requirements the candidate executor must satisfy.
    ///
    /// Each entry is a [`RequiredFeature`] (name + version range +
    /// attribute constraints + optional scope). The matcher rejects
    /// any executor that fails to satisfy ALL entries; an empty list
    /// is the identity filter (every healthy executor is a candidate).
    #[serde(default)]
    pub required_features: Vec<RequiredFeature>,
}

impl SessionSpec {
    /// Create an empty spec (no capability requirements).
    pub fn new() -> Self {
        Self::default()
    }

    /// Builder-style setter for [`Self::required_features`].
    pub fn with_required_features(mut self, required_features: Vec<RequiredFeature>) -> Self {
        self.required_features = required_features;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor_features::FeatureName;

    fn sample_required() -> RequiredFeature {
        RequiredFeature {
            name: FeatureName::new("browser.automation").unwrap(),
            version_req: semver::VersionReq::parse(">=1.0").unwrap(),
            attribute_constraints: vec![],
            scope_required: None,
        }
    }

    #[test]
    fn default_is_empty() {
        let spec = SessionSpec::default();
        assert!(spec.required_features.is_empty());
    }

    #[test]
    fn with_required_features_sets_field() {
        let spec = SessionSpec::new().with_required_features(vec![sample_required()]);
        assert_eq!(spec.required_features.len(), 1);
        assert_eq!(
            spec.required_features[0].name.as_str(),
            "browser.automation"
        );
    }

    #[test]
    fn serde_roundtrip_with_features() {
        let spec = SessionSpec::new().with_required_features(vec![sample_required()]);
        let json = serde_json::to_string(&spec).unwrap();
        let decoded: SessionSpec = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, spec);
    }

    /// Backward compatibility: a JSON payload without
    /// `required_features` deserializes to an empty spec (the
    /// `#[serde(default)]` attribute on the field).
    #[test]
    fn serde_missing_required_features_defaults_to_empty() {
        let decoded: SessionSpec = serde_json::from_str("{}").unwrap();
        assert!(decoded.required_features.is_empty());
    }
}

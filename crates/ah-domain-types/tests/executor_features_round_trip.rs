// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Public-surface integration tests for the M8.a capability advertisement
//! data model. These exercises run *outside* the `ah-domain-types`
//! crate, so they double as proof that the module's re-exports and
//! visibility are correct (a regression would surface as a compile
//! error here even if the in-crate unit tests still pass).
//!
//! Covers all five M8.a verification entries:
//!   * `feature_descriptor_serde_json_round_trip`
//!   * `feature_descriptor_serde_postcard_round_trip`
//!   * `feature_set_hash_deterministic`
//!   * `feature_name_validation`
//!   * `required_feature_matches`

use std::collections::BTreeMap;

use ah_domain_types::executor_features::canonical;
use ah_domain_types::{
    AttributeConstraint, FeatureDescriptor, FeatureHealth, FeatureName, FeatureNameError,
    FeatureScope, RequiredFeature, feature_set_hash,
};
use serde_json::json;

fn sample_descriptor() -> FeatureDescriptor {
    let mut attrs = BTreeMap::new();
    attrs.insert("engines".to_string(), json!(["chromium", "firefox"]));
    attrs.insert("headed".to_string(), json!(true));
    attrs.insert("cdp_screencast".to_string(), json!(false));
    FeatureDescriptor {
        name: FeatureName::new("browser.automation").unwrap(),
        version: "1.2.0".to_string(),
        attributes: attrs,
        scope: FeatureScope::SystemWide,
        health: FeatureHealth::Available,
    }
}

#[test]
fn feature_name_validation() {
    assert_eq!(FeatureName::new(""), Err(FeatureNameError::Empty));
    assert_eq!(
        FeatureName::new("nogroup"),
        Err(FeatureNameError::MissingGroup)
    );
    assert_eq!(
        FeatureName::new("invalid spaces"),
        Err(FeatureNameError::MissingGroup),
        "no `.` separator → MissingGroup is reported first"
    );
    assert_eq!(
        FeatureName::new("bad.name with spaces"),
        Err(FeatureNameError::InvalidChars)
    );

    let ok = FeatureName::new("browser.automation").expect("valid name");
    assert_eq!(ok.as_str(), "browser.automation");
    assert_eq!(ok.group(), "browser");
    assert_eq!(ok.name(), "automation");
}

#[test]
fn feature_descriptor_serde_json_round_trip() {
    // Every scope and health variant is exercised, per the M8.a verifier.
    let variants: Vec<(FeatureScope, FeatureHealth)> = vec![
        (FeatureScope::SystemWide, FeatureHealth::Available),
        (
            FeatureScope::PerSessionAccount { max_concurrent: 3 },
            FeatureHealth::Degraded {
                reason: "browser engine missing headless mode".to_string(),
            },
        ),
        (
            FeatureScope::Singleton,
            FeatureHealth::Unavailable {
                reason: "RustDesk socket missing".to_string(),
            },
        ),
    ];

    for (scope, health) in variants {
        let mut descriptor = sample_descriptor();
        descriptor.scope = scope;
        descriptor.health = health;

        let encoded = serde_json::to_string(&descriptor).expect("encode");
        let decoded: FeatureDescriptor = serde_json::from_str(&encoded).expect("decode");
        assert_eq!(decoded, descriptor);

        // Byte-identity on a second encode: BTreeMap order is stable.
        let reencoded = serde_json::to_string(&decoded).expect("re-encode");
        assert_eq!(reencoded, encoded, "JSON encoding must be byte-stable");
    }
}

#[test]
fn feature_descriptor_serde_postcard_round_trip() {
    let descriptor = sample_descriptor();
    let bytes = postcard::to_allocvec(&descriptor).expect("postcard encode");
    let decoded: FeatureDescriptor = postcard::from_bytes(&bytes).expect("postcard decode");
    assert_eq!(decoded, descriptor);

    // Exercise the remaining scope/health variants too.
    let variants: Vec<(FeatureScope, FeatureHealth)> = vec![
        (
            FeatureScope::PerSessionAccount { max_concurrent: 5 },
            FeatureHealth::Degraded {
                reason: "limited backend".to_string(),
            },
        ),
        (
            FeatureScope::Singleton,
            FeatureHealth::Unavailable {
                reason: "service crashed".to_string(),
            },
        ),
    ];
    for (scope, health) in variants {
        let mut descriptor = sample_descriptor();
        descriptor.scope = scope;
        descriptor.health = health;
        let bytes = postcard::to_allocvec(&descriptor).expect("postcard encode");
        let decoded: FeatureDescriptor = postcard::from_bytes(&bytes).expect("postcard decode");
        assert_eq!(decoded, descriptor);
    }
}

#[test]
fn feature_set_hash_deterministic() {
    let a = sample_descriptor();
    let mut b = sample_descriptor();
    b.name = FeatureName::new("vm.kvm").unwrap();
    b.attributes.clear();
    b.attributes.insert("kernel_min".to_string(), json!("5.10"));
    b.attributes.insert("nested_virt".to_string(), json!(true));

    let h_forward = feature_set_hash(&[a.clone(), b.clone()]);
    let h_reverse = feature_set_hash(&[b.clone(), a.clone()]);
    assert_eq!(h_forward, h_reverse, "order independent");

    // Same descriptors but with attribute keys inserted in a different
    // order produce the same hash (BTreeMap stores them canonically;
    // the hash digests them in sorted order regardless).
    let mut b_alt = sample_descriptor();
    b_alt.name = FeatureName::new("vm.kvm").unwrap();
    b_alt.attributes.clear();
    b_alt.attributes.insert("nested_virt".to_string(), json!(true));
    b_alt.attributes.insert("kernel_min".to_string(), json!("5.10"));
    let h_alt = feature_set_hash(&[a, b_alt]);
    assert_eq!(h_forward, h_alt, "attribute key order independent");
}

#[test]
fn required_feature_matches() {
    let descriptor = sample_descriptor();

    let req_ok = RequiredFeature {
        name: FeatureName::new("browser.automation").unwrap(),
        version_req: semver::VersionReq::parse(">=1.0").unwrap(),
        attribute_constraints: vec![AttributeConstraint::Contains {
            key: "engines".to_string(),
            value: json!("chromium"),
        }],
        scope_required: None,
    };
    assert!(req_ok.matches(&descriptor));

    let req_missing_engine = RequiredFeature {
        name: FeatureName::new("browser.automation").unwrap(),
        version_req: semver::VersionReq::parse(">=1.0").unwrap(),
        attribute_constraints: vec![AttributeConstraint::Contains {
            key: "engines".to_string(),
            value: json!("webkit"),
        }],
        scope_required: None,
    };
    assert!(!req_missing_engine.matches(&descriptor));

    let req_wrong_version = RequiredFeature {
        name: FeatureName::new("browser.automation").unwrap(),
        version_req: semver::VersionReq::parse(">=2.0").unwrap(),
        attribute_constraints: vec![],
        scope_required: None,
    };
    assert!(!req_wrong_version.matches(&descriptor));
}

#[test]
fn canonical_catalog_exposes_documented_names() {
    let names: Vec<&str> = canonical::all().iter().map(|n| n.as_str()).collect();
    assert_eq!(names.len(), 28);
    // Spot-check a handful of the catalog entries spanning groups.
    assert!(names.contains(&"browser.automation"));
    assert!(names.contains(&"desktop.rustdesk"));
    assert!(names.contains(&"vm.kvm"));
    assert!(names.contains(&"container.docker"));
    assert!(names.contains(&"gpu.cuda"));
    assert!(names.contains(&"messaging.imessage"));
    assert!(names.contains(&"crypto.tpm2"));
    assert!(names.contains(&"network.egress_public"));
    assert!(names.contains(&"os.linux"));
    assert!(names.contains(&"operations.program"));
    assert!(names.contains(&"sessions.resume"));
    assert!(names.contains(&"sessions.prompt_snapshot"));
}

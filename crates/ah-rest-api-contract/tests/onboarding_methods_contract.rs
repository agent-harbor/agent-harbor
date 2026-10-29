// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Contract tests for `onboardingMethods` on `LoginCapabilitiesResponse`
//! (`specs/Account-Onboarding.md` §"The descriptor extension" and
//! §"Resilience", milestone OB1).
//!
//! The descriptor is consumed by clients older and newer than the server, so
//! the wire shape must degrade rather than fail: an older server omits the
//! list, a newer one may name a method kind this build does not know.
//!
//! @tag ah-rest-api-contract

use ah_rest_api_contract::{
    LoginCapabilitiesResponse, OnboardingCredentialKind, OnboardingCustody, OnboardingMethodKind,
};
use serde_json::json;

/// A descriptor as a pre-OB1 server sends it: no `onboardingMethods`.
fn legacy_descriptor() -> serde_json::Value {
    json!({
        "provider": "claude",
        "displayName": "Claude",
        "keepSignedIn": { "available": true },
        "issuedToken": { "available": true, "recommended": true },
        "defaultAutonomy": "plus_email"
    })
}

#[test]
fn absent_onboarding_methods_reads_as_empty() {
    let caps: LoginCapabilitiesResponse =
        serde_json::from_value(legacy_descriptor()).expect("legacy descriptor parses");
    assert!(caps.onboarding_methods.is_empty());
    // And an empty list is not emitted, so an older client sees the old shape.
    let back = serde_json::to_value(&caps).expect("serialize");
    assert!(back.get("onboardingMethods").is_none());
}

#[test]
fn minimax_key_and_group_round_trips_in_camel_case() {
    let mut wire = legacy_descriptor();
    wire["provider"] = json!("minimax");
    wire["onboardingMethods"] = json!([{
        "kind": "api_key",
        "credentialKind": "static-key",
        "custody": "shared",
        "preferred": true,
        "label": "API key",
        "helpUrl": "https://platform.minimax.io",
        "fields": [
            { "name": "api_key", "label": "API key", "required": true, "secret": true },
            { "name": "group_id", "label": "Group ID", "required": true, "secret": false,
              "helpUrl": "https://platform.minimax.io" }
        ]
    }]);
    let caps: LoginCapabilitiesResponse =
        serde_json::from_value(wire.clone()).expect("descriptor parses");
    let m = &caps.onboarding_methods[0];
    assert_eq!(m.kind, OnboardingMethodKind::ApiKey);
    assert_eq!(m.credential_kind, OnboardingCredentialKind::StaticKey);
    assert_eq!(m.custody, OnboardingCustody::Shared);
    assert_eq!(m.fields[1].name, "group_id");
    assert!(!m.fields[1].secret);
    assert_eq!(serde_json::to_value(&caps).expect("serialize"), wire);
}

#[test]
fn unknown_method_kind_degrades_to_unsupported() {
    let mut wire = legacy_descriptor();
    wire["onboardingMethods"] = json!([{
        "kind": "quantum_handshake",
        "credentialKind": "rotating-token",
        "custody": "executor-scoped",
        "label": "Something newer"
    }]);
    let caps: LoginCapabilitiesResponse =
        serde_json::from_value(wire).expect("an unknown method kind must not fail the descriptor");
    let m = &caps.onboarding_methods[0];
    assert_eq!(m.kind, OnboardingMethodKind::Unsupported);
    assert!(!m.preferred, "preferred defaults to false");
    assert!(m.fields.is_empty(), "fields default to empty");
}

#[test]
fn credential_kind_spelling_matches_ah_credentials() {
    // `ah_credentials::CredentialKind` serializes kebab-case; the mirror must
    // agree so a stored kind and a descriptor kind compare as strings.
    for (kind, spelled) in [
        (OnboardingCredentialKind::StaticKey, "static-key"),
        (
            OnboardingCredentialKind::LongLivedIssuedToken,
            "long-lived-issued-token",
        ),
        (OnboardingCredentialKind::RotatingToken, "rotating-token"),
        (OnboardingCredentialKind::BrowserSession, "browser-session"),
    ] {
        assert_eq!(
            serde_json::to_value(kind).expect("serialize"),
            json!(spelled)
        );
    }
}

#[test]
fn method_choice_is_wanted_then_preferred_then_first() {
    let mut wire = legacy_descriptor();
    wire["onboardingMethods"] = json!([
        {"kind": "browser_session", "credentialKind": "browser-session",
         "custody": "executor-scoped", "label": "Browser sign-in"},
        {"kind": "setup_token", "credentialKind": "long-lived-issued-token",
         "custody": "shared", "preferred": true, "label": "setup-token"},
        {"kind": "quantum_handshake", "credentialKind": "rotating-token",
         "custody": "executor-scoped", "label": "Something newer"}
    ]);
    let caps: LoginCapabilitiesResponse = serde_json::from_value(wire).expect("parses");
    let kind = |wanted| caps.onboarding_method(wanted).map(|method| method.kind);
    assert_eq!(
        kind(None),
        Some(OnboardingMethodKind::SetupToken),
        "the preferred one"
    );
    assert_eq!(
        kind(Some("browser-session")),
        Some(OnboardingMethodKind::BrowserSession)
    );
    assert_eq!(
        kind(Some("browser_session")),
        Some(OnboardingMethodKind::BrowserSession)
    );
    assert_eq!(kind(Some("api-key")), None, "not offered");
    assert_eq!(
        kind(Some("unsupported")),
        None,
        "an unknown kind is never chosen by name"
    );
    let mut none_preferred = caps.clone();
    for method in &mut none_preferred.onboarding_methods {
        method.preferred = false;
    }
    assert_eq!(
        none_preferred.onboarding_method(None).map(|method| method.kind),
        Some(OnboardingMethodKind::BrowserSession),
        "the first when none is preferred"
    );
}

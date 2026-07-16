// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Base-URL and custom-domain configuration (Session-Sharing **M5**).
//!
//! These exercise the permalink origin resolution and fail-closed boot
//! validation that gate minting (M6): a link cannot be minted without a
//! correct, validated origin, and a misconfigured deployment never hands out a
//! link that resolves to `localhost`.
//!
//! References:
//! - specs/Public/Session-Sharing.md §"Custom Domains and Permalink Base URL"
//! - specs/Public/Session-Sharing.md §"Permalink and Token Model"
//! - specs/Public/Session-Sharing.milestones.org M5
//!
//! @tag session-sharing base-url

use ah_rest_api_contract::sharing::{
    MintCheck, ShareOriginError, ShareScope, SharingConfig, check_mint, resolve_origins,
    validate_boot,
};

const SESSION_ID: &str = "01J8ZQ7YF5EXAMPLESESSION0";
const TOKEN: &str = "st_capability_token_abc123";
const LOCAL_PORT: u16 = 8080;

/// A minted permalink uses the configured `service-base-url` (or the
/// `sharing.share-base-url` override) as its origin, not a hard-coded host.
#[test]
fn test_permalink_origin_from_service_base_url() {
    // Configured app origin: the permalink is minted against it.
    let origins = resolve_origins(Some("https://ah.example.com"), None, LOCAL_PORT).unwrap();
    let link = origins.permalink(SESSION_ID, TOKEN);
    assert_eq!(
        link,
        format!("https://ah.example.com/s/{SESSION_ID}?st={TOKEN}")
    );
    // The origin is honored — no hard-coded loopback host leaks in.
    assert!(!link.contains("127.0.0.1"), "must not hard-code loopback");
    assert!(!link.contains("localhost"), "must not hard-code localhost");

    // A different configured origin yields a different permalink origin.
    let other = resolve_origins(Some("https://ah.other-org.net"), None, LOCAL_PORT).unwrap();
    assert!(other.permalink(SESSION_ID, TOKEN).starts_with("https://ah.other-org.net/s/"));

    // The `share-base-url` override is honored for minting.
    let overridden = resolve_origins(
        Some("https://ah.example.com"),
        Some("https://share.example.com"),
        LOCAL_PORT,
    )
    .unwrap();
    assert_eq!(
        overridden.permalink(SESSION_ID, TOKEN),
        format!("https://share.example.com/s/{SESSION_ID}?st={TOKEN}")
    );

    // Local single-user mode: origin defaults to the loopback base.
    let local = resolve_origins(None, None, LOCAL_PORT).unwrap();
    assert_eq!(
        local.permalink(SESSION_ID, TOKEN),
        format!("http://127.0.0.1:{LOCAL_PORT}/s/{SESSION_ID}?st={TOKEN}")
    );
}

/// With `sharing.share-base-url` set, links are minted against the dedicated
/// share origin while the app origin is unchanged.
#[test]
fn test_share_base_url_override_distinct_from_app_origin() {
    let app = "https://ah.example.com";
    let share = "https://share.example.com";
    let origins = resolve_origins(Some(app), Some(share), LOCAL_PORT).unwrap();

    // App origin is unchanged by the override.
    assert_eq!(origins.app_origin().as_str(), app);
    // Links are minted against the dedicated share origin.
    assert_eq!(origins.share_origin().as_str(), share);
    assert!(origins.has_share_override());

    let link = origins.permalink(SESSION_ID, TOKEN);
    assert!(link.starts_with("https://share.example.com/s/"));
    // The app origin's host never appears in a minted link when overridden.
    assert!(
        !link.contains("ah.example.com"),
        "override must not fall back to the app origin"
    );

    // Without the override, the share origin equals the app origin.
    let no_override = resolve_origins(Some(app), None, LOCAL_PORT).unwrap();
    assert!(!no_override.has_share_override());
    assert_eq!(no_override.share_origin().as_str(), app);
    assert_eq!(no_override.app_origin().as_str(), app);
}

/// The server fails closed at boot on a malformed origin and refuses to mint a
/// non-loopback externally-scoped link over http; a loopback origin warns.
#[test]
fn test_boot_rejects_plaintext_or_malformed_share_origin() {
    // (a) Malformed service-base-url → boot fails closed.
    let malformed = validate_boot(
        Some("not a valid origin"),
        &SharingConfig::default(),
        LOCAL_PORT,
    );
    assert!(
        matches!(malformed, Err(ShareOriginError::Malformed { .. })),
        "malformed origin must fail closed, got {malformed:?}"
    );

    // A malformed share-base-url is likewise rejected.
    let bad_share = SharingConfig {
        share_base_url: Some("ftp://share.example.com".to_string()),
        ..SharingConfig::default()
    };
    assert!(matches!(
        validate_boot(Some("https://ah.example.com"), &bad_share, LOCAL_PORT),
        Err(ShareOriginError::Malformed { .. })
    ));

    // (b) A non-loopback external link over plaintext http is refused.
    let plaintext_external = SharingConfig {
        max_scope: Some(ShareScope::AnyoneWithLink),
        ..SharingConfig::default()
    };
    let refused = validate_boot(
        Some("http://ah.example.com"),
        &plaintext_external,
        LOCAL_PORT,
    );
    assert!(
        matches!(
            refused,
            Err(ShareOriginError::PlaintextExternalOrigin { .. })
        ),
        "non-loopback external over http must fail closed, got {refused:?}"
    );

    // With no explicit max-scope, the strict fail-closed interpretation still
    // refuses a non-loopback plaintext origin (could later mint anyone_with_link).
    assert!(matches!(
        validate_boot(
            Some("http://ah.example.com"),
            &SharingConfig::default(),
            LOCAL_PORT
        ),
        Err(ShareOriginError::PlaintextExternalOrigin { .. })
    ));

    // (c) A loopback origin with an external ceiling boots, but warns.
    let local_external = SharingConfig {
        max_scope: Some(ShareScope::AnyoneWithLink),
        ..SharingConfig::default()
    };
    let report = validate_boot(None, &local_external, LOCAL_PORT)
        .expect("loopback origin must boot (with a warning)");
    assert!(
        !report.warnings.is_empty(),
        "an externally-scoped link against a loopback origin must warn"
    );
    assert!(report.warnings.iter().any(|w| w.contains("loopback")));

    // A non-loopback TLS origin with an external ceiling boots cleanly.
    let https_external = SharingConfig {
        max_scope: Some(ShareScope::AnyoneWithLink),
        ..SharingConfig::default()
    };
    let clean = validate_boot(Some("https://ah.example.com"), &https_external, LOCAL_PORT)
        .expect("https non-loopback origin must boot");
    assert!(clean.warnings.is_empty(), "clean config must not warn");

    // An internal-only ceiling (org_members) does not require TLS: a
    // non-loopback plaintext origin boots without minting an external link.
    let internal = SharingConfig {
        max_scope: Some(ShareScope::OrgMembers),
        ..SharingConfig::default()
    };
    let internal_report = validate_boot(Some("http://ah.example.com"), &internal, LOCAL_PORT)
        .expect("org_members-only ceiling does not require TLS");
    assert!(internal_report.warnings.is_empty());

    // Direct per-mint check parity: org_members ok, external over plaintext denied.
    let origins = resolve_origins(Some("http://ah.example.com"), None, LOCAL_PORT).unwrap();
    assert_eq!(
        check_mint(origins.share_origin(), ShareScope::OrgMembers).unwrap(),
        MintCheck::Ok
    );
    assert!(matches!(
        check_mint(origins.share_origin(), ShareScope::SignedIn),
        Err(ShareOriginError::PlaintextExternalOrigin { .. })
    ));
}

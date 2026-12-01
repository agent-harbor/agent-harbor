// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX9 — paid-Extension manifest `[pricing]` sku parse/validate + the injectable
//! `EntitlementSource` decision mapping (fail-closed).

use ah_extensions::{
    EntitlementDecision, EntitlementSource, Extension, ExtensionError, InMemoryEntitlementSource,
    enforce_entitlement,
};

/// A paid Extension declares `[pricing]` with a non-empty `sku`; a free Extension omits
/// the table entirely (`paid_sku() == None`).
#[test]
fn verify_paid_manifest_sku_parses_and_validates() {
    // Paid: a skills-only Extension that additionally declares a price SKU.
    let paid = Extension::from_str(
        "name = \"figma-pro\"\nversion = \"1.0.0\"\ndescription = \"paid figma\"\n\n\
         [pricing]\nsku = \"extra-figma-pro\"\n\n\
         [[skills]]\npath = \"skills/figma.md\"\n",
    )
    .expect("a manifest with [pricing] sku parses");
    assert_eq!(paid.paid_sku(), Some("extra-figma-pro"));
    assert_eq!(paid.manifest.paid_sku(), Some("extra-figma-pro"));

    // Free: no [pricing] ⇒ no sku.
    let free = Extension::from_str(
        "name = \"free\"\nversion = \"1.0.0\"\ndescription = \"free\"\n\n\
         [[skills]]\npath = \"skills/free.md\"\n",
    )
    .expect("a free manifest parses");
    assert_eq!(free.paid_sku(), None);

    // An empty sku is rejected at validate time (fail-closed at the earliest
    // point — a paid declaration with no catalog key is meaningless).
    let empty = Extension::from_str(
        "name = \"bad\"\nversion = \"1.0.0\"\ndescription = \"bad\"\n\n\
         [pricing]\nsku = \"\"\n",
    )
    .expect_err("an empty [pricing] sku must be rejected");
    assert!(
        matches!(empty, ExtensionError::Validation(_)),
        "empty sku is a validation error: {empty:?}"
    );

    // An unknown field under [pricing] is rejected (deny_unknown_fields).
    let unknown = Extension::from_str(
        "name = \"bad\"\nversion = \"1.0.0\"\ndescription = \"bad\"\n\n\
         [pricing]\nsku = \"x\"\nprice = 9.99\n",
    )
    .expect_err("an unknown [pricing] field must be rejected");
    assert!(
        matches!(unknown, ExtensionError::Parse(_)),
        "unknown pricing field is a parse error: {unknown:?}"
    );
}

/// The `EntitlementSource` decision mapping is fail-closed: Entitled proceeds;
/// NotEntitled, Unknown, a missing org, and a transport error all refuse.
#[test]
fn verify_entitlement_decision_mapping_fail_closed() {
    let source = InMemoryEntitlementSource::new().grant("acme", "extra-figma-pro").with_unknown(
        "acme",
        "extra-flaky",
        "snapshot stale",
    );

    // Entitled ⇒ Ok.
    assert!(enforce_entitlement(&source, Some("acme"), "figma-pro", "extra-figma-pro").is_ok());
    assert_eq!(
        source.is_entitled("acme", "extra-figma-pro").unwrap(),
        EntitlementDecision::Entitled
    );

    // NotEntitled ⇒ refuse.
    assert!(enforce_entitlement(&source, Some("acme"), "x", "extra-unowned").is_err());

    // Unknown ⇒ refuse (fail-closed on undetermined entitlement).
    assert!(enforce_entitlement(&source, Some("acme"), "flaky", "extra-flaky").is_err());

    // No org ⇒ refuse without consulting the source.
    assert!(enforce_entitlement(&source, None, "figma-pro", "extra-figma-pro").is_err());
}

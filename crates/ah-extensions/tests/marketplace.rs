// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX6 verification: the Extensions Marketplace publish authorization path.
//!
//! Covers the `verify_marketplace_publish_requires_publication_approve`
//! milestone test — outward publish is gated by `publication.approve`, denials
//! are audit-logged, org-internal publish is ungated — plus focused tests for
//! the sign/verify roundtrip and the fetch→verify→add-from-file install path.

use std::path::Path;

use ah_extensions::audit::{CollectingAuditSink, PublishDecision};
use ah_extensions::manage::{self, PublishError, PublishRequest, PublishTarget, install_extra};
use ah_extensions::{OrgContext, PublisherIdentity, Registry, RevocationList, load_extension};
use config_core::paths::Paths;

/// A minimal org context: a founder (wildcard), a product-owner (holds
/// publication.approve directly), and a contributor (does not).
const ORG_TOML: &str = r#"
[[roles]]
id = "founder"
grants = ["*"]

[[roles]]
id = "product-owner"
grants = ["task.create", "publication.approve"]

[[roles]]
id = "contributor"
grants = ["task.create", "task.steer"]

[[people]]
id = "zahary"
roles = ["founder"]

[[people]]
id = "maria"
roles = ["product-owner"]

[[people]]
id = "sam"
roles = ["contributor"]
"#;

/// Write a small, valid Extension source tree at `dir`.
fn write_extra(dir: &Path, name: &str) {
    std::fs::create_dir_all(dir.join("skills")).unwrap();
    std::fs::write(
        dir.join("extra.toml"),
        format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"a test extra\"\n\n\
             [[skills]]\npath = \"skills/{name}.md\"\n"
        ),
    )
    .unwrap();
    std::fs::write(dir.join(format!("skills/{name}.md")), "# skill\n").unwrap();
}

/// Config paths pointing every scope inside a scratch dir (nothing touches the
/// real user config).
fn scratch_paths(root: &Path) -> Paths {
    Paths {
        system: root.join("system.toml"),
        user: root.join("user.toml"),
        repo: Some(root.join(".agents/config.toml")),
        repo_user: Some(root.join(".agents/config.user.toml")),
        cli_config: None,
    }
}

/// Publishing an Extension outward requires `publication.approve`: an unauthorized
/// publish is denied (specific error) and audit-logged with requester + role;
/// org-internal publish to `.ah/org/extensions` works WITHOUT the grant; and an
/// authorized outward publish succeeds, signs a verifiable artifact, while a
/// tampered artifact fails verification.
#[test]
fn verify_marketplace_publish_requires_publication_approve() {
    let tmp = tempfile::tempdir().unwrap();
    let org = OrgContext::from_toml_str(ORG_TOML).unwrap();
    let publisher = PublisherIdentity::generate("metacraft");

    let src = tmp.path().join("src");
    write_extra(&src, "figma-wireframing");
    let market = tmp.path().join("market");

    // --- 1. Unauthorized outward publish (contributor) is DENIED + audited. ---
    let audit = CollectingAuditSink::new();
    let err = manage::publish_extra(
        PublishRequest {
            path: &src,
            registry_root: &market,
            target: PublishTarget::Outward,
            requester: "sam",
            org: &org,
            publisher: &publisher,
        },
        &audit,
    )
    .expect_err("contributor must be denied an outward publish");

    match err.downcast_ref::<PublishError>() {
        Some(PublishError::NotAuthorized {
            name,
            requester,
            roles,
        }) => {
            assert_eq!(name, "figma-wireframing");
            assert_eq!(requester, "sam");
            assert_eq!(roles, "contributor");
        }
        other => panic!("expected PublishError::NotAuthorized, got {other:?}"),
    }

    let records = audit.records();
    assert_eq!(records.len(), 1, "the denial must be audit-logged");
    let denied = &records[0];
    assert_eq!(denied.decision, PublishDecision::Denied);
    assert_eq!(denied.requester, "sam");
    assert_eq!(denied.roles, vec!["contributor".to_string()]);
    assert_eq!(denied.grant.as_deref(), Some("publication.approve"));
    assert_eq!(denied.target, "outward");

    // The denied publish must not have written anything to the registry.
    assert!(
        !market.join("figma-wireframing").exists(),
        "a denied publish must not produce an artifact"
    );

    // --- 2. Org-internal publish works WITHOUT publication.approve. ---
    let org_root = tmp.path().join("workspace");
    let org_audit = CollectingAuditSink::new();
    let internal = manage::publish_extra(
        PublishRequest {
            path: &src,
            registry_root: &org_root.join(".ah/org/extensions"),
            target: PublishTarget::OrgInternal,
            requester: "sam", // contributor — no grant, but org-internal is ungated
            org: &org,
            publisher: &publisher,
        },
        &org_audit,
    )
    .expect("org-internal publish must succeed without publication.approve");

    assert_eq!(internal.target, "org-internal");
    let versioned = org_root.join(".ah/org/extensions/figma-wireframing/1.0.0/extra.toml");
    assert!(
        versioned.is_file(),
        "org-internal publish lands a versioned tree"
    );
    let internal_records = org_audit.records();
    assert_eq!(internal_records.len(), 1);
    assert_eq!(internal_records[0].decision, PublishDecision::Allowed);
    assert_eq!(internal_records[0].target, "org-internal");
    // Org-internal is not gated by publication.approve.
    assert_eq!(internal_records[0].grant, None);

    // --- 3. Authorized outward publish (product-owner) SUCCEEDS + verifies. ---
    let ok_audit = CollectingAuditSink::new();
    let outcome = manage::publish_extra(
        PublishRequest {
            path: &src,
            registry_root: &market,
            target: PublishTarget::Outward,
            requester: "maria", // product-owner holds publication.approve
            org: &org,
            publisher: &publisher,
        },
        &ok_audit,
    )
    .expect("product-owner outward publish must succeed");

    assert_eq!(outcome.target, "outward");
    assert_eq!(outcome.version_identity.name, "figma-wireframing");
    let allowed = ok_audit.records();
    assert_eq!(allowed.len(), 1);
    assert_eq!(allowed[0].decision, PublishDecision::Allowed);
    assert_eq!(allowed[0].requester, "maria");
    assert_eq!(allowed[0].roles, vec!["product-owner".to_string()]);

    // The published artifact verifies through a real fetch+verify.
    let registry = Registry::new(&market);
    let good_dst = tmp.path().join("good");
    let fetched = registry
        .fetch_verified("figma-wireframing", "1.0.0", &good_dst)
        .expect("the signed artifact verifies");
    assert_eq!(fetched.identity(), &outcome.version_identity);

    // --- 4. A tampered artifact FAILS verification. ---
    std::fs::write(
        market.join("figma-wireframing/1.0.0/skills/figma-wireframing.md"),
        "# tampered\n",
    )
    .unwrap();
    let bad_dst = tmp.path().join("bad");
    let verify_err = registry
        .fetch_verified("figma-wireframing", "1.0.0", &bad_dst)
        .expect_err("a tampered artifact must fail verification");
    assert!(
        verify_err.to_string().contains("signature verification failed"),
        "expected a signature failure, got: {verify_err}"
    );

    // --- 5. A founder (wildcard grant) is also authorized. ---
    let founder_src = tmp.path().join("founder-src");
    write_extra(&founder_src, "founder-extra");
    let founder_audit = CollectingAuditSink::new();
    manage::publish_extra(
        PublishRequest {
            path: &founder_src,
            registry_root: &market,
            target: PublishTarget::Outward,
            requester: "zahary", // founder, grants = ["*"]
            org: &org,
            publisher: &publisher,
        },
        &founder_audit,
    )
    .expect("founder wildcard grant authorizes outward publish");
}

/// Install from a signed registry fetches, verifies the signature, and reduces
/// to the add-from-file primitive: the Extension lands in the store and the default
/// set, exactly as `add --from` does. A tampered artifact is rejected before it
/// can be installed.
#[test]
fn test_install_verifies_signature_before_add() {
    let tmp = tempfile::tempdir().unwrap();
    // Isolate the on-disk Extension store to this scratch dir. Each nextest test
    // runs in its own process, so this env mutation does not leak.
    std::env::set_var("AH_HOME", tmp.path());

    let src = tmp.path().join("src");
    write_extra(&src, "installable");
    let extra = load_extension(&src).unwrap();

    let market = tmp.path().join("market");
    let registry = Registry::new(&market);
    let publisher = PublisherIdentity::generate("metacraft");
    registry.publish(&extra, &src, &publisher).unwrap();

    let cfg_root = tmp.path().join("cfg");
    let paths = scratch_paths(&cfg_root);

    // Install from the registry: fetch + verify + add-from-file.
    let outcome = install_extra(
        &paths,
        "installable",
        None,
        manage::ExtensionsScope::User,
        Some(&market),
        &manage::TrustPolicy::default(),
    )
    .expect("marketplace install fetches, verifies, and adds");
    assert!(outcome.default.contains(&"installable".to_string()));

    // The add-from-file primitive materialized the Extension into the store.
    let store_file = ah_extensions::extensions_store_root().join("installable/extension.toml");
    let legacy_store_file = ah_extensions::extensions_store_root().join("installable/extra.toml");
    assert!(
        store_file.is_file() || legacy_store_file.is_file(),
        "install must reduce to add-from-file into the store"
    );

    // Tampering the artifact makes a subsequent install fail verification.
    std::fs::write(
        market.join("installable/1.0.0/skills/installable.md"),
        "# tampered\n",
    )
    .unwrap();
    let err = install_extra(
        &paths,
        "installable",
        None,
        manage::ExtensionsScope::User,
        Some(&market),
        &manage::TrustPolicy::default(),
    )
    .expect_err("a tampered artifact must not install");
    let chain = format!("{err:#}");
    assert!(
        chain.contains("signature verification failed"),
        "expected verification failure, got: {chain}"
    );
}

/// Write a valid Extension source tree at `dir` pinned to `version`.
fn write_extra_versioned(dir: &Path, name: &str, version: &str) {
    std::fs::create_dir_all(dir.join("skills")).unwrap();
    std::fs::write(
        dir.join("extra.toml"),
        format!(
            "name = \"{name}\"\nversion = \"{version}\"\ndescription = \"a test extra\"\n\n\
             [[skills]]\npath = \"skills/{name}.md\"\n"
        ),
    )
    .unwrap();
    std::fs::write(dir.join(format!("skills/{name}.md")), "# skill\n").unwrap();
}

/// D4: a Marketplace install PROPAGATES the source registry's revocations (for
/// the installed Extension name) into the LOCAL launch revocation list
/// (`$AH_HOME/extras/revocations.toml`, the file the launch path consults). A
/// publisher-side revocation of a sibling version is thereby carried to the
/// local list so it is enforced at launch — without a separate local
/// `ah extensions revoke`. Propagation is scoped to the installed name (unrelated
/// Extensions are not imported), idempotent (re-install adds no duplicate), and
/// non-clobbering (a pre-existing local revocation survives).
#[test]
fn install_propagates_registry_revocations_to_local_list() {
    let tmp = tempfile::tempdir().unwrap();
    // Isolate the on-disk Extension store (and its local revocations.toml) to this
    // scratch dir. Each nextest test runs in its own process.
    std::env::set_var("AH_HOME", tmp.path());

    // Publish two sibling versions of `demo`, plus an unrelated Extension `other`.
    let market = tmp.path().join("market");
    let registry = Registry::new(&market);
    let publisher = PublisherIdentity::generate("metacraft");
    for version in ["1.0.0", "2.0.0"] {
        let src = tmp.path().join(format!("demo-{version}"));
        write_extra_versioned(&src, "demo", version);
        registry.publish(&load_extension(&src).unwrap(), &src, &publisher).unwrap();
    }
    let other_src = tmp.path().join("other-src");
    write_extra_versioned(&other_src, "other", "1.0.0");
    registry
        .publish(&load_extension(&other_src).unwrap(), &other_src, &publisher)
        .unwrap();

    // The registry revokes the OLD demo build (1.0.0) and the unrelated `other`.
    registry.revoke("demo", "1.0.0", None, Some("compromised".into())).unwrap();
    registry.revoke("other", "1.0.0", None, Some("unrelated".into())).unwrap();

    // A pre-existing LOCAL revocation (e.g. an operator's `ah extensions revoke`)
    // the propagation must never clobber.
    RevocationList::revoke_and_save(
        &ah_extensions::extensions_store_root(),
        "demo",
        "0.5.0",
        None,
        Some("local".into()),
    )
    .unwrap();

    let cfg_root = tmp.path().join("cfg");
    let paths = scratch_paths(&cfg_root);

    // Install the CURRENT demo build (2.0.0) — NOT revoked, so install succeeds.
    install_extra(
        &paths,
        "demo@2.0.0",
        None,
        manage::ExtensionsScope::User,
        Some(&market),
        &manage::TrustPolicy::default(),
    )
    .expect("installing the non-revoked sibling version succeeds");

    // The local launch revocation list now carries the registry's demo@1.0.0
    // revocation (propagated), keeps the local demo@0.5.0 entry, and did NOT
    // import the unrelated `other` revocation.
    let local = RevocationList::load_from_root(&ah_extensions::extensions_store_root()).unwrap();
    let names: Vec<(&str, &str)> = local
        .revocations
        .iter()
        .map(|r| (r.name.as_str(), r.version.as_str()))
        .collect();
    assert!(
        names.contains(&("demo", "1.0.0")),
        "registry revocation propagated: {names:?}"
    );
    assert!(
        names.contains(&("demo", "0.5.0")),
        "local revocation preserved: {names:?}"
    );
    assert!(
        !names.iter().any(|(n, _)| *n == "other"),
        "unrelated Extension not imported: {names:?}"
    );

    // Re-install is idempotent: the demo@1.0.0 entry is not duplicated.
    install_extra(
        &paths,
        "demo@2.0.0",
        None,
        manage::ExtensionsScope::User,
        Some(&market),
        &manage::TrustPolicy::default(),
    )
    .expect("re-install succeeds");
    let reloaded = RevocationList::load_from_root(&ah_extensions::extensions_store_root()).unwrap();
    let demo_1_0_0 = reloaded
        .revocations
        .iter()
        .filter(|r| r.name == "demo" && r.version == "1.0.0")
        .count();
    assert_eq!(
        demo_1_0_0, 1,
        "re-install must not duplicate the propagated entry"
    );
}

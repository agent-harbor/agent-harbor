// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP7: the delivery path follows the target's capability declaration
//! (`specs/Named-Starting-Points.md` § "Transport without images").
//!
//! A target that declares reusable images gets the image path, one that
//! declares none gets the bundle path, and one that declares nothing is
//! refused with a diagnostic naming it; `deliver` refuses an image target and
//! an undeclared one before it asks the backend anything, and a delivery
//! bundle that is not the session's (another tenant, another backend
//! identity, other artifacts) is refused before the target is touched.
//!
//! allowed_mocks: the shipped backend runs with the reference
//! `SyntheticBuilder` (the builder `ah-cache-algebra`'s own suites use), not a
//! real build: these tests are about what Agent Harbor does with a bundle's
//! manifest, and the builder only has to give the artifacts real, distinct
//! contents. The backend, its store, its bundles and `inspect`, and the local
//! target (bash on this machine) are real. The full path through a real
//! Reprobuild bundle and a real VM is
//! `crates/ah-reprobuild-cache/tests/nsp7_bundle_delivery.rs`.

use ah_cache_algebra::CacheBackend;
use ah_cache_algebra::protocol::{
    BundleBackend, ErrorCode, ExportParams, InspectParams, Member, ProduceParams,
};
use ah_cache_algebra::reference::{StoreBackend, SyntheticBuilder};
use ah_named_starting_points::delivery::{
    DeliveryBundle, DeliveryError, DeliveryPath, LocalTarget, SessionDelivery, TargetDeclaration,
    choose_delivery, deliver, export_delivery,
};
use std::collections::BTreeMap;
use std::path::Path;

struct Fixture {
    _dir: tempfile::TempDir,
    backend: StoreBackend,
    workspace: std::path::PathBuf,
    staging: std::path::PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(workspace.join("app")).expect("app");
    std::fs::write(
        workspace.join("app/main.c"),
        "int main(void) { return 0; }\n",
    )
    .expect("src");
    let backend =
        StoreBackend::whole_workspace(dir.path().join("store"), Box::new(SyntheticBuilder))
            .expect("backend");
    let staging = dir.path().join("bundles");
    std::fs::create_dir_all(&staging).expect("bundles");
    Fixture {
        _dir: dir,
        backend,
        workspace,
        staging,
    }
}

fn produce(fixture: &Fixture, tenant: &str) -> String {
    let members = BTreeMap::from([(
        "app".to_string(),
        Member {
            revision: "1111111111111111111111111111111111111111".to_string(),
            path: "app".to_string(),
        },
    )]);
    fixture
        .backend
        .produce(ProduceParams {
            tenant: tenant.to_string(),
            members,
            configuration: Default::default(),
            toolchain: Default::default(),
            workspace_root: fixture.workspace.display().to_string(),
        })
        .expect("produce")
        .identity
}

fn identity(backend: &StoreBackend) -> BundleBackend {
    let described = backend.describe().expect("describe");
    BundleBackend {
        name: described.name,
        version: described.version,
        mode: described.mode,
    }
}

fn session(fixture: &Fixture, tenant: &str, artifact: &str) -> SessionDelivery {
    SessionDelivery {
        tenant: tenant.to_string(),
        backend: identity(&fixture.backend),
        publication_artifact: artifact.to_string(),
        session_artifact: artifact.to_string(),
        workspace_root: fixture.workspace.clone(),
    }
}

/// A plain (not delivery) bundle of `artifact`, which the shipped backend
/// writes and `inspect`s.
fn plain_bundle(fixture: &Fixture, artifact: &str, name: &str) -> DeliveryBundle {
    let destination = fixture.staging.join(name);
    let exported = fixture
        .backend
        .export(ExportParams {
            artifacts: vec![artifact.to_string()],
            destination: destination.display().to_string(),
            delivery: None,
        })
        .expect("export");
    DeliveryBundle {
        path: destination,
        digest: exported.digest,
    }
}

fn local(declaration: TargetDeclaration) -> LocalTarget {
    LocalTarget { declaration }
}

/// @tag nsp7
/// @tag delivery
#[test]
fn test_delivery_choice_follows_target_capability() {
    // The choice itself.
    assert_eq!(
        choose_delivery(&TargetDeclaration::with_images("local-vm-images")).expect("declared"),
        DeliveryPath::Image
    );
    assert_eq!(
        choose_delivery(&TargetDeclaration::without_images("plain-base")).expect("declared"),
        DeliveryPath::Bundle
    );
    let refused = choose_delivery(&TargetDeclaration::undeclared("mystery-target"))
        .expect_err("an undeclared target is refused");
    assert!(matches!(refused, DeliveryError::UndeclaredTarget { .. }));
    let diagnostic = refused.to_string();
    assert!(
        diagnostic.contains("mystery-target") && diagnostic.contains("reusable_images"),
        "the diagnostic names the target and the missing declaration: {diagnostic}"
    );

    // The declaration's serialized form: absent means undeclared.
    let parsed: TargetDeclaration =
        serde_json::from_str(r#"{"name": "aws-ec2/eu-west-1", "reusable_images": false}"#)
            .expect("parse");
    assert_eq!(
        choose_delivery(&parsed).expect("declared"),
        DeliveryPath::Bundle
    );
    let parsed: TargetDeclaration = serde_json::from_str(r#"{"name": "x"}"#).expect("parse");
    assert!(matches!(
        choose_delivery(&parsed),
        Err(DeliveryError::UndeclaredTarget { .. })
    ));
    assert!(
        serde_json::from_str::<TargetDeclaration>(r#"{"name": "x", "images": true}"#).is_err(),
        "a misspelt declaration is not silently undeclared"
    );

    // `deliver` follows the choice: an image target and an undeclared one are
    // refused before the bundle is even read (a path that does not exist
    // would otherwise fail `inspect`).
    let fixture = fixture();
    let artifact = produce(&fixture, "acme");
    let delivery = session(&fixture, "acme", &artifact);
    let nothing = DeliveryBundle {
        path: fixture.staging.join("never-written"),
        digest: "sha256:0000000000000000000000000000000000000000000000000000000000000000"
            .to_string(),
    };
    let staging = fixture.staging.join("target-staging").display().to_string();
    let image_target = deliver(
        &fixture.backend,
        &delivery,
        &nothing,
        &mut local(TargetDeclaration::with_images("has-images")),
        &staging,
    )
    .expect_err("an image target gets no bundle");
    assert!(
        matches!(image_target, DeliveryError::TargetOffersImages { ref target } if target == "has-images"),
        "{image_target}"
    );
    let undeclared = deliver(
        &fixture.backend,
        &delivery,
        &nothing,
        &mut local(TargetDeclaration::undeclared("mystery-target")),
        &staging,
    )
    .expect_err("an undeclared target is refused");
    assert!(
        matches!(undeclared, DeliveryError::UndeclaredTarget { .. }),
        "{undeclared}"
    );
    assert!(
        !Path::new(&staging).exists(),
        "a refusal touched the target"
    );

    // The bundle path needs a backend that writes delivery bundles: the
    // shipped backends do not, and say so.
    let cannot = export_delivery(
        &fixture.backend,
        &delivery,
        &fixture.staging.join("d.bundle"),
    )
    .expect_err("the shipped backend writes no delivery bundle");
    assert!(
        matches!(cannot, DeliveryError::BackendCannotDeliver { .. }),
        "{cannot}"
    );
    assert!(!fixture.staging.join("d.bundle").exists());
}

/// Before the target is touched, a bundle that is not the session's is
/// refused: another tenant's, another backend's, of other artifacts, or one
/// whose digest is not the one it was exported with. The shipped backend's
/// `inspect` reads real bundles; its bundles have no restore entry, so a
/// bundle that passes every check stops there, still before the target.
/// @tag nsp7
/// @tag delivery
#[test]
fn a_bundle_that_is_not_the_sessions_is_refused_before_the_target() {
    let fixture = fixture();
    let ours = produce(&fixture, "acme");
    let theirs = produce(&fixture, "other-org");
    assert_ne!(ours, theirs, "the tenant enters the identity");
    let delivery = session(&fixture, "acme", &ours);
    let staging = fixture.staging.join("target-staging").display().to_string();
    let mut target = local(TargetDeclaration::without_images("plain-base"));

    // Vacuity guard: `inspect` reads the bundle and says what it is.
    let our_bundle = plain_bundle(&fixture, &ours, "ours.bundle");
    let manifest = fixture
        .backend
        .inspect(InspectParams {
            bundle: our_bundle.path.display().to_string(),
            digest: our_bundle.digest.clone(),
        })
        .expect("inspect");
    assert_eq!(manifest.tenant, "acme");
    assert_eq!(manifest.artifacts, std::slice::from_ref(&ours));
    assert_eq!(manifest.backend, identity(&fixture.backend));
    assert!(manifest.restore.is_none() && manifest.roots.is_empty());

    let refuse = |bundle: &DeliveryBundle, delivery: &SessionDelivery, target: &mut LocalTarget| {
        deliver(&fixture.backend, delivery, bundle, target, &staging).expect_err("refused")
    };

    let foreign = plain_bundle(&fixture, &theirs, "theirs.bundle");
    let error = refuse(&foreign, &delivery, &mut target);
    assert!(
        matches!(&error, DeliveryError::ForeignBundle { reason } if reason.contains("other-org")),
        "{error}"
    );

    let mut other_backend = delivery.clone();
    other_backend.backend.version = "0.0.0-another".to_string();
    let error = refuse(&our_bundle, &other_backend, &mut target);
    assert!(
        matches!(&error, DeliveryError::ForeignBundle { reason } if reason.contains("0.0.0-another")),
        "{error}"
    );

    let mut other_artifact = delivery.clone();
    other_artifact.session_artifact = theirs.clone();
    other_artifact.tenant = "acme".to_string();
    let error = refuse(&our_bundle, &other_artifact, &mut target);
    assert!(
        matches!(&error, DeliveryError::ForeignBundle { reason } if reason.contains(&theirs)),
        "{error}"
    );

    let mut wrong_digest = our_bundle.clone();
    wrong_digest.digest =
        "sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string();
    let error = refuse(&wrong_digest, &delivery, &mut target);
    assert!(
        matches!(error, DeliveryError::BundleInvalid { .. }),
        "{error}"
    );

    // Every check passed: the shipped backend's bundle has no restore entry,
    // so it is not delivered either.
    let error = refuse(&our_bundle, &delivery, &mut target);
    assert!(
        matches!(&error, DeliveryError::BackendCannotDeliver { reason, .. } if reason.contains("restore entry")),
        "{error}"
    );
    assert!(
        !Path::new(&staging).exists(),
        "a refusal touched the target"
    );

    // And the protocol says the same for the delivery form of export.
    let refused = fixture
        .backend
        .export(ExportParams {
            artifacts: vec![ours],
            destination: fixture.staging.join("x.bundle").display().to_string(),
            delivery: Some(ah_cache_algebra::protocol::DeliveryParams {
                workspace_root: fixture.workspace.display().to_string(),
            }),
        })
        .expect_err("delivery-unsupported");
    assert_eq!(refused.code, ErrorCode::DeliveryUnsupported);
}

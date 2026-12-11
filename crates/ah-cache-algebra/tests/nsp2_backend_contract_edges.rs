// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP2 and NSP6: the edges of the backend contract that the conformance
//! suite does not reach (`specs/Named-Starting-Points.md` § "Cache algebra"
//! and § "Selecting a backend"). They cover the wire spellings, backend ids
//! and the registry, builder identities as part of every key, the
//! executable bit of a tree, the repository a difference concerns, the
//! inputs every entry of a composable artifact shares, and a cut to a
//! directory the repository does not have.
//!
//! No mocks: the workspaces and stores are real directories on the real
//! filesystem, and the backends and builders are the shipped reference ones.
//! `Named` is a real registry factory: it opens the shipped reference backend
//! under the factory's own id, as a program registers a backend of another
//! project.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;

use ah_cache_algebra::CacheBackend;
use ah_cache_algebra::digest::{tree_digest, tree_files};
use ah_cache_algebra::protocol::*;
use ah_cache_algebra::reference::builder::SYNTHETIC_BUILD_INFO;
use ah_cache_algebra::reference::{Builder, Fault, RecipeBuilder, StoreBackend, SyntheticBuilder};
use ah_cache_algebra::registry::{BackendFactory, BackendRegistry, valid_backend_id};
use common::{Workspace, revision};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;

/// Assert that `value` is spelled `name` by its `as_str` (`spelled`), on the
/// wire and by `Display`.
fn assert_spelled<T: Serialize + std::fmt::Display>(value: T, spelled: &str, name: &str) {
    assert_eq!(spelled, name, "as_str");
    assert_eq!(
        serde_json::to_value(&value).expect("serializes"),
        json!(name),
        "the wire"
    );
    assert_eq!(value.to_string(), name, "Display");
}

/// The modes, operations and error codes are spelled as the spec names them
/// by `as_str`, on the wire and by `Display` alike, and an operation is
/// parsed back from its name only. Each of the reference backend's faults
/// has a command-line name of its own, which parses back to it.
/// @tag nsp2
/// @tag cache-algebra
#[test]
fn test_wire_spellings_agree_with_the_spec() {
    for (mode, name) in [
        (CacheMode::Composable, "composable"),
        (CacheMode::WholeWorkspace, "whole-workspace"),
    ] {
        assert_spelled(mode, mode.as_str(), name);
        assert_eq!(
            serde_json::from_value::<CacheMode>(json!(name)).unwrap(),
            mode
        );
    }

    let names = [
        "describe",
        "produce",
        "combine",
        "compatible",
        "contract",
        "export",
        "import",
        "inspect",
    ];
    assert_eq!(Operation::ALL.len(), names.len());
    for (operation, name) in Operation::ALL.into_iter().zip(names) {
        assert_spelled(operation, operation.as_str(), name);
        assert_eq!(Operation::parse(name), Some(operation));
    }
    for unknown in ["merge", "Produce", ""] {
        assert_eq!(Operation::parse(unknown), None, "{unknown:?}");
    }

    for (code, name) in [
        (
            ErrorCode::UnsupportedProtocolVersion,
            "unsupported-protocol-version",
        ),
        (ErrorCode::UnknownOperation, "unknown-operation"),
        (ErrorCode::InvalidRequest, "invalid-request"),
        (ErrorCode::UnknownArtifact, "unknown-artifact"),
        (ErrorCode::UnknownRepository, "unknown-repository"),
        (ErrorCode::NotComposable, "not-composable"),
        (ErrorCode::Incompatible, "incompatible"),
        (ErrorCode::BundleInvalid, "bundle-invalid"),
        (ErrorCode::DeliveryUnsupported, "delivery-unsupported"),
        (ErrorCode::IdentityConflict, "identity-conflict"),
        (ErrorCode::BuildFailed, "build-failed"),
        (ErrorCode::Internal, "internal"),
    ] {
        assert_spelled(code, code.as_str(), name);
    }

    let faults: BTreeSet<&str> = Fault::ALL.iter().map(|fault| fault.as_str()).collect();
    assert_eq!(faults.len(), Fault::ALL.len(), "one name each: {faults:?}");
    for fault in Fault::ALL {
        assert_eq!(Fault::parse(fault.as_str()), Some(fault));
    }
    assert_eq!(Fault::parse("no-such-fault"), None);
}

/// The shipped reference backend of either mode under the factory's id.
struct Named(String);

impl BackendFactory for Named {
    fn id(&self) -> &str {
        &self.0
    }

    fn open(&self, store: &Path, mode: CacheMode) -> Result<Box<dyn CacheBackend>, ProtocolError> {
        let builder = Box::new(SyntheticBuilder);
        let backend = match mode {
            CacheMode::Composable => StoreBackend::composable(store, builder)?,
            CacheMode::WholeWorkspace => StoreBackend::whole_workspace(store, builder)?,
        };
        Ok(Box::new(backend.with_name(self.0.as_str())))
    }
}

/// A backend id is 1 to 64 lowercase letters, digits, `.`, `_` or `-`,
/// starting with a letter. The registry refuses a malformed or repeated id
/// and lists the ids sorted. It opens a backend by its id and refuses an id
/// it does not hold, naming the ids it does hold, or none.
/// @tag nsp2
/// @tag cache-algebra
#[test]
fn test_registry_validates_ids_and_names_the_registered_backends() {
    let longest = "a".repeat(64);
    for id in ["a", "reprobuild", "ah-composable_ref.2", &longest] {
        assert!(valid_backend_id(id), "{id:?} is an id");
    }
    let too_long = "a".repeat(65);
    for id in ["", "Reprobuild", "2nd", "-a", "a/b", "a b", "aB", &too_long] {
        assert!(!valid_backend_id(id), "{id:?} is not an id");
    }

    let mut registry = BackendRegistry::new();
    let refusal = registry.factory("reprobuild").err().expect("nothing registered");
    assert_eq!(refusal.code, ErrorCode::InvalidRequest);
    assert!(
        refusal.message.contains("\"reprobuild\"") && refusal.message.contains("registered: none"),
        "{}",
        refusal.message
    );

    for id in ["zeta", "alpha"] {
        registry.register(Box::new(Named(id.to_string()))).expect(id);
    }
    assert_eq!(registry.ids(), ["alpha", "zeta"]);
    for (id, case) in [
        ("alpha", "registered already"),
        ("Alpha", "malformed"),
        (too_long.as_str(), "too long"),
    ] {
        let refusal = registry.register(Box::new(Named(id.to_string()))).expect_err(case);
        assert_eq!(refusal.code, ErrorCode::InvalidRequest, "{case}");
        assert!(
            refusal.message.contains(&format!("{id:?}")),
            "{case}: {}",
            refusal.message
        );
    }
    assert_eq!(
        registry.ids(),
        ["alpha", "zeta"],
        "a refusal registers nothing"
    );

    let refusal = registry.factory("reprobuild").err().expect("not registered");
    assert_eq!(refusal.code, ErrorCode::InvalidRequest);
    assert!(
        refusal.message.contains("registered: alpha, zeta"),
        "{}",
        refusal.message
    );

    let dir = tempfile::tempdir().expect("dir");
    let factory = registry.factory("zeta").expect("zeta is registered");
    assert_eq!(factory.id(), "zeta");
    let backend = factory.open(&dir.path().join("store"), CacheMode::Composable).expect("open");
    let description = backend.describe().expect("describe");
    assert_eq!(
        (description.name.as_str(), description.mode),
        ("zeta", CacheMode::Composable)
    );
}

/// A builder's identity, `name@version`, is part of every entry's key. The
/// same inputs built by the recipe builder and by the synthetic builder in
/// one store are two artifacts, and `compatible` explains them by `builder`,
/// naming each builder's identity.
/// @tag nsp2
/// @tag cache-algebra
#[test]
fn test_builder_identity_keys_entries_and_explains_them() {
    let dir = tempfile::tempdir().expect("dir");
    let workspace = Workspace::new(dir.path(), 1);
    let store = dir.path().join("store");
    let recipe = StoreBackend::whole_workspace(&store, Box::new(RecipeBuilder)).expect("recipe");
    let synthetic =
        StoreBackend::whole_workspace(&store, Box::new(SyntheticBuilder)).expect("synthetic");
    let params = || workspace.params(&["r0"], &|_| revision(1), json!({}));
    let by_recipe = recipe.produce(params()).expect("recipe build");
    let by_synthetic = synthetic.produce(params()).expect("synthetic build");
    assert_ne!(by_recipe.identity, by_synthetic.identity);

    let answer = recipe
        .compatible(CompatibleParams {
            left: by_recipe.identity.clone(),
            right: by_synthetic.identity.clone(),
        })
        .expect("compatible");
    assert!(!answer.compatible, "{answer:?}");
    let builder: Vec<&Difference> = answer
        .explanation
        .iter()
        .filter(|difference| difference.input == "builder")
        .collect();
    assert_eq!(
        builder,
        [&Difference {
            input: "builder".to_string(),
            repository: None,
            left: json!(RecipeBuilder.id()),
            right: json!(SyntheticBuilder.id()),
        }]
    );
    for (builder, id) in [
        (RecipeBuilder.id(), "recipe@1"),
        (SyntheticBuilder.id(), "synthetic@2"),
    ] {
        assert_eq!(builder, id, "the builder's name and version");
    }
}

/// A tree lists each file's executable bit (the owner's), so two trees that
/// differ in it alone have different content digests. A bundle carries the
/// bit: after an export and an import, the executable file is executable
/// and its neighbour is not.
/// @tag nsp2
/// @tag cache-algebra
#[cfg(unix)]
#[test]
fn test_trees_and_bundles_carry_the_executable_bit() {
    use std::os::unix::fs::PermissionsExt;
    let chmod = |path: &Path, mode: u32| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    };
    let dir = tempfile::tempdir().expect("dir");
    let workspace = Workspace::new(dir.path(), 1);
    let repository = workspace.root.join("repos/r0");
    std::fs::write(repository.join("src/run.sh"), "#!/bin/sh\n").expect("script");
    chmod(&repository.join("src/run.sh"), 0o755);
    chmod(&repository.join("src/main.txt"), 0o644);

    let executable = |root: &Path| -> Vec<(String, bool)> {
        tree_files(root)
            .expect("tree")
            .into_iter()
            .map(|file| (file.path, file.executable))
            .collect()
    };
    let listed = vec![
        ("src/main.txt".to_string(), false),
        ("src/run.sh".to_string(), true),
    ];
    assert_eq!(executable(&repository), listed);
    let before = tree_digest(&repository).expect("digest");
    chmod(&repository.join("src/main.txt"), 0o744);
    assert_ne!(
        tree_digest(&repository).expect("digest"),
        before,
        "the bit is content"
    );
    // Only the owner's bit is.
    chmod(&repository.join("src/main.txt"), 0o654);
    assert_eq!(tree_digest(&repository).expect("digest"), before);
    chmod(&repository.join("src/main.txt"), 0o644);

    let source =
        StoreBackend::composable(dir.path().join("source"), Box::new(SyntheticBuilder)).unwrap();
    let artifact = source
        .produce(workspace.params(&["r0"], &|_| revision(1), json!({})))
        .expect("produce");
    let bundle = dir.path().join("r0.bundle");
    let exported = source
        .export(ExportParams {
            artifacts: vec![artifact.identity.clone()],
            destination: bundle.display().to_string(),
            delivery: None,
        })
        .expect("export");
    let target =
        StoreBackend::composable(dir.path().join("target"), Box::new(SyntheticBuilder)).unwrap();
    target
        .import(ImportParams {
            bundle: exported.bundle,
            digest: exported.digest,
        })
        .expect("import");
    let entries = target.store().artifact(&artifact.identity).expect("imported").entries;
    assert_eq!(entries.len(), 1);
    let imported: Vec<(String, bool)> = executable(&target.store().entry_outputs(&entries[0]))
        .into_iter()
        .filter(|(path, _)| path.starts_with("src/"))
        .collect();
    assert_eq!(imported, listed);
}

/// A difference names the repository it concerns, when there is one. Between
/// two whole-workspace builds of one repository, the configuration that
/// differs concerns that repository. Between two builds of two repositories
/// with one configuration, it concerns neither of them.
/// @tag nsp2
/// @tag cache-algebra
#[test]
fn test_whole_workspace_differences_name_the_repository_they_concern() {
    let dir = tempfile::tempdir().expect("dir");
    let workspace = Workspace::new(dir.path(), 2);
    let backend =
        StoreBackend::whole_workspace(dir.path().join("store"), Box::new(SyntheticBuilder))
            .expect("backend");
    let configuration_differences = |selection: &[&str]| -> Vec<Difference> {
        let build = |features: Value| {
            backend
                .produce(workspace.params(
                    selection,
                    &|_| revision(1),
                    json!({ "features": features }),
                ))
                .expect("produce")
        };
        let (left, right) = (build(json!(["a"])), build(json!(["b"])));
        let answer = backend
            .compatible(CompatibleParams {
                left: left.identity,
                right: right.identity,
            })
            .expect("compatible");
        assert!(!answer.compatible, "{selection:?}: {answer:?}");
        answer
            .explanation
            .into_iter()
            .filter(|difference| difference.input.starts_with("configuration."))
            .collect()
    };
    let features = |repository: Option<&str>| Difference {
        input: "configuration.features".to_string(),
        repository: repository.map(str::to_string),
        left: json!(["a"]),
        right: json!(["b"]),
    };
    assert_eq!(configuration_differences(&["r0"]), [features(Some("r0"))]);
    assert_eq!(configuration_differences(&["r0", "r1"]), [features(None)]);
}

/// Every entry of a composable artifact shares the tenant, the builder and
/// the toolchain. Artifacts of two repositories built for two tenants, or
/// with two toolchains, are not compatible and are not combined
/// (`incompatible`), and the explanation names the input as one of the
/// whole artifact. With the inputs shared they combine (the vacuity guard).
/// @tag nsp2
/// @tag cache-algebra
#[test]
fn test_composable_artifacts_share_their_tenant_and_toolchain() {
    let dir = tempfile::tempdir().expect("dir");
    let workspace = Workspace::new(dir.path(), 2);
    let backend = StoreBackend::composable(dir.path().join("store"), Box::new(SyntheticBuilder))
        .expect("backend");
    let build = |id: &str, adjust: &dyn Fn(&mut ProduceParams)| -> Artifact {
        let mut params = workspace.params(&[id], &|_| revision(1), json!({}));
        adjust(&mut params);
        backend.produce(params).expect("produce")
    };
    let r0 = build("r0", &|_| {});
    let combine = |other: &Artifact| {
        backend.combine(CombineParams {
            artifacts: vec![r0.identity.clone(), other.identity.clone()],
        })
    };
    let shared = combine(&build("r1", &|_| {})).expect("artifacts sharing their inputs combine");
    assert_eq!(shared.members.keys().collect::<Vec<_>>(), ["r0", "r1"]);

    let for_tenant_b = |params: &mut ProduceParams| params.tenant = "org-b".to_string();
    let with_rustc_95 = |params: &mut ProduceParams| {
        params.toolchain.insert("rustc".to_string(), "1.95.0".to_string());
    };
    /// How a case changes the inputs of r1's build.
    type Adjust<'a> = &'a dyn Fn(&mut ProduceParams);
    let cases: [(&str, Value, Value, Adjust<'_>); 2] = [
        ("tenant", json!("org-a"), json!("org-b"), &for_tenant_b),
        (
            "toolchain.rustc",
            json!("1.94.1"),
            json!("1.95.0"),
            &with_rustc_95,
        ),
    ];
    for (input, left, right, adjust) in cases {
        let other = build("r1", adjust);
        let expected = vec![Difference {
            input: input.to_string(),
            repository: None,
            left,
            right,
        }];
        let answer = backend
            .compatible(CompatibleParams {
                left: r0.identity.clone(),
                right: other.identity.clone(),
            })
            .expect("compatible");
        assert_eq!(
            (answer.compatible, &answer.explanation),
            (false, &expected),
            "{input}"
        );
        let refusal = combine(&other).expect_err(input);
        assert_eq!(refusal.code, ErrorCode::Incompatible, "{input}");
        assert_eq!(refusal.explanation, Some(expected), "{input}");
    }
}

/// A cut keeps, by Git's cone rule, the files directly in the repository's
/// root and each kept directory in full. A kept directory the repository
/// does not have adds nothing, as with `git sparse-checkout` in cone mode. So
/// the cut part holds only the root's files, and is an artifact of its own.
/// @tag nsp6
/// @tag cache-algebra
#[test]
fn test_composable_cut_to_a_directory_the_repository_lacks_keeps_the_root_files() {
    let dir = tempfile::tempdir().expect("dir");
    let workspace = Workspace::new(dir.path(), 1);
    std::fs::write(workspace.root.join("repos/r0/Cargo.toml"), "[package]\n").expect("manifest");
    let backend = StoreBackend::composable(dir.path().join("store"), Box::new(SyntheticBuilder))
        .expect("backend");
    let uncut = backend
        .produce(workspace.params(&["r0"], &|_| revision(1), json!({})))
        .expect("produce");
    let cut_to = |keep: &[&str]| -> (Artifact, Vec<String>) {
        let outcome = backend
            .contract(ContractParams {
                artifact: uncut.identity.clone(),
                excluded: Vec::new(),
                paths: Some(ContractPaths {
                    repository: "r0".to_string(),
                    keep: keep.iter().map(|dir| dir.to_string()).collect(),
                }),
            })
            .expect("contract");
        let artifact = match outcome {
            ContractOutcome::Contracted { artifact } => artifact,
            other => panic!("{keep:?}: {other:?}"),
        };
        let store = backend.store();
        let entries = store.artifact(&artifact.identity).expect("the cut").entries;
        assert_eq!(entries.len(), 1, "{keep:?}");
        let files = tree_files(&store.entry_outputs(&entries[0]))
            .expect("outputs")
            .into_iter()
            .map(|file| file.path)
            .collect();
        (artifact, files)
    };

    let (missing, files) = cut_to(&["missing/dir"]);
    assert_eq!(files, [SYNTHETIC_BUILD_INFO, "Cargo.toml"]);
    assert_eq!(missing.members, uncut.members);
    assert_ne!(missing.identity, uncut.identity);
    // Vacuity guard: a cut to a directory the repository has keeps it.
    let (src, files) = cut_to(&["src"]);
    assert_eq!(files, [SYNTHETIC_BUILD_INFO, "Cargo.toml", "src/main.txt"]);
    assert_ne!(src.identity, missing.identity);
}

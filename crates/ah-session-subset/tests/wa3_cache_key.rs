// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA3 `test_starting_point_cache_key_inputs`: the workspace starting-point
//! descriptor's cache key changes with every semantic preparation input and
//! with the tenant, and not with incidental paths
//! (`specs/Workspace-Repositories.md` § "Full workspace starting points and
//! session subsets": "Cache keys exclude incidental paths but include semantic
//! preparation inputs and the tenant"). No mocks: pure values.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::path::PathBuf;

use ah_domain_types::workspace_starting_point::{
    DescriptorKeyInputs, DescriptorMaterializer, DescriptorPlatform, DescriptorRecipe,
    DescriptorRepository, DescriptorSource, IncidentalPaths, WorkspaceStartingPointDescriptor,
};
use proptest::prelude::*;

fn ident() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9]{0,7}"
}

fn commit() -> impl Strategy<Value = String> {
    "[0-9a-f]{40}"
}

prop_compose! {
    fn descriptor()(
        tenant in ident(),
        workspace in ident(),
        source_commit in commit(),
        repos in prop::collection::btree_map(ident(), (commit(), ident()), 1..5),
        materializer in ident(),
        version in "[0-9]\\.[0-9]",
        protocol in 1u32..4,
        commands in prop::collection::vec(prop::collection::vec(ident(), 1..3), 0..3),
        env in prop::collection::btree_map(ident(), ident(), 0..3),
        toolchain in prop::collection::btree_map(ident(), ident(), 0..3),
        checkout in "/[a-z]{1,8}/[a-z]{1,8}",
    ) -> WorkspaceStartingPointDescriptor {
        let closure: Vec<String> = repos.keys().cloned().collect();
        WorkspaceStartingPointDescriptor {
            tenant,
            inputs: DescriptorKeyInputs {
                source: DescriptorSource { workspace: format!("ws_{workspace}"), commit: source_commit },
                commit_map: repos
                    .into_iter()
                    .map(|(id, (commit, path))| (id, DescriptorRepository { commit, path }))
                    .collect(),
                closure,
                materializer: DescriptorMaterializer { id: materializer, version, protocol_version: protocol },
                recipe: DescriptorRecipe { commands, environment: env },
                platform: DescriptorPlatform { os: "linux".into(), arch: "x86_64".into(), toolchain },
            },
            incidental: IncidentalPaths {
                source_checkout: Some(PathBuf::from(checkout)),
                preparer_cache: None,
                materializer_executable: None,
            },
        }
    }
}

/// One change to one semantic input (or the tenant), by name.
const SEMANTIC_CHANGES: &[&str] = &[
    "tenant",
    "source-workspace",
    "source-commit",
    "repository-commit",
    "repository-path",
    "closure",
    "materializer-id",
    "materializer-version",
    "materializer-protocol",
    "recipe-command",
    "recipe-environment",
    "platform-os",
    "platform-arch",
    "toolchain",
];

fn change(d: &WorkspaceStartingPointDescriptor, what: &str) -> WorkspaceStartingPointDescriptor {
    let mut d = d.clone();
    let i = &mut d.inputs;
    let first = i.commit_map.keys().next().cloned().unwrap();
    match what {
        "tenant" => d.tenant.push('x'),
        "source-workspace" => i.source.workspace.push('x'),
        "source-commit" => i.source.commit = format!("x{}", i.source.commit),
        "repository-commit" => i.commit_map.get_mut(&first).unwrap().commit.push('x'),
        "repository-path" => i.commit_map.get_mut(&first).unwrap().path.push_str("/moved"),
        "closure" => i.closure.push("zz-extra".into()),
        "materializer-id" => i.materializer.id.push('x'),
        "materializer-version" => i.materializer.version.push('x'),
        "materializer-protocol" => i.materializer.protocol_version += 1,
        "recipe-command" => i.recipe.commands.push(vec!["make".into()]),
        "recipe-environment" => {
            i.recipe.environment.insert("ZZ_NEW".into(), "1".into());
        }
        "platform-os" => i.platform.os = "macos".into(),
        "platform-arch" => i.platform.arch = "aarch64".into(),
        "toolchain" => {
            i.platform.toolchain.insert("zz-rustc".into(), "1".into());
        }
        other => panic!("unknown change {other}"),
    }
    d
}

proptest! {
    /// Every semantic change and the tenant change the key; incidental
    /// paths do not.
    #[test]
    fn test_starting_point_cache_key_inputs(d in descriptor(), checkout in "/[a-z]{1,8}") {
        let key = d.cache_key();
        prop_assert!(key.starts_with("wsp1-") && key.len() == 5 + 64);
        for what in SEMANTIC_CHANGES {
            prop_assert_ne!(change(&d, what).cache_key(), key.clone(), "{} must change the key", what);
        }
        let mut moved = d.clone();
        moved.incidental = IncidentalPaths {
            source_checkout: Some(PathBuf::from(checkout)),
            preparer_cache: Some(PathBuf::from("/var/cache/elsewhere")),
            materializer_executable: Some(PathBuf::from("/opt/bin/materializer")),
        };
        prop_assert_eq!(moved.cache_key(), key.clone());
        let mut reordered = d.clone();
        reordered.inputs.closure.reverse();
        prop_assert_eq!(reordered.cache_key(), key);
    }
}

/// Vacuity guard for the property: the change table covers every field of
/// the keyed value, so a new field cannot be left out of the property
/// unnoticed. The JSON of the inputs has exactly these leaves.
#[test]
fn semantic_change_table_covers_every_keyed_field() {
    let d = WorkspaceStartingPointDescriptor {
        tenant: "t".into(),
        inputs: DescriptorKeyInputs {
            source: DescriptorSource {
                workspace: "w".into(),
                commit: "c".into(),
            },
            commit_map: BTreeMap::from([(
                "r".into(),
                DescriptorRepository {
                    commit: "c".into(),
                    path: "p".into(),
                },
            )]),
            closure: vec!["r".into()],
            materializer: DescriptorMaterializer {
                id: "m".into(),
                version: "v".into(),
                protocol_version: 1,
            },
            recipe: DescriptorRecipe {
                commands: vec![],
                environment: BTreeMap::new(),
            },
            platform: DescriptorPlatform {
                os: "linux".into(),
                arch: "x86_64".into(),
                toolchain: BTreeMap::new(),
            },
        },
        incidental: IncidentalPaths::default(),
    };
    let value = serde_json::to_value(&d.inputs).unwrap();
    let fields: Vec<String> = [
        ("source", &["workspace", "commit"][..]),
        ("materializer", &["id", "version", "protocol_version"][..]),
        ("recipe", &["commands", "environment"][..]),
        ("platform", &["os", "arch", "toolchain"][..]),
    ]
    .iter()
    .flat_map(|(group, leaves)| {
        let object = value[group].as_object().unwrap();
        assert_eq!(
            object.len(),
            leaves.len(),
            "{group} gained a field the property does not change"
        );
        leaves.iter().map(move |leaf| format!("{group}.{leaf}"))
    })
    .collect();
    assert_eq!(
        value.as_object().unwrap().len(),
        6,
        "DescriptorKeyInputs gained a field"
    );
    assert_eq!(fields.len(), 10);
    // tenant + 10 leaves + commit-map commit and path + closure.
    assert_eq!(SEMANTIC_CHANGES.len(), 1 + fields.len() + 2 + 1);
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The link from a plugin the plugin host runs to its installed Extension
//! (`specs/Extensions.md` § Capability-bearing parts and grants; M9f part A).
//!
//! No mocks: a real Extension is written to disk, published into a real signed
//! registry, verified, and installed by the real EX18 transaction into a real
//! file-backed fragment owned by the organization's owner grants record layer.

mod support;

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use ah_extensions::install::{FileFragmentStore, FragmentStore, InstallRequest};
use ah_extensions::update_policy::{CheckStatus, HardCheck};
use ah_extensions::{
    GrantLayer, PartGrant, PublisherIdentity, Registry, RepositoryNarrowing, RuntimeSupport,
    TrustRoot, TrustRootScope, TrustedGrants, TrustedScope, forget_installed,
    install_verified_extension, load_extension, ui_plugin_link,
};

/// Write an Extension named `name` whose UI plugins are `(path, id)` pairs.
fn extension(root: &Path, name: &str, plugins: &[(&str, &str)]) -> PathBuf {
    let dir = root.join(name);
    let mut manifest =
        format!("name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"Link fixture.\"\n");
    for (path, id) in plugins {
        manifest.push_str(&format!("\n[[ui_plugins]]\npath = \"{path}\"\n"));
        std::fs::create_dir_all(dir.join(path)).unwrap();
        std::fs::write(
            dir.join(path).join("ah-plugin.json"),
            format!(r#"{{ "id": "{id}", "version": "1.0.0", "main": "index.mjs" }}"#),
        )
        .unwrap();
        std::fs::write(
            dir.join(path).join("index.mjs"),
            "export function activate() {}\n",
        )
        .unwrap();
    }
    std::fs::write(dir.join("extension.toml"), manifest).unwrap();
    dir
}

fn passing_checks() -> BTreeMap<HardCheck, CheckStatus> {
    HardCheck::ALL.into_iter().map(|check| (check, CheckStatus::Passed)).collect()
}

#[test]
fn the_install_record_links_each_ui_plugin_by_its_manifest_id() {
    support::logged(
        "the_install_record_links_each_ui_plugin_by_its_manifest_id",
        |log| {
            let tmp = tempfile::tempdir().unwrap();
            let source = extension(
                tmp.path(),
                "ci",
                &[("ci-status", "ci-status-panel"), ("ci-log", "ci-log")],
            );
            let publisher = PublisherIdentity::from_seed("acme", [3; 32]);
            let registry = Registry::with_trust_root(
                tmp.path().join("registry"),
                TrustRoot::empty().with_pinned(publisher.designation(), TrustRootScope::User)?,
            );
            registry
                .publish(&load_extension(&source).unwrap(), &source, &publisher)
                .unwrap();
            let artifact = registry.verify("ci", "1.0.0").unwrap();
            assert_eq!(
                artifact.ui_plugin_ids().get("ci-status").map(String::as_str),
                Some("ci-status-panel")
            );

            // The owner layer is the organization's owner grants record.
            let owner_scope = TrustedScope::org_owner_record();
            assert_eq!(owner_scope.layer(), GrantLayer::OrgOwnerRecord);
            let mut owner = TrustedGrants::empty(owner_scope);
            let mut runtime = RuntimeSupport::none();
            for envelope in artifact.part_envelopes().unwrap() {
                runtime = runtime.declare_supporting_all_of(&envelope);
                owner = owner.with_grant(
                    PartGrant::new(
                        envelope.subject().clone(),
                        artifact.revision(),
                        envelope.requested().iter().cloned(),
                    )
                    .unwrap(),
                );
            }
            let fragment = FileFragmentStore::new(tmp.path().join("owner-record.json"));
            let admin = TrustedGrants::empty(TrustedScope::of(config_core::Scope::DbOrg).unwrap());
            install_verified_extension(InstallRequest {
                artifact: &artifact,
                store_root: &tmp.path().join("store"),
                fragment: &fragment,
                owner: &owner,
                admin: &admin,
                repository: &RepositoryNarrowing::unrestricted(),
                runtime: &runtime,
                checks: &passing_checks(),
            })
            .unwrap();

            let loaded = fragment.load().unwrap().fragment;
            let link = ui_plugin_link(&loaded.document, "ci-status-panel").expect("linked");
            assert_eq!(link.extension, "ci");
            assert_eq!(link.part_id, "ci-status");
            assert_eq!(link.publisher, "acme");
            assert_eq!(link.revision, artifact.revision());
            assert_eq!(
                ui_plugin_link(&loaded.document, "ci-log").unwrap().part_id,
                "ci-log"
            );
            // A plugin no installed Extension names has no link; nor does a part id
            // used as if it were a manifest id.
            assert!(ui_plugin_link(&loaded.document, "ci-status").is_none());
            assert!(ui_plugin_link(&loaded.document, "unknown").is_none());

            // Forgetting the Extension drops its record, its pins and its links.
            let mut document = loaded.document.clone();
            let mut enforced = loaded.enforced.clone();
            assert!(enforced.iter().any(|pin| pin.starts_with("extensions.ci.")));
            assert!(forget_installed(&mut document, &mut enforced, "ci"));
            assert!(ui_plugin_link(&document, "ci-status-panel").is_none());
            assert!(!enforced.iter().any(|pin| pin.starts_with("extensions.ci.")));
            assert!(!forget_installed(&mut document, &mut enforced, "ci"));
            writeln!(log, "ok")?;
            Ok(())
        },
    );
}

#[test]
fn a_plugin_two_installed_extensions_both_name_has_no_link() {
    support::logged(
        "a_plugin_two_installed_extensions_both_name_has_no_link",
        |log| {
            let document = serde_json::json!({ "extensions": {
            "one": { "installed": { "publisher": "a", "revision": "r1",
                                    "ui-plugins": { "shared": "p" } } },
            "two": { "installed": { "publisher": "b", "revision": "r2",
                                    "ui-plugins": { "shared": "q" } } },
        } });
            assert!(ui_plugin_link(&document, "shared").is_none());
            writeln!(log, "ok")?;
            Ok(())
        },
    );
}

#[test]
fn two_ui_plugins_of_one_extension_cannot_share_a_manifest_id() {
    support::logged(
        "two_ui_plugins_of_one_extension_cannot_share_a_manifest_id",
        |log| {
            let tmp = tempfile::tempdir().unwrap();
            let source = extension(tmp.path(), "dup", &[("a", "same"), ("b", "same")]);
            let error = load_extension(&source).expect_err("duplicate ids refuse the Extension");
            assert!(
                format!("{error:#}").contains("both declare ah-plugin.json id 'same'"),
                "{error:#}"
            );
            writeln!(log, "ok")?;
            Ok(())
        },
    );
}

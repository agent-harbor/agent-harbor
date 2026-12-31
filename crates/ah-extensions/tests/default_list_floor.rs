// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which entries of a repository's `[extensions] default` list the policy floor
//! permits (`specs/Extensions.md` § "Capability-bearing parts and grants").

use ah_extensions::floor::{compose_layered_default_with_floor_in, layered_default_contributions};
use config_core::{InjectedLayer, Scope, load_all_with_injected, paths::Paths};
use serde_json::{Value, json};

/// The effective list of a repository that lists the privileged Extension `priv`,
/// with the organization's document, the person's file, and more in the repository's.
fn effective(organization: Value, person: &str, repository: &str) -> Vec<String> {
    let home = tempfile::tempdir().expect("a home");
    let repository = format!("[extensions]\ndefault = [\"priv\"]\n{repository}");
    let write = |name: &str, text: &str| {
        let file = home.path().join(name);
        std::fs::write(&file, text).expect("a file");
        file
    };
    let paths = Paths {
        system: home.path().join("no-machine-file"),
        user: write("user.toml", person),
        repo: Some(write("repo.toml", &repository)),
        repo_user: None,
        cli_config: None,
    };
    let organization = InjectedLayer::new(Scope::DbOrg, organization);
    let loaded =
        load_all_with_injected(&paths, None, &[organization]).expect("the configuration loads");
    let lists = layered_default_contributions(&loaded.provenance);
    compose_layered_default_with_floor_in(&lists, &loaded.provenance, |_| Some(true)).effective
}

/// The key of the trusted layers permits the entry: the highest of them that has it
/// decides, a pin of the organization before the person's. The repository's own key
/// permits nothing.
#[test]
fn the_key_of_trusted_layers_permits_an_entry_of_a_repositorys_list() {
    let key = |enabled: bool| format!("[extensions.priv]\nenabled = {enabled}\n");
    let organization = |enabled: bool| json!({ "extensions": { "priv": { "enabled": enabled } } });
    let pinned = |enabled: bool| {
        json!({
            "extensions": { "priv": { "enabled": enabled } },
            "enforced": ["extensions.priv.enabled"],
        })
    };
    let (yes, no, none) = (key(true), key(false), String::new());
    for (what, organization, person, repository, permitted) in [
        ("no key", json!({}), &none, &none, false),
        ("the person's true", json!({}), &yes, &none, true),
        ("the repository's true", json!({}), &none, &yes, false),
        ("the person's false", json!({}), &no, &none, false),
        (
            "the person's false, the repository's true",
            json!({}),
            &no,
            &yes,
            false,
        ),
        (
            "the organization's true",
            organization(true),
            &none,
            &none,
            true,
        ),
        (
            "the person's false over it",
            organization(true),
            &no,
            &none,
            false,
        ),
        (
            "the person's true over false",
            organization(false),
            &yes,
            &none,
            true,
        ),
        ("a pinned false", pinned(false), &yes, &none, false),
        ("a pinned true", pinned(true), &no, &none, true),
    ] {
        let expected: &[&str] = if permitted { &["priv"] } else { &[] };
        assert_eq!(
            effective(organization, person, repository),
            expected,
            "{what}"
        );
    }
}

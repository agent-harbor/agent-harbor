// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An Extension name is looked up in a store root by joining it to the root
//! (`DirExtensionStore::extension_dir`). Only a name that is one plain path
//! component resolves: an absolute path, a `..` or a separator would otherwise
//! reach any directory that holds a manifest, and with it whatever install
//! record sits beside it.

use ah_extensions::{DirExtensionStore, ExtensionStore as _};

/// Put a manifest in `dir`, so only the name rule stands between a lookup and
/// that directory.
fn manifest_in(dir: &std::path::Path) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("extension.toml"), "name = 'x'\n").unwrap();
}

#[test]
fn a_store_lookup_resolves_only_plain_names_inside_its_root() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("store");
    manifest_in(&root.join("notes"));
    manifest_in(&tmp.path().join("abs"));
    manifest_in(&tmp.path().join("x"));
    manifest_in(&tmp.path().join("b"));
    // `a/../../b` resolves through an existing `a`.
    std::fs::create_dir_all(root.join("a")).unwrap();
    manifest_in(&root.join("nested/notes"));
    manifest_in(&root.join(".hidden"));
    manifest_in(&root.join("dotted.name"));

    let store = DirExtensionStore::new(vec![root.clone()]);
    assert_eq!(store.extension_dir("notes"), Some(root.join("notes")));

    let absolute = tmp.path().join("abs");
    let absolute = absolute.to_str().unwrap();
    for crafted in [
        absolute,
        "../x",
        "a/../../b",
        "..",
        ".",
        "",
        "nested/notes",
        "nested\\notes",
        ".hidden",
        "dotted.name",
        "notes\0",
        "C:notes",
    ] {
        assert_eq!(
            store.extension_dir(crafted),
            None,
            "{crafted:?} must not resolve"
        );
    }
    assert_eq!(
        store.extension_names(),
        vec!["notes".to_string()],
        "a listed name always resolves, so the listing holds only plain names"
    );
}

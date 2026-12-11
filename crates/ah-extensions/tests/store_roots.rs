// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The on-disk Extension store roots under `$AH_HOME`
//! (`ah_extensions::store`):
//!
//! - the primary, writable root is `$AH_HOME/extensions`;
//! - a store created before the rename, `$AH_HOME/extras`, is the root while
//!   no `extensions` directory exists, so its installed Extensions are not
//!   lost;
//! - once both exist, the legacy directory is still searched, after the
//!   primary one, and each directory is searched once.
//!
//! The roots derive from `$AH_HOME` (`ah_core::ah_base_config_dir`), so the
//! test has to set that process-global variable. It is the only test in this
//! binary. `cargo test` runs a binary's tests as threads of one process, so no
//! other test can read the variable while it is set. Keep it in a binary of
//! its own.

mod support;

use std::io::Write;
use std::path::Path;

use ah_extensions::{DirExtensionStore, extensions_store_root, extensions_store_roots};
use support::logged;

/// Write `<dir>/extension.toml` for a minimal, valid Extension named `name`.
fn write_extension(dir: &Path, name: &str) {
    std::fs::create_dir_all(dir).expect("create the Extension directory");
    std::fs::write(
        dir.join("extension.toml"),
        format!("name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"The {name} fixture.\"\n"),
    )
    .expect("write extension.toml");
}

/// A fresh home's store root is `$AH_HOME/extensions`, and it is the only
/// root. A home that holds only the pre-rename `$AH_HOME/extras` store keeps
/// that store as its root and searches it once. Once `$AH_HOME/extensions`
/// exists, it is the root again, and `$AH_HOME/extras` is still searched after
/// it, so an Extension installed in either store resolves.
///
/// Kills two mutants:
/// - `crates/ah-extensions/src/store.rs:115:8: delete ! in
///   extensions_store_root`. The legacy-only home's root would be
///   `extensions`, and with both directories present it would be `extras`.
/// - `crates/ah-extensions/src/store.rs:128:31: delete ! in
///   extensions_store_roots`. The legacy-only home would list `extras` twice,
///   and with both present `extras` would not be searched at all.
#[test]
fn a_legacy_extras_store_is_the_root_until_an_extensions_store_exists_then_searched_second() {
    logged("store-roots-legacy-extras", |log| {
        let home = tempfile::tempdir()?;
        // The only test in this binary; see the module comment.
        std::env::set_var("AH_HOME", home.path());
        let extensions = home.path().join("extensions");
        let extras = home.path().join("extras");

        // A fresh home: `extensions` is the root, and the only one.
        writeln!(
            log,
            "fresh home: root {:?}, roots {:?}",
            extensions_store_root(),
            extensions_store_roots()
        )?;
        assert_eq!(
            extensions_store_root(),
            extensions,
            "a fresh home's store root is $AH_HOME/extensions"
        );
        assert_eq!(
            extensions_store_roots(),
            [extensions.clone()],
            "a fresh home searches $AH_HOME/extensions only"
        );

        // Only the pre-rename store exists: it stays the root, searched once.
        write_extension(&extras.join("legacy-tool"), "legacy-tool");
        writeln!(
            log,
            "legacy store only: root {:?}, roots {:?}",
            extensions_store_root(),
            extensions_store_roots()
        )?;
        assert_eq!(
            extensions_store_root(),
            extras,
            "while no $AH_HOME/extensions exists, the pre-rename $AH_HOME/extras store is the root"
        );
        assert_eq!(
            extensions_store_roots(),
            [extras.clone()],
            "the legacy store that is already the root is searched once, not twice"
        );

        // Both exist: `extensions` is the root and `extras` is searched after it.
        write_extension(&extensions.join("new-tool"), "new-tool");
        writeln!(
            log,
            "both stores: root {:?}, roots {:?}",
            extensions_store_root(),
            extensions_store_roots()
        )?;
        assert_eq!(
            extensions_store_root(),
            extensions,
            "once $AH_HOME/extensions exists, it is the root"
        );
        assert_eq!(
            extensions_store_roots(),
            [extensions.clone(), extras.clone()],
            "the legacy $AH_HOME/extras store is still searched, after $AH_HOME/extensions"
        );
        let store = DirExtensionStore::new(extensions_store_roots());
        assert_eq!(
            store.extension_dir("legacy-tool"),
            Some(extras.join("legacy-tool")),
            "an Extension installed in the legacy store is not lost once the new store exists"
        );
        assert_eq!(
            store.extension_dir("new-tool"),
            Some(extensions.join("new-tool")),
            "an Extension installed in the new store resolves there"
        );
        Ok(())
    });
}

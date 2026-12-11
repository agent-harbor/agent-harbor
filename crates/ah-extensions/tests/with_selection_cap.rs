// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The cap on a `--with` selection. `specs/Department-SaaS-Connectors.md`,
//! § "CLI (`--with <connector>` and `ah proposals`)", item 2, says: "At most 64
//! `--with` entries are accepted per launch or task request (a larger request
//! is refused before any lookup)". `MAX_WITH_SELECTIONS` is that cap, so a
//! request of exactly that many entries is expanded and one more is refused.
//!
//! The Extensions are real on-disk fixtures in a temporary directory, read
//! through the real `DirExtensionStore` and manifest loader; nothing is mocked.

mod support;

use std::io::Write;
use std::path::Path;

use ah_extensions::{
    DirExtensionStore, MAX_WITH_SELECTIONS, WithSelectionError, expand_connector_selection_in,
};
use support::logged;

/// Write `<root>/<name>/extension.toml` for a plain Extension. It is neither
/// a connector nor a preset, so a `--with` of it is not expanded.
fn write_plain(root: &Path, name: &str) {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).expect("create the Extension directory");
    std::fs::write(
        dir.join("extension.toml"),
        format!("name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"The {name} fixture.\"\n"),
    )
    .expect("write extension.toml");
}

/// A request of exactly `MAX_WITH_SELECTIONS` installed Extensions is
/// expanded, keeping every entry in the order given. A request of one more is
/// refused as too many, even though every entry it names is installed.
///
/// Kills `crates/ah-extensions/src/with_selection.rs:147:24: replace > with >=
/// in expand_connector_selection`. Under that mutant, a request of exactly the
/// cap is refused.
#[test]
fn a_selection_of_exactly_max_with_selections_is_expanded_and_one_more_is_refused() {
    logged("with-selection-cap", |log| {
        let root = tempfile::tempdir()?;
        let names: Vec<String> =
            (0..=MAX_WITH_SELECTIONS).map(|n| format!("plain-{n:02}")).collect();
        for name in &names {
            write_plain(root.path(), name);
        }
        let store = DirExtensionStore::new(vec![root.path().to_path_buf()]);

        let at_cap = &names[..MAX_WITH_SELECTIONS];
        let expanded = expand_connector_selection_in(at_cap, &store).map_err(|error| {
            format!(
                "a request of exactly MAX_WITH_SELECTIONS ({MAX_WITH_SELECTIONS}) installed \
                 Extensions is accepted: {error}"
            )
        })?;
        writeln!(
            log,
            "{} entries expanded to {} entries",
            at_cap.len(),
            expanded.len()
        )?;
        assert_eq!(
            expanded, at_cap,
            "every requested plain Extension is kept, in the order given"
        );

        let over_cap = expand_connector_selection_in(&names, &store);
        writeln!(log, "{} entries: {over_cap:?}", names.len())?;
        assert_eq!(
            over_cap,
            Err(WithSelectionError::TooMany {
                count: MAX_WITH_SELECTIONS + 1,
                max: MAX_WITH_SELECTIONS,
            }),
            "one entry over the cap is refused, even though every entry is installed"
        );
        Ok(())
    });
}

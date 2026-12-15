// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A key a configuration file sets under `[general]` is read at the root
//! (`loader::flatten_general_section`), so a writer that writes under
//! `[general]` checks the pins of the key the loader reads it as
//! (`config_core::provenance::loaded_key`).
//!
//! Spec: `specs/Configuration.md` § "Admin-enforced values" ("A key a writer
//! puts under `[general]` is checked by the name the loader reads it as
//! (`general.multiplexer` is `multiplexer`)"). No mocks: real system and user
//! files through the production loader.

mod support;

use config_core::paths::Paths;
use config_core::provenance::loaded_key;
use config_core::{Scope, load_all};
use support::logged;

/// A `[general]` key is read, and refused by a pin, under the root name `loaded_key` gives it, and every other key keeps its own name.
///
/// The user's file sets `ui` under `[general]` and the resolution holds it at
/// `loaded_key("general.ui")`; the system file pins `editor`, so a user-scope
/// write of `general.editor` is refused by that pin, with the message the
/// writers print.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#admin-enforced-values
#[test]
fn a_general_key_is_read_and_pinned_under_its_loaded_name() {
    logged(
        "a_general_key_is_read_and_pinned_under_its_loaded_name",
        |log| {
            for (file_key, loaded) in [
                ("general.multiplexer", "multiplexer"),
                ("general.editor", "editor"),
                ("general.ui", "ui"),
                // Not under `[general]`: read as written.
                ("editor", "editor"),
                ("general", "general"),
                ("generalized.editor", "generalized.editor"),
                ("repo.general.editor", "repo.general.editor"),
            ] {
                ensure_eq!(
                    log,
                    loaded_key(file_key),
                    loaded,
                    "the loader reads {file_key:?} as"
                );
            }

            let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
            let write = |name: &str, text: &str| -> Result<std::path::PathBuf, String> {
                let path = dir.path().join(name);
                std::fs::write(&path, text).map_err(|error| error.to_string())?;
                Ok(path)
            };
            let paths = Paths {
                system: write(
                    "system.toml",
                    "enforced = [\"editor\"]\neditor = \"nano\"\n",
                )?,
                user: write("user.toml", "[general]\nui = \"tui\"\n")?,
                repo: None,
                repo_user: None,
                cli_config: None,
            };
            let resolved =
                load_all(&paths, None).map_err(|error| format!("did not resolve: {error:#}"))?;
            log.line(format!(
                "json: {}\nlayer errors: {:?}",
                resolved.json, resolved.layer_errors
            ));
            ensure!(
                log,
                resolved.layer_errors.is_empty(),
                "both files load: {:?}",
                resolved.layer_errors
            );
            ensure_eq!(
                log,
                resolved.json.get(loaded_key("general.ui")),
                Some(&serde_json::json!("tui")),
                "the user's [general] ui is read at its loaded name"
            );
            ensure_eq!(
                log,
                resolved.provenance.winner.get(loaded_key("general.ui")),
                Some(&Scope::User),
                "and the user's file is its winner"
            );

            let refusal = resolved.provenance.refuse_pinned_write(
                "set",
                loaded_key("general.editor"),
                Scope::User,
            );
            ensure_eq!(
                log,
                refusal.as_ref().map_err(|pinned| (pinned.pinned.as_str(), pinned.pin_scope)),
                Err(("editor", Scope::System)),
                "a user write of general.editor is refused by the system pin on editor"
            );
            ensure_eq!(
                log,
                refusal.map_err(|pinned| pinned.to_string()),
                Err(
                    "Cannot set 'editor' in user scope: it is enforced by the system scope's \
                     pin on 'editor', which a user value cannot override"
                        .to_string()
                ),
                "the refusal names the key, the scopes and the pinned path"
            );
            Ok(())
        },
    );
}

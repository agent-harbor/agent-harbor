// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An operation of a sandboxed task does not start on a server whose own
//! settings sign it in to a hub by itself with a key file: for one
//! `[servers.<name>]`, any layer says `enroll = true` or `join_vault = true` and
//! any layer names `api-key-file` ([`decision`]). Nor does it start on one whose
//! settings do not load (`specs/Graph-Workflows.md` §"Operation executions").
//! [`super::sandbox_wrap`] is the one caller; taking that call out ends the
//! rule.

use std::sync::{Mutex, PoisonError};

use config_core::paths::Paths;
use serde_json::Value;

/// The files this server process read its own settings from, its `--config`
/// file included, as the `ah` that runs it noted them at start-up
/// ([`note_server_config_paths`]). `None`: the files a process finds with no
/// flag ([`config_core::paths::discover_paths`]).
static SERVER_CONFIG_PATHS: Mutex<Option<Paths>> = Mutex::new(None);

/// Note the files this process read its own settings from.
pub fn note_server_config_paths(paths: &Paths) {
    *SERVER_CONFIG_PATHS.lock().unwrap_or_else(PoisonError::into_inner) = Some(paths.clone());
}

/// `Err` with the reason when an operation of a sandboxed task may not start
/// on this server ([`refusal_for`]), with the settings read again from the
/// files the server read them from.
pub fn refuse_a_hub_key_file_setting() -> Result<(), String> {
    let paths = SERVER_CONFIG_PATHS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .unwrap_or_else(|| config_core::paths::discover_paths(None));
    refusal_for(&paths)
}

/// `Err` with the reason when the settings loaded from `paths`, every layer as
/// a server loads them (system, managed, user, the repository's, the
/// environment's and `--config`), do not load or have a layer with an error,
/// or when their layers together sign a server in by itself with a key file
/// ([`decision`]). The reason names the settings and their files, never what
/// either holds.
pub fn refusal_for(paths: &Paths) -> Result<(), String> {
    let resolved = config_core::load_all_with_policy(
        paths,
        None,
        &[],
        config_core::FileLayerPolicy::RejectInvalid,
    )
    .map_err(|error| {
        format!(
            "the operation is not started: this server's settings do not load ({error:#}). \
             Correct the file named, then start the operation again"
        )
    })?;
    if let Some(error) = resolved.layer_errors.first() {
        return Err(format!(
            "the operation is not started: this server's settings have an error ({error}). \
             Correct the file named, then start the operation again"
        ));
    }
    decision(resolved.layers.iter().map(|layer| {
        let file = layer.origin.as_deref().map_or_else(
            || format!("the {:?} layer", layer.scope),
            |origin| origin.display().to_string(),
        );
        (&layer.json, file)
    }))
}

/// The keys of a `[servers.<name>]` entry by which the host signs in to that
/// server by itself: `enroll` (`ah_cli::fleet::declared`) and `join_vault`
/// (`ah_cli::fleet::vault_join`), and the other spelling of `join_vault`.
const DECLARING_KEYS: [&str; 3] = ["enroll", "join_vault", "join-vault"];

/// The keys that name the entry's key file, in both spellings.
const KEY_FILE_KEYS: [&str; 2] = ["api_key_file", "api-key-file"];

/// `Err` with the reason when, for one `[servers.<name>]` name, any of
/// `layers` (each a layer's document and the file it was read from) declares
/// `enroll = true` or `join_vault = true` and any of them names a key file (a
/// value other than an empty string), whatever the other layers and `enabled`
/// say; or when a layer gives a declaring key a value that is not a boolean.
/// The reason names both settings and the file each stands in, never the key
/// file's path or a value.
fn decision<'a>(layers: impl IntoIterator<Item = (&'a Value, String)>) -> Result<(), String> {
    use std::collections::BTreeMap;
    // Per server name: the first declaring setting and the first key file
    // setting found, each with its file.
    let mut found: BTreeMap<String, [Option<(String, String)>; 2]> = BTreeMap::new();
    for (document, file) in layers {
        let Some(servers) = document.get("servers").and_then(Value::as_object) else {
            continue;
        };
        for (name, entry) in servers {
            let shown = name.escape_debug().to_string();
            let [declared, key_file] = found.entry(name.clone()).or_default();
            for key in DECLARING_KEYS {
                match entry.get(key) {
                    None | Some(Value::Bool(false)) => {}
                    Some(Value::Bool(true)) => {
                        declared.get_or_insert_with(|| {
                            (format!("servers.{shown}.{key}"), file.clone())
                        });
                    }
                    Some(_) => {
                        return Err(format!(
                            "the operation is not started: this server's settings have an \
                             error: `servers.{shown}.{key}` (in {file}) is not `true` or \
                             `false`. Correct the setting, then start the operation again"
                        ));
                    }
                }
            }
            for key in KEY_FILE_KEYS {
                if entry
                    .get(key)
                    .is_some_and(|value| !value.is_null() && value.as_str() != Some(""))
                {
                    key_file
                        .get_or_insert_with(|| (format!("servers.{shown}.{key}"), file.clone()));
                }
            }
        }
    }
    for (name, [declared, key_file]) in found {
        if let (Some((declared, declared_in)), Some((key_file, key_file_in))) = (declared, key_file)
        {
            let shown = name.escape_debug();
            return Err(format!(
                "the operation is not started: operations of sandboxed tasks do not run on a \
                 server whose settings sign it in to a hub by itself with a key file: \
                 `{declared}` (in {declared_in}) with `{key_file}` (in {key_file_in}). Run them \
                 on a server whose settings do not, or take `servers.{shown}.enroll` and \
                 `servers.{shown}.join_vault`, or `servers.{shown}.api-key-file`, out of this \
                 entry in every file that has them; `enabled = false` is not enough"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The decision on `layers`, each a document and the file it stands for.
    fn decided(layers: &[(Value, &str)]) -> Result<(), String> {
        decision(layers.iter().map(|(document, file)| (document, (*file).to_string())))
    }

    fn hub(fields: Value) -> Value {
        serde_json::json!({ "servers": { "hub": fields } })
    }

    #[test]
    fn each_declaring_key_with_each_spelling_of_the_key_file_is_refused_and_named() {
        for declaring in DECLARING_KEYS {
            for key_file in KEY_FILE_KEYS {
                let mut fields = serde_json::json!({ "url": "https://hub.example" });
                fields[declaring] = Value::Bool(true);
                fields[key_file] = serde_json::json!("/nonexistent/hub-key");
                let refused = decided(&[(hub(fields), "/etc/a.toml")])
                    .expect_err("a declaration with a key file is refused");
                for said in [
                    format!("`servers.hub.{declaring}` (in /etc/a.toml)"),
                    format!("`servers.hub.{key_file}` (in /etc/a.toml)"),
                ] {
                    assert!(refused.contains(&said), "{said}: {refused}");
                }
                assert!(!refused.contains("/nonexistent/hub-key"), "{refused}");
            }
        }
    }

    #[test]
    fn the_two_settings_in_two_layers_are_one_server_and_each_file_is_named() {
        let refused = decided(&[
            (hub(serde_json::json!({ "enroll": true })), "/m.toml"),
            (
                hub(serde_json::json!({ "enroll": false, "api_key_file": "/k" })),
                "/u.toml",
            ),
        ])
        .expect_err("any layer's enroll = true counts");
        assert!(
            refused.contains("`servers.hub.enroll` (in /m.toml)"),
            "{refused}"
        );
        assert!(
            refused.contains("`servers.hub.api_key_file` (in /u.toml)"),
            "{refused}"
        );
    }

    #[test]
    fn entries_without_both_settings_are_not_refused() {
        for fields in [
            serde_json::json!({ "api-key-file": "/k" }),
            serde_json::json!({ "enroll": false, "join_vault": false, "api-key-file": "/k" }),
            serde_json::json!({ "enroll": true, "api-key-file": "" }),
            serde_json::json!({ "enroll": true, "join_vault": true }),
        ] {
            decided(&[(hub(fields.clone()), "/u.toml")])
                .unwrap_or_else(|reason| panic!("{fields}: {reason}"));
        }
        decided(&[
            (
                serde_json::json!({ "servers": { "a": { "enroll": true } } }),
                "/u.toml",
            ),
            (
                serde_json::json!({ "servers": { "b": { "api-key-file": "/k" } } }),
                "/u.toml",
            ),
        ])
        .expect("two different servers");
    }

    #[test]
    fn a_disabled_entry_is_refused_too() {
        decided(&[(
            hub(serde_json::json!({ "enroll": true, "enabled": false, "api-key-file": "/k" })),
            "/u.toml",
        )])
        .expect_err("enabled = false is no exemption");
    }

    #[test]
    fn a_declaring_key_that_is_not_a_boolean_is_an_error_in_the_settings() {
        for declaring in DECLARING_KEYS {
            let mut fields = serde_json::json!({});
            fields[declaring] = serde_json::json!("yes");
            let refused = decided(&[(hub(fields), "/u.toml")]).expect_err("an error");
            assert!(
                refused.contains(&format!("`servers.hub.{declaring}` (in /u.toml) is not")),
                "{refused}"
            );
        }
    }
}

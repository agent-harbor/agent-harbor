// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The legacy `[[server]]` array-of-tables is read as the `[servers.<name>]`
//! connected-server catalog (`specs/Configuration.md` § "Connected Server
//! Catalog", `specs/Remote-Mode.md` §6, Remote-Mode M3): a configuration that
//! still declares its servers the old way loads without a schema fault, and
//! `remote-server = <name>` / `--server <name>` find the entry by name, both
//! through the layered loader (what `ah login` and the daemon's declared
//! enrollments read) and through `parse_servers_catalog` (what `ah servers`
//! and the daemon's `servers` reload read).
//!
//! No mocks: real TOML files through the real loader.

mod support;

use ah_config_types::server::{ServerAuthMode, ServersFile, parse_servers_catalog};
use config_core::{load_all, paths::Paths};
use support::logged;

/// A user configuration in the legacy form, with the keyed form beside it.
///
/// - `office-1` exists only as a legacy entry and is what `remote-server`
///   names;
/// - `office-3` is a legacy entry that carries a key file, so it reads as an
///   `api_key` entry, as `ah servers add --api-key-file` records one;
/// - `office-2` is declared in both forms: the keyed table is the catalog's
///   own spelling and keeps its entry;
/// - the last entry has no name, so it cannot be keyed: it is not aliased,
///   and the layer still loads.
const LEGACY_CONFIG: &str = r#"remote-server = "office-1"

[[server]]
name = "office-1"
url  = "https://ah.office-1.corp/api"

[[server]]
name = "office-2"
url  = "https://legacy.office-2.corp/api"

[[server]]
name = "office-3"
url  = "https://ah.office-3.corp/api"
api-key-file = "~/.config/agent-harbor/keys/office-3.apikey"

[[server]]
url = "https://nameless.corp/api"

[servers.office-2]
url = "https://ah.office-2.corp/api"
auth_mode = "header"
user_id = "alice"
"#;

fn user_only_paths(dir: &std::path::Path, user: &str) -> Paths {
    let path = dir.join("config.toml");
    std::fs::write(&path, user).expect("write config");
    Paths {
        system: dir.join("nonexistent-system.toml"),
        user: path,
        repo: None,
        repo_user: None,
        cli_config: None,
    }
}

fn check(condition: bool, what: impl Into<String>) -> Result<(), String> {
    if condition { Ok(()) } else { Err(what.into()) }
}

#[test]
#[serial_test::serial(env)]
fn test_legacy_server_array_aliases_to_servers_catalog() {
    logged(
        "test_legacy_server_array_aliases_to_servers_catalog",
        |log| {
            let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
            let paths = user_only_paths(tmp.path(), LEGACY_CONFIG);

            // 1. The layered loader: no schema fault, and the merged document
            //    carries the legacy entries under `servers.<name>`.
            let resolved = load_all(&paths, None).map_err(|e| format!("load_all: {e:#}"))?;
            log.line(format!("layer_errors: {:?}", resolved.layer_errors));
            log.line(format!("servers: {}", resolved.json["servers"]));
            check(
                resolved.layer_errors.is_empty(),
                format!("the legacy layer must load: {:?}", resolved.layer_errors),
            )?;
            let remote_server = resolved.json["remote-server"]
                .as_str()
                .ok_or("remote-server is not set in the merged document")?
                .to_string();
            check(
                remote_server == "office-1",
                format!("remote-server = {remote_server}"),
            )?;

            let merged: ServersFile =
                serde_json::from_value(serde_json::json!({ "servers": resolved.json["servers"] }))
                    .map_err(|e| format!("the merged [servers] catalog does not parse: {e}"))?;
            let named = merged.servers.get(&remote_server).ok_or_else(|| {
                format!(
                    "remote-server = {remote_server} names no catalog entry; catalog: {:?}",
                    merged.servers.keys().collect::<Vec<_>>()
                )
            })?;
            check(
                named.url == "https://ah.office-1.corp/api",
                format!("office-1 url {}", named.url),
            )?;
            check(
                named.auth_mode == ServerAuthMode::Header && named.enabled,
                format!("office-1 reads as an enabled header entry: {named:?}"),
            )?;
            check(
                named.validate().is_ok(),
                format!("the aliased entry must validate: {:?}", named.validate()),
            )?;
            let keyed = merged.servers.get("office-2").ok_or("office-2 missing")?;
            check(
                keyed.url == "https://ah.office-2.corp/api"
                    && keyed.user_id.as_deref() == Some("alice"),
                format!("the keyed office-2 entry keeps its own fields: {keyed:?}"),
            )?;
            let with_key = merged.servers.get("office-3").ok_or("office-3 missing")?;
            check(
                with_key.auth_mode == ServerAuthMode::ApiKey
                    && with_key.api_key_file.is_some()
                    && with_key.validate().is_ok(),
                format!("office-3 reads as an api_key entry with its key file: {with_key:?}"),
            )?;
            check(
                merged.servers.len() == 3,
                format!(
                    "exactly the three named servers: {:?}",
                    merged.servers.keys().collect::<Vec<_>>()
                ),
            )?;

            // 2. The catalog parser `ah servers` and the daemon's reload use:
            //    the same entries from the same file body.
            let catalog = parse_servers_catalog(LEGACY_CONFIG)
                .map_err(|e| format!("parse_servers_catalog: {e}"))?;
            log.line(format!("catalog: {:?}", catalog.keys().collect::<Vec<_>>()));
            check(
                catalog == merged.servers,
                format!(
                    "the file catalog and the merged catalog differ: {catalog:?} vs {:?}",
                    merged.servers
                ),
            )?;
            Ok(())
        },
    );
}

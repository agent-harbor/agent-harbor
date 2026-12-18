// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A layer that does not load is reported with faults that tell the operator
//! what to fix, without quoting a value from the file
//! (`specs/Configuration.md` §"A layer that does not load"; the doc comments of
//! `config_core::loader::schema_faults` and `retired_key_faults`):
//!
//! - a schema failure names the failing key and a reason derived from the
//!   schema: for a value outside its key's `pattern`, the pattern it must match;
//! - every key under the retired `[extras]` table is a fault naming its
//!   `[extensions]` replacement, and an empty retired table is a key of its
//!   own, so `[extras.figma]` with nothing in it is still reported.
//!
//! No mocks: real files in a temporary directory through the production loader.

mod support;

use std::path::{Path, PathBuf};

use ah_config_types::llm_proxy::CA_SHA256_PATTERN;
use config_core::paths::Paths;
use config_core::{LayerFault, LayerLoadErrorKind, Scope, load_all};
use support::{TestLog, logged};

/// Paths whose only file layer is the user file `dir/user.toml`, holding
/// `contents`.
fn user_file(dir: &Path, contents: &str) -> Result<(Paths, PathBuf), String> {
    let user = dir.join("user.toml");
    std::fs::write(&user, contents).map_err(|error| error.to_string())?;
    let paths = Paths {
        system: dir.join("absent-system.toml"),
        user: user.clone(),
        repo: None,
        repo_user: None,
        cli_config: None,
    };
    Ok((paths, user))
}

/// Resolve a user file of `contents` and return the faults of its one load
/// error, after checking it was the user file that did not load, as invalid.
fn faults_of_user_file(log: &TestLog, contents: &str) -> Result<Vec<LayerFault>, String> {
    let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let (paths, user) = user_file(dir.path(), contents)?;
    let resolved =
        load_all(&paths, None).map_err(|error| format!("the lenient load failed: {error:#}"))?;
    log.line(format!("{contents:?}: {:?}", resolved.layer_errors));
    ensure_eq!(
        log,
        resolved.layer_errors.len(),
        1,
        "{contents:?}: exactly the user file did not load"
    );
    let error = &resolved.layer_errors[0];
    ensure_eq!(
        log,
        error.scope,
        Scope::User,
        "{contents:?}: the error's scope"
    );
    ensure_eq!(
        log,
        error.path.clone(),
        user,
        "{contents:?}: the error's file"
    );
    ensure_eq!(
        log,
        error.kind,
        LayerLoadErrorKind::Invalid,
        "{contents:?}: the error's kind"
    );
    ensure_eq!(
        log,
        resolved.json.get("editor"),
        None,
        "{contents:?}: the file's valid key is not merged either"
    );
    Ok(error.faults.clone())
}

/// A value that does not match its key's schema pattern is reported at that
/// key with the pattern it must match, and the report never quotes the value.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#a-layer-that-does-not-load
#[test]
fn a_value_outside_its_keys_pattern_is_reported_with_the_pattern() {
    logged(
        "a_value_outside_its_keys_pattern_is_reported_with_the_pattern",
        |log| {
            // PREMISE: a fingerprint of 64 hexadecimal digits loads.
            let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
            let fingerprint = "ab".repeat(32);
            let (paths, _) = user_file(
                dir.path(),
                &format!("editor = \"vim\"\n[llm-proxy]\nca-sha256 = \"{fingerprint}\"\n"),
            )?;
            let resolved = load_all(&paths, None).map_err(|error| format!("{error:#}"))?;
            ensure!(
                log,
                resolved.layer_errors.is_empty(),
                "a valid fingerprint loads: {:?}",
                resolved.layer_errors
            );

            let faults = faults_of_user_file(
                log,
                "editor = \"vim\"\n[llm-proxy]\nca-sha256 = \"not-a-fingerprint-0xQ\"\n",
            )?;
            let at_key: Vec<&String> = faults
                .iter()
                .filter_map(|fault| match fault {
                    LayerFault::Key { key, problem } if key == "llm-proxy.ca-sha256" => {
                        Some(problem)
                    }
                    _ => None,
                })
                .collect();
            ensure_eq!(
                log,
                at_key.len(),
                1,
                "one fault at llm-proxy.ca-sha256: {faults:?}"
            );
            ensure!(
                log,
                at_key[0].contains(CA_SHA256_PATTERN),
                "the reason names the pattern the value must match ({CA_SHA256_PATTERN}): {}",
                at_key[0]
            );
            let rendered = LayerFault::join(&faults);
            ensure!(
                log,
                !rendered.contains("not-a-fingerprint"),
                "the fault quotes the value: {rendered}"
            );
            Ok(())
        },
    );
}

/// An empty table under the retired `[extras]` table, and an empty `[extras]`
/// itself, make the layer invalid with a fault naming the table and its
/// `[extensions]` replacement, as a key under it does.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#a-layer-that-does-not-load
#[test]
fn an_empty_retired_extras_table_is_reported_with_its_replacement() {
    logged(
        "an_empty_retired_extras_table_is_reported_with_its_replacement",
        |log| {
            for (contents, key, replacement) in [
                (
                    "editor = \"vim\"\n[extras.figma]\n",
                    "extras.figma",
                    "extensions.figma",
                ),
                ("editor = \"vim\"\n[extras]\n", "extras", "extensions"),
                // The positive control: a key under the same table is
                // reported by its own path.
                (
                    "editor = \"vim\"\n[extras.figma]\ndisabled = true\n",
                    "extras.figma.disabled",
                    "extensions.figma.disabled",
                ),
            ] {
                let faults = faults_of_user_file(log, contents)?;
                ensure!(
                    log,
                    faults.iter().any(|fault| matches!(
                        fault,
                        LayerFault::Key { key: named, problem }
                            if named == key && problem.contains(replacement)
                    )),
                    "{contents:?}: a fault names {key} and {replacement}: {faults:?}"
                );
            }
            Ok(())
        },
    );
}

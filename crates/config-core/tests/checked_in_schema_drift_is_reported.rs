// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How the consistency gate for the checked-in configuration schema
//! (`config_core::schema_gate`, shared with `build.rs`) reports a
//! `specs/config.schema.expected.json` that no longer matches the generated
//! schema: every kind of drift is described at its RFC 6901 pointer, the
//! description is bounded the same way whatever the drift, and each message
//! names the file in a form that can be pasted from any working directory.
//!
//! Spec: the `schema_gate` module documentation ("the generated artifact is
//! verified, never silently rewritten, and the failure names the exact command
//! that regenerates it") and its public functions' doc comments
//! ([`describe_differences`], [`verify_or_update`]).

mod support;

use config_core::schema_gate::{
    EXPECTED_SCHEMA_PATH, GateOutcome, REGENERATE_COMMAND, describe_differences, stale_message,
    verify_or_update,
};
use serde_json::{Map, Value, json};
use support::logged;

/// An array that gained or lost entries is a difference, reported at the
/// array's own pointer.
///
/// A schema change as small as one more enum value must fail the gate with a
/// description of where: element-by-element comparison of the entries both
/// arrays share would find nothing to describe.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#configuration-schema-validation--evolution
#[test]
fn an_array_that_changed_length_is_reported_at_its_pointer() {
    logged(
        "an_array_that_changed_length_is_reported_at_its_pointer",
        |log| {
            let schema = |values: Value| json!({"properties": {"mode": {"enum": values}}});
            let two = schema(json!(["dynamic", "static"]));
            let three = schema(json!(["dynamic", "static", "disabled"]));
            for (label, expected, generated) in [
                ("an entry was added", &two, &three),
                ("an entry was removed", &three, &two),
            ] {
                let differences = describe_differences(expected, generated);
                log.line(format!("{label}: {differences:?}"));
                ensure!(
                    log,
                    differences.iter().any(|line| line.starts_with("/properties/mode/enum:")),
                    "{label}: the array is reported at /properties/mode/enum: {differences:?}"
                );
            }

            // The gate fails on it, naming the pointer, and leaves the file alone.
            let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
            let path = dir.path().join(EXPECTED_SCHEMA_PATH);
            ensure_eq!(
                log,
                verify_or_update(&path, two.clone(), true),
                Ok(GateOutcome::Regenerated),
                "the checked-in file is written on request"
            );
            let committed = std::fs::read_to_string(&path).map_err(|error| error.to_string())?;
            let error = match verify_or_update(&path, three, false) {
                Err(error) => error,
                Ok(outcome) => {
                    return Err(format!("a grown enum verified as {outcome:?}"));
                }
            };
            log.line(format!("gate error:\n{error}"));
            ensure!(
                log,
                error.contains("is stale") && error.contains("/properties/mode/enum"),
                "the failure names the drifted array"
            );
            ensure!(
                log,
                error.contains(REGENERATE_COMMAND),
                "the failure names the regeneration command"
            );
            ensure_eq!(
                log,
                std::fs::read_to_string(&path).map_err(|error| error.to_string())?,
                committed,
                "the failing gate did not rewrite the file"
            );
            Ok(())
        },
    );
}

/// The number of differences described is bounded alike whether keys were added, removed or changed, and every difference described is printed in the failure message.
///
/// A wholesale schema change can differ in hundreds of places; the gate
/// quotes the first handful and says more were not shown. The bound is one
/// bound: it does not depend on whether the drift is in values or in keys.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#configuration-schema-validation--evolution
#[test]
fn the_reported_differences_are_bounded_alike_for_every_kind_of_drift() {
    logged(
        "the_reported_differences_are_bounded_alike_for_every_kind_of_drift",
        |log| {
            let keyed = |offset: i64| -> Value {
                (0..200)
                    .map(|index: i64| (format!("key{index:03}"), json!(index + offset)))
                    .collect::<Map<String, Value>>()
                    .into()
            };
            let empty = json!({});
            let cases = [
                ("changed values", keyed(0), keyed(1)),
                ("added keys", empty.clone(), keyed(0)),
                ("removed keys", keyed(0), empty),
            ];
            let mut counts = Vec::new();
            for (label, expected, generated) in &cases {
                let differences = describe_differences(expected, generated);
                log.line(format!("{label}: {} differences", differences.len()));
                ensure!(
                    log,
                    !differences.is_empty() && differences.len() < 200,
                    "{label}: a bounded, non-empty description ({} lines)",
                    differences.len()
                );
                let message = stale_message(EXPECTED_SCHEMA_PATH, &differences);
                for line in &differences {
                    ensure!(
                        log,
                        message.contains(line.as_str()),
                        "{label}: the message prints the described difference {line:?}"
                    );
                }
                ensure!(
                    log,
                    message.contains("further differences not shown"),
                    "{label}: the message says more differences exist"
                );
                counts.push(differences.len());
            }
            ensure!(
                log,
                counts.windows(2).all(|pair| pair[0] == pair[1]),
                "one bound for every kind of drift: {counts:?}"
            );
            Ok(())
        },
    );
}

/// Every failure message names the schema file repo-relative when the path is the checked-in artifact's, and in full otherwise.
///
/// The gate runs from build scripts and tests in any working directory, so
/// the path in its message must be one a developer can paste.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#configuration-schema-validation--evolution
#[test]
fn failure_messages_name_the_schema_file_where_it_can_be_found() {
    logged(
        "failure_messages_name_the_schema_file_where_it_can_be_found",
        |log| {
            let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
            // A checkout: the artifact's `specs/` directory exists, so a missing
            // artifact is a failure rather than a vendored build to skip.
            let checked_in = dir.path().join(EXPECTED_SCHEMA_PATH);
            let elsewhere = dir.path().join("elsewhere").join("schema.json");
            for path in [&checked_in, &elsewhere] {
                std::fs::create_dir_all(path.parent().ok_or("a schema path has a parent")?)
                    .map_err(|error| error.to_string())?;
            }
            let checkout = dir.path().display().to_string();
            let generated = json!({"title": "SchemaRoot", "type": "object"});
            let stale = json!({"title": "SchemaRoot", "type": "string"});

            for (path, named) in [
                (&checked_in, EXPECTED_SCHEMA_PATH.to_string()),
                (&elsewhere, elsewhere.display().to_string()),
            ] {
                let mut messages = Vec::new();
                // Missing, inside a directory that exists.
                let missing = verify_or_update(path, generated.clone(), false);
                messages.push(("missing", "is missing or unreadable", missing));
                // Stale.
                verify_or_update(path, stale.clone(), true)?;
                let stale_error = verify_or_update(path, generated.clone(), false);
                messages.push(("stale", "is stale", stale_error));
                // Not JSON.
                std::fs::write(path, "not json").map_err(|error| error.to_string())?;
                let invalid = verify_or_update(path, generated.clone(), false);
                messages.push(("unparseable", "is not valid JSON", invalid));

                for (label, says, outcome) in messages {
                    log.line(format!("{}: {label} -> {outcome:?}", path.display()));
                    let Err(message) = outcome else {
                        return Err(format!("{}: a {label} file verified", path.display()));
                    };
                    ensure!(
                        log,
                        message.starts_with(&format!("{named} {says}")),
                        "a {label} file is named {named:?}"
                    );
                    if path == &checked_in {
                        // Repo-relative: without the directory the checkout
                        // happens to be in.
                        ensure!(
                            log,
                            !message.contains(&checkout),
                            "the {label} message leaves out {checkout:?}"
                        );
                    }
                }
            }
            Ok(())
        },
    );
}

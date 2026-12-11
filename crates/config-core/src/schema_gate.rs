// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The consistency gate for the checked-in configuration JSON Schema.
//!
//! `specs/config.schema.expected.json` is a **generated, checked-in** artifact:
//! `build.rs` renders it from the `SchemaRoot` mirror it carries, and the file
//! in `specs/` is the reviewable record of the resulting configuration surface.
//! Because it is generated, the two can disagree; because it is checked in,
//! somebody has to notice when they do.
//!
//! This module is that "notice". It follows the convention established by
//! `ah_domain_types::convergence` (see `generated_typescript_is_in_sync`): the
//! generated artifact is **verified, never silently rewritten**, and the failure
//! names the exact command that regenerates it. Setting `AH_UPDATE_GENERATED`
//! — the repository-wide opt-in for refreshing generated source artifacts —
//! switches the gate from verifying to writing.
//!
//! ## Why this is not just a style preference
//!
//! The previous behaviour was "rewrite the file whenever it differs", inside a
//! build script. A build script that edits a *tracked* file turns every
//! cargo-invoking pre-commit hook into a source of worktree mutations: prek
//! snapshots the worktree before the first hook and re-diffs after each one, so
//! such a write surfaces as `files were modified by this hook` on a checkout the
//! developer never touched. Verification has no such failure mode.
//!
//! `milestones/Configuration.status.md` already claims "Build fails when
//! schema differs from expected"; before this module, it did not.
//!
//! ## Shared with `build.rs`
//!
//! `build.rs` pulls this file in with `#[path = "src/schema_gate.rs"]` so the
//! gate has exactly one implementation and can be unit-tested by the normal test
//! suite (a build script cannot). Keep it dependent on `serde_json` and `std`
//! only — build scripts see `[build-dependencies]`, not `[dependencies]`.

use std::{fs, io, path::Path};

use serde_json::Value;

/// Where the generated schema is checked in, relative to the repository root.
pub const EXPECTED_SCHEMA_PATH: &str = "specs/config.schema.expected.json";

/// The deliberate regeneration path, quoted verbatim in every failure message.
pub const REGENERATE_COMMAND: &str = "just regen-config-schema";

/// Environment variable that flips the gate from verifying to regenerating.
///
/// Shared with `ah_domain_types::convergence`, which uses the same name for the
/// same purpose.
pub const UPDATE_ENV_VAR: &str = "AH_UPDATE_GENERATED";

/// Upper bound on the number of differences quoted in a failure message. A
/// wholesale schema change can differ in hundreds of places, and a wall of them
/// is less useful than the first handful plus a count.
const MAX_REPORTED_DIFFERENCES: usize = 25;

/// What the gate did, for callers that want to report it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateOutcome {
    /// The checked-in file matched the generated schema.
    Verified,
    /// `AH_UPDATE_GENERATED` was set and the file was (re)written.
    Regenerated,
    /// The `specs/` directory is absent, so this is not a full repository
    /// checkout (a vendored or packaged copy of the crate). Nothing to verify.
    SkippedOutsideRepository,
}

/// Recursively sort object keys so two schemas can be compared for meaning
/// rather than for `preserve_order` emission order.
pub fn canonicalize_json(value: Value) -> Value {
    match value {
        Value::Object(obj) => {
            let mut sorted: Vec<_> = obj.into_iter().collect();
            sorted.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(sorted.into_iter().map(|(k, v)| (k, canonicalize_json(v))).collect())
        }
        Value::Array(arr) => Value::Array(arr.into_iter().map(canonicalize_json).collect()),
        other => other,
    }
}

/// Render a canonicalized schema exactly as it is checked in.
///
/// Deliberately `to_string_pretty` with **no trailing newline**: that is the
/// byte form already committed, and `*.json` is in `.prettierignore`, so nothing
/// else in the tree will reformat it. Changing this function changes the
/// committed bytes and will fail the gate until the file is regenerated.
pub fn render(canonical: &Value) -> String {
    serde_json::to_string_pretty(canonical).expect("a JSON Schema always serializes")
}

/// Describe where `expected` and `generated` disagree, as JSON-pointer paths.
///
/// Returns an empty vector when they are equal. Paths use RFC 6901 pointer
/// syntax (`/properties/ui/type`) so they can be pasted into a JSON tool.
///
/// <https://datatracker.ietf.org/doc/html/rfc6901>
pub fn describe_differences(expected: &Value, generated: &Value) -> Vec<String> {
    let mut out = Vec::new();
    collect_differences("", expected, generated, &mut out);
    out
}

fn collect_differences(pointer: &str, expected: &Value, generated: &Value, out: &mut Vec<String>) {
    if out.len() >= MAX_REPORTED_DIFFERENCES || expected == generated {
        return;
    }
    let here = if pointer.is_empty() {
        "(root)"
    } else {
        pointer
    };
    match (expected, generated) {
        (Value::Object(lhs), Value::Object(rhs)) => {
            // Both maps are already key-sorted by `canonicalize_json`, but be
            // total rather than assume it: gather the union and walk it sorted.
            let mut keys: Vec<&String> = lhs.keys().chain(rhs.keys()).collect();
            keys.sort();
            keys.dedup();
            for key in keys {
                // RFC 6901 escaping: `~` -> `~0`, `/` -> `~1`.
                let child = format!("{pointer}/{}", key.replace('~', "~0").replace('/', "~1"));
                match (lhs.get(key), rhs.get(key)) {
                    (Some(l), Some(r)) => collect_differences(&child, l, r, out),
                    (Some(_), None) => push(
                        out,
                        format!(
                            "{child}: present in the checked-in file, absent from the generated schema"
                        ),
                    ),
                    (None, Some(_)) => push(
                        out,
                        format!(
                            "{child}: absent from the checked-in file, present in the generated schema"
                        ),
                    ),
                    (None, None) => unreachable!("key came from one of the two maps"),
                }
            }
        }
        (Value::Array(lhs), Value::Array(rhs)) if lhs.len() == rhs.len() => {
            for (index, (l, r)) in lhs.iter().zip(rhs.iter()).enumerate() {
                collect_differences(&format!("{pointer}/{index}"), l, r, out);
            }
        }
        _ => push(
            out,
            format!(
                "{here}: checked-in {} != generated {}",
                summarize(expected),
                summarize(generated)
            ),
        ),
    }
}

fn push(out: &mut Vec<String>, line: String) {
    if out.len() < MAX_REPORTED_DIFFERENCES {
        out.push(line);
    }
}

/// One-line, length-capped rendering of a JSON value for a diff line.
fn summarize(value: &Value) -> String {
    const MAX: usize = 120;
    let rendered = value.to_string();
    if rendered.chars().count() <= MAX {
        return rendered;
    }
    let truncated: String = rendered.chars().take(MAX).collect();
    format!("{truncated}… ({} bytes total)", rendered.len())
}

/// The message printed when the checked-in schema is stale.
///
/// Kept separate from the I/O so the exact wording is unit-testable.
pub fn stale_message(display_path: &str, differences: &[String]) -> String {
    let mut message = format!(
        "{display_path} is stale: it no longer matches the schema that \
         `config-core`'s build script generates from `SchemaRoot`.\n\n"
    );
    for line in differences.iter().take(MAX_REPORTED_DIFFERENCES) {
        message.push_str("    ");
        message.push_str(line);
        message.push('\n');
    }
    if differences.len() >= MAX_REPORTED_DIFFERENCES {
        message.push_str("    … further differences not shown\n");
    }
    message.push_str(&format!(
        "\nThis file is a generated artifact that is checked in on purpose: it is the \
         reviewable record of the configuration surface. The build refuses to rewrite \
         it behind your back, because a build script that edits a tracked file makes \
         every cargo-invoking pre-commit hook report \"files were modified by this \
         hook\".\n\nRegenerate it deliberately, then review and commit the diff:\n\n    \
         {REGENERATE_COMMAND}\n"
    ));
    message
}

/// The message printed when the checked-in schema is missing from a checkout
/// that plainly should have it.
pub fn missing_message(display_path: &str, cause: &io::Error) -> String {
    format!(
        "{display_path} is missing or unreadable ({cause}), but its `specs/` directory \
         exists, so this is a repository checkout that should carry it. Restore it from \
         git, or regenerate it with:\n\n    {REGENERATE_COMMAND}\n"
    )
}

/// Verify (or, with `update`, regenerate) the checked-in schema.
///
/// `generated` is the freshly rendered schema; it is canonicalized here, so
/// callers may pass it in any key order.
///
/// Returns `Err(message)` with a ready-to-print, developer-facing explanation.
/// The gate never writes unless `update` is true, with one deliberate exception
/// that is not an exception at all: it also never writes when the file is
/// absent, it fails instead. Silently materializing a tracked file is how the
/// previous implementation hid drift for as long as it did.
pub fn verify_or_update(
    expected_path: &Path,
    generated: Value,
    update: bool,
) -> Result<GateOutcome, String> {
    let display_path = display_path(expected_path);
    let canonical = canonicalize_json(generated);

    if update {
        if let Some(parent) = expected_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        }
        fs::write(expected_path, render(&canonical))
            .map_err(|e| format!("failed to write {display_path}: {e}"))?;
        return Ok(GateOutcome::Regenerated);
    }

    let raw = match fs::read_to_string(expected_path) {
        Ok(raw) => raw,
        Err(error) => {
            // A vendored or packaged copy of this crate does not ship `specs/`.
            // There is nothing to verify there, and failing would make the crate
            // unbuildable outside a full checkout.
            let specs_dir_present = expected_path.parent().map(Path::is_dir).unwrap_or(false);
            if !specs_dir_present && error.kind() == io::ErrorKind::NotFound {
                return Ok(GateOutcome::SkippedOutsideRepository);
            }
            return Err(missing_message(&display_path, &error));
        }
    };

    let expected: Value = serde_json::from_str(&raw).map_err(|error| {
        format!(
            "{display_path} is not valid JSON ({error}). It is a generated artifact; \
             regenerate it with:\n\n    {REGENERATE_COMMAND}\n"
        )
    })?;
    let expected = canonicalize_json(expected);

    if expected == canonical {
        return Ok(GateOutcome::Verified);
    }
    Err(stale_message(
        &display_path,
        &describe_differences(&expected, &canonical),
    ))
}

/// Render a path for humans: repo-relative when we can recognize it, absolute
/// otherwise. Keeps failure messages copy-pasteable from any working directory.
fn display_path(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    match text.find(EXPECTED_SCHEMA_PATH) {
        Some(_) => EXPECTED_SCHEMA_PATH.to_string(),
        None => text,
    }
}

/// The definition [`factor_agent_forms`] moves the shared part of the agent
/// tables into.
pub const AGENT_FORMS_DEFINITION: &str = "AgentForms";

/// Write the keys every `agent-config.agents.<agent>` table shares once
/// (SAC-M12).
///
/// The generator inlines every subschema, and each of the 18 agent tables
/// (one struct per agent, so each can refuse the others' keys) carries the
/// same per-agent forms of the shared keys: inlined, they made the checked-in
/// schema 820 KB, close to the repository's 1 MiB file guard. This moves the
/// properties that are identical in every agent table into
/// `definitions.AgentForms` and has each table reference it, keeping only its
/// own keys (`native-files` and the agent's own settings) beside the
/// reference. `additionalProperties: false` becomes `unevaluatedProperties:
/// false`, which counts the referenced properties as evaluated (JSON Schema
/// 2019-09 § 9.3.2.4, <https://json-schema.org/draft/2019-09/json-schema-core#rfc.section.9.3.2.4>),
/// so each table accepts and refuses exactly the documents it did. The
/// definition has no `type`, so a table that is `null` is still accepted.
pub fn factor_agent_forms(schema: &mut Value) {
    let Some(agents) = schema
        .pointer_mut("/properties/agent-config/properties/agents/properties")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    let tables: Vec<&serde_json::Map<String, Value>> = agents
        .values()
        .filter_map(|table| table.get("properties").and_then(Value::as_object))
        .collect();
    let Some(first) = tables.first() else {
        return;
    };
    let shared: serde_json::Map<String, Value> = first
        .iter()
        .filter(|(key, value)| tables.iter().all(|table| table.get(key.as_str()) == Some(value)))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    if shared.is_empty() {
        return;
    }
    for table in agents.values_mut() {
        let Some(object) = table.as_object_mut() else {
            continue;
        };
        // Only a table the shared keys were taken from references them: a
        // table with no `properties` (one that admits no key) would
        // otherwise gain every shared key once its `additionalProperties:
        // false` became `unevaluatedProperties: false`.
        let Some(Value::Object(properties)) = object.get_mut("properties") else {
            continue;
        };
        properties.retain(|key, _| !shared.contains_key(key));
        if object.remove("additionalProperties") == Some(Value::Bool(false)) {
            object.insert("unevaluatedProperties".into(), Value::Bool(false));
        }
        object.insert(
            "$ref".into(),
            Value::String(format!("#/definitions/{AGENT_FORMS_DEFINITION}")),
        );
    }
    let definitions = schema
        .as_object_mut()
        .expect("a schema object")
        .entry("definitions")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if let Some(definitions) = definitions.as_object_mut() {
        definitions.insert(
            AGENT_FORMS_DEFINITION.into(),
            serde_json::json!({
                "description": "The keys every `agent-config.agents.<agent>` table has: the \
                    per-agent-only keys, the per-agent form of each shared key, and `native`.",
                "properties": shared,
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_schema_path(dir: &tempfile::TempDir) -> std::path::PathBuf {
        dir.path().join("specs").join("config.schema.expected.json")
    }

    #[test]
    #[serial_test::parallel(env)]
    fn identical_schemas_verify() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_schema_path(&dir);
        let schema = json!({"title": "SchemaRoot", "type": "object"});

        assert_eq!(
            verify_or_update(&path, schema.clone(), true).unwrap(),
            GateOutcome::Regenerated
        );
        assert_eq!(
            verify_or_update(&path, schema, false).unwrap(),
            GateOutcome::Verified
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn key_order_is_not_a_difference() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_schema_path(&dir);
        verify_or_update(&path, json!({"a": 1, "b": {"y": 2, "x": 3}}), true).unwrap();

        // Same content, different emission order: still verified.
        let reordered = json!({"b": {"x": 3, "y": 2}, "a": 1});
        assert_eq!(
            verify_or_update(&path, reordered, false).unwrap(),
            GateOutcome::Verified
        );
    }

    /// `factor_agent_forms` references the shared forms only from the tables
    /// they were taken from: a table that admits no key keeps admitting none.
    #[test]
    fn factoring_leaves_a_table_without_properties_closed() {
        let table = |extra: Value| {
            let mut properties = serde_json::Map::new();
            properties.insert("model".into(), json!({"type": "string"}));
            if let Value::Object(more) = extra {
                properties.extend(more);
            }
            json!({"type": ["object", "null"], "properties": properties, "additionalProperties": false})
        };
        let closed = json!({"type": ["object", "null"], "additionalProperties": false});
        let mut schema = json!({"properties": {"agent-config": {"properties": {"agents": {
            "properties": {
                "claude": table(json!({"language": {"type": "string"}})),
                "codex": table(json!({})),
                "reserved": closed.clone(),
            }
        }}}}});
        factor_agent_forms(&mut schema);
        let agents = &schema["properties"]["agent-config"]["properties"]["agents"]["properties"];
        assert_eq!(agents["reserved"], closed, "{agents}");
        assert_eq!(agents["claude"]["$ref"], json!("#/definitions/AgentForms"));
        assert_eq!(agents["claude"]["unevaluatedProperties"], json!(false));
        assert!(
            agents["claude"]["properties"].get("model").is_none(),
            "{agents}"
        );
        assert!(
            agents["claude"]["properties"].get("language").is_some(),
            "{agents}"
        );
        assert_eq!(
            schema["definitions"]["AgentForms"]["properties"]["model"],
            json!({"type": "string"})
        );
    }

    /// The regression this module exists for: a corrupted checked-in file must
    /// FAIL rather than be silently overwritten.
    #[test]
    #[serial_test::parallel(env)]
    fn a_corrupted_expected_file_fails_and_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_schema_path(&dir);
        let schema = json!({"title": "SchemaRoot", "type": "object"});
        verify_or_update(&path, schema.clone(), true).unwrap();

        let corrupted = r#"{"title": "Corrupted", "type": "object"}"#;
        fs::write(&path, corrupted).unwrap();

        let error = verify_or_update(&path, schema.clone(), false).unwrap_err();
        assert!(error.contains("is stale"), "{error}");
        assert!(error.contains("/title"), "{error}");
        assert!(error.contains("\"Corrupted\""), "{error}");
        assert!(error.contains(REGENERATE_COMMAND), "{error}");

        // The failing build must not have touched the file.
        assert_eq!(fs::read_to_string(&path).unwrap(), corrupted);

        // …and the regeneration path repairs it.
        assert_eq!(
            verify_or_update(&path, schema.clone(), true).unwrap(),
            GateOutcome::Regenerated
        );
        assert_eq!(
            verify_or_update(&path, schema, false).unwrap(),
            GateOutcome::Verified
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn unparseable_expected_file_names_the_repair_command() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_schema_path(&dir);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "not json at all").unwrap();

        let error = verify_or_update(&path, json!({}), false).unwrap_err();
        assert!(error.contains("not valid JSON"), "{error}");
        assert!(error.contains(REGENERATE_COMMAND), "{error}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_missing_file_inside_a_checkout_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_schema_path(&dir);
        // `specs/` exists but the artifact does not: somebody deleted it.
        fs::create_dir_all(path.parent().unwrap()).unwrap();

        let error = verify_or_update(&path, json!({"type": "object"}), false).unwrap_err();
        assert!(error.contains("is missing or unreadable"), "{error}");
        assert!(error.contains(REGENERATE_COMMAND), "{error}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_missing_specs_directory_is_a_vendored_build_and_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_schema_path(&dir);

        assert_eq!(
            verify_or_update(&path, json!({"type": "object"}), false).unwrap(),
            GateOutcome::SkippedOutsideRepository
        );
        assert!(!path.exists(), "the gate must not materialize the artifact");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn differences_are_reported_as_json_pointers() {
        let expected = json!({"properties": {"ui": {"type": "string"}}});
        let generated = json!({"properties": {"ui": {"type": "integer"}, "new": {}}});
        let diffs = describe_differences(&expected, &generated);

        assert!(
            diffs.iter().any(|d| d.starts_with("/properties/ui/type:")),
            "{diffs:?}"
        );
        assert!(
            diffs.iter().any(|d| d.starts_with("/properties/new:")
                && d.contains("absent from the checked-in file")),
            "{diffs:?}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_removed_property_is_reported() {
        let expected = json!({"properties": {"legacy": {"type": "string"}}});
        let generated = json!({"properties": {}});
        let diffs = describe_differences(&expected, &generated);
        assert!(
            diffs.iter().any(|d| d.contains("/properties/legacy")
                && d.contains("absent from the generated schema")),
            "{diffs:?}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn pointer_escaping_follows_rfc_6901() {
        let expected = json!({"a/b": 1, "c~d": 1});
        let generated = json!({"a/b": 2, "c~d": 2});
        let diffs = describe_differences(&expected, &generated);
        assert!(diffs.iter().any(|d| d.starts_with("/a~1b:")), "{diffs:?}");
        assert!(diffs.iter().any(|d| d.starts_with("/c~0d:")), "{diffs:?}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn difference_reporting_is_bounded() {
        let expected: Value = (0..200)
            .map(|i| (i.to_string(), json!(i)))
            .collect::<serde_json::Map<_, _>>()
            .into();
        let generated: Value = (0..200)
            .map(|i| (i.to_string(), json!(i + 1)))
            .collect::<serde_json::Map<_, _>>()
            .into();
        let diffs = describe_differences(&expected, &generated);
        assert_eq!(diffs.len(), MAX_REPORTED_DIFFERENCES);
        assert!(stale_message("x.json", &diffs).contains("further differences not shown"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn long_values_are_truncated_in_diff_lines() {
        let long = "x".repeat(500);
        let diffs = describe_differences(&json!({"k": long}), &json!({"k": "short"}));
        assert_eq!(diffs.len(), 1);
        assert!(diffs[0].contains("bytes total"), "{}", diffs[0]);
        assert!(diffs[0].len() < 400, "{}", diffs[0]);
    }

    /// The bytes on disk are what the gate compares against, so the renderer's
    /// exact output format is part of the contract.
    #[test]
    #[serial_test::parallel(env)]
    fn render_matches_the_committed_byte_format() {
        let rendered = render(&canonicalize_json(json!({"b": 1, "a": 2})));
        assert_eq!(rendered, "{\n  \"a\": 2,\n  \"b\": 1\n}");
        assert!(
            !rendered.ends_with('\n'),
            "the committed file has no trailing newline"
        );
    }

    /// Guards the artifact actually committed to this repository, so a change to
    /// the renderer or to `canonicalize_json` cannot quietly make every
    /// developer's next build fail.
    #[test]
    #[serial_test::parallel(env)]
    fn the_committed_artifact_is_in_the_canonical_byte_format() {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("crates/config-core sits two levels below the repo root");
        let path = repo_root.join(EXPECTED_SCHEMA_PATH);
        let Ok(raw) = fs::read_to_string(&path) else {
            // Vendored checkout: nothing to guard. Mirrors `verify_or_update`.
            return;
        };
        let parsed: Value = serde_json::from_str(&raw).expect("the committed artifact is JSON");
        assert_eq!(
            raw,
            render(&canonicalize_json(parsed)),
            "{EXPECTED_SCHEMA_PATH} is not in the byte format `render` produces; \
             regenerate it with `{REGENERATE_COMMAND}`"
        );
    }
}

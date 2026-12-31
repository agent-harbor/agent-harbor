// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Immutable published revisions (`specs/Execution-Profiles.md` §
//! "Configuration and revisions").
//!
//! Names select live configuration; publication stores an immutable
//! **normalized** revision that durable bindings pin. Normalization makes the
//! revision a function of what the run will use and nothing else:
//!
//! - a workspace given by name is stored as its `ws_<ULID>` identity;
//! - the sandbox profile is pinned: its name and the catalog's normalized
//!   revision of it (`NormalizedProfile::revision`, SBP-M2), so a later edit of
//!   the sandbox profile does not change what a pinned binding runs under;
//! - grant and requirement lists are sorted (they are sets);
//! - `description` is dropped (it does not change the run);
//! - the schema version is part of the document.
//!
//! The revision is `sha256:` of the RFC 8785 canonical JSON of the document
//! (<https://www.rfc-editor.org/rfc/rfc8785>), so publishing the same
//! definition twice yields the same revision and an edit always yields a new
//! one: the edit is a draft until it is published and a binding is moved to
//! it.

use ah_config_types::execution_profiles::{ExecutionProfileBody, SCHEMA_VERSION};
use ah_domain_types::canonical_json;
use ah_rest_api_contract::{
    DiagnosticCode, FieldDiagnostic, PinnedSandboxProfile, PreviewWorkspace,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::contract::ResolvedExecutionContract;
use crate::rules::GRANT_FIELDS;
use crate::sudo_origin::{SudoOrigins, origins_to_record};

/// The pins a revision records next to its fields.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct RevisionPins {
    /// The sandbox profile and its normalized revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_profile: Option<PinnedSandbox>,
    /// The layers that `sudo` and `sandbox.sudo` came from, when the revision
    /// arms the sudo broker ([`crate::sudo_origin`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sudo_origins: Option<SudoOrigins>,
}

/// A sandbox profile pin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct PinnedSandbox {
    /// The catalog name.
    pub name: String,
    /// The catalog's normalized revision (`sha256:…`).
    pub revision: String,
    /// The sandbox kind.
    pub kind: String,
}

impl From<&PinnedSandboxProfile> for PinnedSandbox {
    fn from(pin: &PinnedSandboxProfile) -> Self {
        Self {
            name: pin.name.clone(),
            revision: pin.revision.clone(),
            kind: pin.kind.clone(),
        }
    }
}

/// A published revision's document.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct RevisionDocument {
    /// The profile schema version.
    pub schema_version: u32,
    /// The normalized fields.
    pub fields: ExecutionProfileBody,
    /// The pins.
    pub pins: RevisionPins,
}

/// A normalized revision, ready to store.
#[derive(Clone, Debug, PartialEq)]
pub struct NormalizedRevision {
    /// The document.
    pub document: RevisionDocument,
    /// Its RFC 8785 canonical JSON.
    pub canonical_json: String,
    /// `sha256:` of the canonical JSON.
    pub revision: String,
}

fn sort_list(table: &mut Map<String, Value>, path: &str) {
    let (outer, inner) = match path.split_once('.') {
        Some((outer, inner)) => (outer, Some(inner)),
        None => (path, None),
    };
    let slot = match inner {
        Some(inner) => table
            .get_mut(outer)
            .and_then(Value::as_object_mut)
            .and_then(|map| map.get_mut(inner)),
        None => table.get_mut(outer),
    };
    match slot {
        Some(Value::Array(items)) => {
            items.sort_by_key(|item| canonical_json::canonicalize(item).unwrap_or_default());
            items.dedup();
        }
        Some(Value::Object(map)) => {
            for list in map.values_mut() {
                if let Value::Array(items) = list {
                    items
                        .sort_by_key(|item| canonical_json::canonicalize(item).unwrap_or_default());
                    items.dedup();
                }
            }
        }
        _ => {}
    }
}

/// Normalize a resolved contract for publication.
///
/// Refused (with every diagnostic) when the contract has an error, when it
/// names a workspace that was not resolved to an identity, or a sandbox
/// profile that was not pinned.
pub fn normalize_revision(
    contract: &ResolvedExecutionContract,
    workspace: Option<&PreviewWorkspace>,
    sandbox: Option<&PinnedSandboxProfile>,
) -> Result<NormalizedRevision, Vec<FieldDiagnostic>> {
    let mut errors: Vec<FieldDiagnostic> =
        contract.diagnostics.iter().filter(|d| d.is_error()).cloned().collect();
    let mut body = contract.body();
    body.description = None;
    let mut pins = RevisionPins::default();
    if body.workspace.is_some() {
        match workspace {
            Some(workspace) => {
                // The identity only: renaming the workspace does not change
                // what a pinned run uses, so it must not change the revision.
                body.workspace = Some(workspace.id.clone());
            }
            None => errors.push(FieldDiagnostic::error(
                "workspace",
                DiagnosticCode::UnknownWorkspace,
                "a published revision records the workspace identity, and this workspace did \
                 not resolve to one",
                contract.origins().remove("workspace").unwrap_or_default(),
            )),
        }
    }
    if let Some(name) = &body.sandbox_profile {
        match sandbox {
            Some(pin) if &pin.name == name => pins.sandbox_profile = Some(pin.into()),
            _ => errors.push(FieldDiagnostic::error(
                "sandbox-profile",
                DiagnosticCode::UnknownSandboxProfile,
                format!("sandbox profile {name} was not pinned to a catalog revision"),
                contract.origins().remove("sandbox-profile").unwrap_or_default(),
            )),
        }
    }
    match origins_to_record(contract, &body) {
        Ok(origins) => pins.sudo_origins = origins,
        Err(refusals) => errors.extend(refusals),
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    let mut table = match serde_json::to_value(&body) {
        Ok(Value::Object(table)) => table,
        _ => Map::new(),
    };
    for path in GRANT_FIELDS.iter().chain(
        [
            "executor.requires",
            "executor.required-hosts",
            "executor.optional-hosts",
        ]
        .iter(),
    ) {
        sort_list(&mut table, path);
    }
    let fields: ExecutionProfileBody =
        serde_json::from_value(Value::Object(table)).map_err(|_| {
            vec![FieldDiagnostic::error(
                "(profile)",
                DiagnosticCode::SchemaViolation,
                "the normalized profile does not parse",
                Vec::new(),
            )]
        })?;
    let document = RevisionDocument {
        schema_version: SCHEMA_VERSION,
        fields,
        pins,
    };
    seal(document)
}

/// Canonicalize a document and compute its revision.
pub fn seal(document: RevisionDocument) -> Result<NormalizedRevision, Vec<FieldDiagnostic>> {
    let value = json!(document);
    let canonical = canonical_json::canonicalize(&value).map_err(|_| {
        vec![FieldDiagnostic::error(
            "(profile)",
            DiagnosticCode::InvalidValue,
            "the normalized profile has no canonical JSON (a non-finite number?)",
            Vec::new(),
        )]
    })?;
    let revision = canonical_json::sha256_address(canonical.as_bytes());
    Ok(NormalizedRevision {
        document,
        canonical_json: canonical,
        revision,
    })
}

/// Re-read a stored revision, verifying that its digest is its content
/// address. A tampered or truncated row is refused rather than launched.
pub fn verify_stored(revision: &str, document: &str) -> Result<RevisionDocument, String> {
    let value: Value =
        serde_json::from_str(document).map_err(|_| format!("revision {revision} is not JSON"))?;
    let canonical = canonical_json::canonicalize(&value)
        .map_err(|_| format!("revision {revision} has no canonical JSON"))?;
    let computed = canonical_json::sha256_address(canonical.as_bytes());
    if computed != revision {
        return Err(format!(
            "revision {revision} does not match its content (computed {computed})"
        ));
    }
    serde_json::from_value(value)
        .map_err(|_| format!("revision {revision} is not a profile revision"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A revision published before the Extensions rebrand spells the
    /// overrides `extras`. Its id is the hash of that document, so it is never
    /// rewritten: it still verifies under its id and reads as `extensions`,
    /// and a revision sealed now is written with `extensions` only.
    #[test]
    fn a_revision_published_with_the_retired_extras_key_still_reads() {
        let stored = json!({
            "schema-version": SCHEMA_VERSION,
            "fields": { "model": "opus", "extras": { "with": ["figma-wireframing"] } },
            "pins": {}
        });
        let canonical = canonical_json::canonicalize(&stored).expect("canonical");
        let revision = canonical_json::sha256_address(canonical.as_bytes());

        let document = verify_stored(&revision, &canonical).expect("the old revision verifies");
        assert_eq!(
            document.fields.extensions,
            Some(json!({ "with": ["figma-wireframing"] }).as_object().cloned().expect("object")),
            "the retired key reads as `extensions`"
        );

        let sealed = seal(document).expect("seal");
        assert!(
            sealed.canonical_json.contains("\"extensions\"")
                && !sealed.canonical_json.contains("\"extras\""),
            "a new revision writes only `extensions`: {}",
            sealed.canonical_json
        );
        assert_ne!(
            sealed.revision, revision,
            "re-sealing is a new revision; the stored one keeps its id"
        );
    }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parsing and validating one starting-point definition
//! (`specs/Named-Starting-Points.md` § "Definition" → "Schema").
//!
//! [`parse_definition`] turns the JSON form of one `[starting-points.<name>]`
//! table into a [`StartingPointDefinition`] or the list of its
//! [`DefinitionRefusal`]s. Every refusal names the field it concerns and a
//! [`RefusalReason`] of its own; a structural error (a wrong type, an unknown
//! key) is [`RefusalReason::SchemaViolation`] of the field serde names. The
//! semantic checks run on the body as written, so a definition with several
//! faults reports each of them.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use ah_config_types::starting_point_definitions::{
    DefinitionPathsBody, StartingPointDefinitionBody,
};
use ah_project_materializer::track::check_tracked_branch;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// The materializer a definition uses when it names none.
pub const DEFAULT_MATERIALIZER: &str = "plain-git";

/// The only isolation a path-prefix selection has in version 1 (NSP-AREQ11).
pub const FOCUS_ONLY: &str = "focus-only";

/// Why a definition (or one field of it) is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RefusalReason {
    /// A wrong type, a missing required key or an unknown key.
    SchemaViolation,
    /// The table key is not a valid definition name.
    InvalidName,
    /// `source.workspace` is not a `ws_<ULID>` identity.
    InvalidWorkspace,
    /// The materializer id is not registered.
    UnknownMaterializer,
    /// More than one selection form (`repositories`, `paths`, `subset`).
    TwoSources,
    /// No selection form, or an empty one.
    EmptySelection,
    /// A repository id or subset name that is not a valid id.
    InvalidSelection,
    /// A path prefix that could name a path outside its repository.
    PathOutsideRepository,
    /// `paths.isolation` asks for enforced isolation, which version 1 does
    /// not have for path subsets (NSP-AREQ11).
    EnforcedPathIsolation,
    /// `cache.mode` is neither `composable` nor `whole-workspace`.
    UnknownCacheMode,
    /// `cache.backend` is not a well-formed backend id.
    InvalidCacheBackend,
    /// A tracked branch the membership rules refuse.
    InvalidTrackedRef,
    /// A recipe command with no program.
    InvalidRecipe,
}

impl RefusalReason {
    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            RefusalReason::SchemaViolation => "schema-violation",
            RefusalReason::InvalidName => "invalid-name",
            RefusalReason::InvalidWorkspace => "invalid-workspace",
            RefusalReason::UnknownMaterializer => "unknown-materializer",
            RefusalReason::TwoSources => "two-sources",
            RefusalReason::EmptySelection => "empty-selection",
            RefusalReason::InvalidSelection => "invalid-selection",
            RefusalReason::PathOutsideRepository => "path-outside-repository",
            RefusalReason::EnforcedPathIsolation => "enforced-path-isolation",
            RefusalReason::UnknownCacheMode => "unknown-cache-mode",
            RefusalReason::InvalidCacheBackend => "invalid-cache-backend",
            RefusalReason::InvalidTrackedRef => "invalid-tracked-ref",
            RefusalReason::InvalidRecipe => "invalid-recipe",
        }
    }
}

impl fmt::Display for RefusalReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One refusal: the field (dotted, below the definition's table), the reason
/// and a message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefinitionRefusal {
    /// The field, e.g. `source.subset` or `cache.mode`; empty for the table
    /// itself.
    pub field: String,
    /// Why.
    pub reason: RefusalReason,
    /// A human message naming the field.
    pub message: String,
}

impl DefinitionRefusal {
    fn new(field: &str, reason: RefusalReason, message: impl Into<String>) -> Self {
        Self {
            field: field.to_string(),
            reason,
            message: message.into(),
        }
    }
}

impl fmt::Display for DefinitionRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.field.is_empty() {
            write!(f, "{} ({})", self.message, self.reason)
        } else {
            write!(f, "{}: {} ({})", self.field, self.message, self.reason)
        }
    }
}

/// What a definition selects.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Selection {
    /// Repository ids of the workspace.
    Repositories {
        /// The ids, sorted and de-duplicated.
        repositories: Vec<String>,
    },
    /// Path prefixes of one repository; focus-only (NSP-AREQ11).
    Paths {
        /// The repository.
        repository: String,
        /// The prefixes, normalized (no trailing `/`), sorted, de-duplicated.
        prefixes: Vec<String>,
    },
    /// An externally defined subset, by name.
    Subset {
        /// The name.
        name: String,
    },
}

/// The cache algebra mode (`specs/Named-Starting-Points.md` § "Cache
/// algebra"): the declaration is the same value a cache backend's `describe`
/// reports, so it is defined once, by the backend contract.
pub use ah_cache_algebra::CacheMode;

/// The recipe of a definition.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recipe {
    /// Commands, each an argv.
    pub commands: Vec<Vec<String>>,
    /// Environment.
    pub environment: BTreeMap<String, String>,
    /// Toolchain identities.
    pub toolchain: BTreeMap<String, String>,
}

/// A validated definition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartingPointDefinition {
    /// The name (the table key).
    pub name: String,
    /// Free text.
    pub description: Option<String>,
    /// The workspace's `ws_<ULID>` identity.
    pub workspace: String,
    /// What it selects.
    pub selection: Selection,
    /// The materializer id.
    pub materializer: String,
    /// The recipe.
    pub recipe: Recipe,
    /// The cache algebra mode.
    pub cache_mode: CacheMode,
    /// The registered cache backend the definition declares
    /// (`cache.backend`); `None` is the backend Agent Harbor ships for the
    /// mode.
    pub cache_backend: Option<String>,
    /// Tracked refs declared by the definition (repository id → branches);
    /// `None` means the plan's `track` of each closure repository.
    pub track: Option<BTreeMap<String, Vec<String>>>,
    /// The body as written, for display and for the content digest.
    pub body: StartingPointDefinitionBody,
}

impl StartingPointDefinition {
    /// The content digest: `sha256:` of the canonical JSON of the body
    /// without its `description`. The name is not in the body, so two
    /// definitions that differ only in their name have the same digest.
    pub fn content_digest(&self) -> String {
        let mut body = self.body.clone();
        body.description = None;
        let value = serde_json::to_value(&body).unwrap_or(Value::Null);
        let canonical = canonical_json(&value);
        let digest = Sha256::digest(canonical.as_bytes());
        format!("sha256:{}", hex::encode(digest))
    }
}

/// Canonical JSON: object keys sorted (serde_json's map is a `BTreeMap`
/// without the `preserve_order` feature, but the sort is made explicit here
/// so the digest never depends on that feature), no insignificant whitespace.
pub fn canonical_json(value: &Value) -> String {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let ordered: BTreeMap<&String, Value> =
                    map.iter().map(|(k, v)| (k, sorted(v))).collect();
                Value::Object(ordered.into_iter().map(|(k, v)| (k.clone(), v)).collect())
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    sorted(value).to_string()
}

/// Whether `name` is a valid definition name, repository id or subset name:
/// 1-128 letters, digits, `.`, `_` or `-`, starting with a letter or digit
/// (the materializer protocol's repository-id rule).
pub fn valid_id(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && name.len() <= 128
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Whether `id` is a `ws_<ULID>` identity: `ws_` and 26 Crockford base-32
/// characters (`specs/Workspace-Repositories.md` § "Identity").
pub fn valid_workspace_id(id: &str) -> bool {
    id.strip_prefix("ws_").is_some_and(|ulid| {
        ulid.len() == 26
            && ulid
                .bytes()
                .all(|b| b.is_ascii_digit() || (b.is_ascii_uppercase() && !b"ILOU".contains(&b)))
    })
}

/// Normalize a path prefix, or say why it could name a path outside its
/// repository. A prefix is relative to the repository root and
/// `/`-separated; it may end in one `/`.
pub fn normalize_prefix(prefix: &str) -> Result<String, String> {
    let trimmed = prefix.strip_suffix('/').unwrap_or(prefix);
    if trimmed.is_empty() {
        return Err("is empty (the whole repository is a repository selection)".to_string());
    }
    if trimmed.starts_with('/') {
        return Err("is absolute".to_string());
    }
    if trimmed.contains('\\') || trimmed.contains('\0') {
        return Err("contains a backslash or NUL".to_string());
    }
    for component in trimmed.split('/') {
        match component {
            "" => return Err("has an empty component".to_string()),
            "." | ".." => return Err(format!("has a {component:?} component")),
            ".git" => return Err("names the repository's .git directory".to_string()),
            _ => {}
        }
    }
    Ok(trimmed.to_string())
}

/// Parse and validate the JSON form of `[starting-points.<name>]`.
///
/// `known_materializers` is the set of registered materializer ids; a
/// definition naming another is refused with
/// [`RefusalReason::UnknownMaterializer`].
pub fn parse_definition(
    name: &str,
    table: &Value,
    known_materializers: &BTreeSet<String>,
) -> Result<StartingPointDefinition, Vec<DefinitionRefusal>> {
    let mut refusals = Vec::new();
    if !valid_id(name) {
        refusals.push(DefinitionRefusal::new(
            "",
            RefusalReason::InvalidName,
            format!(
                "definition name {name:?} must be 1-128 letters, digits, '.', '_' or '-', \
                 starting with a letter or digit"
            ),
        ));
    }
    let body: StartingPointDefinitionBody = match serde_json::from_value(table.clone()) {
        Ok(body) => body,
        Err(error) => {
            refusals.push(DefinitionRefusal::new(
                &structural_field(table),
                RefusalReason::SchemaViolation,
                error.to_string(),
            ));
            return Err(refusals);
        }
    };
    let definition = validate_body(name, body, known_materializers, &mut refusals);
    if refusals.is_empty() {
        definition.ok_or_else(Vec::new)
    } else {
        Err(refusals)
    }
}

/// The field a structural error most likely concerns: the first top-level
/// key the body type does not know, else the table itself. serde's message
/// carries the precise key; this only fills the `field` slot.
fn structural_field(table: &Value) -> String {
    const KNOWN: [&str; 6] = [
        "description",
        "source",
        "materializer",
        "recipe",
        "cache",
        "track",
    ];
    match table.as_object() {
        Some(map) => map
            .keys()
            .find(|key| !KNOWN.contains(&key.as_str()))
            .cloned()
            .unwrap_or_default(),
        None => String::new(),
    }
}

fn validate_body(
    name: &str,
    body: StartingPointDefinitionBody,
    known_materializers: &BTreeSet<String>,
    refusals: &mut Vec<DefinitionRefusal>,
) -> Option<StartingPointDefinition> {
    let source = &body.source;
    if !valid_workspace_id(&source.workspace) {
        refusals.push(DefinitionRefusal::new(
            "source.workspace",
            RefusalReason::InvalidWorkspace,
            format!(
                "{:?} is not a workspace identity (ws_ and 26 Crockford base-32 characters)",
                source.workspace
            ),
        ));
    }
    let selection = validate_selection(
        source.repositories.as_deref(),
        source.paths.as_ref(),
        source.subset.as_deref(),
        refusals,
    );

    let materializer =
        body.materializer.clone().unwrap_or_else(|| DEFAULT_MATERIALIZER.to_string());
    if !known_materializers.contains(&materializer) {
        refusals.push(DefinitionRefusal::new(
            "materializer",
            RefusalReason::UnknownMaterializer,
            format!(
                "materializer {materializer:?} is not registered (registered: {})",
                known_materializers.iter().cloned().collect::<Vec<_>>().join(", ")
            ),
        ));
    }

    let recipe = body.recipe.clone().unwrap_or_default();
    for (index, command) in recipe.commands.iter().enumerate() {
        if command.first().is_none_or(|program| program.is_empty()) {
            refusals.push(DefinitionRefusal::new(
                &format!("recipe.commands[{index}]"),
                RefusalReason::InvalidRecipe,
                "a command needs a program",
            ));
        }
    }

    let cache_mode = match body.cache.as_ref().and_then(|cache| cache.mode.as_deref()) {
        None | Some("whole-workspace") => Some(CacheMode::WholeWorkspace),
        Some("composable") => Some(CacheMode::Composable),
        Some(other) => {
            refusals.push(DefinitionRefusal::new(
                "cache.mode",
                RefusalReason::UnknownCacheMode,
                format!("{other:?} is not a cache algebra mode (composable or whole-workspace)"),
            ));
            None
        }
    };

    let cache_backend = body.cache.as_ref().and_then(|cache| cache.backend.clone());
    if let Some(id) = cache_backend
        .as_deref()
        .filter(|id| !ah_cache_algebra::registry::valid_backend_id(id))
    {
        refusals.push(DefinitionRefusal::new(
            "cache.backend",
            RefusalReason::InvalidCacheBackend,
            format!("{id:?} is not a backend id (lowercase letters, digits, `.`, `_`, `-`)"),
        ));
    }

    if let Some(track) = &body.track {
        for (repository, branches) in track {
            if !valid_id(repository) {
                refusals.push(DefinitionRefusal::new(
                    &format!("track.{repository}"),
                    RefusalReason::InvalidTrackedRef,
                    format!("{repository:?} is not a repository id"),
                ));
            }
            let mut seen = BTreeSet::new();
            for branch in branches {
                if let Err(why) = check_tracked_branch(branch) {
                    refusals.push(DefinitionRefusal::new(
                        &format!("track.{repository}"),
                        RefusalReason::InvalidTrackedRef,
                        why,
                    ));
                } else if !seen.insert(branch) {
                    refusals.push(DefinitionRefusal::new(
                        &format!("track.{repository}"),
                        RefusalReason::InvalidTrackedRef,
                        format!("branch {branch:?} is listed twice"),
                    ));
                }
            }
        }
    }

    let (selection, cache_mode) = (selection?, cache_mode?);
    if !refusals.is_empty() {
        return None;
    }
    Some(StartingPointDefinition {
        name: name.to_string(),
        description: body.description.clone(),
        workspace: body.source.workspace.clone(),
        selection,
        materializer,
        recipe: Recipe {
            commands: recipe.commands,
            environment: recipe.environment,
            toolchain: recipe.toolchain,
        },
        cache_mode,
        cache_backend,
        track: body.track.clone(),
        body,
    })
}

fn validate_selection(
    repositories: Option<&[String]>,
    paths: Option<&DefinitionPathsBody>,
    subset: Option<&str>,
    refusals: &mut Vec<DefinitionRefusal>,
) -> Option<Selection> {
    let given: Vec<&str> = [
        repositories.map(|_| "source.repositories"),
        paths.map(|_| "source.paths"),
        subset.map(|_| "source.subset"),
    ]
    .into_iter()
    .flatten()
    .collect();
    match given.len() {
        0 => {
            refusals.push(DefinitionRefusal::new(
                "source",
                RefusalReason::EmptySelection,
                "names no selection: give exactly one of repositories, paths or subset",
            ));
            return None;
        }
        1 => {}
        _ => {
            refusals.push(DefinitionRefusal::new(
                &given.join(", "),
                RefusalReason::TwoSources,
                format!(
                    "{} are given; a definition names exactly one selection",
                    given.join(" and ")
                ),
            ));
            return None;
        }
    }
    if let Some(repositories) = repositories {
        if repositories.is_empty() {
            refusals.push(DefinitionRefusal::new(
                "source.repositories",
                RefusalReason::EmptySelection,
                "selects no repository",
            ));
            return None;
        }
        let mut ok = true;
        for id in repositories {
            if !valid_id(id) {
                ok = false;
                refusals.push(DefinitionRefusal::new(
                    "source.repositories",
                    RefusalReason::InvalidSelection,
                    format!("{id:?} is not a repository id"),
                ));
            }
        }
        let mut ids = repositories.to_vec();
        ids.sort();
        ids.dedup();
        return ok.then_some(Selection::Repositories { repositories: ids });
    }
    if let Some(paths) = paths {
        let mut ok = true;
        if !valid_id(&paths.repository) {
            ok = false;
            refusals.push(DefinitionRefusal::new(
                "source.paths.repository",
                RefusalReason::InvalidSelection,
                format!("{:?} is not a repository id", paths.repository),
            ));
        }
        if let Some(isolation) = paths.isolation.as_ref().filter(|i| i.as_str() != FOCUS_ONLY) {
            ok = false;
            refusals.push(DefinitionRefusal::new(
                "source.paths.isolation",
                RefusalReason::EnforcedPathIsolation,
                format!(
                    "{isolation:?} is not available: a path-prefix selection is focus-only in \
                     version 1 (NSP-AREQ11); enforced isolation applies to whole repositories \
                     only, so select the repository instead"
                ),
            ));
        }
        if paths.prefixes.is_empty() {
            refusals.push(DefinitionRefusal::new(
                "source.paths.prefixes",
                RefusalReason::EmptySelection,
                "selects no path prefix",
            ));
            return None;
        }
        let mut prefixes = Vec::new();
        for prefix in &paths.prefixes {
            match normalize_prefix(prefix) {
                Ok(normalized) => prefixes.push(normalized),
                Err(why) => {
                    ok = false;
                    refusals.push(DefinitionRefusal::new(
                        "source.paths.prefixes",
                        RefusalReason::PathOutsideRepository,
                        format!(
                            "prefix {prefix:?} {why}; a prefix is a path inside repository {}",
                            paths.repository
                        ),
                    ));
                }
            }
        }
        prefixes.sort();
        prefixes.dedup();
        return ok.then(|| Selection::Paths {
            repository: paths.repository.clone(),
            prefixes,
        });
    }
    let subset = subset.unwrap_or_default();
    if subset.is_empty() {
        refusals.push(DefinitionRefusal::new(
            "source.subset",
            RefusalReason::EmptySelection,
            "names no subset",
        ));
        return None;
    }
    if !valid_id(subset) {
        refusals.push(DefinitionRefusal::new(
            "source.subset",
            RefusalReason::InvalidSelection,
            format!("{subset:?} is not a subset name"),
        ));
        return None;
    }
    Some(Selection::Subset {
        name: subset.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes_are_normalized_or_refused() {
        assert_eq!(
            normalize_prefix("services/api/"),
            Ok("services/api".to_string())
        );
        for bad in [
            "",
            "/",
            "/etc",
            "../x",
            "a/../b",
            "a//b",
            "./a",
            ".git/hooks",
            "a\\b",
        ] {
            assert!(normalize_prefix(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn workspace_ids_follow_the_identity_rule() {
        assert!(valid_workspace_id("ws_01JC0000000000000000000000"));
        assert!(!valid_workspace_id("ws_01jc0000000000000000000000"));
        assert!(!valid_workspace_id("ws_01JC000000000000000000000"));
        assert!(!valid_workspace_id("01JC0000000000000000000000"));
        assert!(!valid_workspace_id("ws_01JC000000000000000000000I"));
    }
}

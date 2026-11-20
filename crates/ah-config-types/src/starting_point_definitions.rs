// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `[starting-points.<name>]` — named starting-point definitions.
//!
//! Normative text: `specs/Named-Starting-Points.md` § "Definition" (the
//! schema, where definitions are read, how they resolve). The published JSON
//! Schema of one table is `specs/Schemas/starting-point-definition.v1.schema.json`.
//!
//! This module is only the **shape**: [`StartingPointDefinitionBody`] is one
//! table as written. Every value whose refusal has a reason of its own (an
//! unknown materializer, two selection forms, an empty selection, a path
//! prefix outside its repository, an unknown cache mode, enforced isolation
//! over a path subset) is kept as written here and judged by
//! `ah_named_starting_points::definition`, so that each refusal names its
//! field and its own reason instead of failing the layer as a generic parse
//! error. A wrong type or an unknown key is structural and fails here.
//!
//! The key is plural, `starting-points`, and distinct from the
//! `[starting-point]` section (single-repository starting-point selection and
//! caching, [`crate::starting_point`]).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The configuration key of the keyed definition table.
pub const STARTING_POINTS_KEY: &str = "starting-points";

/// The schema version of a definition body.
pub const DEFINITION_SCHEMA_VERSION: u32 = 1;

/// One `[starting-points.<name>]` table.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct StartingPointDefinitionBody {
    /// Free text. Not part of the definition's content digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The workspace and the selection.
    pub source: DefinitionSourceBody,
    /// The registered materializer id (default `plain-git`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub materializer: Option<String>,
    /// The build recipe; absent means a clean clone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipe: Option<DefinitionRecipeBody>,
    /// The cache algebra declaration; absent means whole-workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<DefinitionCacheBody>,
    /// Repository id to the branches kept warm. Absent: the branches the
    /// materializer's plan reports as each closure repository's `track`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<BTreeMap<String, Vec<String>>>,
}

/// `[starting-points.<name>.source]`: a workspace and exactly one selection
/// form.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct DefinitionSourceBody {
    /// The workspace's `ws_<ULID>` identity.
    pub workspace: String,
    /// Repository ids of the workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repositories: Option<Vec<String>>,
    /// Path prefixes of one repository (a monorepo subset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<DefinitionPathsBody>,
    /// The name of an externally defined subset (a plain-Git project).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subset: Option<String>,
}

/// `source.paths`: path prefixes of one repository.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct DefinitionPathsBody {
    /// The repository id.
    pub repository: String,
    /// Prefixes relative to the repository root.
    pub prefixes: Vec<String>,
    /// Only `focus-only` is accepted (NSP-AREQ11); kept as written so that
    /// `enforced` is refused with its own reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<String>,
}

/// `[starting-points.<name>.recipe]`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct DefinitionRecipeBody {
    /// Commands, each an argv, run in order.
    #[serde(default)]
    pub commands: Vec<Vec<String>>,
    /// Environment the recipe sets.
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
    /// Toolchain identities the recipe's outputs depend on.
    #[serde(default)]
    pub toolchain: BTreeMap<String, String>,
}

/// `[starting-points.<name>.cache]`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct DefinitionCacheBody {
    /// `composable` or `whole-workspace`; kept as written so that another
    /// value is refused with its own reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// The id of the registered cache backend that implements the cache
    /// algebra for this starting point; absent, the backend Agent Harbor
    /// ships for the mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
}

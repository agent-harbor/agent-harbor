// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `[project-materializers.<id>]` — registered project materializer descriptors.
//!
//! A descriptor names an executable that speaks the project materializer
//! protocol (`specs/Workspace-Repositories.md` §"Project materializer
//! protocol"; `specs/Configuration.md` §"`[project-materializers.<id>]`").
//! Registering one lets `ah` start that executable, so the key is honoured only
//! from **trusted** configuration: a layer whose resolved trust tier is
//! configured (System, User, the database layers, or the workspace file at its
//! enrolled revision). A descriptor that any untrusted layer (repository
//! scopes, an unenrolled workspace file) declared or changed is not registered.
//! That filtering is done by the registry in `ah-project-materializer`, which
//! reads the resolved document with its provenance; this module only gives the
//! table its schema, so a typo fails the layer's load instead of being ignored.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The `[project-materializers]` table: descriptors keyed by materializer ID.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct ProjectMaterializers(pub BTreeMap<String, ProjectMaterializerEntry>);

/// One descriptor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[serde(deny_unknown_fields)]
pub struct ProjectMaterializerEntry {
    /// The executable and its leading arguments, invoked directly (never
    /// through a shell). The first element is an absolute path or a program
    /// name looked up on `PATH`.
    pub argv: Vec<String>,

    /// The protocol version the executable speaks. Only `1` exists.
    pub protocol_version: u32,

    /// The materializer's configuration, sent with every request and
    /// validated against the `config_schema` its `describe` publishes.
    #[serde(default)]
    pub config: Option<BTreeMap<String, serde_json::Value>>,

    /// Capabilities the materializer may need (see the protocol's vocabulary:
    /// `network.fetch`, `credentials.repository`, `git.submodules`,
    /// `build-hooks`). A plan needing one that is not listed here is refused.
    #[serde(default)]
    pub required_capabilities: Vec<String>,
}

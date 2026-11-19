// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Wire contracts for named starting-point definitions —
//! `specs/Named-Starting-Points.md` § "Definition" → "Command line and REST"
//! (campaign milestone NSP1).
//!
//! - `GET /api/v1/workspaces/{id}/starting-points` answers a
//!   [`NamedStartingPointList`]: every definition of the workspace's DB
//!   workspace layer, valid or refused.
//! - `GET /api/v1/workspaces/{id}/starting-points/{name}` answers one
//!   [`NamedStartingPoint`].
//! - `GET /api/v1/workspaces/{id}/starting-points/{name}/resolution` answers
//!   its [`NamedStartingPointResolution`]: WA3's descriptor and cache key,
//!   planned from the snapshot the server recorded for the enrolled commit.
//!
//! All three are scoped by the caller's team: another team's workspace is not
//! found. The definition and the descriptor travel as JSON objects in their
//! own (configuration and domain) spelling, so this crate does not depend on
//! the resolver.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One refusal of a definition: the field, the reason code and a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct NamedStartingPointRefusal {
    /// The field below the definition's table (`cache.mode`, …).
    pub field: String,
    /// The reason code (`unknown-materializer`, `two-sources`, …).
    pub reason: String,
    /// A message naming the field.
    pub message: String,
}

/// One definition of a workspace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct NamedStartingPoint {
    /// The name.
    pub name: String,
    /// The scope of the layer it was taken from (`db-workspace` on a
    /// server).
    pub origin_scope: String,
    /// The file or database fragment, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_source: Option<String>,
    /// The `[starting-points.<name>]` table as written.
    #[cfg_attr(feature = "utoipa", schema(value_type = Object))]
    pub definition: Value,
    /// Whether it is valid.
    pub valid: bool,
    /// Why it is refused (empty when valid).
    #[serde(default)]
    pub refusals: Vec<NamedStartingPointRefusal>,
}

/// `GET /api/v1/workspaces/{id}/starting-points`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct NamedStartingPointList {
    /// The workspace's `ws_<ULID>` identity.
    pub workspace_id: String,
    /// The definitions, by name.
    pub starting_points: Vec<NamedStartingPoint>,
    /// Layer-level diagnostics.
    #[serde(default)]
    pub diagnostics: Vec<String>,
}

/// `GET /api/v1/workspaces/{id}/starting-points/{name}/resolution`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct NamedStartingPointResolution {
    /// The workspace's `ws_<ULID>` identity.
    pub workspace_id: String,
    /// The definition's name.
    pub name: String,
    /// The definition's content digest.
    pub definition_digest: String,
    /// The descriptor's cache key (`wsp1-…`).
    pub cache_key: String,
    /// The `WorkspaceStartingPointDescriptor`.
    #[cfg_attr(feature = "utoipa", schema(value_type = Object))]
    pub descriptor: Value,
    /// The repositories the selection named, before the closure.
    pub selected: Vec<String>,
    /// The focus of a path-prefix selection (repository, prefixes,
    /// `isolation: focus-only`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "utoipa", schema(value_type = Option<Object>))]
    pub focus: Option<Value>,
    /// `composable` or `whole-workspace`.
    pub cache_mode: String,
    /// Repository id → tracked branches.
    pub tracked_refs: BTreeMap<String, Vec<String>>,
    /// The resolution snapshot planned from.
    pub snapshot_id: String,
}

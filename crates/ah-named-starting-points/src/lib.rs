// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Named starting-point definitions (`specs/Named-Starting-Points.md`
//! § "Definition"; campaign milestone NSP1).
//!
//! - [`definition`]: one `[starting-points.<name>]` table, validated, with a
//!   refusal per fault that names its field and reason.
//! - [`catalog`]: the definitions one workspace's configuration holds (the
//!   workspace file and the DB workspace layer only).
//! - [`resolve`]: a definition resolved to WA3's
//!   `WorkspaceStartingPointDescriptor` through the materializer's
//!   `describe` and `plan`.
//! - [`stale`]: whether a prepared starting point is still current.

#![deny(missing_docs)]

pub mod catalog;
pub mod definition;
pub mod resolve;
pub mod stale;

pub use catalog::{CatalogEntry, DefinitionCatalog};
pub use definition::{
    CacheMode, DefinitionRefusal, RefusalReason, Selection, StartingPointDefinition,
    parse_definition,
};
pub use resolve::{NamedStartingPointResolution, PathFocus, ResolveError, resolve_definition};
pub use stale::{Freshness, GitLsRemote, PreparationStamp, StaleReason, StampStore};

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Workspace Template planning and materialization
//! (`specs/Workspace-Templates.md` §"CLI Surface and Materialization
//! Semantics").
//!
//! The implementation lives in the [`ah_workspace_template`] library crate so
//! the REST server's template apply
//! (`POST /api/v1/workspaces/{id}/template`, milestone M7) runs the same
//! planner and materializer as `ah workspace init --template` instead of a copy
//! of it. This module keeps the path the CLI's own code and tests use.

pub use ah_workspace_template::*;

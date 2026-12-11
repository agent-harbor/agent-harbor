// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Behaviour tests of the promises `specs/Execution-Profiles.md` (and the
//! specifications it defers to) make about this crate's public API, one module
//! per area. They were written against a mutation pass of the crate
//! (`cargo mutants -p ah-execution-profiles`): each test's documentation names
//! the mutants it kills, so a reader can tell which decision of the
//! implementation it pins.
//!
//! # Mocks
//!
//! Three stand-ins, none of them under test: the preview's
//! `WorkspaceDirectory` and `ClosurePlanner` (`preview`) are in-memory
//! implementations answering with one workspace and the closure a
//! materializer's pure `plan` returns, because the production ones read the
//! workspace catalog and run the materializer; and preparation's
//! `CredentialSource` (`preparation`) holds no credential. Everything else is
//! real. Profiles enter as configuration layers through the real loader or as
//! contributions with an explicit origin; the resolver, merge rules,
//! narrowing, validation, normalization, revisions, admission and the
//! repository LLM policy are the production ones, revisions are stored in the
//! real in-memory SQLite database, and parking moves real directories in a
//! temporary session root.

mod support;

mod admission;
mod catalog;
mod contract;
mod db;
mod merge;
mod narrow;
mod normalize;
mod preparation;
mod preview;
mod session_policy;
mod validate;

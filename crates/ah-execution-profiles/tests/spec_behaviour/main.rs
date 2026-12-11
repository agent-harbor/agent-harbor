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
//! None. Profiles enter as configuration layers through the real loader or as
//! contributions with an explicit origin; the resolver, merge rules,
//! narrowing, validation and normalization are the production ones.

mod support;

mod catalog;
mod contract;
mod merge;
mod narrow;
mod normalize;
mod validate;

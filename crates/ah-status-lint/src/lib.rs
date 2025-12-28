// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Library support for parsing and linting Agent Harbor `.status.org` files.
//!
//! The `ah-status-lint` package provides a standalone CLI linter binary, but
//! other crates (e.g. `ah-cli`) also need to parse `.status.org` plans. This
//! crate exposes the parser and lint rules as a small reusable library.

pub mod parser;
pub mod rules;

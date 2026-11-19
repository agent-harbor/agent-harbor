// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pins the `oq` CLI that every Agent Harbor package bundles beside `ah`.
//!
//! `oq` is the Org-document query and schema CLI
//! (<https://github.com/agent-harbor/oq>). `ah` links its library package,
//! `org-query`, and every package ships the binary of its CLI package,
//! `org-query-cli`, beside `ah` (`specs/Packaging.md` § Package Components).
//!
//! Nix builds that binary with `cargo build --package org-query-cli --bin oq`
//! from this workspace's source and `Cargo.lock`, through the same shared
//! registry policy as every other Rust package (`nix/packages.nix`, checked
//! by `tests/cargo_registry_contract.py`; operator decision 2026-11-19).
//! Cargo can build the binary of a package only when the package is in the
//! workspace's dependency graph, and nothing else here depends on the CLI
//! package, so this crate's single dependency is what keeps `org-query-cli`
//! in `Cargo.lock`, at the same revision as `org-query`.
//!
//! The crate has no code. Its re-export only names what it pins.

pub use oq;

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Behaviour contracts of `ah-starting-point`, found by mutation testing.
//!
//! A `cargo mutants` pass over the crate showed which documented behaviours
//! the existing unit and integration tests leave unchecked: a mutant that
//! changed one of them still passed every test. Each test here pins one such
//! behaviour through the crate's public API, and its doc comment names the
//! mutant(s) it kills (`Kills: <file>:<line>:<col>: <mutation>`, as
//! `cargo mutants --list` printed them when the test was written).
//!
//! The tests are grouped by the source module whose behaviour they pin. They
//! need no ZFS, Btrfs, FUSE daemon, VM or network access; a few spawn `git`
//! against throwaway repositories.
//!
//! Run with: `cargo test -p ah-starting-point --test contracts`

mod auto_select;
mod branch_maintenance;
mod cloud_image_adapter;
mod cost;
mod host_fs;
mod local_image_adapter;
mod support;
mod vm_provider;

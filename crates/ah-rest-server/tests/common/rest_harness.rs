// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The harness moved into the crate so `ah-cli`'s end-to-end tests can use it
//! too — see [`ah_rest_server::test_harness`]. Re-exported here so the existing
//! `common::rest_harness::RestHarness` paths keep working.

#![allow(unused_imports)]

pub use ah_rest_server::test_harness::rest_harness::*;

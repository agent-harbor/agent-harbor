// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Deliberately empty. The probe is [the binary](../bin/), which is gated on
//! `required-features = ["name-the-fixture"]` so that a default build of this
//! crate — and therefore `cargo check --workspace --all-targets` — compiles it
//! away entirely.
//!
//! See `crates/ah-native-root/tests/tpwi_m24_fixture_gating.rs`.

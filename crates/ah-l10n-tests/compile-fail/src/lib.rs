// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixture for tests/build_matrix.rs: one namespace, `cf`.
include!(concat!(env!("OUT_DIR"), "/ah_l10n_generated.rs"));

/// A widget parameter that shows text takes `Msg`.
pub fn show(_text: ah_l10n::Msg) {}

/// The ergonomic widget signature: still no `&str`, since `Msg` has no
/// `From<&str>` (the falsifying mutation of L10N.T5 ah_l10n_compile_fail).
pub fn show_into(_text: impl Into<ah_l10n::Msg>) {}

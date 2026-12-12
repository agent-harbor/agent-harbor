// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Generates the `tui` namespace's compiled catalogs and typed IDs from
//! `l10n/` (specs/Localization.md § ah-l10n, § TUI).

fn main() {
    ah_l10n::build::generate().unwrap_or_else(|error| panic!("{error}"));
}

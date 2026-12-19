// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

fn main() {
    ah_l10n::build::generate().unwrap_or_else(|error| panic!("{error}"));
}

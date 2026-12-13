// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// expect: the trait `From<&str>` is not implemented for `ah_l10n::msg::Msg`
fn main() {
    ah_l10n_build_matrix::show_into("Hi");
}

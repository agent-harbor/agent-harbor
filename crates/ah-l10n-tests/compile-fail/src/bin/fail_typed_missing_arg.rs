// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// expect: this function takes 1 argument but 0 arguments were supplied
use ah_l10n_build_matrix::msg;
fn main() {
    let _ = msg::cf::greeting();
}

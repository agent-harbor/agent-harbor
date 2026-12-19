// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_l10n_build_matrix::msg;
fn main() {
    let _ = (msg::cf::greeting("Ana"), msg::cf::hunks(3u32));
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// expect: cannot find value `user`
use ah_l10n::t;
fn main() {
    let _ = t!("{$user} replied");
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// expect: ToNumArg` is not satisfied
use ah_l10n::tn;
fn main() {
    let _ = tn!("{$count} file", "{$count} files", count = "x");
}

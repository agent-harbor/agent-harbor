// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// expect: must be a string literal
use ah_l10n::t;
fn main() {
    let text = "Text";
    let _ = t!(text);
}

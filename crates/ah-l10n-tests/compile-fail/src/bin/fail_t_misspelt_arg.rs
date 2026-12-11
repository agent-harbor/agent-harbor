// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// expect: unknown argument `usr`
use ah_l10n::t;
fn main() {
    let name = "Ana";
    let _ = t!("{$user} replied", usr = name);
}

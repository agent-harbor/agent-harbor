// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_l10n::t;
fn main() {
    let name = "Ana";
    let _ = t!("{$user} replied", user = name);
}

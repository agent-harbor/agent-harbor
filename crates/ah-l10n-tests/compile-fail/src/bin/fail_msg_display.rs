// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// expect: `Msg` doesn't implement `std::fmt::Display`
use ah_l10n::t;
fn main() {
    let _ = format!("{}", t!("Hi"));
}

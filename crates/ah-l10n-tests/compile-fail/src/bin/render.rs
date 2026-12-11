// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_l10n::{LocaleEnv, Localizer, t};
use ah_l10n_build_matrix::{CATALOGS, msg};

fn main() {
    let de = Localizer::builder(&CATALOGS)
        .configured(Some("de"))
        .env(LocaleEnv::default())
        .build();
    println!("{}", de.format(&t!("Save draft")));
    println!("{}", de.format(&msg::cf::greeting("Ana")));
}

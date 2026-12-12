// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A fixture consumer of `ah-l10n` (namespace `fixture`): its own `l10n/`
//! tree, a `build.rs` that generates `CATALOGS` and the typed-ID `msg`
//! module, and both message forms. The tests in `tests/` drive it.

use ah_l10n::{Msg, t, tn};

include!(concat!(env!("OUT_DIR"), "/ah_l10n_generated.rs"));

/// A plain source-text literal.
pub fn save_draft() -> Msg {
    t!("Save draft")
}

/// A placeholder bound by capturing the local `user`.
pub fn replied(user: &str) -> Msg {
    t!("{$user} replied")
}

/// A declared argument English does not render; a translation selects on it.
pub fn online(user: &str, gender: &str) -> Msg {
    t!("{$user} is online", user = user, vars(gender = gender))
}

/// The plural helper.
pub fn files(count: u64) -> Msg {
    tn!("{$count} file", "{$count} files", count = count)
}

/// A literal with a context and a translator comment.
pub fn open_verb() -> Msg {
    t!("Open", ctx = "verb", comment = "Opens the selected file")
}

/// A literal no translation has.
pub fn only_english() -> Msg {
    t!("Only in English")
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A home of the test's own for an `ah` that launches an agent.
//!
//! `ah` looks an agent's login up in the user's home, which it reads from the
//! password database and not from `HOME`; `_AH_TEST_HOME` stands in for it
//! (`ah_core::resolve_real_user_home`). A test that launches an agent through
//! this module therefore uses the files of its own directory and nothing else.

use std::path::Path;
use std::process::Command;

/// Make `home` the user's home for `command`, by either way `ah` finds it, and
/// leave the runner's keychain and its agents' own home variables out.
pub fn use_home(command: &mut Command, home: &Path) {
    command
        .env("HOME", home)
        .env(ah_core::AH_TEST_HOME_ENV, home)
        .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME")
        .env_remove("GROK_HOME")
        .env_remove("MINIMAX_DATA_DIR");
}

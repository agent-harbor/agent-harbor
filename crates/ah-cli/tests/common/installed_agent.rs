// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Locating the host's installed third-party agent for a real-agent test.
//!
//! The development shell puts its own pinned agents first on `PATH` (an
//! older Codex and Copilot CLI among them), from
//! `/nix/store/<hash>-<package>/bin` directories. A real-agent test measures
//! the agent the host has installed, which is the version the capability
//! records were measured on, so a bare `PATH` lookup would make the result
//! depend on which shell ran the test. The lookup order here is fixed:
//!
//! 1. the launchers' own override seam, `AH_<AGENT>_BINARY`
//!    (`ah_agents::binary_resolver`);
//! 2. `~/.nix-profile/bin/<program>` (the host's Nix profile);
//! 3. the `PATH` directories outside `/nix/store` (a version manager's, a
//!    system install), in `PATH` order;
//! 4. the remaining `PATH` directories (the development shell's own pins).

use std::path::{Path, PathBuf};

/// The program `program` resolves to for a real-agent test, or `None` when it
/// is not installed anywhere the lookup searches. `binary_env` is the
/// launchers' override variable (`AH_CODEX_BINARY`, …); an empty value is
/// treated as unset.
pub fn installed_agent_program(program: &str, binary_env: &str) -> Option<PathBuf> {
    if let Some(value) = std::env::var_os(binary_env).filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(value));
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    resolve_in(program, home.as_deref(), &dirs)
}

/// [`installed_agent_program`] without the override, over an explicit home
/// and `PATH` (the order the module documentation gives).
pub fn resolve_in(program: &str, home: Option<&Path>, path_dirs: &[PathBuf]) -> Option<PathBuf> {
    if let Some(home) = home {
        let profile = home.join(".nix-profile/bin").join(program);
        if profile.is_file() {
            return Some(profile);
        }
    }
    let installed = |dir: &&PathBuf| !dir.starts_with("/nix/store");
    path_dirs
        .iter()
        .filter(installed)
        .chain(path_dirs.iter())
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}

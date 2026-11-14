// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test-only: the per-user locations an `ah` a test starts resolves by
//! itself, pointed inside the test's own directory.
//!
//! A test that hands its child an `AH_HOME` has isolated Agent Harbor's
//! configuration and most of its state, but not everything the child (and the
//! daemon, recorder or AgentHarborFS host it starts) resolves from the
//! per-user profile: its log (`%APPDATA%\agent-harbor\agent-harbor.log`
//! unless `AH_LOG_FILE` names one), the AgentHarborFS mount, its spawn lock and
//! session backstores (`%LOCALAPPDATA%\AgentHarbor\…`), Git worktrees and
//! shadows (`%LOCALAPPDATA%\ah\…`, `$XDG_CACHE_HOME/ah/…`), and the stores
//! under `$XDG_DATA_HOME` / `$XDG_STATE_HOME`. Run outside
//! `scripts/run-test-suite.sh`, which points these at the run's temporary
//! directory, every such child wrote them into the developer's real profile.
//!
//! [`user_profile_env`] names all of them inside a directory the test owns.
//! `HOME`, `USERPROFILE` and `XDG_CONFIG_HOME` are left alone: Git reads the
//! developer's configuration there, and tests that commit need it.

#![allow(dead_code)] // each test binary uses the part it needs

use std::path::{Path, PathBuf};

/// The variables that point a child's per-user state, cache, data and log
/// locations inside `root`, for `Command::envs`. The directories are created.
pub fn user_profile_env(root: &Path) -> Vec<(&'static str, PathBuf)> {
    let log_dir = root.join("logs");
    let vars = vec![
        ("AH_LOG_FILE", log_dir.join("agent-harbor.log")),
        ("APPDATA", root.join("appdata")),
        ("LOCALAPPDATA", root.join("localappdata")),
        ("XDG_CACHE_HOME", root.join("xdg-cache")),
        ("XDG_DATA_HOME", root.join("xdg-data")),
        ("XDG_STATE_HOME", root.join("xdg-state")),
    ];
    std::fs::create_dir_all(&log_dir).expect("create the test's log directory");
    for (_, dir) in &vars[1..] {
        std::fs::create_dir_all(dir).expect("create the test's profile directory");
    }
    vars
}

// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A scratch user environment for every sandbox-core test that launches a
//! full sandbox, shared by the library's unit tests (`src/lib.rs` includes
//! this file) and by each integration test under `tests/` (each includes it
//! with `#[path = "support/scratch_user_env.rs"] mod scratch_user_env;`).
//!
//! A full-sandbox launch creates the Agent Harbor directories it protects or
//! hides when they are missing, before it forks
//! (`ah_domain_types::agent_harbor_state::ensure_state_roots_exist`,
//! `AgentHarborProtectedConfig::ensure_exist_for_launch`), and resolves them from
//! `HOME` and the XDG base directories. A test that launches one in the
//! test runner's own environment therefore creates
//! `~/.local/state/agent-harbor`, `~/.local/share/agent-harbor`,
//! `~/.local/share/agentharbor` and `~/.config/agent-harbor` in the real
//! user's home. [`ScratchUserEnv`] points those variables into a fixture
//! for the test's lifetime instead.
//!
//! No mock: the launch runs for real, only in a fixture home.

// Each including crate uses a different subset of these helpers (the launch
// guard of the unit tests reads `ScratchUserEnv::active`, which no
// integration test needs).
#![allow(dead_code)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The scratch environments alive in this process, newest last, for the
/// unit tests' launch guard (`crate::tests::assert_launch_stays_in_a_scratch_home`).
static ACTIVE: Mutex<Vec<ActiveScratch>> = Mutex::new(Vec::new());

/// What the launch guard needs to know about a live [`ScratchUserEnv`].
#[derive(Debug, Clone)]
pub struct ActiveScratch {
    /// The fixture `HOME`.
    pub home: PathBuf,
    /// The `HOME` it replaced: the real user's, which a launch must not write.
    pub replaced_home: Option<PathBuf>,
}

/// The directory every scratch home (and the sandbox-core fixtures that sit
/// beside one) is created in: under the workspace `target/`, not `/tmp`,
/// because the sandbox's private `/tmp` would hide a `/tmp` fixture on its
/// own and make a test pass vacuously. Created on first use; canonical.
pub fn fixture_base() -> PathBuf {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/sandbox-core-tests");
    std::fs::create_dir_all(&base).expect("create the sandbox-core fixture base");
    base.canonicalize().expect("canonical sandbox-core fixture base")
}

/// Points `HOME` and `XDG_CONFIG_HOME`/`XDG_STATE_HOME`/`XDG_DATA_HOME` into a
/// fresh fixture home and unsets the `AH_*` overrides that would name a real
/// directory instead, until dropped. The previous values are restored on drop.
/// Changing the process environment is sound here because nextest runs each
/// test in a process of its own: create the guard first in the test, before
/// it starts any thread of its own (the idle workers of a `#[tokio::test]`
/// runtime, which exist already, read no environment).
pub struct ScratchUserEnv {
    home: PathBuf,
    saved: Vec<(&'static str, Option<OsString>)>,
    _dir: tempfile::TempDir,
}

impl ScratchUserEnv {
    /// The variables this guard points into the fixture.
    const VARS: [&'static str; 4] = ["HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME"];
    /// The overrides that would name a real directory instead; unset, so a
    /// test names its own after creating the guard.
    const UNSET: [&'static str; 3] = ["AH_HOME", "AH_DAEMON_DB_PATH", "AH_USER_CONFIG_LOCATION"];

    /// A fresh scratch home under [`fixture_base`].
    pub fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("h")
            .tempdir_in(fixture_base())
            .expect("scratch HOME");
        let home = dir.path().canonicalize().expect("canonical scratch HOME");
        let saved: Vec<_> = Self::VARS
            .iter()
            .chain(&Self::UNSET)
            .map(|key| (*key, std::env::var_os(key)))
            .collect();
        for key in Self::UNSET {
            // SAFETY: as below.
            unsafe { std::env::remove_var(key) };
        }
        let values = [
            home.clone(),
            home.join(".config"),
            home.join(".local").join("state"),
            home.join(".local").join("share"),
        ];
        for (key, value) in Self::VARS.iter().zip(values) {
            // SAFETY: nextest runs each test in a process of its own; the
            // test creates this guard before it starts any thread of its
            // own, so no other thread reads the environment meanwhile.
            unsafe { std::env::set_var(key, value) };
        }
        let replaced_home = saved
            .iter()
            .find(|(key, _)| *key == "HOME")
            .and_then(|(_, value)| value.clone())
            .map(PathBuf::from);
        lock_active().push(ActiveScratch {
            home: home.clone(),
            replaced_home,
        });
        Self {
            home,
            saved,
            _dir: dir,
        }
    }

    /// The fixture `HOME`.
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// The scratch environments alive in this process, newest last.
    pub fn active() -> Vec<ActiveScratch> {
        lock_active().clone()
    }
}

impl Drop for ScratchUserEnv {
    fn drop(&mut self) {
        lock_active().retain(|active| active.home != self.home);
        for (key, value) in &self.saved {
            // SAFETY: as in `new`.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
}

/// The registry, even after a test panicked while holding it (it is a plain
/// list, consistent at every step).
fn lock_active() -> std::sync::MutexGuard<'static, Vec<ActiveScratch>> {
    ACTIVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

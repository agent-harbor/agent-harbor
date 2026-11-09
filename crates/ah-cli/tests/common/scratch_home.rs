// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Scratch home directories for an `ah` a test runs, so nothing it resolves
//! from the user's home lands in the developer's.
//!
//! `AH_HOME` alone does not do that: the per-user log directory derives from
//! `HOME` (`~/Library/Logs` on macOS, `$XDG_DATA_HOME/agent-harbor` on Linux;
//! `ah_logging::primary_log_dir_with`), a terminal UI logs there by default,
//! and the test-harness guard refuses a daemon whose log lies in it
//! (`ah_server::primary_state_guard`, `specs/Auto-Daemonization.md` §
//! "Test-run binding"). Configuration, caches and the agents' own homes
//! resolve from `HOME` and the XDG base directories as well, and
//! `_AH_TEST_HOME` stands in for the password-database home that `ah-agents`
//! consults where `HOME` may have been rewritten for an agent.
//!
//! `XDG_RUNTIME_DIR` is left to the caller: sockets live there, and a scratch
//! directory under the platform temporary directory can be too long for
//! `SUN_LEN` on macOS.
//!
//! [`ScratchWorld`] adds a daemon namespace of the test's own
//! (`private_daemon.rs`, which a test binary including this module includes
//! as well), for an `ah` that auto-starts a daemon or would adopt one.

#![allow(dead_code)] // each test binary uses the part it needs

use std::path::Path;
use std::process::Command;

use crate::private_daemon::PrivateDaemon;

/// One test's world: a scratch directory, and a home and daemon namespace
/// inside it that every `ah` the test runs through [`ScratchWorld::command`]
/// uses.
///
/// On Unix the root is short and under `/tmp`: the namespace's control
/// socket, and any session socket a test puts in [`ScratchWorld::path`], must
/// fit `SUN_LEN`. Elsewhere it is under the platform temporary directory.
pub struct ScratchWorld {
    /// Declared first, so it is dropped first: the daemon a run auto-started
    /// is stopped before its directory is removed.
    daemon: PrivateDaemon,
    root: tempfile::TempDir,
}

impl ScratchWorld {
    /// A world under `/tmp/<prefix>XXXXXX` (Unix).
    pub fn new(prefix: &str) -> std::io::Result<Self> {
        let parent = if cfg!(unix) {
            std::path::PathBuf::from("/tmp")
        } else {
            std::env::temp_dir()
        };
        let root = tempfile::Builder::new().prefix(prefix).tempdir_in(parent)?;
        let home = root.path().join("n");
        std::fs::create_dir_all(&home)?;
        Ok(Self {
            daemon: PrivateDaemon::new(home),
            root,
        })
    }

    /// The scratch directory, for the test's own files and sockets.
    pub fn path(&self) -> &Path {
        self.root.path()
    }

    /// The daemon namespace's root (`AH_HOME`).
    pub fn ah_home(&self) -> &Path {
        self.daemon.home()
    }

    /// `program` with the world's home directories and daemon namespace
    /// (which includes `AH_HOME` and a log file inside it).
    pub fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = Command::new(program);
        isolate_home(&mut command, self.path());
        self.daemon.configure(&mut command);
        command
    }
}

/// Point `command`'s home directories inside `root`, creating them.
pub fn isolate_home(command: &mut Command, root: &Path) {
    let dirs = [
        ("HOME", "h"),
        ("_AH_TEST_HOME", "h"),
        ("XDG_CONFIG_HOME", "xdg-config"),
        ("XDG_STATE_HOME", "xdg-state"),
        ("XDG_DATA_HOME", "xdg-data"),
        ("XDG_CACHE_HOME", "xdg-cache"),
    ];
    for (key, dir) in dirs {
        let path = root.join(dir);
        std::fs::create_dir_all(&path).expect("create a scratch home directory");
        command.env(key, path);
    }
}

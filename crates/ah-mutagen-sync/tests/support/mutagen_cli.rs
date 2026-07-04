// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::path::Path;
use std::process::{Command as StdCommand, Stdio};

use tempfile::{Builder, TempDir};
use tokio::process::Command;

const MUTAGEN_DATA_DIRECTORY: &str = "MUTAGEN_DATA_DIRECTORY";

/// Test-owned Mutagen daemon state.
///
/// Mutagen's daemon IPC endpoint and lock live in the Mutagen data directory,
/// defaulting to `~/.mutagen`; `MUTAGEN_DATA_DIRECTORY` redirects both the
/// daemon and client commands to an isolated location:
/// <https://mutagen.io/documentation/introduction/daemon/#embedding>.
#[derive(Debug)]
pub(crate) struct MutagenTestEnvironment {
    data_dir: TempDir,
}

impl MutagenTestEnvironment {
    pub(crate) fn new(prefix: &str) -> Self {
        let mut builder = Builder::new();
        builder.prefix(prefix);

        #[cfg(unix)]
        let data_dir = builder.tempdir_in("/tmp").expect("create isolated Mutagen data directory");

        #[cfg(not(unix))]
        let data_dir = builder.tempdir().expect("create isolated Mutagen data directory");

        Self { data_dir }
    }

    pub(crate) fn data_dir(&self) -> &Path {
        self.data_dir.path()
    }

    pub(crate) fn command(&self) -> Command {
        let mut command = Command::new("mutagen");
        command.env(MUTAGEN_DATA_DIRECTORY, self.data_dir.path());
        command
    }
}

impl Drop for MutagenTestEnvironment {
    fn drop(&mut self) {
        let _ = StdCommand::new("mutagen")
            .args(["daemon", "stop"])
            .env(MUTAGEN_DATA_DIRECTORY, self.data_dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

pub(crate) fn is_short_isolated_data_dir(path: &Path) -> bool {
    let platform_root_ok = if cfg!(unix) {
        path.starts_with("/tmp")
    } else {
        true
    };

    path.is_absolute()
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("ah-mutagen-"))
        && platform_root_ok
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Behaviour tests of `ah-config-types`' public contracts: the defaults,
//! parsers, validation and resolution rules that `specs/Configuration.md`
//! (and the specs each module cites) and the modules' own documentation
//! promise, exercised through the crate's public API only.
//!
//! Each test pins a behaviour that a mutation pass (cargo-mutants over a
//! round-robin sample of this crate) showed no existing test checked: the
//! assertions are the documented behaviour, never the shape of the
//! implementation. One module per crate module under test; one test binary,
//! so the suite adds a single link step.
//!
//! No mocks: real TOML/JSON deserialization and the crate's real functions.
//! Each test writes its log to `.result/config-contracts-tests/` and prints
//! the log's path and size when it fails.

mod agent_config;
mod data_sources;
mod key_scopes;
mod llm_policy;
mod policy_floor;
mod sandbox_profiles;
mod secret_shielding;
mod workspace_tools;

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// A per-test log file under `.result/config-contracts-tests/`.
///
/// Every test records the values it asserts on, so a failure can be read
/// from the file instead of from the console; the path and size are printed
/// only when the test panics (the repository's test-writing guidelines in
/// `AGENTS.md`).
pub struct TestLog {
    file: fs::File,
    path: PathBuf,
}

impl TestLog {
    /// Creates a uniquely named log for the test `name`.
    pub fn new(name: &str) -> Self {
        let root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/config-contracts-tests");
        fs::create_dir_all(&root).expect("create the log directory");
        let (file, path) = tempfile::Builder::new()
            .prefix(&format!("{name}-"))
            .suffix(".log")
            .tempfile_in(root)
            .expect("create the log")
            .keep()
            .expect("keep the log");
        Self { file, path }
    }

    /// Appends `value` under the heading `label`.
    pub fn record(&mut self, label: &str, value: impl std::fmt::Debug) {
        let _ = writeln!(self.file, "== {label}\n{value:#?}");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "config-contracts test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

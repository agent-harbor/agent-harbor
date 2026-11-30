// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Helpers shared by this crate's integration tests.

// Each test binary compiles this module and uses a subset of it.
#![allow(dead_code)]

pub mod stub_embeddings;

use std::path::{Path, PathBuf};

/// The repository this crate is in.
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A test's log file under `CARGO_TARGET_TMPDIR`: the test writes its full
/// output there, and the guard prints the path and size only when the test
/// panics, so passing tests keep their output out of the console.
pub struct Log {
    path: PathBuf,
}

impl Log {
    pub fn new(test: &str) -> Self {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{test}.log"));
        std::fs::write(&path, "").unwrap();
        Self { path }
    }

    pub fn write(&self, text: &str) {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().append(true).open(&self.path).unwrap();
        writeln!(f, "{text}").unwrap();
    }
}

impl Drop for Log {
    fn drop(&mut self) {
        if std::thread::panicking() {
            use std::io::Write as _;
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            // `Write`, not `eprintln!`: clippy.toml disallows the print macros.
            let _ = writeln!(
                std::io::stderr(),
                "log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

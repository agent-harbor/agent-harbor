// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Values and directory names a shell reads as more than one word when they
//! are not quoted. Each runs the program `mark` if that happens, which leaves
//! a file in a directory of the test's own.
//!
//! Compiled by path into `ah-mux`'s unit tests and integration tests.

// No includer uses every helper.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

/// What each name is about, and the name.
pub const ODD_NAMES: [(&str, &str); 4] = [
    ("a space", "x mark space"),
    ("a quote", "a'; mark quote; '"),
    ("a semicolon", "x; mark semicolon; y"),
    ("a command substitution", "x$(mark substitution)"),
];

pub struct OddNames {
    root: tempfile::TempDir,
}

impl OddNames {
    /// The directory is short: GNU screen drops a typed line of more than
    /// about 750 bytes.
    pub fn new() -> Self {
        let root = tempfile::Builder::new().prefix("ahq").tempdir_in("/tmp").expect("tempdir");
        for name in ["bin", "marks", "home"] {
            std::fs::create_dir(root.path().join(name)).expect("create a directory");
        }
        ah_test_process_tree::write_executable(
            root.path().join("bin/mark"),
            format!(
                "#!/bin/sh\n: > '{}'/\"$1\"\n",
                root.path().join("marks").display()
            ),
        )
        .expect("write the program");
        Self { root }
    }

    pub fn path(&self) -> &Path {
        self.root.path()
    }

    pub fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    /// `PATH` with the program `mark` in front.
    pub fn search_path(&self) -> String {
        format!(
            "{}:{}",
            self.root.path().join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        )
    }

    /// The directory called `name`, created on first use.
    pub fn directory(&self, name: &str) -> PathBuf {
        let directory = self.root.path().join(name);
        std::fs::create_dir_all(&directory).expect("create a directory");
        directory
    }

    /// The marks left so far.
    pub fn marks(&self) -> Vec<String> {
        let mut marks: Vec<String> = std::fs::read_dir(self.root.path().join("marks"))
            .expect("list the marks")
            .map(|mark| mark.expect("a mark").file_name().to_string_lossy().into_owned())
            .collect();
        marks.sort();
        marks
    }
}

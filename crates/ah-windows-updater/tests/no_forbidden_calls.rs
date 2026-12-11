// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Neither the helper nor the package guard may ever stop a process or
//! elevate itself (specs/Packaging.md, "Windows Updates": "Applying an
//! update never force-closes anything"; the guard kills nothing; the helper
//! "never runs elevated itself"). This test fails if any source file of the
//! two packages names the process-killing call, Restart Manager's shutdown,
//! or the shell's launch-with-verb calls.

use std::path::{Path, PathBuf};

fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.is_dir() {
            if name != "target" && name != "fixtures" {
                rust_sources(&path, out);
            }
        } else if name.ends_with(".rs") || name == "Cargo.toml" {
            out.push(path);
        }
    }
}

#[test]
fn no_source_names_a_forbidden_call() {
    // Spelled in pieces, so this file does not match itself.
    let forbidden = [
        ["Terminate", "Process"].concat(),
        ["Terminate", "Job", "Object"].concat(),
        ["Rm", "Shutdown"].concat(),
        ["Shell", "Execute"].concat(),
        ["run", "as\""].concat(),
    ];
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_sources(root, &mut files);
    assert!(
        files.iter().any(|f| f.ends_with("msi-guard/src/lib.rs")),
        "the guard's sources were not scanned"
    );
    assert!(files.len() > 20, "too few files scanned: {files:?}");
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        for word in &forbidden {
            assert!(
                !text.contains(word.as_str()),
                "{} names {word}",
                f.display()
            );
        }
    }
}

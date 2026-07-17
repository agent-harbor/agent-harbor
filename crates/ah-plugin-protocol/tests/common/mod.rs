// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared helpers for loading golden protocol packets.
#![allow(dead_code)] // each test binary uses a different subset of these helpers

use serde_json::Value;
use std::path::PathBuf;

/// Directory holding the shared golden protocol packets.
pub fn goldens_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/goldens")
}

/// Load and parse a golden packet by file stem (without `.json`).
pub fn load_golden(name: &str) -> Value {
    let path = goldens_dir().join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read golden {}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse golden {}: {e}", path.display()))
}

/// Every golden packet file stem in the fixtures directory.
pub fn all_golden_names() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(goldens_dir())
        .expect("read goldens dir")
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) == Some("json") {
                p.file_stem().and_then(|s| s.to_str()).map(|s| s.to_string())
            } else {
                None
            }
        })
        .collect();
    names.sort();
    names
}

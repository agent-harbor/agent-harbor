// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared fixtures for the NSP2 tests: a workspace of real directories on the
//! real filesystem, each repository holding a unique marker, and a relocated
//! copy of it.

#![allow(dead_code)]

use ah_cache_algebra::protocol::{Member, ProduceParams};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A workspace of `count` repositories `r0`, `r1`, … under `dir/workspace`,
/// and the same layout under `dir/relocated`.
pub struct Workspace {
    pub root: PathBuf,
    pub relocated: PathBuf,
    pub ids: Vec<String>,
    pub markers: BTreeMap<String, String>,
}

impl Workspace {
    pub fn new(dir: &Path, count: usize) -> Self {
        let root = dir.join("workspace");
        let relocated = dir.join("relocated");
        let mut ids = Vec::new();
        let mut markers = BTreeMap::new();
        for index in 0..count {
            let id = format!("r{index}");
            let marker = format!("AH-NSP2-TEST-MARKER-{id}-{}", std::process::id());
            for base in [&root, &relocated] {
                let repo = base.join(format!("repos/{id}"));
                std::fs::create_dir_all(repo.join("src")).expect("repo dir");
                std::fs::write(repo.join("src/main.txt"), format!("{id}\n{marker}\n"))
                    .expect("source");
            }
            ids.push(id.clone());
            markers.insert(id, marker);
        }
        Self {
            root,
            relocated,
            ids,
            markers,
        }
    }

    pub fn member(&self, id: &str, revision: &str) -> Member {
        Member {
            revision: revision.to_string(),
            path: format!("repos/{id}"),
        }
    }

    /// `produce` parameters over `selection`, each at `revision_of(id)`.
    pub fn params(
        &self,
        selection: &[&str],
        revision_of: &dyn Fn(&str) -> String,
        configuration: Value,
    ) -> ProduceParams {
        ProduceParams {
            tenant: "org-a".to_string(),
            members: selection
                .iter()
                .map(|id| (id.to_string(), self.member(id, &revision_of(id))))
                .collect(),
            configuration: object(configuration),
            toolchain: BTreeMap::from([("rustc".to_string(), "1.94.1".to_string())]),
            workspace_root: self.root.display().to_string(),
        }
    }
}

pub fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("not an object: {other}"),
    }
}

/// A 40-hex revision derived from `seed`.
pub fn revision(seed: u64) -> String {
    format!("{seed:040x}")
}

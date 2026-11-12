// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The structural half of "never logs in" (`specs/Account-Limits-Dashboard.md`
//! § Never logs in): `ah-account-limits` must not be able to name a login
//! driver. `ah-credentials` holds `login_driver.rs` and `RefreshOrchestrator`
//! and re-exports them at its crate root, so a source grep for module paths
//! would miss a `use ah_credentials::LoginDriver…`. This test checks the
//! resolved dependency graph instead: the normal and build dependency
//! closure of `ah-account-limits` contains neither `ah-credentials` nor any
//! crate that (transitively) depends on it.
//!
//! # Mocks
//!
//! None. It runs the real `cargo metadata` over this workspace.

use ah_process_output::ReliableOutput;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::process::Command;

const SUBJECT: &str = "ah-account-limits";
const FORBIDDEN: &str = "ah-credentials";

/// One resolved package: its name and the ids of the packages it depends on
/// for building or running (dev-dependencies excluded: they never reach a
/// consumer of the library).
struct Node {
    name: String,
    deps: Vec<String>,
}

fn workspace_manifest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml")
}

fn log_path() -> PathBuf {
    let dir = std::env::temp_dir().join("ah-account-limits-tests");
    std::fs::create_dir_all(&dir).expect("create the test log directory");
    dir.join(format!("dependency-closure-{}.log", std::process::id()))
}

/// The resolved graph from `cargo metadata --format-version 1`.
fn resolved_graph() -> BTreeMap<String, Node> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let output = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--manifest-path"])
        .arg(workspace_manifest())
        .reliable_output()
        .expect("run cargo metadata");
    let log = log_path();
    std::fs::write(&log, &output.stderr).expect("write the cargo metadata log");
    assert!(
        output.status.success(),
        "cargo metadata failed; stderr in {} ({} bytes)",
        log.display(),
        output.stderr.len()
    );
    let metadata: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("cargo metadata prints JSON");

    let names: BTreeMap<String, String> = metadata["packages"]
        .as_array()
        .expect("packages array")
        .iter()
        .map(|package| {
            (
                package["id"].as_str().expect("package id").to_string(),
                package["name"].as_str().expect("package name").to_string(),
            )
        })
        .collect();

    metadata["resolve"]["nodes"]
        .as_array()
        .expect("resolve.nodes array")
        .iter()
        .map(|node| {
            let id = node["id"].as_str().expect("node id").to_string();
            let deps = node["deps"]
                .as_array()
                .expect("node deps")
                .iter()
                .filter(|dep| {
                    dep["dep_kinds"].as_array().is_some_and(|kinds| {
                        kinds.iter().any(|kind| kind["kind"].as_str() != Some("dev"))
                    })
                })
                .map(|dep| dep["pkg"].as_str().expect("dep pkg").to_string())
                .collect();
            let name = names.get(&id).cloned().unwrap_or_default();
            (id, Node { name, deps })
        })
        .collect()
}

fn closure(graph: &BTreeMap<String, Node>, roots: &[String]) -> BTreeSet<String> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = roots.iter().cloned().collect();
    while let Some(id) = queue.pop_front() {
        if !seen.insert(id.clone()) {
            continue;
        }
        if let Some(node) = graph.get(&id) {
            queue.extend(node.deps.iter().cloned());
        }
    }
    seen
}

fn ids_named(graph: &BTreeMap<String, Node>, name: &str) -> Vec<String> {
    graph
        .iter()
        .filter(|(_, node)| node.name == name)
        .map(|(id, _)| id.clone())
        .collect()
}

#[test]
fn test_ah_account_limits_dependency_closure_excludes_login_capable_crates() {
    let graph = resolved_graph();
    let subject = ids_named(&graph, SUBJECT);
    assert_eq!(
        subject.len(),
        1,
        "{SUBJECT} resolves to exactly one package"
    );
    let forbidden_roots = ids_named(&graph, FORBIDDEN);
    assert!(
        !forbidden_roots.is_empty(),
        "{FORBIDDEN} must be in the workspace graph, or this test proves nothing"
    );

    // Every crate that depends on ah-credentials, directly or transitively
    // (ah-credentials itself included): any of them can reach a login driver.
    // Computed as the closure of the reversed graph from ah-credentials.
    let mut reversed: BTreeMap<String, Node> = graph
        .iter()
        .map(|(id, node)| {
            (
                id.clone(),
                Node {
                    name: node.name.clone(),
                    deps: Vec::new(),
                },
            )
        })
        .collect();
    for (id, node) in &graph {
        for dep in &node.deps {
            if let Some(dependency) = reversed.get_mut(dep) {
                dependency.deps.push(id.clone());
            }
        }
    }
    let login_capable = closure(&reversed, &forbidden_roots);
    // Non-vacuity: the set has more than ah-credentials (ah-cli, for one).
    assert!(
        login_capable.len() > forbidden_roots.len(),
        "expected crates that depend on {FORBIDDEN}"
    );

    let reached = closure(&graph, &subject);
    assert!(
        reached.len() > 1,
        "{SUBJECT} has dependencies, so its closure is not just itself"
    );
    let violations: Vec<&str> = reached
        .iter()
        .filter(|id| login_capable.contains(*id))
        .map(|id| graph[id].name.as_str())
        .collect();
    assert!(
        violations.is_empty(),
        "{SUBJECT} must not depend on {FORBIDDEN} or a crate that depends on it \
         (specs/Account-Limits-Dashboard.md § Never logs in); its closure reaches {violations:?}"
    );
}

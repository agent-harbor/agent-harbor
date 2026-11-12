// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SBP-M1: the sandbox dependency boundary (`specs/Sandboxing/Sandbox-Spec.md`
//! § Dependency boundary, SBP-AREQ5).
//!
//! The sandbox crates and `ah-domain-types` must not reach the configuration
//! system (`config-core`, `ah-config-types`) through any chain of dependencies,
//! so that backends and the execution core can only be handed a resolved
//! `SandboxSpec` and never a configuration value. This test reads the real
//! dependency graph from `cargo metadata` and walks it.
//!
//! No mocks: the graph is the workspace's own, resolved by the real `cargo`.
//! Only normal and build dependencies are walked — a dev-dependency is not
//! linked into the crate a backend ships.

use ah_process_output::ReliableOutput;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

/// The configuration crates nothing on the sandbox side may reach.
const CONFIGURATION_CRATES: &[&str] = &["config-core", "ah-config-types"];

/// The workspace dependency graph: package name → (normal + build) dependency
/// names, plus where each workspace member lives.
struct Graph {
    deps: BTreeMap<String, BTreeSet<String>>,
    members: BTreeMap<String, PathBuf>,
    root: PathBuf,
}

fn load_graph() -> Graph {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_manifest = manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("crates/ah-domain-types sits two levels below the workspace root")
        .join("Cargo.toml");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    // `--offline`: the lock file is authoritative and the test must not need a
    // network. Without `--filter-platform` the resolve covers every target, so
    // a Windows- or macOS-only edge is walked on every host.
    let output = Command::new(&cargo)
        .args([
            "metadata",
            "--format-version",
            "1",
            "--offline",
            "--manifest-path",
        ])
        .arg(&workspace_manifest)
        .reliable_output()
        .unwrap_or_else(|e| panic!("could not run {cargo} metadata: {e}"));
    if !output.status.success() {
        let log = std::env::temp_dir().join(format!(
            "dependency_boundary_cargo_metadata_{}.log",
            std::process::id()
        ));
        std::fs::write(&log, &output.stderr).expect("write cargo metadata log");
        panic!(
            "cargo metadata failed ({}); stderr in {} ({} bytes)",
            output.status,
            log.display(),
            output.stderr.len()
        );
    }
    let metadata: Value = serde_json::from_slice(&output.stdout).expect("cargo metadata is JSON");

    let packages = metadata["packages"].as_array().expect("packages");
    let name_of: BTreeMap<&str, &str> = packages
        .iter()
        .map(|p| {
            (
                p["id"].as_str().expect("id"),
                p["name"].as_str().expect("name"),
            )
        })
        .collect();
    let workspace_ids: BTreeSet<&str> = metadata["workspace_members"]
        .as_array()
        .expect("workspace_members")
        .iter()
        .map(|id| id.as_str().expect("member id"))
        .collect();
    let members = packages
        .iter()
        .filter(|p| workspace_ids.contains(p["id"].as_str().unwrap_or("")))
        .map(|p| {
            let manifest = PathBuf::from(p["manifest_path"].as_str().expect("manifest_path"));
            (
                p["name"].as_str().expect("name").to_string(),
                manifest.parent().expect("manifest dir").to_path_buf(),
            )
        })
        .collect();

    let mut deps: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for node in metadata["resolve"]["nodes"].as_array().expect("resolve.nodes") {
        let from = name_of[node["id"].as_str().expect("node id")].to_string();
        let entry = deps.entry(from).or_default();
        for dep in node["deps"].as_array().expect("node deps") {
            // `kind` is null for a normal dependency, "build" or "dev" otherwise.
            let linked = dep["dep_kinds"]
                .as_array()
                .expect("dep_kinds")
                .iter()
                .any(|k| k["kind"].is_null() || k["kind"] == "build");
            if linked {
                entry.insert(name_of[dep["pkg"].as_str().expect("dep pkg")].to_string());
            }
        }
    }
    Graph {
        deps,
        members,
        root: workspace_manifest.parent().expect("workspace root").to_path_buf(),
    }
}

/// The shortest dependency path from `start` to any of `targets`, if one exists.
fn path_to(graph: &Graph, start: &str, targets: &[&str]) -> Option<Vec<String>> {
    let mut parent: BTreeMap<String, String> = BTreeMap::new();
    let mut queue = VecDeque::from([start.to_string()]);
    let mut seen = BTreeSet::from([start.to_string()]);
    while let Some(current) = queue.pop_front() {
        if targets.contains(&current.as_str()) {
            let mut path = vec![current.clone()];
            let mut cursor = current;
            while let Some(prev) = parent.get(&cursor) {
                path.push(prev.clone());
                cursor = prev.clone();
            }
            path.reverse();
            return Some(path);
        }
        for next in graph.deps.get(&current).into_iter().flatten() {
            if seen.insert(next.clone()) {
                parent.insert(next.clone(), current.clone());
                queue.push_back(next.clone());
            }
        }
    }
    None
}

/// The crates the boundary covers: every workspace member under `crates/` named
/// `sandbox-*` or `ah-sandbox*` (which includes `sandbox-third-party-profile`),
/// plus `ah-domain-types`. Test harnesses outside `crates/` (for example
/// `tests/sandbox-integration`, which drives the whole product) are not sandbox
/// crates.
fn boundary_crates(graph: &Graph) -> Vec<String> {
    let crates_dir = graph.root.join("crates");
    let mut out: Vec<String> = graph
        .members
        .iter()
        .filter(|(name, dir)| {
            dir.starts_with(&crates_dir)
                && (name.starts_with("sandbox-") || name.starts_with("ah-sandbox"))
        })
        .map(|(name, _)| name.clone())
        .collect();
    out.push("ah-domain-types".to_string());
    out.sort();
    out
}

/// SBP-M1: no sandbox crate, and not `ah-domain-types`, reaches `config-core`
/// or `ah-config-types` transitively.
#[test]
fn test_sandbox_crates_have_no_configuration_dependency() {
    let graph = load_graph();
    let covered = boundary_crates(&graph);

    // Vacuity guard: the selection found the crates the spec names, so an empty
    // or mis-rooted selection cannot pass by checking nothing.
    for expected in [
        "ah-domain-types",
        "ah-sandbox",
        "ah-sandbox-macos",
        "ah-sandbox-windows",
        "sandbox-core",
        "sandbox-third-party-profile",
    ] {
        assert!(
            covered.iter().any(|c| c == expected),
            "{expected} is missing from the boundary selection {covered:?}"
        );
    }
    assert!(covered.len() >= 10, "too few crates selected: {covered:?}");

    // Negative control: the same walk does find config-core from ah-cli, so a
    // walk that cannot see edges would fail here rather than pass below.
    let from_cli = path_to(&graph, "ah-cli", CONFIGURATION_CRATES)
        .expect("ah-cli reaches the configuration system");
    assert!(from_cli.len() >= 2, "{from_cli:?}");

    let violations: Vec<String> = covered
        .iter()
        .filter_map(|name| path_to(&graph, name, CONFIGURATION_CRATES))
        .map(|path| path.join(" -> "))
        .collect();
    assert!(
        violations.is_empty(),
        "sandbox crates must not depend on the configuration system \
         (specs/Sandboxing/Sandbox-Spec.md § Dependency boundary); offending paths:\n  {}",
        violations.join("\n  ")
    );
}

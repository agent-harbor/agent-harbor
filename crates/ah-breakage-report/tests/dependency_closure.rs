// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The default features are pure (`specs/Breakage-Ingestion-API.md`
//! § Placement), milestone BI1; extended in BI1b for `sha2` (the
//! fingerprint) and the builder, fingerprint and aggregation sources.
//!
//! `ah-account-limits` will take this crate's default features (AL22), and
//! its own dependency-closure test forbids `ah-credentials`. So the normal
//! dependency closure of `ah-breakage-report`, with default features, must
//! reach neither `ah-credentials` (nor any crate depending on it) nor an HTTP
//! client or server stack. Checked on the resolved graph from
//! `cargo metadata`, as `crates/ah-account-limits/tests/dependency_closure.rs`
//! does.
//!
//! `tokio` is a known, accepted member of the closure: it arrives only
//! through `ah-domain-types` → `ah-automation-pacing` (which uses
//! `tokio::time::sleep`), the same path `ah-account-limits` already has. The
//! test pins that this crate adds no other path to it, and a source scan
//! pins that the crate itself names no I/O or network API.
//!
//! # Mocks
//!
//! None. It runs the real `cargo metadata` over this workspace and reads the
//! crate's real sources.

mod common;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::process::Command;

use common::TestLog;

const SUBJECT: &str = "ah-breakage-report";

/// Crates whose presence would mean network or credential access.
const FORBIDDEN: &[&str] = &[
    "ah-credentials",
    "reqwest",
    "hyper",
    "hyper-util",
    "h2",
    "axum",
    "ureq",
    "rustls",
    "native-tls",
];

/// The one crate through which `tokio` may enter the closure.
const TOKIO_CARRIER: &str = "ah-automation-pacing";

/// One resolved package: its name and the ids of its normal and build
/// dependencies, under the features `cargo metadata` resolved for the
/// workspace (dev-dependencies excluded: they never reach a consumer).
struct Node {
    name: String,
    deps: Vec<String>,
}

fn workspace_manifest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml")
}

/// The resolved graph of the workspace when only `ah-breakage-report` is
/// built with its default features. `cargo metadata` resolves features for
/// the whole workspace, so `--features` cannot isolate one crate; instead
/// the graph is walked from this crate, following only the dependencies that
/// its default features enable. The optional `utoipa` dependency is behind a
/// non-default feature, so it is excluded by name below.
fn resolved_graph(log: &mut TestLog) -> BTreeMap<String, Node> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let output = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--manifest-path"])
        .arg(workspace_manifest())
        .output()
        .expect("run cargo metadata");
    log.line(String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "cargo metadata failed; see {}",
        log.location()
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

fn ids_named(graph: &BTreeMap<String, Node>, name: &str) -> Vec<String> {
    graph
        .iter()
        .filter(|(_, node)| node.name == name)
        .map(|(id, _)| id.clone())
        .collect()
}

/// The closure of `roots`, never entering a package named in `skip`.
fn closure(graph: &BTreeMap<String, Node>, roots: &[String], skip: &[&str]) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut queue: VecDeque<String> = roots.iter().cloned().collect();
    while let Some(id) = queue.pop_front() {
        let Some(node) = graph.get(&id) else {
            continue;
        };
        if skip.contains(&node.name.as_str()) || !seen.insert(id) {
            continue;
        }
        queue.extend(node.deps.iter().cloned());
    }
    seen
}

/// Every package that depends on one named `name`, directly or transitively,
/// itself included.
fn dependents_of(graph: &BTreeMap<String, Node>, name: &str) -> BTreeSet<String> {
    let mut reversed: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, node) in graph {
        for dep in &node.deps {
            reversed.entry(dep.clone()).or_default().push(id.clone());
        }
    }
    let mut seen = BTreeSet::new();
    let mut queue: VecDeque<String> = ids_named(graph, name).into();
    while let Some(id) = queue.pop_front() {
        if seen.insert(id.clone()) {
            queue.extend(reversed.get(&id).cloned().unwrap_or_default());
        }
    }
    seen
}

#[test]
fn test_bi1_default_features_reach_no_network_or_credentials() {
    let mut log = TestLog::create("test_bi1_default_features_reach_no_network_or_credentials");
    let graph = resolved_graph(&mut log);
    let subject = ids_named(&graph, SUBJECT);
    assert_eq!(
        subject.len(),
        1,
        "{SUBJECT} resolves to exactly one package"
    );
    assert!(
        !ids_named(&graph, "ah-credentials").is_empty(),
        "ah-credentials must be in the workspace graph, or this test proves nothing"
    );

    // `utoipa` is the crate's only optional dependency, enabled only by the
    // `utoipa` feature; leave it out to get the default-feature closure.
    let reached = closure(&graph, &subject, &["utoipa"]);
    let names: BTreeSet<&str> = reached.iter().map(|id| graph[id].name.as_str()).collect();
    log.line(format!("default-feature closure: {names:?}"));
    assert!(
        names.contains("ah-domain-types") && names.contains("regex") && names.contains("sha2"),
        "the closure has the crate's dependencies (sha2 since BI1b); see {}",
        log.location()
    );

    let mut violations: Vec<String> = Vec::new();
    for forbidden in FORBIDDEN {
        let tainted = dependents_of(&graph, forbidden);
        for id in reached.iter().filter(|id| tainted.contains(*id)) {
            violations.push(format!("{} (reaches {forbidden})", graph[id].name));
        }
    }
    violations.sort();
    violations.dedup();
    for violation in &violations {
        log.line(violation);
    }
    assert!(
        violations.is_empty(),
        "{SUBJECT}'s default features must reach no network or credential crate; \
         {} violation(s); see {}",
        violations.len(),
        log.location()
    );

    // tokio enters only through ah-automation-pacing.
    assert!(
        names.contains("tokio"),
        "tokio is expected through {TOKIO_CARRIER}; if it is gone, tighten FORBIDDEN"
    );
    let without_carrier = closure(&graph, &subject, &["utoipa", TOKIO_CARRIER]);
    let tokio_paths = without_carrier.iter().filter(|id| graph[*id].name == "tokio").count();
    assert_eq!(
        tokio_paths,
        0,
        "tokio must reach {SUBJECT} only through {TOKIO_CARRIER}; see {}",
        log.location()
    );
}

#[test]
fn test_bi1_sources_name_no_io_or_network_api() {
    let mut log = TestLog::create("test_bi1_sources_name_no_io_or_network_api");
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let forbidden = [
        "std::fs",
        "std::net",
        "std::process",
        "std::env",
        "File::",
        "TcpStream",
        "UdpSocket",
        "tokio",
        "reqwest",
        "println!",
        "eprintln!",
        "tracing::",
    ];
    let mut files = 0;
    for entry in std::fs::read_dir(&src).expect("read src") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        files += 1;
        let text = std::fs::read_to_string(&path).expect("read source");
        for needle in forbidden {
            let hits = text.matches(needle).count();
            log.line(format!("{}: {needle} x{hits}", path.display()));
            assert_eq!(
                hits,
                0,
                "{} names {needle}; the default features do no I/O; see {}",
                path.display(),
                log.location()
            );
        }
    }
    // BI1: lib, schema, registry, field_path, detectors, validate; BI1b:
    // path, builder, fingerprint, aggregate.
    assert!(files >= 10, "the crate's sources were found ({files})");
}

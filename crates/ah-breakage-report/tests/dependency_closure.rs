// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The default features are pure (`specs/Breakage-Ingestion-API.md`
//! § Placement), milestone BI1; extended in BI1b for `sha2` (the
//! fingerprint) and the builder, fingerprint and aggregation sources, and in
//! BI5 for the `client` feature: its network and runtime dependencies are
//! optional, enabled only by `client`, and the client sources live only in
//! `src/client/`, which only `client` compiles.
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

use ah_process_output::ReliableOutput;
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

/// The subject's manifest, as `cargo metadata` reports it: its optional
/// normal dependencies and its feature table.
struct Manifest {
    optional: BTreeSet<String>,
    features: BTreeMap<String, Vec<String>>,
}

/// The resolved graph of the workspace, with `features` enabled
/// (`--features <crate>/<feature>`), and the subject's manifest.
///
/// `cargo metadata` resolves features for the whole workspace, so
/// `--features` cannot isolate one crate; the default-feature closure is
/// instead walked from this crate leaving out its optional dependencies
/// ([`default_closure`]).
fn resolved_graph_with(log: &mut TestLog, features: &[&str]) -> (BTreeMap<String, Node>, Manifest) {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let mut command = Command::new(cargo);
    command
        .args(["metadata", "--format-version", "1", "--manifest-path"])
        .arg(workspace_manifest());
    for feature in features {
        command.args(["--features", feature]);
    }
    let output = command.reliable_output().expect("run cargo metadata");
    log.line(String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "cargo metadata failed; see {}",
        log.location()
    );
    let metadata: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("cargo metadata prints JSON");

    let subject_package = metadata["packages"]
        .as_array()
        .expect("packages array")
        .iter()
        .find(|package| package["name"] == SUBJECT)
        .expect("the subject package");
    let declared = subject_package["dependencies"].as_array().expect("dependencies");
    let names_where = |optional: bool| -> BTreeSet<String> {
        declared
            .iter()
            .filter(|dep| dep["optional"] == optional && dep["kind"].as_str() != Some("dev"))
            .map(|dep| dep["name"].as_str().expect("dep name").to_string())
            .collect()
    };
    // A name that is also declared non-optional (another target, or a build
    // dependency) is not optional: its edge is always there, so it is never
    // left out of the default-feature graph.
    let required = names_where(false);
    let manifest = Manifest {
        optional: names_where(true).into_iter().filter(|name| !required.contains(name)).collect(),
        features: serde_json::from_value(subject_package["features"].clone())
            .expect("a feature table"),
    };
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

    let graph = metadata["resolve"]["nodes"]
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
        .collect();
    (graph, manifest)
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

/// The closure of the subject with its default features: its non-optional
/// dependencies' closures, never entering a package named in `skip`. The
/// subject's optional dependencies (named in `manifest.optional`) are left
/// out at the first hop only, so a crate that also arrives through another
/// path (`tokio` through `ah-automation-pacing`) is still found.
fn default_closure(
    graph: &BTreeMap<String, Node>,
    subject: &[String],
    manifest: &Manifest,
    skip: &[&str],
) -> BTreeSet<String> {
    let roots: Vec<String> = subject
        .iter()
        .flat_map(|id| graph[id].deps.iter())
        .filter(|dep| !graph.get(*dep).is_some_and(|node| manifest.optional.contains(&node.name)))
        .cloned()
        .collect();
    let mut reached = closure(graph, &roots, skip);
    reached.extend(subject.iter().cloned());
    reached
}

/// `graph` with the subject's edges to its optional dependencies removed.
fn without_optional_edges(
    graph: &BTreeMap<String, Node>,
    subject: &[String],
    manifest: &Manifest,
) -> BTreeMap<String, Node> {
    graph
        .iter()
        .map(|(id, node)| {
            let deps = if subject.contains(id) {
                node.deps
                    .iter()
                    .filter(|dep| {
                        !graph.get(*dep).is_some_and(|dep| manifest.optional.contains(&dep.name))
                    })
                    .cloned()
                    .collect()
            } else {
                node.deps.clone()
            };
            (
                id.clone(),
                Node {
                    name: node.name.clone(),
                    deps,
                },
            )
        })
        .collect()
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
    let (graph, manifest) = resolved_graph_with(&mut log, &[]);
    let subject = ids_named(&graph, SUBJECT);
    assert_eq!(
        subject.len(),
        1,
        "{SUBJECT} resolves to exactly one package"
    );
    assert!(
        manifest.optional.contains("utoipa") && manifest.optional.contains("reqwest"),
        "the optional dependencies were read from the manifest: {:?}",
        manifest.optional
    );
    assert!(
        !ids_named(&graph, "ah-credentials").is_empty(),
        "ah-credentials must be in the workspace graph, or this test proves nothing"
    );

    // The optional dependencies (`utoipa` for the `utoipa` feature, the
    // client runtime's for `client`) are left out to get the default-feature
    // closure, whatever another workspace member enables.
    let reached = default_closure(&graph, &subject, &manifest, &[]);
    let names: BTreeSet<&str> = reached.iter().map(|id| graph[id].name.as_str()).collect();
    log.line(format!("default-feature closure: {names:?}"));
    assert!(
        names.contains("ah-domain-types") && names.contains("regex") && names.contains("sha2"),
        "the closure has the crate's dependencies (sha2 since BI1b); see {}",
        log.location()
    );

    // `cargo metadata` unifies features over the workspace: once a member
    // enables `client` (the daemon and `ah` do, since BI5b), the subject's
    // own node carries its optional edges, and every forbidden crate's
    // dependents would include the subject itself. Taint is therefore
    // computed over the graph with the subject's optional edges removed,
    // the graph its default features resolve to.
    let default_graph = without_optional_edges(&graph, &subject, &manifest);
    let mut violations: Vec<String> = Vec::new();
    for forbidden in FORBIDDEN {
        let tainted = dependents_of(&default_graph, forbidden);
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
    let without_carrier = default_closure(&graph, &subject, &manifest, &[TOKIO_CARRIER]);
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

/// The client runtime is the `client` feature and nothing else
/// (`specs/Breakage-Ingestion-API.md` § Placement: "The `client` feature adds
/// `reqwest`, `tokio`, … and the outbox"), milestone BI5.
///
/// - The manifest: `default` is empty, every optional dependency is enabled by
///   exactly one feature (`utoipa` by `utoipa`, the rest by `client`), and
///   `client` names only optional dependencies.
/// - The resolved graph with `--features ah-breakage-report/client` does reach
///   the HTTP stack (so the default test above would notice if the split were
///   lost), and only through the subject's optional dependencies: the same
///   graph without them reaches none of `FORBIDDEN`. Neither reaches
///   `ah-credentials`: the installation token is deliberately not in the vault.
/// - The sources: every I/O and network name is under `src/client/`, which
///   `lib.rs` declares only under `cfg(feature = "client")`, and no other
///   module names it.
#[test]
fn test_bi5_client_feature_is_the_only_path_to_network() {
    let mut log = TestLog::create("test_bi5_client_feature_is_the_only_path_to_network");
    let feature = format!("{SUBJECT}/client");
    let (graph, manifest) = resolved_graph_with(&mut log, &[&feature]);
    log.line(format!("features: {:?}", manifest.features));
    log.line(format!("optional: {:?}", manifest.optional));

    assert_eq!(manifest.features.get("default"), Some(&Vec::new()));
    let client: BTreeSet<String> = manifest
        .features
        .get("client")
        .expect("a client feature")
        .iter()
        .map(|entry| {
            entry
                .strip_prefix("dep:")
                .unwrap_or_else(|| panic!("client enables only dependencies, not {entry}"))
                .to_string()
        })
        .collect();
    let expected_client: BTreeSet<String> = ["ah-config-types", "rand", "reqwest", "tokio"]
        .into_iter()
        .map(str::to_string)
        .collect();
    assert_eq!(client, expected_client);
    let mut optional_expected = expected_client.clone();
    optional_expected.insert("utoipa".to_string());
    assert_eq!(
        manifest.optional, optional_expected,
        "no other optional dependency"
    );
    for (name, entries) in &manifest.features {
        for entry in entries {
            let Some(dep) = entry.strip_prefix("dep:") else {
                continue;
            };
            let owner = if dep == "utoipa" { "utoipa" } else { "client" };
            assert_eq!(name, owner, "{dep} is enabled only by `{owner}`");
        }
    }

    let subject = ids_named(&graph, SUBJECT);
    assert_eq!(subject.len(), 1);
    let full = closure(&graph, &subject, &["utoipa"]);
    let full_names: BTreeSet<&str> = full.iter().map(|id| graph[id].name.as_str()).collect();
    log.line(format!("client closure: {} packages", full_names.len()));
    for needed in ["reqwest", "hyper", "tokio", "ah-config-types", "rand"] {
        assert!(
            full_names.contains(needed),
            "the client closure has {needed}; see {}",
            log.location()
        );
    }
    assert!(
        dependents_of(&graph, "ah-credentials").is_disjoint(&full),
        "the client runtime reaches no credential crate; see {}",
        log.location()
    );
    let pure = default_closure(&graph, &subject, &manifest, &[]);
    for forbidden in FORBIDDEN {
        let tainted = dependents_of(&graph, forbidden);
        // The subject itself is tainted through the very edges left out.
        let hits: Vec<&str> = pure
            .iter()
            .filter(|id| !subject.contains(*id) && tainted.contains(*id))
            .map(|id| graph[id].name.as_str())
            .collect();
        assert!(
            hits.is_empty(),
            "without the optional dependencies nothing reaches {forbidden}: {hits:?}"
        );
    }

    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let lib = std::fs::read_to_string(src.join("lib.rs")).expect("read lib.rs");
    assert_eq!(
        lib.matches("#[cfg(feature = \"client\")]\npub mod client;").count(),
        1
    );
    assert_eq!(lib.matches("mod client").count(), 1, "declared once, gated");
    let client_dir = src.join("client");
    let client_files = std::fs::read_dir(&client_dir)
        .expect("src/client exists")
        .filter(|entry| {
            entry
                .as_ref()
                .is_ok_and(|entry| entry.path().extension().is_some_and(|e| e == "rs"))
        })
        .count();
    assert!(
        client_files >= 8,
        "the client sources were found ({client_files})"
    );
    for entry in std::fs::read_dir(&src).expect("read src") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("read source");
        for needle in ["crate::client", "super::client", "self::client"] {
            assert_eq!(
                text.matches(needle).count(),
                0,
                "{} names {needle}; the pure modules never use the client",
                path.display()
            );
        }
    }
}

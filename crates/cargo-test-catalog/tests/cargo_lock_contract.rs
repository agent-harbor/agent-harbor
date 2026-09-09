// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const DETOURS_LOCK_SOURCE: &str = "git+https://github.com/blocksense-network/detours-rs.git?rev=d2551ceb4dc734f3f4fb36e3e6a0a533cdabd014#d2551ceb4dc734f3f4fb36e3e6a0a533cdabd014";
const DETOURS_VERSION: &str = "0.2.0";
const WINDOWS_REGISTRY_SOURCE: &str = "registry+https://github.com/rust-lang/crates.io-index";
const WINDOWS_VERSION: &str = "0.48.0";

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|path| path.parent())
        .expect("cargo-test-catalog must live at <workspace>/crates/cargo-test-catalog")
        .to_owned()
}

fn log_size(path: &std::path::Path) -> u64 {
    fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0)
}

#[test]
fn cargo_lock_matches_windows_dependency_resolution() {
    let root = workspace_root();
    let log_dir = root.join("target/test-logs/cargo-lock-contract");
    fs::create_dir_all(&log_dir).expect("create Cargo lock contract log directory");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock must be after the Unix epoch")
        .as_nanos();
    let log = log_dir.join(format!(
        "windows-resolution-{}-{}.log",
        std::process::id(),
        nonce
    ));
    let command_line = "cargo metadata --locked --offline --filter-platform \
                        x86_64-pc-windows-msvc --format-version 1";
    fs::write(
        &log,
        format!("contract: Cargo metadata is the source of truth for the pinned detours-rs graph\ncommand: {command_line}\nstatus: not started\n"),
    )
    .expect("initialize Cargo lock contract log");

    let output = Command::new("cargo")
        .current_dir(&root)
        .args([
            "metadata",
            "--locked",
            "--offline",
            "--filter-platform",
            "x86_64-pc-windows-msvc",
            "--format-version",
            "1",
        ])
        .output()
        .unwrap_or_else(|error| {
            fs::write(
                &log,
                format!("command: {command_line}\nlaunch error: {error}\n"),
            )
            .expect("record Cargo metadata launch error");
            panic!(
                "launch cargo metadata: {error}; log={} ({} bytes)",
                log.display(),
                log_size(&log)
            )
        });
    fs::write(
        &log,
        format!(
            "command: {command_line}\nstatus: {}\n\
             --- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ),
    )
    .unwrap_or_else(|error| panic!("write Cargo lock contract log {}: {error}", log.display()));
    let size = log_size(&log);
    assert!(
        output.status.success(),
        "Cargo.lock does not match the Windows-target dependency graph; log={} ({size} bytes)",
        log.display()
    );

    let metadata: serde_json::Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!(
                "parse cargo metadata output: {error}; log={} ({} bytes)",
                log.display(),
                log_size(&log)
            )
        });
    let metadata_packages = metadata
        .get("packages")
        .and_then(serde_json::Value::as_array)
        .expect("cargo metadata must contain a packages array");
    let detours_metadata_packages: Vec<_> = metadata_packages
        .iter()
        .filter(|package| {
            package.get("name").and_then(serde_json::Value::as_str) == Some("detours-rs")
                && package.get("version").and_then(serde_json::Value::as_str)
                    == Some(DETOURS_VERSION)
                && package.get("source").and_then(serde_json::Value::as_str)
                    == Some(DETOURS_LOCK_SOURCE)
        })
        .collect();
    let detours_metadata = detours_metadata_packages.first().copied();
    let declared_dependencies: Vec<_> = detours_metadata
        .and_then(|package| package.get("dependencies"))
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .map(|dependency| {
            (
                dependency.get("name").and_then(serde_json::Value::as_str),
                dependency.get("source").and_then(serde_json::Value::as_str),
                dependency.get("req").and_then(serde_json::Value::as_str),
                dependency.get("kind").and_then(serde_json::Value::as_str),
                dependency.get("target").and_then(serde_json::Value::as_str),
                dependency.get("rename").and_then(serde_json::Value::as_str),
                dependency.get("optional").and_then(serde_json::Value::as_bool),
                dependency.get("uses_default_features").and_then(serde_json::Value::as_bool),
                dependency
                    .get("features")
                    .and_then(serde_json::Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|feature| {
                        feature.as_str().expect("declared dependency feature must be a string")
                    })
                    .collect::<BTreeSet<_>>(),
            )
        })
        .collect();
    // The pinned d2551ceb manifest declares TWO dependencies, and this is
    // `cargo metadata`'s own output for it, not an assumption:
    //
    //   {"name":"windows", ..., "kind":null,    "req":"^0.48"}
    //   {"name":"cc",      ..., "kind":"build", "req":"^1"}
    //
    // `cc` is real -- the crate's `build.rs` calls `cc::Build::new()` -- so the
    // lock must carry the edge. Expecting `windows` alone here is what kept
    // deleting it from `Cargo.lock`, and Cargo puts it straight back: with the
    // edge removed, `cargo metadata --locked` over the COMPLETE graph fails with
    //
    //   error: the lock file ... needs to be updated but --locked was passed
    //   + "cc"
    //
    // which is the oscillation this entry has shown for months. Note the
    // complete-graph check is target-independent, so a `--filter-platform` run
    // that omits build dependencies does not disagree -- it just does not look.
    if detours_metadata_packages.len() != 1
        || declared_dependencies
            != vec![
                (
                    Some("windows"),
                    Some(WINDOWS_REGISTRY_SOURCE),
                    Some("^0.48"),
                    None,
                    None,
                    None,
                    Some(false),
                    Some(true),
                    BTreeSet::from([
                        "Data_Xml_Dom",
                        "Win32_Foundation",
                        "Win32_Security",
                        "Win32_System_Threading",
                        "Win32_UI_WindowsAndMessaging",
                    ]),
                ),
                (
                    Some("cc"),
                    Some(WINDOWS_REGISTRY_SOURCE),
                    Some("^1"),
                    Some("build"),
                    None,
                    None,
                    Some(false),
                    Some(true),
                    BTreeSet::new(),
                ),
            ]
    {
        panic!(
            "the exact pinned detours-rs manifest metadata changed: package_count={}, dependencies={declared_dependencies:?}; log={} ({} bytes)",
            detours_metadata_packages.len(),
            log.display(),
            log_size(&log)
        );
    }

    let detours_id = detours_metadata
        .and_then(|package| package.get("id"))
        .and_then(serde_json::Value::as_str)
        .expect("the pinned detours-rs metadata package must have an id");
    let resolved_nodes: Vec<_> = metadata
        .pointer("/resolve/nodes")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter(|node| node.get("id").and_then(serde_json::Value::as_str) == Some(detours_id))
        .collect();
    let resolved_dependencies: Vec<_> = resolved_nodes
        .first()
        .and_then(|node| node.get("deps"))
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .map(|dependency| {
            let dependency_id = dependency
                .get("pkg")
                .and_then(serde_json::Value::as_str)
                .expect("resolved dependency must have a package id");
            let package = metadata_packages
                .iter()
                .find(|package| {
                    package.get("id").and_then(serde_json::Value::as_str) == Some(dependency_id)
                })
                .expect("resolved dependency must have package metadata");
            (
                dependency.get("name").and_then(serde_json::Value::as_str),
                package
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .expect("resolved dependency package must have a name"),
                package
                    .get("version")
                    .and_then(serde_json::Value::as_str)
                    .expect("resolved dependency package must have a version"),
                package.get("source").and_then(serde_json::Value::as_str),
                dependency
                    .get("dep_kinds")
                    .and_then(serde_json::Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|kind| {
                        (
                            kind.get("kind").and_then(serde_json::Value::as_str),
                            kind.get("target").and_then(serde_json::Value::as_str),
                        )
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .collect();
    // Cargo sorts a node's `deps` by package id, so `cc` comes before `windows`.
    // `cc`'s version is deliberately NOT pinned: it floats on `^1`, and pinning
    // the patch would turn every routine `cc` bump into a red test without
    // telling us anything about the contract under scrutiny, which is that the
    // pinned detours-rs resolves a crates.io `cc` as a BUILD dependency and a
    // crates.io `windows 0.48` as a normal one. Everything identifying the edge
    // -- name, package, source, and dep kind -- is still matched exactly.
    let resolved_cc_version = resolved_dependencies
        .iter()
        .find(|(_, package_name, _, _, _)| *package_name == "cc")
        .map(|(_, _, version, _, _)| *version)
        .unwrap_or_default();
    let expected_resolved_dependencies = vec![
        (
            Some("cc"),
            "cc",
            resolved_cc_version,
            Some(WINDOWS_REGISTRY_SOURCE),
            vec![(Some("build"), None)],
        ),
        (
            Some("windows"),
            "windows",
            WINDOWS_VERSION,
            Some(WINDOWS_REGISTRY_SOURCE),
            vec![(None, None)],
        ),
    ];

    let lock_path = root.join("Cargo.lock");
    let lock_text = fs::read_to_string(&lock_path).unwrap_or_else(|error| {
        let _ = fs::write(&log, format!("read {}: {error}\n", lock_path.display()));
        panic!(
            "read Cargo.lock: {error}; log={} ({} bytes)",
            log.display(),
            log_size(&log)
        )
    });
    let lock: toml::Value = lock_text.parse().unwrap_or_else(|error| {
        let _ = fs::write(&log, format!("parse {}: {error}\n", lock_path.display()));
        panic!(
            "parse Cargo.lock: {error}; log={} ({} bytes)",
            log.display(),
            log_size(&log)
        )
    });
    let packages = lock.get("package").and_then(toml::Value::as_array).unwrap_or_else(|| {
        let _ = fs::write(&log, "Cargo.lock has no package array\n");
        panic!(
            "Cargo.lock has no package array; log={} ({} bytes)",
            log.display(),
            log_size(&log)
        )
    });
    let detours_packages: Vec<_> = packages
        .iter()
        .filter(|package| package.get("name").and_then(toml::Value::as_str) == Some("detours-rs"))
        .collect();
    let detours_lock_identity = detours_packages.first().map(|package| {
        (
            package.get("version").and_then(toml::Value::as_str),
            package.get("source").and_then(toml::Value::as_str),
        )
    });
    if detours_packages.len() != 1
        || resolved_nodes.len() != 1
        || resolved_dependencies != expected_resolved_dependencies
        || detours_lock_identity != Some((Some(DETOURS_VERSION), Some(DETOURS_LOCK_SOURCE)))
    {
        panic!(
            "detours-rs Cargo.lock dependency contract failed: package_count={}, lock_identity={detours_lock_identity:?}, node_count={}, resolved={resolved_dependencies:?}, expected={expected_resolved_dependencies:?}; log={} ({} bytes)",
            detours_packages.len(),
            resolved_nodes.len(),
            log.display(),
            log_size(&log)
        );
    }
}

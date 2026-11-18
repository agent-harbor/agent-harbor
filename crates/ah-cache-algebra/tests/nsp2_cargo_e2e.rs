// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP2 end to end: the same library built for two applications is two
//! artifacts, because Cargo builds it two ways (NSP-AREQ4).
//!
//! A real workspace of three Git repositories, each a tiny crate: a library
//! with the features `fast` and `verbose`, and two binaries that enable
//! different ones. A test builder (`CargoBuilder`, below) compiles a
//! selection for real, offline, with the `cargo` that runs this test, and
//! reports per repository the features Cargo actually compiled it with, read
//! from Cargo's own build messages: Agent Harbor's backends key on what the
//! build system reports and never decide interchangeability themselves.
//!
//! No mocks: real Git, the real compiler, the shipped composable and
//! whole-workspace backends over stores on the real filesystem. Nothing is
//! fetched: the crates have path dependencies only and Cargo runs with
//! `--offline`.

mod common;

use ah_cache_algebra::CacheBackend;
use ah_cache_algebra::protocol::*;
use ah_cache_algebra::reference::{BuildOutcome, BuildRequest, Builder, StoreBackend};
use ah_process_output::ReliableOutput;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Builds a selection of crates as one generated Cargo workspace.
struct CargoBuilder {
    cargo: PathBuf,
}

impl Builder for CargoBuilder {
    fn id(&self) -> String {
        "cargo-test@1".to_string()
    }

    fn build(&self, request: &BuildRequest<'_>, outputs: &Path) -> Result<BuildOutcome, String> {
        let src = request.scratch.join("src");
        let mut members = Vec::new();
        let mut by_manifest = BTreeMap::new();
        for (id, member) in request.members {
            let from = request.workspace_root.join(&member.path);
            ah_cache_algebra::digest::copy_tree(
                &from,
                &src.join(&member.path),
                &[".git", "target"],
            )
            .map_err(|e| format!("{}: {e}", from.display()))?;
            members.push(format!("{:?}", member.path));
            by_manifest.insert(src.join(&member.path).join("Cargo.toml"), id.clone());
        }
        std::fs::write(
            src.join("Cargo.toml"),
            format!(
                "[workspace]\nresolver = \"2\"\nmembers = [{}]\n",
                members.join(", ")
            ),
        )
        .map_err(|e| e.to_string())?;
        let output = Command::new(&self.cargo)
            .args([
                "build",
                "--offline",
                "--message-format=json",
                "--target-dir",
            ])
            .arg(request.scratch.join("target"))
            .current_dir(&src)
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("CARGO_BUILD_TARGET_DIR")
            .env("CARGO_INCREMENTAL", "0")
            .env(
                "RUSTFLAGS",
                format!("--remap-path-prefix={}=/nsp2-src", src.display()),
            )
            .reliable_output()
            .map_err(|e| format!("cannot run cargo: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "cargo build failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        let mut features: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let Ok(message) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if message["reason"] != "compiler-artifact" {
                continue;
            }
            let manifest = PathBuf::from(message["manifest_path"].as_str().unwrap_or_default());
            let Some(id) = by_manifest.get(&manifest) else {
                return Err(format!(
                    "cargo built {} outside the selection",
                    manifest.display()
                ));
            };
            let compiled: BTreeSet<String> = message["features"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|f| f.as_str().map(str::to_string))
                .collect();
            if let Some(known) = features.get(id) {
                if known != &compiled {
                    return Err(format!(
                        "{id} was compiled twice, with {known:?} and {compiled:?}"
                    ));
                }
            }
            features.insert(id.clone(), compiled.clone());
            let dir = outputs.join(id);
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            for file in message["filenames"].as_array().into_iter().flatten() {
                let file = PathBuf::from(file.as_str().unwrap_or_default());
                let name = file.file_name().ok_or("an artifact without a name")?;
                std::fs::copy(&file, dir.join(name))
                    .map_err(|e| format!("{}: {e}", file.display()))?;
            }
            // Cargo's own record of the build, without host paths.
            let record = serde_json::json!({
                "package_id_name": message["target"]["name"],
                "kind": message["target"]["kind"],
                "features": compiled,
                "profile": message["profile"],
            });
            std::fs::write(
                dir.join("cargo-artifact.json"),
                serde_json::to_string_pretty(&record).map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
        }
        let mut configurations = BTreeMap::new();
        for id in request.members.keys() {
            let compiled = features.get(id).ok_or(format!("cargo did not build {id}"))?;
            let mut configuration: Map<String, Value> = request.configuration.clone();
            configuration.insert("features".into(), serde_json::json!(compiled));
            configurations.insert(id.clone(), configuration);
        }
        Ok(BuildOutcome { configurations })
    }
}

fn run(dir: &Path, program: &str, args: &[&str]) -> String {
    let output = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "nsp2")
        .env("GIT_AUTHOR_EMAIL", "nsp2@example.invalid")
        .env("GIT_COMMITTER_NAME", "nsp2")
        .env("GIT_COMMITTER_EMAIL", "nsp2@example.invalid")
        .reliable_output()
        .unwrap_or_else(|e| panic!("{program}: {e}"));
    assert!(
        output.status.success(),
        "{program} {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    std::fs::write(path, text).expect("write");
}

fn commit(repo: &Path, message: &str) -> String {
    if !repo.join(".git").exists() {
        run(repo, "git", &["init", "-q", "-b", "main"]);
    }
    run(repo, "git", &["add", "-A"]);
    run(repo, "git", &["commit", "-q", "-m", message]);
    run(repo, "git", &["rev-parse", "HEAD"])
}

fn app_manifest(name: &str, features: &str) -> String {
    format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [dependencies]\nnsp2lib = {{ path = \"../lib\", features = [{features}] }}\n"
    )
}

/// The library part of `artifact`.
fn part<'a>(artifact: &'a Artifact, repository: &str) -> &'a ArtifactPart {
    artifact
        .parents
        .iter()
        .find(|part| part.members.contains_key(repository))
        .unwrap_or_else(|| panic!("no part for {repository} in {artifact:?}"))
}

fn compiled_features(backend: &StoreBackend, identity: &str) -> Vec<String> {
    let path = backend.store().entry_outputs(identity).join("cargo-artifact.json");
    let record: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("record")).expect("json");
    serde_json::from_value(record["features"].clone()).expect("features")
}

/// A real two-binary Cargo workspace of tiny crates built offline, whose
/// binaries enable different features of one library crate. Producing for
/// each binary yields two distinct library artifacts, and `compatible`
/// refuses to substitute one for the other with an explanation naming the
/// feature; the whole-workspace backend produces one artifact per exact
/// selection.
/// @tag nsp2
/// @tag cache-algebra
#[test]
fn e2e_nsp2_same_library_two_configurations_two_artifacts() {
    let cargo = PathBuf::from(std::env::var("CARGO").expect("CARGO is set for tests by cargo"));
    let dir = tempfile::tempdir().expect("dir");
    let root = dir.path().join("workspace");
    write(
        &root.join("lib/Cargo.toml"),
        "[package]\nname = \"nsp2lib\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [features]\nfast = []\nverbose = []\n",
    );
    write(
        &root.join("lib/src/lib.rs"),
        "#[cfg(feature = \"fast\")]\npub const MODE: &str = \"fast\";\n\
         #[cfg(all(feature = \"verbose\", not(feature = \"fast\")))]\npub const MODE: &str = \"verbose\";\n\
         #[cfg(not(any(feature = \"fast\", feature = \"verbose\")))]\npub const MODE: &str = \"plain\";\n",
    );
    for (app, feature) in [("app-a", "\"fast\""), ("app-b", "\"verbose\"")] {
        write(
            &root.join(app).join("Cargo.toml"),
            &app_manifest(&format!("nsp2-{app}"), feature),
        );
        write(
            &root.join(app).join("src/main.rs"),
            "fn main() { println!(\"{}\", nsp2lib::MODE); }\n",
        );
    }
    let lib_rev = commit(&root.join("lib"), "lib");
    let a_rev = commit(&root.join("app-a"), "app-a");
    let b_rev1 = commit(&root.join("app-b"), "app-b: verbose");

    let member = |id: &str, revision: &str| Member {
        revision: revision.to_string(),
        path: id.to_string(),
    };
    let params = |app: &str, app_rev: &str| ProduceParams {
        tenant: "org-a".into(),
        members: BTreeMap::from([
            ("lib".to_string(), member("lib", &lib_rev)),
            (app.to_string(), member(app, app_rev)),
        ]),
        configuration: serde_json::from_value(serde_json::json!({ "profile": "dev" }))
            .expect("map"),
        toolchain: BTreeMap::from([("cargo".to_string(), cargo.display().to_string())]),
        workspace_root: root.display().to_string(),
    };

    let composable = StoreBackend::composable(
        dir.path().join("composable"),
        Box::new(CargoBuilder {
            cargo: cargo.clone(),
        }),
    )
    .expect("composable");
    let a = composable.produce(params("app-a", &a_rev)).expect("produce for app-a");
    let b = composable.produce(params("app-b", &b_rev1)).expect("produce for app-b");
    let (lib_a, lib_b) = (part(&a, "lib"), part(&b, "lib"));

    // Two distinct library artifacts.
    assert_ne!(
        lib_a.identity, lib_b.identity,
        "one library artifact for two configurations"
    );
    assert_eq!(
        lib_a.members, lib_b.members,
        "the same library at the same revision"
    );
    // Vacuity guard: the builds differ in their compiled feature set, as
    // Cargo itself reports it, not only in a label ...
    assert_eq!(
        compiled_features(&composable, &lib_a.identity),
        vec!["fast"]
    );
    assert_eq!(
        compiled_features(&composable, &lib_b.identity),
        vec!["verbose"]
    );
    // ... and in what the compiled code does.
    for (artifact, app, expected) in [(&a, "app-a", "fast"), (&b, "app-b", "verbose")] {
        let binary = composable
            .store()
            .entry_outputs(&part(artifact, app).identity)
            .join(format!("nsp2-{app}"));
        let out = run(dir.path(), binary.to_str().expect("utf-8 path"), &[]);
        assert_eq!(
            out, expected,
            "{app} runs the library built with {expected}"
        );
    }

    // compatible refuses the substitution, naming the feature.
    let answer = composable
        .compatible(CompatibleParams {
            left: lib_a.identity.clone(),
            right: lib_b.identity.clone(),
        })
        .expect("compatible");
    assert!(!answer.compatible);
    let features = answer
        .explanation
        .iter()
        .find(|d| d.input == "configuration.features")
        .unwrap_or_else(|| panic!("the explanation names no feature: {:?}", answer.explanation));
    assert_eq!(features.repository.as_deref(), Some("lib"));
    assert_eq!(features.left, serde_json::json!(["fast"]));
    assert_eq!(features.right, serde_json::json!(["verbose"]));
    // ... and combining the two applications' artifacts is refused with it.
    let refused = composable
        .combine(CombineParams {
            artifacts: vec![a.identity.clone(), b.identity.clone()],
        })
        .expect_err("combining two builds of the library");
    assert_eq!(refused.code, ErrorCode::Incompatible);
    assert!(
        refused.message.contains("configuration.features of lib"),
        "{}",
        refused.message
    );

    // Negative control: app-b changed to enable the same feature as app-a.
    // The two binaries then share one library artifact.
    write(
        &root.join("app-b/Cargo.toml"),
        &app_manifest("nsp2-app-b", "\"fast\""),
    );
    let b_rev2 = commit(&root.join("app-b"), "app-b: fast");
    let b2 = composable.produce(params("app-b", &b_rev2)).expect("produce for app-b, fast");
    let lib_b2 = part(&b2, "lib");
    assert_eq!(
        lib_b2.identity, lib_a.identity,
        "the same features share one library artifact"
    );
    assert_eq!(
        compiled_features(&composable, &lib_b2.identity),
        vec!["fast"]
    );
    let same = composable
        .compatible(CompatibleParams {
            left: lib_a.identity.clone(),
            right: lib_b2.identity.clone(),
        })
        .expect("compatible");
    assert!(same.compatible && same.explanation.is_empty(), "{same:?}");
    assert_ne!(part(&b2, "app-b").identity, part(&a, "app-a").identity);

    // The whole-workspace backend produces one artifact per exact selection,
    // even where the library's features agree.
    let whole = StoreBackend::whole_workspace(
        dir.path().join("whole"),
        Box::new(CargoBuilder {
            cargo: cargo.clone(),
        }),
    )
    .expect("whole");
    let wa = whole.produce(params("app-a", &a_rev)).expect("whole: app-a");
    let wb2 = whole.produce(params("app-b", &b_rev2)).expect("whole: app-b");
    assert_ne!(
        wa.identity, wb2.identity,
        "two exact selections, two artifacts"
    );
    assert!(wa.parents.is_empty() && wb2.parents.is_empty());
    assert_eq!(wa.members.keys().collect::<Vec<_>>(), vec!["app-a", "lib"]);
    let again = whole.produce(params("app-a", &a_rev)).expect("whole: app-a again");
    assert_eq!(again, wa, "the exact selection's artifact is reused");
    let answer = whole
        .compatible(CompatibleParams {
            left: wa.identity.clone(),
            right: wb2.identity.clone(),
        })
        .expect("compatible");
    assert!(!answer.compatible);
    assert!(
        answer.explanation.iter().any(|d| d.input == "selection"),
        "{answer:?}"
    );
}

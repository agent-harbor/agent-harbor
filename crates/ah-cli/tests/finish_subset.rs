// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA3b: `ah agent workspace finish-subset --plan <file>`, the hidden helper a
//! session-subset store runs inside an instance's branch
//! (`specs/Workspace-Repositories.md` § "Preparing a session subset",
//! step 2; `wa3b_finish_subset_parks_verifies_and_delivers`).
//!
//! # Mocks
//!
//! None: this checkout's `ah`, real Git repositories, real parking, and a
//! real cache artifact produced and exported by the shipped whole-workspace
//! backend. The helper runs in a plain directory named by `AH_BRANCH_PATH`,
//! as `ah branch exec` names a branch's path; the per-provider tests run it
//! inside real branches.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_cache_algebra::CacheBackend as _;
use ah_cache_algebra::protocol::{CacheMode, ExportParams, Member, ProduceParams};
use ah_process_output::ReliableOutput as _;
use ah_session_subset::{CacheDelivery, FinishSubsetPlan, FinishSubsetReport, SubsetRepository};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").args(args).current_dir(dir).reliable_output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A repository at `root/<id>` with one commit; its commit.
fn repository(root: &Path, id: &str) -> String {
    let dir = root.join(id);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q"]);
    std::fs::write(dir.join("src.txt"), id).unwrap();
    git(&dir, &["add", "."]);
    git(
        &dir,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@e",
            "commit",
            "-q",
            "-m",
            id,
        ],
    );
    git(&dir, &["rev-parse", "HEAD"])
}

fn finish(root: &Path, plan: &FinishSubsetPlan, dir: &Path) -> std::process::Output {
    let file = dir.join("plan.json");
    std::fs::write(&file, serde_json::to_vec(plan).unwrap()).unwrap();
    Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(["agent", "workspace", "finish-subset", "--plan"])
        .arg(&file)
        .env("AH_BRANCH_PATH", root)
        .env_remove("AH_BRANCH_ID")
        .reliable_output()
        .unwrap()
}

/// In a plain directory, `finish-subset --plan` parks each excluded
/// repository into `.ah-parked/`, refuses a `HEAD` mismatch, imports the
/// plan's cache artifact into `.ah-cache`, and reports `AH_BRANCH_PATH` and
/// the parked set.
#[test]
fn wa3b_finish_subset_parks_verifies_and_delivers() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path().join("instance");
    let app = repository(&root, "app");
    let lib = repository(&root, "lib");

    // A real artifact of `app`, exported as the store exports it.
    let store = dir.path().join("cache-store");
    let backend =
        ah_named_starting_points::prepare::shipped_backend_at(&store, CacheMode::WholeWorkspace)
            .unwrap();
    let artifact = backend
        .produce(ProduceParams {
            tenant: "org".into(),
            members: BTreeMap::from([(
                "app".to_string(),
                Member {
                    revision: app.clone(),
                    path: "app".into(),
                },
            )]),
            configuration: serde_json::Map::new(),
            toolchain: BTreeMap::new(),
            workspace_root: root.display().to_string(),
        })
        .unwrap();
    let bundle = dir.path().join("artifact.bundle");
    let exported = backend
        .export(ExportParams {
            artifacts: vec![artifact.identity.clone()],
            destination: bundle.display().to_string(),
            delivery: None,
        })
        .unwrap();

    let repo = |id: &str, commit: &str| SubsetRepository {
        id: id.into(),
        path: id.into(),
        commit: commit.into(),
    };
    let plan = FinishSubsetPlan {
        selected: vec![repo("app", &app)],
        excluded: vec![repo("lib", &lib)],
        park: true,
        focus: None,
        cache: Some(CacheDelivery {
            dir: ".ah-cache".into(),
            mode: "whole-workspace".into(),
            bundle: PathBuf::from(exported.bundle),
            digest: exported.digest,
            identity: artifact.identity.clone(),
        }),
    };
    let out = finish(&root, &plan, dir.path());
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: FinishSubsetReport = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report.branch_path, root);
    assert_eq!(report.parked, vec!["lib".to_string()]);
    assert!(!root.join("lib").exists());
    assert!(root.join(".ah-parked/lib/src.txt").is_file());
    let cache: Vec<_> = std::fs::read_dir(root.join(".ah-cache")).unwrap().collect();
    assert!(!cache.is_empty(), "the artifact is imported into .ah-cache");

    // A HEAD that is not the plan's commit is refused.
    let other = dir.path().join("other");
    repository(&other, "app");
    let wrong = FinishSubsetPlan {
        selected: vec![repo("app", &lib)],
        excluded: Vec::new(),
        park: true,
        focus: None,
        cache: None,
    };
    let out = finish(&other, &wrong, dir.path());
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("verification failed") && stderr.contains(&lib),
        "{stderr}"
    );
}

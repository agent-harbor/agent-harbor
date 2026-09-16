// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Production-path coverage for local image-artifact registry reconciliation.

#![cfg(unix)]

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use ah_domain_types::starting_point::{
    StartingPointArchitecture, StartingPointArtifactKind, StartingPointExecutionEnvironment,
    StartingPointExecutionEnvironmentKind, StartingPointSourceMaterialization,
};
use ah_local_db::{
    Database, PoolConfig, RecordLayer3ProjectImageArtifactParams, StartingPointStore, TenantContext,
};

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn create(name: &str) -> Self {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-logs/ah-cli-vm-gc");
        std::fs::create_dir_all(&directory).expect("create VM GC test log directory");
        let path = directory.join(format!(
            "{name}-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .unwrap_or_else(|error| panic!("create unique log {}: {error}", path.display()));
        Self { path, file }
    }

    fn record_output(&mut self, label: &str, output: &Output) {
        writeln!(self.file, "\n=== {label} ===\nstatus={}", output.status)
            .expect("write command status");
        self.file.write_all(b"--- stdout ---\n").expect("write stdout header");
        self.file.write_all(&output.stdout).expect("write complete stdout");
        self.file.write_all(b"\n--- stderr ---\n").expect("write stderr header");
        self.file.write_all(&output.stderr).expect("write complete stderr");
        self.file.write_all(b"\n--- end ---\n").expect("write output footer");
    }

    fn record_text(&mut self, label: &str, value: &str) {
        writeln!(self.file, "\n=== {label} ===\n{value}\n--- end ---")
            .expect("write complete text fixture output");
    }

    fn context(&mut self) -> String {
        self.file.flush().expect("flush VM GC test log");
        let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} size={} bytes", self.path.display(), size)
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({} bytes)", self.path.display(), size);
        }
    }
}

fn install_fake_docker(bin_dir: &Path) {
    std::fs::create_dir_all(bin_dir).expect("create fake Docker bin directory");
    let docker = bin_dir.join("docker");
    std::fs::write(
        &docker,
        r#"#!/bin/sh
set -eu
: "${AH_FAKE_DOCKER_INVENTORY:?}"
: "${AH_FAKE_DOCKER_LOG:?}"
printf '%s\n' "$*" >> "$AH_FAKE_DOCKER_LOG"
case "${1-}" in
  info)
    printf '%s\n' '27.0.0-fixture'
    ;;
  images)
    cat "$AH_FAKE_DOCKER_INVENTORY"
    ;;
  inspect)
    image="${4-}"
    if grep -F -x -q -- "$image" "$AH_FAKE_DOCKER_INVENTORY"; then
      printf '%s\n' 'sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'
    else
      printf 'Error response from daemon: No such image: %s\n' "$image" >&2
      exit 1
    fi
    ;;
  rmi)
    image="${2-}"
    if ! grep -F -x -q -- "$image" "$AH_FAKE_DOCKER_INVENTORY"; then
      printf 'Error response from daemon: No such image: %s\n' "$image" >&2
      exit 1
    fi
    grep -F -x -v -- "$image" "$AH_FAKE_DOCKER_INVENTORY" > "$AH_FAKE_DOCKER_INVENTORY.tmp" || true
    mv "$AH_FAKE_DOCKER_INVENTORY.tmp" "$AH_FAKE_DOCKER_INVENTORY"
    ;;
  *)
    printf 'unexpected fake Docker command: %s\n' "$*" >&2
    exit 64
    ;;
esac
"#,
    )
    .expect("write fake Docker executable");
    let mut permissions = std::fs::metadata(&docker).expect("stat fake Docker").permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&docker, permissions).expect("make fake Docker executable");
}

async fn seed_artifact(
    store: &StartingPointStore,
    reference: &str,
    cache_key: &str,
) -> ah_local_db::StartingPointRecord {
    store
        .record_layer3_project_image_artifact(&RecordLayer3ProjectImageArtifactParams {
            repo_url: format!("https://example.invalid/{cache_key}.git"),
            resolved_source_commit: "1111111111111111111111111111111111111111".to_string(),
            source_ref: Some("refs/heads/dev".to_string()),
            recipe_cache_key: cache_key.to_string(),
            recipe_name: "vm-gc-production-path".to_string(),
            recipe_toml: "[recipe]\nname = \"vm-gc-production-path\"\n".to_string(),
            source_materialization: StartingPointSourceMaterialization::FullCheckout,
            parent_base_image: "agent-harbor-agents-base:fixture".to_string(),
            parent_base_image_digest:
                "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                    .to_string(),
            artifact_kind: StartingPointArtifactKind::OciImage,
            provider: "oci".to_string(),
            provider_reference: reference.to_string(),
            execution_environment: StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                name: "docker".to_string(),
            },
            architecture: StartingPointArchitecture {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                variant: None,
            },
            size_bytes: 4096,
            actual_size_bytes: Some(2048),
            logical_size_bytes: Some(4096),
            build_duration: Duration::from_millis(10),
            created_at: chrono::Utc::now(),
        })
        .await
        .expect("seed image-artifact record")
}

fn run_ah(
    args: &[&str],
    home: &Path,
    database_url: &str,
    bin_dir: &Path,
    inventory: &Path,
    docker_log: &Path,
) -> Output {
    let path = std::env::join_paths(std::iter::once(bin_dir.to_path_buf()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .expect("construct fake Docker PATH");
    Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(args)
        .env("AH_HOME", home)
        .env("AH_STARTING_POINT_DB_URL", database_url)
        .env("AH_FAKE_DOCKER_INVENTORY", inventory)
        .env("AH_FAKE_DOCKER_LOG", docker_log)
        .env("PATH", path)
        .output()
        .expect("run ah command")
}

#[tokio::test]
async fn vm_gc_reconciles_registry_and_makes_list_and_status_truthful() {
    let temp = tempfile::tempdir().expect("create production VM GC fixture");
    let database_path = temp.path().join("state.db");
    let database_url = format!("sqlite:{}", database_path.display());
    let database = Database::open(&database_url, &PoolConfig::default())
        .await
        .expect("open migrated VM GC database");
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(database.pool(), &tenant);
    let stale = seed_artifact(
        &store,
        "agent-harbor-project:stale",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    )
    .await;
    let existing = seed_artifact(
        &store,
        "agent-harbor-project:existing",
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    )
    .await;
    drop(store);
    drop(database);

    let bin_dir = temp.path().join("bin");
    let inventory = temp.path().join("images.txt");
    let docker_log = temp.path().join("docker.log");
    install_fake_docker(&bin_dir);
    std::fs::write(&inventory, b"agent-harbor-project:existing\n")
        .expect("write authoritative image inventory");
    std::fs::write(&docker_log, b"").expect("create Docker command log");
    let mut log = TestLog::create("vm-gc-production-registry-reconciliation");

    let dry_run = run_ah(
        &[
            "vm",
            "--orchestrator",
            "docker",
            "--json",
            "gc",
            "--dry-run",
        ],
        temp.path(),
        &database_url,
        &bin_dir,
        &inventory,
        &docker_log,
    );
    log.record_output("gc dry-run", &dry_run);
    let dry_json: serde_json::Value = serde_json::from_slice(&dry_run.stdout)
        .unwrap_or_else(|error| panic!("parse dry-run JSON: {error}; {}", log.context()));
    assert!(
        dry_run.status.success(),
        "dry-run failed; {}",
        log.context()
    );
    assert_eq!(
        dry_json["metadata_residue_candidate_count"],
        1,
        "{}",
        log.context()
    );
    assert_eq!(
        dry_json["metadata_residue_removed_count"],
        0,
        "{}",
        log.context()
    );
    assert_eq!(
        dry_json["candidates"][0]["record_id"],
        stale.id,
        "{}",
        log.context()
    );
    let dry_database = Database::open(&database_url, &PoolConfig::default())
        .await
        .unwrap_or_else(|error| panic!("reopen dry-run database: {error}; {}", log.context()));
    assert!(
        StartingPointStore::new(dry_database.pool(), &tenant)
            .get(&stale.id)
            .await
            .unwrap_or_else(|error| panic!(
                "read stale row after dry-run: {error}; {}",
                log.context()
            ))
            .is_some(),
        "dry-run mutated the stale row; {}",
        log.context()
    );
    drop(dry_database);

    let apply = run_ah(
        &["vm", "--orchestrator", "docker", "--json", "gc"],
        temp.path(),
        &database_url,
        &bin_dir,
        &inventory,
        &docker_log,
    );
    log.record_output("gc apply", &apply);
    let apply_json: serde_json::Value = serde_json::from_slice(&apply.stdout)
        .unwrap_or_else(|error| panic!("parse apply JSON: {error}; {}", log.context()));
    assert!(apply.status.success(), "apply failed; {}", log.context());
    assert_eq!(
        apply_json["metadata_residue_removed_count"],
        1,
        "{}",
        log.context()
    );
    assert_eq!(
        apply_json["metadata_residue_removed"][0]["record_id"],
        stale.id,
        "{}",
        log.context()
    );

    let list = run_ah(
        &["starting-points", "list", "--json"],
        temp.path(),
        &database_url,
        &bin_dir,
        &inventory,
        &docker_log,
    );
    log.record_output("starting-points list", &list);
    let list_json: serde_json::Value = serde_json::from_slice(&list.stdout)
        .unwrap_or_else(|error| panic!("parse list JSON: {error}; {}", log.context()));
    assert!(list.status.success(), "list failed; {}", log.context());
    assert_eq!(list_json["count"], 1, "{}", log.context());
    assert_eq!(
        list_json["starting_points"][0]["id"],
        existing.id,
        "{}",
        log.context()
    );

    let status = run_ah(
        &["starting-points", "status", "--json"],
        temp.path(),
        &database_url,
        &bin_dir,
        &inventory,
        &docker_log,
    );
    log.record_output("starting-points status", &status);
    let status_json: serde_json::Value = serde_json::from_slice(&status.stdout)
        .unwrap_or_else(|error| panic!("parse status JSON: {error}; {}", log.context()));
    assert!(status.status.success(), "status failed; {}", log.context());
    assert_eq!(
        status_json["image_artifacts"]["artifact_count"],
        1,
        "{}",
        log.context()
    );
    assert_eq!(
        status_json["image_artifacts"]["actual_size_bytes"],
        2048,
        "{}",
        log.context()
    );
    assert_eq!(
        status_json["image_artifacts"]["logical_size_bytes"],
        4096,
        "{}",
        log.context()
    );

    let repeat = run_ah(
        &["vm", "--orchestrator", "docker", "--json", "gc"],
        temp.path(),
        &database_url,
        &bin_dir,
        &inventory,
        &docker_log,
    );
    log.record_output("gc repeat", &repeat);
    let repeat_json: serde_json::Value = serde_json::from_slice(&repeat.stdout)
        .unwrap_or_else(|error| panic!("parse repeat JSON: {error}; {}", log.context()));
    assert!(repeat.status.success(), "repeat failed; {}", log.context());
    assert_eq!(
        repeat_json["metadata_residue_candidate_count"],
        0,
        "{}",
        log.context()
    );
    assert_eq!(
        repeat_json["metadata_residue_removed_count"],
        0,
        "{}",
        log.context()
    );

    let docker_commands = std::fs::read_to_string(&docker_log)
        .unwrap_or_else(|error| panic!("read fake Docker command log: {error}; {}", log.context()));
    log.record_text("fake Docker commands", &docker_commands);
    let commands = docker_commands.lines().collect::<Vec<_>>();
    let count = |expected: &str| commands.iter().filter(|line| **line == expected).count();
    assert_eq!(
        count("info --format {{.ServerVersion}}"),
        3,
        "each VM GC command must probe the selected Docker backend; {}",
        log.context()
    );
    assert_eq!(
        count("images --format {{.Repository}}:{{.Tag}}"),
        3,
        "each VM GC command must read authoritative inventory once; {}",
        log.context()
    );
    assert_eq!(
        count("inspect --format {{.Id}} agent-harbor-project:existing"),
        3,
        "the surviving reference must be probed once per run; {}",
        log.context()
    );
    assert_eq!(
        count("inspect --format {{.Id}} agent-harbor-project:stale"),
        3,
        "dry-run must probe once and apply must re-probe after its claim; {}",
        log.context()
    );
    assert!(
        commands.iter().all(|command| {
            command.starts_with("info ")
                || command.starts_with("images ")
                || command.starts_with("inspect ")
        }),
        "metadata-only reconciliation must not invoke a mutating Docker command; {}",
        log.context()
    );
}

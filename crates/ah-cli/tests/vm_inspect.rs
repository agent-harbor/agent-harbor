// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Production-path regressions for `ah vm inspect`.
//!
//! The tests run the real `ah` binary against a protocol-compatible Docker
//! executable and a real migrated SQLite starting-point catalog. This keeps the
//! test deterministic while covering CLI dispatch, backend probing, catalog
//! validation, lineage rendering, and projection semantics end to end.

#![cfg(unix)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::{Write as _, copy};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use ah_domain_types::starting_point::{
    ProviderNativeArtifactRef, StartingPointArchitecture, StartingPointArtifact,
    StartingPointArtifactId, StartingPointArtifactIdentityInput, StartingPointArtifactKind,
    StartingPointExecutionEnvironment, StartingPointExecutionEnvironmentKind,
    StartingPointSourceMaterialization,
};
use ah_local_db::{
    CreateStartingPointArtifactParams, CreateStartingPointParams, Database,
    MAX_PERSISTED_RECIPE_TOML_BYTES, PoolConfig, RecordLayer3ProjectImageArtifactParams,
    RecordLayer4BranchStartingPointArtifactParams, StartingPointRecord, StartingPointStore,
    TenantContext,
};
use tempfile::TempDir;

const IMAGE: &str = "agent-harbor-inspect:current";
const IMAGE_DIGEST: &str =
    "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const LAYER3_CACHE_KEY: &str = "layer3-cache-key-inspection-regression";
const LAYER4_CACHE_KEY: &str = "layer4-cache-key-inspection-regression";
const RECIPE_TOML: &str = r#"[recipe]
name = "inspect-regression"
description = "vm inspect production-path regression"
output_image_pattern = "ah-{family}-{project}"

[base]
kind = "devcontainer"
image = "agent-harbor-agents-base:fixture"
family = "linux-nixos-24.11"

[[stage]]
name = "bootstrap"
script = "bootstrap.sh"
user = "agent"

[output]
tags = ["current"]
"#;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn create(test_name: &str) -> Self {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-logs/ah-cli-vm-inspect");
        std::fs::create_dir_all(&directory).expect("create vm inspect test log directory");
        let path = directory.join(format!(
            "{test_name}-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .unwrap_or_else(|error| panic!("create unique test log {}: {error}", path.display()));
        Self { path, file }
    }

    fn record_output(&mut self, label: &str, output: &Output) {
        writeln!(self.file, "\n=== {label} ===").expect("write command output header");
        writeln!(self.file, "status={}", output.status).expect("write command status");
        self.file.write_all(b"--- stdout ---\n").expect("write stdout header");
        self.file.write_all(&output.stdout).expect("write complete stdout");
        self.file.write_all(b"\n--- stderr ---\n").expect("write stderr header");
        self.file.write_all(&output.stderr).expect("write complete stderr");
        self.file.write_all(b"\n--- end output ---\n").expect("write output footer");
    }

    fn record_file(&mut self, label: &str, path: &Path) {
        writeln!(self.file, "\n=== {label}: {} ===", path.display())
            .expect("write retained-file header");
        let mut source = File::open(path)
            .unwrap_or_else(|error| panic!("open retained file {}: {error}", path.display()));
        copy(&mut source, &mut self.file).expect("copy retained file into test log");
        writeln!(self.file).expect("terminate retained file section");
    }

    fn context(&mut self) -> String {
        self.file.flush().expect("flush vm inspect test log");
        let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} size={} bytes", self.path.display(), size)
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({} bytes)",
                self.path.display(),
                size
            );
        }
    }
}

fn assert_json_keys(document: &serde_json::Value, expected: &[&str], context: &str) {
    let actual = document
        .as_object()
        .unwrap_or_else(|| panic!("inspection JSON is not an object; {context}"))
        .keys()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let expected = expected.iter().copied().collect::<BTreeSet<_>>();
    assert_eq!(
        actual, expected,
        "inspection JSON schema drifted; {context}"
    );
}

fn install_fake_docker(bin_dir: &Path, command_log: &Path) {
    std::fs::create_dir_all(bin_dir).expect("create fake Docker binary directory");
    let docker = bin_dir.join("docker");
    std::fs::write(
        &docker,
        r#"#!/bin/sh
set -eu
: "${AH_FAKE_DOCKER_LOG:?}"
printf '%s\n' "$*" >> "$AH_FAKE_DOCKER_LOG"
case "${1-}" in
  info)
    printf '%s\n' '27.0.0-fixture'
    ;;
  inspect)
    if [ "${AH_FAKE_DOCKER_FAIL_INSPECT-0}" = 1 ]; then
      printf '%s\n' 'fixture backend read failure' >&2
      exit 71
    fi
    if [ "${4-}" = 'missing-image:latest' ]; then
      printf '%s\n' 'Error: No such image: missing-image:latest' >&2
      exit 1
    fi
    printf '%s\n' 'sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'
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
    std::fs::write(command_log, b"").expect("create fake Docker command log");
}

async fn seed_catalog(home: &Path) -> PathBuf {
    let database_path = home.join("state.db");
    let database_url = format!("sqlite:{}", database_path.display());
    let db = Database::open(&database_url, &PoolConfig::default())
        .await
        .expect("open migrated vm inspect catalog");
    let tenant = TenantContext::default();
    let store = StartingPointStore::for_database(&db, &tenant);
    let created_at = chrono::DateTime::parse_from_rfc3339("2026-08-30T06:00:00Z")
        .expect("parse fixture timestamp")
        .with_timezone(&chrono::Utc);
    let environment = StartingPointExecutionEnvironment {
        kind: StartingPointExecutionEnvironmentKind::Devcontainer,
        name: "docker".to_string(),
    };
    let architecture = StartingPointArchitecture {
        os: "linux".to_string(),
        arch: "x86_64".to_string(),
        variant: None,
    };
    let layer3 = store
        .record_layer3_project_image_artifact(&RecordLayer3ProjectImageArtifactParams {
            repo_url: "https://example.invalid/inspect.git".to_string(),
            resolved_source_commit: "1111111111111111111111111111111111111111".to_string(),
            source_ref: Some("refs/heads/dev".to_string()),
            recipe_cache_key: LAYER3_CACHE_KEY.to_string(),
            source_materialization: StartingPointSourceMaterialization::FullCheckout,
            recipe_name: "inspect-regression".to_string(),
            recipe_toml: RECIPE_TOML.to_string(),
            parent_base_image: "agent-harbor-agents-base:fixture".to_string(),
            parent_base_image_digest:
                "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                    .to_string(),
            artifact_kind: StartingPointArtifactKind::OciImage,
            provider: "oci".to_string(),
            provider_reference: "agent-harbor-inspect:layer3".to_string(),
            execution_environment: environment.clone(),
            architecture: architecture.clone(),
            size_bytes: 8192,
            actual_size_bytes: Some(4096),
            logical_size_bytes: Some(8192),
            build_duration: Duration::from_millis(150),
            created_at,
        })
        .await
        .expect("record Layer-3 inspect fixture");
    let parent_identity =
        layer3.artifact_identity.expect("Layer-3 inspect fixture has artifact identity");
    store
        .record_layer4_branch_starting_point_artifact(
            &RecordLayer4BranchStartingPointArtifactParams {
                repo_url: "https://example.invalid/inspect.git".to_string(),
                resolved_source_commit: "2222222222222222222222222222222222222222".to_string(),
                source_ref: Some("refs/heads/dev".to_string()),
                recipe_cache_key: LAYER4_CACHE_KEY.to_string(),
                recipe_name: "inspect-regression".to_string(),
                mode: "clean".to_string(),
                parent_artifact_identity: parent_identity,
                artifact_kind: StartingPointArtifactKind::OciImage,
                provider: "oci".to_string(),
                provider_reference: IMAGE.to_string(),
                provider_metadata: BTreeMap::from([(
                    "recipe_toml".to_string(),
                    RECIPE_TOML.to_string(),
                )]),
                execution_environment: environment,
                architecture,
                size_bytes: 12_288,
                actual_size_bytes: Some(6144),
                logical_size_bytes: Some(12_288),
                build_duration: Duration::from_millis(250),
                created_at: created_at + chrono::Duration::seconds(1),
            },
        )
        .await
        .expect("record Layer-4 inspect fixture");
    drop(store);
    drop(db);
    database_path
}

struct InspectHarness {
    _root: TempDir,
    home: PathBuf,
    database_url: String,
    path: std::ffi::OsString,
    command_log: PathBuf,
}

impl InspectHarness {
    async fn create() -> Self {
        let root = TempDir::new().expect("create vm inspect harness root");
        let home = root.path().join("ah-home");
        std::fs::create_dir_all(&home).expect("create isolated AH home");
        let database_path = seed_catalog(&home).await;
        let command_log = root.path().join("docker-commands.log");
        let bin_dir = root.path().join("bin");
        install_fake_docker(&bin_dir, &command_log);
        let mut paths = vec![bin_dir];
        paths.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        let path = std::env::join_paths(paths).expect("join fake Docker PATH");
        Self {
            _root: root,
            home,
            database_url: format!("sqlite:{}", database_path.display()),
            path,
            command_log,
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .args(args)
            .env("AH_HOME", &self.home)
            .env("AH_STARTING_POINT_DB_URL", &self.database_url)
            .env("AH_FAKE_DOCKER_LOG", &self.command_log)
            .env("PATH", &self.path)
            .env_remove("AH_DEV_MODE")
            .env_remove("AH_DAEMON_DB_PATH");
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("run production ah binary")
    }

    fn write_oversized_recipe(&self) -> PathBuf {
        let path = self._root.path().join("oversized-vm-recipe.toml");
        let oversized_description = "x".repeat(MAX_PERSISTED_RECIPE_TOML_BYTES + 1);
        let recipe = RECIPE_TOML.replacen(
            "vm inspect production-path regression",
            &oversized_description,
            1,
        );
        std::fs::write(&path, recipe).expect("write oversized valid recipe");
        let mut permissions =
            std::fs::metadata(&path).expect("stat oversized recipe").permissions();
        permissions.set_mode(0o000);
        std::fs::set_permissions(&path, permissions).expect("make oversized recipe unreadable");
        path
    }

    async fn corrupt_selected_artifact_json(&self) {
        let db = Database::open(&self.database_url, &PoolConfig::default())
            .await
            .expect("reopen vm inspect catalog for corruption regression");
        sqlx::query("UPDATE starting_points SET artifact_json = '{}' WHERE recipe_cache_key = ?")
            .bind(LAYER4_CACHE_KEY)
            .execute(db.pool())
            .await
            .expect("corrupt selected artifact JSON");
    }

    async fn record_by_cache_key(&self, cache_key: &str) -> StartingPointRecord {
        let db = Database::open(&self.database_url, &PoolConfig::default())
            .await
            .expect("reopen vm inspect catalog");
        let tenant = TenantContext::default();
        StartingPointStore::for_database(&db, &tenant)
            .list_all()
            .await
            .expect("list vm inspect catalog")
            .into_iter()
            .find(|record| record.recipe_cache_key.as_deref() == Some(cache_key))
            .unwrap_or_else(|| panic!("fixture record {cache_key} exists"))
    }

    async fn selected_record(&self) -> StartingPointRecord {
        self.record_by_cache_key(LAYER4_CACHE_KEY).await
    }

    async fn duplicate_record(&self, cache_key: &str) -> String {
        let record = self.record_by_cache_key(cache_key).await;
        let artifact = CreateStartingPointArtifactParams {
            artifact_json: record.artifact_json.expect("artifact JSON"),
            artifact_kind: record.artifact_kind.expect("artifact kind"),
            artifact_identity: record.artifact_identity.expect("artifact identity"),
            parent_artifact_identity: record.parent_artifact_identity,
            recipe_cache_key: record.recipe_cache_key,
            resolved_source_commit: record.resolved_source_commit.expect("resolved source commit"),
            source_ref: record.source_ref,
            execution_environment_json: record
                .execution_environment_json
                .expect("execution environment JSON"),
            architecture_json: record.architecture_json.expect("architecture JSON"),
            provider_artifact_ref_json: record
                .provider_artifact_ref_json
                .expect("provider artifact ref JSON"),
            artifact_size_bytes: record.artifact_size_bytes.expect("artifact size"),
            artifact_build_duration_ms: record
                .artifact_build_duration_ms
                .expect("artifact build duration"),
            artifact_created_at: record.artifact_created_at.expect("artifact creation time"),
            artifact_last_used_at: record.artifact_last_used_at,
            artifact_use_count: record.artifact_use_count.expect("artifact use count"),
            retention_class: record.retention_class.expect("retention class"),
        };
        let duplicate_id = format!("duplicate-{}", uuid::Uuid::new_v4());
        let params = CreateStartingPointParams {
            id: Some(duplicate_id.clone()),
            kind: record.kind,
            repo_url: record.repo_url,
            base_commit: record.base_commit,
            working_copy_patch: record.working_copy_patch,
            storage_json: record.storage_json,
            disk_usage_bytes: record.disk_usage_bytes,
            creation_duration_ms: record.creation_duration_ms,
            artifact: Some(artifact),
        };
        let db = Database::open(&self.database_url, &PoolConfig::default())
            .await
            .expect("reopen catalog for duplicate fixture");
        let tenant = TenantContext::default();
        StartingPointStore::for_database(&db, &tenant)
            .insert(&params)
            .await
            .expect("insert duplicate active artifact record");
        duplicate_id
    }

    async fn duplicate_selected_record(&self) {
        self.duplicate_record(LAYER4_CACHE_KEY).await;
    }

    async fn duplicate_parent_with_corrupt_identity_index(&self) {
        let duplicate_id = self.duplicate_record(LAYER3_CACHE_KEY).await;
        let db = Database::open(&self.database_url, &PoolConfig::default())
            .await
            .expect("reopen catalog for hidden parent duplicate corruption");
        sqlx::query("UPDATE starting_points SET artifact_identity = ? WHERE id = ?")
            .bind("hidden-parent-identity-index")
            .bind(duplicate_id)
            .execute(db.pool())
            .await
            .expect("corrupt duplicate parent identity index");
    }

    async fn corrupt_selected_provider_index_reference(&self) {
        let record = self.selected_record().await;
        let mut provider_ref: serde_json::Value = serde_json::from_str(
            record
                .provider_artifact_ref_json
                .as_deref()
                .expect("provider artifact ref JSON"),
        )
        .expect("parse provider artifact ref JSON");
        provider_ref["reference"] = serde_json::json!("hidden-by-corrupt-index:latest");
        let db = Database::open(&self.database_url, &PoolConfig::default())
            .await
            .expect("reopen catalog for provider-index corruption");
        sqlx::query(
            "UPDATE starting_points SET provider_artifact_ref_json = ? WHERE recipe_cache_key = ?",
        )
        .bind(provider_ref.to_string())
        .bind(LAYER4_CACHE_KEY)
        .execute(db.pool())
        .await
        .expect("corrupt selected provider index reference");
    }

    async fn corrupt_selected_lookup_references(&self) {
        let record = self.selected_record().await;
        let mut provider_ref: serde_json::Value = serde_json::from_str(
            record
                .provider_artifact_ref_json
                .as_deref()
                .expect("provider artifact ref JSON"),
        )
        .expect("parse provider artifact ref JSON");
        let mut storage: serde_json::Value =
            serde_json::from_str(&record.storage_json).expect("parse image storage JSON");
        provider_ref["reference"] = serde_json::json!("hidden-by-corrupt-index:latest");
        storage["reference"] = serde_json::json!("hidden-by-corrupt-storage:latest");
        let db = Database::open(&self.database_url, &PoolConfig::default())
            .await
            .expect("reopen catalog for lookup corruption");
        sqlx::query(
            r#"UPDATE starting_points
               SET provider_artifact_ref_json = ?, storage_json = ?
               WHERE recipe_cache_key = ?"#,
        )
        .bind(provider_ref.to_string())
        .bind(storage.to_string())
        .bind(LAYER4_CACHE_KEY)
        .execute(db.pool())
        .await
        .expect("corrupt both selected lookup references");
    }

    async fn corrupt_selected_indexed_cache_key(&self) {
        let db = Database::open(&self.database_url, &PoolConfig::default())
            .await
            .expect("reopen catalog for cache-key index corruption");
        sqlx::query("UPDATE starting_points SET recipe_cache_key = ? WHERE recipe_cache_key = ?")
            .bind("inconsistent-indexed-cache-key")
            .bind(LAYER4_CACHE_KEY)
            .execute(db.pool())
            .await
            .expect("corrupt selected indexed cache key");
    }

    async fn corrupt_selected_canonical_identity(&self) {
        let record = self.selected_record().await;
        let mut artifact: serde_json::Value =
            serde_json::from_str(record.artifact_json.as_deref().expect("selected artifact JSON"))
                .expect("parse selected artifact JSON");
        artifact["resolved_source_commit"] =
            serde_json::json!("3333333333333333333333333333333333333333");
        let db = Database::open(&self.database_url, &PoolConfig::default())
            .await
            .expect("reopen catalog for canonical identity corruption");
        sqlx::query("UPDATE starting_points SET artifact_json = ? WHERE recipe_cache_key = ?")
            .bind(artifact.to_string())
            .bind(LAYER4_CACHE_KEY)
            .execute(db.pool())
            .await
            .expect("corrupt selected canonical identity input");
    }

    async fn rewrite_artifact<F>(&self, cache_key: &str, mutate: F) -> StartingPointArtifactId
    where
        F: FnOnce(&mut StartingPointArtifact),
    {
        let db = Database::open(&self.database_url, &PoolConfig::default())
            .await
            .expect("reopen catalog for canonical artifact rewrite");
        let tenant = TenantContext::default();
        let record = StartingPointStore::for_database(&db, &tenant)
            .list_all()
            .await
            .expect("list catalog for canonical artifact rewrite")
            .into_iter()
            .find(|record| record.recipe_cache_key.as_deref() == Some(cache_key))
            .unwrap_or_else(|| panic!("fixture artifact {cache_key} exists"));
        let mut artifact: StartingPointArtifact =
            serde_json::from_str(record.artifact_json.as_deref().expect("artifact JSON"))
                .expect("parse artifact JSON");
        let mut storage: serde_json::Value =
            serde_json::from_str(&record.storage_json).expect("parse image storage JSON");
        mutate(&mut artifact);
        artifact.id = artifact.expected_identity();
        storage["artifact_identity"] = serde_json::json!(artifact.id.as_str());
        storage["provider"] =
            serde_json::json!(artifact.provider_native_artifact_ref.provider.as_str());
        storage["reference"] =
            serde_json::json!(artifact.provider_native_artifact_ref.reference.as_str());
        if storage.get("parent_artifact_identity").is_some() {
            storage["parent_artifact_identity"] = artifact
                .parent_layer
                .as_ref()
                .map(|parent| serde_json::json!(parent.as_str()))
                .unwrap_or(serde_json::Value::Null);
        }
        sqlx::query(
            r#"UPDATE starting_points
               SET artifact_json = ?, artifact_kind = ?, artifact_identity = ?,
                   parent_artifact_identity = ?, recipe_cache_key = ?,
                   resolved_source_commit = ?, source_ref = ?,
                   execution_environment_json = ?, architecture_json = ?,
                   provider_artifact_ref_json = ?, storage_json = ?
               WHERE recipe_cache_key = ?"#,
        )
        .bind(serde_json::to_string(&artifact).expect("serialize rewritten artifact"))
        .bind(artifact.kind.as_str())
        .bind(artifact.id.as_str())
        .bind(artifact.parent_layer.as_ref().map(|parent| parent.as_str()))
        .bind(artifact.recipe_cache_key.as_deref())
        .bind(&artifact.resolved_source_commit)
        .bind(artifact.source_ref.as_deref())
        .bind(
            serde_json::to_string(&artifact.execution_environment)
                .expect("serialize rewritten execution environment"),
        )
        .bind(serde_json::to_string(&artifact.architecture).expect("serialize architecture"))
        .bind(
            serde_json::to_string(&artifact.provider_native_artifact_ref)
                .expect("serialize rewritten provider ref"),
        )
        .bind(storage.to_string())
        .bind(cache_key)
        .execute(db.pool())
        .await
        .expect("persist canonical artifact rewrite");
        artifact.id
    }
}

#[tokio::test]
async fn vm_inspect_cli_renders_strict_json_projections_and_validated_lineage() {
    let mut log =
        TestLog::create("vm_inspect_cli_renders_strict_json_projections_and_validated_lineage");
    let harness = InspectHarness::create().await;

    let normal = harness.run(&["vm", "inspect", IMAGE, "--orchestrator", "docker", "--json"]);
    log.record_output("normal json", &normal);
    let context = log.context();
    assert!(
        normal.status.success(),
        "normal JSON inspection failed; {context}"
    );
    let document: serde_json::Value = serde_json::from_slice(&normal.stdout)
        .unwrap_or_else(|error| panic!("parse normal inspection JSON: {error}; {context}"));
    assert_json_keys(
        &document,
        &[
            "artifact",
            "backend",
            "base_lineage",
            "digest",
            "found",
            "image",
            "metadata_source",
            "schema_version",
        ],
        &context,
    );
    assert_eq!(document["schema_version"], 1, "{context}");
    assert_eq!(document["found"], true, "{context}");
    assert_eq!(document["image"], IMAGE, "{context}");
    assert_eq!(document["backend"], "docker", "{context}");
    assert_eq!(document["digest"], IMAGE_DIGEST, "{context}");
    assert_eq!(
        document["metadata_source"], "local-cache-index",
        "{context}"
    );
    assert_eq!(document["artifact"]["layer"], 4, "{context}");
    assert_eq!(
        document["artifact"]["cache_key"], LAYER4_CACHE_KEY,
        "{context}"
    );
    assert_eq!(document["artifact"]["provider"], "oci", "{context}");
    assert_json_keys(
        &document["artifact"],
        &[
            "architecture",
            "artifact_identity",
            "cache_key",
            "catalog_record_id",
            "execution_environment",
            "kind",
            "layer",
            "provider",
            "provider_reference",
            "recipe_name",
            "resolved_source_commit",
            "source_ref",
        ],
        &context,
    );
    let lineage = document["base_lineage"].as_array().expect("base_lineage is an array");
    assert_eq!(
        lineage.len(),
        2,
        "Layer 4 must resolve through Layer 3 to Layer 2; {context}"
    );
    assert_eq!(lineage[0]["layer"], 3, "{context}");
    assert_eq!(lineage[0]["cache_key"], LAYER3_CACHE_KEY, "{context}");
    assert_json_keys(
        &lineage[0],
        &[
            "artifact_identity",
            "cache_key",
            "layer",
            "provider",
            "reference",
            "resolved_source_commit",
        ],
        &context,
    );
    assert_eq!(lineage[1]["layer"], 2, "{context}");
    assert_eq!(
        lineage[1]["digest"],
        "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "{context}"
    );
    assert_json_keys(
        &lineage[1],
        &[
            "artifact_identity",
            "digest",
            "layer",
            "provider",
            "reference",
        ],
        &context,
    );

    let human = harness.run(&["vm", "inspect", IMAGE, "--orchestrator", "docker"]);
    log.record_output("normal human", &human);
    let context = log.context();
    assert!(human.status.success(), "human inspection failed; {context}");
    let human = String::from_utf8(human.stdout)
        .unwrap_or_else(|error| panic!("human inspection was not UTF-8: {error}; {context}"));
    for expected in [
        format!("image:    {IMAGE}"),
        "backend:  docker".to_string(),
        format!("digest:   {IMAGE_DIGEST}"),
        "metadata: local-cache-index".to_string(),
        "layer:    4".to_string(),
        "recipe:   inspect-regression".to_string(),
        format!("cache:    {LAYER4_CACHE_KEY}"),
        "base lineage:".to_string(),
        "layer 3: agent-harbor-inspect:layer3".to_string(),
        "layer 2: agent-harbor-agents-base:fixture".to_string(),
    ] {
        assert!(
            human.contains(&expected),
            "human inspection omitted {expected:?}; {context}"
        );
    }
    assert!(
        !human.contains("description ="),
        "normal human inspection disclosed recipe TOML without --recipe; {context}"
    );

    let recipe_json = harness.run(&[
        "vm",
        "inspect",
        IMAGE,
        "--recipe",
        "--orchestrator",
        "docker",
        "--json",
    ]);
    log.record_output("recipe json", &recipe_json);
    let context = log.context();
    assert!(
        recipe_json.status.success(),
        "recipe JSON inspection failed; {context}"
    );
    let recipe_document: serde_json::Value = serde_json::from_slice(&recipe_json.stdout)
        .unwrap_or_else(|error| panic!("parse recipe projection JSON: {error}; {context}"));
    assert_json_keys(
        &recipe_document,
        &[
            "backend",
            "found",
            "image",
            "projection",
            "recipe_toml",
            "schema_version",
        ],
        &context,
    );
    assert_eq!(recipe_document["projection"], "recipe", "{context}");
    assert_eq!(recipe_document["recipe_toml"], RECIPE_TOML, "{context}");

    let recipe_text = harness.run(&[
        "vm",
        "inspect",
        IMAGE,
        "--recipe",
        "--orchestrator",
        "docker",
    ]);
    log.record_output("recipe text", &recipe_text);
    let context = log.context();
    assert!(
        recipe_text.status.success(),
        "recipe text inspection failed; {context}"
    );
    assert_eq!(recipe_text.stdout, RECIPE_TOML.as_bytes(), "{context}");

    let cache_json = harness.run(&[
        "vm",
        "inspect",
        IMAGE,
        "--cache-key",
        "--orchestrator",
        "docker",
        "--json",
    ]);
    log.record_output("cache key json", &cache_json);
    let context = log.context();
    assert!(
        cache_json.status.success(),
        "cache-key JSON inspection failed; {context}"
    );
    let cache_document: serde_json::Value = serde_json::from_slice(&cache_json.stdout)
        .unwrap_or_else(|error| panic!("parse cache-key projection JSON: {error}; {context}"));
    assert_json_keys(
        &cache_document,
        &[
            "backend",
            "cache_key",
            "found",
            "image",
            "projection",
            "schema_version",
        ],
        &context,
    );
    assert_eq!(cache_document["projection"], "cache-key", "{context}");
    assert_eq!(cache_document["cache_key"], LAYER4_CACHE_KEY, "{context}");

    let cache_text = harness.run(&[
        "vm",
        "inspect",
        IMAGE,
        "--cache-key",
        "--orchestrator",
        "docker",
    ]);
    log.record_output("cache key text", &cache_text);
    let context = log.context();
    assert!(
        cache_text.status.success(),
        "cache-key text inspection failed; {context}"
    );
    assert_eq!(
        cache_text.stdout,
        format!("{LAYER4_CACHE_KEY}\n").as_bytes(),
        "{context}"
    );

    let missing = harness.run(&[
        "vm",
        "inspect",
        "missing-image:latest",
        "--orchestrator",
        "docker",
        "--json",
    ]);
    log.record_output("missing image json", &missing);
    let context = log.context();
    assert!(
        missing.status.success(),
        "missing-image JSON inspection failed; {context}"
    );
    let missing_document: serde_json::Value = serde_json::from_slice(&missing.stdout)
        .unwrap_or_else(|error| panic!("parse missing-image JSON: {error}; {context}"));
    assert_json_keys(
        &missing_document,
        &[
            "artifact",
            "backend",
            "base_lineage",
            "digest",
            "found",
            "image",
            "metadata_source",
            "schema_version",
        ],
        &context,
    );
    assert_eq!(missing_document["schema_version"], 1, "{context}");
    assert_eq!(missing_document["found"], false, "{context}");
    assert!(missing_document["artifact"].is_null(), "{context}");
    assert_eq!(
        missing_document["base_lineage"],
        serde_json::json!([]),
        "{context}"
    );

    let unmanaged = harness.run(&[
        "vm",
        "inspect",
        "unmanaged-image:latest",
        "--orchestrator",
        "docker",
        "--json",
    ]);
    log.record_output("unmanaged image json", &unmanaged);
    let context = log.context();
    assert!(
        unmanaged.status.success(),
        "unmanaged-image JSON inspection failed; {context}"
    );
    let unmanaged_document: serde_json::Value = serde_json::from_slice(&unmanaged.stdout)
        .unwrap_or_else(|error| panic!("parse unmanaged-image JSON: {error}; {context}"));
    assert_json_keys(
        &unmanaged_document,
        &[
            "artifact",
            "backend",
            "base_lineage",
            "digest",
            "found",
            "image",
            "metadata_source",
            "schema_version",
        ],
        &context,
    );
    assert_eq!(unmanaged_document["found"], true, "{context}");
    assert_eq!(unmanaged_document["backend"], "docker", "{context}");
    assert_eq!(unmanaged_document["digest"], IMAGE_DIGEST, "{context}");
    assert!(unmanaged_document["metadata_source"].is_null(), "{context}");
    assert!(unmanaged_document["artifact"].is_null(), "{context}");
    assert_eq!(
        unmanaged_document["base_lineage"],
        serde_json::json!([]),
        "{context}"
    );

    let unmanaged_human = harness.run(&[
        "vm",
        "inspect",
        "unmanaged-image:latest",
        "--orchestrator",
        "docker",
    ]);
    log.record_output("unmanaged image human", &unmanaged_human);
    let context = log.context();
    assert!(
        unmanaged_human.status.success(),
        "unmanaged-image human inspection failed; {context}"
    );
    assert!(
        String::from_utf8_lossy(&unmanaged_human.stdout)
            .contains("metadata: unavailable (image is not in the local starting-point catalog)"),
        "unmanaged-image human inspection invented provenance; {context}"
    );

    log.record_file("fake Docker calls", &harness.command_log);
}

#[tokio::test]
async fn vm_inspect_cli_rejects_ignored_projections_and_backend_read_failures() {
    let mut log =
        TestLog::create("vm_inspect_cli_rejects_ignored_projections_and_backend_read_failures");
    let harness = InspectHarness::create().await;

    let conflicting = harness.run(&[
        "vm",
        "inspect",
        IMAGE,
        "--recipe",
        "--cache-key",
        "--orchestrator",
        "docker",
    ]);
    log.record_output("conflicting projection flags", &conflicting);
    let context = log.context();
    assert!(
        !conflicting.status.success(),
        "conflicting projections were accepted; {context}"
    );
    assert!(
        conflicting.stdout.is_empty(),
        "clap failure polluted stdout; {context}"
    );
    assert!(
        String::from_utf8_lossy(&conflicting.stderr).contains("cannot be used with"),
        "clap did not explain the projection conflict; {context}"
    );

    let missing_recipe = harness.run(&[
        "vm",
        "inspect",
        "unmanaged-image:latest",
        "--recipe",
        "--orchestrator",
        "docker",
        "--json",
    ]);
    log.record_output("unmanaged recipe projection", &missing_recipe);
    let context = log.context();
    assert!(
        !missing_recipe.status.success(),
        "missing recipe metadata was ignored; {context}"
    );
    assert!(
        missing_recipe.stdout.is_empty(),
        "failed JSON projection polluted stdout; {context}"
    );
    assert!(
        String::from_utf8_lossy(&missing_recipe.stderr)
            .contains("has no persisted recipe TOML provenance"),
        "missing recipe metadata lacked a corrective diagnostic; {context}"
    );

    let backend_failure = harness
        .command(&["vm", "inspect", IMAGE, "--orchestrator", "docker", "--json"])
        .env("AH_FAKE_DOCKER_FAIL_INSPECT", "1")
        .output()
        .expect("run production ah binary with backend failure");
    log.record_output("backend read failure", &backend_failure);
    let context = log.context();
    assert!(
        !backend_failure.status.success(),
        "backend read failure was hidden; {context}"
    );
    assert!(
        backend_failure.stdout.is_empty(),
        "backend failure polluted stdout; {context}"
    );
    let diagnostic = String::from_utf8_lossy(&backend_failure.stderr);
    assert!(
        diagnostic.contains("inspect image"),
        "missing inspect context; {context}"
    );
    assert!(
        diagnostic.contains("fixture backend read failure"),
        "backend diagnostic was discarded; {context}"
    );
    assert!(
        !diagnostic.contains("not found in any orchestrator"),
        "backend failure was misreported as image absence; {context}"
    );

    harness.corrupt_selected_artifact_json().await;
    let corrupted_catalog =
        harness.run(&["vm", "inspect", IMAGE, "--orchestrator", "docker", "--json"]);
    log.record_output("corrupted catalog", &corrupted_catalog);
    let context = log.context();
    assert!(
        !corrupted_catalog.status.success(),
        "corrupted provenance was rendered; {context}"
    );
    assert!(
        corrupted_catalog.stdout.is_empty(),
        "catalog failure polluted stdout; {context}"
    );
    let diagnostic = String::from_utf8_lossy(&corrupted_catalog.stderr);
    assert!(
        diagnostic.contains("validate starting-point record"),
        "catalog integrity failure lacked record context; {context}"
    );
    assert!(
        diagnostic.contains("parse artifact for image-backed starting point"),
        "catalog artifact corruption was not detected; {context}"
    );

    log.record_file("fake Docker calls", &harness.command_log);
}

#[tokio::test]
async fn vm_inspect_cli_rejects_ambiguous_and_semantically_invalid_catalog_lineage() {
    let mut log = TestLog::create(
        "vm_inspect_cli_rejects_ambiguous_and_semantically_invalid_catalog_lineage",
    );

    let duplicate = InspectHarness::create().await;
    duplicate.duplicate_selected_record().await;
    let output = duplicate.run(&["vm", "inspect", IMAGE, "--orchestrator", "docker", "--json"]);
    log.record_output("duplicate selected provenance", &output);
    let context = log.context();
    assert!(
        !output.status.success(),
        "duplicate provenance was accepted; {context}"
    );
    assert!(
        output.stdout.is_empty(),
        "duplicate failure polluted stdout; {context}"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("2 active provenance records"),
        "duplicate provenance diagnostic was not explicit; {context}"
    );

    let hidden_parent_duplicate = InspectHarness::create().await;
    hidden_parent_duplicate.duplicate_parent_with_corrupt_identity_index().await;
    let output = hidden_parent_duplicate.run(&[
        "vm",
        "inspect",
        IMAGE,
        "--orchestrator",
        "docker",
        "--json",
    ]);
    log.record_output("parent duplicate hidden by corrupt identity index", &output);
    let context = log.context();
    assert!(
        !output.status.success(),
        "corrupt identity index hid an ambiguous parent; {context}"
    );
    assert!(
        output.stdout.is_empty(),
        "hidden-parent failure polluted stdout; {context}"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("exactly one active parent record"),
        "hidden parent duplicate was not included in cardinality validation; {context}"
    );

    let hidden_index = InspectHarness::create().await;
    hidden_index.corrupt_selected_provider_index_reference().await;
    let output = hidden_index.run(&["vm", "inspect", IMAGE, "--orchestrator", "docker", "--json"]);
    log.record_output(
        "storage reference hidden by corrupt provider index",
        &output,
    );
    let context = log.context();
    assert!(
        !output.status.success(),
        "corrupt provider index hid catalog provenance; {context}"
    );
    assert!(
        output.stdout.is_empty(),
        "provider-index failure polluted stdout; {context}"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("inconsistent indexed provider artifact reference"),
        "provider-index disagreement was not validated; {context}"
    );

    let hidden_all_indexes = InspectHarness::create().await;
    hidden_all_indexes.corrupt_selected_lookup_references().await;
    let output =
        hidden_all_indexes.run(&["vm", "inspect", IMAGE, "--orchestrator", "docker", "--json"]);
    log.record_output("artifact reference hidden by both corrupt indexes", &output);
    let context = log.context();
    assert!(
        !output.status.success(),
        "corrupt lookup copies disguised managed provenance as unavailable; {context}"
    );
    assert!(
        output.stdout.is_empty(),
        "lookup corruption failure polluted stdout; {context}"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("inconsistent image provider reference"),
        "canonical artifact reference did not keep the corrupt row discoverable; {context}"
    );

    let cache_index_mismatch = InspectHarness::create().await;
    cache_index_mismatch.corrupt_selected_indexed_cache_key().await;
    let output =
        cache_index_mismatch.run(&["vm", "inspect", IMAGE, "--orchestrator", "docker", "--json"]);
    log.record_output("indexed cache key disagreement", &output);
    let context = log.context();
    assert!(
        !output.status.success(),
        "indexed cache-key disagreement was accepted; {context}"
    );
    assert!(
        output.stdout.is_empty(),
        "cache-key index failure polluted stdout; {context}"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("inconsistent indexed recipe cache key"),
        "cache-key index disagreement was not validated; {context}"
    );

    let canonical_identity_mismatch = InspectHarness::create().await;
    canonical_identity_mismatch.corrupt_selected_canonical_identity().await;
    let output = canonical_identity_mismatch.run(&[
        "vm",
        "inspect",
        IMAGE,
        "--orchestrator",
        "docker",
        "--json",
    ]);
    log.record_output("canonical artifact identity disagreement", &output);
    let context = log.context();
    assert!(
        !output.status.success(),
        "non-canonical artifact identity was accepted; {context}"
    );
    assert!(
        output.stdout.is_empty(),
        "canonical identity failure polluted stdout; {context}"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("does not match its canonical identity"),
        "canonical identity disagreement was not validated; {context}"
    );

    let layer_mismatch = InspectHarness::create().await;
    layer_mismatch
        .rewrite_artifact(LAYER4_CACHE_KEY, |artifact| {
            artifact
                .provider_native_artifact_ref
                .metadata
                .insert("layer".to_string(), "3".to_string());
        })
        .await;
    let output =
        layer_mismatch.run(&["vm", "inspect", IMAGE, "--orchestrator", "docker", "--json"]);
    log.record_output("canonical artifact with conflicting layer", &output);
    let context = log.context();
    assert!(
        !output.status.success(),
        "layer disagreement was accepted; {context}"
    );
    assert!(
        output.stdout.is_empty(),
        "layer failure polluted stdout; {context}"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("stores Layer-4 ownership but artifact"),
        "layer disagreement diagnostic was not explicit; {context}"
    );

    let kind_mismatch = InspectHarness::create().await;
    kind_mismatch
        .rewrite_artifact(LAYER4_CACHE_KEY, |artifact| {
            artifact.kind = StartingPointArtifactKind::LocalVmImage;
        })
        .await;
    let output = kind_mismatch.run(&["vm", "inspect", IMAGE, "--orchestrator", "docker", "--json"]);
    log.record_output("canonical artifact with conflicting kind", &output);
    let context = log.context();
    assert!(
        !output.status.success(),
        "kind disagreement was accepted; {context}"
    );
    assert!(
        output.stdout.is_empty(),
        "kind failure polluted stdout; {context}"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("conflicts with execution environment"),
        "kind/environment disagreement was not validated; {context}"
    );

    let selector_injection = InspectHarness::create().await;
    selector_injection
        .rewrite_artifact(LAYER4_CACHE_KEY, |artifact| {
            artifact.resolved_source_commit = "valid-prefix\nforged-output-line".to_string();
        })
        .await;
    let output = selector_injection.run(&["vm", "inspect", IMAGE, "--orchestrator", "docker"]);
    log.record_output("canonical artifact with multiline output selector", &output);
    let context = log.context();
    assert!(
        !output.status.success(),
        "multiline catalog selector reached human output; {context}"
    );
    assert!(
        output.stdout.is_empty(),
        "selector validation failure polluted stdout; {context}"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("invalid \"resolved source commit\""),
        "multiline selector was not rejected explicitly; {context}"
    );

    let parent_mismatch = InspectHarness::create().await;
    let rewritten_parent = parent_mismatch
        .rewrite_artifact(LAYER3_CACHE_KEY, |artifact| {
            artifact.parent_layer = Some(StartingPointArtifactId::new(
                "sp-artifact-sha256-inconsistent-layer2-parent",
            ));
        })
        .await;
    parent_mismatch
        .rewrite_artifact(LAYER4_CACHE_KEY, |artifact| {
            artifact.parent_layer = Some(rewritten_parent.clone());
            artifact.provider_native_artifact_ref.metadata.insert(
                "parent_artifact_identity".to_string(),
                rewritten_parent.as_str().to_string(),
            );
        })
        .await;
    let output =
        parent_mismatch.run(&["vm", "inspect", IMAGE, "--orchestrator", "docker", "--json"]);
    log.record_output(
        "canonical Layer-3 artifact with false Layer-2 parent",
        &output,
    );
    let context = log.context();
    assert!(
        !output.status.success(),
        "false Layer-2 parent was accepted; {context}"
    );
    assert!(
        output.stdout.is_empty(),
        "parent failure polluted stdout; {context}"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("base reference and digest derive"),
        "Layer-2 identity was not recomputed; {context}"
    );

    let missing_parent = InspectHarness::create().await;
    missing_parent
        .rewrite_artifact(LAYER4_CACHE_KEY, |artifact| {
            let missing = StartingPointArtifactId::new(
                "sp-artifact-sha256-cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
            );
            artifact.parent_layer = Some(missing.clone());
            artifact.provider_native_artifact_ref.metadata.insert(
                "parent_artifact_identity".to_string(),
                missing.as_str().to_string(),
            );
        })
        .await;
    let output =
        missing_parent.run(&["vm", "inspect", IMAGE, "--orchestrator", "docker", "--json"]);
    log.record_output("canonical artifact with missing parent", &output);
    let context = log.context();
    assert!(
        !output.status.success(),
        "missing lineage parent was accepted; {context}"
    );
    assert!(
        output.stdout.is_empty(),
        "missing-parent failure polluted stdout; {context}"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("exactly one active parent record"),
        "missing-parent diagnostic was not explicit; {context}"
    );

    let backend_mismatch = InspectHarness::create().await;
    let rewritten_backend_parent = backend_mismatch
        .rewrite_artifact(LAYER3_CACHE_KEY, |artifact| {
            artifact.provider_native_artifact_ref.provider = "qemu".to_string();
            let base_reference =
                artifact.provider_native_artifact_ref.metadata["parent_base_image"].clone();
            let base_digest =
                artifact.provider_native_artifact_ref.metadata["parent_base_image_digest"].clone();
            let base_provider_ref = ProviderNativeArtifactRef {
                provider: "qemu".to_string(),
                reference: base_reference,
                metadata: BTreeMap::from([
                    ("digest".to_string(), base_digest.clone()),
                    ("layer".to_string(), "2".to_string()),
                ]),
            };
            artifact.parent_layer = Some(StartingPointArtifact::compute_identity(
                StartingPointArtifactIdentityInput {
                    kind: artifact.kind,
                    parent_layer: None,
                    recipe_cache_key: None,
                    source_materialization:
                        ah_domain_types::starting_point::StartingPointSourceMaterialization::FullCheckout,
                    resolved_source_commit: &base_digest,
                    source_ref: None,
                    execution_environment: &artifact.execution_environment,
                    architecture: &artifact.architecture,
                    provider_native_artifact_ref: &base_provider_ref,
                },
            ));
        })
        .await;
    backend_mismatch
        .rewrite_artifact(LAYER4_CACHE_KEY, |artifact| {
            artifact.parent_layer = Some(rewritten_backend_parent.clone());
            artifact.provider_native_artifact_ref.metadata.insert(
                "parent_artifact_identity".to_string(),
                rewritten_backend_parent.as_str().to_string(),
            );
        })
        .await;
    let output =
        backend_mismatch.run(&["vm", "inspect", IMAGE, "--orchestrator", "docker", "--json"]);
    log.record_output("lineage parent from incompatible backend", &output);
    let context = log.context();
    assert!(
        !output.status.success(),
        "incompatible parent backend was accepted; {context}"
    );
    assert!(
        output.stdout.is_empty(),
        "backend-lineage failure polluted stdout; {context}"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("incompatible parent provider"),
        "backend-lineage mismatch was not explicit; {context}"
    );

    let invalid_ancestor_recipe = InspectHarness::create().await;
    let rewritten_invalid_recipe_parent = invalid_ancestor_recipe
        .rewrite_artifact(LAYER3_CACHE_KEY, |artifact| {
            artifact
                .provider_native_artifact_ref
                .metadata
                .insert("recipe_toml".to_string(), "not valid TOML = [".to_string());
        })
        .await;
    invalid_ancestor_recipe
        .rewrite_artifact(LAYER4_CACHE_KEY, |artifact| {
            artifact.parent_layer = Some(rewritten_invalid_recipe_parent.clone());
            artifact.provider_native_artifact_ref.metadata.insert(
                "parent_artifact_identity".to_string(),
                rewritten_invalid_recipe_parent.as_str().to_string(),
            );
        })
        .await;
    let output = invalid_ancestor_recipe.run(&[
        "vm",
        "inspect",
        IMAGE,
        "--orchestrator",
        "docker",
        "--json",
    ]);
    log.record_output("canonical ancestor with invalid recipe provenance", &output);
    let context = log.context();
    assert!(
        !output.status.success(),
        "invalid ancestor recipe provenance was accepted; {context}"
    );
    assert!(
        output.stdout.is_empty(),
        "ancestor-recipe failure polluted stdout; {context}"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("parse persisted recipe provenance"),
        "ancestor recipe provenance was not validated; {context}"
    );

    let legacy = InspectHarness::create().await;
    let legacy_parent = legacy
        .rewrite_artifact(LAYER3_CACHE_KEY, |artifact| {
            artifact.provider_native_artifact_ref.metadata.remove("recipe_toml");
        })
        .await;
    legacy
        .rewrite_artifact(LAYER4_CACHE_KEY, |artifact| {
            artifact.provider_native_artifact_ref.metadata.remove("recipe_toml");
            artifact.parent_layer = Some(legacy_parent.clone());
            artifact.provider_native_artifact_ref.metadata.insert(
                "parent_artifact_identity".to_string(),
                legacy_parent.as_str().to_string(),
            );
        })
        .await;
    let normal = legacy.run(&["vm", "inspect", IMAGE, "--orchestrator", "docker", "--json"]);
    log.record_output("legacy normal inspection", &normal);
    let context = log.context();
    assert!(
        normal.status.success(),
        "legacy normal inspection failed; {context}"
    );
    serde_json::from_slice::<serde_json::Value>(&normal.stdout).unwrap_or_else(|error| {
        panic!("legacy normal output was not strict JSON: {error}; {context}")
    });
    let cache = legacy.run(&[
        "vm",
        "inspect",
        IMAGE,
        "--cache-key",
        "--orchestrator",
        "docker",
    ]);
    log.record_output("legacy cache-key projection", &cache);
    let context = log.context();
    assert!(
        cache.status.success(),
        "legacy cache-key projection failed; {context}"
    );
    assert_eq!(
        cache.stdout,
        format!("{LAYER4_CACHE_KEY}\n").as_bytes(),
        "{context}"
    );
    let recipe = legacy.run(&[
        "vm",
        "inspect",
        IMAGE,
        "--recipe",
        "--orchestrator",
        "docker",
        "--json",
    ]);
    log.record_output("legacy unavailable recipe projection", &recipe);
    let context = log.context();
    assert!(
        !recipe.status.success(),
        "legacy recipe projection guessed content; {context}"
    );
    assert!(
        recipe.stdout.is_empty(),
        "legacy recipe failure polluted stdout; {context}"
    );
    assert!(
        String::from_utf8_lossy(&recipe.stderr).contains("has no persisted recipe TOML provenance"),
        "legacy recipe failure lacked corrective diagnostic; {context}"
    );

    let oversized = InspectHarness::create().await;
    let oversized_recipe = oversized.write_oversized_recipe();
    let output = oversized.run(&[
        "vm",
        "build",
        "--recipe",
        oversized_recipe.to_str().expect("UTF-8 oversized recipe path"),
        "--orchestrator",
        "docker",
        "--json",
    ]);
    log.record_output("oversized validated recipe provenance", &output);
    let context = log.context();
    assert!(
        !output.status.success(),
        "oversized recipe provenance was accepted; {context}"
    );
    assert!(
        output.stdout.is_empty(),
        "oversized recipe failure polluted stdout; {context}"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("immutable recipe provenance is limited"),
        "oversized recipe failure lacked the provenance bound; {context}"
    );

    log.record_file("duplicate fake Docker calls", &duplicate.command_log);
    log.record_file(
        "hidden-parent-duplicate fake Docker calls",
        &hidden_parent_duplicate.command_log,
    );
    log.record_file("hidden-index fake Docker calls", &hidden_index.command_log);
    log.record_file(
        "hidden-all-indexes fake Docker calls",
        &hidden_all_indexes.command_log,
    );
    log.record_file(
        "cache-index-mismatch fake Docker calls",
        &cache_index_mismatch.command_log,
    );
    log.record_file(
        "canonical-identity-mismatch fake Docker calls",
        &canonical_identity_mismatch.command_log,
    );
    log.record_file(
        "layer-mismatch fake Docker calls",
        &layer_mismatch.command_log,
    );
    log.record_file(
        "kind-mismatch fake Docker calls",
        &kind_mismatch.command_log,
    );
    log.record_file(
        "selector-injection fake Docker calls",
        &selector_injection.command_log,
    );
    log.record_file(
        "parent-mismatch fake Docker calls",
        &parent_mismatch.command_log,
    );
    log.record_file(
        "missing-parent fake Docker calls",
        &missing_parent.command_log,
    );
    log.record_file(
        "backend-mismatch fake Docker calls",
        &backend_mismatch.command_log,
    );
    log.record_file(
        "invalid-ancestor-recipe fake Docker calls",
        &invalid_ancestor_recipe.command_log,
    );
    log.record_file("legacy fake Docker calls", &legacy.command_log);
    log.record_file("oversized-recipe fake Docker calls", &oversized.command_log);
}

#[tokio::test]
async fn vm_inspect_cli_rejects_inherited_or_conflicting_recipe_provenance() {
    let mut log =
        TestLog::create("vm_inspect_cli_rejects_inherited_or_conflicting_recipe_provenance");

    let missing_selected_recipe = InspectHarness::create().await;
    missing_selected_recipe
        .rewrite_artifact(LAYER4_CACHE_KEY, |artifact| {
            artifact.provider_native_artifact_ref.metadata.remove("recipe_toml");
        })
        .await;
    let output = missing_selected_recipe.run(&[
        "vm",
        "inspect",
        IMAGE,
        "--recipe",
        "--orchestrator",
        "docker",
        "--json",
    ]);
    log.record_output(
        "selected recipe missing while parent recipe exists",
        &output,
    );
    let context = log.context();
    assert!(
        !output.status.success(),
        "parent recipe provenance was substituted for the selected image; {context}"
    );
    assert!(
        output.stdout.is_empty(),
        "missing selected recipe failure polluted stdout; {context}"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("has no persisted recipe TOML provenance"),
        "missing selected recipe did not fail with corrective guidance; {context}"
    );

    let conflicting_recipe = InspectHarness::create().await;
    let conflicting_toml = RECIPE_TOML.replacen(
        "vm inspect production-path regression",
        "conflicting canonical ancestor provenance",
        1,
    );
    let rewritten_conflicting_parent = conflicting_recipe
        .rewrite_artifact(LAYER3_CACHE_KEY, |artifact| {
            artifact
                .provider_native_artifact_ref
                .metadata
                .insert("recipe_toml".to_string(), conflicting_toml);
        })
        .await;
    conflicting_recipe
        .rewrite_artifact(LAYER4_CACHE_KEY, |artifact| {
            artifact.parent_layer = Some(rewritten_conflicting_parent.clone());
            artifact.provider_native_artifact_ref.metadata.insert(
                "parent_artifact_identity".to_string(),
                rewritten_conflicting_parent.as_str().to_string(),
            );
        })
        .await;
    let output = conflicting_recipe.run(&[
        "vm",
        "inspect",
        IMAGE,
        "--recipe",
        "--orchestrator",
        "docker",
        "--json",
    ]);
    log.record_output("conflicting canonical ancestor recipe", &output);
    let context = log.context();
    assert!(
        !output.status.success(),
        "conflicting canonical recipe provenance was accepted; {context}"
    );
    assert!(
        output.stdout.is_empty(),
        "conflicting recipe failure polluted stdout; {context}"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("conflicting recipe-TOML provenance"),
        "conflicting recipe diagnostic was not explicit; {context}"
    );

    log.record_file(
        "missing-selected-recipe fake Docker calls",
        &missing_selected_recipe.command_log,
    );
    log.record_file(
        "conflicting-recipe fake Docker calls",
        &conflicting_recipe.command_log,
    );
}

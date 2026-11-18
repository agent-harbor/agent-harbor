// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for `ah starting-points list` and `ah starting-points show`.
//!
//! These tests exercise the listing and show logic against an in-memory SQLite
//! database so they can run without any external state. The scenarios are:
//!
//! 1. Empty cache — the list command succeeds gracefully.
//! 2. JSON output — the list output parses as valid JSON with expected fields.
//! 3. Repo filter — `--repo` correctly narrows list results.
//! 4. Show details — the show command displays starting point details.
//! 5. Show not found — the show command handles missing starting points.

#![allow(clippy::disallowed_methods)] // tests print diagnostics

use ah_cli::starting_points::{
    ListArgs, ShowArgs, format_json, format_show_json, format_show_text, format_text,
};
use ah_local_db::{
    CreateStartingPointArtifactParams, CreateStartingPointParams, Database, StartingPointStore,
    TenantContext,
};

// ---------------------------------------------------------------------------
// Helper: build fixture params with sensible defaults
// ---------------------------------------------------------------------------

fn fixture_params(id: &str, kind: &str, repo_url: &str, commit: &str) -> CreateStartingPointParams {
    CreateStartingPointParams {
        id: Some(id.to_string()),
        kind: kind.to_string(),
        repo_url: repo_url.to_string(),
        base_commit: commit.to_string(),
        working_copy_patch: None,
        storage_json: serde_json::json!({
            "FsSnapshot": {
                "snapshot_id": format!("snap-{id}"),
                "provider_kind": "Btrfs",
                "snapshot_meta": {}
            }
        })
        .to_string(),
        disk_usage_bytes: 4096,
        creation_duration_ms: 500,
        artifact: None,
    }
}

// ---------------------------------------------------------------------------
// Test 1: Empty cache
// ---------------------------------------------------------------------------

/// Verify that `starting-points list` succeeds when no starting points exist.
///
/// The text output should contain the "No starting points found." message and
/// the JSON output should have an empty array with count zero.
#[tokio::test]
async fn test_cli_starting_points_list_empty() {
    let db = Database::open_in_memory().await.unwrap();

    // --- text output ---
    let args = ListArgs {
        workspace: None,
        rest: Default::default(),
        repo: None,
        json: false,
    };
    // run_with_db prints to stdout; verifying it does not panic or error is
    // the minimum bar. We also validate the formatter directly.
    args.run_with_db(&db).await.unwrap();

    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let records = store.list_all().await.unwrap();

    assert!(
        records.is_empty(),
        "expected no records in a fresh database"
    );

    let text = format_text(&records);
    assert!(
        text.contains("No starting points found."),
        "text output should indicate an empty cache"
    );

    // --- json output ---
    let json_str = format_json(&records).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
    assert_eq!(parsed["count"], 0);
    assert!(parsed["starting_points"].as_array().unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// Test 2: JSON output
// ---------------------------------------------------------------------------

/// Verify that JSON output is valid and contains the expected fields.
#[tokio::test]
async fn test_cli_starting_points_list_json() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    // Insert two starting points to exercise the JSON serializer with
    // multiple records.
    store
        .insert(&fixture_params(
            "sp-json-1",
            "clean-clone",
            "https://github.com/test/repo.git",
            "abc123def456",
        ))
        .await
        .unwrap();
    store
        .insert(&fixture_params(
            "sp-json-2",
            "dirty",
            "https://github.com/test/repo.git",
            "789012fedcba",
        ))
        .await
        .unwrap();

    // Verify the command runs without error.
    let args = ListArgs {
        workspace: None,
        rest: Default::default(),
        repo: None,
        json: true,
    };
    args.run_with_db(&db).await.unwrap();

    // Now validate structure via the formatting function.
    let records = store.list_all().await.unwrap();
    assert_eq!(records.len(), 2);

    let json_str = format_json(&records).unwrap();
    let parsed: serde_json::Value =
        serde_json::from_str(&json_str).expect("format_json output must be valid JSON");

    // Top-level keys
    assert_eq!(parsed["count"], 2);
    let items = parsed["starting_points"].as_array().expect("starting_points must be an array");
    assert_eq!(items.len(), 2);

    // Each item must contain the required fields per the spec:
    // id, kind, repo_url, base_commit, disk_usage_bytes, creation_duration_ms,
    // created_at, age.
    let required_fields = [
        "id",
        "kind",
        "repo_url",
        "base_commit",
        "disk_usage_bytes",
        "creation_duration_ms",
        "created_at",
        "age",
    ];

    for (idx, item) in items.iter().enumerate() {
        for field in &required_fields {
            assert!(
                !item[field].is_null(),
                "item[{idx}] is missing required field '{field}'"
            );
        }
    }

    // Spot-check concrete values. Ordering between records with near-identical
    // timestamps is not deterministic, so we look up by ID rather than by
    // positional index.
    let ids: Vec<&str> = items.iter().map(|i| i["id"].as_str().unwrap()).collect();
    assert!(ids.contains(&"sp-json-1"), "sp-json-1 should be present");
    assert!(ids.contains(&"sp-json-2"), "sp-json-2 should be present");

    let sp2 = items
        .iter()
        .find(|i| i["id"] == "sp-json-2")
        .expect("sp-json-2 must be in the output");
    assert_eq!(sp2["kind"], "dirty");
    assert_eq!(sp2["repo_url"], "https://github.com/test/repo.git");
    assert_eq!(sp2["base_commit"], "789012fedcba");
    assert_eq!(sp2["disk_usage_bytes"], 4096);
    assert_eq!(sp2["creation_duration_ms"], 500);
}

/// Verify that CLI JSON output includes persisted artifact metadata.
#[tokio::test]
async fn test_cli_starting_points_list_json_includes_artifact() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    store
        .insert(&CreateStartingPointParams {
            id: Some("sp-artifact-json".to_string()),
            kind: "clean-build".to_string(),
            repo_url: "https://github.com/test/repo.git".to_string(),
            base_commit: "cafebabe".to_string(),
            working_copy_patch: None,
            storage_json: r#"{"type":"fs-snapshot","snapshot_id":"snap-artifact-json","provider_kind":"git","snapshot_meta":{}}"#.to_string(),
            disk_usage_bytes: 321,
            creation_duration_ms: 654,
            artifact: Some(CreateStartingPointArtifactParams {
                artifact_json: serde_json::json!({
                    "id": "sp-artifact-sha256-local-vm",
                    "kind": "local-vm-image",
                    "resolved_source_commit": "cafebabe",
                    "execution_environment": {"kind": "local-vm", "name": "lima-default"},
                    "architecture": {"os": "linux", "arch": "aarch64"},
                    "provider_native_artifact_ref": {
                        "provider": "qcow2",
                        "reference": "/var/lib/ah/images/cafebabe.qcow2"
                    },
                    "size_bytes": 321,
                    "build_duration": 654,
                    "created_at": "2026-06-30T12:00:00Z",
                    "use_count": 0,
                    "retention_class": "cache"
                })
                .to_string(),
                artifact_kind: "local-vm-image".to_string(),
                artifact_identity: "sp-artifact-sha256-local-vm".to_string(),
                parent_artifact_identity: None,
                recipe_cache_key: None,
                resolved_source_commit: "cafebabe".to_string(),
                source_ref: Some("refs/heads/main".to_string()),
                execution_environment_json: r#"{"kind":"local-vm","name":"lima-default"}"#.to_string(),
                architecture_json: r#"{"os":"linux","arch":"aarch64"}"#.to_string(),
                provider_artifact_ref_json:
                    r#"{"provider":"qcow2","reference":"/var/lib/ah/images/cafebabe.qcow2"}"#
                        .to_string(),
                artifact_size_bytes: 321,
                artifact_build_duration_ms: 654,
                artifact_created_at: "2026-06-30T12:00:00+00:00".to_string(),
                artifact_last_used_at: None,
                artifact_use_count: 0,
                retention_class: "cache".to_string(),
            }),
        })
        .await
        .unwrap();

    let records = store.list_all().await.unwrap();
    let json_str = format_json(&records).unwrap();
    let parsed: serde_json::Value =
        serde_json::from_str(&json_str).expect("format_json output must be valid JSON");
    let artifact = &parsed["starting_points"][0]["artifact"];

    assert_eq!(artifact["kind"], "local-vm-image");
    assert_eq!(artifact["id"], "sp-artifact-sha256-local-vm");
    assert_eq!(artifact["resolved_source_commit"], "cafebabe");
    assert_eq!(artifact["execution_environment"]["kind"], "local-vm");
    assert_eq!(artifact["architecture"]["arch"], "aarch64");
    assert_eq!(
        artifact["provider_native_artifact_ref"]["reference"],
        "/var/lib/ah/images/cafebabe.qcow2"
    );
    assert_eq!(artifact["size_bytes"], 321);
    assert_eq!(artifact["retention_class"], "cache");

    store
        .record_usage("sp-artifact-json")
        .await
        .expect("record usage should update artifact lifecycle columns");
    let records = store.list_all().await.unwrap();
    let json_str = format_json(&records).unwrap();
    let parsed: serde_json::Value =
        serde_json::from_str(&json_str).expect("format_json output must be valid JSON");
    let artifact = &parsed["starting_points"][0]["artifact"];

    assert_eq!(
        artifact["use_count"], 1,
        "CLI JSON should reflect normalized artifact usage counters"
    );
    assert!(
        artifact["last_used_at"].as_str().is_some(),
        "CLI JSON should include normalized artifact last-used timestamp"
    );
}

// ---------------------------------------------------------------------------
// Test 3: --repo filter
// ---------------------------------------------------------------------------

/// Verify that `--repo` correctly filters results to a single repository.
#[tokio::test]
async fn test_cli_starting_points_list_filter_repo() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    let repo_a = "https://github.com/org/repo-a.git";
    let repo_b = "https://github.com/org/repo-b.git";

    store
        .insert(&fixture_params("sp-a1", "clean-clone", repo_a, "aaa111"))
        .await
        .unwrap();
    store.insert(&fixture_params("sp-a2", "dirty", repo_a, "aaa222")).await.unwrap();
    store
        .insert(&fixture_params("sp-b1", "clean-build", repo_b, "bbb111"))
        .await
        .unwrap();

    // ---- Filter by repo-a — should return 2 ----
    let args_a = ListArgs {
        workspace: None,
        rest: Default::default(),
        repo: Some(repo_a.to_string()),
        json: false,
    };
    args_a.run_with_db(&db).await.unwrap();

    let results_a = store.list_by_repo(repo_a).await.unwrap();
    assert_eq!(
        results_a.len(),
        2,
        "repo-a should have exactly 2 starting points"
    );
    // Both must belong to repo_a.
    for r in &results_a {
        assert_eq!(r.repo_url, repo_a);
    }

    // ---- Filter by repo-b — should return 1 ----
    let args_b = ListArgs {
        workspace: None,
        rest: Default::default(),
        repo: Some(repo_b.to_string()),
        json: true,
    };
    args_b.run_with_db(&db).await.unwrap();

    let results_b = store.list_by_repo(repo_b).await.unwrap();
    assert_eq!(
        results_b.len(),
        1,
        "repo-b should have exactly 1 starting point"
    );
    assert_eq!(results_b[0].id, "sp-b1");

    // ---- No filter — should return all 3 ----
    let args_all = ListArgs {
        workspace: None,
        rest: Default::default(),
        repo: None,
        json: false,
    };
    args_all.run_with_db(&db).await.unwrap();

    let all = store.list_all().await.unwrap();
    assert_eq!(
        all.len(),
        3,
        "unfiltered list should return all 3 starting points"
    );

    // Verify text formatting includes the correct count.
    let text = format_text(&all);
    assert!(
        text.contains("3 starting point(s)"),
        "text output should show the total count"
    );

    // ---- Filter by a non-existent repo — should return 0 ----
    let results_none = store.list_by_repo("https://github.com/org/nonexistent.git").await.unwrap();
    assert!(
        results_none.is_empty(),
        "non-existent repo should return no results"
    );
}

// ---------------------------------------------------------------------------
// Test 4: Show starting point details
// ---------------------------------------------------------------------------

/// Verify that `starting-points show` displays all metadata fields for a
/// starting point in both text and JSON formats.
#[tokio::test]
async fn test_cli_starting_points_show() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    store
        .insert(&CreateStartingPointParams {
            id: Some("sp-show-test".to_string()),
            kind: "clean-build".to_string(),
            repo_url: "https://github.com/test/repo.git".to_string(),
            base_commit: "deadbeef12345678".to_string(),
            working_copy_patch: Some(b"some patch data".to_vec()),
            storage_json: r#"{"type":"fs-snapshot","snapshot_id":"snap-42","provider_kind":"Zfs","snapshot_meta":{"pool":"tank"}}"#.to_string(),
            disk_usage_bytes: 8192,
            creation_duration_ms: 1500,
            artifact: None,
        })
        .await
        .unwrap();

    // --- Verify text output via format function ---
    let record = store.get("sp-show-test").await.unwrap().unwrap();
    let text = format_show_text(&record);
    assert!(text.contains("sp-show-test"), "text should contain the ID");
    assert!(text.contains("clean-build"), "text should contain the kind");
    assert!(
        text.contains("deadbeef12345678"),
        "text should contain the base commit"
    );
    assert!(
        text.contains("https://github.com/test/repo.git"),
        "text should contain the repo URL"
    );
    assert!(text.contains("8192"), "text should contain raw byte count");
    assert!(
        text.contains("1500 ms"),
        "text should contain creation duration"
    );
    assert!(
        text.contains("Working Copy Patch: yes"),
        "text should indicate a patch is present"
    );
    assert!(
        text.contains("snap-42"),
        "text should contain storage details"
    );

    // --- Verify JSON output via format function ---
    let json = format_show_json(&record);
    assert_eq!(json["id"], "sp-show-test");
    assert_eq!(json["kind"], "clean-build");
    assert_eq!(json["repo_url"], "https://github.com/test/repo.git");
    assert_eq!(json["base_commit"], "deadbeef12345678");
    assert_eq!(json["disk_usage_bytes"], 8192);
    assert_eq!(json["creation_duration_ms"], 1500);
    assert_eq!(json["has_patch"], true);
    assert!(
        json["storage"].is_object(),
        "storage should be parsed JSON object"
    );
    assert_eq!(json["storage"]["snapshot_id"], "snap-42");
    assert_eq!(json["status"], "active");
    assert!(
        json["disk_usage_human"].as_str().is_some(),
        "disk_usage_human should be a string"
    );
    assert!(
        json["age"].as_str().is_some(),
        "age should be a human-readable string"
    );

    // --- Verify run_with_db succeeds for both text and JSON modes ---
    let show_text = ShowArgs {
        workspace: None,
        rest: Default::default(),
        id: "sp-show-test".to_string(),
        json: false,
    };
    show_text.run_with_db(&db).await.unwrap();

    let show_json = ShowArgs {
        workspace: None,
        rest: Default::default(),
        id: "sp-show-test".to_string(),
        json: true,
    };
    show_json.run_with_db(&db).await.unwrap();
}

// ---------------------------------------------------------------------------
// Test 5: Show handles missing starting point gracefully
// ---------------------------------------------------------------------------

/// Verify that `starting-points show` returns a clear error when the requested
/// starting point does not exist.
#[tokio::test]
async fn test_cli_starting_points_show_not_found() {
    let db = Database::open_in_memory().await.unwrap();

    let args = ShowArgs {
        workspace: None,
        rest: Default::default(),
        id: "nonexistent-id".to_string(),
        json: false,
    };
    let result = args.run_with_db(&db).await;
    assert!(result.is_err(), "show should fail for a missing ID");

    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("not found"),
        "error should mention 'not found': {}",
        err_msg
    );
}

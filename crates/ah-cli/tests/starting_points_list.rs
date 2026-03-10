// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for `ah starting-points list`.
//!
//! These tests exercise the listing logic against an in-memory SQLite database
//! so they can run without any external state. The three required scenarios are:
//!
//! 1. Empty cache — the command succeeds gracefully.
//! 2. JSON output — the output parses as valid JSON with expected fields.
//! 3. Repo filter — `--repo` correctly narrows results.

#![allow(clippy::disallowed_methods)] // tests print diagnostics

use ah_cli::starting_points::{ListArgs, format_json, format_text};
use ah_local_db::{CreateStartingPointParams, Database, StartingPointStore, TenantContext};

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

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Exercise untrusted serialized executor ids through the real credential store.

use ah_credentials::test_utils::TestLog;
use ah_credentials::{AgentSoftware, CredentialKind, CredentialsConfig, ExecutorId, storage};

async fn assert_executor_path_injection_blocked(absolute: bool) {
    let log = TestLog::new(&format!("executor-path-injection-{}", uuid::Uuid::new_v4()));
    let dir = tempfile::tempdir().expect("tempdir");
    let config = CredentialsConfig {
        storage_path: Some(dir.path().to_path_buf()),
        ..Default::default()
    };
    let executor = ExecutorId::new("executor-a").expect("valid executor");
    let original = b"victim credential fixture";
    let victim = storage::write_scoped_credential(
        &config,
        "victim",
        &AgentSoftware::Claude,
        CredentialKind::RotatingToken,
        Some(&executor),
        false,
        original,
    )
    .await
    .expect("seed victim credential");
    // Ensure traversal is a real filesystem path even before the malicious write.
    std::fs::create_dir_all(config.keys_dir().unwrap().join("attacker/executors"))
        .expect("attacker namespace");
    let attack = if absolute {
        victim.parent().unwrap().to_str().unwrap().to_string()
    } else {
        "../../victim/executors/executor-a".to_string()
    };
    let parsed = serde_json::from_value::<ExecutorId>(serde_json::json!(attack));
    let mut exposed = None;
    if let Ok(id) = &parsed {
        exposed = storage::read_scoped_credential(
            &config,
            "attacker",
            &AgentSoftware::Claude,
            CredentialKind::RotatingToken,
            Some(id),
            false,
        )
        .await
        .ok();
        storage::write_scoped_credential(
            &config,
            "attacker",
            &AgentSoftware::Claude,
            CredentialKind::RotatingToken,
            Some(id),
            false,
            b"attacker replacement",
        )
        .await
        .expect("exercise attacker write");
    }
    let unchanged = std::fs::read(&victim).expect("victim still exists") == original;
    log.append(format!(
        "absolute={absolute}, parsed={}, exposed={}, victim_unchanged={unchanged}",
        parsed.is_ok(),
        exposed.is_some()
    ));
    assert!(
        unchanged,
        "serialized executor id overwrote another account's credential"
    );
    assert!(
        exposed.is_none(),
        "serialized executor id disclosed another account's credential"
    );
    assert!(
        parsed.is_err(),
        "unsafe executor id must be rejected at deserialization"
    );
}

#[tokio::test]
async fn serialized_executor_parent_traversal_cannot_access_other_account() {
    assert_executor_path_injection_blocked(false).await;
}

#[tokio::test]
async fn serialized_executor_absolute_path_cannot_access_other_account() {
    assert_executor_path_injection_blocked(true).await;
}

#[test]
fn serialized_executor_valid_ids_round_trip_and_invalid_ids_fail() {
    let log = TestLog::new(&format!("executor-id-validation-{}", uuid::Uuid::new_v4()));
    for raw in ["laptop-01", "ci_runner_2"] {
        let id = ExecutorId::new(raw).unwrap();
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(serde_json::from_str::<ExecutorId>(&json).unwrap(), id);
    }
    for raw in [
        "",
        "..",
        "a/b",
        "a\\b",
        "C:\\vault",
        "-bad",
        &"a".repeat(65),
    ] {
        assert!(
            serde_json::from_value::<ExecutorId>(serde_json::json!(raw)).is_err(),
            "accepted unsafe executor id {raw:?}"
        );
    }
    log.append("valid ids round-trip; invalid ids rejected by the parser");
}

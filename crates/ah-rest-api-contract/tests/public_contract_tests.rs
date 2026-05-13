// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::path::PathBuf;

use ah_rest_api_contract::{CreateTaskRequest, WorkspaceConfig};
use serde_json::{Value, json};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

#[test]
fn test_workspace_config_public_contract_omits_execution_host_id() {
    let workspace = WorkspaceConfig {
        snapshot_preference: vec!["zfs".to_string(), "btrfs".to_string()],
    };
    let workspace_json = serde_json::to_value(&workspace).expect("serialize workspace config");
    assert_eq!(
        workspace_json,
        json!({ "snapshotPreference": ["zfs", "btrfs"] })
    );
    assert_no_legacy_host_pin_field(&workspace_json);

    let request_json = json!({
        "prompt": "legacy workspace host pin must be ignored",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "workspace": { "executionHostId": "linux-01" },
        "agents": [{
            "agent": { "software": "Claude", "version": "latest" },
            "model": "sonnet",
            "count": 1,
            "settings": {}
        }],
        "output": { "format": "text", "flavor": "native", "nonInteractive": false }
    });
    let request: CreateTaskRequest =
        serde_json::from_value(request_json).expect("deserialize legacy request");
    assert_eq!(
        request.workspace.as_ref().expect("workspace config").snapshot_preference,
        Vec::<String>::new()
    );

    let serialized_request = serde_json::to_value(&request).expect("serialize request");
    assert_no_legacy_host_pin_field(&serialized_request);

    let openapi = serde_json::to_value(ah_rest_api_contract::openapi_schema())
        .expect("serialize OpenAPI schema");
    let workspace_schema = openapi
        .pointer("/components/schemas/WorkspaceConfig")
        .expect("WorkspaceConfig schema exists");
    assert_no_legacy_host_pin_field(workspace_schema);

    let root = repo_root();
    for relative in [
        "js-libs/rest-client/src/types.ts",
        "js-libs/rest-client/dist/types.d.ts",
        "js-libs/rest-client/dist/types.js",
        "js-libs/rest-client/dist/client.d.ts",
        "public-repo/api/openapi.json",
    ] {
        let path = root.join(relative);
        let artifact = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
        assert!(
            !artifact.contains("executionHostId") && !artifact.contains("execution_host_id"),
            "{} must not expose the legacy workspace host pin field",
            path.display()
        );
    }
}

fn assert_no_legacy_host_pin_field(value: &Value) {
    let serialized = serde_json::to_string(value).expect("serialize value");
    assert!(
        !serialized.contains("executionHostId") && !serialized.contains("execution_host_id"),
        "value exposes legacy workspace host pin field: {serialized}"
    );
}

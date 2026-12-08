// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::path::PathBuf;

use ah_rest_api_contract::{CreateTaskRequest, WorkspaceConfig, WorkspaceInfo};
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
fn test_generated_openapi_output_validates_current_contract_types() {
    let generated = serde_json::to_value(ah_rest_api_contract::openapi_schema())
        .expect("serialize generated OpenAPI schema");
    let openapi_version = generated
        .get("openapi")
        .and_then(Value::as_str)
        .expect("generated OpenAPI output must include an openapi version");
    assert!(
        openapi_version.starts_with("3."),
        "generated OpenAPI output must be OpenAPI 3.x, got {openapi_version}"
    );

    let schemas = generated
        .pointer("/components/schemas")
        .and_then(Value::as_object)
        .expect("generated OpenAPI output must contain components.schemas");
    let required_contract_schemas = [
        "CreateTaskRequest",
        "CreateTaskResponse",
        "TaskSessionsResponse",
        "TaskSessionInfo",
        "StartingPointSelection",
        "StartingPointSelectionKind",
        "SessionPromptRequest",
        "SessionPromptResponse",
        "SessionDeliveryReconciliationOutcome",
        "SessionDeliveryReconciliationRequest",
        "SessionDeliveryReconciliationResponse",
        "ConversationExportResponse",
        "TaskDiffResponse",
        "SessionDiffResponse",
        "SandboxRetargetRequest",
        "SandboxRetargetResponse",
        "EditorChangeManifestEntry",
        "EditorChangeKind",
        "EditorStashResponse",
        "ListSessionFilesResponse",
        "SessionFileDiffResponse",
        "SessionTimelineResponse",
        "SessionBranchFromMomentResponse",
        "CreateFeedbackRequest",
        "FeedbackResponse",
        "FeedbackListResponse",
        "RespondToFeedbackRequest",
        "RespondToFeedbackResponse",
        "Suggestion",
        "ResolveSuggestionResponse",
        "ListContextFilesResponse",
        "AppendContextFileRequest",
        "UserPreferences",
        "UserVoicePreferences",
        "VoiceAudioModePreference",
        "VoiceScreenContextModePreference",
        "UpdatePreferencesRequest",
        "ResearchThreadsResponse",
        "FeatureCatalogResponse",
    ];
    let missing: Vec<_> = required_contract_schemas
        .iter()
        .copied()
        .filter(|schema| !schemas.contains_key(*schema))
        .collect();
    assert!(
        missing.is_empty(),
        "generated OpenAPI output is missing current REST contract schemas: {missing:#?}"
    );
    for field in ["deliveryOperationId", "deliveryOperationState"] {
        assert!(
            schemas
                .get("Suggestion")
                .and_then(|schema| schema.pointer("/properties"))
                .and_then(Value::as_object)
                .is_some_and(|properties| properties.contains_key(field)),
            "generated Suggestion schema must expose {field}"
        );
    }
    for field in ["delivery_operation_id", "delivery_operation_state"] {
        assert!(
            schemas
                .get("RespondToFeedbackResponse")
                .and_then(|schema| schema.pointer("/properties"))
                .and_then(Value::as_object)
                .is_some_and(|properties| properties.contains_key(field)),
            "generated feedback response schema must expose {field}"
        );
    }

    let published_path = repo_root().join("public-repo/api/openapi.json");
    let published: Value = serde_json::from_str(
        &std::fs::read_to_string(&published_path)
            .unwrap_or_else(|err| panic!("read {}: {err}", published_path.display())),
    )
    .unwrap_or_else(|err| panic!("parse {}: {err}", published_path.display()));
    assert_eq!(
        published,
        generated,
        "{} must match ah_rest_api_contract::openapi_schema()",
        published_path.display()
    );
}

/// The routes a client drives a session with, as the published contract
/// declares them (`specs/REST-Service/API.md` § Health and Version, the
/// proposed amendment of 2026-11-30).
const SESSION_DRIVING_ROUTES: &[(&str, &str)] = &[
    ("/api/v1/tasks", "post"),
    ("/api/v1/sessions", "get"),
    ("/api/v1/sessions/{id}", "get"),
    ("/api/v1/sessions/{id}/events", "get"),
    ("/api/v1/sessions/{id}/events/history", "get"),
    ("/api/v1/sessions/{id}/prompt", "post"),
    ("/api/v1/sessions/{id}/feedback/{request}/respond", "post"),
    ("/api/v1/sessions/{id}/stop", "post"),
    ("/api/v1/session-lifecycle/events", "get"),
    ("/api/v1/inbox", "get"),
];

/// Every `"$ref"` string anywhere in `value`.
fn refs(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                if key == "$ref" {
                    if let Some(target) = child.as_str() {
                        out.push(target.to_string());
                    }
                } else {
                    refs(child, out);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|item| refs(item, out)),
        _ => {}
    }
}

/// A client's session-driving gap analysis (Note 727, gap (c)): the
/// published contract had 934 schemas and `"paths": {}`, so a client
/// generated from it found no route. The contract now declares the routes a
/// client drives a session with, each with a success response, and every
/// `$ref` in it names a schema it defines. The published file is the
/// generated one (`test_generated_openapi_output_validates_current_contract_types`).
///
/// Vacuity guard: the document has at least the driving routes' count of
/// paths, and at least one `$ref` is checked.
///
/// @tag ah-rest-api-contract openapi
/// @spec specs/REST-Service/API.md#health-and-version
#[test]
fn test_published_contract_declares_the_session_driving_routes() {
    let generated = serde_json::to_value(ah_rest_api_contract::openapi_schema())
        .expect("serialize generated OpenAPI schema");
    let paths = generated.pointer("/paths").and_then(Value::as_object).expect("paths");
    assert!(
        paths.len() >= SESSION_DRIVING_ROUTES.len(),
        "the contract declares {} paths",
        paths.len()
    );
    let missing: Vec<String> = SESSION_DRIVING_ROUTES
        .iter()
        .filter(|(path, method)| {
            paths
                .get(*path)
                .and_then(|item| item.get(*method))
                .and_then(|operation| operation.pointer("/responses"))
                .and_then(Value::as_object)
                .is_none_or(|responses| !responses.keys().any(|code| code.starts_with('2')))
        })
        .map(|(path, method)| format!("{} {path}", method.to_uppercase()))
        .collect();
    assert!(
        missing.is_empty(),
        "the contract does not declare these routes with a success response: {missing:#?}"
    );

    let schemas = generated
        .pointer("/components/schemas")
        .and_then(Value::as_object)
        .expect("components.schemas");
    let mut all = Vec::new();
    refs(&generated, &mut all);
    assert!(
        !all.is_empty(),
        "vacuity guard: the document has references"
    );
    let dangling: Vec<&String> = all
        .iter()
        .filter(|target| {
            target
                .strip_prefix("#/components/schemas/")
                .is_none_or(|name| !schemas.contains_key(name))
        })
        .collect();
    assert!(
        dangling.is_empty(),
        "these references name no schema of the document: {dangling:#?}"
    );
}

#[test]
fn test_openapi_agent_software_schema_includes_grok() {
    let generated = serde_json::to_value(ah_rest_api_contract::openapi_schema())
        .expect("serialize generated OpenAPI schema");
    assert_agent_software_enum_contains_grok(&generated, "generated OpenAPI schema");

    let published_path = repo_root().join("public-repo/api/openapi.json");
    let published: Value = serde_json::from_str(
        &std::fs::read_to_string(&published_path)
            .unwrap_or_else(|err| panic!("read {}: {err}", published_path.display())),
    )
    .unwrap_or_else(|err| panic!("parse {}: {err}", published_path.display()));
    assert_agent_software_enum_contains_grok(&published, &published_path.display().to_string());
}

fn assert_agent_software_enum_contains_grok(openapi: &Value, source: &str) {
    let enum_values = openapi
        .pointer("/components/schemas/AgentSoftware/enum")
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("{source} must expose components.schemas.AgentSoftware.enum"));

    assert!(
        enum_values.iter().any(|value| value.as_str() == Some("Grok")),
        "{source} AgentSoftware enum must include Grok"
    );
}

/// EX13 — `ExtensionsRequest.with` carries the structured `{name, version?,
/// options?}` selector (per-task option overrides) AND the bare-name string
/// shorthand round-trips both directions, and the generated OpenAPI golden
/// validates the extended contract types (`ExtensionsWithEntry` is a published
/// schema and matches `public-repo/api/openapi.json`).
#[test]
fn verify_extensions_request_carries_structured_with() {
    use ah_rest_api_contract::{ExtensionsRequest, ExtensionsWithEntry};

    // 1. A mixed `with` list: a bare-name string, a bare `name@version` string,
    //    and a fully-structured selector carrying a per-task options map.
    let json = json!({
        "with": [
            "figma-wireframing",
            "spec-review@1.2.0",
            { "name": "repo-stats", "version": "3.0.0", "options": { "window": "30d", "unit": "days" } }
        ],
        "without": ["stale-extra"]
    });
    let request: ExtensionsRequest = serde_json::from_value(json).expect("parse ExtensionsRequest");

    assert_eq!(request.with.len(), 3);
    // Bare string → name-only selector.
    assert_eq!(request.with[0].name, "figma-wireframing");
    assert_eq!(request.with[0].version, None);
    assert_eq!(request.with[0].options, None);
    // Bare `name@version` string → name + version.
    assert_eq!(request.with[1].name, "spec-review");
    assert_eq!(request.with[1].version.as_deref(), Some("1.2.0"));
    // Structured selector → name + version + per-task options.
    assert_eq!(request.with[2].name, "repo-stats");
    assert_eq!(request.with[2].version.as_deref(), Some("3.0.0"));
    let opts = request.with[2].options.as_ref().expect("options present");
    assert_eq!(opts.get("window").map(String::as_str), Some("30d"));
    assert_eq!(opts.get("unit").map(String::as_str), Some("days"));
    assert_eq!(request.without, vec!["stale-extra".to_string()]);

    // 2. Round-trip: bare selectors keep their compact string form; the
    //    structured selector keeps its object form (with its options map).
    let reserialized = serde_json::to_value(&request).expect("serialize ExtensionsRequest");
    assert_eq!(reserialized["with"][0], json!("figma-wireframing"));
    assert_eq!(reserialized["with"][1], json!("spec-review@1.2.0"));
    assert_eq!(reserialized["with"][2]["name"], json!("repo-stats"));
    assert_eq!(reserialized["with"][2]["version"], json!("3.0.0"));
    assert_eq!(reserialized["with"][2]["options"]["window"], json!("30d"));

    // 3. A full deserialize→serialize→deserialize round-trip is identity.
    let round: ExtensionsRequest = serde_json::from_value(reserialized).expect("re-parse");
    assert_eq!(round, request);

    // 4. The `ExtensionsWithEntry::name` constructor + `reference()` denote the same
    //    `name[@version]` identity the resolver's `--with` list consumes.
    assert_eq!(ExtensionsWithEntry::from("a@1").reference(), "a@1");
    assert_eq!(ExtensionsWithEntry::name("a").reference(), "a");

    // 5. The generated OpenAPI schema publishes `ExtensionsWithEntry` and matches the
    //    committed golden (the extended contract types validate).
    let generated = serde_json::to_value(ah_rest_api_contract::openapi_schema())
        .expect("serialize generated OpenAPI schema");
    let schemas = generated
        .pointer("/components/schemas")
        .and_then(Value::as_object)
        .expect("generated OpenAPI output must contain components.schemas");
    assert!(
        schemas.contains_key("ExtensionsWithEntry"),
        "generated OpenAPI output must publish the ExtensionsWithEntry schema"
    );

    let published_path = repo_root().join("public-repo/api/openapi.json");
    let published: Value = serde_json::from_str(
        &std::fs::read_to_string(&published_path)
            .unwrap_or_else(|err| panic!("read {}: {err}", published_path.display())),
    )
    .unwrap_or_else(|err| panic!("parse {}: {err}", published_path.display()));
    assert_eq!(
        published,
        generated,
        "{} must match ah_rest_api_contract::openapi_schema() after the EX13 contract extension \
         (regenerate the golden)",
        published_path.display()
    );
}

#[test]
fn test_codetracer_worktree_file_contract_openapi_fields() {
    let openapi = serde_json::to_value(ah_rest_api_contract::openapi_schema())
        .expect("serialize OpenAPI schema");
    let schemas = openapi
        .pointer("/components/schemas")
        .and_then(Value::as_object)
        .expect("generated OpenAPI output must contain components.schemas");

    for schema in [
        "CreateTaskRequest",
        "SessionInfoResponse",
        "MilestoneProgressResponse",
        "SessionDiffResponse",
        "SnapshotDiffFileStat",
        "ListSessionFilesQuery",
        "SessionFileQuery",
        "SessionFileDiffQuery",
        "SessionFileMetadata",
        "ListSessionFilesResponse",
        "SessionFileDiffResponse",
    ] {
        assert!(
            schemas.contains_key(schema),
            "CodeTracer-required REST schema {schema} should be generated"
        );
    }

    let create_task = &schemas["CreateTaskRequest"];
    assert!(
        serde_json::to_string(create_task)
            .expect("serialize CreateTaskRequest schema")
            .contains("working_copy_mode"),
        "CreateTaskRequest schema must expose working_copy_mode for git_worktree sessions"
    );

    let file_metadata = serde_json::to_string(&schemas["SessionFileMetadata"])
        .expect("serialize SessionFileMetadata schema");
    for field in [
        "path",
        "oldPath",
        "status",
        "linesAdded",
        "linesRemoved",
        "binary",
        "sizeBytes",
        "contentType",
        "sessionId",
        "baseSnapshot",
        "snapshot",
    ] {
        assert!(
            file_metadata.contains(field),
            "SessionFileMetadata schema should expose CodeTracer field {field}"
        );
    }

    assert!(
        !file_metadata.contains("agentHarborFsOnly") && !file_metadata.contains("snapshotDaemon"),
        "CodeTracer changed-file schema must not rely on AgentHarborFS-only fields"
    );

    for schema_name in ["Session", "TaskSessionInfo"] {
        let schema = serde_json::to_string(&schemas[schema_name])
            .unwrap_or_else(|err| panic!("serialize {schema_name} schema: {err}"));
        assert!(
            schema.contains("startingPointSelection"),
            "{schema_name} schema should expose first-class starting-point selection metadata"
        );
    }
}

#[test]
fn test_workspace_config_public_contract_omits_execution_host_id() {
    let workspace = WorkspaceConfig {
        id: None,
        snapshot_preference: vec!["zfs".to_string(), "btrfs".to_string()],
    };
    let workspace_json = serde_json::to_value(&workspace).expect("serialize workspace config");
    assert_eq!(
        workspace_json,
        json!({ "snapshotPreference": ["zfs", "btrfs"] })
    );
    assert_no_legacy_host_pin_field(&workspace_json);

    let workspace_info: WorkspaceInfo = serde_json::from_value(json!({
        "snapshotProvider": "cow-overlay",
        "snapshotPreference": ["zfs", "btrfs"],
        "mountPath": "/workspace"
    }))
    .expect("deserialize workspace info with snapshot preferences");
    assert_eq!(workspace_info.snapshot_preference, ["zfs", "btrfs"]);

    let legacy_workspace_info: WorkspaceInfo = serde_json::from_value(json!({
        "snapshotProvider": "in_place",
        "mountPath": "/workspace"
    }))
    .expect("deserialize workspace info without snapshot preferences");
    assert!(legacy_workspace_info.snapshot_preference.is_empty());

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
    // The checked-in sources and the published OpenAPI document must exist.
    // `js-libs/rest-client/dist/` is the client's gitignored build output
    // (`yarn workspace @agent-harbor/rest-client run build`, run by `just
    // webui-build-libs`), so a clean checkout has none: it is checked when it
    // was built, and its absence is recorded as a skip rather than failing a
    // checkout that never built it.
    for (relative, built) in [
        ("js-libs/rest-client/src/types.ts", false),
        ("js-libs/rest-client/dist/types.d.ts", true),
        ("js-libs/rest-client/dist/types.js", true),
        ("js-libs/rest-client/dist/client.d.ts", true),
        ("public-repo/api/openapi.json", false),
    ] {
        let path = root.join(relative);
        if built && !path.exists() {
            ci_skip_tracker::record_skipped_test(
                &format!(
                    "test_workspace_config_public_contract_omits_execution_host_id::{relative}"
                ),
                "the REST client's build output is absent (gitignored); build it with \
                 `just webui-build-libs` to check it",
            );
            continue;
        }
        let artifact = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
        assert!(
            !artifact.contains("executionHostId") && !artifact.contains("execution_host_id"),
            "{} must not expose the legacy workspace host pin field",
            path.display()
        );
    }
}

/// `WorkspaceInfo::branch_id` is the optional `branchId` key: an
/// AgentHarborFS workspace record carries it beside `transport` and it
/// round-trips; every other workspace, and a record written before the key
/// existed, has none, and it is never serialized as `null` or an empty
/// string. Both the generated and the published OpenAPI schemas declare it,
/// with a description, and leave it out of `required`.
#[test]
fn test_workspace_info_branch_id_is_optional_and_published() {
    let agentharborfs: WorkspaceInfo = serde_json::from_value(json!({
        "snapshotProvider": "agentharborfs",
        "mountPath": "/home/op/repo",
        "transport": "fuse",
        "branchId": "br-fuse-1"
    }))
    .expect("deserialize an AgentHarborFS workspace record with a branch id");
    assert_eq!(agentharborfs.branch_id.as_deref(), Some("br-fuse-1"));
    let serialized = serde_json::to_value(&agentharborfs).expect("serialize workspace info");
    assert_eq!(serialized["branchId"], json!("br-fuse-1"));
    assert_eq!(serialized["transport"], json!("fuse"));

    for (record, what) in [
        (
            json!({ "snapshotProvider": "zfs", "mountPath": "/home/op/repo" }),
            "a ZFS workspace",
        ),
        (
            json!({
                "snapshotProvider": "agentharborfs",
                "mountPath": "/home/op/repo",
                "transport": "fuse"
            }),
            "an AgentHarborFS record that predates the key",
        ),
    ] {
        let info: WorkspaceInfo =
            serde_json::from_value(record).expect("deserialize workspace info");
        assert_eq!(info.branch_id, None, "{what} has no branch id");
        let serialized = serde_json::to_value(&info).expect("serialize workspace info");
        assert!(
            serialized.get("branchId").is_none(),
            "{what} serializes without `branchId`: {serialized}"
        );
    }

    let published_path = repo_root().join("public-repo/api/openapi.json");
    let published: Value = serde_json::from_str(
        &std::fs::read_to_string(&published_path)
            .unwrap_or_else(|err| panic!("read {}: {err}", published_path.display())),
    )
    .expect("parse the published OpenAPI document");
    let generated = serde_json::to_value(ah_rest_api_contract::openapi_schema())
        .expect("serialize OpenAPI schema");
    for (openapi, source) in [(&generated, "generated"), (&published, "published")] {
        let schema = openapi
            .pointer("/components/schemas/WorkspaceInfo")
            .unwrap_or_else(|| panic!("{source} OpenAPI has a WorkspaceInfo schema"));
        let description = schema
            .pointer("/properties/branchId/description")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(
            !description.trim().is_empty(),
            "{source} WorkspaceInfo.branchId is declared with a description: {schema}"
        );
        let required = schema["required"].as_array().cloned().unwrap_or_default();
        assert!(
            !required.contains(&json!("branchId")),
            "{source} WorkspaceInfo.branchId is optional: {schema}"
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

/// EX5: the Extras management contract types are registered in the OpenAPI
/// components and round-trip through serde with their documented camelCase shape.
#[test]
fn test_extras_management_contract_types() {
    use ah_rest_api_contract::{
        AddExtensionRequest, ExtensionInfo, ExtensionsListResponse, ExtensionsMutationResponse,
    };

    // The new management schemas are registered so the CLI/GUI clients can be
    // generated against them.
    let generated = serde_json::to_value(ah_rest_api_contract::openapi_schema())
        .expect("serialize generated OpenAPI schema");
    let schemas = generated
        .pointer("/components/schemas")
        .and_then(Value::as_object)
        .expect("components.schemas present");
    for schema in [
        "ExtensionInfo",
        "ExtensionMcpServerInfo",
        "ExtensionCredentialInfo",
        "ExtensionsListResponse",
        "AddExtensionRequest",
        "ExtensionsMutationResponse",
    ] {
        assert!(
            schemas.contains_key(schema),
            "OpenAPI components must register the EX5 Extras schema {schema}"
        );
    }

    // `AddExtensionRequest` round-trips with camelCase fields and omits absent
    // optionals.
    let add: AddExtensionRequest =
        serde_json::from_value(json!({"name": "figma@1.0.0", "scope": "repo"}))
            .expect("deserialize AddExtensionRequest");
    assert_eq!(add.name, "figma@1.0.0");
    assert_eq!(add.scope.as_deref(), Some("repo"));
    assert!(add.from.is_none());
    assert_eq!(
        serde_json::to_value(&add).unwrap(),
        json!({"name": "figma@1.0.0", "scope": "repo"}),
        "absent `from` is skipped"
    );

    // `ExtensionsMutationResponse.floorWarning` is camelCase and skipped when absent.
    let mutation = ExtensionsMutationResponse {
        scope: "user".into(),
        reference: "figma".into(),
        default: vec!["figma".into()],
        floor_warning: None,
    };
    assert_eq!(
        serde_json::to_value(&mutation).unwrap(),
        json!({"scope": "user", "reference": "figma", "default": ["figma"]})
    );

    // `ExtensionInfo` and `ExtensionsListResponse` round-trip.
    let info = ExtensionInfo {
        name: "figma".into(),
        version: "1.0.0".into(),
        description: "figma extra".into(),
        privileged: true,
        content_address: "abc123".into(),
        skills: vec!["SKILL.md".into()],
        ..Default::default()
    };
    let info_rt: ExtensionInfo = serde_json::from_value(serde_json::to_value(&info).unwrap())
        .expect("round-trip ExtensionInfo");
    assert_eq!(info_rt, info);

    let list = ExtensionsListResponse {
        default: vec!["figma".into()],
        installed: vec!["figma".into(), "spec-review".into()],
        clamped: vec![],
        ..Default::default()
    };
    let list_rt: ExtensionsListResponse =
        serde_json::from_value(serde_json::to_value(&list).unwrap())
            .expect("round-trip ExtensionsListResponse");
    assert_eq!(list_rt, list);
}

/// Remote LLM proxy (milestone M3 of
/// `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`): the
/// `/api/v1/llm-proxy` contract is published, and no published schema can
/// carry a CA private key or a stored token digest.
#[test]
fn test_openapi_publishes_llm_proxy_contract() {
    let generated = serde_json::to_value(ah_rest_api_contract::openapi_schema())
        .expect("serialize generated OpenAPI schema");
    let schemas = generated
        .pointer("/components/schemas")
        .and_then(Value::as_object)
        .expect("generated OpenAPI output must contain components.schemas");
    for schema in [
        "IssueDeviceTokenRequest",
        "IssueServiceTokenRequest",
        "IssuedLlmProxyToken",
        "LlmProxyTokenSummary",
        "LlmProxyTokenList",
        "LlmProxyDeviceState",
        "LlmProxyIntrospectionRequest",
        "LlmProxyIntrospectionResponse",
        "LlmProxyRegistrationRequest",
        "LlmProxyRegistration",
        "LlmProxyNameConstraints",
        "LlmProxyHeldAccount",
    ] {
        let properties = schemas
            .get(schema)
            .and_then(|schema| schema.pointer("/properties"))
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("{schema} must be published with properties"));
        for forbidden in [
            "key",
            "key_pem",
            "ca_key",
            "token_sha256",
            "sha256_of_token",
        ] {
            assert!(
                !properties.contains_key(forbidden),
                "{schema} must not expose {forbidden}"
            );
        }
    }
    assert!(
        schemas["LlmProxyTokenSummary"]["properties"].get("token").is_none(),
        "a listed token never carries its value"
    );
}

/// NI-OD6 (`specs/REST-Service/API.md` § Stop / Cancel): the optional body
/// of `DELETE /api/v1/sessions/{id}`, `{ "reason": "..." }`, is a published
/// schema, in the generated contract and in `public-repo/api/openapi.json`;
/// a body without `reason` is a deletion without one.
///
/// @spec specs/Session-Activity-States.md#abandoning-a-session-is-deleting-it
#[test]
fn test_delete_session_request_is_a_published_schema() {
    use ah_rest_api_contract::DeleteSessionRequest;

    let request: DeleteSessionRequest =
        serde_json::from_value(json!({ "reason": "superseded" })).expect("parse");
    assert_eq!(request.reason.as_deref(), Some("superseded"));
    let request: DeleteSessionRequest = serde_json::from_value(json!({})).expect("parse");
    assert_eq!(request.reason, None);

    let generated = serde_json::to_value(ah_rest_api_contract::openapi_schema())
        .expect("serialize generated OpenAPI schema");
    let published_path = repo_root().join("public-repo/api/openapi.json");
    let published: Value = serde_json::from_str(
        &std::fs::read_to_string(&published_path)
            .unwrap_or_else(|err| panic!("read {}: {err}", published_path.display())),
    )
    .unwrap_or_else(|err| panic!("parse {}: {err}", published_path.display()));
    for (source, openapi) in [("generated", &generated), ("published", &published)] {
        assert!(
            openapi
                .pointer("/components/schemas/DeleteSessionRequest/properties/reason")
                .is_some(),
            "the {source} contract publishes DeleteSessionRequest.reason"
        );
    }
}

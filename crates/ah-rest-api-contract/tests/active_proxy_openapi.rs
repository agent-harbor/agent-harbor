// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Exercise the real full contract generator, where both resource types coexist.

use serde_json::json;
use std::{fs::File, io::Write, path::PathBuf};

struct SchemaLog {
    file: File,
    path: PathBuf,
}

impl SchemaLog {
    fn new() -> Self {
        let root = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"))
            .join("test-logs/extras-openapi");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join(format!("resource-schemas-{}.json", uuid::Uuid::new_v4()));
        let file = File::options().write(true).create_new(true).open(&path).unwrap();
        Self { file, path }
    }
}

impl Drop for SchemaLog {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if std::thread::panicking() {
            let _ = writeln!(
                std::io::stderr().lock(),
                "test output: {} ({} bytes)",
                self.path.display(),
                self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0)
            );
        }
    }
}

#[test]
fn test_active_proxy_openapi_preserves_runtime_resource_schema() {
    let mut log = SchemaLog::new();
    let document = serde_json::to_value(ah_rest_api_contract::openapi_schema()).unwrap();
    serde_json::to_writer_pretty(&mut log.file, &document).unwrap();
    let schemas = &document["components"]["schemas"];
    assert_eq!(
        schemas["RuntimeConfig"]["properties"]["resources"]["oneOf"][1]["$ref"],
        "#/components/schemas/ResourceLimits"
    );
    for schema in ["ActiveProxyManifest", "RulePolicy"] {
        assert_eq!(
            schemas[schema]["properties"]["limits"]["$ref"],
            "#/components/schemas/ActiveProxyResourceLimits"
        );
    }
    let budget = schemas["CapabilityScope"]["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .find(|variant| variant["properties"]["kind"]["enum"] == json!(["resource-budget"]))
        .unwrap();
    assert_eq!(
        budget["properties"]["limits"]["$ref"],
        "#/components/schemas/ActiveProxyResourceLimits"
    );
    assert_eq!(
        schemas["ResourceLimits"]["required"],
        json!(["cpu", "memoryMiB"])
    );
    assert!(schemas["ResourceLimits"]["properties"].get("deadline_ms").is_none());
    assert!(schemas["ActiveProxyResourceLimits"]["properties"].get("cpu").is_none());

    let runtime = serde_json::to_value(ah_rest_api_contract::ResourceLimits {
        cpu: 2,
        memory_mib: 128,
    })
    .unwrap();
    let active = serde_json::to_value(ah_domain_types::active_proxy::ResourceLimits {
        deadline_ms: 1000,
        memory_bytes: 16_777_216,
        max_message_bytes: 65_536,
        queue_capacity: 4,
        stderr_bytes: 4096,
        restart_budget: 1,
    })
    .unwrap();
    for (name, positive, negative) in [
        ("ResourceLimits", &runtime, &active),
        ("ActiveProxyResourceLimits", &active, &runtime),
    ] {
        // Resolve the actual generated components, not a hand-written DTO schema.
        let schema = json!({
            "$ref": format!("#/components/schemas/{name}"),
            "components": document["components"],
        });
        let validator = jsonschema::validator_for(&schema).unwrap();
        assert!(
            validator.is_valid(positive),
            "{name} rejects its real wire value"
        );
        assert!(
            !validator.is_valid(negative),
            "{name} accepts the other resource type"
        );
    }
}

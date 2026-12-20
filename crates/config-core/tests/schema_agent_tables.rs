// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The checked-in configuration schema writes the shared part of the
//! `agent-config.agents.<agent>` tables once (`schema_gate::factor_agent_forms`,
//! SAC-M12). These tests check that the factored file accepts and refuses
//! exactly the documents the schema `ah` validates with accepts and refuses,
//! and that the factoring keeps the file well under the repository's 1 MiB
//! file guard. No mocks: both schemas are the real ones, compiled by the
//! validator the loader uses.

use serde_json::{Value, json};

fn checked_in() -> Value {
    let text = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../specs/config.schema.expected.json"),
    )
    .expect("the checked-in schema");
    serde_json::from_str(&text).expect("the checked-in schema parses")
}

fn validator(schema: &Value) -> jsonschema::JSONSchema {
    jsonschema::JSONSchema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .compile(schema)
        .expect("the schema compiles")
}

/// Documents the agent tables must accept, and documents they must refuse.
fn cases() -> Vec<(Value, bool)> {
    let doc = |agents: Value| json!({ "agent-config": { "agents": agents } });
    vec![
        (doc(json!({})), true),
        (
            doc(json!({ "claude": { "language": "French", "web-search": false } })),
            true,
        ),
        (
            doc(
                json!({ "codex": { "model-verbosity": "high", "permissions": { "deny": ["shell(rm*)"] } } }),
            ),
            true,
        ),
        (
            doc(json!({ "opencode": { "native-files": { "tui": { "theme": "x" } } } })),
            true,
        ),
        (
            doc(json!({ "amp": { "native": { "amp.showCosts": false } } })),
            true,
        ),
        (doc(json!({ "claude-code": { "thinking": true } })), true),
        (doc(json!({ "mcode": { "prompt-mode": "coding" } })), true),
        // The `-cli` rule's names and aliases (Agent-Specific.md § Agent
        // names): the binary-name aliases take their CLI's keys, the bare,
        // `-gui` and `-app` spellings the GUI application's table.
        (doc(json!({ "cursor-agent": { "http1": true } })), true),
        (
            doc(json!({ "antigravity-cli": { "artifact-review": "agent-decides" } })),
            true,
        ),
        (
            doc(json!({ "agy": { "non-workspace-access": false } })),
            true,
        ),
        (doc(json!({ "cursor": { "model": "m" } })), true),
        (doc(json!({ "cursor-gui": { "model": "m" } })), true),
        (doc(json!({ "cursor-app": { "model": "m" } })), true),
        (doc(json!({ "grok-build-app": { "model": "m" } })), true),
        (doc(json!({ "grok-build": { "model": "m" } })), false),
        (doc(json!({ "antigravity-gui": { "model": "m" } })), true),
        (doc(json!({ "antigravity-app": { "model": "m" } })), true),
        (doc(json!({ "claude": null })), true),
        // A key of another agent, an unknown key, a common key of the wrong
        // type, a value outside an enum, an unknown native-files id, a
        // reserved agent.
        (
            doc(json!({ "claude": { "model-verbosity": "low" } })),
            false,
        ),
        (doc(json!({ "claude": { "no-such-key": 1 } })), false),
        (doc(json!({ "grok": { "web-search": "yes" } })), false),
        (
            doc(json!({ "codex": { "model-verbosity": "loud" } })),
            false,
        ),
        (
            doc(json!({ "codex": { "native-files": { "tui": {} } } })),
            false,
        ),
        (doc(json!({ "kimi": {} })), false),
        // The bare `cursor` and `antigravity` are the GUI applications: their
        // CLI's keys are another agent's; the launcher's looser spellings
        // are not names.
        (doc(json!({ "cursor": { "http1": true } })), false),
        (
            doc(json!({ "antigravity": { "artifact-review": "agent-decides" } })),
            false,
        ),
        (doc(json!({ "cursorcli": {} })), false),
        (doc(json!({ "Cursor": {} })), false),
    ]
}

#[test]
fn checked_in_schema_judges_agent_tables_as_the_runtime_schema_does() {
    let checked_in = validator(&checked_in());
    let runtime = validator(config_core::loader::schema_json());
    for (document, valid) in cases() {
        assert_eq!(
            runtime.is_valid(&document),
            valid,
            "the runtime schema on {document}"
        );
        assert_eq!(
            checked_in.is_valid(&document),
            valid,
            "the checked-in schema on {document}"
        );
    }
}

#[test]
fn checked_in_schema_writes_the_agent_forms_once() {
    let schema = checked_in();
    let forms = &schema["definitions"][config_core::schema_gate::AGENT_FORMS_DEFINITION];
    assert!(
        forms["properties"].get("web-search").is_some(),
        "the shared forms are a definition"
    );
    let claude =
        &schema["properties"]["agent-config"]["properties"]["agents"]["properties"]["claude"];
    assert!(claude["properties"].get("web-search").is_none(), "{claude}");
    assert!(claude["properties"].get("language").is_some(), "{claude}");
    let size = std::fs::metadata(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../specs/config.schema.expected.json"),
    )
    .expect("size")
    .len();
    assert!(size < 400 * 1024, "the checked-in schema is {size} bytes");
}

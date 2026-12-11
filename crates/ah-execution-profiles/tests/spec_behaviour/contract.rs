// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A launch's contract (`contract.rs`).

use ah_config_types::execution_profiles::ExecutionProfileBody;
use ah_execution_profiles::contract::single_agent;
use serde_json::{Value, json};

fn body(value: Value) -> ExecutionProfileBody {
    serde_json::from_value(value).expect("a profile body")
}

/// The agent a profile names, without its `@version` and in lower case: the
/// `agent` shorthand, or the only entry of `agents`. A multi-agent launch,
/// which binds per agent at launch, names none, and so does a blank name.
///
/// Kills `contract.rs` `single_agent`: deletion of the `(Some(agent), _)` arm,
/// match guard `agents.len() == 1` → `false`, and deletion of `!`.
#[test]
fn test_contract_single_agent_is_the_named_software_without_its_version() {
    assert_eq!(
        single_agent(&body(json!({ "agent": "Claude@2.1.0" }))),
        Some("claude".to_string())
    );
    let codex = json!({ "agent": { "software": "codex", "version": "latest" }, "model": "gpt-5" });
    assert_eq!(
        single_agent(&body(json!({ "agents": [codex.clone()] }))),
        Some("codex".to_string())
    );
    // Negative controls: two agents bind per agent; a blank name is no agent.
    assert_eq!(
        single_agent(&body(json!({ "agents": [codex.clone(), codex] }))),
        None
    );
    assert_eq!(single_agent(&body(json!({ "agent": "@2.1.0" }))), None);
    assert_eq!(single_agent(&body(json!({}))), None);
}

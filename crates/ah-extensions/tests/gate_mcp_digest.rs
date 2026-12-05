// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Department SaaS Connectors M9, surface 3: the pieces of a wrapped upstream
//! MCP server that live in the Extension crate (`specs/Department-SaaS-Connectors.md`,
//! "Surface 3: wrapped upstream MCP servers"): the `tools_digest` pin in the
//! server's entry, the digest of a `tools/list` answer, and the map from the
//! vendor's tool names to operations.
//!
//! Nothing is mocked: manifests go through `Extension::from_str`, and the
//! `tools/list` answers are the JSON a real server sends.

use ah_extensions::Extension;
use ah_extensions::gate_mcp::{ToolMap, tools_digest};
use serde_json::json;

const WRAPPED: &str = r#"
name = "acme-mcp"
version = "1.0.0"
description = "Acme billing through the vendor's own MCP server, gated."
categories = ["saas-connector", "gated-executor"]
gate_schema = 1

[[credentials]]
name = "acme-read-key"
service = "acme"
kind = "api_key"
scopes = ["read"]
inject_as = { env = "ACME_API_KEY" }
auth = "bearer"

[[executor_credentials]]
name = "acme-write-key"
service = "acme"
kind = "api_key"
scopes = ["write"]
inject_as = { env = "ACME_WRITE_KEY" }
auth = "bearer"

[connector_policy]
department = "finance"
allowed_egress_hosts = ["api.acme.example"]
read_only_tools = [
  { tool = "acme.invoices.list", capability = "payments.read" },
]
write_gated_tools = [
  { tool = "acme.refunds.create", capability = "payments.refund", amount_field = "$.amount", artifact_dir = "departments/finance/outbox/refunds", idempotent = true },
]
forbidden_tools = ["acme.account.delete"]

[[mcp_servers]]
name = "acme-upstream"
type = "stdio"
command = "ah-mcp-connector"
args = ["acme"]

[[gate_mcp_tools]]
server = "acme-upstream"
upstream = "list_invoices"
operation = "acme.invoices.list"

[[gate_mcp_tools]]
server = "acme-upstream"
upstream = "create_refund"
operation = "acme.refunds.create"
"#;

fn refusal(text: &str) -> String {
    match Extension::from_str(text) {
        Ok(_) => panic!("manifest was accepted but must be refused:\n{text}"),
        Err(error) => error.to_string(),
    }
}

fn tool(name: &str, schema: serde_json::Value) -> serde_json::Value {
    json!({ "name": name, "description": format!("{name} of the vendor"), "inputSchema": schema })
}

#[test]
fn test_tools_digest_pin_is_a_sha256_on_a_wrapped_server() {
    let digest = format!("sha256:{}", "a".repeat(64));
    let pinned = WRAPPED.replace(
        "args = [\"acme\"]\n",
        &format!("args = [\"acme\"]\ntools_digest = \"{digest}\"\n"),
    );
    let parsed = Extension::from_str(&pinned).expect("a pinned wrapped server is valid");
    assert_eq!(
        parsed.manifest.mcp_servers[0].tools_digest.as_deref(),
        Some(digest.as_str())
    );
    Extension::from_str(WRAPPED).expect("the pin is optional");
    // A pin is `sha256:` and 64 lowercase hex digits.
    for bad in [
        "abc",
        &"a".repeat(64),
        "sha256:zz",
        &format!("sha256:{}", "A".repeat(64)),
    ] {
        let text = WRAPPED.replace(
            "args = [\"acme\"]\n",
            &format!("args = [\"acme\"]\ntools_digest = \"{bad}\"\n"),
        );
        let error = refusal(&text);
        assert!(
            error.contains("tools_digest") && error.contains("acme-upstream"),
            "{bad}: {error}"
        );
    }
    // A pin on a server no `[[gate_mcp_tools]]` entry names pins nothing and is refused.
    let unwrapped = format!(
        "{WRAPPED}\n[[mcp_servers]]\nname = \"other\"\ntype = \"stdio\"\ncommand = \"x\"\ntools_digest = \"{digest}\"\n"
    );
    let error = refusal(&unwrapped);
    assert!(
        error.contains("tools_digest") && error.contains("other"),
        "{error}"
    );
}

#[test]
fn test_tools_digest_covers_names_and_input_schemas_only() {
    let schema = json!({ "type": "object", "properties": { "id": { "type": "string" } } });
    let base = vec![
        tool("list_invoices", schema.clone()),
        tool("create_refund", schema.clone()),
    ];
    let digest = tools_digest(&base).unwrap();
    assert!(
        digest.starts_with("sha256:") && digest.len() == "sha256:".len() + 64,
        "{digest}"
    );
    // The order of the tools and of the keys inside a schema does not matter.
    let reordered = vec![
        tool(
            "create_refund",
            json!({ "properties": { "id": { "type": "string" } }, "type": "object" }),
        ),
        tool("list_invoices", schema.clone()),
    ];
    assert_eq!(tools_digest(&reordered).unwrap(), digest);
    // The description is the vendor's untrusted text and is not pinned.
    let mut described = base.clone();
    described[0]["description"] = json!("a different sentence");
    assert_eq!(tools_digest(&described).unwrap(), digest);
    // A new tool, a renamed tool and a changed schema each change the digest.
    let mut added = base.clone();
    added.push(tool("delete_account", schema.clone()));
    let renamed = vec![
        tool("list_invoice", schema.clone()),
        tool("create_refund", schema.clone()),
    ];
    let changed = vec![
        tool("list_invoices", schema.clone()),
        tool(
            "create_refund",
            json!({ "type": "object", "properties": { "amount": { "type": "number" } } }),
        ),
    ];
    for other in [added, renamed, changed] {
        assert_ne!(tools_digest(&other).unwrap(), digest);
    }
    // A tool with no name, or a name listed twice, is not a list a pin can stand for.
    assert!(tools_digest(&[json!({ "inputSchema": {} })]).is_err());
    assert!(tools_digest(&[tool("a", json!({})), tool("a", json!({}))]).is_err());
}

#[test]
fn test_tool_map_names_the_operation_of_each_mapped_upstream_tool() {
    let parsed = Extension::from_str(WRAPPED).unwrap();
    let map = ToolMap::for_server(&parsed.manifest, "acme-upstream");
    assert_eq!(map.operation("list_invoices"), Some("acme.invoices.list"));
    assert_eq!(map.operation("create_refund"), Some("acme.refunds.create"));
    // An upstream tool no entry maps has no operation: the gateway hides and refuses it.
    assert_eq!(map.operation("delete_account"), None);
    // The vendor's name is matched exactly, and another server's map is empty.
    assert_eq!(map.operation("List_Invoices"), None);
    assert!(ToolMap::for_server(&parsed.manifest, "missing").is_empty());
    assert_eq!(map.len(), 2);
}

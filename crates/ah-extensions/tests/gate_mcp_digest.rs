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
use ah_extensions::gate_mcp::{Drift, DriftKind, ToolMap, tool_digest, tools_digest};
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

/// The wrapped manifest with a pin over `list` and a `schema_digest` on each mapped tool.
fn pinned_manifest(list: &[serde_json::Value], per_tool: bool) -> ah_extensions::Extension {
    let mut text = WRAPPED.replace(
        "args = [\"acme\"]\n",
        &format!(
            "args = [\"acme\"]\ntools_digest = \"{}\"\n",
            tools_digest(list).unwrap()
        ),
    );
    if per_tool {
        for name in ["list_invoices", "create_refund"] {
            let entry = list.iter().find(|t| t["name"] == name).unwrap();
            text = text.replace(
                &format!("upstream = \"{name}\"\n"),
                &format!(
                    "upstream = \"{name}\"\nschema_digest = \"{}\"\n",
                    tool_digest(entry).unwrap()
                ),
            );
        }
    }
    Extension::from_str(&text).expect("a pinned manifest with per-tool digests is valid")
}

#[test]
fn test_schema_digest_is_validated_and_per_tool() {
    let schema = json!({ "type": "object" });
    let one = tool("list_invoices", schema.clone());
    let digest = tool_digest(&one).unwrap();
    assert!(digest.starts_with("sha256:") && digest.len() == 71);
    // The description is not part of it, the schema is.
    let mut described = one.clone();
    described["description"] = json!("other words");
    assert_eq!(tool_digest(&described).unwrap(), digest);
    assert_ne!(
        tool_digest(&tool("list_invoices", json!({ "type": "string" }))).unwrap(),
        digest
    );
    for bad in ["abc", "sha256:zz", &format!("sha256:{}", "A".repeat(64))] {
        let text = WRAPPED.replace(
            "upstream = \"list_invoices\"\n",
            &format!("upstream = \"list_invoices\"\nschema_digest = \"{bad}\"\n"),
        );
        let error = refusal(&text);
        assert!(
            error.contains("schema_digest") && error.contains("list_invoices"),
            "{bad}: {error}"
        );
    }
}

#[test]
fn test_drift_holds_back_only_changed_and_new_tools() {
    let schema = json!({ "type": "object", "properties": { "id": { "type": "string" } } });
    let list = vec![
        tool("list_invoices", schema.clone()),
        tool("create_refund", schema.clone()),
    ];
    let parsed = pinned_manifest(&list, true);
    let map = ToolMap::for_server(&parsed.manifest, "acme-upstream");

    // The list as pinned: both tools work and nothing is reported.
    let same = map.assess(&list).unwrap();
    assert!(same.drift.is_empty());
    assert_eq!(same.operation("list_invoices"), Some("acme.invoices.list"));
    assert_eq!(same.operation("create_refund"), Some("acme.refunds.create"));

    // The vendor changes create_refund's schema and adds delete_account: the unchanged
    // tool keeps working; the changed and the new tool are held back and reported.
    let drifted = vec![
        tool("list_invoices", schema.clone()),
        tool(
            "create_refund",
            json!({ "type": "object", "properties": { "amount": { "type": "number" } } }),
        ),
        tool("delete_account", schema.clone()),
    ];
    let assessed = map.assess(&drifted).unwrap();
    assert_eq!(
        assessed.operation("list_invoices"),
        Some("acme.invoices.list")
    );
    assert_eq!(assessed.operation("create_refund"), None);
    assert_eq!(assessed.operation("delete_account"), None);
    assert_eq!(
        assessed.drift,
        vec![
            Drift {
                tool: "create_refund".into(),
                kind: DriftKind::Changed
            },
            Drift {
                tool: "delete_account".into(),
                kind: DriftKind::New
            },
        ]
    );
    assert_eq!(
        assessed.allowed_tools().collect::<Vec<_>>(),
        ["list_invoices"]
    );

    // A description-only change is not drift, and a removed tool is not listed at all.
    let mut described = list.clone();
    described[0]["description"] = json!("reworded");
    assert!(map.assess(&described).unwrap().drift.is_empty());
    let removed = map.assess(&list[..1]).unwrap();
    assert_eq!(removed.operation("create_refund"), None);
    assert_eq!(
        removed.operation("list_invoices"),
        Some("acme.invoices.list")
    );

    // A list that is not a valid tools list is refused, not guessed at.
    assert!(map.assess(&[json!({ "inputSchema": {} })]).is_err());
}

#[test]
fn test_drift_without_per_tool_digests_holds_back_every_mapped_tool() {
    let schema = json!({ "type": "object" });
    let list = vec![
        tool("list_invoices", schema.clone()),
        tool("create_refund", schema.clone()),
    ];
    // Only the list is pinned: when it drifts nothing can vouch for a single tool.
    let parsed = pinned_manifest(&list, false);
    let map = ToolMap::for_server(&parsed.manifest, "acme-upstream");
    assert!(map.assess(&list).unwrap().drift.is_empty());
    let mut changed = list.clone();
    changed.push(tool("extra", schema));
    let assessed = map.assess(&changed).unwrap();
    assert_eq!(assessed.allowed_tools().count(), 0);
    assert_eq!(assessed.drift.len(), 3);

    // With no pin and no per-tool digest a mapped tool is trusted, as before M9's drift work,
    // and an unmapped tool is hidden but is not drift.
    let unpinned = Extension::from_str(WRAPPED).unwrap();
    let map = ToolMap::for_server(&unpinned.manifest, "acme-upstream");
    let assessed = map.assess(&changed).unwrap();
    assert_eq!(
        assessed.operation("create_refund"),
        Some("acme.refunds.create")
    );
    assert_eq!(assessed.operation("extra"), None);
    assert!(assessed.drift.is_empty());
}

#[test]
fn test_a_vendor_tool_mapped_twice_is_refused() {
    let text = format!(
        "{WRAPPED}\n[[gate_mcp_tools]]\nserver = \"acme-upstream\"\nupstream = \"list_invoices\"\noperation = \"acme.refunds.create\"\n"
    );
    let error = refusal(&text);
    assert!(
        error.contains("a second time") && error.contains("list_invoices"),
        "{error}"
    );
}

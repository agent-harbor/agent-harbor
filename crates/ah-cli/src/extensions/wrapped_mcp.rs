// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The gateway's state for a wrapped upstream MCP server
//! (`specs/Department-SaaS-Connectors.md`, "Surface 3: wrapped upstream MCP
//! servers").
//!
//! The agent sees the vendor's own tool names. This module holds what the
//! gateway learns from each `tools/list` answer of the upstream
//! ([`ah_extensions::gate_mcp::ToolMap::assess`]): which vendor tools are
//! mapped to an operation and unchanged, which are held back as drifted, and
//! whether a drift has been reported already. It is kept apart from `gateway.rs`
//! so the gateway needs only a few calls into it.

use std::sync::{Mutex, PoisonError};

use ah_extensions::gate_mcp::{Assessment, Drift, ToolMap};
use serde_json::Value;

/// What the gateway does with a `tools/call` of a vendor tool name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lookup {
    /// The tool is mapped and unchanged: judge the call as this operation.
    Operation(String),
    /// The tool is unmapped, or held back because its schema drifted.
    Held,
    /// No `tools/list` answer has been seen, so nothing is known about the
    /// upstream's tools yet and no call is passed.
    NotListed,
}

#[derive(Default)]
struct State {
    /// The assessment of the latest `tools/list` answer.
    assessment: Option<Assessment>,
    /// The drift last reported, so the same set is reported once.
    reported: Vec<Drift>,
}

/// The tool map of a wrapped server and the assessment of its latest list.
pub struct WrappedTools {
    server: String,
    map: ToolMap,
    state: Mutex<State>,
}

impl WrappedTools {
    /// The state for the server `server`, whose tools `map` names.
    pub fn new(server: String, map: ToolMap) -> Self {
        Self {
            server,
            map,
            state: Mutex::new(State::default()),
        }
    }

    /// The `[[mcp_servers]]` entry's name.
    pub fn server(&self) -> &str {
        &self.server
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        // A poisoned lock only means a panic elsewhere; the state is still valid.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Take the upstream's `tools/list` answer `tools` as the current one.
    ///
    /// Returns the drift to report to the session's owner: `Some` only when the
    /// held-back set is non-empty and differs from the one last reported, so a
    /// drift is reported once and a later, different drift is reported again.
    /// A list the map cannot assess (a tool with no string name, a name listed
    /// twice) is refused and clears the assessment, so nothing is passed on a
    /// list that cannot be trusted.
    pub fn observe(&self, tools: &[Value]) -> Result<Option<Vec<Drift>>, String> {
        let assessed = self.map.assess(tools);
        let mut state = self.state();
        let assessment = match assessed {
            Ok(assessment) => assessment,
            Err(error) => {
                state.assessment = None;
                return Err(error);
            }
        };
        let drift = assessment.drift.clone();
        state.assessment = Some(assessment);
        if drift.is_empty() {
            state.reported.clear();
            return Ok(None);
        }
        if drift == state.reported {
            return Ok(None);
        }
        state.reported = drift.clone();
        Ok(Some(drift))
    }

    /// Whether `tool` is shown to the agent in `tools/list`.
    pub fn advertises(&self, tool: &str) -> bool {
        matches!(self.lookup(tool), Lookup::Operation(_))
    }

    /// Forgets the last assessment, so nothing is passed until a list is
    /// assessed again. The gateway calls it when it withholds a `tools/list`
    /// answer it cannot judge whole (a paginated list, a malformed one): the
    /// agent never saw that list, and the tools the previous list allowed must
    /// not stay callable on the strength of an older, cleaner answer.
    pub fn forget(&self) {
        self.state().assessment = None;
    }

    /// What a `tools/call` of the vendor's `tool` is.
    pub fn lookup(&self, tool: &str) -> Lookup {
        match &self.state().assessment {
            None => Lookup::NotListed,
            Some(assessment) => match assessment.operation(tool) {
                Some(operation) => Lookup::Operation(operation.to_string()),
                None => Lookup::Held,
            },
        }
    }
}

/// The file, beside the call log in the session's state directory, where each
/// drift report is also appended (JSON Lines): the record of what was held back
/// and when, which survives the gateway.
pub const DRIFT_LOG_FILE: &str = "wrapped-tool-drift.jsonl";

/// Append one drift record to `path`: the connector, the session, the report
/// text and the time (RFC 3339, UTC).
pub fn append_drift_record(
    path: &std::path::Path,
    extension: &str,
    session: &str,
    report: &str,
) -> std::io::Result<()> {
    use std::io::Write as _;
    let line = serde_json::json!({
        "time": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "extension": extension,
        "session": session,
        "report": report,
    });
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{line}")
}

/// The text of the one-time drift report to the session's owner.
pub fn drift_report(server: &str, drift: &[Drift]) -> String {
    use ah_extensions::gate_mcp::DriftKind;
    let names = |kind: DriftKind| {
        drift
            .iter()
            .filter(|entry| entry.kind == kind)
            .map(|entry| entry.tool.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut parts = Vec::new();
    let changed = names(DriftKind::Changed);
    if !changed.is_empty() {
        parts.push(format!("changed since they were classified: {changed}"));
    }
    let new = names(DriftKind::New);
    if !new.is_empty() {
        parts.push(format!("new and unclassified: {new}"));
    }
    format!(
        "The tools of the wrapped MCP server '{server}' differ from the Extension's pin. \
         These tools are hidden and refused until the Extension is updated ({}). \
         The other tools keep working.",
        parts.join("; ")
    )
}

#[cfg(test)]
mod tests {
    //! Nothing is mocked: the tool map comes from a parsed manifest and the
    //! `tools/list` answers are the JSON a vendor server sends.

    use ah_extensions::Extension;
    use ah_extensions::gate_mcp::{DriftKind, tool_digest, tools_digest};
    use serde_json::json;

    use super::*;

    fn tool(name: &str, schema: Value) -> Value {
        json!({ "name": name, "description": "d", "inputSchema": schema })
    }

    fn state_for(list: &[Value]) -> WrappedTools {
        let digest =
            |name: &str| tool_digest(list.iter().find(|t| t["name"] == name).unwrap()).unwrap();
        let text = format!(
            r#"
name = "acme-mcp"
version = "1.0.0"
description = "Acme through the vendor's MCP server."
categories = ["saas-connector", "gated-executor"]
gate_schema = 1
[[credentials]]
name = "acme-read-key"
service = "acme"
kind = "api_key"
scopes = ["read"]
inject_as = {{ env = "ACME_API_KEY" }}
auth = "bearer"
[[executor_credentials]]
name = "acme-write-key"
service = "acme"
kind = "api_key"
scopes = ["write"]
inject_as = {{ env = "ACME_WRITE_KEY" }}
auth = "bearer"
[connector_policy]
department = "finance"
allowed_egress_hosts = ["api.acme.example"]
read_only_tools = [ {{ tool = "acme.invoices.list", capability = "payments.read" }} ]
write_gated_tools = [ {{ tool = "acme.refunds.create", capability = "payments.refund", amount_field = "$.amount", artifact_dir = "departments/finance/outbox/refunds", idempotent = true }} ]
forbidden_tools = ["acme.account.delete"]
[[mcp_servers]]
name = "acme-upstream"
type = "stdio"
command = "ah-mcp-connector"
args = ["acme"]
tools_digest = "{}"
[[gate_mcp_tools]]
server = "acme-upstream"
upstream = "list_invoices"
operation = "acme.invoices.list"
schema_digest = "{}"
[[gate_mcp_tools]]
server = "acme-upstream"
upstream = "create_refund"
operation = "acme.refunds.create"
schema_digest = "{}"
"#,
            tools_digest(list).unwrap(),
            digest("list_invoices"),
            digest("create_refund"),
        );
        let parsed = Extension::from_str(&text).expect("valid wrapped manifest");
        WrappedTools::new(
            "acme-upstream".into(),
            ToolMap::for_server(&parsed.manifest, "acme-upstream"),
        )
    }

    #[test]
    fn a_forgotten_assessment_passes_nothing_until_the_next_list() {
        let list = vec![
            tool("list_invoices", json!({})),
            tool("create_refund", json!({})),
        ];
        let wrapped = state_for(&list);
        assert!(wrapped.observe(&list).unwrap().is_none());
        assert!(matches!(
            wrapped.lookup("list_invoices"),
            Lookup::Operation(_)
        ));
        wrapped.forget();
        assert_eq!(wrapped.lookup("list_invoices"), Lookup::NotListed);
        assert!(!wrapped.advertises("list_invoices"));
        assert!(wrapped.observe(&list).unwrap().is_none());
        assert!(matches!(
            wrapped.lookup("list_invoices"),
            Lookup::Operation(_)
        ));
    }

    #[test]
    fn nothing_is_passed_before_the_first_list() {
        let list = vec![
            tool("list_invoices", json!({})),
            tool("create_refund", json!({})),
        ];
        let wrapped = state_for(&list);
        assert_eq!(wrapped.lookup("list_invoices"), Lookup::NotListed);
        assert!(!wrapped.advertises("list_invoices"));
    }

    #[test]
    fn unmapped_tools_are_held_and_mapped_tools_resolve_to_their_operation() {
        let list = vec![
            tool("list_invoices", json!({})),
            tool("create_refund", json!({})),
        ];
        let wrapped = state_for(&list);
        let mut live = list.clone();
        live.push(tool("delete_account", json!({})));
        // The extra tool changes the list: it is new drift, the mapped two keep working.
        let drift = wrapped.observe(&live).unwrap().expect("a first drift is reported");
        assert_eq!(
            drift,
            vec![Drift {
                tool: "delete_account".into(),
                kind: DriftKind::New
            }]
        );
        assert_eq!(
            wrapped.lookup("create_refund"),
            Lookup::Operation("acme.refunds.create".into())
        );
        assert_eq!(wrapped.lookup("delete_account"), Lookup::Held);
        assert!(wrapped.advertises("list_invoices"));
        assert!(!wrapped.advertises("delete_account"));
    }

    #[test]
    fn a_drift_is_reported_once_and_a_different_drift_again() {
        let list = vec![
            tool("list_invoices", json!({})),
            tool("create_refund", json!({})),
        ];
        let wrapped = state_for(&list);
        let changed = vec![
            tool("list_invoices", json!({})),
            tool("create_refund", json!({ "type": "object" })),
        ];
        assert!(wrapped.observe(&changed).unwrap().is_some());
        assert!(
            wrapped.observe(&changed).unwrap().is_none(),
            "the same drift is not repeated"
        );
        assert_eq!(wrapped.lookup("create_refund"), Lookup::Held);
        assert_eq!(
            wrapped.lookup("list_invoices"),
            Lookup::Operation("acme.invoices.list".into())
        );
        // Back to the pinned list: no drift, and a later drift is reported again.
        assert!(wrapped.observe(&list).unwrap().is_none());
        assert!(wrapped.observe(&changed).unwrap().is_some());
        let text = drift_report(
            "acme-upstream",
            &wrapped.observe(&[tool("x", json!({}))]).unwrap().unwrap(),
        );
        assert!(
            text.contains("acme-upstream") && text.contains("new and unclassified: x"),
            "{text}"
        );
    }

    #[test]
    fn a_list_that_cannot_be_assessed_passes_nothing() {
        let list = vec![
            tool("list_invoices", json!({})),
            tool("create_refund", json!({})),
        ];
        let wrapped = state_for(&list);
        wrapped.observe(&list).unwrap();
        assert!(wrapped.advertises("list_invoices"));
        assert!(wrapped.observe(&[json!({ "inputSchema": {} })]).is_err());
        assert_eq!(wrapped.lookup("list_invoices"), Lookup::NotListed);
    }
}

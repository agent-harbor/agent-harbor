// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The plan of one approved write-gated call against a connector's stdio MCP
//! server (Department SaaS Connectors M7e; `specs/Department-SaaS-Connectors.md`
//! § "Approval Proposals", "The stdio executor"; operator decision I and the
//! write-scopes decision of 2026-11-19).
//!
//! When no integration action is registered for a held tool, the server runs
//! the call against the connector's own server: it starts the command its own
//! Extension store declares for the proposal's connector, in a new sandbox with
//! the requesting session's sandbox profile, with the connector's
//! `[[executor_credentials]]` bound in a broker started for the call, and
//! performs `initialize` and one `tools/call`.
//!
//! The work is split between two processes. The server decides **what** runs:
//! it builds an [`ApprovedCallPlan`] from its own store with
//! [`plan_approved_call`] (never from the request, the proposal record or the
//! session's workspace), writes it to a private run directory and speaks MCP
//! to the command's standard streams. The server's own `ah` decides nothing:
//! its internal `ah extensions connector-call --plan <file>` reads the plan,
//! binds its executor credentials into an egress broker, builds the sandbox
//! and runs the planned command in it, its standard streams being the
//! server's pipes. The plan is the whole interface between the two, so it is
//! serializable and carries no secret: credential names and variables only.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use ah_domain_types::McpTransportType;

use crate::schema::{
    ExtensionError, ExtensionManifest, InjectTarget, SAAS_CONNECTOR_CATEGORY, interpolate_options,
};

/// The `params._meta` key a stdio `tools/call` carries its idempotency key
/// under (the proposal id). MCP reserves `_meta` for such out-of-band request
/// data and asks that keys outside its own prefix carry a reverse-DNS-style
/// prefix (<https://modelcontextprotocol.io/specification/2025-06-18/basic#meta>).
pub const IDEMPOTENCY_META_KEY: &str = "agent-harbor.com/idempotency-key";

/// The environment variable `ah extensions connector-call` starts the planned
/// server with: the plan's [`ApprovedCallPlan::idempotency_key`], the
/// approved proposal's id. A built-in connector's server (`ah-mcp-connector`)
/// executes a write tool only in a process started with it, and only for the
/// one call carrying the same key in `params._meta` ([`IDEMPOTENCY_META_KEY`]);
/// `ah_mcp_connector::APPROVED_CALL_ENV` is the same name, kept equal by a
/// test there. A session's launch never sets it: the executor takes it from
/// its plan, never from a manifest, and manifest validation refuses it as an
/// MCP server variable or a credential's target
/// (`specs/Department-SaaS-Connectors.md` § Approval Proposals, "The stdio
/// executor").
pub const APPROVED_CALL_ENV: &str = "AH_CONNECTOR_APPROVED_CALL";

/// One executor credential the call's broker binds, and the variable of the
/// connector's server that receives its placeholder
/// (`ah_broker_ref:<service>:<credential>`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutorCredentialBinding {
    /// The vault service it is sealed under (operator decision H).
    pub service: String,
    /// The credential name.
    pub credential: String,
    /// The environment variable its placeholder is given in.
    pub env: String,
}

/// The session's sandbox profile, as the call's new sandbox applies it: the
/// posture and whether containers and KVM are allowed. The network is not a
/// profile setting here: the call's sandbox reaches its broker and nothing else
/// (decision X).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedCallSandbox {
    /// The static (default-deny) filesystem posture rather than the dynamic one.
    #[serde(default)]
    pub static_mode: bool,
    /// Rootless containers are allowed in the sandbox.
    #[serde(default)]
    pub allow_containers: bool,
    /// `/dev/kvm` is available in the sandbox.
    #[serde(default)]
    pub allow_kvm: bool,
}

/// Everything the server's `ah extensions connector-call` needs to run one
/// approved call's connector server, decided by the server from its own
/// Extension store ([`plan_approved_call`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedCallPlan {
    /// The connector Extension (`stripe-finance`).
    pub connector: String,
    /// The approved proposal's id: the call's idempotency key, which the
    /// executor gives the server in [`APPROVED_CALL_ENV`] (and the server's
    /// `tools/call` carries in `params._meta`). Set by the server from the
    /// proposal it approved, never from the manifest.
    pub idempotency_key: String,
    /// Whether the connector resolved to a built-in Extension, whose bare
    /// `ah-mcp-connector` is found only beside `ah` (operator decision S;
    /// [`crate::gateway_launch::resolve_connector_server`]).
    pub builtin: bool,
    /// The `[[mcp_servers]]` entry's name.
    pub server: String,
    /// The declared command, options resolved.
    pub command: String,
    /// The declared arguments, options resolved.
    pub args: Vec<String>,
    /// The declared server environment, options resolved.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// The connector's executor credentials, never its session credentials.
    #[serde(default)]
    pub credentials: Vec<ExecutorCredentialBinding>,
    /// The connector's `allowed_egress_hosts`: the broker releases a credential
    /// only to the hosts in both this list and the one sealed with it.
    #[serde(default)]
    pub allowed_egress_hosts: Vec<String>,
    /// The requesting session's sandbox profile.
    #[serde(default)]
    pub sandbox: ApprovedCallSandbox,
    /// For a wrapped upstream MCP server, each approvable operation with the
    /// vendor's own tool name, from the manifest's `[[gate_mcp_tools]]`; empty
    /// for any other connector. The proposal records the operation, and the
    /// vendor's server knows only its own names ([`Self::upstream_tool`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub upstream_tools: BTreeMap<String, String>,
}

impl ApprovedCallPlan {
    /// The tool name the server is called with for the approved `operation`:
    /// the operation itself for a connector that is not a wrapped upstream, and
    /// the vendor's name for one that is. A wrapped server's plan that does not
    /// resolve the operation is refused, because the vendor's server would
    /// receive a name it does not know.
    pub fn upstream_tool<'a>(&'a self, operation: &'a str) -> Result<&'a str, String> {
        if self.upstream_tools.is_empty() {
            return Ok(operation);
        }
        self.upstream_tools.get(operation).map(String::as_str).ok_or_else(|| {
            format!(
                "the approved operation '{operation}' maps to no tool of the wrapped MCP \
                 server '{}', so the call was not sent",
                self.server
            )
        })
    }
}

/// Why a connector's call cannot be planned. Each refuses the approval before
/// anything is claimed.
#[derive(Debug, thiserror::Error)]
pub enum ApprovedCallPlanError {
    /// The Extension is not a connector.
    #[error("Extension '{connector}' is not a {SAAS_CONNECTOR_CATEGORY}")]
    NotAConnector {
        /// The Extension's name.
        connector: String,
    },
    /// The connector declares no stdio server: an `http` or `sse` server is
    /// not started by the executor (decision I).
    #[error(
        "connector '{connector}' declares no stdio MCP server the server could start for the \
         call (an http or sse connector server is not run by the stdio executor)"
    )]
    NoStdioServer {
        /// The connector's name.
        connector: String,
    },
    /// More than one stdio server: which one serves the tool is not declared.
    #[error(
        "connector '{connector}' declares more than one stdio MCP server ({servers}); which one \
         serves the call is not declared"
    )]
    SeveralStdioServers {
        /// The connector's name.
        connector: String,
        /// The stdio servers it declares, comma-separated.
        servers: String,
    },
    /// An `${options.…}` reference does not resolve with the declared defaults.
    #[error("connector '{connector}': its server's options do not resolve: {source}")]
    Options {
        /// The connector's name.
        connector: String,
        /// The interpolation error.
        #[source]
        source: ExtensionError,
    },
    /// The call's key is not a proposal id (`prop_<ULID>`), so it is not the
    /// idempotency key of an approved proposal.
    #[error("'{proposal_id}' is not a proposal id, so it cannot key an approved call")]
    ProposalId {
        /// What was given.
        proposal_id: String,
    },
    /// Two upstream tools of a wrapped server map the same operation, so the
    /// vendor's tool an approval meant cannot be told.
    #[error("connector '{connector}': {why}")]
    AmbiguousUpstreamTool {
        /// The connector's name.
        connector: String,
        /// Which operation and tools.
        why: String,
    },
    /// An executor credential without a service or an `env` target (refused by
    /// manifest validation, checked again here).
    #[error("connector '{connector}': executor credential '{credential}' {why}")]
    Credential {
        /// The connector's name.
        connector: String,
        /// The executor credential's name.
        credential: String,
        /// What is wrong with it.
        why: &'static str,
    },
}

/// Plan the approved call of `connector`, whose manifest `manifest` the
/// server's own Extension store resolved (`builtin` when it resolved to a
/// built-in Extension), for a session whose sandbox profile is `sandbox`;
/// `proposal_id` is the approved proposal's, the call's idempotency key.
///
/// The server's stdio entry is the one `[[mcp_servers]]` entry of type `stdio`
/// (or `local`); its command, arguments and environment have their
/// `${options.…}` references resolved to the declared defaults, since the
/// executor runs on the operator's behalf and no session's option overrides
/// apply. Only `[[executor_credentials]]` are planned, never
/// `[[credentials]]`: the session's credential is read-only, and the write
/// scopes an approved call needs are the executor's alone.
pub fn plan_approved_call(
    connector: &str,
    proposal_id: &str,
    manifest: &ExtensionManifest,
    builtin: bool,
    sandbox: ApprovedCallSandbox,
) -> Result<ApprovedCallPlan, ApprovedCallPlanError> {
    if !crate::proposal::is_proposal_id(proposal_id) {
        return Err(ApprovedCallPlanError::ProposalId {
            proposal_id: proposal_id.to_string(),
        });
    }
    let policy = match (
        manifest.has_category(SAAS_CONNECTOR_CATEGORY),
        &manifest.connector_policy,
    ) {
        (true, Some(policy)) => policy,
        _ => {
            return Err(ApprovedCallPlanError::NotAConnector {
                connector: connector.to_string(),
            });
        }
    };
    let stdio: Vec<_> = manifest
        .mcp_servers
        .iter()
        .filter(|server| {
            matches!(
                server.transport_type,
                McpTransportType::Stdio | McpTransportType::Local
            ) && server.command.is_some()
        })
        .collect();
    let server = match stdio.as_slice() {
        [] => {
            return Err(ApprovedCallPlanError::NoStdioServer {
                connector: connector.to_string(),
            });
        }
        [server] => *server,
        several => {
            return Err(ApprovedCallPlanError::SeveralStdioServers {
                connector: connector.to_string(),
                servers: several
                    .iter()
                    .map(|server| server.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
            });
        }
    };
    let options = |source| ApprovedCallPlanError::Options {
        connector: connector.to_string(),
        source,
    };
    let values = manifest.resolve_options(&BTreeMap::new()).map_err(options)?;
    let resolve = |text: &str| interpolate_options(text, &values).map_err(options);
    let command = resolve(server.command.as_deref().unwrap_or_default())?;
    let args = server
        .args
        .iter()
        .flatten()
        .map(|arg| resolve(arg))
        .collect::<Result<Vec<_>, _>>()?;
    let env = server
        .env
        .iter()
        .flatten()
        .map(|(key, value)| Ok((key.clone(), resolve(value)?)))
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let mut credentials = Vec::with_capacity(manifest.executor_credentials.len());
    for credential in &manifest.executor_credentials {
        let refuse = |why| ApprovedCallPlanError::Credential {
            connector: connector.to_string(),
            credential: credential.name.clone(),
            why,
        };
        let service =
            credential.service.clone().ok_or_else(|| refuse("declares no vault service"))?;
        let InjectTarget::Env(env) = &credential.inject_as else {
            return Err(refuse("is not injected as an environment variable"));
        };
        credentials.push(ExecutorCredentialBinding {
            service,
            credential: credential.name.clone(),
            env: env.clone(),
        });
    }
    let tool_map = crate::gate_mcp::ToolMap::for_server(manifest, &server.name);
    let mut upstream_tools = BTreeMap::new();
    for operation in manifest.gate_mcp_tools.iter().filter(|t| t.server == server.name) {
        let upstream = tool_map.upstream_for(&operation.operation).map_err(|why| {
            ApprovedCallPlanError::AmbiguousUpstreamTool {
                connector: connector.to_string(),
                why,
            }
        })?;
        if let Some(upstream) = upstream {
            upstream_tools.insert(operation.operation.clone(), upstream.to_string());
        }
    }
    Ok(ApprovedCallPlan {
        connector: connector.to_string(),
        idempotency_key: proposal_id.to_string(),
        builtin,
        server: server.name.clone(),
        command,
        args,
        env,
        credentials,
        allowed_egress_hosts: policy.allowed_egress_hosts.clone(),
        sandbox,
        upstream_tools,
    })
}

/// Whether `tool` is a write-gated tool of `manifest` whose rule declares the
/// connector's server idempotent for it (`idempotent = true`): a lost answer
/// may then be re-sent under the same key.
pub fn tool_is_idempotent(manifest: &ExtensionManifest, tool: &str) -> bool {
    manifest.connector_policy.as_ref().is_some_and(|policy| {
        policy.write_gated_tools.iter().any(|rule| rule.tool == tool && rule.idempotent)
    })
}

/// The MCP `tools/call` request of an approved call: `id` is the proposal id,
/// which is also the idempotency key in `params._meta`
/// ([`IDEMPOTENCY_META_KEY`]), the same on every attempt.
pub fn tool_call_request(id: &str, tool: &str, arguments: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {
            "name": tool,
            "arguments": arguments,
            "_meta": { IDEMPOTENCY_META_KEY: id },
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(text: &str) -> ExtensionManifest {
        let manifest: ExtensionManifest = toml::from_str(text).expect("parses");
        manifest.validate().expect("validates");
        manifest
    }

    /// A proposal id (`prop_` and a ULID).
    const PROPOSAL: &str = "prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B";

    const LEDGER: &str = r#"
name = "ledger"
version = "1.0.0"
description = "test connector"
categories = ["saas-connector"]

[[mcp_servers]]
name = "ledger"
type = "stdio"
command = "ledger-server"
args = ["--mode", "${options.mode}"]
env = { LEDGER_REGION = "${options.region}" }

[[credentials]]
name = "ledger-read"
service = "ledger"
kind = "api_key"
inject_as = { env = "LEDGER_API_KEY" }

[[executor_credentials]]
name = "ledger-write"
service = "ledger"
kind = "api_key"
scopes = ["refunds:write"]
inject_as = { env = "LEDGER_API_KEY" }

[[options]]
key = "mode"
type = "string"
default = "write-gated"

[[options]]
key = "region"
type = "string"
default = "eu"

[connector_policy]
department = "finance"
allowed_egress_hosts = ["api.ledger.test"]
read_only_tools = [{ tool = "ledger.balance.get", capability = "ledger.read" }]
write_gated_tools = [
  { tool = "ledger.refunds.create", capability = "ledger.categorize", artifact_dir = "out/refunds" },
  { tool = "ledger.notes.update", capability = "ledger.categorize", artifact_dir = "out/notes", idempotent = true },
]
"#;

    /// The plan names the store's command with its options resolved to the
    /// defaults, and binds the executor credential, never the session's.
    #[test]
    fn a_plan_runs_the_declared_command_with_only_the_executor_credential() {
        let manifest = manifest(LEDGER);
        let plan = plan_approved_call(
            "ledger",
            PROPOSAL,
            &manifest,
            false,
            ApprovedCallSandbox {
                static_mode: true,
                ..Default::default()
            },
        )
        .expect("planned");
        assert_eq!(plan.command, "ledger-server");
        assert_eq!(
            plan.idempotency_key, PROPOSAL,
            "the approved proposal keys the call"
        );
        assert_eq!(plan.args, ["--mode", "write-gated"]);
        assert_eq!(
            plan.env.get("LEDGER_REGION").map(String::as_str),
            Some("eu")
        );
        assert_eq!(
            plan.credentials,
            [ExecutorCredentialBinding {
                service: "ledger".into(),
                credential: "ledger-write".into(),
                env: "LEDGER_API_KEY".into(),
            }]
        );
        assert_eq!(plan.allowed_egress_hosts, ["api.ledger.test"]);
        assert!(plan.sandbox.static_mode);
        assert!(!plan.builtin);
        // The plan crosses a process boundary as JSON.
        let round: ApprovedCallPlan =
            serde_json::from_str(&serde_json::to_string(&plan).unwrap()).unwrap();
        assert_eq!(round, plan);
    }

    #[test]
    fn an_http_connector_server_is_not_planned() {
        let text = LEDGER.replace(
            "type = \"stdio\"\ncommand = \"ledger-server\"\nargs = [\"--mode\", \"${options.mode}\"]\nenv = { LEDGER_REGION = \"${options.region}\" }",
            "type = \"http\"\nurl = \"https://mcp.ledger.test/mcp\"",
        );
        assert_ne!(text, LEDGER, "the fixture changed");
        assert!(matches!(
            plan_approved_call("ledger", PROPOSAL, &manifest(&text), false, Default::default()),
            Err(ApprovedCallPlanError::NoStdioServer { connector }) if connector == "ledger"
        ));
    }

    #[test]
    fn a_call_is_keyed_only_by_a_proposal_id() {
        let manifest = manifest(LEDGER);
        for bad in ["", "prop_1", "prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B:x", "../x"] {
            assert!(
                matches!(
                    plan_approved_call("ledger", bad, &manifest, false, Default::default()),
                    Err(ApprovedCallPlanError::ProposalId { .. })
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn idempotence_is_the_rules_declaration() {
        let manifest = manifest(LEDGER);
        assert!(!tool_is_idempotent(&manifest, "ledger.refunds.create"));
        assert!(tool_is_idempotent(&manifest, "ledger.notes.update"));
        assert!(!tool_is_idempotent(&manifest, "ledger.balance.get"));
    }

    #[test]
    fn the_call_carries_the_proposal_id_as_its_idempotency_key() {
        let request = tool_call_request(
            "prop_1",
            "ledger.refunds.create",
            &serde_json::json!({"a": 1}),
        );
        assert_eq!(request["id"], "prop_1");
        assert_eq!(request["params"]["_meta"][IDEMPOTENCY_META_KEY], "prop_1");
        assert_eq!(request["params"]["arguments"], serde_json::json!({"a": 1}));
    }

    #[test]
    fn a_wrapped_servers_plan_replays_the_vendors_tool_name() {
        let mut manifest = manifest(LEDGER);
        let server = manifest.mcp_servers[0].name.clone();
        manifest.gate_mcp_tools.push(crate::gate::GateMcpTool {
            server,
            upstream: "create_refund".into(),
            operation: "ledger.refunds.create".into(),
            action: None,
            risk: None,
            resource: None,
            schema_digest: None,
        });
        let plan = plan_approved_call(
            "ledger",
            "prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B",
            &manifest,
            false,
            Default::default(),
        )
        .unwrap();
        assert_eq!(
            plan.upstream_tool("ledger.refunds.create").unwrap(),
            "create_refund"
        );
        // A wrapped server is called with its own names only: another operation is refused.
        let error = plan.upstream_tool("ledger.notes.update").unwrap_err();
        assert!(
            error.contains("ledger.notes.update") && error.contains("not sent"),
            "{error}"
        );
        // Two vendor tools for one operation cannot say which the approval meant.
        manifest.gate_mcp_tools.push(crate::gate::GateMcpTool {
            upstream: "refund_create_v2".into(),
            ..manifest.gate_mcp_tools[0].clone()
        });
        assert!(matches!(
            plan_approved_call(
                "ledger",
                "prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B",
                &manifest,
                false,
                Default::default()
            ),
            Err(ApprovedCallPlanError::AmbiguousUpstreamTool { .. })
        ));
    }

    #[test]
    fn a_connector_that_is_not_wrapped_keeps_its_operation_names() {
        let plan = plan_approved_call(
            "ledger",
            "prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B",
            &manifest(LEDGER),
            false,
            Default::default(),
        )
        .unwrap();
        assert!(plan.upstream_tools.is_empty());
        assert_eq!(
            plan.upstream_tool("ledger.refunds.create").unwrap(),
            "ledger.refunds.create"
        );
    }
}

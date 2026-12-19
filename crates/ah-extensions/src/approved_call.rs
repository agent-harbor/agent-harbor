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

use crate::connector_binding::ConnectorBindingSpec;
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
    /// What the server's own record says of the requesting session: its
    /// registered trust class, grant marker and frozen binding list, or that
    /// it has none (platform TPWI connector hosts rule 9; DSC M8 item 6). Read
    /// by the server from its session connector record, never from the
    /// proposal or the request. Required: a plan that does not say is not
    /// read as a trusted session's.
    pub session: ApprovedCallSession,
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

/// A session's trust class as its connector record names it: the ids of
/// `ah_config_types::session_trust::SessionTrustClass`
/// (`trusted-local`, `third-party-no-store`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionTrustClassId {
    /// A fully trusted local session.
    TrustedLocal,
    /// A session under a third-party grant (`third_party_no_store`).
    ThirdPartyNoStore,
}

impl SessionTrustClassId {
    /// The stable id (`trusted-local`, `third-party-no-store`).
    pub const fn id(self) -> &'static str {
        match self {
            Self::TrustedLocal => "trusted-local",
            Self::ThirdPartyNoStore => "third-party-no-store",
        }
    }

    /// The class of `id`, or `None` for an id this build does not know.
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "trusted-local" => Some(Self::TrustedLocal),
            "third-party-no-store" => Some(Self::ThirdPartyNoStore),
            _ => None,
        }
    }
}

/// The record a session's launcher registers with the REST server that runs
/// its approved calls, before the agent starts, and that the server never
/// changes (platform TPWI connector hosts rule 5, decision 21; DSC M8 item 3,
/// decision D6): the session's trust class, whether its launch carried the
/// third-party grant marker, and its frozen connector binding list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionConnectorRecord {
    /// The session's trust class.
    pub trust_class: SessionTrustClassId,
    /// Whether the launch carried the third-party grant marker
    /// (`AH_THIRD_PARTY_GRANT`).
    pub third_party_grant: bool,
    /// The launcher's frozen binding list: the session's connector binding
    /// specs, session and executor credentials alike.
    pub frozen_bindings: Vec<ConnectorBindingSpec>,
}

impl SessionConnectorRecord {
    /// Whether the record puts the session under a third-party grant. Either
    /// the class or the marker is enough: a record whose two halves disagree
    /// is read as the stricter one.
    pub fn is_third_party(&self) -> bool {
        self.trust_class == SessionTrustClassId::ThirdPartyNoStore || self.third_party_grant
    }
}

/// The route a launcher registers its session's connector record on, under
/// the REST server's `/api/v1` base: `POST /sessions/{id}/connector-record`
/// (platform TPWI connector hosts rule 5, decision 21).
pub fn session_connector_record_route(session_id: &str) -> String {
    format!("/sessions/{session_id}/connector-record")
}

/// The body of `POST /api/v1/sessions/{id}/connector-record`: the session's
/// single-use registration token, which alone authenticates the request, and
/// the record (platform TPWI connector hosts rule 5, decision 21). The server
/// takes the session's organization from the token, never from the request.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionConnectorRecordRegistration {
    /// The registration token the server that placed the session minted for
    /// it and handed to the launcher over the launch secrets.
    pub registration_token: String,
    /// The record to keep.
    pub record: SessionConnectorRecord,
}

impl std::fmt::Debug for SessionConnectorRecordRegistration {
    /// The record, never the token.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionConnectorRecordRegistration")
            .field("record", &self.record)
            .finish_non_exhaustive()
    }
}

/// What the server knows of an approved call's requesting session, from its
/// own session connector record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "registration", rename_all = "snake_case")]
pub enum ApprovedCallSession {
    /// The session's launcher registered this record.
    Registered {
        /// The registered record.
        record: SessionConnectorRecord,
    },
    /// The server holds no record for the session (or the proposal names
    /// none).
    Unregistered {
        /// Whether the REST server's own process carries the third-party
        /// grant marker (decision 22 / D7).
        server_under_third_party_grant: bool,
    },
}

/// The refusal id of an approved call of a session under a third-party grant
/// while no connector broker service binds it (platform TPWI connector hosts
/// rule 9).
pub const THIRD_PARTY_CALL_NOT_SENT: &str = "third_party_approved_call_not_sent";

/// The refusal id of an approved call whose session has no registered record,
/// on a REST server that itself runs under a third-party grant (platform TPWI
/// connector hosts rule 9, decision 22; DSC decision D7).
pub const UNREGISTERED_SESSION_NOT_SENT: &str = "unregistered_session_approved_call_not_sent";

/// Why an approved call is refused before anything is sent.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{reason} (refusal {id})")]
pub struct ApprovedCallRefusal {
    /// The refusal id ([`THIRD_PARTY_CALL_NOT_SENT`],
    /// [`UNREGISTERED_SESSION_NOT_SENT`]).
    pub id: &'static str,
    /// What was refused and under which rule.
    pub reason: String,
}

impl ApprovedCallSession {
    /// A session with no registered record, on a REST server that does not
    /// run under a third-party grant: the call proceeds as a trusted-local
    /// session's, as before M8 (decision 22 / D7).
    pub const fn unregistered_on_trusted_server() -> Self {
        Self::Unregistered {
            server_under_third_party_grant: false,
        }
    }

    /// Whether the call may run as a trusted-local session's call, with the
    /// launcher broker, as it did before M8: `None` when it may, else the
    /// refusal, which is decided before anything is started or sent.
    ///
    /// - A session whose record puts it under a third-party grant never binds
    ///   through the launcher broker. Its calls bind only through the
    ///   connector broker service (rule 9), which does not exist yet, so every
    ///   such call is refused ([`THIRD_PARTY_CALL_NOT_SENT`]). The launcher
    ///   broker is never a fallback.
    /// - A session with no record is refused only when the server itself runs
    ///   under a third-party grant ([`UNREGISTERED_SESSION_NOT_SENT`]); on a
    ///   trusted-local server it proceeds as a trusted-local session's call
    ///   (decision 22 / D7).
    pub fn launcher_broker_refusal(&self, connector: &str) -> Option<ApprovedCallRefusal> {
        match self {
            Self::Registered { record } if record.is_third_party() => Some(ApprovedCallRefusal {
                id: THIRD_PARTY_CALL_NOT_SENT,
                reason: format!(
                    "the approved call of connector '{connector}' was not sent: its session runs \
                     under a third-party grant, whose approved calls bind only through the \
                     connector broker service and never through the launcher broker \
                     (Third-Party-Web-Integration.md, connector hosts rule 9), and no connector \
                     broker service serves this server"
                ),
            }),
            Self::Registered { .. } => None,
            Self::Unregistered {
                server_under_third_party_grant: true,
            } => Some(ApprovedCallRefusal {
                id: UNREGISTERED_SESSION_NOT_SENT,
                reason: format!(
                    "the approved call of connector '{connector}' was not sent: this REST server \
                     runs under a third-party grant and its session has no registered connector \
                     record (Third-Party-Web-Integration.md, connector hosts rule 9 and decision \
                     22)"
                ),
            }),
            Self::Unregistered {
                server_under_third_party_grant: false,
            } => None,
        }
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
/// built-in Extension), for a session whose sandbox profile is `sandbox` and
/// whose connector record the server holds as `session`; `proposal_id` is the
/// approved proposal's, the call's idempotency key.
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
    session: ApprovedCallSession,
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
        session,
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
            ApprovedCallSession::unregistered_on_trusted_server(),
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
            plan_approved_call(
                "ledger",
                PROPOSAL,
                &manifest(&text),
                false,
                Default::default(),
                ApprovedCallSession::unregistered_on_trusted_server(),
            ),
            Err(ApprovedCallPlanError::NoStdioServer { connector }) if connector == "ledger"
        ));
    }

    #[test]
    fn a_call_is_keyed_only_by_a_proposal_id() {
        let manifest = manifest(LEDGER);
        for bad in ["", "prop_1", "prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B:x", "../x"] {
            assert!(
                matches!(
                    plan_approved_call(
                        "ledger",
                        bad,
                        &manifest,
                        false,
                        Default::default(),
                        ApprovedCallSession::unregistered_on_trusted_server(),
                    ),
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

    fn record(trust_class: SessionTrustClassId, grant: bool) -> SessionConnectorRecord {
        SessionConnectorRecord {
            trust_class,
            third_party_grant: grant,
            frozen_bindings: vec![ConnectorBindingSpec {
                connector: "ledger".to_string(),
                service: "ledger".to_string(),
                credential: "ledger-write-key".to_string(),
                manifest_hosts: Some(vec!["api.ledger.test".to_string()]),
                kind: crate::connector_binding::ConnectorBindingKind::ExecutorCredential,
            }],
        }
    }

    /// Platform TPWI connector hosts rule 9 and decision 22 (DSC D6/D7): a
    /// registered third-party session (by class or by marker) is refused
    /// naming rule 9; a registered trusted session is not; an unregistered
    /// session is refused only on a server under a third-party grant.
    #[test]
    fn only_a_trusted_session_may_use_the_launcher_broker() {
        use SessionTrustClassId::{ThirdPartyNoStore, TrustedLocal};
        for (class, grant) in [
            (ThirdPartyNoStore, true),
            (ThirdPartyNoStore, false),
            (TrustedLocal, true),
        ] {
            let session = ApprovedCallSession::Registered {
                record: record(class, grant),
            };
            let refusal = session
                .launcher_broker_refusal("ledger")
                .unwrap_or_else(|| panic!("{class:?}/{grant}: a third-party session's call ran"));
            assert_eq!(refusal.id, THIRD_PARTY_CALL_NOT_SENT);
            assert!(refusal.to_string().contains("rule 9"), "{refusal}");
            assert!(refusal.to_string().contains("not sent"), "{refusal}");
        }
        let trusted = ApprovedCallSession::Registered {
            record: record(TrustedLocal, false),
        };
        assert_eq!(trusted.launcher_broker_refusal("ledger"), None);
        assert_eq!(
            ApprovedCallSession::unregistered_on_trusted_server().launcher_broker_refusal("ledger"),
            None
        );
        let on_grant_server = ApprovedCallSession::Unregistered {
            server_under_third_party_grant: true,
        };
        let refusal = on_grant_server.launcher_broker_refusal("ledger").expect("refused");
        assert_eq!(refusal.id, UNREGISTERED_SESSION_NOT_SENT);
        assert!(refusal.to_string().contains("decision 22"), "{refusal}");
    }

    /// The plan file carries the session's record; one without it does not
    /// read as a trusted session's plan.
    #[test]
    fn the_plan_carries_the_session_record_and_requires_it() {
        let session = ApprovedCallSession::Registered {
            record: record(SessionTrustClassId::ThirdPartyNoStore, true),
        };
        let plan = plan_approved_call(
            "ledger",
            PROPOSAL,
            &manifest(LEDGER),
            false,
            ApprovedCallSandbox::default(),
            session.clone(),
        )
        .expect("planned");
        let mut wire = serde_json::to_value(&plan).expect("serializes");
        assert_eq!(wire["session"]["registration"], "registered");
        assert_eq!(
            wire["session"]["record"]["trust_class"],
            "third-party-no-store"
        );
        assert_eq!(
            wire["session"]["record"]["frozen_bindings"][0]["kind"],
            "executor_credential"
        );
        let back: ApprovedCallPlan = serde_json::from_value(wire.clone()).expect("reads back");
        assert_eq!(back.session, session);
        wire.as_object_mut().expect("an object").remove("session");
        assert!(serde_json::from_value::<ApprovedCallPlan>(wire).is_err());
        assert_eq!(
            SessionTrustClassId::from_id("third-party-no-store"),
            Some(SessionTrustClassId::ThirdPartyNoStore)
        );
        assert_eq!(SessionTrustClassId::from_id("trusted"), None);
        use ah_config_types::session_trust::SessionTrustClass;
        assert_eq!(
            SessionTrustClassId::TrustedLocal.id(),
            SessionTrustClass::TRUSTED_LOCAL_ID
        );
        assert_eq!(
            SessionTrustClassId::ThirdPartyNoStore.id(),
            SessionTrustClass::THIRD_PARTY_NO_STORE_ID
        );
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
            ApprovedCallSession::unregistered_on_trusted_server(),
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
                Default::default(),
                ApprovedCallSession::unregistered_on_trusted_server(),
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
            ApprovedCallSession::unregistered_on_trusted_server(),
        )
        .unwrap();
        assert!(plan.upstream_tools.is_empty());
        assert_eq!(
            plan.upstream_tool("ledger.refunds.create").unwrap(),
            "ledger.refunds.create"
        );
    }
}

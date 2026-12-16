// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `gate_schema = 1` manifest tables of a gated-executor Extension and
//! their validation (`specs/Department-SaaS-Connectors.md`, "Drop-In Gated
//! Executors" > "The manifest", validation rules 1 to 9).
//!
//! A gated executor maps the requests of a stock client (an HTTP route, a CLI
//! command, a wrapped MCP tool) to an **operation** of the connector's
//! `[connector_policy]`. A map entry carries no tier, amount, credential or
//! capability of its own: it can only say which operation a request is, so
//! `deny_unknown_fields` on every table is rule 5 and the checks here are the
//! rules that need two tables at once.
//!
//! The module is pure: it parses and validates, and the gate that enforces the
//! maps at run time lives in the broker and the gateway.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::schema::{
    ConnectorPolicy, ExtensionError, ExtensionManifest, SAAS_CONNECTOR_CATEGORY,
    validate_egress_host,
};

/// The category an Extension adds to `saas-connector` to carry the `gate_*`
/// tables. It is an addition, not a replacement.
pub const GATED_EXECUTOR_CATEGORY: &str = "gated-executor";
/// The one `gate_schema` revision this build understands.
pub const GATE_SCHEMA: u32 = 1;
/// Rule 7: the most routes an Extension may declare, so matching cost is bounded.
pub const MAX_GATE_ROUTES: usize = 2_000;
/// Rule 7: the most command entries.
pub const MAX_GATE_COMMANDS: usize = 500;
/// Rule 7: the most wrapped-tool entries.
pub const MAX_GATE_MCP_TOOLS: usize = 500;
/// Rule 7: the most `[[gate_graphql]]` tables (one per GraphQL endpoint).
pub const MAX_GATE_GRAPHQL: usize = 50;
/// Rule 7: the most root fields one `[[gate_graphql]]` table may map.
pub const MAX_GATE_GRAPHQL_FIELDS: usize = 500;
/// Rule 7: the most persisted queries one `[[gate_graphql]]` table may list.
pub const MAX_GATE_PERSISTED: usize = 2_000;
/// Rule 7: the most `[[gate_batches]]` tables (one per batch endpoint).
pub const MAX_GATE_BATCHES: usize = 50;
/// The most items a batch endpoint may carry in one request.
pub const MAX_BATCH_ITEMS: u32 = 100;

/// The seven risk tags of the Negotiated Access Standard ("The risk tag").
/// Policy and the approval screen key on the tag, not on the service's own
/// action name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RiskTag {
    /// Reads state and changes nothing.
    Read,
    /// Changes state in the service, with no money, message, publication or deletion in it.
    Write,
    /// Moves or commits money.
    Money,
    /// Sends a message outward (email, chat, SMS).
    Send,
    /// Publishes content others can see.
    Publish,
    /// Deletes or irreversibly removes something.
    Delete,
    /// Changes access, users, billing or settings of the account.
    Admin,
}

/// How a credential's placeholder is carried on the wire: `bearer`, `basic` or
/// a named header (`header:X-Api-Key`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CredentialAuth {
    /// `Authorization: Bearer <placeholder>`.
    Bearer,
    /// `Authorization: Basic` with the placeholder as user and an empty password.
    Basic,
    /// The placeholder in the named header alone.
    Header(String),
}

impl CredentialAuth {
    fn parse(text: &str) -> Result<Self, String> {
        match text {
            "bearer" => Ok(Self::Bearer),
            "basic" => Ok(Self::Basic),
            other => match other.strip_prefix("header:") {
                Some(name) if is_header_name(name) => Ok(Self::Header(name.to_string())),
                Some(name) => Err(format!(
                    "header name '{name}' is not a valid HTTP header name"
                )),
                None => Err(format!(
                    "auth '{other}' is not one of bearer, basic or header:<name>"
                )),
            },
        }
    }

    /// The manifest spelling.
    pub fn as_string(&self) -> String {
        match self {
            Self::Bearer => "bearer".to_string(),
            Self::Basic => "basic".to_string(),
            Self::Header(name) => format!("header:{name}"),
        }
    }
}

impl Serialize for CredentialAuth {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.as_string())
    }
}

impl<'de> Deserialize<'de> for CredentialAuth {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(serde::de::Error::custom)
    }
}

/// One method or a list of methods.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MethodSpec {
    /// A single method.
    One(String),
    /// Several methods.
    Many(Vec<String>),
}

impl MethodSpec {
    /// The methods, in manifest order.
    pub fn methods(&self) -> Vec<&str> {
        match self {
            Self::One(method) => vec![method.as_str()],
            Self::Many(methods) => methods.iter().map(String::as_str).collect(),
        }
    }
}

/// How `arguments.body` is built for a route.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BodyFormat {
    /// No body.
    #[default]
    None,
    /// A JSON body.
    Json,
    /// A URL-encoded form body.
    Form,
    /// A multipart body, held with its parts' names, types and digests.
    Multipart,
}

/// A query parameter that must be present, or equal a value, to select a route.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryMatch {
    /// Name the entry is referred to by.
    pub name: String,
    /// The value it must equal; absent, presence is enough.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub equals: Option<String>,
}

/// A JSON pointer and value that selects among routes sharing a path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BodyMatch {
    /// A JSON pointer into the body.
    pub pointer: String,
    /// The value it must equal; absent, presence is enough.
    pub equals: serde_json::Value,
}

/// The idempotency header a vendor honours and the value sent in it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateIdempotency {
    /// The HTTP header name.
    pub header: String,
    /// The value sent, with `{proposal_id}` substituted.
    #[serde(default = "default_idempotency_value")]
    pub value: String,
}

fn default_idempotency_value() -> String {
    "{proposal_id}".to_string()
}

/// The vendor-shaped body of a `428` pending response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatePending {
    /// The `Content-Type` of the answer.
    pub content_type: String,
    /// The answer body; `{message}` is replaced by the agent-facing sentence.
    pub body: String,
}

/// One `[[gate_routes]]` entry: an HTTP request shape mapped to an operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateRoute {
    /// One exact host of `allowed_egress_hosts`.
    pub host: String,
    /// The HTTP method, or the JSON pointer of the item's method in a batch item route.
    pub method: MethodSpec,
    /// Literal segments, `{name}`, `*` and a final `**`.
    pub path: String,
    /// Query parameters that must be present, or equal a value, to select the route.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub query: Vec<QueryMatch>,
    /// How `arguments.body` is built for this route.
    #[serde(default)]
    pub body_format: BodyFormat,
    /// Body members that select among routes sharing a path.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub body_match: Vec<BodyMatch>,
    /// Allows a non-safe method on a `read_only` operation (a search endpoint, a GraphQL query).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_via_post: bool,
    /// The route is a GraphQL endpoint.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub graphql: bool,
    /// A JSON pointer whose presence in a `2xx` answer makes it a failed effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_when: Option<String>,
    /// The operation of `[connector_policy]` this entry is; the tier, amount, credential and capability are the operation's.
    pub operation: String,
    /// The service's own name for the action (Path B).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// The required risk tag (Path B).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<RiskTag>,
    /// A template over the path captures, `query.<name>` and `body.<member>` naming the resource touched (Path B).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    /// The header the vendor honours for idempotency and its value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency: Option<GateIdempotency>,
    /// Headers kept in the replay besides `Content-Type` and `Accept`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forward_headers: Vec<String>,
    /// The vendor-shaped body of the `428` pending response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<GatePending>,
}

/// The kind of a GraphQL root field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GraphqlKind {
    /// A GraphQL query root field.
    Query,
    /// A GraphQL mutation root field.
    Mutation,
}

/// One root field of a GraphQL endpoint mapped to an operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphqlField {
    /// Whether the field is a query or a mutation.
    #[serde(rename = "type")]
    pub kind: GraphqlKind,
    /// The root field name.
    pub field: String,
    /// The operation of `[connector_policy]` this entry is; the tier, amount, credential and capability are the operation's.
    pub operation: String,
    /// The service's own name for the action (Path B).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// The required risk tag (Path B).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<RiskTag>,
    /// A template over the path captures, `query.<name>` and `body.<member>` naming the resource touched (Path B).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    /// The field's result cannot reach another resource, so a resource-scoped
    /// entry may match it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub closed: bool,
}

/// A persisted GraphQL query the table lists by hash.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistedQuery {
    /// The SHA-256 of the persisted query, in hex.
    pub sha256: String,
    /// The operation of `[connector_policy]` this entry is; the tier, amount, credential and capability are the operation's.
    pub operation: String,
    /// The service's own name for the action (Path B).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// The required risk tag (Path B).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<RiskTag>,
}

/// One `[[gate_graphql]]` entry: a GraphQL endpoint and its root-field map.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateGraphql {
    /// One exact host of `allowed_egress_hosts`; no wildcard.
    pub host: String,
    /// The path pattern (a batch item route: the JSON pointer of the item's path).
    pub path: String,
    /// The mapped root fields.
    pub fields: Vec<GraphqlField>,
    /// Persisted queries the table lists by hash.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub persisted: Vec<PersistedQuery>,
}

/// Where in a batch item its method, path and body live (JSON pointers).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchItemRoute {
    /// The HTTP method, or the JSON pointer of the item's method in a batch item route.
    #[serde(default = "default_item_method")]
    pub method: String,
    /// The path pattern (a batch item route: the JSON pointer of the item's path).
    #[serde(default = "default_item_path")]
    pub path: String,
    /// The answer body; `{message}` is replaced by the agent-facing sentence.
    #[serde(default = "default_item_body")]
    pub body: String,
}

fn default_item_method() -> String {
    "/method".to_string()
}
fn default_item_path() -> String {
    "/path".to_string()
}
fn default_item_body() -> String {
    "/body".to_string()
}

impl Default for BatchItemRoute {
    fn default() -> Self {
        Self {
            method: default_item_method(),
            path: default_item_path(),
            body: default_item_body(),
        }
    }
}

/// One `[[gate_batches]]` entry: an endpoint that carries several operations
/// in one request, each item classified like a request of its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateBatch {
    /// One exact host of `allowed_egress_hosts`; no wildcard.
    pub host: String,
    /// The path pattern (a batch item route: the JSON pointer of the item's path).
    pub path: String,
    /// A JSONPath to the array of items.
    pub items: String,
    /// Where in an item its method, path and body live.
    #[serde(default)]
    pub item_route: BatchItemRoute,
    /// The most items one request may carry (at most 100).
    pub max_items: u32,
}

/// How a CLI is dropped in: the real tool proxied, or a shim.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CliMode {
    /// Mode P: the real CLI under the HTTP gate.
    #[default]
    Proxy,
    /// Mode S: `ah-gate-shim` classifies the command line.
    Shim,
}

/// A flag every command of a CLI accepts, skipped by its arity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GlobalFlag {
    /// The flag, with its dashes.
    pub flag: String,
    /// How many values follow the flag.
    #[serde(default)]
    pub arity: u8,
    /// A flag that would carry another credential: the command is refused.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub forbidden: bool,
}

/// One `[[gate_clis]]` entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateCli {
    /// Name the entry is referred to by.
    pub name: String,
    /// Whether the real CLI is proxied or a shim classifies it.
    #[serde(default)]
    pub mode: CliMode,
    /// Mode P: the variables that carry the placeholder.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    /// Mode P: the trust-store variables the tool honours.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trust_env: Vec<String>,
    /// Flags every command accepts, skipped by arity.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub global_flags: Vec<GlobalFlag>,
    /// Mode S: the tool keeps no credential of its own, which the launch
    /// checks by giving it only the isolated home.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_local_credentials: bool,
}

/// One `[[gate_commands]]` entry: a command line of a mode-S CLI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateCommand {
    /// The `name` of the `[[gate_clis]]` entry the command belongs to.
    pub cli: String,
    /// The leading non-flag words.
    pub argv: Vec<String>,
    /// The operation of `[connector_policy]` this entry is; the tier, amount, credential and capability are the operation's.
    pub operation: String,
    /// The service's own name for the action (Path B).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// The required risk tag (Path B).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<RiskTag>,
    /// A template over the path captures, `query.<name>` and `body.<member>` naming the resource touched (Path B).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    /// The flags the command declares; any other is refused unless
    /// `allow_unknown_flags`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flags: Vec<String>,
    /// The flags and `@file` forms that name files, which the shim reads and sends.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_args: Vec<String>,
    /// Accept flags the command does not declare.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_unknown_flags: bool,
}

/// One `[[gate_mcp_tools]]` entry: an upstream MCP tool mapped to an operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateMcpTool {
    /// The `name` of a `[[mcp_servers]]` entry.
    pub server: String,
    /// The vendor's own tool name, which the agent keeps seeing.
    pub upstream: String,
    /// The operation of `[connector_policy]` this entry is; the tier, amount, credential and capability are the operation's.
    pub operation: String,
    /// The service's own name for the action (Path B).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// The required risk tag (Path B).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<RiskTag>,
    /// A template over the path captures, `query.<name>` and `body.<member>` naming the resource touched (Path B).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    /// The digest of this tool's name and input schema as the Extension's author classified it
    /// (`sha256:` and 64 lowercase hex digits; see `gate_mcp::tool_digest`). When the upstream's
    /// tool list drifts, a tool whose live digest differs is held back while the others keep
    /// working.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_digest: Option<String>,
}

/// How an operation is tiered in the connector's `[connector_policy]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tier {
    /// Listed in `read_only_tools`.
    ReadOnly,
    /// Listed in `write_gated_tools`; `has_amount` when the rule names an `amount_field`.
    WriteGated { has_amount: bool },
    /// Listed in `forbidden_tools`.
    Forbidden,
}

/// One map entry seen across all the tables, for the checks that do not care
/// which surface it came from.
struct Entry<'a> {
    /// How the entry is named in a refusal.
    label: String,
    /// The operation of `[connector_policy]` this entry is; the tier, amount, credential and capability are the operation's.
    operation: &'a str,
    /// The service's own name for the action (Path B).
    action: Option<&'a str>,
    /// The required risk tag (Path B).
    risk: Option<RiskTag>,
    /// The resource template, checked for syntax on every table.
    resource: Option<&'a str>,
}

fn is_header_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The tier of `operation` in `policy`, or `None` when no tier lists it. A
/// `"*"` in `forbidden_tools` forbids every operation the read tier does not
/// list (the policy rules then allow no write tier), so under it a map entry
/// for an unlisted operation is a deliberate refusal, not a typo.
fn tier_of(policy: &ConnectorPolicy, operation: &str) -> Option<Tier> {
    if policy.read_only_tools.iter().any(|entry| entry.tool == operation) {
        return Some(Tier::ReadOnly);
    }
    if let Some(rule) = policy.write_gated_tools.iter().find(|rule| rule.tool == operation) {
        return Some(Tier::WriteGated {
            has_amount: rule.amount_field.is_some(),
        });
    }
    if policy.forbidden_tools.iter().any(|tool| tool == operation || tool == "*") {
        return Some(Tier::Forbidden);
    }
    None
}

impl ExtensionManifest {
    /// Whether any `gate_*` table is declared.
    pub fn declares_gate_tables(&self) -> bool {
        !self.gate_routes.is_empty()
            || !self.gate_graphql.is_empty()
            || !self.gate_batches.is_empty()
            || !self.gate_clis.is_empty()
            || !self.gate_commands.is_empty()
            || !self.gate_mcp_tools.is_empty()
    }

    /// Validation rules 1 to 9 of "The manifest" for the `gate_*` tables and
    /// the credential fields they add (`auth`, `placeholder_shape`). Runs after
    /// the connector rules, so `[connector_policy]` is already known valid.
    pub(crate) fn validate_gate(&self) -> Result<(), ExtensionError> {
        let name = &self.name;
        let fail = |message: String| {
            Err(ExtensionError::Validation(format!(
                "extra '{name}': gate: {message}"
            )))
        };
        let gated = self.has_category(GATED_EXECUTOR_CATEGORY);
        let credential_fields = self
            .credentials
            .iter()
            .chain(&self.executor_credentials)
            .any(|c| c.auth.is_some() || c.placeholder_shape.is_some());

        // Rule 1: schema revision and categories.
        if !gated
            && (self.gate_schema.is_some() || self.declares_gate_tables() || credential_fields)
        {
            return fail(format!(
                "gate_* tables, `gate_schema`, `auth` and `placeholder_shape` require \
                 categories = [\"{SAAS_CONNECTOR_CATEGORY}\", \"{GATED_EXECUTOR_CATEGORY}\"]"
            ));
        }
        if !gated {
            return Ok(());
        }
        match self.gate_schema {
            Some(GATE_SCHEMA) => {}
            Some(other) => {
                return fail(format!(
                    "gate_schema = {other} is not supported (this build supports {GATE_SCHEMA})"
                ));
            }
            None => {
                return fail(format!(
                    "category '{GATED_EXECUTOR_CATEGORY}' requires `gate_schema = {GATE_SCHEMA}`"
                ));
            }
        }
        let Some(policy) = self
            .connector_policy
            .as_ref()
            .filter(|_| self.has_category(SAAS_CONNECTOR_CATEGORY))
        else {
            return fail(format!(
                "category '{GATED_EXECUTOR_CATEGORY}' is an addition to '{SAAS_CONNECTOR_CATEGORY}', \
                 which must also be listed (only a '{SAAS_CONNECTOR_CATEGORY}' declares \
                 [connector_policy], and the gate tables name its operations)"
            ));
        };

        // Rule 7: counts.
        for (table, count, max) in [
            ("gate_routes", self.gate_routes.len(), MAX_GATE_ROUTES),
            ("gate_commands", self.gate_commands.len(), MAX_GATE_COMMANDS),
            (
                "gate_mcp_tools",
                self.gate_mcp_tools.len(),
                MAX_GATE_MCP_TOOLS,
            ),
            ("gate_graphql", self.gate_graphql.len(), MAX_GATE_GRAPHQL),
            ("gate_batches", self.gate_batches.len(), MAX_GATE_BATCHES),
        ] {
            if count > max {
                return fail(format!(
                    "{table} has {count} entries, at most {max} are allowed so matching cost stays bounded"
                ));
            }
        }

        // Rules 2 and 3: every entry names a tiered operation; every host is exact and allowed.
        let mut entries: Vec<Entry<'_>> = Vec::new();
        let allowed: HashSet<&str> =
            policy.allowed_egress_hosts.iter().map(String::as_str).collect();
        let check_host = |table: &str, index: usize, host: &str| -> Result<(), ExtensionError> {
            if !allowed.contains(host) {
                return Err(ExtensionError::Validation(format!(
                    "extra '{name}': gate: {table}[{index}] host '{host}' is not a member of \
                     connector_policy.allowed_egress_hosts (an exact host, no wildcard)"
                )));
            }
            validate_egress_host(host).map_err(|reason| {
                ExtensionError::Validation(format!(
                    "extra '{name}': gate: {table}[{index}] host '{host}' {reason}"
                ))
            })
        };
        for (i, route) in self.gate_routes.iter().enumerate() {
            check_host("gate_routes", i, &route.host)?;
            entries.push(Entry {
                label: format!(
                    "gate_routes[{i}] ({} {})",
                    route.method.methods().join("|"),
                    route.path
                ),
                operation: &route.operation,
                action: route.action.as_deref(),
                risk: route.risk,
                resource: route.resource.as_deref(),
            });
        }
        for (i, graphql) in self.gate_graphql.iter().enumerate() {
            check_host("gate_graphql", i, &graphql.host)?;
            for (what, count, max) in [
                ("fields", graphql.fields.len(), MAX_GATE_GRAPHQL_FIELDS),
                (
                    "persisted queries",
                    graphql.persisted.len(),
                    MAX_GATE_PERSISTED,
                ),
            ] {
                if count > max {
                    return fail(format!(
                        "gate_graphql[{i}] lists {count} {what}, at most {max} are allowed so \
                         matching cost stays bounded"
                    ));
                }
            }
            if let Err(reason) = parse_path(&graphql.path) {
                return fail(format!(
                    "gate_graphql[{i}] path '{}' {reason}",
                    graphql.path
                ));
            }
            for field in &graphql.fields {
                entries.push(Entry {
                    label: format!("gate_graphql[{i}] field '{}'", field.field),
                    operation: &field.operation,
                    action: field.action.as_deref(),
                    risk: field.risk,
                    resource: field.resource.as_deref(),
                });
            }
            for persisted in &graphql.persisted {
                entries.push(Entry {
                    label: format!("gate_graphql[{i}] persisted query {}", persisted.sha256),
                    operation: &persisted.operation,
                    action: persisted.action.as_deref(),
                    risk: persisted.risk,
                    resource: None,
                });
                if persisted.sha256.len() != 64
                    || !persisted.sha256.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return fail(format!(
                        "gate_graphql[{i}] persisted sha256 '{}' is not 64 hex digits",
                        persisted.sha256
                    ));
                }
            }
        }
        for (i, batch) in self.gate_batches.iter().enumerate() {
            check_host("gate_batches", i, &batch.host)?;
            if let Err(reason) = parse_path(&batch.path) {
                return fail(format!("gate_batches[{i}] path '{}' {reason}", batch.path));
            }
            if !batch.items.starts_with('$') {
                return fail(format!(
                    "gate_batches[{i}] items '{}' is not a JSONPath (it starts with '$')",
                    batch.items
                ));
            }
            for (member, pointer) in [
                ("method", &batch.item_route.method),
                ("path", &batch.item_route.path),
                ("body", &batch.item_route.body),
            ] {
                if let Err(reason) = check_json_pointer(pointer) {
                    return fail(format!(
                        "gate_batches[{i}] item_route.{member} '{pointer}' {reason}"
                    ));
                }
            }
            if batch.max_items == 0 || batch.max_items > MAX_BATCH_ITEMS {
                return fail(format!(
                    "gate_batches[{i}] max_items = {} must be between 1 and {MAX_BATCH_ITEMS}",
                    batch.max_items
                ));
            }
        }
        let cli_modes: HashMap<&str, CliMode> =
            self.gate_clis.iter().map(|cli| (cli.name.as_str(), cli.mode)).collect();
        let mut seen_clis = HashSet::new();
        for cli in &self.gate_clis {
            if !seen_clis.insert(cli.name.as_str()) {
                return fail(format!("gate_clis declares '{}' more than once", cli.name));
            }
            if cli.mode == CliMode::Shim && !cli.no_local_credentials {
                return fail(format!(
                    "gate_clis '{}' is mode shim and must declare no_local_credentials = true: \
                     a tool that keeps credentials of its own can be run past the shim",
                    cli.name
                ));
            }
        }
        for (i, command) in self.gate_commands.iter().enumerate() {
            match cli_modes.get(command.cli.as_str()) {
                None => {
                    return fail(format!(
                        "gate_commands[{i}] names cli '{}', which no gate_clis entry declares",
                        command.cli
                    ));
                }
                Some(CliMode::Proxy) => {
                    return fail(format!(
                        "gate_commands[{i}] names cli '{}', which is proxied (mode P) and \
                         classified by the route map, not by command",
                        command.cli
                    ));
                }
                Some(CliMode::Shim) => {}
            }
            if command.argv.is_empty() {
                return fail(format!("gate_commands[{i}] has an empty argv"));
            }
            entries.push(Entry {
                label: format!(
                    "gate_commands[{i}] ({} {})",
                    command.cli,
                    command.argv.join(" ")
                ),
                operation: &command.operation,
                action: command.action.as_deref(),
                risk: command.risk,
                resource: command.resource.as_deref(),
            });
        }
        let servers: HashSet<&str> = self.mcp_servers.iter().map(|s| s.name.as_str()).collect();
        let wrapped: HashSet<&str> =
            self.gate_mcp_tools.iter().map(|t| t.server.as_str()).collect();
        for server in &self.mcp_servers {
            let Some(digest) = &server.tools_digest else {
                continue;
            };
            if !wrapped.contains(server.name.as_str()) {
                return fail(format!(
                    "mcp server '{}' sets tools_digest but no gate_mcp_tools entry names it, so \
                     it pins nothing",
                    server.name
                ));
            }
            if !crate::gate_mcp::is_tools_digest(digest) {
                return fail(format!(
                    "mcp server '{}' tools_digest '{digest}' is not `sha256:` and 64 lowercase hex digits",
                    server.name
                ));
            }
        }
        // One vendor tool maps to one operation: a second entry for the same tool would make
        // the lookup depend on entry order, so which operation (and tier) applies would be ambiguous.
        let mut mapped: HashSet<(&str, &str)> = HashSet::new();
        for (i, tool) in self.gate_mcp_tools.iter().enumerate() {
            if !mapped.insert((tool.server.as_str(), tool.upstream.as_str())) {
                return fail(format!(
                    "gate_mcp_tools[{i}] maps upstream tool '{}' of server '{}' a second time",
                    tool.upstream, tool.server
                ));
            }
            if !servers.contains(tool.server.as_str()) {
                return fail(format!(
                    "gate_mcp_tools[{i}] names server '{}', which no [[mcp_servers]] entry declares",
                    tool.server
                ));
            }
            if let Some(digest) = &tool.schema_digest {
                if !crate::gate_mcp::is_tools_digest(digest) {
                    return fail(format!(
                        "gate_mcp_tools[{i}] ({}: {}) schema_digest '{digest}' is not `sha256:` and 64 lowercase hex digits",
                        tool.server, tool.upstream
                    ));
                }
            }
            entries.push(Entry {
                label: format!("gate_mcp_tools[{i}] ({}: {})", tool.server, tool.upstream),
                operation: &tool.operation,
                action: tool.action.as_deref(),
                risk: tool.risk,
                resource: tool.resource.as_deref(),
            });
        }
        let mut tiers: HashMap<&str, Tier> = HashMap::new();
        for entry in &entries {
            match tier_of(policy, entry.operation) {
                Some(tier) => {
                    tiers.insert(entry.operation, tier);
                }
                None => {
                    return fail(format!(
                        "{} maps operation '{}', which no tier of [connector_policy] lists \
                         (read_only_tools, write_gated_tools or forbidden_tools)",
                        entry.label, entry.operation
                    ));
                }
            }
        }

        // A resource template is well formed on every table.
        for entry in &entries {
            if let Some(template) = entry.resource {
                if let Err(reason) = check_template_syntax(template) {
                    return fail(format!(
                        "{} resource template '{template}' {reason}",
                        entry.label
                    ));
                }
            }
        }

        // Rule 4: route shapes, ambiguity, read safety, multipart amounts.
        self.validate_gate_routes(&tiers)?;

        // Rule 6: credentials.
        for credential in self.credentials.iter().chain(&self.executor_credentials) {
            if credential.auth.is_none() {
                return fail(format!(
                    "credential '{}' of a '{GATED_EXECUTOR_CATEGORY}' must declare `auth` \
                     (bearer, basic or header:<name>)",
                    credential.name
                ));
            }
            if let Some(shape) = &credential.placeholder_shape {
                if shape.matches("{ref}").count() != 1 {
                    return fail(format!(
                        "credential '{}' placeholder_shape '{shape}' must contain exactly one `{{ref}}`",
                        credential.name
                    ));
                }
            }
        }
        let reads = tiers.values().any(|tier| *tier == Tier::ReadOnly);
        let writes = tiers.values().any(|tier| matches!(tier, Tier::WriteGated { .. }));
        if reads && self.credentials.is_empty() {
            return fail(
                "a mapped read operation needs a [[credentials]] entry for the session".to_string(),
            );
        }
        if writes && self.executor_credentials.is_empty() {
            return fail(
                "a mapped write operation needs an [[executor_credentials]] entry: only the \
                 executor of an approved call binds a write credential"
                    .to_string(),
            );
        }

        // Rule 8: risk tags.
        let path_b = entries.iter().any(|e| e.action.is_some() || e.risk.is_some());
        if path_b {
            for entry in &entries {
                let (Some(_), Some(risk)) = (entry.action, entry.risk) else {
                    let missing = if entry.risk.is_none() {
                        "a risk tag"
                    } else {
                        "an action"
                    };
                    return fail(format!(
                        "{} maps operation '{}' on a service that takes Path B and needs {missing} \
                         (`action` and `risk` are both required on every entry)",
                        entry.label, entry.operation
                    ));
                };
                match tiers[entry.operation] {
                    Tier::ReadOnly if risk != RiskTag::Read => {
                        return fail(format!(
                            "{} tags operation '{}' as {risk:?}, but the operation is read_only \
                             and must be tagged `read`",
                            entry.label, entry.operation
                        ));
                    }
                    Tier::WriteGated { .. } | Tier::Forbidden if risk == RiskTag::Read => {
                        return fail(format!(
                            "{} tags operation '{}' as `read`, but the operation is not read_only",
                            entry.label, entry.operation
                        ));
                    }
                    Tier::WriteGated { has_amount: true } if risk != RiskTag::Money => {
                        return fail(format!(
                            "{} tags operation '{}' as {risk:?}, but the operation has an \
                             amount_field and must be tagged `money`",
                            entry.label, entry.operation
                        ));
                    }
                    _ => {}
                }
            }
        }

        // Rule 9 and the template check: a resource template names a path capture,
        // `query.<name>` or `body.<member>`, never a multipart body.
        for (i, route) in self.gate_routes.iter().enumerate() {
            let Some(template) = &route.resource else {
                continue;
            };
            let captures = path_captures(&route.path);
            for placeholder in template_placeholders(template) {
                if placeholder.starts_with("body.") {
                    if route.body_format == BodyFormat::Multipart {
                        return fail(format!(
                            "gate_routes[{i}] ({}) maps operation '{}' with body_format multipart \
                             and a resource template that reads the body ({{{placeholder}}}): the \
                             gate and the vendor can disagree on the parts, so the route cannot \
                             take Path B and stays on the per-call hold",
                            route.path, route.operation
                        ));
                    }
                    if route.body_format == BodyFormat::None {
                        return fail(format!(
                            "gate_routes[{i}] ({}) resource template reads the body \
                             ({{{placeholder}}}) but the route declares no body_format",
                            route.path
                        ));
                    }
                } else if placeholder.starts_with("query.") {
                    // Any query parameter; the closed-map rule is enforced at run time.
                } else if !captures.contains(placeholder.as_str()) {
                    return fail(format!(
                        "gate_routes[{i}] ({}) resource template names {{{placeholder}}}, which \
                         is neither a path capture, `query.<name>` nor `body.<member>`",
                        route.path
                    ));
                }
            }
        }
        Ok(())
    }

    fn validate_gate_routes(&self, tiers: &HashMap<&str, Tier>) -> Result<(), ExtensionError> {
        let name = &self.name;
        let fail = |message: String| {
            Err(ExtensionError::Validation(format!(
                "extra '{name}': gate: {message}"
            )))
        };
        const METHODS: [&str; 7] = ["GET", "HEAD", "OPTIONS", "POST", "PUT", "PATCH", "DELETE"];
        let mut parsed: Vec<Vec<Segment>> = Vec::new();
        for (i, route) in self.gate_routes.iter().enumerate() {
            let methods = route.method.methods();
            if methods.is_empty() {
                return fail(format!("gate_routes[{i}] ({}) lists no method", route.path));
            }
            for method in &methods {
                if !METHODS.contains(method) {
                    return fail(format!(
                        "gate_routes[{i}] ({}) method '{method}' is not one of {}",
                        route.path,
                        METHODS.join(", ")
                    ));
                }
            }
            let segments = parse_path(&route.path).map_err(|reason| {
                ExtensionError::Validation(format!(
                    "extra '{name}': gate: gate_routes[{i}] path '{}' {reason}",
                    route.path
                ))
            })?;
            parsed.push(segments);
            for header in
                route.forward_headers.iter().chain(route.idempotency.iter().map(|i| &i.header))
            {
                if !is_header_name(header) {
                    return fail(format!(
                        "gate_routes[{i}] ({}) header '{header}' is not a valid HTTP header name",
                        route.path
                    ));
                }
            }
            if let Some(pending) = &route.pending {
                if pending.content_type.is_empty() {
                    return fail(format!(
                        "gate_routes[{i}] ({}) pending.content_type is empty",
                        route.path
                    ));
                }
            }
            let tier = tiers[route.operation.as_str()];
            let safe = methods.iter().all(|m| matches!(*m, "GET" | "HEAD" | "OPTIONS"));
            if tier == Tier::ReadOnly && !safe && !route.read_via_post {
                return fail(format!(
                    "gate_routes[{i}] ({} {}) maps the non-safe method to read_only operation \
                     '{}' and needs `read_via_post = true`",
                    methods.join("|"),
                    route.path,
                    route.operation
                ));
            }
            for selector in &route.body_match {
                if let Err(reason) = check_json_pointer(&selector.pointer) {
                    return fail(format!(
                        "gate_routes[{i}] ({}) body_match pointer '{}' {reason}",
                        route.path, selector.pointer
                    ));
                }
            }
            if let Some(pointer) = &route.failure_when {
                if let Err(reason) = check_json_pointer(pointer) {
                    return fail(format!(
                        "gate_routes[{i}] ({}) failure_when '{pointer}' {reason}",
                        route.path
                    ));
                }
            }
            if !route.body_match.is_empty()
                && matches!(route.body_format, BodyFormat::Multipart | BodyFormat::None)
            {
                return fail(format!(
                    "gate_routes[{i}] ({}) selects by body_match but declares body_format {}: \
                     the gate and the vendor can disagree on the parts of a multipart body, and \
                     a route with no body has no member to read",
                    route.path,
                    if route.body_format == BodyFormat::None {
                        "none"
                    } else {
                        "multipart"
                    }
                ));
            }
            if route.body_format == BodyFormat::Multipart
                && matches!(tier, Tier::WriteGated { has_amount: true })
            {
                return fail(format!(
                    "gate_routes[{i}] ({}) is multipart and names operation '{}', which \
                     declares an amount_field: a multipart body cannot be read for an amount",
                    route.path, route.operation
                ));
            }
        }
        // Ambiguity: equal specificity, overlapping methods and paths, selectors that can both match.
        for (i, a) in self.gate_routes.iter().enumerate() {
            for (j, b) in self.gate_routes.iter().enumerate().skip(i + 1) {
                if a.host != b.host
                    || !a.method.methods().iter().any(|m| b.method.methods().contains(m))
                    || !paths_overlap(&parsed[i], &parsed[j])
                    || strictly_more_specific(&parsed[i], &parsed[j])
                    || strictly_more_specific(&parsed[j], &parsed[i])
                    || !selectors_compatible(a, b)
                {
                    continue;
                }
                return fail(format!(
                    "gate_routes[{i}] ({}) and gate_routes[{j}] ({}) are ambiguous: they can match \
                     one request and neither is at least as specific in every segment and \
                     more specific in one",
                    a.path, b.path
                ));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Segment {
    /// An exact segment.
    Literal(String),
    /// `{name}`: one segment, captured.
    Capture(String),
    /// `*`: one segment.
    Star,
    /// `**`: the rest of the path, last only.
    Rest,
}

fn parse_path(path: &str) -> Result<Vec<Segment>, String> {
    let Some(rest) = path.strip_prefix('/') else {
        return Err("must start with '/'".to_string());
    };
    if rest.is_empty() {
        return Ok(Vec::new());
    }
    let parts: Vec<&str> = rest.split('/').collect();
    let mut segments = Vec::new();
    let mut names = HashSet::new();
    for (index, part) in parts.iter().enumerate() {
        let segment = match *part {
            "" => return Err("has an empty segment".to_string()),
            "*" => Segment::Star,
            "**" if index + 1 == parts.len() => Segment::Rest,
            "**" => return Err("uses `**` before its last segment".to_string()),
            capture if capture.starts_with('{') && capture.ends_with('}') => {
                let name = &capture[1..capture.len() - 1];
                if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                {
                    return Err(format!("capture '{capture}' is not a name"));
                }
                if !names.insert(name.to_string()) {
                    return Err(format!("captures '{name}' twice"));
                }
                Segment::Capture(name.to_string())
            }
            literal
                if literal.contains(['{', '}', '*', '%', '\\'])
                    || literal == "."
                    || literal == ".." =>
            {
                return Err(format!(
                    "segment '{literal}' is not a literal, a capture, `*` or `**`"
                ));
            }
            literal => Segment::Literal(literal.to_string()),
        };
        segments.push(segment);
    }
    Ok(segments)
}

/// The rank of the segment at `index`: a literal beats `{name}`, which beats
/// `*`, which beats `**`. Past the end of a pattern that ends in `**` the rank
/// is that of `**`.
fn rank_at(segments: &[Segment], index: usize) -> u8 {
    match segments.get(index) {
        Some(Segment::Literal(_)) => 3,
        Some(Segment::Capture(_)) => 2,
        Some(Segment::Star) => 1,
        Some(Segment::Rest) | None => 0,
    }
}

/// Whether `a` wins over `b` on every request both match: at least as specific
/// in every segment and more specific in one. Two patterns that are equal, or
/// more specific in different positions (`/{a}/x` and `/y/{b}`), have no
/// defined winner and are ambiguous when they overlap.
fn strictly_more_specific(a: &[Segment], b: &[Segment]) -> bool {
    let len = a.len().max(b.len());
    let mut more = false;
    for index in 0..len {
        let (x, y) = (rank_at(a, index), rank_at(b, index));
        if x < y {
            return false;
        }
        more |= x > y;
    }
    more
}

/// Whether some request path can match both patterns.
fn paths_overlap(a: &[Segment], b: &[Segment]) -> bool {
    let mut i = 0;
    loop {
        match (a.get(i), b.get(i)) {
            (None, None) => return true,
            (Some(Segment::Rest), _) => return b.len() >= i,
            (_, Some(Segment::Rest)) => return a.len() >= i,
            (Some(Segment::Literal(x)), Some(Segment::Literal(y))) if x != y => return false,
            (Some(_), Some(_)) => i += 1,
            _ => return false,
        }
    }
}

/// Two routes can both match one request unless a query parameter or a body
/// member they both test has different required values.
fn selectors_compatible(a: &GateRoute, b: &GateRoute) -> bool {
    let query: BTreeMap<&str, Option<&str>> =
        a.query.iter().map(|q| (q.name.as_str(), q.equals.as_deref())).collect();
    for other in &b.query {
        if let Some(Some(value)) = query.get(other.name.as_str()) {
            if let Some(theirs) = &other.equals {
                if theirs != value {
                    return false;
                }
            }
        }
    }
    for x in &a.body_match {
        for y in &b.body_match {
            if x.pointer == y.pointer && x.equals != y.equals {
                return false;
            }
        }
    }
    true
}

fn path_captures(path: &str) -> HashSet<String> {
    parse_path(path)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|segment| match segment {
            Segment::Capture(name) => Some(name),
            _ => None,
        })
        .collect()
}

/// The `{...}` placeholders of a resource template.
fn template_placeholders(template: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('}') else { break };
        found.push(after[..end].to_string());
        rest = &after[end + 1..];
    }
    found
}

/// Whether `template` is well formed: every `{` closes with a non-empty name
/// and no `}` stands alone. A template that is not is refused at load, so a
/// typo cannot silently widen or empty the resource a scope entry compares.
fn check_template_syntax(template: &str) -> Result<(), String> {
    let mut rest = template;
    while let Some(position) = rest.find(['{', '}']) {
        if rest.as_bytes()[position] == b'}' {
            return Err("has a '}' with no '{'".to_string());
        }
        let after = &rest[position + 1..];
        let Some(end) = after.find('}') else {
            return Err("has a '{' that is never closed".to_string());
        };
        let name = &after[..end];
        if name.is_empty() || name.contains('{') {
            return Err("has an empty or nested placeholder".to_string());
        }
        rest = &after[end + 1..];
    }
    Ok(())
}

/// Whether `pointer` is a JSON pointer ([RFC 6901](https://www.rfc-editor.org/rfc/rfc6901)):
/// empty (the whole document) or starting with `/`.
fn check_json_pointer(pointer: &str) -> Result<(), String> {
    if pointer.is_empty() || pointer.starts_with('/') {
        Ok(())
    } else {
        Err("is not a JSON pointer (it starts with '/')".to_string())
    }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The connector server framework of the Department SaaS Connectors
//! (`specs/Department-SaaS-Connectors.md` § The connector server, milestone
//! M4).
//!
//! Every built-in connector Extension declares the same stdio MCP server,
//! `ah-mcp-connector <connector> --mode <access_mode>`
//! (§ Extension Manifest Schema). This crate is that binary's library:
//!
//! - [`server`]: a Model Context Protocol server over stdio — JSON-RPC 2.0, one
//!   message per line
//!   (<https://modelcontextprotocol.io/specification/2025-06-18/basic/transports#stdio>)
//!   — answering `initialize`, `ping`, `tools/list` (each tool with its input
//!   schema) and `tools/call`, and answering malformed input with the JSON-RPC
//!   error codes (<https://www.jsonrpc.org/specification#error_object>) rather
//!   than stopping.
//! - [`handler`]: the [`ConnectorHandler`] trait a connector implements. It
//!   knows nothing of the transport, so a handler can be driven in process
//!   ([`McpServer::handle_line`]) as well as over stdio.
//! - [`http`]: the HTTP client a handler calls its SaaS API with. It honours
//!   `HTTPS_PROXY` and an extra CA bundle (`SSL_CERT_FILE`), never follows a
//!   redirect, and only ever addresses the connector's fixed production
//!   origin, so a per-session egress broker can sit in front of it
//!   (milestone M7c) and nothing a workspace configures can send a credential
//!   anywhere else.
//! - [`cli`]: the binary's argument parsing and entry point, as a library
//!   function that returns errors instead of exiting.
//! - [`connectors`]: the built-in Finance & Billing connectors (M4: `stripe`,
//!   `quickbooks`, `xero`, `mercury-brex`) and Marketing & CRM connectors
//!   (M5: `hubspot`, `salesforce`, `google-analytics`, `cms-social`), and
//!   Legal & Knowledge connectors (M6: `google-workspace`, `notion`,
//!   `docusign-pandadoc`).
//!
//! The Connector Tool Gateway (`ah extensions connector-gateway`) stays the
//! consent boundary in front of this server: tool tiers are enforced there,
//! not here. A write tool runs only as the execution of an approved proposal
//! ([`approved`]): in the process the server's approved-call executor starts
//! with [`approved::APPROVED_CALL_ENV`], for the one call that carries the same
//! key.
//!
//! With the `test-hooks` feature (enabled only by this crate's own tests) the
//! crate also provides [`test_support`]: an API base-URL override, a
//! fixture-replay HTTP mock server, a TLS-intercepting proxy fixture standing
//! in for the egress broker, and a `fixture` connector the binary then serves.

#![deny(missing_docs)]

pub mod approved;
pub mod cli;
pub mod connectors;
pub mod handler;
pub mod http;
pub mod jsonrpc;
pub mod registry;
pub mod server;

#[cfg(feature = "test-hooks")]
pub mod test_support;

pub use approved::{APPROVED_CALL_ENV, ApprovedCall, IDEMPOTENCY_META_KEY};
pub use handler::{AccessMode, ConnectorHandler, ToolCall, ToolDefinition, ToolError, ToolOutput};
pub use http::{
    ApiBase, HttpClientConfig, HttpConfigError, HttpError, JsonResponse, SaasHttpClient,
};
pub use server::{MAX_MESSAGE_BYTES, McpServer, SUPPORTED_PROTOCOL_VERSIONS, ServeError};

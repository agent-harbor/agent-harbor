// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The built-in Finance & Billing connectors (milestone M4 of
//! `milestones/2026-10-22-Department-SaaS-Connectors.milestones.org`,
//! `specs/Department-SaaS-Connectors.md` § Catalog, "Finance & Billing
//! Connectors"), one module per connector:
//!
//! | Module           | Served as      | Extension               | API base                               |
//! | ---------------- | -------------- | ----------------------- | -------------------------------------- |
//! | [`stripe`]       | `stripe`       | `stripe-finance`        | `https://api.stripe.com`               |
//! | [`quickbooks`]   | `quickbooks`   | `quickbooks-accounting` | `https://quickbooks.api.intuit.com/v3` |
//! | [`xero`]         | `xero`         | `xero-accounting`       | `https://api.xero.com`                 |
//! | [`mercury_brex`] | `mercury-brex` | `mercury-brex-treasury` | Mercury and Brex (two bases)           |
//!
//! What every finance connector shares (`specs/Department-SaaS-Connectors.md`
//! § Finance connector handlers):
//!
//! - **Read tools** call the provider's documented read endpoints and return
//!   MCP content: the provider's objects **normalised** into the finance
//!   record shapes of [`normalize`] (each record carrying the provider's own
//!   id as `source_id`, so an ingested figure traces to its source object),
//!   plus the page cursor to continue from. The server writes no file; the
//!   connector's skill tells the agent where in `departments/finance/` the
//!   records go.
//! - **Write tools** (refunds, credit notes, journal entries, draft bills …)
//!   exist as transport-independent functions (`create_refund`,
//!   `create_journal_entry`, …) that an approved proposal's executor can call
//!   with the proposal id as the idempotency key. Over stdio the server lists
//!   them in `write-gated` mode (so the Connector Tool Gateway can advertise
//!   and hold them) but **never executes one**: a `tools/call` of a write tool
//!   is a tool error. Executing an approved call is the gateway's executor's
//!   job, and which transport carries it is an open operator decision (I).
//! - In `read-only` mode the write tools are not listed at all.
//! - A credential comes from the environment variable the connector's
//!   manifest injects it as (`[[credentials]] inject_as`), and is sent only as
//!   a bearer header value (§ The connector server, outbound HTTP rule 4). A
//!   missing credential is a tool error, not a startup failure, so
//!   `tools/list` works without one.
//! - Money a write tool moves is **USD**, because the spend envelope it is
//!   approved against is a USD amount (`amount_field = "$.amount_usd"` /
//!   `"$.total_usd"`): each write function states the currency to the provider
//!   or checks it first, and refuses anything else.

pub mod mercury_brex;
pub mod normalize;
pub mod quickbooks;
pub mod stripe;
pub(crate) mod support;
pub mod xero;

pub use support::BearerCredential;

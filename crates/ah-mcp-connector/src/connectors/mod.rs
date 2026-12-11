// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The built-in connectors, one module per connector: the Finance & Billing
//! connectors (milestone M4 of
//! `milestones/2026-10-22-Department-SaaS-Connectors.milestones.org`,
//! `specs/Department-SaaS-Connectors.md` § Catalog, "Finance & Billing
//! Connectors"):
//!
//! | Module           | Served as      | Extension               | API base                               |
//! | ---------------- | -------------- | ----------------------- | -------------------------------------- |
//! | [`stripe`]       | `stripe`       | `stripe-finance`        | `https://api.stripe.com`               |
//! | [`quickbooks`]   | `quickbooks`   | `quickbooks-accounting` | `https://quickbooks.api.intuit.com/v3` |
//! | [`xero`]         | `xero`         | `xero-accounting`       | `https://api.xero.com`                 |
//! | [`mercury_brex`] | `mercury-brex` | `mercury-brex-treasury` | Mercury and Brex (two bases)           |
//!
//! and the Marketing, Growth & CRM connectors (M5, § Marketing and CRM
//! connector handlers):
//!
//! | Module               | Served as          | Extension                         | API base                                              |
//! | -------------------- | ------------------ | --------------------------------- | ----------------------------------------------------- |
//! | [`hubspot`]          | `hubspot`          | `hubspot-crm`                     | `https://api.hubapi.com`                              |
//! | [`salesforce`]       | `salesforce`       | `salesforce-crm`                  | none yet (per-tenant host, pending the host template) |
//! | [`google_analytics`] | `google-analytics` | `google-analytics-search-console` | GA4 Data API and Search Console (two bases)           |
//! | [`cms_social`]       | `cms-social`       | `cms-social-publisher`            | WordPress.com, Webflow, X, LinkedIn (four bases)      |
//!
//! and the Legal, Ops & Knowledge connectors (M6, § Legal and knowledge
//! connector handlers):
//!
//! | Module                | Served as           | Extension                 | API base                                               |
//! | --------------------- | ------------------- | ------------------------- | ------------------------------------------------------ |
//! | [`google_workspace`]  | `google-workspace`  | `google-workspace-docs`   | Drive, Docs and Sheets (three bases)                   |
//! | [`notion`]            | `notion`            | `notion-knowledge`        | `https://api.notion.com`                               |
//! | [`docusign_pandadoc`] | `docusign-pandadoc` | `docusign-pandadoc-legal` | `https://api.pandadoc.com`; DocuSign none yet (tenant) |
//!
//! The legal and knowledge connectors render documents as Markdown
//! ([`markdown`]) and diff contracts against a playbook
//! ([`contract_clauses`]). Their write tools follow the marketing rules
//! below (no money moved, no idempotency key taken), each under the
//! capability its rule names (§ Legal and knowledge connector handlers,
//! "Write tools"). `notion` has its write tier (`knowledge.write`, M6 S1),
//! and `docusign-pandadoc` its PandaDoc writes (`contracts.draft` and
//! `contracts.send`, M6 S2) and its DocuSign writes (the same capabilities,
//! M6 S3a; an approved one sends nothing until the per-tenant host template
//! gives DocuSign an API base); the Google Workspace write tool is in no tier
//! until its slice is built, so no handler lists it in any mode.
//!
//! The marketing and CRM connectors follow the finance rules below, except
//! that their write tools route to `publication.approve` and move no money,
//! and that their providers take no idempotency key (the key is returned with
//! each write result; see [`support::JsonApi`] and each module's
//! `IDEMPOTENT_WRITE_TOOLS`).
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
//! - [`quickbooks`] has no read tier: the session holds no QuickBooks
//!   credential (operator option 4), so its reads are write-gated too and run
//!   only as an approved execution, like its writes.
//! - [`cms_social`] serves its WordPress.com read the same way: the session
//!   holds no WordPress.com credential (operator option 2), so
//!   `wordpress.posts.list` is write-gated, listed only in `write-gated` mode
//!   and run only as an approved execution; its other reads are a read tier.
//! - A credential comes from the environment variable the connector's
//!   manifest injects it as (`[[credentials]] inject_as`), and is sent only as
//!   a bearer header value (§ The connector server, outbound HTTP rule 4). A
//!   missing credential is a tool error, not a startup failure, so
//!   `tools/list` works without one.
//! - Money a write tool moves is **USD**, because the spend envelope it is
//!   approved against is a USD amount (`amount_field = "$.amount_usd"` /
//!   `"$.total_usd"`): each write function states the currency to the provider
//!   or checks it first, and refuses anything else.

pub mod cms_social;
pub mod contract_clauses;
pub mod docusign_pandadoc;
pub mod google_analytics;
pub mod google_workspace;
pub mod hubspot;
pub(crate) mod markdown;
pub mod mercury_brex;
pub mod normalize;
pub mod notion;
pub mod quickbooks;
pub mod salesforce;
pub mod stripe;
pub(crate) mod support;
pub mod xero;

pub use support::{BearerCredential, JsonApi};

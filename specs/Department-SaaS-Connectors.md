---
title: Pre-Built Department SaaS Connectors and Extension Presets
status: Draft
last_updated: 2026-11-05
---

# Pre-Built Department SaaS Connectors and Extension Presets

<!-- cspell:words docusign pandadoc quickbooks xero hubspot brex intuit soql webflow bluesky ga4 redline redlines battlecards unreviewed exfiltrated iban msas payables BANKTRANSACTION itin firstname lastname -->

> **Status:** ☐ Proposed. Composes [Extensions](Extensions.md),
> [Workspace Templates](Workspace-Templates.md),
> [Organizational Context](Organizational-Context.md),
> [Credentials Management](Credentials-Management.md),
> [Outbound Secret Shielding](Outbound-Secret-Shielding.md), and
> [Trigger Bindings](Trigger-Bindings.md).
> Tracked in [2026-10-22-Department-SaaS-Connectors.milestones.org](../milestones/2026-10-22-Department-SaaS-Connectors.milestones.org).

## Summary

For one human to own an entire non-engineering department — **Finance &
Billing**, **Marketing, Growth & CRM**, or **Legal, Ops & Knowledge** — agents
must connect to the external systems of record where revenue, bank ledgers,
customer pipelines, search analytics, and legal contracts live. Connecting an AI
agent directly to production SaaS APIs with raw read-write credentials, however,
creates two unacceptable risks:

1. **Unapproved External Mutations:** A hallucinating or prompt-injected agent
   could issue a Stripe refund, post an unbalanced QuickBooks journal entry,
   publish an unreviewed social post, or send a binding DocuSign MSA without
   human sign-off.
2. **Credential & PII Exfiltration:** Raw OAuth tokens, bank account numbers,
   customer PII, or confidential contract terms could leak into third-party LLM
   provider logs or be exfiltrated by adversarial inbound content.

This specification defines **Pre-Built Department SaaS Connectors**: turnkey
[Extensions](Extensions.md) (`categories = ["saas-connector", "department-preset"]`)
shipped in `ah-lib/extensions/` and activated via `--with <connector>`. Each
connector bundles:

- an MCP server (`[[mcp_servers]]`) and domain skills (`[[skills]]`) integrated
  with [Accounting-Operations](../ah-lib/skills/Accounting-Operations.md) and
  [Marketing-Operations](../ah-lib/skills/Marketing-Operations.md);
- vault-backed OAuth2 / API credential acquisition (`ah credentials add --service
<service>`);
- destination-locked egress brokering and reversible PII/secret tokenization
  ([Outbound Secret Shielding](Outbound-Secret-Shielding.md));
- a structural **Read-Only Default vs. Write-Gated Consent Boundary** enforced by
  the Tool Gateway and routed through `[org.escalation]` (`spend.approve`,
  `publication.approve`, `legal.approve`); and
- authenticated webhook and polling [Trigger Bindings](Trigger-Bindings.md) that
  wake department workflows on external SaaS events.

## Goals [status:proposed]

- Ship 11 turnkey non-engineering SaaS connectors in `ah-lib/extensions/` across
  **Finance & Billing**, **Marketing, Growth & CRM**, and **Legal, Ops &
  Knowledge**, plus department preset bundles (`--with finance-suite`,
  `--with marketing-suite`, `--with legal-suite`).
- Support ergonomic `--with <connector>` selection on `ah agent start`,
  `ah claude`, `ah codex`, `ah task create`, and
  `ah workspace init --template <name> --with <connector>`.
- Seal all SaaS API keys, bearer tokens, and OAuth2 refresh tokens inside the
  encrypted vault (`crates/ah-vault`), refreshing short-lived access tokens
  out-of-process in `crates/ah-credential-broker` so agent sandboxes never hold
  long-lived credentials in cleartext.
- Enforce a structural **Read-Only vs. Write-Gated Tool Policy** (`[connector_policy]`):
  read/ingest tools execute immediately to populate workspace artifacts, whereas
  any mutating or outward-facing tool call is intercepted and converted into a
  durable **Approval Proposal** gated by `OrgContext::escalation_chain`.
- Protect financial identifiers (IBANs, routing numbers, taxpayer ids, live
  Stripe keys), customer CRM contact PII and counterparty signatories with the
  built-in [Outbound Secret Shielding](Outbound-Secret-Shielding.md) patterns,
  and every connector credential with destination-locked TLS egress rules. The
  patterns' coverage boundaries (for example non-IBAN account numbers and
  contract dollar figures are not covered) are stated in
  [Outbound Secret Shielding for Department Data](#outbound-secret-shielding-for-department-data).
- Provide pre-built HMAC-verified webhook and cursor-polled trigger adapters
  ([Trigger Bindings](Trigger-Bindings.md)) for Stripe, QuickBooks, Xero,
  HubSpot, Salesforce, Google Search Console, and DocuSign/PandaDoc.

## Non-Goals

- Replacing the workspace's versioned textual artifacts with SaaS state. External
  SaaS tools are **sources of truth for external events and execution targets for
  approved actions**, while analysis, ledgers, battlecards, and redlines are
  always materialized as durable text files under `departments/<dept>/` and
  `specs/`.
- Granting agents direct payment-initiation or wire-transfer authority on bank
  treasury connectors (`mercury-brex-treasury` is strictly read-only at the
  protocol floor).

## Architecture

```text
┌──────────────────────────────────────────────────────────────────────────────┐
│ Agent Session (Sandboxed Worker or Scheduled Department Run)                 │
│   Launched with: ah claude --with stripe-finance --with docusign-pandadoc    │
└───────────────┬──────────────────────────────────────────────┬───────────────┘
                │ 1. LLM Traffic                               │ 2. MCP Tool Call
                ▼                                              ▼
┌───────────────────────────────────────────┐  ┌───────────────────────────────┐
│ Active Proxy & Outbound Secret Shielding  │  │ Connector Tool Gateway        │
│ • Tokenizes bank acct #, EIN/SSN, PII,    │  │ • Inspects [connector_policy] │
│   and contract dollar figures before LLM  │  │ • Read tool? ──► Execute      │
│ • Rehydrates only in trusted sessions     │  │ • Write tool? ──► Intercept & │
└───────────────────────────────────────────┘  │   emit Approval Proposal      │
                                               └───────┬───────────────┬───────┘
                                                       │ Read          │ Write Proposal
                                                       │ (Allowed)     ▼
                                                       │      ┌────────────────────────┐
                                                       │      │ OrgContext Escalation  │
                                                       │      │ • spend.approve        │
                                                       │      │ • publication.approve  │
                                                       │      │ • legal.approve        │
                                                       │      └────────┬───────────────┘
                                                       │               │ Approved!
                                                       ▼               ▼
                                               ┌───────────────────────────────┐
                                               │ Out-of-Process Egress Broker  │
                                               │ (crates/ah-credential-broker) │
                                               │ • Unseals DEK from ah-vault   │
                                               │ • Refreshes OAuth2 token      │
                                               │ • Enforces destination host   │
                                               │   allowlist (api.stripe.com)  │
                                               └───────────────┬───────────────┘
                                                               │ HTTPS
                                                               ▼
                                               ┌───────────────────────────────┐
                                               │ External SaaS API / Webhooks  │
                                               └───────────────────────────────┘
```

### Extension Manifest Schema (`[connector_policy]` & `[[trigger_adapters]]`)

Each SaaS connector is a standard Extension in `ah-lib/extensions/<name>/extension.toml`
declaring `categories = ["saas-connector"]` (or `["department-preset"]` for
multi-connector bundles). `crates/ah-extensions/src/schema.rs` extends
`ExtraManifest` with `[connector_policy]` and `[[trigger_adapters]]`:

```toml
name = "stripe-finance"
version = "1.0.0"
title = "Stripe Finance & Billing Connector"
description = "Read-only Stripe ledger, subscriptions, MRR/churn telemetry, and write-gated refund/credit-note proposals."
readme = "README.md"
categories = ["saas-connector"]

[[skills]]
path = "skills/stripe-reconciliation.md"

[[mcp_servers]]
name = "stripe"
type = "stdio"
command = "ah-mcp-connector"
args = ["stripe", "--mode", "${options.access_mode}"]

[[credentials]]
name = "stripe-restricted-key"
kind = "api_key"
scopes = ["charges:read", "invoices:read", "subscriptions:read", "balance_transactions:read"]
inject_as = { env = "STRIPE_API_KEY" }

[[options]]
key = "access_mode"
type = "enum"
enum = ["read-only", "write-gated"]
default = "write-gated"
label = "Connector access policy mode"

[[options]]
key = "artifact_inbox_dir"
type = "string"
default = "departments/finance/inbox/stripe"
label = "Workspace directory for ingested Stripe statements and dispute artifacts"

[connector_policy]
department = "finance"
allowed_egress_hosts = ["api.stripe.com", "files.stripe.com"]
shield_patterns = ["stripe_live_key", "iban", "routing_number", "crm_contact_pii"]
read_only_tools = [
  "stripe.balance.get",
  "stripe.balance_transactions.list",
  "stripe.customers.get",
  "stripe.invoices.list",
  "stripe.invoices.get",
  "stripe.subscriptions.list",
  "stripe.disputes.list",
  "stripe.events.list",
]
write_gated_tools = [
  { tool = "stripe.refunds.create", approval_category = "spend.approve", amount_field = "$.amount_usd", artifact_dir = "departments/finance/outbox/refunds" },
  { tool = "stripe.credit_notes.create", approval_category = "spend.approve", amount_field = "$.amount_usd", artifact_dir = "departments/finance/outbox/credit-notes" },
  { tool = "stripe.disputes.submit_evidence", approval_category = "spend.approve", artifact_dir = "departments/finance/outbox/disputes" },
]
forbidden_tools = [
  "stripe.payouts.create",
  "stripe.transfers.create",
  "stripe.accounts.delete",
]

[[trigger_adapters]]
id = "stripe-webhook"
source = "http-webhook"
signature_header = "Stripe-Signature"
signature_scheme = "stripe-v1-hmac-sha256"
events = [
  "invoice.payment_failed",
  "charge.dispute.created",
  "customer.subscription.deleted",
  "radar.early_fraud_warning.created",
]
default_workflow = "finance-dispute-and-dunning-triage"

[requires]
mcp = true
skills = true
credentials = true
```

### The connector server (`ah-mcp-connector`)

> **Status (M4, agent-proposed, pending human approval):** ✓ the framework;
> ✓ the four finance connectors (`stripe`, `quickbooks`, `xero`,
> `mercury-brex`, § Finance connector handlers); ✓ the four marketing and
> CRM connectors (`hubspot`, `salesforce`, `google-analytics`, `cms-social`,
> M5, § Marketing and CRM connector handlers); ✓ the three legal and
> knowledge connectors (`google-workspace`, `notion`, `docusign-pandadoc`,
> M6, § Legal and knowledge connector handlers).

Every built-in connector declares the same stdio MCP server,
`ah-mcp-connector <connector> --mode <access_mode>`, as in the manifest above.
It is one binary, built from the crate `crates/ah-mcp-connector`, that hosts
every built-in connector's handler and selects one by its first argument. Its
behaviour is shared by every connector:

- **Command line.** The grammar is exactly
  `<connector> --mode <read-only|write-gated>` (or `--mode=<value>`). Any
  other argument, a repeated `--mode`, or another mode value is a usage error
  (exit status 2).
  So is a connector name the build does not serve, and the error lists the
  names it does serve. The set of connectors is compiled in: a manifest or
  workspace cannot add one. What each mode changes is specified with that
  connector's handlers. The mode is not the consent boundary: the Connector
  Tool Gateway in front of the server is.
- **Protocol.** MCP over stdio: JSON-RPC 2.0, one message per line. The server
  answers `initialize` (it echoes the client's protocol revision when it speaks
  that revision, `2025-06-18`, `2025-03-26` or `2024-11-05`, and answers with the
  newest otherwise), `ping`, `tools/list` (every tool with its JSON Schema
  `inputSchema`, on one page) and `tools/call`. Malformed input never stops it.
  Invalid JSON gets `-32700`. A batch, a non-object, a missing or wrong
  `jsonrpc` or `method`, or an id that is not a string or number gets
  `-32600`. A line over 16 MiB, the gateway's limit, gets `-32600` and is
  skipped. An unknown method gets `-32601`. Bad params, an unknown tool,
  arguments that are not an object, or arguments the tool rejects get
  `-32602`. Notifications, and responses (the server sends no requests), get
  no answer. A tool that ran and failed is a tool result with `isError: true`,
  which the model can see. Stdout carries protocol messages only. A startup
  failure is reported on stderr with nothing written to stdout.
- **Handlers.** A connector implements a transport-independent handler trait
  (`ConnectorHandler`: its tools, and the execution of one call), so it can be
  served over stdio or driven in process.
- **Outbound HTTP.** Handlers reach their SaaS API only through the crate's
  client, which keeps a later egress broker sound:
  1. It sends `https` requests through the proxy `HTTPS_PROXY` (or
     `https_proxy`) names, as `CONNECT` tunnels. It trusts the PEM bundle that
     `SSL_CERT_FILE` names in addition to the built-in public roots, so a
     broker terminating TLS with a per-session CA is accepted. `HTTP_PROXY`,
     `ALL_PROXY` and `NO_PROXY` are not read, so a connector never routes
     around the proxy it was given. An unusable proxy URL, or a bundle that
     cannot be read or holds no certificate, refuses startup (exit status 1).
  2. Each connector's API base is a constant in its handler's source (an
     `https` origin with an optional path prefix). A request path is joined
     under it, and a path that would leave it is refused: another authority,
     `..`, a backslash or a fragment. **No argument, environment variable,
     manifest option or workspace file can change where a connector sends its
     credential.** The only override exists for tests: it is compiled only
     with the crate's `test-hooks` feature, which only the crate's own tests
     enable.
  3. It never follows a redirect. A `3xx` reaches the handler as a response,
     because carrying the credential to the host a redirect names is the
     broker's decision (§ Destination lock rule 4).
  4. A credential travels as a header value in bearer form, the only place
     the broker substitutes a placeholder (§ Destination lock rule 3).

### Finance connector handlers

> **Status (M4, agent-proposed, pending human approval):** ✓ the read tools of
> the four finance connectors and their write functions; ☐ executing an
> approved write (M7e, decision I); ☐ webhook and polling triggers (decisions
> L, N); ☐ the `finance-suite` preset (decision K).

`ah-mcp-connector` serves the Extensions `stripe-finance` (`stripe`),
`quickbooks-accounting` (`quickbooks`), `xero-accounting` (`xero`) and
`mercury-brex-treasury` (`mercury-brex`), packaged under `ah-lib/extensions/`.
Each handler's tools are exactly the tools its manifest's tiers name; the
manifests are the reference for the lists. What every finance handler does:

- **Modes.** In `read-only` mode the server lists only the read tier; a call
  of a write tool is an unknown tool (`-32602`). In `write-gated` mode it also
  lists the write tools, so the gateway can advertise and hold them, but the
  server **never executes a write tool it receives over stdio**: such a call
  is a tool error (`isError`, `executed: false`). The treasury connector has
  no write tool in either mode, and its manifest fixes `--mode read-only`.
- **Credentials.** A handler reads its credential from the environment
  variable its manifest's `[[credentials]] inject_as` names (`STRIPE_API_KEY`,
  `QUICKBOOKS_ACCESS_TOKEN`, `XERO_ACCESS_TOKEN`, `MERCURY_API_TOKEN`,
  `BREX_API_TOKEN`) and sends it only as a bearer header value. A missing
  credential is a tool error naming the variable, and nothing is sent; the
  server still starts and lists its tools. The treasury connector's two
  credentials are independent: one bank's tools work without the other's.
- **Company and tenant.** QuickBooks tools take `realm_id` (the numeric
  company id) and Xero accounting tools `tenant_id` (from
  `xero.connections.list`, sent as `Xero-Tenant-Id`), because the injected
  credential carries only the token.
- **Arguments.** Each tool's `inputSchema` rejects unknown keys, and the
  handler checks the same rules: an id placed in a path is ASCII letters,
  digits, `_` and `-` only; dates are `YYYY-MM-DD`; page sizes are bounded.
  A violation is `-32602` and sends nothing.
- **Normalised records.** A read tool returns MCP content, not files:
  `records` of one `kind` (`ledger_entry`, `invoice`, `bank_transaction`,
  `balance`, `report`, …), each with `source` (the provider) and `source_id`
  (the provider's id of the object, so a figure filed in the books traces to
  it), amounts as decimal strings in the major unit beside an upper-case ISO
  4217 `currency` (minor-unit integers are converted by the currency's
  exponent), dates as `YYYY-MM-DD` and instants as RFC 3339 UTC, and a field
  the provider did not send as `null`; plus a `page` to continue from.
  Financial reports (balance sheet, profit and loss, general ledger, trial
  balance, aged payables and receivables) are flattened to `columns` and
  `rows`, each row with its `section` path, `type` (`data` or `summary`) and
  `cells`. Stripe subscriptions carry each one's monthly recurring amount and
  the page's MRR per currency (statuses `active` and `past_due`, before
  discounts and taxes). Treasury records omit account and routing numbers.
  The server writes nothing to the workspace: each connector's skill tells
  the agent to save the records under its `artifact_inbox_dir` option
  (`departments/finance/inbox/<provider>`) and post reconciled figures to
  `departments/finance/ledgers/`.
- **Provider errors.** A non-`2xx` answer is a tool error carrying the status
  and the provider's JSON body under `details`.
- **Write functions.** Each write tool is a transport-independent function
  (`create_refund`, `create_credit_note`, `submit_dispute_evidence`,
  `create_journal_entry`, `categorize_bill`, `create_invoice`,
  `create_draft_bill`, `create_draft_credit_note`) taking the call's arguments
  and an idempotency key, the proposal id: 1 to 50 ASCII letters, digits, `_`
  or `-`, sent as Stripe's and Xero's `Idempotency-Key` and QuickBooks'
  `requestid`. Money is **USD**, because the spend envelope it is approved
  against is: amounts are positive with at most two decimals and are sent
  without rounding; Stripe refunds and credit notes first read the charge or
  invoice and refuse one not in USD; QuickBooks and Xero documents state
  `USD`. A journal entry whose debits or credits do not each equal
  `total_usd`, and a Xero draft whose tax-inclusive lines do not sum to
  `total_usd`, are refused before anything is sent. Xero documents are
  created in Xero's `DRAFT` status; a QuickBooks bill is categorized by a
  full update carrying the `SyncToken` read. Which process calls these
  functions on approval is M7e.

### Marketing and CRM connector handlers

> **Status (M5, agent-proposed, pending human approval):** ✓ the read tools
> of the four marketing and CRM connectors and their write functions; ☐ the
> Salesforce connector reaching Salesforce (the per-tenant host template, §
> Manifest Validation Rules); ☐ executing an approved write (M7e, decision
> I); ☐ webhook and polling triggers (decisions L, N); ☐ the
> `marketing-suite` preset (decision K); ☐ staging drafts on a provider
> (decision P: they are in no tier and not offered until it is decided).

`ah-mcp-connector` serves the Extensions `hubspot-crm` (`hubspot`),
`salesforce-crm` (`salesforce`), `google-analytics-search-console`
(`google-analytics`) and `cms-social-publisher` (`cms-social`), packaged
under `ah-lib/extensions/`. Each handler's tools are exactly the tools its
manifest's tiers name; the manifests are the reference for the lists. They
follow § Finance connector handlers for modes, arguments, provider errors
and the server writing no file, with these differences and additions:

- **Modes.** As for finance: `read-only` lists the read tier only;
  `write-gated` also lists the write tools and never executes one received
  over stdio. `google-analytics-search-console` forbids `"*"`, has no write
  tier and its manifest fixes `--mode read-only`.
- **Credentials and hosts.** Each credential is read from its `inject_as`
  variable (`HUBSPOT_ACCESS_TOKEN`, `SALESFORCE_ACCESS_TOKEN`,
  `GOOGLE_ANALYTICS_ACCESS_TOKEN`, and for `cms-social` one per provider:
  `WORDPRESS_COM_ACCESS_TOKEN`, `WEBFLOW_API_TOKEN`, `X_ACCESS_TOKEN`,
  `LINKEDIN_ACCESS_TOKEN`) and sent only as a bearer header value to its own
  compile-time base: `api.hubapi.com`; `analyticsdata.googleapis.com` and
  `searchconsole.googleapis.com` (one token for both); and
  `public-api.wordpress.com`, `api.webflow.com`, `api.x.com` and
  `api.linkedin.com`, one credential each, independent of the others. A
  missing credential is a tool error naming the variable, with nothing sent.
- **Providers served.** `cms-social` serves only providers whose API host is
  the same for every customer: WordPress.com, Webflow, X and LinkedIn. Ghost
  and self-hosted WordPress (a host per site) wait for the per-tenant host
  template. Bluesky is not served: its app-password sessions are short-lived
  JWTs refreshed at the user's PDS and its OAuth tokens are DPoP-bound, and
  neither is a bearer value the broker can substitute (§ Destination lock
  rule 3).
- **Salesforce.** Salesforce serves an org's REST API only from its My
  Domain host, and a connector's API base is a compile-time constant (§ The
  connector server). Until the per-tenant host template of § Manifest
  Validation Rules is approved and implemented, `salesforce-crm` declares
  only `login.salesforce.com`, and the `salesforce` handler has no client:
  it lists its tools and checks their arguments (`-32602` as usual), and
  every other call is a tool error stating that nothing was sent. Its read
  and write functions exist and are tested in process.
- **Bounded SOQL.** The agent never sends SOQL text. `salesforce.soql.query`
  takes `object` (`Account`, `Opportunity`, `Contact` or `Task`), `fields`
  (1 to 50 field names or one relationship hop: letters, digits and `_`,
  starting with a letter), `where` (at most 20 AND-ed filters `{field, op}`
  with exactly one of `value`, `values` (for `IN` and `NOT IN`, at most 100),
  `date` or `datetime`; `op` one of `=`, `!=`, `<`, `<=`, `>`, `>=`, `LIKE`,
  `IN`, `NOT IN`), `order_by`, `descending` and `limit`. The query is built
  with `Id` always selected, every string a quoted literal with SOQL's
  escapes, numbers plain decimals, booleans and `NULL` as keywords, dates as
  unquoted literals, and a `LIMIT` that is always present and from 1 to
  **2000**, the hard row cap; an answer is also cut at 2000 rows and says
  `truncated` when Salesforce reports more. Anything else (another object, a
  function, a subquery, a raw `soql` argument, an operator outside the list)
  is `-32602`. The pipeline hygiene audit reads open opportunities (same cap)
  and flags a passed close date, stale or missing activity (`stale_days`,
  default 30, against an `as_of` date the call gives), an empty next step
  and a missing amount.
- **Row caps.** A GA4 report returns at most 10000 rows and a Search Console
  query at most 25000 (the API's maximum); a HubSpot pipeline summary covers
  at most 1000 deals (five search pages) and says `truncated` beyond.
- **Normalised records.** As for finance (`source`, `source_id`, a field the
  provider did not send as `null`, dates `YYYY-MM-DD`, instants RFC 3339
  UTC, decimal amounts as decimal strings with an upper-case ISO 4217
  `currency`, or `null` when the provider does not state it), with these
  kinds: CRM `contact`, `company`, `deal`, `pipeline`, `marketing_email`,
  Salesforce records by object (their fields without `attributes`), and
  `pipeline_finding`; analytics `report` (`columns`, and `rows` of
  `dimensions` and `metrics` by name, metric values as GA4 sends them),
  `site`, `search_analytics_row` (`keys` by dimension, clicks, impressions,
  CTR, position), `url_inspection` and `ctr_anomaly`; content `post`,
  `cms_item`, `social_post` (with engagement counts) and `preview`. Metrics
  are measurements, not money, and are returned as numbers.
- **Pipeline summary.** `hubspot.pipelines.summary` reports per stage, in
  display order, the deal count, the amount summed exactly per currency, the
  funnel (`reached`: deals in this or a later open stage, or won; lost
  stages are outside the funnel), the conversion from the previous funnel
  stage, and for won stages the mean days from creation to close.
- **CTR regressions.** `gsc.ctr_anomalies.detect` queries one dimension
  (`query` or `page`) for a baseline and a current period and reports a key
  present in both with at least `min_impressions` (default 100) in each, a
  baseline CTR above zero, and a CTR that fell by at least
  `min_relative_drop` (default 0.3) of the baseline. CTR is recomputed from
  clicks and impressions. Anomalies come largest drop first, with both
  periods and the position change. The detector is a pure function; the
  scheduled poll that would run it daily is decision N.
- **Local preview.** `cms.preview.render` is a read tool that sends nothing:
  it renders a draft as escaped HTML (title as `<h1>`, blank-line paragraphs
  as `<p>`) for `wordpress` and `webflow`, or returns the text and its
  character count against the channel limit (X 280, LinkedIn 3000) for a
  social channel. The skill has the agent save it in the workspace.
- **Staging drafts.** A draft created on a provider
  (`wordpress.posts.create_draft`, `webflow.items.create_draft`,
  `hubspot.marketing_emails.create_draft`) creates a record on the external
  system, and the catalog places "Staging draft upload (unrestricted preview)"
  and "marketing email draft creation" among the write-gated capabilities
  while calling the preview unrestricted; whether such a tool is read-only,
  write-gated or a tier of its own is an open operator decision (P). Until it
  is decided no manifest tier names these tools, so the gateway refuses them
  as unclassified; no handler lists them in any mode, so a call is an unknown
  tool (`-32602`); and no function sends a draft. A local preview
  (`cms.preview.render`, above) and a draft kept in the workspace need no SaaS
  write.
- **Write functions.** Every write tool routes to `publication.approve` with
  no `amount_field` and an `artifact_dir` under
  `departments/marketing/outbox/`. Each is a transport-independent function
  (`update_deal_stage`, `create_note`, `create_task`, `enroll_in_sequence`,
  `update_opportunity_stage`, Salesforce `create_note`, `wordpress_publish`,
  `webflow_publish`, `x_create_post`, `linkedin_create_post`) taking the
  call's arguments and an idempotency key, the proposal id, checked as for
  finance. **None of these providers takes an idempotency key**, so the key is
  not sent: each result carries
  `idempotency: {key, provider_deduplicates: false}` for the receipt, and each connector lists its naturally idempotent
  writes (a `PATCH` setting a stage, publishing Webflow items). For every
  other write a lost answer is ambiguous to its executor and must not be
  re-sent (§ Approval Proposals "Execution"); how an executor learns which
  writes are idempotent is part of decision I (M7e). Notes and tasks name at
  least one record to attach to; a WordPress publication is either an existing
  draft on the site (`post_id`, one a person saved there) or new content,
  never both; a schedule (`publish_at`) makes a WordPress post `future`.
  Executing an approved write needs each provider's write scope, which the
  manifests (read scopes) do not request yet (M7e).

### Legal and knowledge connector handlers

> **Status (M6, agent-proposed, pending human approval):** ✓ the read tools
> of the three legal and knowledge connectors and the clause diff; ✓ the
> `legal-suite` preset; ☐ DocuSign reached (the per-tenant host template,
> § Manifest Validation Rules); ☐ every write tool, each of whose approval
> category is conditional, two-category or unstated (operator decision O:
> in no tier until it is decided); ☐ webhook and polling triggers
> (decisions L, N).

`ah-mcp-connector` serves the Extensions `google-workspace-docs`
(`google-workspace`), `notion-knowledge` (`notion`) and
`docusign-pandadoc-legal` (`docusign-pandadoc`), packaged under
`ah-lib/extensions/`, departments `legal`, `ops` and `legal`. Each
handler's tools are exactly the tools its manifest's tiers name. They follow
§ Finance connector handlers for modes, arguments, provider errors and the
server writing no file, with these differences and additions:

- **Modes.** None of the three has a write tier (below), so their
  manifests fix `--mode read-only` and both modes list the same read tools.
  They do **not** declare `forbidden_tools = ["*"]`: the catch-all would
  classify the tools that wait on decision O as forbidden rather than leave
  them unclassified. Having no write tier, none is refused at launch by
  operator decision C.
- **Credentials and hosts.** `GOOGLE_WORKSPACE_ACCESS_TOKEN` (one Google
  token) goes to `www.googleapis.com` (Drive v3 under `/drive/v3`),
  `docs.googleapis.com` and `sheets.googleapis.com`; `NOTION_ACCESS_TOKEN`
  to `api.notion.com`, with `Notion-Version: 2022-06-28` on every request;
  `PANDADOC_ACCESS_TOKEN` (a PandaDoc OAuth access token; PandaDoc's
  `API-Key` scheme is not a bearer value) to `api.pandadoc.com`. Each is sent
  only as a bearer header value; a missing one is a tool error naming the
  variable, with nothing sent. The `google-workspace` OAuth profile's
  defaults include the Sheets read scope and host.
- **DocuSign.** An account's eSignature API is served from its own base URI
  host, which the per-tenant host template would name, so (as for
  Salesforce) `docusign-pandadoc-legal` declares only `account.docusign.com`
  and the handler has no DocuSign client: the DocuSign tools are listed and
  check their arguments (`-32602` as usual), and every other call is a tool
  error stating that nothing was sent. Its listing function exists and is
  tested in process. `DOCUSIGN_ACCESS_TOKEN` is independent of the
  PandaDoc token.
- **Google Docs as Markdown.** `gdocs.documents.markdown` reads a document
  with `suggestionsViewMode=SUGGESTIONS_INLINE` and renders CommonMark: the
  `TITLE` style is a level-1 heading and `HEADING_1` to `HEADING_5` levels 2
  to 6 (`HEADING_6` is 6 too); `SUBTITLE` an italic paragraph; bulleted
  paragraphs list items (ordered when the nesting level has a glyph type),
  three spaces per nesting level; bold, italic, strikethrough and links whose
  target is `http`, `https` or `mailto`; tables as pipe tables; people chips
  as their names; formatting characters in the text backslash-escaped. A
  suggested insertion is `{++…++}` and a deletion `{--…--}` (CriticMarkup),
  with the suggestion ids returned. Comment threads (at most five pages of
  100, `comments_truncated` beyond) are returned as records (author as
  `{full_name, email}`, quoted text, resolution, replies; deleted comments
  and replies dropped) and as `comments_markdown`. Drive folder listings
  include shared drives; a Sheets range returns its first row as `columns`
  and at most 10000 further rows (`truncated` beyond).
- **Notion mirror.** `notion.pages.markdown` reads a page and its block
  tree (all child pages of 100, nested blocks to depth 4, at most 1000 blocks
  in all, `blocks_truncated` beyond; child pages and databases are not
  descended into) and renders it: `heading_1` to `heading_3` are levels 2 to
  4 under the page title; lists, to-dos and toggles as list items; code and
  equations as fences; tables from their rows; files and images as their
  caption only (Notion's file URLs are signed and expire). Property values
  are flattened by type (text as plain text, select and status as the
  name, dates as `{start, end}`, people as `{full_name, email}`, relations
  as ids, formulas and rollups as their value). `notion.databases.query`
  takes `edited_after`, a `last_edited_time` filter, and returns rows oldest
  edit first, which is the cursor a later poll would keep. The mirror is one
  way.
- **Contract intake.** PandaDoc listings return `contract` records (status
  without its `document.` prefix); details add signers as
  `{signer_name, email, role, completed}`, template variables, the total as
  a decimal string with an upper-case currency, and the template. Downloading
  a document's PDF is not offered (Outstanding Tasks of M6).
- **Clause diff.** `legal.clauses.diff` is a read tool that sends nothing.
  It compares a contract's Markdown with a playbook, by default
  `ah-lib/templates/Commercial-Terms-Quote-And-SLA.md` (compiled in), or the
  `playbook_markdown` given (each at most 512 KiB; CRLF accepted). A text is
  cut at its clause headings: ATX headings outside fenced code; a first
  heading that is the only one at the shallowest level, with other headings
  after it, is the title; the clause level is the shallowest level of the
  rest; deeper headings stay in the clause; text before the first clause is
  the preamble, which is not compared. A heading's significant words are the
  lowercase alphanumeric words of its part before `—`, `–`, `-` or `:`
  (the whole heading when that part has none), without numbering, numbers
  and stop words. Clauses are paired greedily by descending score, the
  shared words over the smaller heading's word count, at a score of at least
  0.5. Each playbook clause is `matched` (with the document clause, the
  score, unchanged, removed and added line counts and a CriticMarkup
  redline from a line diff over whitespace-normalised lines, or
  `diffed: false` past 1500 lines) or `missing`; each unpaired document
  clause is `extra`. The diff reports structure and wording; judging a
  deviation is the agent's and the approver's work.
- **Unclassified write tools (decision O).** A `write_gated_tools` rule
  names one approval category, but the catalog routes Google Docs comment
  replies and suggestions to "`legal.approve` for legal folders", gives
  every DocuSign and PandaDoc write (a draft envelope or document from an
  approved template, a redlined response, a signature request) the column
  "`legal.approve` / `publication.approve`", and states none for the Notion
  writes. Until decision O settles this, `gdocs.comments.reply`,
  `gdocs.suggestions.create`, `pandadoc.documents.create_from_template`,
  `docusign.envelopes.create_draft`, `pandadoc.documents.send`,
  `docusign.envelopes.send`, `notion.pages.update` and
  `notion.databases.create_row` are in no manifest tier (the gateway
  refuses them as unclassified), listed by no handler in any mode (a call
  is `-32602`), and sent by no function.

### Manifest Validation Rules

✓ `ExtraManifest::validate` (`crates/ah-extensions/src/schema.rs`) enforces the
following when a connector or preset is parsed, installed or loaded. Every
table uses `deny_unknown_fields`, so a misspelled key is a parse error, not a
silently ignored one.

**Categories travel with their tables.**

- `saas-connector` requires `[connector_policy]`, and only a `saas-connector`
  may declare `[connector_policy]` or `[[trigger_adapters]]`: the three tool
  tiers are the consent boundary, so a connector without one has none, and a
  policy on any other Extension would never be enforced.
- `department-preset` requires a non-empty `depends_on` (it only bundles) and
  is mutually exclusive with `saas-connector`.

**`[connector_policy]`.**

| Field                  | Rule                                                                                                                                                     |
| ---------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `department`           | Required. A lowercase slug (`finance`, `marketing`, `legal`, `ops`): letters, digits, `-`, `_`.                                                          |
| `allowed_egress_hosts` | Required, non-empty, no duplicates; each entry an exact DNS host name (below).                                                                           |
| `shield_patterns`      | Optional. Unique lowercase pattern names. Membership in the Outbound Secret Shielding registry is checked where the patterns are applied (M2), not here. |
| `read_only_tools`      | Optional. Tool names.                                                                                                                                    |
| `write_gated_tools`    | Optional. Rules `{ tool, approval_category, amount_field?, artifact_dir }`; `tool`, `approval_category` and `artifact_dir` are required.                 |
| `forbidden_tools`      | Optional. Tool names, or the single catch-all `"*"`.                                                                                                     |

- A **tool name** is one or more dot-separated segments of ASCII letters,
  digits, `_` and `-` (`stripe.refunds.create`, `cms.publish_post`). No
  wildcards other than the `forbidden_tools` catch-all.
- The three tiers are **pairwise disjoint** and each is free of duplicates: a
  tool in two tiers would have no unambiguous consent rule. The exact tool
  name is the key; nothing is matched by prefix or glob.
- `forbidden_tools = ["*"]` forbids every tool the connector does **not** list
  in `read_only_tools` (this is how `mercury-brex-treasury` is read-only at the
  protocol floor while still exposing its read tools). Because nothing outside
  the read tier can run, such a connector must declare no `write_gated_tools`.
  `"*"` is valid only in `forbidden_tools`.
- `approval_category` must be a member of the closed request-category
  vocabulary of [Organizational Context](Organizational-Context.md) **and** one
  of the three approval routes a connector tool may use: `spend.approve`,
  `publication.approve`, `legal.approve`. A misspelling, a category that does not
  exist (`requirements.approve`, `release.approve`) and a real category that is
  not an approval route (`task.create`) are each refused.
- `amount_field` is optional and is a field path of the restricted form
  `$.<key>[.<key>…]` with keys of letters, digits and `_` (`$.amount_usd`,
  `$.invoice.total_usd`): no array index, wildcard, filter or recursive
  descent, so the extracted amount is a single unambiguous value. The spend
  envelope check applies to whichever approval category the rule routes to.
- `artifact_dir` is a workspace-relative directory: not absolute, no `..`, no
  empty or non-portable path component.

**`allowed_egress_hosts` entries** are compared by string equality with the TLS
SNI and HTTP `Host` of an outbound request, so they are deliberately stricter
than DNS: lowercase ASCII letters, digits and `-` in dot-separated labels of 1
to 63 bytes that neither start nor end with `-`; the whole name at most 253
bytes; at least two labels; a last label that is not all digits (no IPv4
literal; an IP has no SNI). Refused: a URL scheme, a path, query or fragment,
userinfo, a port or IPv6 literal, an empty label (leading, trailing or doubled
`.`), an uppercase or non-ASCII character (write an internationalized name in
its `xn--` form) and **any wildcard**. A wildcard such as `*.stripe.com` would
release a credential to every subdomain, including one an attacker can
register. A system whose host varies per tenant (a Salesforce My Domain host,
`<tenant>.my.salesforce.com`) is not expressed with a wildcard. **Decision
(agent-proposed, pending human approval):** the connector declares the tenant
host as an option and lists it as the whole-entry template `${options.<key>}`
in `allowed_egress_hosts`, next to its fixed hosts (`login.salesforce.com`).
M1 does not accept such an entry: it is refused like any other non-host
string, so M1 accepts only exact, fully written host names. The Salesforce
connector milestone (M5) adds the template, with these rules: the key names a
declared `string` option; the value comes from the user or organization scope,
never a workspace file (a workspace file cannot widen where a credential is
sent); the _resolved_ value must pass the exact-host rule above and end in a
suffix the manifest declares for that option (`.my.salesforce.com`), so a
tenant name can never become an unrelated host; and the broker compares the
resolved host exactly.

**`[[trigger_adapters]]`.**

| Field              | Rule                                                                                                                                                                                |
| ------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `id`               | Required. A lowercase slug, unique within the Extension.                                                                                                                            |
| `source`           | Required, non-empty. A [Trigger Bindings](Trigger-Bindings.md) source adapter, such as `http-webhook`.                                                                              |
| `signature_header` | HTTP header name (RFC 9110 token). Declared together with `signature_scheme`, and **required when `source = "http-webhook"`**: an unauthenticated webhook delivery is not accepted. |
| `signature_scheme` | A scheme token (`stripe-v1-hmac-sha256`).                                                                                                                                           |
| `events`           | Optional. Provider event types: non-empty, without whitespace, no duplicates.                                                                                                       |
| `default_workflow` | Optional. A lowercase slug naming the workflow accepted events run.                                                                                                                 |

Polling adapters, their schedules and cursors are specified with the milestone
that implements them (Finance connectors, M4); this schema carries no polling
field yet.

## Credential Vault Acquisition and Egress Brokering

> **Status (M2):** ✓ the sealed OAuth bundle and the PKCE and device flows;
> ✓ the broker's destination lock, substitution and refresh (as a library);
> ✓ the shield registry and tokenizer; ☐ launching a session with the
> placeholder in the sandbox's environment; ☐ the broker process that terminates
> TLS for a SaaS host and hosts the relay; ☐ activating a connector's
> `shield_patterns` in the live LLM proxy path. See
> [Delivered by M2, and what is not](#delivered-by-m2-and-what-is-not).

### Vault Sealing & OAuth2 Flows (`ah credentials`)

Department SaaS connectors never read plaintext API keys from `.env` or
repository files. Credentials are acquired and sealed into the encrypted vault
(`crates/ah-vault`, `crates/ah-cli/src/credentials/service_credentials.rs`) via
two CLI flows and the WebUI **Credentials → Service Connectors** panel:

1. **API Key / Restricted Bearer Token Sealing:**
   ```text
   ah credentials add --service stripe --credential stripe-restricted-key --kind api_key --egress-host api.stripe.com
   ah credentials add --service mercury --credential mercury-read-token --kind bearer_token --egress-host api.mercury.com
   ```
   Seals the secret under a fresh per-secret DEK wrapped by the user/org UMK,
   recording the `allowed_egress_hosts` given with `--egress-host` (repeatable;
   each an exact host under the manifest rule above, never a wildcard) as the
   payload's top-level `allowed_egress_hosts`. The broker releases the secret
   only to the hosts in **both** that list and the connector manifest's
   `[connector_policy] allowed_egress_hosts`; neither can widen the other, and a
   static credential with no sealed list and no manifest list is never bound.
2. **Interactive OAuth2 PKCE / Device-Code Acquisition (`oauth_subscription`):**

   ```text
   ah credentials add --service quickbooks --credential qbo-oauth --kind oauth_subscription --client-id <ID>
   ah credentials add --service hubspot --credential hubspot-oauth --kind oauth_subscription --client-id <ID>
   ah credentials add --service salesforce --credential sf-oauth --kind oauth_subscription --client-id <ID> --egress-host acme.my.salesforce.com
   ```

   Opens the provider's OAuth2 authorization screen or prints a device code
   (see [The operator prompt](#the-operator-prompt)), exchanges the grant for a
   token set, and seals the **bundle** into the vault. The services are
   `quickbooks`, `xero`, `hubspot`, `salesforce`, `google-workspace`,
   `google-analytics` and `docusign`. There is no baked-in OAuth client: the
   operator (or organization) registers an application with the provider and
   passes its `--client-id` (and, for a confidential client,
   `AH_OAUTH_CLIENT_SECRET`). `--oauth-flow pkce|device-code` chooses the flow
   (default: PKCE when a browser is available, else device code; Xero,
   HubSpot, QuickBooks and DocuSign offer no device grant), `--scope` replaces
   the provider's read-only default scopes, `--redirect-port` fixes the loopback port for
   providers that require the redirect URI to be registered exactly, and `--egress-host` adds the exact
   API host of a per-tenant provider (required for Salesforce and DocuSign,
   whose API host is the tenant's, never a wildcard). A bundle obtained
   elsewhere can be imported as JSON with `ah credentials import --service …
--secret-file`; a bare token for one of these services is refused, because
   it could be neither refreshed nor brokered.

   **The sealed bundle.** The payload keeps the EX1 shape: `secret` is the
   **access token** (what a reader that knows only service credentials sees: the
   least powerful token), and the sibling `oauth` object holds everything else:

   | `oauth` field                               | Meaning                                                                                             |
   | ------------------------------------------- | --------------------------------------------------------------------------------------------------- |
   | `schema`                                    | `ah.service_credential.oauth.v1`.                                                                   |
   | `refresh_token`                             | The refresh token, when the provider granted offline access. Never leaves the vault and the broker. |
   | `expires_at`                                | Access-token expiry, Unix seconds.                                                                  |
   | `allowed_egress_hosts`                      | Exact hosts the access token may be sent to: the provider's API hosts plus any `--egress-host`.     |
   | `token_url`                                 | The issuer's token endpoint (`https`); used to refresh, and only to the provider's token host.      |
   | `client_id`, `client_secret`, `client_auth` | The OAuth application and how it authenticates (`body` or `basic`).                                 |
   | `scopes`, `realm_id`                        | Granted scopes; QuickBooks' company id from the redirect.                                           |

   The provider endpoints, default scopes and default API hosts are configuration
   (`service_oauth::PROFILES`) taken from each provider's public documentation.
   They have **not** been exercised against the live providers: that needs a
   registered OAuth application per provider, which is a human step. One known
   limit to check first: Google's device grant accepts only a short list of
   scopes for limited-input devices, which does not include the read-only Drive,
   Docs or Analytics defaults, so `--oauth-flow device-code` for the Google
   services is expected to be refused by the issuer until a permitted scope set
   is chosen; use PKCE.

3. **Out-of-Process Refresh & Destination-Locked Injection:**
   At session launch, when the session trust class is `third_party_no_store` (or
   when `broker_only = true` is set on the connector), the agent sandbox receives
   a synthetic broker placeholder token (`ah_broker_ref:<svc>:<cred>`), never the
   real secret. The broker's relay (`crates/ah-credential-broker/src/relay.rs`,
   with the destination rules in `destination.rs`) substitutes the real
   bearer/API token (refreshing expired OAuth2 access tokens automatically)
   **only** on outbound TLS requests whose SNI and HTTP `Host` header match the
   connector's `allowed_egress_hosts`.

#### Destination lock

A request is released a credential only when **all** of these hold, checked in
this order (an earlier failure is the one reported), before the secret is read
and before any token refresh:

1. **SNI and `Host` agree and name an allowlisted host.** Both must be present,
   there must be exactly one `Host` (or `:authority`), and after normalization
   they must be equal and a member of the policy's exact-host list. A request
   that dials one host and names another in either field is refused in both
   directions. An absolute-form request target must name the same host.
2. **Normalization is narrow and fail-closed.** Comparison is over ASCII only:
   a non-ASCII host (including every IDN U-label look-alike) is refused, not
   converted; an `xn--` label is an opaque ASCII label and equals nothing but
   itself. DNS case-insensitivity (RFC 4343) is honoured (`API.Stripe.COM` is
   `api.stripe.com`), surrounding whitespace around the `Host` value is not part
   of it, and `:443` may be written. A **trailing dot is refused** (RFC 6066 §3
   forbids it in SNI, and `host.` is a different DNS name some servers route to
   a default virtual host). Any other port, userinfo (`a@b`), IP literal,
   backslash, whitespace, control byte, `%`, wildcard or empty label is refused.
3. **Placeholders are substituted in header values only.** A placeholder in the
   request target, in a header name or in the body is refused
   (`broker_ref_outside_header_values`): substituting into a URL puts the secret
   in every access log, and into a body in whatever the API echoes back.
   Detection is case-insensitive and conservative: `AH_BROKER_REF:` is refused
   rather than ignored. A placeholder naming no binding, a malformed one, more
   than 16 per request, and a secret containing CR/LF/NUL are all refused. When
   a request names several placeholders, **every** one must be releasable.
4. **Redirects do not carry the credential off the host.** A `Location` is
   followed only when it is relative or names exactly the host the credential
   was released to (same normalization, same port rule, `https` only), for at
   most two hops, each compared with the origin and not with its predecessor.
   `https:evil.example`, `//evil.example`, `https://a@b`, backslash and tab
   tricks are refused. A redirect to a sibling host, even an allowlisted one, is
   refused: the credential was released for one host.
5. **The refresh is destination-locked too.** The refresh token is sent only to
   the issuer's token endpoint (`https`, default port, a host the connector's
   token-host list names), never to an API host; a debug build additionally
   accepts a loopback `http` issuer so tests can run a local mock, a release
   build never does.

Refresh: when the access token is within 60 seconds of `expires_at` (or absent),
the relay calls the token service once, replaces the access token, adopts a
rotated refresh token if one is issued, assumes a one-hour lifetime if the
answer states none, and asks the token service to store the new set (the CLI
re-seals it into the vault). A failed refresh refuses the request (the stale
token is **not** released), and is not retried for 5 seconds. A failure to store
is reported to the caller but the new tokens stay in memory, because a rotated
refresh token is the only live one. No issuer error body is ever carried into an
error or log: it can echo the request.

#### The operator prompt

An OAuth sign-in needs a human, and an agent can start the command. The
discipline is the operator's tmux credential rule: a command that needs the
operator's interactive credentials is never run from the agent's own
non-interactive shell and never answered through chat; it is handed to the
operator in a `tmux` split of the agent's own window, and outside `tmux` the
operator is asked to run it themselves (in Claude Code by typing
`! <command>`). The operator keeps that rule in their dotfiles
(`docs/operator-credentials-in-tmux.md`, with `fleet-campaign ask-creds` as the
split helper); this repository carries no copy, so the product behaviour is
stated here. The rules (`service_oauth::plan_operator_prompt`), decided before
any network call:

1. **A terminal is attached to stdin:** the flow runs inline, also inside tmux.
   The prompt (authorization URL, device user code) is written to **stderr**,
   never stdout, which is the result channel an agent's tool captures and
   `--json` consumers parse.
2. **No terminal, `$TMUX` set** (the command was started by an agent or script
   inside the operator's tmux session): the command **does not start and does
   not wait**. It exits non-zero with `operator_prompt_required_tmux`, naming
   the one command the operator runs in a new split of their own window
   (`tmux split-window -h -t $TMUX_PANE '…'`). The credential prompt, the
   browser and the vault passphrase prompt then happen in the operator's pane,
   not the agent's, and the agent's tool call is never left blocked on a prompt
   nobody can see.
3. **No terminal and no tmux:** `operator_prompt_required`, with the command.

The refusal text carries the flags but never a secret (a confidential
client's secret is named as `AH_OAUTH_CLIENT_SECRET`, to be exported in the new
pane, not repeated). The flag values were chosen by whoever started the
command, so every word of the command the operator is told to run is
shell-quoted, and the whole command is quoted again as the one argument
`tmux split-window` takes.

#### Delivered by M2, and what is not

Delivered: the bundle and its sealing; the PKCE and device flows; the operator
prompt rules; the broker's destination lock, placeholder substitution, refresh
and re-sealing (as the library `ah-credential-broker` exposes); the shield
registry below (as the library `ah-active-proxy` exposes).

**Not delivered, and not claimed.** Each item is outside the M2 deliverables as
written (they name `destination.rs`, `relay.rs`, `escape.rs` and the registry in
`crates/ah-active-proxy/`), and none has an owning milestone yet:

1. _Launch materialization._ Putting `ah_broker_ref:<svc>:<cred>` into the
   sandbox's environment and honouring `broker_only` is the EX4 launch path
   (`extras_launch.rs`) and is unchanged. Today EX4 resolves an
   `ah-extra-credential:<name>` placeholder to the sealed payload's `secret`
   field, which for an OAuth bundle is the **access token**: a launched session
   receives the real access token (it never receives the refresh token, which
   stays in the vault), and nothing refreshes it. Until the brokered path
   exists the destination lock protects no running session.
2. _The broker process._ No process terminates TLS for a SaaS host and calls
   `ConnectorRelay::substitute` with the `ObservedEgress` it extracts. The
   existing out-of-uid broker (`llm-api-proxy`'s `credential_broker.rs`) serves
   the four LLM provider hosts through the closed `validate_destination`
   allowlist only. Items 1 and 2 are one piece of work: a placeholder in the
   sandbox is useful only once a process substitutes it.
3. _Live shielding._ `ah-active-proxy` is not yet linked by `llm-api-proxy`
   (Active Proxy M3 and later), whose own detectors (`pattern_backstop.rs`)
   run in the live request path. Applying a connector's `shield_patterns` there
   needs a configuration surface (connector policy to proxy session) that no
   spec defines. The registry and tokenizer are what the Tool Gateway (M3) and
   that integration apply.
4. _The per-tenant host template_ `${options.<key>}` (M5); until then
   `--egress-host` records the exact tenant host.
5. _Live provider verification_ needs a registered OAuth application per provider.

These are recorded in the milestone file.

### Outbound Secret Shielding for Department Data

When department agents ingest financial statements, CRM contacts, or legal
contracts, `crates/ah-active-proxy/src/shield` applies the connector's
`shield_patterns` ([Outbound Secret Shielding](Outbound-Secret-Shielding.md)).
The registry is closed and **fails closed**: a manifest naming a pattern
outside it is refused when the patterns are applied, never ignored.

| Pattern                  | Detects                                                                                                                                                                                                                                                                                         | Precision / recall trade-off                                                                                                                                                                                                                                                                 |
| ------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `iban`                   | IBANs, electronic or grouped by four.                                                                                                                                                                                                                                                           | ISO 13616 registry country and length **and** the MOD 97-10 check (check digits 02-98): a random identifier matches with probability about 1/97 after the structural filters. A country added to the registry later is a false negative until the table is extended.                         |
| `routing_number`         | US ABA routing numbers (nine digits).                                                                                                                                                                                                                                                           | Federal Reserve routing-symbol range **and** the 3-7-1 checksum, no context required; about 4% of unlabelled nine-digit numbers pass, and are tokenized. Accepted: a routing number next to an account number is what payment fraud needs.                                                   |
| `tax_id_ein_ssn`         | EIN (`dd-ddddddd`, valid campus prefix), SSN/ITIN (`ddd-dd-dddd`, SSA/IRS structure rules), and a bare nine-digit number **only** after a label (`EIN`, `SSN`, `TIN`, `tax id`, `social security`, …).                                                                                          | No checksum exists for EIN/SSN, so format alone is accepted for the formatted shapes (a part number shaped `12-3456789` is tokenized); an unlabelled bare SSN is missed. VAT and non-US tax ids are not covered.                                                                             |
| `stripe_live_key`        | `sk_live_…`, `rk_live_…` (restricted) and `whsec_…` webhook secrets.                                                                                                                                                                                                                            | Live-mode secrets only, body of at least 20 (24) alphanumerics, so the documentation literal `sk_live_` and short strings are not matched. Test-mode and publishable keys are public or harmless and are not matched.                                                                        |
| `crm_contact_pii`        | Email addresses, phone numbers, and structured contact fields (`firstname`, `lastname`, `email`, `phone`, `address`, …) in JSON tool output (a value under such a key is shielded whatever its JSON type: string, number, or each element of an array; object keys themselves are not scanned). | Emails: ASCII addr-spec with a valid domain (internationalized addresses are missed). Phones: only `+` followed by 8-15 digits, or North American `(ddd) ddd-dddd` / `ddd-ddd-dddd`; a bare digit run is never a phone. Company names, lifecycle stages and aggregate metrics are untouched. |
| `contract_signatory_pii` | Signatory names in signature blocks (`By:`, `/s/`, `Signed by:`, `Authorized Signatory:`, and `Name:` near a block cue), and structured signer fields (`signerName`, …).                                                                                                                        | A name has no checksum: heuristic. Two to five name tokens, capitalised or all-caps, no corporate suffix; titles are not tokenized. Structured fields are exact; free text is best effort.                                                                                                   |

Coverage boundaries, stated so they are not assumed: bank **account** numbers
that are not IBANs, SWIFT/BIC codes, VAT numbers, wire instructions and
contract dollar figures (`shield_pricing_terms`) have no pattern in the
registry and are not shielded by M2. A connector that handles them must not
claim shielding for them.

- **Tokens are the engine's, not typed.** A value becomes the neutral
  `[AH_TKN_<12 hex>]` token of the Outbound Secret Shielding engine: unique per
  value, stable for the session, not derived from the value, and carrying no
  sensitive-type word (a typed placeholder such as `<AH_BANK_ACCT_01>` names the
  data class to the provider and can provoke a refusal, which is why the
  engine's design excludes it). The model still reasons about _which_ contact
  or account by token identity.
- **Reversible only where the trust class allows.** In a trusted-local session
  the response path restores the original bytes. In a `third_party_no_store`
  session rehydration is absent by type: the restoring method requires the
  `TrustedLocalWitness` that class cannot obtain, and the runtime-dispatch
  helper returns a typed refusal. Values then resolve only inside the egress
  broker at the moment of use.
- **Bounded and fail-closed.** A body above 8 MiB, or JSON nested deeper than
  128 levels, is refused with a typed error rather than forwarded unscanned.
  Real values are held only in zeroize-on-drop buffers; the value-to-token index
  is keyed by a keyed hash, and `Debug` shows counts only.
- **Reporting carries no value.** Counts are per pattern, and the audit id is the
  static `pattern:<name>` (Outbound Secret Shielding § Security and audit).

## Read-Only Default vs. Write-Gated Tool Policies

Every tool exposed by a Department SaaS Connector is governed by a three-tier
classification in `[connector_policy]`:

1. **`read_only_tools` (Immediate Execution):**
   Tools that only query or export state (`*.list`, `*.get`, `*.search`,
   `*.export`, `*.report`) run without human interruption. Their structured
   outputs are written to the workspace's versioned artifact inbox (e.g.,
   `departments/finance/inbox/`, `departments/marketing/inbox/`,
   `departments/legal/msas/`) so `@coordinator` and `@spec-index` can index them.
2. **`write_gated_tools` (Intercepted → Approval Proposal):**
   Tools that mutate external state or send outward communications are
   **structurally blocked from direct execution** through the connector's MCP
   server (see [The interceptor](#the-interceptor) for what that does not yet
   cover). When an agent invokes a tool listed in `write_gated_tools`:
   - The Connector Tool Gateway (`crates/ah-cli/src/extras/gateway.rs` and
     `crates/ah-rest-server/src/handlers/proposals.rs`) checks the tool call: it
     must be a write-gated tool of the connector (re-evaluated by the server from
     its own Extension store, never from the request), its arguments a JSON
     object of at most 256 KiB, and, when the rule has an `amount_field`, the
     field a JSON number (see [Approval Proposals](#approval-proposals)). The
     tool's own input schema is not applied here: it is the connector's, and the
     connector validates the call when an approval executes it.
   - It writes a deterministic Markdown proposal artifact into the configured
     `artifact_dir` (e.g., `departments/finance/outbox/refunds/prop_01J...md`)
     containing the exact API payload, a human-readable summary, the requesting
     session ID, and the cited supporting documents.
   - It evaluates `OrgContext::escalation_chain(approval_category)`
     (`spend.approve`, `publication.approve`, or `legal.approve`) and
     `OrgContext::spend_envelope` (when `amount_field` is present).
   - It queues a `DraftApproval` notification in the approver's Inbox / preferred
     channel and returns a structured `{ "status": "proposal_queued",
"proposal_id": "prop_...", "artifact_path": "..." }` result to the agent so
     the session can finish cleanly without hanging.
   - When the human approver clicks **Approve** (or runs `ah proposals approve
<id>`), the server's shared operation executor (`Graph-Workflows.md` GW2)
     executes the external API call once with an idempotency key and appends the
     receipt to the proposal artifact.
3. **`forbidden_tools` (Hard Refusal):**
   High-risk irreversible operations (initiating bank wires, deleting production
   accounts, bulk-purging CRM contacts) are rejected at the Tool Gateway regardless
   of role grants.

**A tool no tier lists fails closed.** The tiers are the consent boundary, so a
tool the policy does not classify has no consent rule and is refused exactly like
a forbidden one (a connector updated to expose a new write tool is blocked, not
open, until its policy classifies it). Tool names are compared whole: a prefix, a
different case or a trailing space matches nothing. With `forbidden_tools =
["*"]` every tool not in `read_only_tools` is refused. The decision is the pure
`ah_extensions::capability::evaluate_connector_tool`; where an unvalidated policy
lists a tool in two tiers, forbidden wins.

### The interceptor

✓ The gateway is a stdio MCP proxy, `ah extensions connector-gateway --extension
<NAME> -- <connector MCP server command>`
([CLI](CLI/proposals.md#ah-extensions-connector-gateway)). The launch path wraps
every connector's declared stdio MCP server in it (`ah` launches, and the
server's task materialization), so the agent's MCP route to the connector always
passes the policy:

- a read-only `tools/call` is forwarded to the real server and runs;
- a write-gated one is **not forwarded**: the gateway asks the server to hold it
  (`POST /api/v1/proposals`) and answers the agent with the `proposal_queued`
  result (an MCP tool result, `isError: false`);
- a forbidden or unclassified one is refused with an MCP tool error
  (`isError: true`); the real server never sees it.

The proxy forwards its own canonical re-serialization of each message it parsed,
never the original bytes, so a message that two JSON parsers would read
differently (a duplicate `"method"` key) cannot pass as something else; a line
that is not JSON is refused, a batch containing a `tools/call` is refused, and a
`tools/call` without an id is dropped. A connector that declares an `http` or
`sse` MCP server cannot be proxied, so launching it is **refused** rather than
left direct. When a launch cannot name an `ah` executable to run the
gateway (a server binary shipped without `ah`), it is refused too
(`AH_CONNECTOR_GATEWAY_EXE` names one explicitly).

**`tools/list` advertises only callable tools.** The connector's answer to every
`tools/list` request the agent sent is rewritten so that `result.tools` lists
only the tools `evaluate_connector_tool` classifies read-only or write-gated: a
forbidden tool, a tool no tier lists, and under `forbidden_tools = ["*"]` every
tool outside `read_only_tools` are removed, as is an entry without exactly one
string `name`. Every page of a paginated list is filtered and its `nextCursor`
is kept; a page whose tools are all hidden is an empty array. Each kept tool
object is relayed exactly as the connector wrote it; the rest of the answer is
re-serialized from what the gateway parsed. The list is not the enforcement: a
call to a hidden tool is refused exactly as above. The connector's other output
reaches the agent as it wrote it, including `notifications/tools/list_changed`
(the agent's re-list is filtered again), and it is parsed only while a
`tools/list` is pending:

- The gateway records the id of each pending `tools/list`, at most 32 at once; a
  further one, one whose id is already pending, and one whose id is not a string
  or an integer are answered with a JSON-RPC error and not forwarded. A
  `tools/list` without an id is dropped, and a batch containing one is refused
  like a batch containing a `tools/call`. An answer is matched by the id's
  numeric value as well as its spelling (`1`, `1.0` and `"1"` are one id),
  because an MCP client may match it that way.
- A response whose id is pending (one with a `result` or an `error`, or without
  a `method`) is that list's answer; a server request or notification that reuses
  the id is not. The connector's own error answer is relayed as written. An
  answer that is not a JSON object, has both or neither of `result` and `error`,
  or whose `result.tools` is not an array is replaced by a JSON-RPC error
  (`-32603`) with the request's id, and none of its bytes are relayed.
- A line the gateway cannot read while a list is pending (not UTF-8, not JSON,
  or over the 16 MiB limit) is dropped and taken as the oldest pending list's
  answer, which gets that error; if the real answer comes afterwards it is
  dropped too. A batch carrying a pending list's answer is dropped and the list
  gets the error. An unfiltered list therefore never reaches the agent.
- The connector's output is read with the same bounded reader as the agent's: a
  line over 16 MiB is consumed without being buffered and, when no list is
  pending, replaced by a JSON-RPC error with a null id.

The line limit (16 MiB) is enforced **while a line is read**: a longer line is
consumed to its end without being buffered, answered with a JSON-RPC error and
not forwarded. A line that is not UTF-8 is answered with a parse error for that
line; the proxy goes on with the next one. Both launch paths pass the launch's
session id, when it has one, as `--session`; the gateway passes no workspace, so
every proposal it holds is bound to that session ("Which workspace" below). A
launch that would start a connector with write-gated tools without a session id
is refused, and a gateway started without `--session` refuses every write-gated
call with a tool error (nothing is held or run).

**What the gateway binds today, and what it does not.** The gateway is the only
**MCP** route from the agent to a connector: the agent's MCP client reaches the
connector's tools through the proxy and nothing else. It is not yet a boundary
around the connector's **credential**. Until the broker placeholders and the
broker process exist (["Delivered by M2, and what is
not"](#delivered-by-m2-and-what-is-not), items 1 and 2; owned by M7), a launch
resolves every credential an Extension declares to its cleartext secret in the
sandbox (an environment variable, a file or a keychain entry), and the
connector's MCP server keeps that environment. A process in the sandbox that
reads the secret could therefore call the SaaS API directly (the connector's
egress lock is not active in a running session either), and the write gate
would not see that call.

**Write-gated connectors with credentials are refused until M7.** So that the
write gate is never decorative, both launch paths (`ah` launches and the
server's task materialization) refuse, before anything is translated, written
or injected, a launch that includes a connector whose `[connector_policy]` has
`write_gated_tools` and whose manifest declares any `[[credentials]]` entry. The
error names the connector and the credential and says why (the secret would
reach the sandbox in cleartext; refused until credential brokering, M7). A
connector with only read-only and forbidden tools, or with write-gated tools and
no declared credential, launches as before; for a read-only connector the
cleartext credential reaches only tools that cannot change external state
through the gateway, and the residual risk of a process using it directly is
M7's. M7 lifts the refusal once the credential no longer enters the sandbox.
_(Amended in M3; approved 2026-11-08 by operator, relayed by fm-mgr: decision
C.)_

### Approval Proposals

A held call is a **proposal**, `prop_<ULID>` (a 48-bit time and 80 random bits,
so ids sort by creation and cannot be guessed).

**The artifact** `<artifact_dir>/prop_<ULID>.md` is the human-readable view: a
first-line marker (`<!-- ah-proposal v1 id=... -->`), a field table (proposal,
connector and department, tool, approval category, amount and the field it came
from, requesting session, creation time, idempotency key), the summary (one
deterministic sentence: the tool, the connector, the argument count and the
amount), the **exact payload** as a JSON block, the approval routing, and the
cited supporting documents. Every value is a code span or sits inside a fence
longer than any backtick run it contains, so an argument cannot inject Markdown
structure into the page an approver reads. It holds the call's own arguments (the
spec's "exact API payload") and nothing else the agent did not put there: the
gateway never holds a credential. The write is confined to the requesting
session's workspace ("Which workspace" below) through a held directory handle (a
manifest's `artifact_dir`, or a symlink an agent plants in the outbox, that leads
outside it is refused, not followed).
The write is atomic (a temporary file published with a hard link, so a reader
sees no artifact or a whole one and a name is never overwritten), and a proposal
the server cannot record in its proposal store removes it. `## Decision`, `## Escalation` and `## Execution receipt`
sections are **appended** (a single write and an `fsync`) through **one** handle:
opened without following a symlink and without blocking (a FIFO at the name is
refused, never waited on), checked to be a regular file with a single link whose
first line is this proposal's marker, and appended to on that same handle, so
replacing the name between the check and the write changes nothing. An approval
appends the decision and the receipt **after** the effect has run and its
outcome is in the proposal store, and an append that fails or takes longer than five
seconds is logged: nothing done to the artifact can delay, fail or wrongly record an
approved effect.

**Which workspace.** A proposal belongs to the session that made it, and the
**server**, not the caller, decides which workspace that is.
`POST /api/v1/proposals` requires a `session_id` naming a session the server
knows in the caller's tenant that has not ended; the proposal's workspace is the
one the server recorded for that session (for a daemon task, the workspace its
executor provisioned; for a direct launch, the directory `ah <agent>` registered
with the local daemon before the agent started), and that workspace's merged
`[org]` configuration routes it. The request carries no workspace, and a
workspace field a caller sends anyway is ignored. A blank `session_id` is `400`;
an unknown or ended session is `403`; a session that recorded no workspace, or
one that no longer exists as a directory, is `422`. None of these answers names
a path, so the endpoint is no probe of the server's filesystem, and none writes
anything. A launch with no session id cannot hold a write-gated call at all, so
both launch paths refuse to start a connector with write-gated tools without one
(the gateway itself, run by hand without `--session`, refuses each write-gated
call). The session is still the caller's claim: any process that reaches the
daemon and knows a live session's id can hold a proposal in that session's
workspace, routed by that workspace's org, which is the session's own and which
it cannot redirect elsewhere. _(Amended in M3; approved 2026-11-08 by operator,
relayed by fm-mgr: decision B.)_

**The proposal store is what runs.** The workspace is writable by the
requesting agent, so the artifact cannot be authoritative: an agent that edited
its pending proposal's payload after the approver was notified would change what
is approved. The server therefore records every proposal in its own database
(`ah-local-db`, both backends; operator decision A of 2026-11-08), and an
approval executes the call recorded there:

- `connector_proposals` holds one row per proposal, keyed by its id (also the
  effect's idempotency key) and scoped by `org_id` (the caller's organization;
  the default tenant on a single-operator server): the whole proposal as a
  versioned JSON document (the exact call, its routing, the decision, the
  escalations and the execution state with its receipt), and beside it the
  decision state, the effect state and the live claim's token as columns, with
  a `revision` every write advances. The database refuses a claim token without
  an `executing` effect and an `executing` effect without one.
- `connector_proposal_effects` is the proposal's **effect log**: one row per
  execution claim (its token, when it was taken, its lease) completed with the
  claim's outcome (`executed`, `failed` or `ambiguous`, and the receipt or the
  reason as JSON) when its executor records one.
- Every change is a **compare-and-swap** on `revision`: a transition (a
  decision, an escalation, a claim) is applied to the proposal as read and
  written only if no other writer changed it since; otherwise it is applied
  again to what that writer left. A transition that takes an execution claim
  writes its effect-log row in the same transaction. An outcome is written
  only while the row's live claim is still the executor's own
  (`claim_token = ?` in the database as well as in the record); the outcome of
  an executor whose claim was taken over changes nothing but its own
  effect-log row, where it is kept marked `superseded`.
- A proposal that cannot be recorded is not held: the artifact the hold wrote
  is removed and the call is refused. The proposal is recorded before any
  notification is published or the agent is answered.
- A restarted server reads every proposal, claim and outcome back; nothing is
  kept only in memory. A claim whose executor stopped stays `executing` until
  its lease lapses, and approving again then recovers the effect by the rules
  in "Execution" below.

The database replaces the per-proposal JSON ledger files M3's first batch kept
in `connector-proposals/`; that directory remains, holding only the approver
credential ("Who may decide" below). It is in the set every sandbox hides
(`ah_domain_types::agent_harbor_state`), and a sandbox can hide only what
exists when it starts, so **only the directory's owner creates it**,
owner-only and with the approver credential inside, before any session can
launch: the daemon when it starts (any server whose configuration names the
directory does the same when it is built), and **every launcher before it builds
any sandbox, whether or not the launch has a connector** (`ah agent start`,
which the daemon's tasks also run, and `ah sandbox run`, which sandbox jobs and
execution sessions run); the launch is refused if it cannot. A sandbox that
started before the directory existed could otherwise create it and an approver
credential of its own, and its owner cannot tell a credential it wrote from one
another process of the same user wrote, so it would adopt it. As a backstop for
sandboxes built elsewhere, the Linux sandbox itself creates the daemon's empty
`connector-proposals/` (owner-only) before it forks, so the directory it hides
always exists; the owner then writes the credential inside, where no running
sandbox can see it. Request handling never creates the directory or the
credential, so a requesting agent can never be the one that creates them; a
request against a missing directory fails closed (holding a proposal is
refused, as is a decision). Opening the directory refuses one that is a
symbolic link, is owned by another user than the server's, or is accessible to
other users. _(Amended in M3; approved 2026-11-08 by operator, relayed by
fm-mgr. The proposal store replaced the ledger files in M3's second batch:
approved 2026-11-08 by operator, relayed by fm-mgr, decision A.)_

**Hosted row-level security.** Proposals are a single-operator feature (below,
"Scope"), so no hosted serving path reads or writes either table. Both are
class U in [Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md#classes),
the class of every other single-operator table: `ah-migrate` converges each to
the forced tenant floor on `org_id` (row-level security enabled and forced, the
signed-organization `ah_tenant_isolation` policy and the gated
`ah_maintenance_read` policy) with no request, worker or delivery-worker
authority at all, and the real-hosted boot posture check refuses a server whose
catalog has drifted from that. A hosted accessor would get "permission
denied", not another organization's rows, until it is designed, signed and
granted; and beneath the missing grant the floor itself keeps organizations
apart (`hosted_connector_proposals_are_unserved_and_tenant_floored`). The
single-operator store does not run in a signed tenant transaction: it scopes
every statement to its organization with `org_id = ?`.
_(Specified in M3; approved 2026-11-08 by operator, relayed by fm-mgr:
decision A.)_

**Amounts.** With an `amount_field` (`$.amount_usd`) the field must be a JSON
**number** between 0 and 10^12 in the arguments: a missing field, `null`, a
string (`"150"`), a boolean, a negative or non-finite number refuses the call
(nothing is written, nothing recorded). The amount is in USD, as the field's name
says.

**Routing.** `OrgContext::escalation_levels(category)` gives the chain as an
ordered list of levels, each a role and the people holding it. With an amount, a
person _covers_ it when their spend envelope does (`MonthlyUsd::covers`, the
per-request ceiling: [Organizational Context](Organizational-Context.md#escalation-and-spend-envelope-consumption)
defers cumulative tracking, and no second spend engine is built here), and a role
nobody holds yet covers it when its own `[spend]` envelope does. The proposal is
routed to the **first level with an approver who covers it**: an amount over the
first role's envelope goes straight to the next level instead of waiting on
someone who could not approve it. A category with no chain routes to the people
holding its grant. The route is recorded (`routing.outcome`: `unrestricted` for a
solo workspace, `routed`, `envelope_exhausted` when people exist but no envelope
covers the amount, `no_approver`); in the last two the proposal is still held and
the people the chain names are told, and nobody can approve it until the org
changes (rejecting still works).

**The notification.** One `DraftApproval` notice per covering person with an
account (`ah_user_ids`); a person with no account, and a role nobody holds, is
notified by role; a solo workspace by the fixed `session_approver` role. The
notice carries the proposal id, tool, category, amount, department, artifact
path and the whole chain, is correlated by the proposal id, and has a stable
idempotency key per proposal, level and recipient. Its trust is `external`: the
payload is the agent's. It is published through the server's notification router
(the same seam the moderated-driving queue uses); with no notification store (the
OSS default) the proposal is still listed and decidable, and nothing is pushed.

**Who may decide.** Authorization is checked against the org context **as it is
at decision time**. A person in the category's chain, or holding its grant, may
approve or reject; approving a proposal with an amount also needs the person's
own envelope to cover it; rejecting needs no envelope (declining a spend is not a
spend). A principal bound to nobody decides nothing in a restricted org. A solo
workspace (no `[org]` sections) is unrestricted, and so is the **local owner**: an
unauthenticated caller on the single-user default tenant **that presents the
local approver credential**. Unauthenticated alone is not the owner, because the
requesting agent reaches the same API unauthenticated and the write gate exists
to stop it performing the effect itself. The credential is `approver.token` in
the connector proposal directory (owner-only, 244 random bits, never
overwritten), created with the directory by its owner before any session can
launch (see "The proposal store is what runs"), never by a request: the check only reads it, and with no
credential on disk nothing an unauthenticated caller sends matches. It is sent
as the `X-AH-Proposal-Approver` header and compared in constant time.
`ah proposals approve|reject` reads it (never creates it) from the connector
proposal directory beside the database of this machine's running daemon, as the daemon's
PID file advertises it, and sends it **only to that daemon**, never to another
server; aimed at this daemon with no credential readable, the command fails and
says so. The directory is hidden from every sandbox, so a sandboxed agent
can neither read the credential nor, through `ah`, present it. A decision from
an unauthenticated caller without it is `403` and changes nothing; a signed-in
principal is checked against the org chain as above and needs no credential. A
malformed org configuration refuses the decision, and holding a proposal (`422`),
fail closed; the configuration's error is logged by the server and not returned
to the caller, who on `POST /api/v1/proposals` is the requesting agent.
_(Amended in M3; approved 2026-11-08 by operator, relayed by fm-mgr.)_

**Escalation, not approval.** An approval over the caller's envelope is refused
(`403`), recorded on the proposal (`escalations[]` and an `## Escalation`
section) and a `DraftApproval` notice goes to the next chain level whose envelope
covers the amount. Repeated attempts by one person record once.

**Execution.** Approval is one compare-and-swap transition in the proposal store
that both records the decision and **claims the effect**, so of two concurrent
approvals exactly one wins and the other finds the proposal decided. The held call is then performed by
the server's shared operation executor's integration-effect path
(`crates/ah-rest-server/src/operation_effects.rs`, `Graph-Workflows.md` GW2): the
operator registers an integration action under the **tool's name**
(`[operations.integration-actions."stripe.refunds.create"]`; the action's URL is
the connector's streamable-HTTP MCP endpoint), and the request is the MCP
`tools/call` JSON-RPC with the proposal id as the idempotency key (the same on
every attempt) in the action's idempotency header. A payload cannot choose its
target or credential; redirects are never followed; an approval whose tool has no
registered action is refused (`422`) before anything is claimed. A 2xx answer
whose body reports a tool failure (a JSON-RPC `error`, or `isError: true`) is a
failed effect, not a performed one. Outcomes:

| Outcome             | Receipt `outcome`  | State                                      |
| ------------------- | ------------------ | ------------------------------------------ |
| 2xx, tool ok        | `effect_performed` | `executed`: the effect happened once       |
| answered otherwise  | `execution_failed` | `failed`, not retryable, never re-sent     |
| never connected     | `dispatch_failed`  | `failed`, retryable: approving again sends |
| no answer           | -                  | recovered below, else `ambiguous`          |
| `502`, `503`, `504` | -                  | recovered below, else `ambiguous`          |

A lost answer is recovered only as the registration allows: re-sent under the same
key to an `idempotent` receiver (at most three sends), or looked up through its
`reconcile-url` and, if it did not happen, sent again; otherwise the effect is
`ambiguous` and **is not re-sent**, because that could do it twice. Approving an
approved proposal again resumes only an unfinished effect (a send that never left,
an ambiguous or a lapsed claim, which goes through the same recovery rules first);
an **executed** proposal refuses the replay (`409`) and nothing is sent.

A `502`, `503` or `504` answer is a gateway's or proxy's, and does not show
whether the connector behind it acted (the request may have been forwarded
before it gave up), so it is treated as a lost answer, never as a definite
failure.

**The claim.** Each claim of an effect carries a random claim token and a
**lease**: how long it is held before another approval may take it over. The
lease is at least the executor's worst-case time to finish (the action's
timeout for each of up to three sends, a reconciliation lookup after each and
one before the first, plus a minute) and never under two minutes. Only the
executor holding the current claim token can record the outcome: an executor
that outlived its lease, whose claim a later approval took over, cannot
overwrite what the newer claim records (its approval answers `409`, and its
outcome is logged and kept, superseded, in its own effect-log row). _(Amended in M3; approved 2026-11-08 by operator, relayed by fm-mgr.)_

**Scope.** Proposals are a single-operator feature (a multi-tenant server answers
`404`): the integration action is the operator's own, with the operator's
credentials. The executor path is the integration-effect function, not a task
`integration` operation: a direct launch (`ah claude --with stripe-finance`) has
no task to hold an operation. A proposal's durable record, and its effect's, is
therefore the proposal store (`connector_proposals` and its effect log
`connector_proposal_effects`), not `task_operations` (the GW2 operation log of
task operations). _(Amended in M3: decision A.)_

## Catalog of Built-In Department SaaS Connectors

### 1. Finance & Billing Connectors (`--with finance-suite`)

| Connector ID            | External System       | Auth Kind (`ah credentials`)          | Read-Only Capabilities (Default)                                                                                       | Write-Gated Capabilities (`spend.approve`)                                                             | Webhook / Polling Triggers                                                                                           |
| ----------------------- | --------------------- | ------------------------------------- | ---------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------- |
| `stripe-finance`        | Stripe Billing & Core | `api_key` (`rk_live_...` restricted)  | Balance, payouts, invoices, subscriptions, MRR/ARR cohorts, churn reasons, disputes, Radar fraud warnings              | Credit notes, customer refunds (with `$.amount_usd` spend-envelope check), dispute evidence upload     | `Stripe-Signature` HMAC webhook: `invoice.payment_failed`, `charge.dispute.created`, `customer.subscription.deleted` |
| `quickbooks-accounting` | QuickBooks Online     | `oauth_subscription` (Intuit OAuth2)  | Chart of accounts, general ledger, trial balance, P&L, balance sheet, vendor bills, uncategorized bank feed items      | Draft journal entries, vendor bill categorization proposals, draft customer invoices                   | Intuit HMAC webhook + scheduled `0 6 * * *` uncategorized-transaction poll                                           |
| `xero-accounting`       | Xero Accounting       | `oauth_subscription` (Xero OAuth2)    | Bank transactions, multi-currency FX ledger, aged payables/receivables, tracking categories, tax summary reports       | Draft bill creation, bank rule match proposals, draft credit notes                                     | `x-xero-signature` HMAC webhook (`INVOICE.UPDATED`, `BANKTRANSACTION.CREATED`)                                       |
| `mercury-brex-treasury` | Mercury & Brex        | `bearer_token` (read-only API tokens) | Checking/treasury account balances, daily settlement statements, corporate card receipts, burn rate & runway telemetry | **None** (`forbidden_tools = ["*"]` for all wire/ACH/transfer mutations; strictly read-only by design) | Scheduled `0 5 * * *` statement export into `departments/finance/inbox/` + large-debit alert trigger                 |

### 2. Marketing, Growth & CRM Connectors (`--with marketing-suite`)

| Connector ID                      | External System                     | Auth Kind (`ah credentials`)              | Read-Only Capabilities (Default)                                                                                                 | Write-Gated Capabilities (`publication.approve`)                                                            | Webhook / Polling Triggers                                                                                  |
| --------------------------------- | ----------------------------------- | ----------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------- |
| `hubspot-crm`                     | HubSpot CRM & Marketing Hub         | `oauth_subscription` or `bearer_token`    | Contacts, companies, deals, pipeline velocity, stage conversion funnels, email campaign engagement metrics                       | Deal stage transitions, contact note/task logging, marketing email draft creation & sequence enrollment     | `X-HubSpot-Signature-v3` webhook: `deal.propertyChange`, `contact.creation`, `form.submission`              |
| `salesforce-crm`                  | Salesforce Sales Cloud              | `oauth_subscription` (Connected App PKCE) | Bounded SOQL read queries (`Account`, `Opportunity`, `Contact`, `Task`), pipeline hygiene audits, renewal risk summaries         | Opportunity stage/next-step update proposals, call-prep briefing notes attached to records                  | Salesforce Platform Event / CDC polling adapter on `OpportunityChangeEvent`                                 |
| `google-analytics-search-console` | Google Analytics 4 & Search Console | `oauth_subscription` (Google OAuth2)      | GA4 acquisition/conversion funnels, landing-page bounce rates, Search Console keyword impressions, CTR regressions, crawl errors | **None** (pure telemetry & SEO/GEO intelligence connector feeding `specs/Marketing/` and `llms.txt` audits) | Scheduled `0 7 * * *` CTR/traffic anomaly detector triggering `marketing-ops-cycle`                         |
| `cms-social-publisher`            | Ghost, WordPress, Webflow, X, LI    | `api_key` / `oauth_subscription`          | Existing posts, sitemap inventory, scheduled queue status, post engagement analytics, broken-link verification                   | Staging draft upload (unrestricted preview) + live publication to production CMS or social channels         | Post-publish engagement poll (`+2h`, `+24h`, `+7d`) feeding outcomes back into the Marketing knowledge base |

### 3. Legal, Ops & Knowledge Connectors (`--with legal-suite`)

| Connector ID              | External System                | Auth Kind (`ah credentials`)            | Read-Only Capabilities (Default)                                                                                                  | Write-Gated Capabilities (`legal.approve` / `publication.approve`)                                     | Webhook / Polling Triggers                                                                                   |
| ------------------------- | ------------------------------ | --------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------ |
| `google-workspace-docs`   | Google Docs, Drive & Sheets    | `oauth_subscription` (Google Workspace) | Read shared folders, export Docs as Markdown with comment threads and suggested edits, read Sheets financial/ops tables           | Propose tracked-change replies/suggestions on Google Docs (`legal.approve` for legal folders)          | Drive `changes.watch` push notification / polling cursor on designated intake folders                        |
| `notion-knowledge`        | Notion Workspaces & Databases  | `bearer_token` / `oauth_subscription`   | Read pages, query structured databases (vendor registries, compliance checklists, product roadmaps), mirror to workspace Markdown | Propose page updates or database row mutations synchronized from committed workspace specs             | Notion database `last_edited_time` cursor poll into `departments/ops/`                                       |
| `docusign-pandadoc-legal` | DocuSign eSignature & PandaDoc | `oauth_subscription` / `api_key`        | List envelopes/documents, download counterparty MSAs/DPAs/NDAs into `departments/legal/msas/`, extract clause deviations          | Create draft envelope from approved template, send redlined counterparty response or signature request | `X-DocuSign-Signature-1` / PandaDoc HMAC webhook: `envelope-sent`, `envelope-completed`, `envelope-declined` |

### Department Preset Bundles

For convenience, three meta-extensions (`categories = ["department-preset"]`,
using `depends_on` from [Enabled Practices](Enabled-Practices.md)) enable an
entire department's connector stack at once:

- `--with finance-suite` → enables `stripe-finance`, `quickbooks-accounting`,
  `mercury-brex-treasury`, and the `accounting-operations` practice.
- `--with marketing-suite` → enables `hubspot-crm`,
  `google-analytics-search-console`, `cms-social-publisher`, and the
  `marketing-operations` practice.
- `--with legal-suite` → enables `docusign-pandadoc-legal`,
  `google-workspace-docs`, and `notion-knowledge`.

✓ `legal-suite` is packaged (M6, agent-proposed, pending human approval):
its `depends_on` is exactly those three connectors. `finance-suite` and
`marketing-suite` wait on operator decision K (their practices exist as no
Extension).

## CLI, REST, and WebUI Surface

### CLI (`--with <connector>` and `ah proposals`)

```text
# Launch an agent session with specific SaaS connectors enabled
ah claude --with stripe-finance --with mercury-brex-treasury "Reconcile October Stripe payouts against Mercury settlements"
ah codex --with marketing-suite "Audit Search Console CTR regressions and draft a Ghost blog update"

# Initialize a workspace with a template and department connectors
ah workspace init --template finance-and-legal --with finance-suite --with legal-suite

# Inspect and act on write-gated SaaS tool proposals
ah proposals list [--department <dept>] [--status pending|approved|rejected] [--json]
ah proposals show <PROPOSAL_ID>
ah proposals approve <PROPOSAL_ID> [--note <TEXT>]
ah proposals reject <PROPOSAL_ID> --note <REASON>
```

### `--with` Selection

✓ `--with <CONNECTOR>` is the existing per-launch `--with <EXTENSION>` of
[Extensions](Extensions.md) (repeatable; `name[@version][:key=value,…]`), on
every surface that takes it: `ah claude|codex|… --with`, `ah agent start
--with`, `ah task create --with`, the REST `extras.with` of a task, and
`ah workspace init --template … --with` (also `ah repo init --template`). All
of them resolve a name through the same layered store (installed Extensions over
the built-ins) and the same expansion
(`ah_extensions::with_selection::expand_connector_selection`):

1. **Expansion.** A requested `saas-connector` or `department-preset` Extension
   brings its **transitive `depends_on` closure**: `--with finance-suite`
   selects `finance-suite`, `stripe-finance`, `quickbooks-accounting`,
   `mercury-brex-treasury` and the `accounting-operations` practice, and
   whatever those depend on in turn. The result is deterministic (the requested
   references in the order given, then dependencies depth first, each manifest's
   `depends_on` in declaration order), deduplicated by Extension name (an
   explicitly requested reference such as `stripe-finance@1.2.0` wins over the
   bare dependency name) and cycle-safe (a name already visited is not expanded
   again). `--with` of any other Extension is not expanded: its unmet
   `depends_on` is still refused by the final enablement-resolution step.
2. **Fail closed.** A name no store resolves, or a `depends_on` Extension of a
   requested connector or preset that no store resolves, is refused **before
   anything is materialized or any credential is injected**, with an error that
   lists the known Extensions. There is no "ignore unknown connector" mode. At
   most 64 `--with` entries are accepted per launch or task request (a larger
   request is refused before any lookup), so an untrusted REST body cannot make
   the expansion do unbounded work.
   (`ah workspace init --with` keeps its one pre-existing allowance: a
   connector the chosen template recommends but that is not installed yet is
   recorded in `workspace_template.connectors` and not enabled.)
3. **Then the ordinary pipeline.** The expanded set goes through the unchanged
   enablement resolution: `--without` still removes a name and wins, the
   disabled-state and paid-SKU clamps and the monotonic policy floor still
   apply (a connector holds credentials and an MCP server, so a workspace file
   cannot self-grant it), and the final step still refuses a preset whose
   member was removed with `--without`.
4. **Materialization.** The effective connector's skills, MCP servers and
   credential declarations are materialized exactly as for any Extension.
   ✓ The **tool gateway and proposals are enforced at launch** (M3): a connector's
   stdio MCP server is launched behind `ah extensions connector-gateway`, and a
   connector server that cannot be proxied (`http`/`sse`) refuses the launch. The
   egress lock and secret shielding of the connector's policy are delivered by M2
   as libraries and are not yet active in a running session (see "Delivered by M2,
   and what is not").

The four finance connectors (M4), the four marketing and CRM connectors
(M5) and the three legal and knowledge connectors (M6) are packaged as
built-in Extensions, and so is the `legal-suite` preset, whose dependencies
are exactly the three legal connectors (the `finance-suite` and
`marketing-suite` presets wait on decision K, because their practices exist
as no Extension). Until then `--with` works for any installed Extension of
those categories.

### WebUI Surface

1. **Marketplace & Settings → Department Connectors Tab:**
   Filters Extensions by `categories = ["saas-connector", "department-preset"]`,
   grouped into **Finance & Billing**, **Marketing & CRM**, and **Legal &
   Knowledge**. Each card displays its vault credential health badge (`Connected`,
   `Token Expired`, `Needs Setup`), active access policy (`read-only` vs.
   `write-gated`), allowed egress hosts, and a one-click **Configure Credentials**
   wizard.
2. **Inbox & Proposals Queue (`webui/app/src/routes/(app)/`):**
   Write-gated tool calls (e.g., a proposed $150 Stripe refund, a QuickBooks
   adjusting journal entry, a CMS blog post, or a DocuSign MSA redline) render
   rich domain-specific diff cards showing the exact API parameters, the
   requesting agent session, the required authority badge (`spend.approve`,
   `publication.approve`, `legal.approve`), the remaining role spend envelope,
   and **Approve & Execute** / **Reject with Feedback** actions.

✓ Read-only parts of both, built in M6 (agent-proposed, pending human
approval). The Marketplace route (`webui/app/src/routes/(app)/marketplace.tsx`)
has a **Department Connectors** tab beside its Extras tab. It reads the
connector and preset catalogs (`GET /api/v1/extensions?category=saas-connector`
and `?category=department-preset`, [REST: Extensions](REST-Service/API.md#extensions))
and groups them:

- a connector by its `[connector_policy] department`: `finance` in **Finance
  & Billing**, `marketing` in **Marketing & CRM**, and `legal` and `ops` in
  **Legal & Knowledge** (the catalog's "Legal, Ops & Knowledge": the Notion
  connector serves `ops`). A connector of any other department, which an
  installed Extension may declare, is shown in a fourth group, **Other
  Departments**, so that no connector is hidden;
- a preset in the group all of its listed members share; a preset whose
  members span groups, or none of whose members is listed, is in **Other
  Departments**. A member that no catalog entry lists is shown as not
  offered.

Each connector card shows its access-policy mode (the catalog's `accessMode`:
the mode a launch uses unless an option value overrides it, marked as a
default when an option selects it), its allowed egress hosts, and its
read-only, write-gated (each with its approval category) and forbidden tools.
Below the groups, the held write-gated calls of `GET /api/v1/proposals`
(filtered by status, `pending` first) are shown as read-only cards: the exact
arguments that run on approval (one row per leaf, values as JSON), the
requesting session, the approval-category badge, the amount, the approval
route (`routing.levels` with their people, who covers the amount, and the
notified level), escalations, the decision, and the execution state with its
receipt. A server that answers `404` (a multi-tenant server) is reported as
serving no proposals.

Not built, because open operator decisions govern them: the vault credential
health badge and the "remaining role spend envelope" (decision R: no endpoint
reports credential status, and no ledger holds a remaining envelope), the
**Configure Credentials** wizard (decisions H and F), and any way to decide a
proposal from the WebUI, including the **Approve & Execute** / **Reject with
Feedback** actions (decision Q).

## Cross-References

- [Extensions](Extensions.md) — `extension.toml` manifest schema, `depends_on`, options, and credential injection
- [Workspace Templates](Workspace-Templates.md) — `solo-full-company`, `marketing-and-docs`, and `finance-and-legal` templates that recommend these connectors
- [Organizational Context](Organizational-Context.md) — `spend.approve`, `publication.approve`, and `legal.approve` authority grants and escalation chains
- [Credentials Management](Credentials-Management.md) — `ah credentials add --service` vault storage and encryption
- [Outbound Secret Shielding](Outbound-Secret-Shielding.md) — reversible PII/secret tokenization in the MITM proxy
- [Trigger Bindings](Trigger-Bindings.md) — inbound webhook verification and polling cursors
- [CLI: Proposals](CLI/proposals.md) and [REST: Proposals](REST-Service/API.md#proposals-write-gated-connector-tool-calls) — listing, showing, approving and rejecting held calls; the connector gateway
- [Graph Workflows](Graph-Workflows.md) — the shared operation executor's integration-effect path an approval runs the held call through
- [Accounting-Operations](../ah-lib/skills/Accounting-Operations.md) & [Marketing-Operations](../ah-lib/skills/Marketing-Operations.md) — department operating loops

## Implementation

Delivered so far (M0 to M3, and the decision-independent parts of M4, M5
and M6; the triggers and the finance and marketing presets are later):

- Manifest schema, validation and `--with` selection: [`crates/ah-extensions/src/schema.rs`](../crates/ah-extensions/src/schema.rs), [`crates/ah-extensions/src/with_selection.rs`](../crates/ah-extensions/src/with_selection.rs)
- The exact-host rule shared by the manifest and the broker: [`crates/ah-domain-types/src/egress_host.rs`](../crates/ah-domain-types/src/egress_host.rs)
- OAuth sign-in, the sealed bundle and the broker hand-off: [`crates/ah-cli/src/credentials/service_oauth.rs`](../crates/ah-cli/src/credentials/service_oauth.rs), [`crates/ah-cli/src/credentials/service_credentials.rs`](../crates/ah-cli/src/credentials/service_credentials.rs)
- Destination lock: [`crates/ah-credential-broker/src/destination.rs`](../crates/ah-credential-broker/src/destination.rs); placeholder substitution and refresh: [`crates/ah-credential-broker/src/relay.rs`](../crates/ah-credential-broker/src/relay.rs)
- Shield registry and tokenizer: [`crates/ah-active-proxy/src/shield/`](../crates/ah-active-proxy/src/shield/)
- Tool-tier decision: [`crates/ah-extensions/src/capability.rs`](../crates/ah-extensions/src/capability.rs) (`evaluate_connector_tool`)
- Proposals (artifact, approver credential directory, routing, authority, state machine): [`crates/ah-extensions/src/proposal/`](../crates/ah-extensions/src/proposal/); escalation levels: [`crates/ah-org-context/src/lib.rs`](../crates/ah-org-context/src/lib.rs) (`OrgContext::escalation_levels`)
- The proposal store (both database backends): the tables and their compare-and-swap writes in [`crates/ah-local-db/src/connector_proposals.rs`](../crates/ah-local-db/src/connector_proposals.rs) and migration `20261113000900_connector_proposals`, the state machine over them in [`crates/ah-rest-server/src/proposal_store.rs`](../crates/ah-rest-server/src/proposal_store.rs); the hosted floor in `UNSERVED_TENANT_TABLES` ([`crates/ah-migrate/src/lib.rs`](../crates/ah-migrate/src/lib.rs)) and its boot check ([`crates/ah-rest-server/src/dependencies.rs`](../crates/ah-rest-server/src/dependencies.rs))
- Gateway endpoint, proposal reads and approve/reject with execution: [`crates/ah-rest-server/src/handlers/proposals.rs`](../crates/ah-rest-server/src/handlers/proposals.rs); the shared effect executor: [`crates/ah-rest-server/src/operation_effects.rs`](../crates/ah-rest-server/src/operation_effects.rs)
- The connector server framework (M4): [`crates/ah-mcp-connector/`](../crates/ah-mcp-connector/) (`server.rs` the stdio MCP server, `handler.rs` the handler trait, `http.rs` the proxy-aware client, `cli.rs` the command line; `test_support.rs`, built only with `test-hooks`, holds the fixture-replay server and the intercepting proxy fixture)
- The finance connectors (M4): [`crates/ah-mcp-connector/src/connectors/`](../crates/ah-mcp-connector/src/connectors/) (one module per connector; `normalize.rs` the record shapes); the packages: [`ah-lib/extensions/stripe-finance/`](../ah-lib/extensions/stripe-finance/), [`quickbooks-accounting/`](../ah-lib/extensions/quickbooks-accounting/), [`xero-accounting/`](../ah-lib/extensions/xero-accounting/), [`mercury-brex-treasury/`](../ah-lib/extensions/mercury-brex-treasury/)
- The marketing and CRM connectors (M5): `hubspot.rs`, `salesforce.rs` (bounded SOQL), `google_analytics.rs` (CTR anomaly detection) and `cms_social.rs` (local preview) in the same directory, with the shared JSON client `JsonApi` in `support.rs`; the packages: [`ah-lib/extensions/hubspot-crm/`](../ah-lib/extensions/hubspot-crm/), [`salesforce-crm/`](../ah-lib/extensions/salesforce-crm/), [`google-analytics-search-console/`](../ah-lib/extensions/google-analytics-search-console/), [`cms-social-publisher/`](../ah-lib/extensions/cms-social-publisher/)
- The legal and knowledge connectors (M6): `google_workspace.rs` (Docs as Markdown), `notion.rs` (the one-way mirror), `docusign_pandadoc.rs` and `contract_clauses.rs` (the clause diff), with the Markdown rendering in `markdown.rs`; the packages: [`ah-lib/extensions/google-workspace-docs/`](../ah-lib/extensions/google-workspace-docs/), [`notion-knowledge/`](../ah-lib/extensions/notion-knowledge/), [`docusign-pandadoc-legal/`](../ah-lib/extensions/docusign-pandadoc-legal/), and the preset [`legal-suite/`](../ah-lib/extensions/legal-suite/)
- The Department Connector catalog (M6): [`crates/ah-rest-server/src/handlers/connector_catalog.rs`](../crates/ah-rest-server/src/handlers/connector_catalog.rs) (served by `list_extensions` in `workspace_templates.rs`), its wire types in [`crates/ah-rest-api-contract/src/connector_catalog.rs`](../crates/ah-rest-api-contract/src/connector_catalog.rs); the WebUI tab in [`webui/app/src/components/marketplace/DepartmentConnectors.tsx`](../webui/app/src/components/marketplace/DepartmentConnectors.tsx) and `ConnectorProposalCard.tsx`, over the view-models `department-connectors-vm.ts` and `connector-proposal-card-vm.ts` in `webui/app/src/viewmodel/`
- The stdio interceptor and `ah proposals`: [`crates/ah-cli/src/extras/gateway.rs`](../crates/ah-cli/src/extras/gateway.rs), [`crates/ah-cli/src/proposals_cmd.rs`](../crates/ah-cli/src/proposals_cmd.rs); launch wiring: [`crates/ah-extensions/src/gateway_launch.rs`](../crates/ah-extensions/src/gateway_launch.rs)

## Key Integration Tests

- [`service_credentials.rs`](../crates/ah-cli/src/credentials/service_credentials.rs) `test_service_credential_oauth_bundle_seals_and_refreshes_in_broker`: PKCE sign-in against a loopback mock issuer, sealing, out-of-process refresh of an expired token with rotation re-sealed, and no refresh token in anything the sandbox is given
- [`destination.rs`](../crates/ah-credential-broker/src/destination.rs) `test_egress_broker_refuses_credential_substitution_on_non_allowlisted_host`, and the SNI/Host, case, trailing-dot, punycode, userinfo and redirect tables beside it
- [`escape.rs`](../crates/ah-credential-broker/src/escape.rs) `test_department_shield_patterns_tokenize_iban_ein_and_crm_pii`: department data is tokenized before the outbound LLM request and cannot be rehydrated in a `third_party_no_store` session
- [`gateway.rs`](../crates/ah-cli/src/extras/gateway.rs) `test_connector_gateway_allows_read_only_and_rejects_forbidden_tools`: drives the production stdio proxy (`run_proxy`, which decides on `evaluate_connector_tool`) in front of a recording stdio connector. Read-only tools reach the connector and its answers (an error included) reach the agent unchanged; forbidden tools (Stripe payouts, transfers, account deletion, a treasury connector's catch-all) and unclassified names are refused and never reach it; a write-gated tool is held, not forwarded
- [`gateway.rs`](../crates/ah-cli/src/extras/gateway.rs) `test_gateway_tools_list_hides_forbidden_and_unclassified_tools` (with `every_page_of_a_paginated_tools_list_is_filtered`, `only_answers_to_the_agents_tools_list_requests_are_rewritten` and `an_unparseable_tools_list_answer_fails_closed`): `tools/list` through the production proxy lists exactly the read-only and write-gated tools, each byte for byte the connector's, on every page; other connector output is relayed byte-identical; an answer that cannot be filtered becomes an error; a hidden tool is still refused when called
- [`connector_gateway_cli.rs`](../crates/ah-cli/tests/connector_gateway_cli.rs) `e2e_gateway_tools_list_through_the_ah_binary_lists_only_callable_tools`: the same through the `ah` binary
- [`lib.rs`](../crates/ah-org-context/src/lib.rs) `test_write_gated_tool_creates_proposal_artifact_and_routes_to_escalation_chain`: a held refund and a CMS post write their artifacts under `departments/<dept>/outbox/`, check the role spend envelope, escalate past an envelope to the next chain level and notify the chain, with the connector never called
- [`workspace_cmd.rs`](../crates/ah-cli/src/workspace_cmd.rs) `test_approving_proposal_executes_effect_once_with_idempotency_receipt`: `ah proposals approve` executes the held call once under the proposal id, appends the receipt, and refuses a replay
- [`connector_gateway_cli.rs`](../crates/ah-cli/tests/connector_gateway_cli.rs) `e2e_gateway_holds_write_calls_and_proposals_approve_runs_them_once`: the same through the `ah` binary, with the stdio gateway in front of a stand-in MCP server
- [`connector_proposal_store.rs`](../crates/ah-rest-server/tests/connector_proposal_store.rs) `proposal_store_on_sqlite`, `proposal_store_on_postgres`: on both database backends, concurrent approvals claim an effect once, concurrent take-overs of a lapsed claim claim it once, a superseded executor's outcome is refused and kept in the effect log, and proposals and claims are read back after the database is reopened (with the storage-level [`connector_proposals.rs`](../crates/ah-local-db/tests/connector_proposals.rs) beneath it)
- [`connector_proposals.rs`](../crates/ah-rest-server/tests/connector_proposals.rs) `a_claim_left_by_a_stopped_server_is_recovered_from_the_database_after_a_restart`: a server restarted over the database recovers a stopped server's claims, never re-sending an effect to a non-idempotent receiver
- [`hosted_rls_boot.rs`](../crates/ah-rest-server/tests/hosted_rls_boot.rs) `hosted_connector_proposals_are_unserved_and_tenant_floored`: on hosted PostgreSQL the request login reaches neither table, the tenant floor keeps one organization's proposals from another's, and the boot refuses a drifted posture
- [`stdio_server.rs`](../crates/ah-mcp-connector/tests/stdio_server.rs) `stdio_initialize_list_and_call_round_trip_through_the_binary`, `malformed_json_rpc_is_answered_and_the_server_keeps_serving`, `the_binary_refuses_bad_command_lines_and_unknown_connectors_without_writing_to_stdout`: the built `ah-mcp-connector` binary over real pipes. It covers the lifecycle, `tools/list` with input schemas, `tools/call` results, tool errors and protocol errors, each malformed input's JSON-RPC error with serving continuing, and command-line refusals that leave stdout empty
- [`proxy_and_ca.rs`](../crates/ah-mcp-connector/tests/proxy_and_ca.rs) `the_client_reaches_the_api_through_https_proxy_trusting_the_extra_ca`, `without_the_extra_ca_the_intercepting_proxy_is_refused`, `only_https_proxy_routes_the_client_and_no_proxy_cannot_bypass_it`, `the_api_base_cannot_be_overridden_at_run_time`, `the_replay_server_answers_fixtures_records_requests_and_redirects_are_not_followed`: a TLS-intercepting `CONNECT` proxy with a per-test CA stands in for the broker. The client reaches the API only through `HTTPS_PROXY`, trusts the extra CA and no other, sends the credential as a bearer header, and is not redirected by any environment variable, argument or path
- [`finance_connectors.rs`](../crates/ah-mcp-connector/tests/finance_connectors.rs): each finance connector, through the built binary and an intercepting proxy replaying hand-authored fixtures, lists exactly its manifest's tiers in each mode, calls each read endpoint with the bearer credential and normalises the answer; a write tool is never executed and a missing credential sends nothing
- [`finance_write_functions.rs`](../crates/ah-mcp-connector/tests/finance_write_functions.rs): each write function sends exactly the approved request with the idempotency key, and refuses (sending nothing) a non-USD charge, an unbalanced entry or a draft whose lines do not sum to the approved total
- [`finance_gateway_policy.rs`](../crates/ah-mcp-connector/tests/finance_gateway_policy.rs): the production gateway proxy with the packaged `stripe-finance` policy in front of the binary passes a read, refuses a payout and holds a refund as a `spend.approve` proposal on a real server
- [`builtin.rs`](../crates/ah-extensions/src/builtin.rs) `finance_connector_tests`: the four packages validate, the treasury connector has no write tier, write tools route to `spend.approve` with their amount fields, shield patterns resolve, `--with` expands each, and a launch refuses each credentialed write-gated one (decision C)
- [`marketing_connectors.rs`](../crates/ah-mcp-connector/tests/marketing_connectors.rs): each marketing and CRM connector, through the built binary and an intercepting proxy replaying hand-authored fixtures, lists exactly its manifest's tiers in each mode, reaches each read endpoint with its own bearer credential and normalises the answer (pipeline summary, CTR regressions, local preview sending nothing); the Salesforce connector sends nothing; a write tool is never executed, a staging-draft tool is listed in no mode and never run (decision P), and a missing credential sends nothing
- [`marketing_write_functions.rs`](../crates/ah-mcp-connector/tests/marketing_write_functions.rs): each write function sends exactly the approved request and returns its idempotency key, refusals send nothing, and the bounded Salesforce reads run in process
- [`marketing_gateway_policy.rs`](../crates/ah-mcp-connector/tests/marketing_gateway_policy.rs): the production gateway proxy with the packaged `cms-social-publisher` policy in front of the binary passes a read, refuses a deletion and an unclassified staging draft, and holds a publication as a `publication.approve` proposal on a real server
- [`builtin.rs`](../crates/ah-extensions/src/builtin.rs) `marketing_connector_tests`: the four packages validate, the analytics connector is read-only at the floor, write tools route to `publication.approve`, staging drafts are in no tier, egress hosts are the fixed hosts, shield patterns resolve, `--with` expands each, and a launch refuses each credentialed write-gated one (decision C)
- [`legal_connectors.rs`](../crates/ah-mcp-connector/tests/legal_connectors.rs): each legal and knowledge connector, through the built binary and an intercepting proxy replaying hand-authored fixtures, lists exactly its manifest's tiers in each mode; Google Docs come back as Markdown with suggestions and comment threads, Notion pages as a Markdown mirror, PandaDoc documents as contract records; the clause diff and DocuSign send nothing; the decision-O tools are listed in no mode and never run; a missing credential sends nothing
- [`legal_docusign_in_process.rs`](../crates/ah-mcp-connector/tests/legal_docusign_in_process.rs): the DocuSign listing sends exactly the documented request and pages by position, refusals send nothing, and a handler given a DocuSign client lists and runs no write tool
- [`legal_gateway_policy.rs`](../crates/ah-mcp-connector/tests/legal_gateway_policy.rs): the production gateway proxy with the packaged `docusign-pandadoc-legal` policy in front of the binary passes a read, refuses a deletion, and refuses an unclassified draft and send with no proposal held on a real server
- [`builtin.rs`](../crates/ah-extensions/src/builtin.rs) `legal_connector_tests`: the three packages and `legal-suite` validate, all three connectors are read-only with a fixed mode and no catch-all, the decision-O tools are unclassified, egress hosts are the fixed hosts, shield patterns resolve, `--with` expands each and the preset, and decision C lets each launch
- [`connector_catalog.rs`](../crates/ah-rest-server/tests/connector_catalog.rs): over a real server and the real `ah-rest-client`, the connector catalog lists every built-in connector with its manifest's policy and access mode, the preset catalog lists `legal-suite` with its members, the template listing keeps its shape, and an unserved category is `400`
- [`marketplace-connectors.test.tsx`](<../webui/app/src/routes/(app)/__tests__/marketplace-connectors.test.tsx>): the Marketplace route's Department Connectors tab groups the catalog by department with each card's mode, hosts and tiers, and renders held proposals read-only (parameters, authority, route, decision, receipt) with no decision control

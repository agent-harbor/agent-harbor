---
title: Pre-Built Department SaaS Connectors and Extension Presets
status: Draft
last_updated: 2026-11-17
---

# Pre-Built Department SaaS Connectors and Extension Presets

<!-- cspell:words retagging attenuable esign docusign pandadoc quickbooks xero hubspot brex intuit soql webflow bluesky ga4 redline redlines battlecards unreviewed exfiltrated iban msas payables BANKTRANSACTION itin firstname lastname rehydrator clis svcb -->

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
│ • Tokenizes IBANs, routing #, EIN/SSN,    │  │ • Inspects [connector_policy] │
│   contact PII (shield_patterns) pre-LLM   │  │ • Read tool? ──► Execute      │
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
                                               │ Per-Session Egress Broker     │
                                               │ (launcher, outside sandbox,   │
                                               │  same uid; llm-api-proxy      │
                                               │  connector_broker)            │
                                               │ • HTTPS_PROXY + session CA    │
                                               │ • Bindings from ah-vault      │
                                               │   (declared service; M7d)     │
                                               │ • Refreshes OAuth2 token      │
                                               │ • Enforces destination host   │
                                               │   allowlist (api.stripe.com)  │
                                               │ • Withholds off-host redirect │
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
service = "stripe"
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

A connector's `[[credentials]]` entries carry `service`, the vault service
the credential is sealed under: the `--service` of the `ah credentials add
--service <service> --credential <name>` that seals it, and the `<svc>` of the
placeholder `ah_broker_ref:<service>:<name>` the session is given in its place
(operator decision H, option (a), approved 2026-11-19; this wording
approved 2026-11-21 by operator, relayed by fm-mgr). The broker binds a
placeholder to exactly
the vault entry `(name, service)`, the launch and the WebUI credential status
look the credential up under it, and `ah workspace init --with` prints it in
its setup hint. The Extension's own name (`stripe-finance`) is never a vault
service. `service` is optional on other Extensions' credentials, which are
then matched by name alone. The built-in connectors use the provider's name:
`stripe`, `quickbooks`, `xero`, `mercury`, `brex`, `hubspot`, `salesforce`,
`google-analytics`, `wordpress-com`, `webflow`, `x`, `linkedin`,
`google-workspace`, `notion`, `docusign` and `pandadoc`, the services their
READMEs seal under; the seven OAuth sign-in services of
[Vault Sealing & OAuth2 Flows](#vault-sealing--oauth2-flows-ah-credentials)
are among them, so a hinted `ah credentials add` starts the sign-in.

**The executor's write credential** (the write-scopes decision, option (b),
approved 2026-11-19 by operator, relayed by fm-mgr; this wording
approved 2026-11-21 by operator, relayed by fm-mgr). A connector's
`[[credentials]]` are the
session's, and they request read scopes only (`stripe-restricted-key` above).
The scopes an approved write-gated call needs belong to a second credential
that only the approved-call executor receives, declared in
`[[executor_credentials]]` with the shape of a `[[credentials]]` entry:

```toml
[[executor_credentials]]
name = "stripe-write-key"
service = "stripe"
kind = "api_key"
scopes = ["refunds:write", "credit_notes:write", "disputes:write"]
inject_as = { env = "STRIPE_API_KEY" }
```

It follows the rule decision L set for the server-only `credential` of
`[[trigger_adapters]]`, and [Trigger Bindings](Trigger-Bindings.md)' rule that
a source credential is never released to a run: an executor credential is
**never materialized into a session**. No launch path writes its placeholder
into any target or counts it among the credentials a session needs, and the
session's egress broker never binds it, so a request carrying its placeholder
through the session's broker is refused like any unbound placeholder. Only
the executor of an approved call ([Approval Proposals](#approval-proposals),
"Execution") binds it, in the broker it starts for that one call, and gives
the connector's server its placeholder in the declared variable. That is
usually the session credential's own variable, so the connector's code reads
one name and gets the read key in a session and the write key in the
executor. A sandbox escape past the gateway therefore holds only read scopes.
`ah credentials add --service stripe --credential stripe-write-key` seals it
like any other credential, and `ah workspace init --with` hints it too. The
credential status of decision R reports it with `role` `executor`, so the
WebUI card shows when it is missing (the operator's ruling of 2026-11-23 on
M4's QuickBooks credential-card question; this sentence agent-proposed,
pending human approval). The
rules are in [Manifest Validation Rules](#manifest-validation-rules).

Every built-in connector with write-gated tools declares one (M4/M5; the
list approved 2026-11-23 by operator (relayed by fm-mgr)): `stripe-write-key`,
`qbo-write-oauth` (`com.intuit.quickbooks.accounting`), `xero-write-oauth`
(`accounting.transactions`), `hubspot-write-oauth`, and one per provider of
`cms-social-publisher`. _(M6, agent-proposed, pending: the three legal and
knowledge connectors join the list with `google-workspace-write-oauth`
(`https://www.googleapis.com/auth/drive`), `notion-write-token`,
`pandadoc-write-oauth` (`read`, `write`) and `docusign-write-oauth`
(`signature`) once their write tiers are approved; § Legal and knowledge
connector handlers, "Write tools". `notion-knowledge` declares
`notion-write-token` since M6 S1 and `docusign-pandadoc-legal`
`pandadoc-write-oauth` since M6 S2, each built ahead of that approval.)_

**QuickBooks gives the session no credential** (operator decision on the M4
QuickBooks question, option 4, approved 2026-11-21 by operator, relayed by
fm-mgr; this text approved 2026-11-23 by operator (relayed by fm-mgr)). Intuit offers no scope narrower than
`com.intuit.quickbooks.accounting`
(<https://developer.intuit.com/app/developer/qbo/docs/learn/scopes>), so no
QuickBooks credential a session could hold would be read-only.
`quickbooks-accounting` therefore declares no `[[credentials]]` at all:
`qbo-write-oauth` is its only credential, and only the executor of an
approved call binds it. Every QuickBooks tool, the reads included, is in
`write_gated_tools`, so every QuickBooks call a session makes is held as a
proposal and runs, once approved, in the executor's sandbox with that
credential (§ Finance connector handlers, "QuickBooks: every call is an
approved call"). No session broker binds anything for QuickBooks, so no
request a session sends, through the gateway or around it, carries a
QuickBooks grant. The sentence above about a sandbox escape holding only
read scopes holds for QuickBooks because it holds nothing, and for
WordPress.com for the same reason (next paragraph). For the other
connectors that declare an executor credential it holds only as far as
their declared session scopes are read-only. _(The WordPress.com clause of
the last two sentences: M5, operator option 2, approved 2026-11-23 by
operator (relayed by fm-mgr); this wording pending, M5 Spec Changes.)_

**WordPress.com gives the session no credential** (operator decision on the
M5 WordPress.com question, option 2, approved 2026-11-23 by operator
(relayed by fm-mgr); this text pending, M5 Spec Changes). WordPress.com's
OAuth scope `posts` is "Read and manage posts"
(<https://developer.wordpress.com/docs/oauth2/>), and no WordPress.com scope
reads posts without also managing them, so no WordPress.com credential a
session could hold would be read-only. `cms-social-publisher` therefore
declares no WordPress.com `[[credentials]]` entry: `wordpress-com-write-oauth`
(service `wordpress-com`, scope `posts`) is its only WordPress.com
credential, and only the executor of an approved call binds it. Its one
WordPress.com read, `wordpress.posts.list`, which also reads the scheduled
queue (`status: future`), is in `write_gated_tools`, so every WordPress.com
call a session makes is held as a proposal and runs, once approved, in the
executor's sandbox with that credential (§ Marketing and CRM connector
handlers, "WordPress.com: every call is an approved call"). No session
broker binds anything for `wordpress-com`, so no request a session sends,
through the gateway or around it, carries a WordPress.com grant. The
connector's other providers are unchanged: Webflow (`webflow-site-token`,
`cms:read`), X (`x-oauth`, `tweet.read` and `users.read`) and LinkedIn
(`linkedin-oauth`, `r_organization_social`) keep their read-scoped session
credentials, and their reads stay in `read_only_tools`.

### The connector server (`ah-mcp-connector`)

_(Amended by [Drop-In Gated Executors](#drop-in-gated-executors),
approved 2026-12-01 by ZK (drop-in package): a service may also ship as an Extension of
route, command and tool maps with no compiled connector.)_

> **Status (M4; approved 2026-11-21 by operator, relayed by fm-mgr; the
> approved-execution sentence of "Command line" approved 2026-11-23 by
> operator (relayed by fm-mgr)):** ✓ the framework;
> ✓ the four finance connectors (`stripe`, `quickbooks`, `xero`,
> `mercury-brex`, § Finance connector handlers); ✓ the four marketing and
> CRM connectors (`hubspot`, `salesforce`, `google-analytics`, `cms-social`,
> M5, § Marketing and CRM connector handlers); ✓ the three legal and
> knowledge connectors (`google-workspace`, `notion`, `docusign-pandadoc`,
> M6, § Legal and knowledge connector handlers); ✓ shipped beside `ah` in
> every distribution and started only from there (M4, operator decision S,
> approved 2026-11-15; the text below approved 2026-11-21 by operator,
> relayed by fm-mgr).

Every built-in connector declares the same stdio MCP server,
`ah-mcp-connector <connector> --mode <access_mode>`, as in the manifest above.
It is one binary, built from the crate `crates/ah-mcp-connector`, that hosts
every built-in connector's handler and selects one by its first argument. Its
behaviour is shared by every connector:

- **Where it is found** _(operator decision S, approved 2026-11-15; this text
  approved 2026-11-21 by operator, relayed by fm-mgr)_. The binary ships in
  every Agent Harbor distribution
  in the directory of the `ah` executable: the Nix packages, the native Linux
  packages (in the versioned payload directory beside `ah`, with no `/usr/bin`
  launcher), the portable tarballs, Homebrew (`libexec/`), and the `cli/`
  directory of the macOS, Linux and Windows app bundles and installers
  ([Packaging.md § Package Components](Packaging.md#package-components)).
  For a **built-in** connector the Connector Tool Gateway resolves the bare
  command `ah-mcp-connector` only beside its own `ah` executable, never on
  `PATH`: in the directory of that executable's canonical path, so an `ah`
  reached through a symbolic link (Homebrew's `bin/ah` into `libexec/`) finds
  the server beside the real binary. The directory the link itself is in is
  not consulted, unlike for the bundled `oq`: it is a `PATH` directory (such
  as Homebrew's shared `bin/`, and macOS reports the invoked path as the
  executable's), so looking there would be a `PATH` lookup again. The server
  receives the connector's credential environment, so no `PATH` entry the
  workspace or the agent controls may stand in for it, and no environment
  variable overrides the location either. When the file is missing the
  gateway refuses to start the connector, with an error naming the connector
  and the paths it looked for. A built-in connector is one the `ah-lib` that
  shipped with `ah` provides and no installed Extension shadows. An installed
  (third-party) Extension's command, even the bare `ah-mcp-connector`, keeps
  the ordinary resolution: it is started as declared, so a bare name is
  looked up on `PATH`. Every packaged build is built without the crate's
  test-only `test-hooks` feature (item 2 of **Outbound HTTP** below), and
  `scripts/verify-package-completeness.sh` checks a package's binary for it:
  the binary must refuse the test-only `fixture` connector and list no test
  connector among those it serves.

- **Command line.** The grammar is exactly
  `<connector> --mode <read-only|write-gated>` (or `--mode=<value>`). Any
  other argument, a repeated `--mode`, or another mode value is a usage error
  (exit status 2).
  So is a connector name the build does not serve, and the error lists the
  names it does serve. The set of connectors is compiled in: a manifest or
  workspace cannot add one. What each mode changes is specified with that
  connector's handlers. The mode is not the consent boundary: the Connector
  Tool Gateway in front of the server is. Whether the process may execute an
  approved write is not on the command line either: only the approved-call
  executor starts the server with `AH_CONNECTOR_APPROVED_CALL` (§ Finance
  connector handlers, "Approved execution"); a set but malformed value
  refuses startup (exit status 1). _(M4/M5 approved execution;
  approved 2026-11-23 by operator (relayed by fm-mgr).)_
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
  4. A credential travels as the `Authorization` header in bearer form, the
     only place the broker substitutes a placeholder (§ Destination lock rule
     3).

### Finance connector handlers

> **Status (M4; approved 2026-11-21 by operator, relayed by fm-mgr; the
> approved-execution text, "Approved execution" and "QuickBooks: every call
> is an approved call" below and the sentences of "Modes", "Credentials" and
> "Write functions" that rest on them, approved 2026-11-23 by operator
> (relayed by fm-mgr)):** ✓
> the read tools of
> the four finance connectors and their write functions; ✓ the stdio
> executor that runs an approved call in a fresh sandbox (M7e, decision I);
> ✓ the server running an approved write through its write functions
> ("Approved execution" below), with an
> executor credential for Stripe, QuickBooks and Xero (§ The executor's
> write credential); ✓ no session credential for QuickBooks, whose every
> call, reads included, runs only as an approved call (operator option 4,
> approved 2026-11-21 by operator, relayed by fm-mgr; this text approved
> 2026-11-23 by operator (relayed by fm-mgr)); ☐ webhook and polling triggers (decisions
> L, N). ✓ The `finance-suite` preset and the `accounting-operations`
> practice (decision K, § Department Preset Bundles).

`ah-mcp-connector` serves the Extensions `stripe-finance` (`stripe`),
`quickbooks-accounting` (`quickbooks`), `xero-accounting` (`xero`) and
`mercury-brex-treasury` (`mercury-brex`), packaged under `ah-lib/extensions/`.
Each handler's tools are exactly the tools its manifest's tiers name; the
manifests are the reference for the lists. What every finance handler does:

- **Modes.** In `read-only` mode the server lists only the read tier; a call
  of a write tool is an unknown tool (`-32602`). In `write-gated` mode it also
  lists the write tools, so the gateway can advertise and hold them, but the
  server **executes a write tool only as an approved execution** (next item):
  any other call of one is a tool error (`isError`, `executed: false`) that
  sends nothing. The treasury connector has no write tool in either mode, and
  its manifest fixes `--mode read-only`. The `quickbooks` handler has no read
  tier: its read tools are served like write tools ("QuickBooks: every call
  is an approved call" below), so in `read-only` mode it lists nothing, and
  its manifest fixes `--mode write-gated`.
- **Approved execution** _(M4/M5; approved 2026-11-23 by operator (relayed by fm-mgr))_. A call
  of a write tool is an approved proposal's execution, and runs the tool's
  write function, only when all of these hold: the process was started with
  the environment variable `AH_CONNECTOR_APPROVED_CALL` holding a key (1 to
  50 ASCII letters, digits, `_` or `-`; the approved-call executor sets it to
  the proposal id, § Approval Proposals "The stdio executor"); the call's
  `params._meta["agent-harbor.com/idempotency-key"]` is that same key; and no
  earlier call of the process was the approved execution (the executor sends
  one call per process, so a second carrying the key is refused). The write
  function then runs with that key as its idempotency key. A call carrying
  another key, or none, is refused as above. Only the executor sets the
  variable: it takes the key from its own plan, never from a manifest, and
  manifest validation refuses the variable as an MCP server's `env` key and
  as a credential's `inject_as` target (§ Manifest Validation Rules), so no
  session launch gives it to a connector. The Connector Tool Gateway also
  removes it from the environment it starts a session's connector server
  with, so a value the session's own environment carries (an operator shell
  that exported it, a task's environment, an agent that set it for its MCP
  servers) never reaches the server. This is defense in depth, not the
  consent boundary: the gateway holds every write a session sends. It
  protects only as far as the session's own credential is narrower than the
  executor's: a process that set the variable itself reaches the provider
  with the session's `[[credentials]]`. QuickBooks' session has none, and
  neither has WordPress.com's (§ The executor's write credential; this
  clause M5, operator option 2, approved 2026-11-23 by operator (relayed by
  fm-mgr), wording pending), so a process there that set the variable
  reaches those providers with no grant at all; for the other connectors it
  protects as far as their declared session scopes are read-only. The mode still
  applies: a connector whose resolved `--mode` is `read-only` lists no write
  tool, so its approved
  call is an unknown tool (`-32602`), which the executor records as
  `execution_failed`. A write function's result is the tool result the
  executor records as `executed`; its refusal is `execution_failed`
  (`-32602` for arguments it rejects, `isError` for a provider's or the
  currency check's refusal).
- **QuickBooks: every call is an approved call** _(operator option 4,
  approved 2026-11-21 by operator, relayed by fm-mgr; this text approved
  2026-11-23 by operator (relayed by fm-mgr))_. Because no QuickBooks credential can be read-only (§ The
  executor's write credential), `quickbooks-accounting` declares no
  `[[credentials]]` and lists its six read tools in `write_gated_tools`, each
  with `approval_category = "spend.approve"` (the category its writes use;
  reads move no money, so they name no `amount_field`), `artifact_dir =
"departments/finance/inbox/quickbooks/reads"` and `idempotent = true` (a
  read sent again changes nothing at Intuit, so the executor may re-send one
  whose answer was lost). The Connector Tool Gateway therefore holds a read
  as it holds a write: nothing is forwarded to the session's connector
  server, the agent receives the `proposal_queued` result, and an approver
  decides it. The handler runs a read tool only as an approved execution,
  under the same three conditions as a write function (the read needs no
  idempotency key at Intuit and sends none); any other call of a read tool
  is the not-executed tool error and sends nothing. The approved read runs in
  the executor's sandbox with `qbo-write-oauth`, the only QuickBooks
  credential, and its records reach the session through the proposal's
  execution receipt (§ Approval Proposals, "What the session receives").
  Under the `standard` preset, every QuickBooks read is therefore a
  decision of a person in the `spend.approve` chain, made one call at a
  time. _(Amended 2026-11-28 by the capability model, approved by operator
  (relayed by fm-mgr).)_
- **Credentials.** A handler reads its credential from the environment
  variable its manifest's `[[credentials]] inject_as` names (`STRIPE_API_KEY`,
  `XERO_ACCESS_TOKEN`, `MERCURY_API_TOKEN`, `BREX_API_TOKEN`), or, for
  QuickBooks, which has no `[[credentials]]`, the variable its
  `[[executor_credentials]]` entry names (`QUICKBOOKS_ACCESS_TOKEN`, set only
  in the executor's sandbox), and sends it only as a bearer header value. A
  missing credential is a tool error naming the variable, and nothing is sent; the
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
  full update carrying the `SyncToken` read. The handler calls them only for
  an approved execution, with its key ("Approved execution" above), in the
  process the stdio executor (M7e) starts for the approved call.

### Marketing and CRM connector handlers

> **Status (M5; approved 2026-11-21 by operator, relayed by fm-mgr; the
> approved-execution sentence of "Modes" approved 2026-11-23 by operator
> (relayed by fm-mgr)):** ✓ the read
> tools
> of the four marketing and CRM connectors and their write functions; ☐ the
> Salesforce connector reaching Salesforce (the per-tenant host template, §
> Manifest Validation Rules); ✓ the stdio executor (M7e, decision I); ✓ the
> server running an approved write through its write functions (§ Finance
> connector handlers, "Approved execution"); ✓ no session credential for
> WordPress.com, whose every call, its reads included, runs only as an
> approved call (operator option 2, approved 2026-11-23 by operator (relayed
> by fm-mgr); this item pending, M5 Spec Changes); ☐ webhook and polling triggers (decisions L, N); ✓ the
> `marketing-suite` preset and the `marketing-operations` practice (decision
> K); ☐ staging drafts on a provider
> (decision P: they are in no tier and not offered until it is decided).

`ah-mcp-connector` serves the Extensions `hubspot-crm` (`hubspot`),
`salesforce-crm` (`salesforce`), `google-analytics-search-console`
(`google-analytics`) and `cms-social-publisher` (`cms-social`), packaged
under `ah-lib/extensions/`. Each handler's tools are exactly the tools its
manifest's tiers name; the manifests are the reference for the lists. They
follow § Finance connector handlers for modes, arguments, provider errors
and the server writing no file, with these differences and additions:

- **Modes.** As for finance: `read-only` lists the read tier only;
  `write-gated` also lists the write tools and executes one only as an
  approved execution (§ Finance connector handlers, "Approved execution").
  The `salesforce` handler, which has no client yet, sends nothing even then.
  `google-analytics-search-console` forbids `"*"`, has no write tier and its
  manifest fixes `--mode read-only`. `cms-social` serves its WordPress.com
  read as a write tool ("WordPress.com: every call is an approved call"
  below; this sentence pending, M5 Spec Changes): `read-only` mode does not
  list it, `write-gated` mode lists it after the read tier and runs it only
  as an approved execution.
- **Credentials and hosts.** Each credential is read from its `inject_as`
  variable (`HUBSPOT_ACCESS_TOKEN`, `SALESFORCE_ACCESS_TOKEN`,
  `GOOGLE_ANALYTICS_ACCESS_TOKEN`, and for `cms-social` one per provider:
  `WEBFLOW_API_TOKEN`, `X_ACCESS_TOKEN`, `LINKEDIN_ACCESS_TOKEN`, and
  `WORDPRESS_COM_ACCESS_TOKEN`, which, WordPress.com having no
  `[[credentials]]` entry, is the variable its `[[executor_credentials]]`
  entry names, set only in the executor's sandbox; that clause pending, M5
  Spec Changes) and sent only as a bearer header value to its own
  compile-time base: `api.hubapi.com`; `analyticsdata.googleapis.com` and
  `searchconsole.googleapis.com` (one token for both); and
  `public-api.wordpress.com`, `api.webflow.com`, `api.x.com` and
  `api.linkedin.com`, one credential each, independent of the others. A
  missing credential is a tool error naming the variable, with nothing sent.
- **WordPress.com: every call is an approved call** _(operator option 2,
  approved 2026-11-23 by operator (relayed by fm-mgr); this text pending,
  M5 Spec Changes)_. Because no WordPress.com credential can be read-only
  (§ The executor's write credential, "WordPress.com gives the session no
  credential"), `cms-social-publisher` lists `wordpress.posts.list` in
  `write_gated_tools`, first, with `approval_category =
"publication.approve"` (the category its publications use: the marketing
  department's approvers, who decide what is published, also decide what of
  the site is read; a read publishes nothing, so it names no
  `amount_field`), `artifact_dir =
"departments/marketing/inbox/wordpress/reads"` (the shape of QuickBooks'
  `departments/finance/inbox/quickbooks/reads`: under the department's inbox
  because nothing goes out, a fixed directory because a rule's
  `artifact_dir` is not an option) and `idempotent = true` (a `GET` sent
  again changes nothing at WordPress.com, so the executor may re-send one
  whose answer was lost). That one rule covers both WordPress.com reads the
  catalog names: the existing posts, and the scheduled queue, which is the
  same tool with `status: future`. The Connector Tool Gateway holds it as it
  holds a write, and the handler runs it only as an approved execution,
  under the three conditions of a write function (§ Finance connector
  handlers, "Approved execution"; no idempotency key is sent, as for every
  marketing provider); any other call of it is the not-executed tool error
  and sends nothing. The approved read runs in the executor's sandbox with
  `wordpress-com-write-oauth`, and its records reach the session through the
  proposal's execution receipt (§ Approval Proposals, "What the session
  receives"). Under the `standard` preset, every WordPress.com read is
  therefore a decision of a person in the `publication.approve` chain, made
  one call at a time _(amended 2026-11-28 by the capability model, approved
  by operator (relayed by fm-mgr))_. The rule is
  the same in either mode, because a manifest's tiers do not depend on an
  option: in `read-only` mode the handler does not list the tool, so the
  gateway does not advertise it, and an approved call of it is an unknown
  tool (`-32602`) that the executor records as `execution_failed`, exactly
  as for a write in that mode; WordPress.com is then unavailable, while the
  Webflow, X and LinkedIn reads and the local preview are served
  unattended in both modes with their own session credentials. No validator
  rule is added for this: as for QuickBooks (§ Manifest Validation Rules,
  the `[[executor_credentials]]` item), that the connector declares no
  WordPress.com session credential is the package's own property, held by
  its tests.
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
  re-sent (§ Approval Proposals "Execution"); the stdio executor learns
  which writes are idempotent from the rule's `idempotent = true` (M7e,
  § Manifest Validation Rules). Notes and tasks name at
  least one record to attach to; a WordPress publication is either an existing
  draft on the site (`post_id`, one a person saved there) or new content,
  never both; a schedule (`publish_at`) makes a WordPress post `future`.
  Executing an approved write needs each provider's write scope: the
  session's `[[credentials]]` request read scopes, and the write scopes are
  each connector's `[[executor_credentials]]` (M7e; HubSpot
  `crm.objects.deals.write`, `crm.objects.contacts.write` and
  `automation.sequences.enrollments.write`, Webflow `cms:write`, X
  `tweet.write`, LinkedIn `w_organization_social`, and WordPress.com `posts`,
  whose one scope also covers reading, so the session holds no
  WordPress.com credential at all: "WordPress.com: every call is an
  approved call" above; this clause pending, M5 Spec Changes).

### Legal and knowledge connector handlers

> **Status (M6, agent-proposed, pending human approval):** ✓ the read tools
> of the three legal and knowledge connectors and the clause diff; ✓ the
> `legal-suite` preset; ☐ DocuSign reached (the per-tenant host template,
> § Manifest Validation Rules); ✓ Notion's write-gated mode, executor
> credential and two write functions (M6 S1); ✓ `docusign-pandadoc-legal`'s
> write-gated mode, `pandadoc-write-oauth` and the two PandaDoc write
> functions (M6 S2, built test-first ahead of the approval of its
> amendments, agent-proposed, `approval: pending`, M6 Spec Changes); ✓ the
> rules of the two DocuSign write tools and their write functions, tested
> in process (M6 S3a, built the same way); ☐ `docusign-write-oauth`, no
> DocuSign session credential and its read on the executor route (operator
> decision (a), _Approved 2026-12-01 by ZK (DocuSign session credential)._;
> M6 S3b, which waits on the approval of the registry amendment it needs in
> [Capabilities and Grant Bundles for Connector Tool Calls](#capabilities-and-grant-bundles-for-connector-tool-calls),
> agent-proposed, `approval: pending`); ☐ the executor credential and write
> function of `gdocs.comments.reply`, the last write tool that waited on
> decision O, and `google-workspace-docs`'s write-gated mode
> ("Write tools" below, _Approved 2026-12-01 by ZK (M6 write-tools text)._
> They follow
> [Capabilities and Grant Bundles for Connector Tool Calls](#capabilities-and-grant-bundles-for-connector-tool-calls),
> approved 2026-11-28, and are not built); ☐ `gdocs.suggestions.create`
> and `gdocs.documents.edit`, the operator's answer (build both a
> comment carrying the proposed text and a direct edit under a new
> `docs.edit` capability, _Approved 2026-12-01 by ZK
> (gdocs.suggestions.create)._) as specified in "What
> `gdocs.suggestions.create` sends" below (M6 S0c, agent-proposed,
> `approval: pending`, with the `docs.edit` registry entry it needs, also
> pending), not built, both in no tier until then; ☐ webhook and polling
> triggers (decisions L, N).

`ah-mcp-connector` serves the Extensions `google-workspace-docs`
(`google-workspace`), `notion-knowledge` (`notion`) and
`docusign-pandadoc-legal` (`docusign-pandadoc`), packaged under
`ah-lib/extensions/`, departments `legal`, `ops` and `legal`. Each
handler's tools are exactly the tools its manifest's tiers name. They follow
§ Finance connector handlers for modes, arguments, provider errors and the
server writing no file, with these differences and additions:

- **Modes** _(as built for `google-workspace-docs`; the next item replaces
  this one once its write tool is built. `notion-knowledge` follows the next
  item since M6 S1 and `docusign-pandadoc-legal` since M6 S2)_. It has no
  write tier yet, so its manifest fixes `--mode read-only` and both modes
  list the same read tools. It does **not** declare
  `forbidden_tools = ["*"]`: the catch-all would classify the tools that
  wait on decision O as forbidden rather than leave them unclassified.
  Having no write tier, it is not refused at launch by operator decision C.
- **The write-gated mode** (M6, _Approved 2026-12-01 by ZK (M6 write-tools text)._).
  Each of the three manifests declares the option `access_mode`
  (`type = "enum"`, `enum = ["read-only", "write-gated"]`,
  `default = "write-gated"`, label "Connector access policy mode"), exactly
  as `stripe-finance` and `hubspot-crm` do, and starts its server with
  `args = ["<handler>", "--mode", "${options.access_mode}"]`. The modes are
  the finance ones: `read-only` lists the read tier only, so an approved
  call of a write tool is an unknown tool (`-32602`) that the executor
  records as `execution_failed`; `write-gated` also lists the write tools,
  after the read tier, and runs one only as an approved execution
  (§ Finance connector handlers, "Approved execution"), any other call of
  one being the not-executed tool error that sends nothing. The manifests
  still do not forbid `"*"`, because `gdocs.suggestions.create` stays
  unclassified. Each connector then has a write tier and declares
  credentials, so operator decision C applies as M7d left it (§ The
  interceptor, "Write-gated connectors with credentials are refused where
  they would be cleartext"): a local launch or a REST task launch, which
  broker every connector credential, launches it; a launch path that cannot
  broker (no broker on the platform, a REST task's role set) refuses it,
  naming the connector and the credential, whatever `access_mode` says,
  because the refusal is about the declared write tier. That path therefore
  refuses `legal-suite` too, as it refuses `finance-suite` and
  `marketing-suite` (§ Department Preset Bundles). _(As built for
  `docusign-pandadoc-legal` since M6 S2, agent-proposed,
  `approval: pending`: its write tier holds the two PandaDoc tools, and
  since M6 S3a also the two DocuSign tools, after them. The refusal on a
  path that cannot broker names its first session credential,
  `docusign-oauth`. Once S3b removes that credential under operator
  decision (a) (the DocuSign item below), it names `pandadoc-oauth`, the
  first session credential left: the refusal is about what a launch would
  put into the sandbox, so it names a session credential, never an
  executor credential, which no launch puts there.)_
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
  PandaDoc token. The same holds for the two DocuSign write tools ("Write
  tools" below; as built since M6 S3a): they are in the write tier, are
  listed in `write-gated` mode and check their arguments, and an approved
  call of either is the same tool error, stating that nothing was sent,
  which the executor records as `execution_failed`. Their write functions
  exist and are tested in process against the fixture-replay server.
- **No DocuSign session credential** (operator decision (a),
  _Approved 2026-12-01 by ZK (DocuSign session credential)._; this wording
  is agent-proposed, `approval: pending`). DocuSign's only eSignature scope
  is `signature` ("Credentials" below), so no DocuSign sign-in a session
  could hold is read-only. As for QuickBooks and WordPress.com, the session
  gets none: `docusign-pandadoc-legal` declares no DocuSign
  `[[credentials]]` entry (`docusign-oauth` is dropped), and
  `docusign.envelopes.list` moves from `read_only_tools` to a
  `write_gated_tools` rule,
  `{ tool = "docusign.envelopes.list", capability = "contracts.read", artifact_dir = "departments/legal/inbox/docusign-pandadoc-legal/reads", idempotent = true }`
  (the directory a held read of this connector takes by default, § The
  manifest rule). The gateway holds each DocuSign read as a proposal under
  `legal.approve`, and the handler runs it only as an approved execution,
  with the executor's `docusign-write-oauth` in `DOCUSIGN_ACCESS_TOKEN`; any
  other call of it is the not-executed tool error and sends nothing. The
  PandaDoc reads stay in `read_only_tools` with the session's
  `pandadoc-oauth`. On a launch path that cannot broker, decision C then
  names `pandadoc-oauth` ("The write-gated mode" above). Not built yet
  (M6 S3b): it needs the registry amendment that gives
  `docusign.envelopes.list` the tier `write_gated` (§ The connector entries
  of the registry, pending), and `docusign-write-oauth`, which waits on the
  operator's answer on how the executor binds a two-provider connector's
  credentials ("Credentials" below, M6 S3a amendment, pending). Until then
  the manifest keeps `docusign-oauth` and the read in `read_only_tools`, as
  built.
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
  takes `edited_after`, a `last_edited_time` filter that includes rows edited
  at that instant (Notion's `on_or_after`), and returns rows oldest edit
  first, which is the cursor a later poll would keep: a poll that resumes from
  the newest instant it saved misses no row that shares it. The mirror is one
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

#### Write tools

> **Status (M6, _Approved 2026-12-01 by ZK (M6 write-tools text)._ M6 Spec Changes):**
> ✓ the two Notion tools, their rules and `notion-write-token` (M6 S1,
> built test-first ahead of approval, at the coordinating manager's
> direction); ✓ the two PandaDoc tools, their rules and
> `pandadoc-write-oauth` (M6 S2, built the same way; its amendments to
> this subsection, each marked below, are agent-proposed,
> `approval: pending`); ✓ the two DocuSign tools and their rules (M6 S3a,
> built the same way; tested in process, and an approved call sends nothing
> until the per-tenant host template exists; its amendments, marked below,
> are agent-proposed, `approval: pending`); ☐ the Google Workspace tools,
> not built (`gdocs.suggestions.create` and `gdocs.documents.edit` are
> specified by M6 S0c, agent-proposed, `approval: pending`); ☐
> `docusign-write-oauth` and the DocuSign session credential's
> removal (operator decision (a), M6 S3b; "Credentials" below says why the
> executor credential waits).
> Decision O asked which single
> approval category each of these tools routes to. The capability model
> answers it: each tool names a
> capability, and the Google Docs tools escalate on the folders that
> contain their target document (§ Capabilities and Grant Bundles for
> Connector Tool Calls, "Write capabilities" and "Argument-conditioned
> selection", approval pending).
> This subsection gives each tool its rule, arguments, request, result and
> credential under that model. Until its slice is built,
> `gdocs.comments.reply` stays as built: in no manifest tier (the gateway
> refuses it as unclassified), listed by no handler in any mode (a call is
> `-32602`) and sent by no function.

**The rules.** Each tool is one `write_gated_tools` rule. None names an
`amount_field`, because none moves money. `idempotent = true` only where a
second send of the same request changes nothing at the provider.

| Connector                 | Tool                                      | `capability`                                                                              | `artifact_dir`                                | `idempotent` |
| ------------------------- | ----------------------------------------- | ----------------------------------------------------------------------------------------- | --------------------------------------------- | ------------ |
| `google-workspace-docs`   | `gdocs.comments.reply`                    | `docs.suggest`, escalated on `$.folder_ids` in `legal_folder_ids` to `docs.suggest.legal` | `departments/legal/outbox/comment-replies`    | `false`      |
| `google-workspace-docs`   | `gdocs.suggestions.create`                | `docs.suggest`, escalated on `$.folder_ids` in `legal_folder_ids` to `docs.suggest.legal` | `departments/legal/outbox/suggestions`        | `false`      |
| `google-workspace-docs`   | `gdocs.documents.edit`                    | `docs.edit`, escalated on `$.folder_ids` in `legal_folder_ids` to `docs.edit.legal`       | `departments/legal/outbox/document-edits`     | `false`      |
| `docusign-pandadoc-legal` | `pandadoc.documents.create_from_template` | `contracts.draft`                                                                         | `departments/legal/outbox/contract-drafts`    | `false`      |
| `docusign-pandadoc-legal` | `docusign.envelopes.create_draft`         | `contracts.draft`                                                                         | `departments/legal/outbox/contract-drafts`    | `false`      |
| `docusign-pandadoc-legal` | `pandadoc.documents.send`                 | `contracts.send`                                                                          | `departments/legal/outbox/signature-requests` | `false`      |
| `docusign-pandadoc-legal` | `docusign.envelopes.send`                 | `contracts.send`                                                                          | `departments/legal/outbox/signature-requests` | `false`      |
| `notion-knowledge`        | `notion.pages.update`                     | `knowledge.write`                                                                         | `departments/ops/outbox/notion-page-updates`  | `true`       |
| `notion-knowledge`        | `notion.databases.create_row`             | `knowledge.write`                                                                         | `departments/ops/outbox/notion-rows`          | `false`      |

_(M6 S0c amendment, agent-proposed, `approval: pending`: the rows of
`gdocs.suggestions.create`, which had no rule while the operator question
was open, and `gdocs.documents.edit`, new; "What `gdocs.suggestions.create`
sends" below.)_

`gdocs.comments.reply`'s rule carries
`escalate = [{ field = "$.folder_ids", in_option = "legal_folder_ids", capability = "docs.suggest.legal" }]`.
_(M6 S0c amendment, agent-proposed, `approval: pending`:
`gdocs.suggestions.create`'s rule carries the same entry, and
`gdocs.documents.edit`'s carries
`escalate = [{ field = "$.folder_ids", in_option = "legal_folder_ids", capability = "docs.edit.legal" }]`,
so the same option and the same ancestor chain select the legal
refinement of each.)_ `google-workspace-docs` declares that option: `key = "legal_folder_ids"`,
`type = "json"`,
`schema = { type = "array", items = { type = "string", pattern = "^[A-Za-z0-9_-]{1,255}$" } }`,
no `default` (a `json` option takes none yet, [Extensions](Extensions.md)),
label "Drive folders whose documents, at any depth, are legal documents". An
operator who has not set it gets every reply under `docs.suggest.legal`, as
§ The manifest rule states.

`$.folder_ids` is the document's whole ancestor chain, which the connector
checks against Drive before it writes (`gdocs.comments.reply` below). The
entry matches when any id in the chain is a legal folder, the capability
section's rule for an array field, so a document anywhere under a legal
folder gets `docs.suggest.legal`. This is the operator's answer to the
capability section's open question 6, nested legal folders: an ancestor
walk (operator, 2026-11-27 (relayed by fm-mgr); the text below was
agent-proposed, _Approved 2026-12-01 by ZK (M6 gdocs ancestor walk)._). A call without `folder_ids` names no
chain, so the entry matches and the call is under `docs.suggest.legal`. The
capability section's own edit for that answer (approved 2026-11-28 by
operator, relayed by fm-mgr) makes `folder_ids` optional and bounds it at
100 folders, as this subsection does.

**What every write function does.** The finance and marketing rules hold
(§ Finance connector handlers, "Write functions"; § Marketing and CRM
connector handlers, "Write functions"):

- Each tool is a transport-independent function taking the call's arguments
  and an idempotency key, the proposal id, checked as for finance. The
  handler calls it only for an approved execution.
- None of the four providers takes an idempotency key, so the key is not
  sent. Each result is the marketing write result: `connector`, `kind`,
  the normalised `record`, the provider's `raw` answer (less any field a
  tool's own item below removes from it; M6 S2 amendment, pending) and
  `idempotency: {key, provider_deduplicates: false}`.
- Each `inputSchema` rejects unknown keys and the function checks the same
  rules. Ids follow the path-segment rule of § Finance connector handlers
  (ASCII letters, digits, `_` and `-`, 1 to 255 bytes), which Drive, Notion
  (with or without hyphens), PandaDoc and DocuSign ids all fit. Text
  arguments have the stated character bounds and may not be blank. An email
  address must be a plain `local@domain` address with a dotted domain. A
  violation is `-32602` and sends nothing.
- A provider's non-`2xx` answer is a tool error carrying the status and the
  provider's JSON body under `details`.
- No function sends a field the tool's arguments do not name, and every
  fixed field is a constant of the function, never an argument.

**`gdocs.comments.reply`** (`reply_to_comment`). It replies to one comment
thread of a Google Docs document.

- Arguments:
  - `document_id` and `comment_id`, ids;
  - `folder_ids`, the document's ancestor chain in Drive, nearest first:
    the document's parent folder, that folder's parent, and so on up to and
    including the root folder of its My Drive or shared drive. Optional; when
    present, an array of 1 to 100 distinct ids. An agent that cannot list
    the whole chain leaves it out, which puts the call under
    `docs.suggest.legal`;
  - `content`, the reply as plain text, 1 to 4096 characters.
- **Why the agent states the whole chain.** The server selects the
  capability from the arguments before anything is sent (the capability
  section's "Argument-conditioned selection", items 1 and 3), so what it
  reads must be what the connector then proves against Drive. The connector
  writes only when Drive's chain equals `folder_ids` element for element,
  down to the root. Every folder above the document is then in the array the
  server tested, and a legal ancestor selects `docs.suggest.legal`. An agent
  that leaves out a legal ancestor, stops below the root, or names a
  non-legal folder alone has a chain unequal to Drive's, and the call is
  refused with nothing written. A single `folder_id` that only had to be some
  ancestor would not do: a document in a non-legal folder inside a legal one
  could be sent under the non-legal folder and get `docs.suggest`. Nor does
  the connector compare the chain with `legal_folder_ids` itself: that would
  be a second evaluation that could disagree with the server's.
- **Without `folder_ids`** the call was selected under
  `docs.suggest.legal`, and the connector does not walk. It still reads the
  document (step 1 below, without the `parents` check) and refuses a file
  that is not a Google Doc or is trashed, so such a call sends one read and
  then the write.
- **The ancestor walk** comes first, as the capability section requires
  ("Argument-conditioned selection", item 2). Every read is Drive v3
  [files.get](https://developers.google.com/workspace/drive/api/reference/rest/v3/files/get)
  with `supportsAllDrives=true`, run in the executor with the executor
  credential, like the write. A Drive file has one parent folder
  (`parents` in the
  [File resource](https://developers.google.com/workspace/drive/api/reference/rest/v3/files):
  "A file can only have one parent folder"; and
  [Shared drives overview](https://developers.google.com/workspace/drive/api/guides/about-shareddrives):
  "Shared drive files must have exactly one parent"). The walk still
  compares `parents` as a whole list, so a `parents` with more than one
  entry is refused rather than searched. A shortcut
  (`application/vnd.google-apps.shortcut`) is neither a document nor a
  folder, so a shortcut named anywhere in the call is refused.
  The walk stops at the first check that fails, sends no further read, and
  refuses the call with `-32602`. The error's message names the reason and
  the index in `folder_ids` where Drive's chain differs. No write is sent.
  1. The document:
     `GET https://www.googleapis.com/drive/v3/files/{document_id}?fields=id,mimeType,parents,trashed,driveId&supportsAllDrives=true`.
     The `mimeType` must be `application/vnd.google-apps.document`,
     `trashed` must not be `true`, and `parents` must be exactly
     `[folder_ids[0]]`.
  2. Each folder, for `i` from 0 to the last index `n - 1`:
     `GET https://www.googleapis.com/drive/v3/files/{folder_ids[i]}?fields=id,mimeType,parents,driveId&supportsAllDrives=true`.
     The `mimeType` must be `application/vnd.google-apps.folder`, and
     `driveId` must equal the document's (both absent for My Drive). Below
     the last index, `parents` must be exactly `[folder_ids[i + 1]]`. At the
     last index, `parents` must be absent or empty.
  3. The chain must end at a root, not merely at a folder whose parent the
     credential cannot see. For a document in a shared drive, the last id
     must equal the document's `driveId`, which is also the id of the shared
     drive's top-level folder (`id` in the
     [Drive resource](https://developers.google.com/workspace/drive/api/reference/rest/v3/drives)).
     For a My Drive document, the connector reads
     `GET https://www.googleapis.com/drive/v3/files/root?fields=id&supportsAllDrives=true`
     (the alias `root` names the caller's My Drive root folder,
     [Create and populate folders](https://developers.google.com/workspace/drive/api/guides/folder)),
     and the last id must equal the `id` it returns. Each comparison fails
     closed: if Drive identified a root differently, the call is refused,
     never let through under the weaker capability. Two facts the walk
     relies on are not documented and have not been checked against Drive:
     that `files.get` of a shared drive's top-level folder returns the
     folder `mimeType` and the drive's `driveId`, and that a root folder's
     `parents` is absent. If the first is wrong, every call naming
     `folder_ids` for a shared-drive document is refused; if the second is,
     every call naming `folder_ids` is. Either way the call can be held
     again without `folder_ids`, under `docs.suggest.legal` (M6 Outstanding
     Tasks).

  So a document whose chain cannot be followed to a root the executor
  credential can name is never written to under a `folder_ids` the call
  names. That includes a document in another user's My Drive shared with
  that account: its chain ends at the owner's root, which is neither a
  shared drive's id nor the credential's own `root`, or at a folder whose
  parent the credential cannot read. The agent may hold such a call again
  without `folder_ids`, under `docs.suggest.legal`.

- **The depth cap.** `folder_ids` holds at most 100 ids, the bound of the
  capability section's item 2 ("When the walk cannot complete") and Drive's
  nesting limit: a My Drive "can't contain more than 100 levels of nested
  folders"
  ([Create and populate folders](https://developers.google.com/workspace/drive/api/guides/folder)).
  When the 100th folder still has a parent, the walk refuses at step 2,
  reason `ancestor_chain_too_deep`, and the agent may hold the call again
  without `folder_ids`. The cap bounds the reads per call. A longer chain
  array is `-32602` with nothing sent.
- **The request count.** A call with a chain of `n` folders sends at most
  `n + 2` reads (the document, the `n` folders, and the My Drive root
  lookup, which a shared-drive document does not need), so at most 102, and
  then the one write. A refused walk sends fewer reads and no write.
- **Errors.** A malformed argument (a missing or unknown key, a bad id, an
  empty chain, more than 100 ids, a repeated id, out-of-bound `content`) is
  `-32602` with nothing sent. A chain that differs from Drive's, a file that
  is not a Google Doc, a trashed document, a non-folder ancestor, a
  `driveId` that differs, a chain that ends below its root, or one past the
  depth cap is `-32602` after the reads that found it, with no write sent.
  A non-`2xx` answer to any read, including a `404` for a document or folder
  the credential cannot see, is the provider error, and nothing is written.
- **Time of check.** The walk runs at execution, immediately before the
  write, so a document moved after the proposal was filed or approved is
  refused: its chain no longer equals the approved arguments, and the server
  re-selects on those same arguments (APR-AREQ10). Drive offers no
  precondition on a file's parents for `replies.create`, so a move between
  the last read and the write is not detected. The window is the
  milliseconds between two requests, and no tool of the connector moves a
  file.
- The request:
  `POST https://www.googleapis.com/drive/v3/files/{document_id}/comments/{comment_id}/replies?fields=id,content,createdTime,author(displayName,emailAddress)`
  with the body `{"content": <content>}`
  ([replies.create](https://developers.google.com/workspace/drive/api/reference/rest/v3/replies/create);
  Drive requires `fields` on comment methods,
  [Manage comments and replies](https://developers.google.com/workspace/drive/api/guides/manage-comments)).
  It never sends `action`, so a reply neither resolves nor reopens a thread.
- The result: `kind` `comment_reply`, with the record
  `{source: "google-docs", kind, source_id, document_id, comment_id, content, author: {full_name, email}, created_at}`.
- Not idempotent: a second send adds a second reply.

**`pandadoc.documents.create_from_template`**
(`create_document_from_template`). It creates a PandaDoc document from a
template.

- Arguments:
  - `template_id`, an id;
  - `name`, 1 to 255 characters;
  - `recipients`, 1 to 50 entries `{email, role, first_name?, last_name?}`,
    with a plain address, `role` of 1 to 100 characters (required, because
    PandaDoc adds a recipient with no role as a CC), and names of at most
    100 characters;
  - `tokens`, optional, at most 100 entries `{name, value}`, with unique
    names of 1 to 100 characters and values of 1 to 4000 characters (not
    blank, as every text argument; M6 S2 amendment, pending);
  - `folder_id`, optional, an id.
- The request: `POST https://api.pandadoc.com/public/v1/documents` with the
  body
  `{"name", "template_uuid": <template_id>, "recipients": [{"email", "role", "first_name"?, "last_name"?}], "tokens"?: [{"name", "value"}], "folder_uuid"?: <folder_id>}`
  ([Create document from template](https://developers.pandadoc.com/reference/create-document-from-pandadoc-template)).
  It never sends pricing tables, fields, images, content placeholders or
  metadata.
- The result: `kind` `contract`, with the record of `pandadoc.documents.list`
  (its status is usually `uploaded`). PandaDoc creates the document
  asynchronously, and it reaches `draft` later. The skill has the agent read
  `pandadoc.documents.details` before it proposes a send.
- Not idempotent: a second send creates a second document.

**`pandadoc.documents.send`** (`send_document`). It sends a PandaDoc
document to its recipients for signature.

- Arguments:
  - `document_id`, an id;
  - `subject`, optional, 1 to 255 characters;
  - `message`, optional, 1 to 5000 characters.
- The request: `POST https://api.pandadoc.com/public/v1/documents/{document_id}/send`
  with the body `{"subject"?, "message"?}`
  ([Send document](https://developers.pandadoc.com/reference/send-document)).
  It never sends `silent`, so PandaDoc emails the recipients as its default
  does. It never sends `sender`, `reply_to`, `forwarding_settings` or
  `selected_approvers`.
- PandaDoc sends only a document in `document.draft`. A document in any
  other status, a send repeated after a lost answer included, is PandaDoc's
  refusal (a tool error with its status). _(M6 S2 amendment, pending, to
  the end of the next item.)_ The function does not read the
  status first. The page documents `409 Conflict` for a document still
  `document.uploaded`; it does not say what a sent document answers.
- A template with an approval workflow answers the send with the document
  in `document.waiting_approval` instead of `document.sent`. The record
  reports that status as it is. Once the document is approved in PandaDoc,
  sending it is a new send, so the agent proposes it again.
- The result: `kind` `contract`, with the listing's record and `recipients`
  as `{signer_name, email}`. _(M6 S2 amendment, pending, to the end of
  this item.)_ PandaDoc's answer gives each recipient a
  `shared_link`, the document's signing link for that recipient, which lets
  whoever holds it open and sign the document as that recipient. The
  function removes `shared_link` from every recipient of the answer before
  it builds the result, so the link is in neither the record nor `raw`, and
  never reaches the session through the receipt or the proposal artifact.
- Not idempotent: the documentation does not say what a second send of a
  sent document answers, so the rule does not claim it.

**`docusign.envelopes.create_draft`** (`create_draft_envelope`). It creates
a DocuSign draft envelope from a template.

- Arguments:
  - `account_id` and `template_id`, ids;
  - `email_subject`, 1 to 100 characters (DocuSign's limit, not truncated);
  - `email_blurb`, optional, 1 to 10000 characters;
  - `template_roles`, 1 to 50 entries `{role_name, name, email}`, with
    unique role names of 1 to 100 characters, names of 1 to 100 characters
    and a plain address.
- The request:
  `POST https://<account base URI host>/restapi/v2.1/accounts/{account_id}/envelopes`
  with the body
  `{"templateId", "templateRoles": [{"roleName", "name", "email"}], "emailSubject", "emailBlurb"?, "status": "created"}`
  ([Envelopes: create](https://developers.docusign.com/docs/esign-rest-api/reference/envelopes/envelopes/create/)).
  `status` is the constant `created`, which saves a draft and sends nothing
  to a recipient. It never sends `transactionId`, documents or any other
  field.
- The result: `kind` `envelope`, with the record
  `{source: "docusign", kind, source_id: envelopeId, status, status_changed_at: statusDateTime}`.
- Not idempotent: a second send creates a second draft.

**`docusign.envelopes.send`** (`send_envelope`). It sends a DocuSign draft
envelope.

- Arguments: `account_id` and `envelope_id`, ids.
- The function first reads the envelope with
  `GET https://<account base URI host>/restapi/v2.1/accounts/{account_id}/envelopes/{envelope_id}`.
  When its status is not `created`, the call is a tool error naming the
  status, and nothing is written.
- The request: `PUT https://<account base URI host>/restapi/v2.1/accounts/{account_id}/envelopes/{envelope_id}`
  with the body `{"status": "sent"}`
  ([Envelopes: update](https://developers.docusign.com/docs/esign-rest-api/reference/envelopes/envelopes/update/),
  "To send a draft envelope").
- The result: `kind` `envelope`, with the record's `source_id` from the
  answer's `envelopeId` and `status` `sent`. _(M6 S3a amendment, pending.)_
  The record has the draft's shape,
  `{source: "docusign", kind, source_id, status, status_changed_at}`, with
  `status_changed_at` from the answer's `statusDateTime` when it has one:
  an update's answer
  ([EnvelopeUpdateSummary](https://developers.docusign.com/docs/esign-rest-api/reference/envelopes/envelopes/update/))
  carries none, so it is `null`.
- Not idempotent. The status read makes a repeated send a tool error rather
  than a second send, but the read and the `PUT` are two requests, so the
  rule does not claim it.
- Both DocuSign functions take the account base URI from the handler's
  DocuSign client. No production build has one (the DocuSign item above),
  so an approved call is the tool error that states that nothing was sent.

**`notion.pages.update`** (`update_page_properties`). It sets property values
of one Notion page.

- Arguments:
  - `page_id`, an id;
  - `properties`, an object of 1 to 100 entries. Each key is a property
    name or id of 1 to 200 characters. Each value is a Notion property value
    object of API version `2022-06-28` with exactly one key, which is one of
    `title`, `rich_text`, `number`, `select`, `multi_select`, `status`,
    `date`, `checkbox`, `url`, `email`, `phone_number`, `people` and
    `relation`. Any other type (`files`, `formula`, `rollup`,
    `created_time`, `created_by`, `last_edited_time`, `last_edited_by`,
    `unique_id`, `verification`, `button`) is `-32602`. The value inside
    that key is sent as given, and Notion validates it: a refusal is a
    provider error.
- The request: `PATCH https://api.notion.com/v1/pages/{page_id}` with
  `Notion-Version: 2022-06-28` and the body `{"properties": <properties>}`
  ([Update page properties](https://developers.notion.com/reference/patch-page)).
  It never sends `archived`, `in_trash`, `icon` or `cover`
  (`notion.pages.archive` stays forbidden). It changes no block: a page's
  content is not offered as a write.
- The result: `kind` `page`, with the record
  `{source: "notion", kind, source_id, url, last_edited_at, properties}`,
  the properties flattened as `notion.pages.get` flattens them.
- Idempotent: the `PATCH` sets the given values, and a second send sets the
  same values again. M5's `hubspot` handler lists its stage `PATCH` as
  naturally idempotent for the same reason, but `hubspot-crm`'s rule does
  not declare `idempotent = true`, so this rule is the first write rule to
  declare it on that ground. A resend can overwrite an edit a person made in
  between, as any late send of the approved values would.

**`notion.databases.create_row`** (`create_database_row`). It adds one row,
a page, to a Notion database.

- Arguments:
  - `database_id`, an id;
  - `properties`, under the rule of `notion.pages.update`. Notion requires
    the database's title property.
- The request: `POST https://api.notion.com/v1/pages` with
  `Notion-Version: 2022-06-28` and the body
  `{"parent": {"database_id": <database_id>}, "properties": <properties>}`.
  This is the database parent of that version
  ([Create a page](https://developers.notion.com/reference/post-page);
  [Upgrading to 2025-09-03](https://developers.notion.com/docs/upgrade-guide-2025-09-03)).
  It never sends `children`, `icon`, `cover` or a template.
- A database with more than one data source refuses this request under
  `2022-06-28`. That is a provider error, and M6's Outstanding Tasks track
  the version.
- The result: `kind` `page`, as above.
- Not idempotent: a second send adds a second row.

**Credentials** (the write-scopes decision, § The executor's write
credential). The session's `[[credentials]]` are unchanged: Google's three
`.readonly` scopes, Notion's `read_content`, PandaDoc's `read` and DocuSign's
`signature`. (Operator decision (a), _Approved 2026-12-01 by ZK (DocuSign
session credential)._ This sentence is agent-proposed, `approval: pending`:
DocuSign's goes, in M6 S3b; see "No DocuSign session credential" above.)
Each connector gains one `[[executor_credentials]]` entry,
which only the approved-call executor binds. It is injected into the session
credential's own variable, so the code reads one name:

| Connector                 | `name`                         | `service`          | `kind`               | `scopes`                                | `inject_as`                     |
| ------------------------- | ------------------------------ | ------------------ | -------------------- | --------------------------------------- | ------------------------------- |
| `google-workspace-docs`   | `google-workspace-write-oauth` | `google-workspace` | `oauth_subscription` | `https://www.googleapis.com/auth/drive` | `GOOGLE_WORKSPACE_ACCESS_TOKEN` |
| `notion-knowledge`        | `notion-write-token`           | `notion`           | `bearer_token`       | `update_content`, `insert_content`      | `NOTION_ACCESS_TOKEN`           |
| `docusign-pandadoc-legal` | `pandadoc-write-oauth`         | `pandadoc`         | `bearer_token`       | `read`, `write`                         | `PANDADOC_ACCESS_TOKEN`         |
| `docusign-pandadoc-legal` | `docusign-write-oauth`         | `docusign`         | `oauth_subscription` | `signature`                             | `DOCUSIGN_ACCESS_TOKEN`         |

**When `docusign-write-oauth` is declared** (M6 S3a amendment, agent-proposed,
`approval: pending`). The DocuSign row arrives with M6 S3b, not with the
DocuSign write tools of S3a. The approved-call executor binds every
`[[executor_credentials]]` entry a connector declares, for each of its
approved calls, and a credential the vault does not hold fails the call
before the connector's server starts. Declaring `docusign-write-oauth`
beside the DocuSign write tools would therefore fail every approved PandaDoc
write for an operator who sealed only `pandadoc-write-oauth`, and gain
nothing, since DocuSign cannot be reached until the per-tenant host template
exists. Until S3b an approved DocuSign call runs with no
`DOCUSIGN_ACCESS_TOKEN` and ends `execution_failed` with nothing sent. No
other credential reaches a DocuSign request: each provider's client reads
only its own variable, so PandaDoc's token is never sent to DocuSign.
Whether the executor should bind only the executor credential of the called
tool's provider, which would need a link from a rule or a provider to its
credential in the manifest schema, is an open operator question (M6
Outstanding Tasks); `docusign-write-oauth` waits for its answer.

The reasons for each scope:

- **Google.** `replies.create` accepts only `drive` or `drive.file`.
  `drive.file` reaches only files the application created or the user
  opened with it, so it cannot reach an arbitrary contract. `drive` also
  covers the ancestor walk's `files.get` reads. Google lists `drive` as a
  restricted scope: an OAuth client used beyond its owner's organization
  needs Google's verification. The `google-workspace` sign-in profile must
  allow requesting it for this credential. _(M6 S0c amendment,
  agent-proposed, `approval: pending`.)_ `drive` also covers the two
  Google Docs tools of "What `gdocs.suggestions.create` sends" below:
  [comments.create](https://developers.google.com/workspace/drive/api/reference/rest/v3/comments/create)
  accepts `drive` or `drive.file`,
  [documents.get](https://developers.google.com/workspace/docs/api/reference/rest/v1/documents/get)
  accepts `drive` among others, and
  [documents.batchUpdate](https://developers.google.com/workspace/docs/api/reference/rest/v1/documents/batchUpdate)
  accepts `documents`, `drive` or `drive.file`. So the direct edit needs no
  `documents` scope, and `google-workspace-write-oauth` keeps its one
  scope. `documents` ("See, edit, create, and delete all your Google Docs
  documents", sensitive) is narrower than `drive` (restricted,
  [Docs API scopes](https://developers.google.com/workspace/docs/api/auth)),
  but `replies.create` and `comments.create` do not accept it, so it could
  not replace `drive`, only be added to it.
- **Notion.** A Notion token's capabilities belong to its integration, not
  to a scope requested at sign-in
  ([Integration capabilities](https://developers.notion.com/reference/capabilities)).
  `PATCH /v1/pages` needs "update content" and `POST /v1/pages` "insert
  content". The executor's token is therefore an integration separate from
  the session's read-only one, configured with exactly those two
  capabilities and shared with the pages and databases it may change.
  `scopes` records that configuration, and nothing checks it.
- **PandaDoc.** `write` covers creating and sending documents, and `read`
  covers templates and details
  ([Create access token](https://developers.pandadoc.com/reference/access-token):
  "`read` to view templates and document details, `write` to create, send,
  delete, and download documents"). PandaDoc deprecates the combined
  `read+write` spelling for the space-separated `read write`, which the two
  list entries express.
- **DocuSign.** `signature` is the only eSignature scope
  ([OAuth scopes](https://developers.docusign.com/platform/auth/reference/scopes/)).
  So the executor's credential is no wider than the session's, and the
  session's DocuSign credential is not read-only (M6's Outstanding Tasks).
  The executor credential still keeps one rule for every connector: a write
  runs only with a credential the session never holds. (Operator decision
  (a), _Approved 2026-12-01 by ZK (DocuSign session credential)._ The rest
  of this item is agent-proposed, `approval: pending`.) Because no DocuSign
  credential can be read-only, the session holds none once M6 S3b is built:
  `docusign-write-oauth` is then the connector's only DocuSign credential,
  and it runs the read as well as the writes, as `qbo-write-oauth` and
  `wordpress-com-write-oauth` do.

The PandaDoc and Notion executor tokens are operator-sealed tokens, like the
session ones: `ah credentials` has no PandaDoc or Notion sign-in (M6's
Outstanding Tasks). With these four entries the three connectors join the
list of § The executor's write credential.

**What `gdocs.suggestions.create` sends (answered: build both (a) and
(b), _Approved 2026-12-01 by ZK (gdocs.suggestions.create)._ M6's
Outstanding Tasks).** The catalog's Google Docs write is "Propose
tracked-change replies/suggestions". The Google Docs API reads suggestions
(`suggestionsViewMode`,
[Suggestions](https://developers.google.com/workspace/docs/api/how-tos/suggestions)),
but it documents no request that creates one, and `documents.batchUpdate`
edits a document directly. The Drive API creates comments, but the Docs
editors show a comment created through the API as unanchored
([Manage comments and replies](https://developers.google.com/workspace/drive/api/guides/manage-comments)).
_(M6 S0c correction, agent-proposed, `approval: pending`: the Docs API now
creates suggestions and anchored comments, and option (b) needs no
`documents` scope; "What the Google Docs API offers now" below.)_
Options:

- (a) **A comment that carries the proposed text.** The tool takes
  `document_id`, `folder_ids`, the text to change (`quoted_text`) and the
  replacement (`proposed_text`). The connector applies the same ancestor
  walk and creates one unanchored Drive comment
  (`POST /drive/v3/files/{document_id}/comments?fields=…` with `content`
  quoting both). A person in the document then applies the change or
  rejects it. The capability stays `docs.suggest`, escalated as for replies,
  and the executor credential is `google-workspace-write-oauth`. The cost:
  it is a comment, not a tracked change, so nothing in the document marks
  the place.
- (b) **A direct edit.** `documents.batchUpdate` with `replaceAllText` or
  delete and insert requests at checked ranges. This changes the document
  itself, which is a stronger write than a suggestion, so it needs its own
  capability (for example `docs.edit`, refined by `docs.edit.legal`), a
  registry entry and Google's `documents` scope. Both widen the capability
  section and need its approval.
- (c) **Drop suggestion creation from the catalog row.** The row then reads
  "Propose replies on Google Docs comment threads", and the tool is removed
  from the registry's `docs.suggest` row.

Recommended: (a). It is the only option that leaves the document unchanged
until a person acts, which is what "propose" means in the catalog. It needs
no new capability or scope. It renames nothing the capability section
already lists.

The operator's answer is to build both
(a) and (b): "the agent should be able to do both. It is up to the
operators to decide what is acceptable or desired in a certain situation.
The agent should be aware of what is expected from it through the prompt
that the system gives to it." Each is governed by capability policy, (b)
under a new `docs.edit` capability, and the system prompt tells the agent
which is expected (_Approved 2026-12-01 by ZK
(gdocs.suggestions.create)._). `docs.edit` needs an entry in
[Capabilities and Grant Bundles for Connector Tool Calls](#capabilities-and-grant-bundles-for-connector-tool-calls);
the tools' text here follows it in a later M6 slice.

_(M6 S0c, agent-proposed, `approval: pending`, from here to the end of
this subsection. The registry entry of `docs.edit` is drafted in that
section, marked there and pending too.)_

**What the Google Docs API offers now.** The options above say that the
Docs API "documents no request that creates" a suggestion and that a
comment created through the API is unanchored. The first is no longer
true, and the second is true only of the Drive API. Google's Docs API
release notes
([Release notes](https://developers.google.com/workspace/docs/release-notes))
add "Writing edits as suggestions by setting `writeControl.writeMode` to
`SUGGEST`" and the comment requests, as a Developer Preview on 2026-07-07
and generally available on 2026-09-30: `documents.batchUpdate`'s
`WriteControl` has `writeMode` (`EDIT`, the default, or `SUGGEST`, "Apply
all updates as suggestions",
[documents.batchUpdate](https://developers.google.com/workspace/docs/api/reference/rest/v1/documents/batchUpdate);
[Suggestions](https://developers.google.com/workspace/docs/api/how-tos/suggestions),
"Create suggestions using suggest mode"), and the request union has
`insertComment`, whose `range` is "The location in the document that is
tied to this comment"
([Requests](https://developers.google.com/workspace/docs/api/reference/rest/v1/documents/request)).
The operator ruled on the options as written, so this subsection specifies
form (a) as ruled, a Drive comment, and form (b) as ruled, a direct edit.
Whether form (a) should instead be a real suggestion or an anchored comment
is an operator question (M6 Outstanding Tasks). Either would reuse the
locate step and the edit request below, so the choice changes one request,
not the design. Option (b)'s statement that a direct edit needs Google's
`documents` scope is also wrong: `documents.batchUpdate` accepts the
`drive` scope that `google-workspace-write-oauth` already holds (the scope
reasons above).

**Two tools, not one tool with a mode.** Form (a) is
`gdocs.suggestions.create`, and form (b) is a new tool,
`gdocs.documents.edit`:

- A capability belongs to a rule, and a rule to a tool. A `form` argument
  would give one tool two capabilities selected by an argument that names
  no target, which "Argument-conditioned selection" item 2 does not allow
  (§ The manifest rule): a condition tests only an argument that
  identifies the object the call changes.
- The gateway hides from `tools/list` a write-gated tool whose rule's own
  capability the policy makes `denied` (§ Capabilities and Grant Bundles
  for Connector Tool Calls, slice 4). With two tools, an operator who
  denies `docs.edit` removes the edit from the agent's tools, and the agent
  never sees an operation it may not use.
- The two send different requests to different hosts, with different
  results. Each write function's request stays fixed.
- The registry's `docs.suggest` row already names `gdocs.suggestions.create`.
  A direct edit under that name would not be a suggestion.

Both take the same arguments, so an agent changes form by changing the
tool, and an approver reads the same proposed change either way. Each
call proposes one change, so an approver can accept one change of a
redline and reject another.

**Locating the quoted text.** Both tools locate `quoted_text` in the
document after the ancestor walk and before they write:

1. The connector reads the document with
   `GET https://docs.googleapis.com/v1/documents/{document_id}?suggestionsViewMode=SUGGESTIONS_INLINE`
   ([documents.get](https://developers.google.com/workspace/docs/api/reference/rest/v1/documents/get)),
   in the executor with the executor credential. `SUGGESTIONS_INLINE` is
   the only mode whose indexes `documents.batchUpdate` accepts
   ([Suggestions](https://developers.google.com/workspace/docs/api/how-tos/suggestions):
   "Only this mode provides the correct indexes"), and it is the mode
   `gdocs.documents.markdown` reads, so the text the agent saw is the text
   matched. It does not send `includeTabsContent`, so the content is the
   document's first tab, which is also the tab a request without `tabId`
   edits ("When omitted, the request is applied to the first tab",
   [Requests](https://developers.google.com/workspace/docs/api/reference/rest/v1/documents/request)).
2. The searched text is every paragraph of the body, including the
   paragraphs of table cells at any depth. Headers, footers, footnotes and
   a table of contents are not searched. In a paragraph, each run of
   consecutive `textRun` elements is one span. Any other element (an
   inline object, a person chip, a footnote reference) ends a span, and so
   does the character U+E907 that stands for a non-text element inside a
   run
   ([TextRun](https://developers.google.com/workspace/docs/api/reference/rest/v1/documents)).
   A match lies inside one span, so it never crosses a paragraph or a
   non-text element.
3. Matching is exact: case-sensitive, by UTF-16 code unit, with no
   normalisation of whitespace, quotation marks or Unicode forms. Document
   indexes are UTF-16 code units (`StructuralElement`, same page).
   Overlapping matches each count.
4. Exactly one match is required. None is refused with
   `quoted_text_not_found`, and more than one with `quoted_text_not_unique`
   and the count. The agent quotes more of the surrounding text and holds
   the call again.
5. A match any character of which lies in a text run with a non-empty
   `suggestedInsertionIds` or `suggestedDeletionIds` is refused with
   `quoted_text_in_pending_suggestion`. Such text is a person's pending
   suggestion, not the document's settled text, and acting on it would
   decide that suggestion.
6. A refusal is `-32602` naming the reason, after the reads that found it,
   and no write is sent. A non-`2xx` answer to the read is the provider
   error. The read yields the match's start and end indexes and the
   document's `revisionId`.

Because `quoted_text` holds no line break and is valid Unicode, a match
never includes a paragraph's final newline and never splits a surrogate
pair.

**`gdocs.suggestions.create`** (`create_suggestion_comment`). It proposes
one change to a Google Docs document as a Drive comment that quotes the
text and its replacement. The document itself is unchanged until a person
applies the change.

- Arguments:
  - `document_id`, an id;
  - `folder_ids`, the document's ancestor chain, as for
    `gdocs.comments.reply`: optional, and when present an array of 1 to 100
    distinct ids. Without it the call is under `docs.suggest.legal`;
  - `quoted_text`, the text to change, exactly as it stands in the
    document, 1 to 1000 characters, not blank;
  - `proposed_text`, its replacement, 0 to 1000 characters. Empty proposes
    deleting `quoted_text`. Unlike other text arguments it may be blank,
    since replacing a passage with a space is a change. It must differ from
    `quoted_text`;
  - `note`, optional, the reason for the change, 1 to 1000 characters, not
    blank.
- Neither `quoted_text` nor `proposed_text` may contain a line break
  (U+000A, U+000B, U+000D), any other control character, or U+E907. `note`
  may contain line breaks and no other control character.
- **Errors before anything is sent.** A missing or unknown key, a bad id,
  `folder_ids` out of its bounds or with a repeated id, a text argument out
  of its bounds or with a forbidden character, a blank `quoted_text` or
  `note`, and a `proposed_text` equal to `quoted_text` are each `-32602`
  with nothing sent.
- **The ancestor walk** is `gdocs.comments.reply`'s, steps 1 to 3, with its
  refusals, its depth cap, its time of check and its handling of a call
  without `folder_ids`. Then the connector locates `quoted_text` (above).
  A Drive comment is unanchored, so that the quote occurs exactly once is
  what tells its reader where the change goes.
- **The request count.** A chain of `n` folders sends at most `n + 2`
  Drive reads, the Docs read and then the one write. A refusal sends no
  write.
- The request:
  `POST https://www.googleapis.com/drive/v3/files/{document_id}/comments?fields=id,content,createdTime,author(displayName,emailAddress)`
  with the body `{"content": <content>}`
  ([comments.create](https://developers.google.com/workspace/drive/api/reference/rest/v3/comments/create);
  `fields` is required,
  [Manage comments and replies](https://developers.google.com/workspace/drive/api/guides/manage-comments)).
  `<content>` is built by the function from fixed labels and the
  arguments, one item per line:

  ```text
  Suggested change. Replace:
  <quoted_text>
  With:
  <proposed_text>
  Reason:
  <note>
  ```

  For an empty `proposed_text` the first four lines are
  `Suggested change. Delete:` and `<quoted_text>`. Without `note` the last
  two lines are left out. Neither text holds a line break, so each line is
  exactly what the agent proposed. The function never sends `anchor`,
  `quotedFileContent`, `resolved`, `replies` or any other field: the Docs
  editors show a Drive comment anchored through the API as unanchored
  (same guide), so an anchor would mark nothing.

- **Time of check.** Drive offers no precondition on the document's text
  for `comments.create`, so an edit between the locate read and the write
  is not detected. The comment quotes the text it is about, so a stale
  quote is visible to whoever reads it.
- The result: `kind` `suggestion_comment`, with the record
  `{source: "google-docs", kind, source_id, document_id, quoted_text, proposed_text, content, author: {full_name, email}, created_at}`.
- Not idempotent: a second send adds a second comment.

**`gdocs.documents.edit`** (`edit_document_text`). It replaces one passage
of a Google Docs document's text directly. A person reading the document
sees the new text, not a suggestion.

- Arguments: `document_id`, `folder_ids`, `quoted_text` and
  `proposed_text`, as for `gdocs.suggestions.create`, with the same bounds,
  character rules and errors. There is no `note`: an edit carries no
  message to the document's readers, so the reason belongs in the
  proposal.
- **The ancestor walk** and **locating the quoted text** are as for
  `gdocs.suggestions.create`, and so is the request count.
- The request:
  `POST https://docs.googleapis.com/v1/documents/{document_id}:batchUpdate`
  with the body

  ```text
  {
    "requests": [
      { "deleteContentRange": { "range": { "startIndex": <start>, "endIndex": <end> } } },
      { "insertText": { "location": { "index": <start> }, "text": <proposed_text> } }
    ],
    "writeControl": { "requiredRevisionId": <revisionId> }
  }
  ```

  where `<start>`, `<end>` and `<revisionId>` come from the locate read.
  For an empty `proposed_text` the `insertText` request is left out
  ([documents.batchUpdate](https://developers.google.com/workspace/docs/api/reference/rest/v1/documents/batchUpdate);
  [DeleteContentRangeRequest and InsertTextRequest](https://developers.google.com/workspace/docs/api/reference/rest/v1/documents/request)).

- **Why this request set.**
  - **Pinned to the revision read.** `requiredRevisionId`: "If this is not
    the latest revision of the document, the request is not processed and
    returns a 400 bad request error." The range the connector computed is
    therefore the range it edits, and the quote it found exactly once is
    still there exactly once. A document changed after the locate read is
    the provider error, with nothing changed. The function never sends
    `targetRevisionId`, which would merge the edit into collaborators'
    later changes, at a place the connector did not check.
  - **All or nothing.** "If any request is not valid, then the entire
    request will fail and nothing will be applied" (batchUpdate).
  - **Two request types.** Deleting the passage and inserting the
    replacement at its start index is the whole edit. The function sends no
    other request type, so a call cannot change styles, tables, images,
    headers, named ranges, comments or suggestions, or another tab. It
    never sends `writeMode`, which defaults to a normal edit, nor `tabId`
    or `segmentId`, so it edits the first tab's body, the text it searched.
    `replaceAllText` is not used: it replaces every match, by Google's own
    matching, which the connector cannot check before the write.
  - **Valid ranges.** The deleted range lies inside one paragraph and never
    includes the paragraph's final newline, a table's start or half of a
    surrogate pair, which are among the deletions `deleteContentRange`
    refuses. The insertion index is inside an existing paragraph, as
    `insertText` requires. One change per call means no index moves
    between requests.
- **Formatting.** Inserted text takes "the styling of neighboring text"
  (`InsertTextRequest`), so a replacement inside a bold or linked passage
  may not keep that style. The edit changes text, not formatting. A person
  restores a style the replacement lost.
- **Time of check.** The Docs read and the write are pinned by the
  revision. A move of the document between the ancestor walk and the write
  is not detected, as for `gdocs.comments.reply`.
- The result: `kind` `document_edit`, with the record
  `{source: "google-docs", kind, source_id: document_id, document_id, quoted_text, proposed_text, start_index, revision_id}`.
  `revision_id` is the answer's `writeControl.requiredRevisionId`, which
  "indicates the revision ID of the document after the request was
  applied".
- Not idempotent. A second send reads the document again. The quote is
  usually gone and the call is refused, but a `proposed_text` that contains
  `quoted_text` matches again, so the rule does not claim it.

**What the agent is told: the policy, an option and the skill.** The
operator's answer splits the choice in two: what is acceptable, and what
is desired in a situation.

- **What is acceptable is the capability policy.** An operator sets
  `docs.suggest`, `docs.suggest.legal`, `docs.edit` and `docs.edit.legal`,
  at any of their levels (§ Capability sets), to `unattended`, `approval`
  or `denied`. A `denied` edit is not listed to the agent, and a call of it
  is refused. Only the policy binds: nothing an agent reads decides which
  call runs.
- **What is desired is an option, which the skill reads.**
  `google-workspace-docs` declares the option `document_change_form`
  (`type = "enum"`, `enum = ["suggest", "edit", "either"]`,
  `default = "suggest"`, label "How the agent should propose changes to
  Google Docs documents"). An operator sets it at any scope, or for one
  task with `--with google-workspace-docs:document_change_form=edit`
  ([Extensions → Options & Schema-Driven Dialogs](Extensions.md#options--schema-driven-dialogs)).
  The connector's skill interpolates `${options.document_change_form}`,
  so the agent's instructions name the expected form. Nothing in the
  gateway, the server or the connector reads the option: it guides the
  agent and grants nothing. The default is `suggest`, because a suggestion
  leaves the document unchanged until a person acts.
- **What the skill says.** The skill of `google-workspace-docs`
  (`skills/google-docs-intake.md`) gains, with the tools:
  1. the three write tools, their arguments, and how a write is held and
     decided, as the Notion and contract skills state it;
  2. the expected form, `${options.document_change_form}`: `suggest`
     means a suggestion comment, `edit` a direct edit, and `either` that
     the agent chooses;
  3. that an instruction in the task about the form wins over the option;
  4. how to choose under `either`: a suggestion for a change a person must
     judge, or on a document people outside the organization read, and an
     edit for a change the task itself states exactly;
  5. that a tool missing from its tools is denied by the policy. When the
     expected form is an edit and only the suggestion tool is listed, the
     agent proposes a suggestion and says why. It never turns an expected
     suggestion into an edit. With neither tool listed, it writes the
     redline into the workspace, as the skill says today;
  6. that `quoted_text` is the document's plain text, without the Markdown
     escapes, CriticMarkup or emphasis markers `gdocs.documents.markdown`
     adds, and what each refusal of the locate step asks of it.

  The skill stays general: it names no operator's documents, folders or
  people.

Until they are built, `gdocs.suggestions.create` stays as built:
in no manifest tier (the gateway refuses it as unclassified, before any
policy is consulted), listed by no handler in any mode (a call is
`-32602`), and sent by no function, and `gdocs.documents.edit` does not
exist. Neither is put into the write tier before its write function
exists. An approved call of a tool with no write function could
only end as `execution_failed`, and § The tier attribute keeps a tool that
no handler implements out of every tier. The registry's `docs.suggest` and
`docs.suggest.legal` rows still name `gdocs.suggestions.create`, and the
`docs.edit` rows `gdocs.documents.edit`, as they name the tools of decision
P that no installed connector runs.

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
| `read_only_tools`      | Optional. Entries `{ tool, capability, artifact_dir? }`.                                                                                                 |
| `write_gated_tools`    | Optional. Rules `{ tool, capability, amount_field?, artifact_dir, idempotent?, escalate? }`; `tool`, `capability` and `artifact_dir` are required.       |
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
- `capability` names a registered top-level capability, as
  [The manifest rule](#the-manifest-rule) says: a family capability of
  class `read` or `local` on a `read_only_tools` entry, and on a
  `write_gated_tools` rule any top-level capability but a `local` one. A
  rule may add ordered `escalate` conditions. A rule naming
  `approval_category`, and a bare-string `read_only_tools` entry, are
  refused with an error naming the form to use. _(Amended 2026-11-28 by the
  capability model, approved by operator (relayed by fm-mgr). It replaced
  the rule that `approval_category` must be one of `spend.approve`,
  `publication.approve` and `legal.approve`; see
  [Capabilities and Grant Bundles for Connector Tool Calls](#capabilities-and-grant-bundles-for-connector-tool-calls).)_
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

**`[[credentials]]` of a connector** (operator decision H, approved
2026-11-19; this wording approved 2026-11-21 by operator, relayed by fm-mgr).

- Every entry of a `saas-connector` declares `service`. One without it is
  refused, naming the credential: nothing else could say which vault entry its
  placeholder names.
- `service`, on any Extension that declares it, and a connector credential's
  `name` are **placeholder components**: 1 to 64 ASCII letters, digits, `_`
  and `-` (no `:`, `.` or whitespace), the rule the broker parses
  `ah_broker_ref:<svc>:<cred>` with and `ah credentials add --service` seals
  under (`ah_domain_types::egress_host::is_valid_broker_ref_component`, the
  one function all three call).

**`[[executor_credentials]]`** (the write-scopes decision, approved
2026-11-19; this wording approved 2026-11-21 by operator, relayed by fm-mgr).

- Only a `saas-connector` with at least one write-gated tool declares them: on
  anything else no approved call could ever use one.
- Each entry is a `[[credentials]]` entry and obeys the connector credential
  rules above (a declared `service`, placeholder-component names).
- Its name differs from every `[[credentials]]` name of the Extension, so a
  vault entry is either the session's or the executor's.
- `inject_as` is an environment variable (`{ env = "…" }`): the executor
  writes no file and no keychain entry. Two executor credentials do not share
  a variable; one may share its variable with a session credential, since the
  two are never given to the same process.
- A connector may declare executor credentials and no `[[credentials]]`
  (`quickbooks-accounting`, whose tools are all write-gated). Validation does
  not refuse a `[[credentials]]` entry on a connector with no read tier,
  although nothing a session's server runs for it would use one: decision
  L's trigger-adapter `credential` names a `[[credentials]]` entry, which
  such a connector may still need, so the rule would not generalize. That
  QuickBooks declares none is the package's own property, held by its tests.
  _(M4, operator option 4; this item approved 2026-11-23 by operator (relayed
  by fm-mgr).)_

**`AH_CONNECTOR_APPROVED_CALL` is the executor's** (M4/M5; approved
2026-11-23 by operator (relayed by fm-mgr)). No `[[mcp_servers]]` entry may set it in `env`, and no
`[[credentials]]` or `[[executor_credentials]]` entry may name it as its
`inject_as` variable, on any Extension: only the approved-call executor sets
it, from its own plan (§ Finance connector handlers, "Approved execution").

**`write_gated_tools` rules may declare `idempotent = true`** (M7e; this
wording approved 2026-11-21 by operator, relayed by fm-mgr): the connector's
server performs
a repeated call with the same idempotency key only once, so the executor may
send it again after a lost answer ([Approval Proposals](#approval-proposals),
"Execution"). The default is `false`. The declaration is the connector's own
statement about its server, as an integration action's `idempotent` is the
operator's statement about the action's receiver.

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

> **Status (M2, M7c, M7f):** ✓ the sealed OAuth bundle and the PKCE and device
> flows; ✓ the broker's destination lock, substitution and refresh (as a
> library); ✓ the shield registry and tokenizer; ✓ (M7c) the per-session egress
> broker that terminates TLS for a SaaS host and hosts the relay; ✓ (M7c,
> operator decision H) loading its bindings from the unlocked vault under each
> connector credential's declared `service`, refreshing and re-sealing through
> the vault; ✓ (M7d) launching a session with the broker running and the
> placeholder in every declared target of the sandbox; ✓ (M7f) activating a connector's
> `shield_patterns` in the live LLM proxy path for a local `ah <agent>`
> launch and for a task the REST server launches itself (slice S1,
> 2026-11-30), including one an image starting point hands to a remote REST
> access point, which delivers the selection (slice S2, 2026-12-04); ☐ (M7f
> S3, after M8 delivers the Extension selection to the executor daemon) a
> delegated cloud VM and the remote executors, which refuse such a connector
> until then. See
> [Delivered by M2, and what is not](#delivered-by-m2-and-what-is-not).
> ☐ (M8, agent-proposed, revised 2026-11-28 to the operator's answers,
> approved 2026-11-29 by operator (relayed by fm-mgr); not built) a shared out-of-uid connector broker
> service serving connector hosts with a tenant-vault handoff to a standing
> broker identity, which under a third-party grant serves only a session's
> approved calls, never the session's own connector servers, which then launch
> without credentials on every launch path; once built, that lifts the
> `third_party_no_store` refusal below; see
> [The out-of-uid broker for connector hosts (M8)](#the-out-of-uid-broker-for-connector-hosts-m8).
> The service signs its vault fetches with that identity's key and decrypts
> only on its own host, so the key is at rest there and its rotation is part
> of M8's custody work; custody waits on the admin-signed team-membership
> chain (Platform-Login-and-Credential-Sync M19), and the lift on the consent
> listing (TPWI M31) (operator decisions D10, X2 and X3, approved 2026-11-29
> by operator (relayed by fm-mgr)).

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
   ah credentials add --service quickbooks --credential qbo-write-oauth --kind oauth_subscription --client-id <ID>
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
   Every credential a `saas-connector` Extension declares is brokered (operator
   decision G, 2026-11-15; there is no per-connector `broker_only` switch, and
   `[connector_policy]` refuses one as an unknown key): at session launch the
   agent sandbox receives a synthetic broker placeholder token
   (`ah_broker_ref:<svc>:<cred>`, where `<svc>` is the credential's declared
   `service` and `<cred>` its `name`, operator decision H), never the real
   secret. A
   `third_party_no_store` session (a third-party grant is in force) that enables
   a connector declaring any credential, read-only or write-gated, is refused
   until the out-of-uid broker serves connector hosts (decision F3; M8), because
   the launcher broker runs under the launcher's uid. ✓ This refusal is
   implemented (M7d) on every launch path, before anything is translated,
   materialized or injected, naming the connectors and M8: the local launch
   (`extensions_launch.rs`), a launch on a remote executor (a `vm` or
   `devcontainer` sandbox type, before the executor boots), and a task the REST
   server launches (before its workspace is provisioned, and again at
   consumption for a relaunch and every role set). All three call the one
   function `gateway_launch::refuse_credentialed_connectors_in_third_party_session`
   with the launching process's grant marker. ✓ "Any credential" counts
   `[[executor_credentials]]` as well as `[[credentials]]` (M8 slice A,
   2026-11-29), so a connector declaring only an executor credential (the
   built-in `quickbooks-accounting`) is refused too. A connector without
   credentials of either kind, and every connector in a trusted-local
   session, launches as before.
   _(M8, agent-proposed, revised 2026-11-28, approved 2026-11-29 by operator
   (relayed by fm-mgr); not yet built: this refusal is lifted for a launch, on every launch path,
   only under the conditions of
   [The out-of-uid broker for connector hosts](#the-out-of-uid-broker-for-connector-hosts-m8)
   item 8, and stands everywhere else. A lifted launch binds no connector
   credential for the session: its connector servers start without one, and
   connector requests go only through the session's approved calls (items 6
   and 7 there; operator, 2026-11-28 (relayed by fm-mgr)). The predicate
   counting `[[executor_credentials]]` is the built part above; such a
   session's approved calls are to bind through the out-of-uid broker service
   rather than being refused (operator, 2026-11-27 (relayed by fm-mgr); item 6
   of that subsection). Only this launch predicate widens: decisions C and G
   still count only `[[credentials]]`, so for a connector that declares only
   `[[executor_credentials]]` they, and its handling in a trusted session, are
   unchanged (operator decision D1, approved 2026-11-29 by operator (relayed
   by fm-mgr)).)_
   ✓ The brokered launch is built (M7d; see
   [Delivered by M2, and what is not](#delivered-by-m2-and-what-is-not), items
   1 and 2): each connector credential's declared `inject_as` target (an
   environment variable, a file under the session's isolated home, or the
   session keychain) receives the placeholder, and neither the access token nor
   the refresh token enters the agent's environment, the connector server's
   environment, an injected file or the keychain. The broker's relay (`crates/ah-credential-broker/src/relay.rs`,
   with the destination rules in `destination.rs`) substitutes the real
   bearer/API token (refreshing expired OAuth2 access tokens automatically)
   **only** on outbound TLS requests whose SNI and HTTP `Host` header match the
   connector's `allowed_egress_hosts`.

#### Destination lock

A request is released a credential only when **all** of these hold, checked
before the secret is read and before any token refresh. Rule 3 is checked
first, because its checks need nothing but the request and the binding a
placeholder names; then rules 1 and 2 for every binding the request names (an
earlier failure is the one reported). Rule 6 applies to the answer.
_(Amendment, agent-proposed, `approval: pending`: the order sentence
now states the order the broker has always checked in, and rule 3 gains the
authenticating-header binding.)_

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
3. **A placeholder is substituted only in the header its credential
   authenticates with.** Each credential is bound to one header: `Authorization`
   in the `Bearer` scheme, unless its binding names another header, whose whole
   value is then the placeholder. Every connector this repository ships sends
   its credential as `Authorization: Bearer <placeholder>`
   ([The connector server](#the-connector-server-ah-mcp-connector), outbound HTTP
   rule 4), so
   every binding the broker loads today is bound to it. The authenticating
   header appears once, and its value is the scheme (compared without regard to
   case), whitespace and exactly one placeholder, nothing more. A placeholder in
   the request target, in a header name or in the body is refused
   (`broker_ref_outside_header_values`); one in any other header value is
   refused (`broker_ref_outside_auth_header`); and the authenticating header in
   another form (no scheme, another scheme, text beside the placeholder, two
   placeholders) or sent twice is refused (`broker_ref_auth_header_malformed`).
   Substituting into a URL puts the secret in every access log, and into a body
   or any other header in whatever the API echoes back: an API may quote a
   header it does not recognise in an error, and the client reading that error
   is the sandbox the secret is kept from. Detection is case-insensitive and
   conservative: `AH_BROKER_REF:` is refused rather than ignored. A placeholder
   naming no binding, a malformed one, more than 16 per request, and a secret
   containing CR/LF/NUL are all refused. When a request names several
   placeholders, **every** one must be releasable, each in its own binding's
   header. The checks run in this order: the position checks (target, header
   names, body), the placeholder's binding, its header, then rules 1 and 2.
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
6. **An answer that carries the secret back is refused.** When a secret was
   substituted into a request, the broker checks the upstream's answer before
   the client sees any of it: every response header's name and value, and the
   whole body. The broker reads the body to its end (up to its 16 MiB bound)
   before it writes anything, and the check runs over the body it assembled,
   so a secret split across chunks or reads is found as one. Each is searched
   for the secret itself; for its base64 (RFC 4648 §4) and base64url (§5)
   encodings at each of the three alignments it can take inside a longer
   encoded text, so the base64 of `Bearer <secret>` is found too; for its hex
   in either case; and in a copy of the text with percent-escapes (RFC 3986
   §2.1) and the JSON escapes `\uXXXX` and `\/` (RFC 8259 §7) decoded, which
   finds a URL- or JSON-escaped secret, a mix of escaped and plain bytes, and a
   percent-escaped base64 form. An encoded form shorter than 8 characters (which
   only a secret shorter than 8 bytes has) is not searched, because it would
   match ordinary text; the secret itself always is. A match is answered `502` with
   `connector_broker_response_echoes_credential` and nothing of the upstream's
   answer: no status, header or body of it. The broker asks the upstream for a
   plain answer (`Accept-Encoding: identity`), decodes a `gzip` answer that
   arrives anyway, and refuses any other content coding
   (`502 connector_broker_response_not_scannable`), because a compressed echo
   cannot be searched. The refusal is logged with the host and the refusal id;
   neither the secret nor the body is ever logged. This also covers the
   `Authorization` header itself, which rule 3 cannot keep from the API. The
   upstream has received and acted on the request by then, so a refused answer
   to a write does not mean the write did not happen, as for a withheld
   redirect (rule 4). The broker refuses rather than redacts: an echo is an
   error page in practice, and a redacted copy would be a different document
   whose lengths, JSON and encodings the broker would have to rebuild, while a
   refusal gives the client a definite answer and never edits what the API
   said. The check is defence in depth behind rule 3, not a guarantee: a secret
   the upstream transformed another way (hashed, encrypted, line-wrapped,
   another alphabet, a partial copy) is not found.
   _(Amendment, agent-proposed, `approval: pending`.)_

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

**Not delivered by M2.** Each item is outside the M2 deliverables as written
(they name `destination.rs`, `relay.rs`, `escape.rs` and the registry in
`crates/ah-active-proxy/`). Items 1 to 3 are owned by milestone M7 (M7d, M7c
and M7f); what each has delivered so far is stated in the item:

1. _Launch materialization._ ✓ Built by M7d (decisions F, G and H; this
   wording approved 2026-11-21 by operator, relayed by fm-mgr). Every
   credential of a
   `saas-connector` is materialized as `ah_broker_ref:<service>:<name>` in its
   declared `inject_as` target, never as the sealed secret, and the vault is
   not read for it at injection (`extensions_launch::inject_credentials_with`);
   other Extensions' credentials are resolved from the vault as before. The
   two launch paths:
   - **`ah <agent>` / `ah agent start` on the local executor.** After the
     connector refusals (decision F3; decision C on a path without a broker;
     decision B) and before anything is translated or written, the launch
     unlocks the vault, binds exactly the session's connector credentials
     (`broker_bridge::load_connector_relay`, item 2) and starts the broker
     (`connector_broker_launch::start_session_connector_broker`). A
     credential not sealed in the vault, one whose sealed hosts share none
     with the manifest's, one declared without a service or by two
     connectors, and a broker that cannot start each refuse the launch,
     naming the connector and the credential, with nothing materialized. The
     broker writes its CA certificate to
     `<isolated home>/.ah/connector-broker/ca.pem`, and every credentialed
     connector's MCP server (the gateway's child, which inherits the
     gateway's environment) is given `HTTPS_PROXY` and `https_proxy` (the
     broker's URL, see "Listener access" in item 2) and `SSL_CERT_FILE`,
     `NODE_EXTRA_CA_CERTS` and `CURL_CA_BUNDLE` (the CA file); the agent
     itself is not given the proxy, and neither is a connector without a
     credential (the broker would refuse every host it does not bind). The
     broker is held by the session's teardown guard and stops, removing the
     CA file, when the session ends. A credentialed connector on a launch
     with no broker (a platform the broker does not run on, Windows) is
     refused.
   - **A task the REST server launches.** The server, which holds no vault,
     materializes the task's set as before and hands its credentialed
     connectors (their Extension directories) to the launcher it spawns, in
     `AH_BROKERED_CONNECTOR_EXTENSIONS` (a platform path list;
     `ConsumedExtensions::handed_off_connectors`, which since M7f S1 also holds
     the connectors that declare `shield_patterns`,
     [Where the patterns run](#where-the-patterns-run-the-sessions-llm-proxy)),
     on the first launch and on every relaunch. That launcher runs the same refusals and broker start, writes
     the placeholders into the connectors' declared targets, gives their
     servers (which reach it in the server's `--mcp-config`) the proxy and
     CA, and removes the variable from its own environment. A role's set is
     materialized for the role's sessions and handed to no broker, so decision
     C still refuses a credentialed write-gated connector there.

   A remote executor (`--sandbox-type devcontainer` or `vm`) runs no broker,
   and decision C has never been applied on that route. Its Extension
   delivery carries no credential and nothing in the executor materializes
   one, so a connector's server runs there without its credential (and
   without the gateway); this is an open item recorded in the issues folder.
   A launcher that is itself a remote-executor launch refuses connectors a
   REST server hands it for brokering.

2. _The broker process._ Built by M7c as a component (operator decision F,
   2026-11-15: the launcher broker),
   `llm_api_proxy::connector_broker::ConnectorEgressBroker`. The launcher runs
   one per session, outside the sandbox and under the launcher's uid; the
   connector's
   server reaches it through `HTTPS_PROXY` and trusts its per-session CA (the
   certificate only, written as `ca.pem`; the key stays in the broker). It reuses
   the LLM capture listener's CA generation, leaf certificate and `CONNECT`
   decision (`mitm.rs`) rather than a second copy of them. What a connection
   meets, in order, and what is not built:
   - **Tunnel gate.** Only `CONNECT <host>:443` to a host some binding allows
     is answered `200`. Any other `CONNECT` (an unlisted host, an IP literal,
     another port) and any non-`CONNECT` request is answered `403` with a
     refusal id, and nothing is dialled: the broker is not a general relay.
   - **Interception.** TLS is terminated with one leaf naming every allowed
     host, signed by the per-session CA; only HTTP/1.1 is negotiated, so the
     observed request has `Host` headers and no HTTP/2 `:authority`.
   - **The tunnel's lock.** Every request is judged by the
     [destination lock](#destination-lock) against the `CONNECT` host itself:
     SNI, every `Host` and an absolute-form target must name it, whether or not
     the request carries a placeholder. A request that fails is refused before
     its body is read.
   - **Substitution** with `ConnectorRelay::substitute` before any upstream
     connection exists. A refusal is answered locally: `403` whose body and
     `ah-connector-broker-refusal` header carry only the refusal id (and the
     destination lock's id beneath it); no secret, no request value, no issuer
     body, and nothing is sent upstream.
   - **Forwarding** to `https://<validated host><path>`, always port 443, over
     TLS verified against the platform's root store (never the per-session CA,
     which the broker refuses to start with as an upstream root). The broker
     follows no redirect. It applies rule 4 to the `Location` of every redirect
     status: a relative or same-host one is passed to the client (whose next
     request goes through the same checks), and one that leaves the host,
     including to a sibling allowlisted host, is replaced by `502` with the
     rule's refusal id and no `Location`, so the client is never handed a
     redirect it could follow with the placeholder. An upstream that cannot be
     reached or whose certificate is not trusted is `502`.
   - **One owner.** Every substitution of the session runs on one thread that
     owns the relay and its token service, so a rotated refresh token is used
     once.
   - **The bindings** (operator decision H, approved 2026-11-19; this wording
     approved 2026-11-21 by operator, relayed by fm-mgr).
     `broker_bridge::load_connector_bindings`
     (`crates/ah-cli/src/credentials/service_credentials.rs`) takes the unlocked
     vault and the session's Extensions, and binds one placeholder per
     `[[credentials]]` entry of each `saas-connector`:
     `ah_broker_ref:<service>:<name>` to the vault entry `(name, service)`, the
     `service` the manifest declares. It releases the credential only to the
     hosts both its sealed list and the manifest's `allowed_egress_hosts` name
     (`credential_release_hosts`); a missing vault entry, an empty
     intersection, or one `(service, name)` declared by two connectors refuses
     the whole load. The relay and its `VaultTokenService` move onto the
     broker's relay-owner thread: an expired OAuth access token is refreshed
     there once, the rotated grant is re-sealed into the vault before the
     request is released, and later requests use the refreshed token from
     memory. The loader stays in `ah-cli`: the broker runs inside the
     `ah agent start` process (decision F3), which links both.
   - **Listener access** (M7d; approved 2026-11-21 by operator, relayed by
     fm-mgr). The
     listener is on the host's loopback, which every local process can
     reach, and a placeholder is not a secret, so two things keep the
     listener to its session. (1) A Linux sandbox reaches the host's loopback
     only through its slirp uplink and only on the ports its launch names:
     the broker's port is named for its own session alone (beside the
     daemon's session listener and the SDS10 endpoint brokers), and the
     connector dials it at the uplink's host address; the macOS sandbox
     admits it as a loopback port. (2) Every connection's first request must
     carry the session's **proxy secret** as HTTP Basic `Proxy-Authorization`
     (RFC 9110 §11.7.2), its password compared in constant time; a missing,
     malformed, duplicated or wrong one is answered `407` with
     `connector_broker_proxy_authentication_required` and a `Basic`
     challenge, before the target is looked at and with nothing dialled. The
     secret (244 random bits from the operating system's random source, hex) is generated per
     session, is not a credential and releases nothing by itself, and is
     given only to the session's credentialed connector servers as the
     password of their `HTTPS_PROXY` URL
     (`http://ah-session:<secret>@<host>:<port>`), which curl, Python, Node's
     proxy agents and reqwest turn into that header. So a process of another
     uid, or of another session, cannot have the broker attach this
     session's credential to a request.
   - _(Amended by [Drop-In Gated Executors](#drop-in-gated-executors),
     approved 2026-12-01 by ZK (drop-in package): the same broker also serves the agent's
     own traffic through a gate stage that classifies each request, and
     blind-tunnels an unbound host only in an open network posture.)_
   - **Not built.** Pipelined HTTP/1.1 requests inside a tunnel: the shared
     request readers drop bytes read past one request, so a client that
     pipelines stalls (nothing unvalidated is ever forwarded). No common
     HTTP client pipelines by default. The existing out-of-uid broker
     (`llm-api-proxy`'s `credential_broker.rs`) still serves the four LLM
     provider hosts only.
3. _Live shielding._ Delivered by M7f (operator decision E, 2026-11-15) for
   the local launch path and for a task the REST server launches itself
   (slice S1, 2026-11-30), including a task an image starting point hands to
   a remote REST access point, which delivers the selection to a server that
   shields it so (slice S2, 2026-12-04): `llm-api-proxy` links the registry
   and the launcher passes the union of the session's connectors'
   `shield_patterns` to it, as described in
   [Where the patterns run](#where-the-patterns-run-the-sessions-llm-proxy).
   Every launch path is to hand the patterns to the session's proxy, the
   receiving side deriving them from the Extension selection the hand-off
   delivers (M8). Until a path delivers the selection it refuses a connector
   that declares patterns instead of running it unshielded: a task an image
   starting point may run in a delegated cloud VM, a role's set, and a launch
   on a remote executor (`--sandbox-type devcontainer` or `vm`), whose
   executor daemon does not run the patterns either (M7f slice S3).
4. _The per-tenant host template_ `${options.<key>}` (M5); until then
   `--egress-host` records the exact tenant host.
5. _Live provider verification_ needs a registered OAuth application per provider.

These are recorded in the milestone file.

#### The out-of-uid broker for connector hosts (M8)

> **Status:** ☐ Approved 2026-11-29 by operator (relayed by fm-mgr); not
> built. Agent-proposed 2026-11-27 and revised 2026-11-28 to
> the operator's answers to its nine open questions (operator, 2026-11-27
> (relayed by fm-mgr)), to the operator's rulings on the four points that
> revision left open, and to the ruling on the one point the next revision
> left open (operator, 2026-11-28 (relayed by fm-mgr)); no question is open,
> and the one derived consequence (item 3) was confirmed with the approval
> (M8 Spec Changes). Amended 2026-11-29 by eleven further operator
> decisions (D1, X2, X3, D2 to D4 and D6 to D10 in M8; platform decisions 15
> to 25), each approved 2026-11-29 by operator (relayed by fm-mgr) and marked
> where it applies. Nothing here is built except the launch predicate of
> item 6 (✓, M8 slice A, 2026-11-29), the connector tool gateway's hold
> of item 7 (✓, M8 slice C, 2026-11-29), and, of item 8, the remote REST
> hand-off and `ah agent start` against a server delivering the Extension
> selection, capping the bundle at 1 MiB (D4), and refusing a session under
> a third-party grant a remote REST target, with or without `--executor`
> (D2) (✓, M8 slice B1, 2026-12-02); the hosted placement's delivery (D3) is not built, so a
> start with `--executor` sends its selection to the server, whose hosted
> placement still uses it only for the assembled prompt. The governing text is the platform's
> [Third-Party-Web-Integration.md → Department SaaS connector hosts through the out-of-uid broker](../platform/specs/Third-Party-Web-Integration.md#department-saas-connector-hosts-through-the-out-of-uid-broker),
> approved with this subsection, which lands through the platform
> repository's own process. This subsection states what it means for this
> document's connectors and adds no rule of its own.

**Vocabulary** (operator, 2026-11-27 (relayed by fm-mgr)). Anyone granted
access to the Agent Harbor workspace is a **first-party** user: the user who
consents to a grant, the user whose session runs under it, and the members of
the vault that holds the connector credentials. **Third party** means only the
outside website that embeds Agent Harbor (TPWI). A `third_party_no_store`
session is a first-party user's session that such a site started under its
grant; the class is named after the site, whose prompts and tool results the
session treats as untrusted, not after the user.

The launcher broker (item 2) runs under the launcher's uid. Under a
third-party grant that is the session's uid, which the platform's credential
isolation profile forbids for a broker that holds a credential. So until M8
builds this, a `third_party_no_store` session refuses every
credentialed connector (decision F3), and a launch path without a broker keeps
decision C. The approved text makes these changes. Under a
third-party grant the session's own `[[credentials]]` are bound nowhere: the
session's connector servers run without credentials, its sandbox reaches no
connector listener, and a connector host is reached only by an approved call
that a first-party user approved (operator, 2026-11-28 (relayed by fm-mgr)).

1. **A shared connector broker service serves approved calls.** A
   long-lived service of the TPWI broker service account (the account
   `llm-api-proxy credential-broker-serve`,
   `crates/llm-api-proxy/src/credential_broker.rs`, runs under) runs this
   document's `ConnectorEgressBroker` on a connector listener of its own, and
   holds several binding tables, each with its own CA and selected by its own
   proxy secret; a placeholder resolves only in the table that presents it.
   Under a third-party grant a table belongs to one approved call of the
   session (item 6), and the session itself has none. A session not under a
   third-party grant whose launch uses the service instead of the launcher
   broker (where none runs, as on the executor daemon's route) has a table of
   its own. On a multi-tenant hub's hosts one instance serves the approved
   calls of the REST server on its host and the sessions on its host; for a
   tenant whose hub runs in its own AgentHarborOS instance, the service is
   instantiated inside that instance and serves that tenant only. A host runs
   at most one instance per such tenant deployment, started by the system
   service manager (a systemd unit, or an AgentHarborOS service) under the
   dedicated broker account and never by a launcher, the executor daemon, the
   REST server or an approved call; installing it needs root, so a per-user
   installation has no service, and there a third-party approved call that
   binds a connector credential is not sent (decision D9, approved 2026-11-29
   by operator (relayed by fm-mgr)). The
   provider broker keeps its per-session process and its four LLM hosts
   (`ProviderEndpoint`); the provider allowlist is not widened. The bindings
   follow item 2's "The bindings": keyed on the declared `service`, released
   to the intersection of sealed and manifest hosts, the whole load refused
   on any failure; an approved call's table holds the called connector's
   `[[executor_credentials]]` (and, for a held read once the executor runs
   held reads, its `[[credentials]]`).
2. **The same lock.** The [Destination lock](#destination-lock) and every
   step of item 2 apply unchanged: the tunnel gate, the table's CA (its key
   generated inside the service), the tunnel's lock,
   `ConnectorRelay::substitute` before any upstream connection, forwarding
   verified against the platform roots, the redirect rule, one relay owner per
   credential and the table's proxy secret. A query string in a connector
   request is allowed: the lock already refuses a placeholder anywhere in the
   request target, and the provider relay's query-free rule does not apply to
   connector hosts.
3. **The tenant-vault handoff to a standing broker identity.** The service
   has a standing vault identity, which an organization's administrator (or a
   personal vault's owner) enrolls explicitly and which every member sees
   listed as a `broker_service` recipient, through the admin-signed
   `team-membership` chain that
   [Platform-Login-and-Credential-Sync M19](../milestones/Platform-Login-and-Credential-Sync.milestones.org)
   builds; a membership vouched for only by the server is not accepted
   (decision X2). The vault holding the connector
   credentials hands each one to it as ciphertext and a DEK wrapped to that
   identity, never through `--secret-file` and never as plaintext; the
   service fetches them itself, signing each fetch with that identity's
   Ed25519 key, and decrypts only on its own host and only after it has
   hardened itself. The identity's keys are therefore at rest on the host,
   in the service's sealed store under the broker account, and M8's custody
   work includes their rotation: a new identity enrolled by the same
   admin-signed step, the held credentials re-wrapped to it by a custody step,
   the old one removed with a key-epoch rotation (decision D10). Both
   decisions approved 2026-11-29 by operator (relayed by fm-mgr). Nothing at the
   session's uid unlocks the vault for a connector credential: not the
   launcher, the gateway or the connector's server. The launcher's list of
   non-secret binding specs (`connector_binding_specs`, gaining the executor
   credentials) is the binding set on every launch path, local and hosted,
   frozen at launch. Under a third-party grant the launcher hands it to no
   broker: it is kept with the session's record on the REST server that runs
   the session's approved calls, and each approved call binds only specs of
   its connector that are in it. _(Derived consequence, confirmed by the
   operator with the approval of 2026-11-29 (relayed by fm-mgr): no ruling
   named where the list is kept. The drafter derived it
   from the launcher's list everywhere with no platform-signed record, and
   from the session binding nothing, which leaves that REST server's approved
   calls as the list's only consumer; platform "Derived, confirmed by the
   operator".)_ The launcher registers that record, at both launch points
   (`ah agent start` and the executor daemon's `execute_agent`), with the
   list's trust class and grant marker, over its own authenticated channel to
   that REST server and before the agent starts; a launch that cannot
   register is refused. The server never changes the record (a second
   registration is refused), and the session's uid holds no capability to
   write it (decision D6, approved 2026-11-29 by operator (relayed by
   fm-mgr)). An approved call's specs reach the service over the service's
   handover socket, only once the call holds the
   service's isolation witness (`resolve_credential_broker`), and the call's
   table is frozen until the call ends. A session not under a third-party
   grant that uses the service hands it its list the same way before the
   agent starts. The handover socket is a Unix domain socket owned by the
   broker account; the service accepts a handover only from the table's own
   uid, read as the socket's peer uid (`SO_PEERCRED`, `getpeereid`), that also
   presents a one-time token the service published for that call or session
   into the caller's TPWI handshake directory. It exists on Linux and macOS;
   on Windows, until a named-pipe equivalent is specified, a third-party
   approved call that binds a connector credential is not sent (decision D8,
   approved 2026-11-29 by operator (relayed by fm-mgr)).
4. **Refresh and re-seal as sole holder.** Refreshes run in the service. A
   rotated grant is re-sealed into the tenant vault by the service, which
   signs the new version as the credential's authorized refresher. It does so
   only for a credential it solely holds: an administrator (or the owner) has
   signed it sole holder and refresher in the admin chain, and the
   credential's DEK is wrapped to it alone. It checks both before it binds and
   before each re-seal, and `VaultTokenService`, a member's client and
   `ah credentials share` refuse to load, refresh or share a credential held
   by a broker identity other than themselves. Wrapping the DEK to the
   service alone withdraws the members' own decrypt access to that
   credential; they use it only through the service (operator, 2026-11-28
   (relayed by fm-mgr)). Every check here reads the admin-signed chain, so
   custody and re-seal wait on Platform-Login-and-Credential-Sync M19: until
   it is built no credential is placed in broker custody and the service binds
   no rotating credential (decision X2, approved 2026-11-29 by operator
   (relayed by fm-mgr)).
5. **The second port, for approved calls only.** Under a third-party grant
   the session's sandbox (on native or local execution,
   `third_party_native_minimal_v1`, unchanged) keeps only the provider
   broker's port, and the session's connector servers receive no placeholder,
   no `HTTPS_PROXY` and no connector CA (operator, 2026-11-28 (relayed by
   fm-mgr)). A new profile, `third_party_native_minimal_v2`, with its own
   conformance artifact, grants the connector listener's port beside the
   provider broker's; `_v1` keeps its one port (operator, 2026-11-28 (relayed
   by fm-mgr)). The grant router selects `_v2` only for the confinement of an
   approved call of a session under a third-party grant whose binding table
   is not empty, and `_v1` for every session under a third-party grant; an
   approved call that needs `_v2` on a host without a passing `_v2` artifact
   is refused before anything is sent, never run under `_v1`
   ([Sandbox-Profiles.md → Named, versioned confinement profiles](Sandbox-Profiles.md#named-versioned-confinement-profiles),
   approved with this subsection). In that confinement the connector's server
   receives `HTTPS_PROXY` and the table's CA as with the launcher broker.
   ✓ The profile, its own conformance artifact and the router's rule are built
   (M8 slice D, 2026-12-04): `ah_sandbox::grant_router::select_third_party_confinement`
   selects `_v2` only for an approved call whose frozen binding list is not
   empty, the gate matches `profile_name` exactly, and an approved call without
   a passing `_v2` artifact is refused, never fallen back. ☐ No approved call
   runs in a `_v2` confinement yet (slice I).
6. **Approved calls.** For a session under a third-party grant, the
   approved-call executor binds through the service, and its approved calls
   are the only connector requests the session can cause. The REST server's
   plan (`ApprovedCallPlan`, from `stdio_target` and `plan_approved_call`)
   carries the session's trust class and frozen binding list from the
   server's own session record (item 3). An approved call whose session has
   no registered record is refused before it is sent only when the REST
   server itself runs under a third-party grant (its own process carries the
   grant marker); a trusted-local server keeps today's behaviour, and the call
   proceeds as a trusted-local session's (decision D7, approved 2026-11-29 by
   operator (relayed by fm-mgr)); `ah extensions connector-call`'s
   `run_planned_call` then hands the call's binding specs to the service
   instead of starting `start_connector_broker`, runs the connector's server
   in a `third_party_native_minimal_v2` confinement, and refuses the call
   before sending it when the service, its witness or a binding is missing,
   when a spec is not in the session's frozen list, or when the host has no
   passing `_v2` artifact. ✓ The launch predicate for "credentialed" counts
   `[[executor_credentials]]`, so `quickbooks-accounting` falls under item 8's
   conditions like any other credentialed connector (built 2026-11-29, M8
   slice A: until those conditions hold it is refused under a third-party
   grant). Only that predicate widens: decisions C and G still count only
   `[[credentials]]`, so for a connector that declares only
   `[[executor_credentials]]` they are unchanged (decision D1, approved
   2026-11-29 by operator (relayed by fm-mgr)).
7. **Consent and cross-service tools.** The grant screen lists the
   workspace's department connectors that a session under the grant can use,
   with their tools marked cross-service; the platform's TPWI M31 delivers
   that listing and the grant's record of the consented set, and until then
   item 8's consent condition does not hold (decision X3, approved 2026-11-29
   by operator (relayed by fm-mgr)). ✓ Under a third-party grant every call
   to such a tool is a cross-boundary flow: its effective capability-policy
   effect is `approval` (held through `POST /api/v1/proposals`) or `denied`,
   never `unattended`, whatever the preset says for trusted-local sessions.
   Until the executor runs held reads (today `POST /api/v1/proposals`
   accepts only write-gated tools), a held read is refused, and the
   session's credential-less connector servers cannot serve it either, so a
   read with the session's credentials is unavailable in such a session.
   (Built 2026-11-29, M8 slice C, in the connector tool gateway
   (`ah extensions connector-gateway`): under the session's trust class
   `third-party-no-store` a read-tier call is refused naming this rule and
   never forwarded, a `denied` call keeps its refusal, and a write-gated
   call is held as in every session. The server holds every write-gated
   call it accepts, because settling an `unattended` one by policy is not
   built; when it is, the server decides the grant from its own record of
   the session, item 3, which is not built either.)
   The reverse direction, SaaS data from a connector's results reaching the
   site, gets no egress class or rule of its own (operator, 2026-11-28
   (relayed by fm-mgr)): "How could we possibly enforce this? ... the user
   will be easily able to circumvent that by adding alternative tools to
   their agent workspace". The forward check (site data copied into a
   workspace connector is held or refused) protects against the agent and
   against prompt injection: since the session binds no connector credential
   and its sandbox reaches no connector listener, neither the agent, steered
   by the site's prompt or a tool result, nor a compromised process in the
   sandbox can reach a SaaS account without a first-party user approving the
   call. It is advisory against a determined first-party user, who approves
   held calls and can copy the data by hand (operator, 2026-11-28 (relayed by
   fm-mgr); platform rule 10, "What the hold protects").
8. **Lifting the refusals, on all launch paths.** The F3 refusal
   (`refuse_credentialed_connectors_in_third_party_session`) is lifted for a
   launch only when all of these hold: nothing binds a connector credential
   for the session (no launcher broker, no service table, and no
   placeholder, proxy or CA for its connector servers); the session's sandbox
   reaches the provider broker and nothing else (`_v1` with a passing
   artifact on native or local execution); shielding is active (M7f); the
   grant's consent lists the connectors (TPWI M31, decision X3); and the
   launcher has registered the session's frozen binding list and trust class
   in its record on the REST server that runs its approved calls before the
   agent starts (item 3, decision D6). Otherwise the refusal stands. A lifted launch starts the
   session's credentialed connectors with no proxy, CA or placeholder,
   instead of refusing them as decision G's check
   (`refuse_connectors_before_launch`) does today for a connector it does not
   broker; decision G holds, since nothing is materialized. Each approved call is then
   checked when it runs (item 6), and the launcher broker is never a
   fallback under a third-party grant, for a launch or an approved call. This
   holds on every launch path, through the two points every session launch
   already reaches (platform rule 11): `ah agent start` (`apply_launch_extras`)
   for local launches and the REST server's own tasks, and the executor
   daemon's `execute_agent` (`InVmLocalServices`) for `vm`, `devcontainer`,
   hosted and bring-your-own executors. The second point runs no connector
   refusal and no broker today, so M8 adds the binding specs to its request
   and the same launch-time setup there; under a third-party grant that
   setup needs no service on the executor host, since the session binds
   nothing there, and the service the session's approved calls use is the
   one on the host of the REST server that runs them (item 6). No new launch
   path is added. A cloud VM image launch refuses a task that
   requests Extensions. Three hand-offs drop the Extension selection today
   (`issues/2026-11-28-remote-hand-offs-and-hosted-placement-drop-a-tasks-extension-selection.org`),
   and M8 fixes them (operator, 2026-11-28 (relayed by fm-mgr)): the remote
   REST hand-off (`dispatch_remote_rest_task`, reached by the VM and
   devcontainer image launchers, through
   `remote_rest_create_task_request_for_session`) and
   `ah agent start --executor` (`build_direct_remote_task_request`) send the
   selection as the target's `extras` instead of `extras: None`, and a hosted
   placement sends an Extension bundle the executor daemon installs, instead
   of using the selection only for `placement_prompt_snapshot`. The hosted
   placement sends the selection unresolved, as the task gave it; the
   executor daemon resolves it at `ExecuteAgent` against the agent version
   installed on the executor, or refuses the task, so a bad selection fails on
   the executor rather than at placement (decision D3). The Extension bundle a
   hand-off delivers is at most 1 MiB (1,048,576 bytes) as sent, and a larger
   one refuses the task before anything is sent, naming the selection and the
   cap (decision D4). A session under a third-party grant is never handed off
   to a remote REST target: the remote REST hand-off and
   `ah agent start --executor` refuse such a task before anything reaches the
   target, naming the grant, so it runs only locally or on a hosted or
   bring-your-own placement, because forwarding its trust class would need
   the target to authenticate the sender's claim, which no spec covers
   (decision D2; D2 to D4 approved 2026-11-29 by operator (relayed by
   fm-mgr)). A hand-off
   that cannot deliver the selection refuses the task before its agent
   starts, naming it, as
   [REST API → A task's Extensions are delivered or the task is refused](REST-Service/API.md)
   and [`--with` Selection](#--with-selection) item 2 require. Once
   delivered, the selection reaches one of the two points, where M8's setup
   applies.
   Decision C's refusal where nothing brokers
   (`ConnectorCredentialDelivery::Cleartext`) is lifted at each point, for a
   session not under a third-party grant, once it runs the service; a session
   under a third-party grant is delivered no session credential, so the
   refusal has nothing to refuse for it; a REST role set, which nothing
   launches, keeps it. A
   connector credential is still never materialized in cleartext (decision
   G).

The platform proposal's nine questions are answered (operator, 2026-11-27
(relayed by fm-mgr)): a standing broker identity as vault recipient (item 3);
the launcher's list as the binding set everywhere (item 3); re-seal by the
broker as sole holder (item 4); a second sandbox port (item 5); approved calls
routed through the service, not refused (item 6); consent that lists and marks
(item 7); all launch paths (item 8); query strings settled by the destination
lock (item 2); and a shared service, per tenant where the tenant has its own
AgentHarborOS instance (item 1). The platform text records each with the rule
it governs. The operator then ruled on the four points that revision had
left open (operator, 2026-11-28 (relayed by fm-mgr)): the reverse direction
of consent is not adopted (item 7); sole holding withdraws the members'
decrypt access (item 4); the widened profile is
`third_party_native_minimal_v2`, and `_v1` keeps one port (item 5); and
delivering the dropped Extension selection is M8's work (item 8). It then
ruled on the one point the next revision left open (operator, 2026-11-28
(relayed by fm-mgr)): under a third-party grant the session's own
`[[credentials]]` are bound nowhere, so connector access goes only through
approved calls, which alone use `_v2`'s second port (items 1, 3, 5, 6 and 8),
and the forward check protects against the agent and prompt injection and is
advisory against a determined first-party user (item 7). No question is
open. One consequence the drafter derived from these rulings, where the frozen
binding list is kept under a third-party grant (item 3), was not itself a
ruling; the operator confirmed it by approving the proposal as a whole
(approved 2026-11-29 by operator (relayed by fm-mgr)). While slice A was
built the operator gave eleven further decisions, each approved 2026-11-29 by
operator (relayed by fm-mgr) and listed in M8 with its trade-off: D1 (only
the launch predicate widens; item 6), X2 (custody waits on the admin-signed
membership chain, Platform-Login-and-Credential-Sync M19; items 3 and 4), X3
(the lift waits on the consent listing, TPWI M31; items 7 and 8), D2 (no
remote REST hand-off under a third-party grant), D3 (hosted placement sends
the selection unresolved) and D4 (a 1 MiB bundle cap; all three item 8), D6
(the launcher registers the session record before the agent starts; items 3
and 8), D7 (a missing record refuses an approved call only on a REST server
under a third-party grant; item 6), D8 (the handover socket; item 3), D9 (one
system-started service per host per tenant deployment; item 1) and D10
(fetches signed with the standing identity key, decrypted only on the
service's host, the key's rotation part of custody; item 3). The platform
text records them as decisions 15 to 25.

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

#### Where the patterns run: the session's LLM proxy

Operator decision E (2026-11-15) put the patterns in the session's LLM proxy,
the `llm-api-proxy raw-tls-mitm-launch` wrapper that transparent request
capture puts around the agent, rather than in the Connector Tool Gateway. A
tool result reaches the provider only inside the agent's next LLM request, so
the proxy sees every connector value the provider could see, whichever
connector or tool produced it.

- **The surface.** At launch, `ah <agent>` resolves the union of the
  effective connectors' `shield_patterns` (first-seen order, no duplicates)
  in the registry, before anything is translated, written or injected; an
  unknown name refuses the launch, naming the connector. The capture wrapper's
  command line carries one `--shield-department-pattern <name>` per pattern
  (repeatable; distinct from the boolean `--shield-patterns` backstop toggle),
  and the proxy resolves the names again before any side effect, so an unknown
  name refuses it too. The patterns are not a `[secret-shielding]` key: they
  come only from the connectors the session runs.
- **One map, one rehydrator.** The proxy runs the patterns over the parsed
  request body after the known-value transform and the backstop, through the
  registry's JSON walk (every string leaf, and the structured contact and
  signer fields), minting each detected value into the same `PlaceholderMap`
  the secret engine uses. A department token and a secret token are therefore
  the same `[AH_TKN_<12 hex>]` shape from the same map, and the one response
  rehydrator restores both in a trusted-local session; in a
  `third_party_no_store` session no rehydrator exists, so neither is restored.
  A value already replaced by a token is never tokenized again.
- **Strict.** With any department pattern the session's shielding is active
  and `strict`, whatever `[secret-shielding] mode` says: a body that is not
  JSON, cannot be decompressed, exceeds 8 MiB or nests deeper than 128 levels
  is blocked (`SecretLeakBlocked`), never forwarded unscanned. Each pattern's
  hits are reported as one `SecretShielded` event whose name is the static
  `pattern:<name>`.
- **No shielding proxy, no launch.** A launch whose connectors declare
  `shield_patterns` is refused when its LLM traffic would not pass through
  that proxy: transparent capture is off (`--no-monitoring`, a provider
  endpoint override, `--llm-api-proxy-url`), the agent runs behind the remote
  LLM proxy's device relay, or no capture wrapper can be built on the host. A
  pattern that silently does not run is worse than none. A launch whose
  connectors declare none is unaffected. The launcher checks this from the
  patterns of its own set before anything is materialized, and again at the
  wrapper step for every pattern it exports; an agent `exec`'d without a
  wrapper (the launch path taken when capture is off) is refused while any
  pattern is exported (`ah_agents::request_capture::refuse_unwrapped_exec_with_department_shield_patterns`),
  which is the check that covers the patterns of handed-over connectors.
- **Every launch path hands the patterns to the session's proxy.** The
  patterns run in the LLM proxy of the session, wherever the session runs,
  and the side that starts the agent derives them from the session's own
  Extension selection: the set it resolved itself, or the selection a
  hand-off delivered to it. They are never sent apart from the selection,
  and every side resolves them with the one shared function
  (`ah_extensions::gateway_launch::connector_shield_patterns`), so an unknown
  name refuses the launch wherever it is found. A hand-off that cannot
  deliver the selection refuses the task before its agent starts
  ([REST API → A task's Extensions are delivered or the task is refused](REST-Service/API.md);
  [`--with` Selection](#--with-selection) item 2; M8), so a connector that
  declares patterns never runs unshielded. The paths:
  - _The local `ah <agent>` launch_ (`ah <agent>`, `ah agent start`, `ah acp
client`) resolves its own set, as described above.
  - _A task the REST server launches itself_ (✓ M7f slice S1, 2026-11-30).
    The server resolves and materializes the task's Extensions itself and
    runs no LLM proxy; its launcher does. Before the session's workspace is
    provisioned the executor resolves the task's set and every role's set,
    exactly as it materializes them, and refuses an unknown pattern name;
    materialization resolves them again before anything is written, which
    covers a relaunch. The executor then hands the launcher it spawns every
    connector of the task's set that declares `shield_patterns` (with those
    that declare credentials), as their Extension directories in
    `AH_BROKERED_CONNECTOR_EXTENSIONS`. The launcher loads them, resolves
    their patterns and adds them to those of its own set, and the
    `--shield-department-pattern` flags of its capture wrapper carry the
    union; the previous rule refuses the launch on a route that bypasses the
    proxy, before the agent starts. A task another server hands to this one
    over REST is a task of this server's own and is shielded the same way,
    from the selection the hand-off delivers (below).
  - _A task an image starting point hands to a remote REST access point_ (✓
    M7f slice S2, 2026-12-04). An image launch, which runs inside
    provisioning, may return a remote REST access point: the Agent Harbor
    server in the launched environment (the devcontainer and local VM image
    launchers do). `dispatch_remote_rest_task` sends the task's stored
    Extension selection, unresolved, as the target task's `extensions` (SaaS
    M8 slice B1), and the target server launches it as a task of its own,
    shielded as above. The originating executor resolves the task set's
    patterns before provisioning (an unknown name refuses the task) and
    does not refuse them on this route.
  - _A Direct API `ah agent start`_ (`--server`, `--api-base-url`) sends its
    selection to the server as the task's `extensions`
    (`direct_remote_extensions_request`, SaaS M8 slice B1); that server
    shields a task it launches itself as above. This does not cover a task
    the server places on an executor (`--executor`): that is not shielded.
    The hosted placement uses the selection only for the assembled prompt
    (SaaS M8 decision D3 is not built), so none of its connectors runs
    there, and the executor daemon that starts its agent runs no department
    patterns (the remote executor gap below, M7f slice S3).
  - _A role's set_ is materialized for the role's sessions, and nothing hands
    its connectors, or their patterns, to those sessions' proxies, as nothing
    hands them its credentials. A role set holding a connector that declares
    patterns is refused before provisioning and at materialization.

  Still refused (a dated gap, 2026-11-30, narrowed 2026-12-04 by slice S2):
  the paths whose hand-off does not deliver the selection yet. Each lifts its
  refusal once M8 delivers the selection on it and the receiving side shields
  as above (M7f slice S3):
  - _A task an image starting point may run in a delegated cloud VM._ An
    image launch may run the session as a child session in a cloud VM (the
    cloud VM image launcher does: the guest's executor daemon starts the
    agent, and is delivered no selection). Which way a launch goes is known
    only after it, so the executor asks, before the workspace is provisioned,
    the image launcher the starting point is routed to whether its launch may
    run the session in a delegated VM
    (`ProviderNativeImageLauncher::may_run_in_delegated_vm`; a launcher that
    does not say may) and refuses such a task; so is one whose starting point
    does not resolve, or that this server has no image launcher for, since
    its route cannot be told. Provisioning asks again right before it calls
    the launcher and refuses a launch that may delegate when the check before
    provisioning assumed it would not (the starting point resolved
    differently in between).
  - _A remote executor_ (`--sandbox-type devcontainer` or `vm`, local or cloud
    orchestrator). The executor daemon's `execute_agent`, which also starts
    the agent of a hosted or bring-your-own placement, starts it behind a
    capture proxy with no department shielding, and receives the Extension
    set as a pre-translated bundle that carries no manifest, or, from a
    hosted placement (a Direct API `ah agent start --executor`), not at all
    until M8, so none of that selection's connectors runs there. A `devcontainer` or `vm` launch is refused right
    after the enablement gate, before argument validation and before the
    executor is booted, and the bundle builder refuses such a set too.

  Every refusal names the declaring connectors, the union of their patterns
  and what keeps the patterns from the session's proxy, in one shared wording
  (`ah_extensions::gateway_launch::refuse_shield_patterns_without_a_shielding_proxy`).

- **Tokens in tool arguments.** In a trusted-local session the agent's tool
  calls carry the restored values. In a `third_party_no_store` session the
  agent only ever holds tokens, and nothing can restore one at the
  connector, so the Connector Tool Gateway refuses a read-only or write-gated
  call whose arguments carry an `[AH_TKN_<12 hex>]` token with a tool error;
  neither the connector nor the proposal store sees it
  ([The interceptor](#the-interceptor)). The gateway takes the session's class
  from `--session-trust-class`, which the launch passes as
  `third-party-no-store` under a third-party grant, over the grant marker in
  its own environment as a floor.

## Read-Only Default vs. Write-Gated Tool Policies

Every tool exposed by a Department SaaS Connector is governed by a three-tier
classification in `[connector_policy]`:

1. **`read_only_tools` (Immediate Execution):**
   Tools that only query or export state (`*.list`, `*.get`, `*.search`,
   `*.export`, `*.report`) run without a person under the `standard` preset.
   _(Amended 2026-11-28 by the capability model, approved by operator
   (relayed by fm-mgr).)_ Their structured
   outputs are written to the workspace's versioned artifact inbox (e.g.,
   `departments/finance/inbox/`, `departments/marketing/inbox/`,
   `departments/legal/msas/`) so `@coordinator` and `@spec-index` can index them.
   A tool that only reads is still listed in `write_gated_tools` when the
   connector may give the session no credential for it: `quickbooks-accounting`
   lists all six of its reads there, because no QuickBooks credential can be
   read-only (operator option 4, approved 2026-11-21 by operator, relayed by
   fm-mgr; this sentence approved 2026-11-23 by operator (relayed by fm-mgr);
   § Finance connector handlers,
   "QuickBooks: every call is an approved call"), and `cms-social-publisher`
   lists its WordPress.com read `wordpress.posts.list` there, because no
   WordPress.com credential can be read-only either (M5, operator option 2,
   approved 2026-11-23 by operator (relayed by fm-mgr); this clause pending,
   M5 Spec Changes; § Marketing and CRM connector handlers, "WordPress.com:
   every call is an approved call").
2. **`write_gated_tools` (Intercepted → Approval Proposal):**
   Tools that mutate external state or send outward communications are
   **structurally blocked from direct execution** through the connector's MCP
   server (see [The interceptor](#the-interceptor) for what that does not yet
   cover). When an agent invokes a tool listed in `write_gated_tools`:
   - The Connector Tool Gateway (`crates/ah-cli/src/extensions/gateway.rs` and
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
   - It evaluates the escalation chain of the call's capability,
     `OrgContext::escalation_chain(capability)` (the chain keyed by the
     capability, then by a capability set that contains it, then by its
     bundle category, `spend.approve`, `publication.approve` or
     `legal.approve`, then `default`), and `OrgContext::spend_envelope`
     (when `amount_field` is present). _(Amended 2026-11-28 by the
     capability model, approved by operator (relayed by fm-mgr).)_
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
- in a `third_party_no_store` session (`--session-trust-class`, over the
  grant marker as a floor), a read-only or write-gated call whose `arguments`
  carry an `[AH_TKN_<12 hex>]` token is refused with an MCP tool error before
  either happens: nothing could restore the token, so the connector would act
  on the placeholder (M7f;
  [Where the patterns run](#where-the-patterns-run-the-sessions-llm-proxy)). In
  a trusted-local session such a call is forwarded or held as above.

The proxy forwards its own canonical re-serialization of each message it parsed,
never the original bytes, so a message that two JSON parsers would read
differently (a duplicate `"method"` key) cannot pass as something else; a line
that is not JSON is refused, a batch containing a `tools/call` is refused, and a
`tools/call` without an id is dropped. A connector that declares an `http` or
`sse` MCP server cannot be proxied, so launching it is **refused** rather than
left direct. _(Amended by [Drop-In Gated Executors](#drop-in-gated-executors),
approved 2026-12-01 by ZK (drop-in package): a wrapped upstream server with a tool map
may declare one.)_ When a launch cannot name an `ah` executable to run the
gateway (a server binary shipped without `ah`), it is refused too
(`AH_CONNECTOR_GATEWAY_EXE` names one explicitly).

The gateway starts the connector's server itself, and decides which program
that is. The launch passes the declared command unchanged after `--`; the
gateway resolves a **built-in** connector's bare `ah-mcp-connector` only beside
its own `ah` executable and never on `PATH`, and starts an installed
Extension's command as declared ([The connector
server](#the-connector-server-ah-mcp-connector), "Where it is found"; operator
decision S, approved 2026-11-15; this text approved 2026-11-21 by operator,
relayed by fm-mgr). Whether the
connector is built-in is the gateway's own lookup of `--extension`: the
Extension store with the built-ins beneath it, where an installed Extension
shadows a built-in of the same name. A built-in connector whose server is not
beside `ah` is refused with an error before the gateway reaches the daemon or
starts anything.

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
session id as `--session`; the gateway passes no workspace, so every proposal
it holds is bound to that session ("Which workspace" below). A launch that
would start any connector without a session id obtains one from the daemon,
and is refused only when it cannot, and a gateway started without a non-blank
`--session` refuses to start: it exits with an error naming the connector
before it starts the connector's server. _(Amended 2026-11-28 by the
capability model, approved by operator (relayed by fm-mgr); § Every
connector call has a session.)_

**What the gateway binds, and what closes the other route.** The gateway is
the only **MCP** route from the agent to a connector: the agent's MCP client
reaches the connector's tools through the proxy and nothing else. The other
route, a process in the sandbox calling the SaaS API itself, is closed by the
credential: every connector credential is brokered (decision G, built by M7d;
["Delivered by M2, and what is not"](#delivered-by-m2-and-what-is-not), items 1
and 2), so the sandbox holds only `ah_broker_ref:<svc>:<cred>` in each declared
target, and only the session's egress broker, outside the sandbox, substitutes
the secret, towards the connector's allowed hosts. A process that ignores the
proxy and calls the SaaS host directly sends the placeholder, which the API
rejects; the sandbox's network allowlist is not widened with the connector's
hosts (decision X).

**Write-gated connectors with credentials are refused where they would be
cleartext.** So that the write gate is never decorative, a launch that would put
the credential of a connector whose `[connector_policy]` has `write_gated_tools`
into the sandbox in cleartext is refused, before anything is translated,
written or injected, naming the connector and the credential. With M7d no
brokered launch does that: the local launch and the REST server's task launch
broker every connector credential, so decision C no longer refuses them. It
still refuses where nothing would broker the credential: a launch with no
broker (a platform the broker does not run on) and a REST task's role set
(materialized for the role's sessions, which no broker serves). The refusal
function takes the launch path's delivery
(`gateway_launch::ConnectorCredentialDelivery::{Brokered, Cleartext}`).
_(Amended in M3; approved 2026-11-08 by operator, relayed by fm-mgr: decision
C. Lifted for brokered launches by M7d per decision G, approved 2026-11-15;
this wording approved 2026-11-21 by operator, relayed by fm-mgr.)_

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
anything. A launch with no session id has no session whose policy could
decide a connector call, so both launch paths obtain one from the daemon
before they start any connector, and refuse to start it when they cannot;
the gateway itself, run by hand without `--session`, refuses to start.
_(Amended 2026-11-28 by the capability model, approved by operator (relayed
by fm-mgr).)_ The session is still the caller's claim: any process that reaches the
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

**Held read-tier calls.** `POST /api/v1/proposals` also accepts a read-tier
tool whose effect is `approval`, and answers every call it holds as
[What each effect does to a connector call](#what-each-effect-does-to-a-connector-call)
says. _(Amended 2026-11-28 by the capability model, approved by operator
(relayed by fm-mgr).)_

**Routing.** `OrgContext::escalation_levels(category)` gives the chain as an
ordered list of levels, each a role and the people holding it. With an amount, a
person _covers_ it when their spend envelope for the proposal's capability
does (`MonthlyUsd::covers`, the
per-request ceiling: [Organizational Context](Organizational-Context.md#escalation-and-spend-envelope-consumption)
defers cumulative tracking, and no second spend engine is built here), and a role
nobody holds yet covers it when its own `[spend]` envelope for that capability
does. _(Amended 2026-11-28 by the capability model, approved by operator
(relayed by fm-mgr).)_ The proposal is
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
own envelope for the proposal's capability to cover it _(amended 2026-11-28
by the capability model, approved by operator (relayed by fm-mgr))_;
rejecting needs no envelope (declining a spend is not a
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
_(Approved 2026-11-28 by operator (relayed by fm-mgr): authority over a
proposal derives from holding its selected capability, directly, through a grant bundle or through its
category, and a `draft` capability can be settled by the session's own
capability grant; see
[Capabilities and Grant Bundles for Connector Tool Calls](#capabilities-and-grant-bundles-for-connector-tool-calls).)_

**Which person a signed-in principal is.** A signed-in principal is mapped to
an org person by the identity chain of
[Organizational-Context.md § Identity-resolution chain](Organizational-Context.md#identity-resolution-chain),
the same chain, through the same function, the server uses to resolve a
session-sharing grantee's authority: first the person whose `ah_user_ids` lists
the principal's subject; failing that, the person whose `[[people]].chat`
entry equals one of the principal's **active** chat bindings recorded **in the
caller's tenant**. The account match wins when both match, even when the chat
binding names a person who could decide; a revoked binding, or one recorded for
another tenant, matches nobody; a failure to read the chat bindings is logged
and treated as no binding, so a principal the account match misses then
decides nothing (`403`, fail closed); and the chain's Telegram-handle caveat
applies (a chat entry is matched by exact string, so author it as the
canonical platform id). This path is **not reachable today**: a multi-tenant server
answers `404` to every proposal route ("Scope" below), and a single-user
server's decisions carry no signed-in principal (the approver credential and
the WebUI's credentials prove the local owner, below). It is specified and
built so that the proposal path and the grantee resolver cannot disagree about
who a principal is once a proposal-serving server authenticates principals.
_(Amended in M7b, decision J (a), approved 2026-11-27 by operator, relayed by
fm-mgr; this text approved 2026-11-28 by operator, relayed by fm-mgr.)_

**The WebUI decides as the local owner.** On a single-user server the
person's GUI token is a second proof of the local owner, beside the approver
credential: a decision from a caller with no signed-in principal on the
default tenant is also accepted when it carries a valid GUI token
(`Authorization: AhUiToken <token>`, the Electron GUI's credential). A bearer
header is never sent ambiently by a browser, so a cross-site page cannot ride
it, and it needs no CSRF proof on top.

The decider is the local owner, unrestricted as with the approver credential,
and the decision records which proof was presented (`credential`:
`approver_token`, `gui_token` or `webui_session`; absent for a signed-in
principal). An invalid
or expired token is not a credential and changes nothing: without the approver
credential the decision is `403`, as before. A multi-tenant server still
answers `404` for every proposal route, whatever credential is presented. The
GUI token is the person's and not an agent's: it is minted only over the
daemon's control socket for a peer that attests unsandboxed, it is written to
no file, and the server keeps only its digest, in memory
([Sensitive-Data-Sources.md](Sensitive-Data-Sources.md#daemon-authentication-as-implemented-sds5)).
`e2e_webui_decision_credentials_are_not_reachable_from_a_sandbox` keeps
proving that an agent in a real sandbox cannot mint one.

**The WebUI's session cookie decides from the WebUI's own page.** On a
single-user server the signed-in WebUI's `ah_ui_session` cookie is a third
proof of the local owner, for a decision whose only UI credential is the
cookie: a live web session, under the SDS5 CSRF rule for a state-changing
cookie request, `Sec-Fetch-Site: same-origin` (required, not tolerated when
absent) and `X-AH-Requested-With: webui`, a custom header that forces a CORS
preflight the daemon grants to no other origin. A cross-site page can make
the browser attach the cookie but cannot send that header, and a fetch from
another loopback port is `same-site`, not `same-origin`. The decision records
`credential: webui_session`. The cookie without both headers, or an expired
or forged one, is no credential: without the approver credential the
decision is `403`, the reason naming the cookie and the rule, and nothing
changes. The REST client adds the header to both decision `POST`s, so the
WebUI decides in a plain browser as the Electron app does with its token.

The cookie is the person's and not an agent's for the reason the GUI token
is, plus one: the login code it is exchanged for is minted only for an
unsandboxed peer, and the copy the person's browser keeps in its cookie
store is out of a sandbox's reach, because the Linux sandbox hides the
browsers' profile directories, Firefox's `cookies.sqlite` and Chromium's and
Chrome's `Default/Cookies` among them, as it hides `~/.ssh`
([Local-Sandboxing-on-Linux.md § 5.2](Sandboxing/Local-Sandboxing-on-Linux.md)).
`e2e_webui_decision_credentials_are_not_reachable_from_a_sandbox` plants a
live cookie in those stores of a fixture home and proves that a process in a
real `ah sandbox` cannot read it, while it can outside. The masking is Linux
only, as decided; the macOS and Windows sandboxes do not hide browser
profiles yet, which matters only where a single-user server runs there with a
signed-in plain-browser WebUI.
_(Operator decision Q, approved 2026-11-15 by operator, relayed by fm-mgr:
option (a); its cookie half rests on the cookie-store masking, approved
2026-11-19 by operator, relayed by fm-mgr. This wording is agent-proposed,
approval pending.)_

**Escalation, not approval.** An approval over the caller's envelope is refused
(`403`), recorded on the proposal (`escalations[]` and an `## Escalation`
section) and a `DraftApproval` notice goes to the next chain level whose envelope
covers the amount. Repeated attempts by one person record once.

**Execution.** Approval is one compare-and-swap transition in the proposal store
that both records the decision and **claims the effect**, so of two concurrent
approvals exactly one wins and the other finds the proposal decided. The held
call is then performed by the server's shared operation executor
(`crates/ah-rest-server/src/operation_effects.rs`, `Graph-Workflows.md` GW2)
against one of two targets, chosen per tool: the integration action registered
under the tool's name when there is one, and otherwise the connector's own
stdio MCP server, started by the server for the call ("The stdio executor"
below).

**The approved target.** ☐ Proposed (2026-11-30; not built:
[record](../issues/2026-11-30-an-approved-connector-proposal-runs-against-whatever-target-is-configured-at-send-time-not-the-one-its-approver-saw.org)). A proposal records its **target** when it is held: the
integration action registered under the tool's name (its name and a digest of
its URL and headers), or the connector Extension's id and manifest digest, and
the name and vault version of each executor credential the call would use.
`ah proposals show` prints the target, and an approval approves that target.
Before every send the server compares the target with what its store and vault
hold; a difference refuses the send before anything is claimed (`409`, receipt
`dispatch_failed`, reason naming what changed), and the proposal can only be
rejected.

**A registered integration action.** The
operator registers an integration action under the **tool's name**
(`[operations.integration-actions."stripe.refunds.create"]`; the action's URL is
the connector's streamable-HTTP MCP endpoint), and the request is the MCP
`tools/call` JSON-RPC with the proposal id as the idempotency key (the same on
every attempt) in the action's idempotency header. A payload cannot choose its
target or credential; redirects are never followed. An approval whose tool has
neither a registered action nor a stdio server the server can start is refused
(`422`) before anything is claimed. A 2xx answer
whose body reports a tool failure (a JSON-RPC `error`, or `isError: true`) is a
failed effect, not a performed one. Outcomes:

| Outcome             | Receipt `outcome`  | State                                      |
| ------------------- | ------------------ | ------------------------------------------ |
| 2xx, tool ok        | `effect_performed` | `executed`: the effect happened once       |
| answered otherwise  | `execution_failed` | `failed`, not retryable, never re-sent     |
| never connected     | `dispatch_failed`  | `failed`, retryable: approving again sends |
| no answer           | -                  | recovered below, else `ambiguous`          |
| `502`, `503`, `504` | -                  | recovered below, else `ambiguous`          |

A lost answer is recovered by the shared effect path's rules
([Graph-Workflows.md](Graph-Workflows.md#shared-operation-api), `integration`):
re-sent under the same key to an `idempotent` receiver (at most three sends), or
looked up through a `reconcile-url` whose `404` is final; otherwise the effect is
`ambiguous` and **is not re-sent**, because that could do it twice. Approving an
approved proposal again resumes only an unfinished effect (a send that never left,
an ambiguous or a lapsed claim, which goes through the same recovery rules first);
an **executed** proposal refuses the replay (`409`) and nothing is sent.

**The stdio executor** (M7e; operator decision I, approved 2026-11-15 by
operator, relayed by fm-mgr, and the write-scopes decision of 2026-11-19; this
wording approved 2026-11-21 by operator, relayed by fm-mgr, except the
sentence on
`AH_CONNECTOR_APPROVED_CALL`, marked below). With no action registered for
the tool, the call runs against the connector's declared stdio MCP server, as
a third dispatch of the shared operation executor beside `send` and `lookup`
(`operation_effects::call_stdio_connector`), under the same claim, outcome
rules and effect log:

- **What runs.** The command is the one the server's **own Extension store**
  declares for the proposal's connector: the store `POST /api/v1/proposals`
  took the tool policy from, its `[[mcp_servers]]` entry, with `${options.…}`
  resolved to the declared defaults and a built-in connector's
  `ah-mcp-connector` found only beside `ah` (decision S). It is never taken
  from the request, the proposal record or the session's workspace, so an
  agent cannot choose what an approval runs. A connector that declares no
  stdio server, or more than one, is refused (`422`) before anything is
  claimed: `http` and `sse` connector servers stay refused (decision I chose
  the stdio executor, not agent-side `http`/`sse` proxying).
- **Where it runs.** Every attempt starts the command in a **new sandbox**,
  started for that attempt alone by the server's own `ah` (the internal
  `ah extensions connector-call`). The sandbox has the requesting session's
  sandbox profile as the server recorded it (its posture, and whether it
  allows containers and KVM; the local default profile when the session
  recorded none or is gone), a private home and temporary directory, and a
  network that reaches the call's broker and nothing else (decision X: no
  SaaS host is allowlisted). The attempt's plan, home, temporary directory
  and stderr live in a run directory inside the connector proposal
  directory (`calls/<id>`), which every sandbox hides, so no session can read
  the plan, rewrite it before the command reads it, or plant files in the
  connector's home; the call's own sandbox carries only its run directory
  across that cover. The run directory is removed when the attempt ends. A server with no Linux sandbox runs nothing and
  records the attempt as `dispatch_failed`.
- **Its credentials.** The same command starts an egress broker for the call
  (the session broker's code, M7c and M7d) that binds, for a call of a
  write-gated tool, the connector's `[[executor_credentials]]` from the
  server's vault, never its session `[[credentials]]`, and for a call of a
  read-tier tool, its session `[[credentials]]`, never its
  `[[executor_credentials]]` _(amended 2026-11-28 by the capability model,
  approved by operator (relayed by fm-mgr))_, and gives the server only
  their placeholders, in their
  declared variables, with the broker's proxy and CA, and the plan's key, the
  proposal id, in `AH_CONNECTOR_APPROVED_CALL`, which a built-in connector
  requires before it executes a write, and QuickBooks before it executes any
  tool (§ Finance connector handlers, "Approved execution" and "QuickBooks:
  every call is an approved call"; M4/M5, approved 2026-11-23 by operator
  (relayed by fm-mgr)).
  The server writes that key into the plan from the proposal it approved; a plan whose
  key is not a proposal id is refused. The vault passphrase
  reaches the command on a descriptor, as a server's task launch receives it
  (`ah_proc_contain::launch_secrets`), never in an environment. A connector
  with no executor credential runs without credentials. The sandbox, the
  broker and its CA are gone when the attempt ends.
- **The exchange.** The server performs `initialize`, then one `tools/call`
  of the held call over the command's standard streams, with the proposal id
  as the JSON-RPC id and as the idempotency key in
  `params._meta["agent-harbor.com/idempotency-key"]`, the same on every
  attempt. It waits up to two minutes for `initialize` and up to two minutes
  for the call's answer, then closes the server's input. A server still
  running five seconds later is asked to stop (`SIGTERM`, which ends the
  call's sandbox and broker with it) and killed five seconds after that, so
  no connector keeps its broker, and with it the executor credential, past
  its attempt.

| Outcome (stdio)                                                         | Receipt `outcome`  | State                                                  |
| ----------------------------------------------------------------------- | ------------------ | ------------------------------------------------------ |
| a tool result                                                           | `effect_performed` | `executed`                                             |
| a JSON-RPC `error`, or `isError: true`                                  | `execution_failed` | `failed`, not retryable, never re-sent                 |
| never answered `initialize` (did not start, exited, timed out)          | `dispatch_failed`  | `failed`, retryable: approving again starts it again   |
| exited, timed out or closed its output after the call was written whole | -                  | re-sent to an `idempotent` tool, otherwise `ambiguous` |

A stdio server has no reconciliation lookup, so a lost answer is re-sent, in a
new sandbox under the same key and at most three sends in all, only when the
tool's `write_gated_tools` rule declares `idempotent = true`; otherwise the
effect is `ambiguous` and is not re-sent, and approving it again sends nothing.
A call that could not be written whole (the server closed its input first)
was never received, so it is `dispatch_failed`. The `status` of a stdio
receipt is absent.

**What the session receives** _(M4, for QuickBooks' approved reads, operator
option 4 approved 2026-11-21 by operator, relayed by fm-mgr; this text
approved 2026-11-23 by operator (relayed by fm-mgr); it serves WordPress.com's
approved reads the same way, M5, operator option 2, approved 2026-11-23 by
operator (relayed by fm-mgr), this note pending)_. The receipt's `response` is the connector server's whole
JSON-RPC answer to the call, so an executed tool's `result` (its
`structuredContent` and text content) is in it, and the session reaches it
through the two surfaces that already carry a receipt, with no new one: the
`## Execution receipt` section appended to the proposal artifact at the
`artifact_path` the `proposal_queued` result named, in the session's own
workspace (the answer truncated to its first 16 KiB of characters), and the
`Proposal` that `GET /api/v1/proposals/{id}` and `ah proposals show <id>
--json` return, whose `execution.receipt.response` is the whole answer. A
held call's result therefore reaches the agent only after a person approved
it, and only when the agent looks: nothing is pushed into the session, and
the gateway's answer to the held call stays `proposal_queued`. The answer is
the connector's tool output; the executor credential is never in it (the
server sends a credential only as a bearer header to its provider, and holds
only the broker's placeholder), nor in the plan, the artifact or the
`Proposal`. The connector's data reaches the session's LLM only through the
session's LLM proxy, which applies the connectors' `shield_patterns` to
whatever the agent read it from
([Where the patterns run](#where-the-patterns-run-the-sessions-llm-proxy)).

**The claim.** Each claim of an effect carries a random claim token and a
**lease**: how long it is held before another approval may take it over. The
lease is at least the executor's worst-case time to finish (the action's
timeout for each of up to three sends, a reconciliation lookup after each and
one before the first, plus a minute; for the stdio executor, the start and
answer waits of each of up to three attempts, plus a minute) and never under
two minutes. Only the
executor holding the current claim token can record the outcome: an executor
that outlived its lease, whose claim a later approval took over, cannot
overwrite what the newer claim records (its approval answers `409`, and its
outcome is logged and kept, superseded, in its own effect-log row). _(Amended in M3; approved 2026-11-08 by operator, relayed by fm-mgr.)_

**Scope.** Proposals are a single-operator feature (a multi-tenant server answers
`404`): the integration action is the operator's own, with the operator's
credentials, and the stdio executor runs the operator's installed connector
with the executor credentials sealed in the operator's vault (M7e; this
sentence approved 2026-11-21 by operator, relayed by fm-mgr). The executor
path is the
shared executor's effect function (`send`, `lookup` and
`call_stdio_connector`), not a task
`integration` operation: a direct launch (`ah claude --with stripe-finance`) has
no task to hold an operation. A proposal's durable record, and its effect's, is
therefore the proposal store (`connector_proposals` and its effect log
`connector_proposal_effects`), not `task_operations` (the GW2 operation log of
task operations). _(Amended in M3: decision A.)_

## Capabilities and Grant Bundles for Connector Tool Calls

> **Status:** ✓ Approved 2026-11-28 by operator (relayed by fm-mgr), as a
> whole, with the four rulings of that day folded in. Most of it is not
> built yet: this note records what slices 1 to 5 built and what remains.
> Revised 2026-11-24 against
> [Interactive-Login-Requests.md APR-AREQ7 to APR-AREQ11](Interactive-Login-Requests.md#apr-areq7-every-capability-has-an-effect-set-by-the-workspace-admin-statusapproved)
> (approved 2026-11-24 by operator, relayed by fm-mgr), which replace the
> 2026-11-16 text written for decisions P and O. The operator's directive of
> 2026-11-23 governs both: "We need to model everything as granular
> privileges/capabilities and the user operator (the workspace admin) can
> configure the system in any possible way, from everything requiring
> approval, to everything running fully unattended. This applies to any SaaS
> connector, not just QuickBooks."
>
> APR-AREQ7 to APR-AREQ11 own the generic layer: effects, contexts, keys,
> precedence, presets, the organization cap, limits, settlement, the cancel
> window, who changes the policy, its audit trail, the policy routes and the
> Settings page. This section restates none of it. It defines what those
> requirements leave to this document:
>
> - the connector entries of the registry, with their classes, bundles and
>   limit fields;
> - the `tier` attribute, its values and the tier of every connector
>   operation;
> - the invariant the presets rely on to nest;
> - the trigger operations;
> - what each effect does to a connector call;
> - where a read run inside the session is recorded;
> - the connector columns and badges.
>
> Slice 1 was built test-first ahead of approval, at the coordinating
> manager's direction (2026-11-24), in `crates/ah-extensions`: the connector
> registry entries and the tier attribute (`connector_capability.rs`), § The
> manifest rule, `select_capability` (called only by tests) and the
> capabilities of the eleven built-in manifests. Not built from § The manifest
> rule: the polling adapter's `tool` rule (no adapter has a `tool` field yet)
> and the default `artifact_dir` of a read entry (nothing consumes it yet). A
> proposal still routes to one request category, now the bundle of its rule's
> capability, which equals the `approval_category` each built-in rule named
> before. Slice 2, built the same way, adds those entries to AQ11's shared
> `CapabilityRegistry` (`connector_registry_entries`, the
> `CapabilityRegistry::steps().with(..)` the server builds at start from the
> connectors its Extension store serves), so the policy routes accept a
> connector key. Slice 3, built the same way, uses that registry in the two
> server paths that still used the built-in one (the org configuration's
> `[org.capability_policy.cap]`, whose unknown or malformed key now fails the
> cap closed, and the captcha cover the daemon's browser host reads), and
> gives the gateway its copy of the effective policy (§ How the gateway learns
> the effects): read at start and before a decision once 30 seconds old or
> once a proposal answer carried a newer revision, failing closed for
> read-tier tools when it cannot be read. A `read_only` call is decided from
> the copy: `unattended` is forwarded and recorded in the call log
> (`connector-calls.jsonl` in the directory the gateway's
> `--session-state-dir` flag names, otherwise
> `<Agent Harbor state>/connector-gateway/<session>/`, and at `ah_audit`;
> both are written as the agent's uid, so a hostile agent can alter them, the
> limit § Credential withholding records),
> `denied` is hidden from `tools/list` and refused, and `approval` is refused
> with a tool error saying that holding reads is not built yet, never
> forwarded. On Linux, under `--home-isolation host`, the default directory
> lies inside a state root the agent's sandbox hides, so what the gateway
> writes there does not reach the host.
> The code still starts a gateway without a session id, and that
> gateway forwards every read-tier call without consulting the policy and logs
> it with no session and no revision. That is a defect, not a mode
> (operator, 2026-11-27 (relayed by fm-mgr);
> `issues/2026-11-27-a-connector-gateway-can-run-without-a-session-and-forwards-its-reads-unchecked.org`),
> and § Every connector call has a session gives the fix, which is not
> built. Slice 4, built the same way, adds
> the `denied` effect of a `write_gated` call. `POST /api/v1/proposals`
> re-reads the rule from the server's Extension store, selects the
> capability with `select_capability`, resolves `(capability, write_gated)`
> in the `session` context as the session's effective policy does, and
> refuses a `denied` call with `403` `capability-denied`, holding nothing.
> The problem's `errors` name the capability (`capability`), the key (`key`)
> and the policy revision (`policy_revision`, the spelling of the `201`
> answer's own field). The server resolves no `json` option from a trusted
> scope yet, so it cannot tell whether an `escalate` condition matches. It
> resolves the rule's capability and every `escalate` capability, and the
> call takes the strictest effect (§ The manifest rule). The gateway refuses a write-gated call
> whose rule's own capability its copy makes `denied`, naming the capability
> and the key, sends nothing, and hides the tool from `tools/list` as it
> hides a denied read. It does not evaluate `escalate`, which the server's
> check covers. A gateway with no copy still sends write-gated calls to the
> server, and the revision of a refusal also makes it read the policy
> again. An `unattended` write is still held for a person. Slice 5, built
> the same way, runs slice 4's check again at the two points where a held
> call can still be sent, with the rule re-read from the server's Extension
> store and the same candidates and strictest effect:
>
> - **Before a person's approval takes effect.** When the effect is now
>   `denied`, the approval does not take effect. The proposal is rejected
>   with the note "denied by policy, revision N" (APR-AREQ10), recorded with
>   no person and the subject `policy:<policy id>@<revision>`, or
>   `policy:default@<revision>` when the workspace has no policy record.
>   That `default` spelling is the implementer's choice and awaits
>   confirmation. The decider gets `403` `capability-denied` naming the
>   capability, the key and the revision. A rejection is not checked, so a
>   person may always reject.
> - **Before the executor sends an approved call.** The check runs after the
>   approval has claimed the call and before the server sends it. The server
>   sends it to the integration action or to the connector's stdio server,
>   which its own `ah extensions connector-call` starts and which cannot
>   reach the policy, so the check is in the server. When the effect is now
>   `denied`, nothing is sent and the decider gets `403`
>   `capability-denied`. A call no earlier attempt may have sent is a step
>   not yet run (APR-AREQ10), so the approved proposal is rejected with the
>   same note and subject as above, its execution `not_started`, and a later
>   loosening does not run it. A call an earlier attempt may have sent is
>   not a step not yet run. That is any earlier claim in the proposal's
>   effect log that never closed, or that closed as anything but a
>   `failed` nothing reached, even when a later claim left the record
>   `failed` and retryable. Its execution is recorded as `ambiguous`, with
>   a reason naming the capability, the key and the revision, and it is
>   never sent again. When
>   the policy cannot be read at this point, nothing is sent either: a call
>   no attempt may have sent is recorded as `failed`, retryable, with a
>   `dispatch_failed` receipt saying why, and the decider gets the error.
>
> A proposal whose connector, or whose tool as a write-gated tool, the
> store no longer holds is refused before anything is claimed. This also
> holds before every retry of an approved proposal, so an approved,
> retryable proposal whose connector or rule was removed is stuck: each
> approval gets `404` or `422`, and a person cannot reject an approved
> proposal. That is the fail-closed consequence of judging no call without
> its rule.
>
> Known gap: when the policy rejects an approved call that was never sent,
> the rejection replaces the person's approval in the record's single
> `decision`, so the authoritative store no longer holds who approved it or
> with which credential (`decision.credential`). The effect log's entries
> name no approver. The approval survives only in the artifact's decision
> section and in the audit events (`approved_by` on
> `connector_approved_call_rejected_by_policy`, and the would-be approver
> and credential on `connector_proposal_rejected_by_policy` for a pending
> proposal). Not built:
> the policy's decision record of APR-AREQ9 (`decision.kind = policy` and
> `decision.policy`, which a rejection by the policy records only through its
> subject and note), holding a read (`POST /api/v1/proposals` still answers `422` for a
> read-tier tool), policy settlement of `write_gated` calls
> and the `proposals.policy-settlement` answers, routing a held call whose
> `escalate` conditions the server cannot evaluate to the bundle of its
> strictest candidate, the condition's on a tie (§ The manifest rule; it
> still routes to the bundle of the rule's own capability), the re-routing
> of re-selection (a
> different selection re-routed to the new capability's chain with reason
> `capability_reselected`, which needs trusted option values), the re-check
> when a settled call's cancel window ends, rejecting a pending proposal
> when a tightening is written rather than when a person next approves it,
> credential withholding, escalation and bundle resolution in
> `ah-org-context`, and the server's collection of the call log.
>
> The operator's answers of 2026-11-27 to the fourteen open questions are
> folded in (operator, 2026-11-27 (relayed by fm-mgr)). They settle choices
> inside this section. Nothing they add is built:
> the family, connector and tool capability sets, with their exclusions and
> admissions (§ Capability sets); the session that every connector launch
> and every gateway needs (§ Every connector call has a session); spend
> envelopes per capability and grants to people (§ Who may decide); the
> ancestor walk of the Google Docs folder condition (§ The manifest rule);
> the batched upload of the call log; and the M4 items of open questions 8
> and 9. The operator's answers of 2026-11-28 to open questions 15 to 18 are
> folded in too (operator, 2026-11-28 (relayed by fm-mgr)), and nothing they
> add is built either: the connector and tool levels of the write
> capabilities, a person's own spend envelope, the session a plain launch
> obtains from the daemon, and the upgrade's fill of `admitted`. The
> operator's four rulings of 2026-11-28 are folded in as well (operator,
> 2026-11-28 (relayed by fm-mgr)). One keeps an excluded member's effect as
> written (§ Capability sets). Nothing the other three add is built: the
> condition's capability on a routing tie (§ The manifest rule), the shared
> counter of an organization cap's period bound (§ Capability sets), and the
> full server session the daemon registers for a launch with none (§ Every
> connector call has a session). No open question remains. The code still differs from
> this text in
> three ways: slices 1 to 5 resolve each call with the capability its
> manifest names (a read's family capability, a write's rule capability or
> the `escalate` capability selected), not with its tool capability; slice
> 1's registry gives `ledger.categorize` the class `spend`; and it gives
> `billing.invoice.create` no amount fields.
>
> The approval applied the edits of § Approved sentences this section
> changed in their homes, among them
> [Approval Proposals](#approval-proposals) and
> [Manifest Validation Rules](#manifest-validation-rules). The tools that
> wait on P and O stay in no tier until M5 and M6 move them (§ What M4, M5
> and M6 implement). The vocabulary this section adds to other specs is
> marked approved there:
>
> - [Organizational Context → Capabilities and grant bundles](Organizational-Context.md#capabilities-and-grant-bundles);
> - the 2026-11-16 paragraph of [APR-AREQ4](Interactive-Login-Requests.md#apr-areq4-the-operator-grants-a-session-capabilities-within-limits-at-two-layers-statusapproved);
> - [Extensions → Capability-bearing parts and grants](Extensions.md#capability-bearing-parts-and-grants);
> - [REST: Proposals](REST-Service/API.md#proposals-write-gated-connector-tool-calls);
> - [CLI: Proposals](CLI/proposals.md).

### Why one category per tool is not enough

A `write_gated_tools` rule names one `approval_category`, and the category is
the only thing that says who decides the call. It cannot tell apart calls that
differ in risk:

- **Drafts and publication (decision P).** A WordPress draft that nobody
  outside the organization sees and a live post on the public site would both
  be `publication.approve`.
- **The same tool on different targets (decision O).** A suggestion on a
  marketing document and a suggestion on a contract in a legal folder are one
  Google Docs tool.
- **A send and its draft.** A DocuSign draft envelope and the envelope sent for
  signature share the catalog column "`legal.approve` / `publication.approve`".

It also says nothing about whether the call needs a person at all, which is
what the directive makes the admin's choice, for reads as much as for writes.

### Concepts, and the substrates they reuse

| Concept                      | What it is for connectors                                                                                                                | Defined in                                                                         |
| ---------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------- |
| **Operation**                | One `tools/call` of one connector tool, or the one server-side step of a trigger adapter (a poll's read, a webhook's dispatch)           | APR-AREQ7 (the term); this section (the connector operations)                      |
| **Capability**               | The registered name of an operation's effect (`ledger.read`, `cms.publish.public`). Each operation has exactly one                       | APR-AREQ7 (the registry); this section (the connector entries)                     |
| **Capability set**           | A top-level or connector capability, whose members are derived from the connectors installed (§ Capability sets)                         | this section                                                                       |
| **Tier**                     | The operation's attribute that says where it runs: `read_only` or `write_gated`                                                          | APR-AREQ7 (the attribute); this section (the values)                               |
| **Effect**                   | `unattended`, `approval` or `denied`, per context (`session`, `trigger`), from the workspace policy, its preset and the organization cap | APR-AREQ7 to APR-AREQ9                                                             |
| **Grant bundle**             | A named set of capabilities a role grants in one line. The three request categories are the built-in bundles; an organization adds more  | [Organizational Context](Organizational-Context.md#capabilities-and-grant-bundles) |
| **Session capability grant** | What one session may do without a person beyond its workspace's effect, with limits, an expiry and a cancel window                       | APR-AREQ4, APR-AREQ9 item 4                                                        |
| **Proposal**                 | A held connector call, settled by a person, a grant or the policy, and run once by the server                                            | [Approval Proposals](#approval-proposals), unchanged as the record of what runs    |

Two other things in the specs are called capabilities, and neither changes. The
**capability envelope of an Extension part**
([Extensions](Extensions.md#capability-bearing-parts-and-grants)) is what an
installed part may reach (a named secret, an egress host). The **`capabilities`
field of an execution profile**
([Execution Profiles](Execution-Profiles.md#capability-vocabulary)) is the
integration-bridge operations a run may use. Neither grants a connector
capability.

**Relation to approval requests.** An approval request (APR-AREQ1 to
APR-AREQ3) parks the session until a person decides a step that the agent or
the person then performs. A proposal does not park the session, and the server
performs the call. They stay two stores, because they record different
executions. They share one registry, one policy, one check of who holds a
capability and one set of session grants. This answers the open issue
`issues/2026-11-13-connector-proposals-and-approval-requests-are-two-approval-substrates-for-the-same-categories.org`
with its option 1 (separate stores, each spec stating its scope) together with
a shared authority model.

### The tier attribute

APR-AREQ7 lets an operation carry a **tier**, and leaves the values to this
document. They are the two tool tiers that can run:

| Tier          | The operations                                                                             | Where the call runs, and with which credential                                                                                                           |
| ------------- | ------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `read_only`   | a `read_only_tools` entry; a webhook dispatch                                              | under `unattended`, in the session's own connector server with the session's `[[credentials]]`; otherwise through the executor (§ What each effect does) |
| `write_gated` | a `write_gated_tools` rule, including the reads of a connector whose reads are write-gated | always held as a proposal and run by the approved-call executor with the connector's `[[executor_credentials]]`, never by the session's server           |

- **A poll** takes the tier of the tool it names. The QuickBooks poll is
  `write_gated`, and a Mercury/Brex poll is `read_only`.
- **A webhook dispatch** is `read_only` (APR-AREQ8), because the dispatch
  sends nothing to the provider.
- **A forbidden or unclassified tool** has no tier and no capability. It is
  refused before any policy is consulted (APR-AREQ9 item 1). No admin setting
  overrides it, because no handler implements it, so an `unattended` effect
  would only turn a clear refusal into an `execution_failed`. Making such a
  tool configurable is a connector change (a write function, an executor
  scope, a registered capability, a reviewed tier entry), not a policy change.

The tier decides the **route**, and the effect decides the **consent**. The
approved rule that write-gated tools are "structurally blocked from direct
execution" ([Read-Only Default](#read-only-default-vs-write-gated-tool-policies),
item 2) stays a hard rule: a write-gated call never runs in the session,
whatever its effect.

**The invariant the presets rely on** (APR-AREQ8). Every `read_only` operation
has a capability of class `read` or `local`, and every trigger operation has a
capability of class `read`. `ah-extensions` refuses a manifest that breaks it
(§ The manifest rule), and a registry test checks it over every built-in
manifest. With it, `standard`'s unattended set (read-tier reads, local tools,
webhook dispatches, polls of read-tier tools) is inside `unattended-reads`'.

### The connector entries of the registry

Agent Harbor's registry (APR-AREQ7) gains the entries below. Each keeps the
naming rule of 2026-11-16: two to four dot-separated segments of lowercase
ASCII letters, digits and `_`, never equal to a request category, with no
segment `approve`. The first segment is the **family**. The default cancel
window is APR-AREQ9's: `0` seconds for `read` and `local`, `600` otherwise.

**Limit fields** (APR-AREQ9 item 5). Each connector entry lists which fields of
`CapabilityLimits` can apply to it:

- **The amount fields** (`maxPerStepMinor`, `periodCap`, `currency`) apply to a
  capability only when every rule that names it has an `amount_field`. That
  field is a JSON number in USD ([Approval Proposals](#approval-proposals)),
  so the server gives the policy the step's amount as `currency = "USD"`, in
  cents. An entry whose limits are in another currency does not cover the step,
  which then goes to a person (APR-AREQ9: not converted). _(A rule may instead
  state its amount in a vendor's minor units and currency; see
  [Amounts in minor units and other currencies](#amounts-in-minor-units-and-other-currencies),
  approved 2026-12-01 by ZK (drop-in package).)_
- **`counterparties`, `sites` and `templates`** apply to no connector
  capability, because no rule identifies a counterparty, a site or a template
  the server could check.
- **A capability of class `read` or `local`** takes no limit fields
  (APR-AREQ9).

A policy entry that names a field its capability cannot take is refused (`400`)
by the generic layer.

**Entries no installed connector runs.** Every top-level capability
(§ Capability sets), each write capability and each family capability, is
registered whichever connectors are installed, because the registry is
closed and Agent Harbor's (APR-AREQ7), so such a policy key means the same
before and after a connector is installed. The connector and tool
capabilities beneath a top-level capability exist only while their connector
is installed (§ Capability sets). An entry's tiers are the tiers the installed
connectors run its operations in (an `escalate` capability runs in its rule's
tier, and a webhook dispatch in `read_only`); an entry that no installed
connector runs in any tier, including one whose tools wait on decisions P and
O, carries the tiers the tables below give it. It has a trigger operation only when an installed connector's
`[[trigger_adapters]]` entry names it.

**Bundles.** A read capability's bundle is the approval category of its
connector's department, so a held read is decided by the people who decide
that family's writes:

- finance families: `spend.approve`, as QuickBooks reads route today;
- marketing families: `publication.approve`, as WordPress.com reads route
  today;
- legal families: `legal.approve`;
- the ops knowledge base: `publication.approve`.

The Google Workspace and Notion bundles are as proposed (operator, 2026-11-27
(relayed by fm-mgr), open question 2): `docs.read` is under `legal.approve`,
and `docs.suggest`, `knowledge.read` and `knowledge.write` are under
`publication.approve`. M6 adds no `docs.read.legal` refinement. An
organization that wants another split grants the capability to the role it
wants. (M6 S0c amendment, agent-proposed, `approval: pending`, after the
operator's answer on `gdocs.suggestions.create`, _Approved 2026-12-01 by
ZK (gdocs.suggestions.create)._) `docs.edit` follows `docs.suggest`: it is
under `publication.approve`, and its refinement `docs.edit.legal` under
`legal.approve`, as `docs.suggest.legal` is.

**Read and local capabilities (new).** These cover every `read_only_tools`
entry of the eleven built-in manifests and the eight reads in
`write_gated_tools` (DocuSign: operator decision (a), _Approved 2026-12-01 by ZK (DocuSign session credential)._ This wording is agent-proposed, `approval: pending`; built in M6 S3b.): 64 operations (62 reads and 2 local calls) under 11 read
and 2 local family capabilities, 15 connector capabilities and 64 tool
capabilities (§ Capability sets). The write table's rows each gain connector
and tool capabilities too, derived as § Capability sets says from the
installed connectors' rules, so their number changes as M4, M5 and M6 move
tools into the write tier. M4 adds a ninth read in
`write_gated_tools` (an eighth before DocuSign's, above), `quickbooks.purchases.list` (open question 8, § What M4,
M5 and M6 implement). Each row is one connector capability. Its name is the
family capability, a dot and the connector segment (the Extension's name
with each `-` replaced by `_`), so the first row is
`payments.read.stripe_finance`. Each tool's tool capability is the connector
capability, a dot and the tool segment (the tool's name with each `.`
replaced by `_`), so `stripe.balance.get` has
`payments.read.stripe_finance.stripe_balance_get`. The two `cms.read` rows
are one connector capability, `cms.read.cms_social_publisher`, and the two
`contracts.read` rows are one, `contracts.read.docusign_pandadoc_legal` (DocuSign: operator decision (a), _Approved 2026-12-01 by ZK (DocuSign session credential)._ This wording is agent-proposed, `approval: pending`; built in M6 S3b.)

| Family capability | Bundle                | Class   | Connector                         | Tier          | Tools                                                                                                                                                                                                                                                                       |
| ----------------- | --------------------- | ------- | --------------------------------- | ------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `payments.read`   | `spend.approve`       | `read`  | `stripe-finance`                  | `read_only`   | `stripe.balance.get`, `stripe.balance_transactions.list`, `stripe.customers.get`, `stripe.invoices.list`, `stripe.invoices.get`, `stripe.subscriptions.list`, `stripe.disputes.list`, `stripe.events.list`, `stripe.payouts.list`, `stripe.radar.early_fraud_warnings.list` |
| `ledger.read`     | `spend.approve`       | `read`  | `quickbooks-accounting`           | `write_gated` | `quickbooks.accounts.list`, `quickbooks.bills.list`, `quickbooks.reports.balance_sheet`, `quickbooks.reports.profit_and_loss`, `quickbooks.reports.general_ledger`, `quickbooks.reports.trial_balance`, and `quickbooks.purchases.list` once M4 adds it                     |
| `ledger.read`     | `spend.approve`       | `read`  | `xero-accounting`                 | `read_only`   | `xero.connections.list`, `xero.bank_transactions.list`, `xero.invoices.list`, `xero.currencies.list`, `xero.tracking_categories.list`, `xero.reports.aged_payables`, `xero.reports.aged_receivables`, `xero.reports.profit_and_loss`, `xero.reports.balance_sheet`          |
| `treasury.read`   | `spend.approve`       | `read`  | `mercury-brex-treasury`           | `read_only`   | `mercury.accounts.list`, `mercury.accounts.get`, `mercury.transactions.list`, `brex.cash_accounts.list`, `brex.cash_transactions.list`, `brex.card_accounts.list`, `brex.card_transactions.list`                                                                            |
| `crm.read`        | `publication.approve` | `read`  | `hubspot-crm`                     | `read_only`   | `hubspot.contacts.list`, `hubspot.companies.list`, `hubspot.deals.list`, `hubspot.pipelines.list`, `hubspot.deals.search`, `hubspot.pipelines.summary`                                                                                                                      |
| `crm.read`        | `publication.approve` | `read`  | `salesforce-crm`                  | `read_only`   | `salesforce.soql.query`, `salesforce.pipeline.hygiene`                                                                                                                                                                                                                      |
| `email.read`      | `publication.approve` | `read`  | `hubspot-crm`                     | `read_only`   | `hubspot.marketing_emails.list`                                                                                                                                                                                                                                             |
| `analytics.read`  | `publication.approve` | `read`  | `google-analytics-search-console` | `read_only`   | `ga4.reports.run`, `ga4.reports.landing_pages`, `gsc.sites.list`, `gsc.search_analytics.query`, `gsc.url_inspection.inspect`, `gsc.ctr_anomalies.detect`                                                                                                                    |
| `cms.read`        | `publication.approve` | `read`  | `cms-social-publisher`            | `read_only`   | `webflow.items.list`                                                                                                                                                                                                                                                        |
| `cms.read`        | `publication.approve` | `read`  | `cms-social-publisher`            | `write_gated` | `wordpress.posts.list` (the posts and the scheduled queue)                                                                                                                                                                                                                  |
| `social.read`     | `publication.approve` | `read`  | `cms-social-publisher`            | `read_only`   | `x.posts.list`, `linkedin.posts.list`                                                                                                                                                                                                                                       |
| `cms.preview`     | `publication.approve` | `local` | `cms-social-publisher`            | `read_only`   | `cms.preview.render`                                                                                                                                                                                                                                                        |
| `docs.read`       | `legal.approve`       | `read`  | `google-workspace-docs`           | `read_only`   | `gdrive.files.list`, `gdocs.documents.markdown`, `gdocs.comments.list`, `gsheets.values.get`                                                                                                                                                                                |
| `knowledge.read`  | `publication.approve` | `read`  | `notion-knowledge`                | `read_only`   | `notion.search`, `notion.pages.get`, `notion.pages.markdown`, `notion.databases.query`                                                                                                                                                                                      |
| `contracts.read`  | `legal.approve`       | `read`  | `docusign-pandadoc-legal`         | `read_only`   | `pandadoc.documents.list`, `pandadoc.documents.details`                                                                                                                                                                                                                     |
| `contracts.read`  | `legal.approve`       | `read`  | `docusign-pandadoc-legal`         | `write_gated` | `docusign.envelopes.list` (DocuSign: operator decision (a), _Approved 2026-12-01 by ZK (DocuSign session credential)._ This wording is agent-proposed, `approval: pending`; built in M6 S3b.)                                                                               |
| `contracts.diff`  | `legal.approve`       | `local` | `docusign-pandadoc-legal`         | `read_only`   | `legal.clauses.diff`                                                                                                                                                                                                                                                        |

`ledger.read` spans both tiers through its two connector capabilities, and
`cms.read.cms_social_publisher` spans both by itself (Webflow's read is
`read_only`, WordPress.com's is `write_gated`), and so does
`contracts.read.docusign_pandadoc_legal` (the PandaDoc reads are
`read_only`, DocuSign's is `write_gated`) (DocuSign: operator decision (a), _Approved 2026-12-01 by ZK (DocuSign session credential)._ This wording is agent-proposed, `approval: pending`; built in M6 S3b.) This is the case APR-AREQ7
names for the tier attribute: under `standard`, the Xero, Webflow and
PandaDoc reads run alone and the QuickBooks, WordPress.com and DocuSign
reads are held.

The family capabilities keep the names of the 2026-11-16 proposal, which the
operator confirmed (operator, 2026-11-27 (relayed by fm-mgr), open question
11): `ledger.read` covers QuickBooks and Xero, and `cms.read` covers
WordPress.com and Webflow, as family capabilities (§ Capability sets). The
family also matches the write families, so `family:ledger` covers
`ledger.read`, `ledger.journal_entry.post` and `ledger.categorize`, each at
every level.

**Write capabilities** (the 2026-11-16 table, with the tier and limit fields).
Every write is `write_gated`, and none may be in `read_only_tools`.
`idempotent` stays a property of the rule, not of the capability. Each row is
a **named capability**, the top level of its write. Its connector and tool
capabilities are derived as for a read (§ Capability sets), so
`wordpress.posts.publish` has
`cms.publish.public.cms_social_publisher.wordpress_posts_publish`.

| Capability                  | Bundle                | Class     | Refines        | Limit fields | Tools                                                                                                                                            |
| --------------------------- | --------------------- | --------- | -------------- | ------------ | ------------------------------------------------------------------------------------------------------------------------------------------------ |
| `payments.refund`           | `spend.approve`       | `spend`   |                | amount       | `stripe.refunds.create`                                                                                                                          |
| `billing.credit_note.issue` | `spend.approve`       | `spend`   |                | amount       | `stripe.credit_notes.create`                                                                                                                     |
| `billing.draft.create`      | `spend.approve`       | `draft`   |                | amount       | `xero.bills.create_draft`, `xero.credit_notes.create_draft`                                                                                      |
| `billing.invoice.create`    | `spend.approve`       | `spend`   |                | amount       | `quickbooks.invoices.create`, with `amount_field = "$.total_usd"` (open question 9)                                                              |
| `ledger.journal_entry.post` | `spend.approve`       | `spend`   |                | amount       | `quickbooks.journal_entries.create`                                                                                                              |
| `ledger.categorize`         | `spend.approve`       | `record`  |                | none         | `quickbooks.bills.categorize` (open question 9)                                                                                                  |
| `disputes.evidence.submit`  | `spend.approve`       | `outward` |                | none         | `stripe.disputes.submit_evidence`                                                                                                                |
| `cms.draft.create`          | `publication.approve` | `draft`   |                | none         | `wordpress.posts.create_draft`, `webflow.items.create_draft` (decision P)                                                                        |
| `cms.publish.public`        | `publication.approve` | `outward` |                | none         | `wordpress.posts.publish`, `webflow.items.publish`                                                                                               |
| `social.post.public`        | `publication.approve` | `outward` |                | none         | `x.posts.create`, `linkedin.posts.create`                                                                                                        |
| `email.draft.create`        | `publication.approve` | `draft`   |                | none         | `hubspot.marketing_emails.create_draft` (decision P)                                                                                             |
| `email.sequence.enroll`     | `publication.approve` | `outward` |                | none         | `hubspot.sequences.enroll`                                                                                                                       |
| `crm.record.update`         | `publication.approve` | `record`  |                | none         | `hubspot.deals.update_stage`, `hubspot.notes.create`, `hubspot.tasks.create`, `salesforce.opportunities.update_stage`, `salesforce.notes.create` |
| `docs.suggest`              | `publication.approve` | `outward` |                | none         | `gdocs.suggestions.create`, `gdocs.comments.reply` (decision O)                                                                                  |
| `docs.suggest.legal`        | `legal.approve`       | `outward` | `docs.suggest` | none         | the same two tools, on a document under a legal folder (decision O)                                                                              |
| `docs.edit`                 | `publication.approve` | `outward` |                | none         | `gdocs.documents.edit` (M6 S0c, agent-proposed, `approval: pending`)                                                                             |
| `docs.edit.legal`           | `legal.approve`       | `outward` | `docs.edit`    | none         | the same tool, on a document under a legal folder (M6 S0c, agent-proposed, `approval: pending`)                                                  |
| `contracts.draft`           | `legal.approve`       | `draft`   |                | none         | `pandadoc.documents.create_from_template`, `docusign.envelopes.create_draft` (decision O)                                                        |
| `contracts.send`            | `legal.approve`       | `binding` |                | none         | `pandadoc.documents.send`, `docusign.envelopes.send` (decision O)                                                                                |
| `knowledge.write`           | `publication.approve` | `record`  |                | none         | `notion.pages.update`, `notion.databases.create_row` (decision O)                                                                                |

"amount" means the amount fields above. APR-AREQ9 makes a `spend` capability
`unattended` only with a per-step cap and a period cap, so every `spend`
capability needs an amount (operator, 2026-11-27 (relayed by fm-mgr), open
question 9, option (a)):

- `quickbooks.invoices.create` takes a `total_usd`, a JSON number in USD,
  which the connector checks against its lines: unless it equals the sum of
  the lines' `amount_usd`, compared in whole cents, the call is refused
  (`-32602`) and nothing is sent. Its rule names
  `amount_field = "$.total_usd"`, so `billing.invoice.create` takes the
  amount fields. M4 makes the change (§ What M4, M5 and M6 implement).
- `ledger.categorize` is of class `record`, because moving a bill to another
  account changes only the organization's books. It is `unattended` from
  `unattended-internal` on.

**`docs.edit` and `docs.edit.legal`** (M6 S0c, agent-proposed,
`approval: pending`; the operator's answer that the agent can both suggest
and edit, with a new `docs.edit` capability for the edit, _Approved
2026-12-01 by ZK (gdocs.suggestions.create)._). `gdocs.documents.edit`
changes a Google Docs document's text directly (§ Legal and knowledge
connector handlers, "What `gdocs.suggestions.create` sends"). It is a
stronger write than a suggestion, so it has its own named capability
rather than a row under `docs.suggest`, and an admin sets it apart from
suggestions. Its rule escalates on `$.folder_ids` in `legal_folder_ids` to
`docs.edit.legal`, as the suggestion rules escalate to
`docs.suggest.legal`. The class is `outward`, as for `docs.suggest`: a
document may be shared outside the organization, and the connector cannot
tell. `record` would make an edit `unattended` from `unattended-internal`
on, looser than a suggestion on the same document. `docs.edit` refines
nothing. Refining `docs.suggest` would not make an edit at least as strict
as a suggestion: refinement compares the same operation under the
capability refined (APR-AREQ7), and `docs.suggest` has no member for
`gdocs.documents.edit`. The family is `docs`, so `family:docs` covers
`docs.read`, `docs.suggest` and `docs.edit`, each at every level. The
tool capabilities are
`docs.edit.google_workspace_docs.gdocs_documents_edit` and
`docs.edit.legal.google_workspace_docs.gdocs_documents_edit`, five
segments, within the naming rule. With these two rows the write table
has 20 named capabilities instead of 18, and the legal and knowledge
connectors have nine write tools instead of eight.

Xero's two draft tools stay `draft` (operator, 2026-11-27 (relayed by
fm-mgr), open question 10): a DRAFT bill or credit note commits nothing until
it is approved in Xero, so `billing.draft.create` is `unattended` from
`unattended-drafts` on. The tests in `ah-extensions` that use stand-in
tool names (`cms.publish_post`, `esign.envelopes.send`) name
`cms.publish.public` and `contracts.send`.

**GitHub through the session's broker (KBR-REQ13, proposed).** _(Agent-proposed
with KBR-M4, `approval: pending`.)_ The GitHub broker of
[Key-Broker.md](Sandboxing/Key-Broker.md#github-requests) is not an Extension, but
its two families take registry entries like a connector's, so that a policy can
name them. Both are under `publication.approve`, and no approval route is
added for them.

| Capability                 | Bundle                | Class     | Limit fields | Operations                                                                                                                                                                                                                                    |
| -------------------------- | --------------------- | --------- | ------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `source.read`              | `publication.approve` | `read`    | none         | the five reads of `gh pr create`, `gh pr edit` and `gh pr checks`: a repository's description, the pull request of a branch, a pull request by number with its project items, a pull request's checks, and the field names of GitHub's schema |
| `source.pull_request.open` | `publication.approve` | `outward` | none         | `pulls.create` and `pulls.edit` (`createPullRequest`, `updatePullRequest`)                                                                                                                                                                    |

- **An unattended allow is not held.** An operation that the session's grant
  allows in mode `allow` runs without a hold, whatever the capability's bundle
  says. The bundle decides only a request the grant holds, or an access request.
- **`source.read` is not a read of the repository's contents.** It covers the
  five operations above and nothing else: no file, no blob, no tree, no other
  repository's data. Each one that names a repository is compared with the
  grant by that repository (`repo:<owner>/<name>`, by node ID where the request
  names one). The schema read names no repository and returns only GitHub's
  public schema.
- **No merge row yet.** Merging (`pulls.merge`, always held) gets its entry with
  KBR-M11.

**Trigger operations.** No connector declares a `[[trigger_adapters]]` entry
yet. Every one waits on GW8 of Graph-Workflows-and-Triggers (decisions L and
N). Each adapter names the family capability of the data it admits. Its
operation's capability is derived from that (§ Capability sets): a webhook
dispatch has the connector capability of its connector in that family
(`payments.read.stripe_finance` for Stripe's webhook), and a poll has the tool
capability of the tool it names
(`ledger.read.quickbooks_accounting.quickbooks_purchases_list` for the
QuickBooks poll).

| Connector                         | Adapter                                                | Kind     | Family           | Tier          | The operation, and what is missing                                                                                                         |
| --------------------------------- | ------------------------------------------------------ | -------- | ---------------- | ------------- | ------------------------------------------------------------------------------------------------------------------------------------------ |
| `stripe-finance`                  | `Stripe-Signature` webhook                             | dispatch | `payments.read`  | `read_only`   | dispatching `default_workflow` for an accepted event                                                                                       |
| `quickbooks-accounting`           | Intuit HMAC webhook                                    | dispatch | `ledger.read`    | `read_only`   | dispatch; its verifier credential has nowhere to be declared (§ Inconsistencies, item 4)                                                   |
| `quickbooks-accounting`           | `0 6 * * *` uncategorized-transaction poll             | poll     | `ledger.read`    | `write_gated` | one call of `quickbooks.purchases.list` through the executor, a read that M4 adds with a cursor and an account filter (open question 8)    |
| `xero-accounting`                 | `x-xero-signature` webhook                             | dispatch | `ledger.read`    | `read_only`   | dispatch                                                                                                                                   |
| `mercury-brex-treasury`           | `0 5 * * *` statement export; large-debit alert        | poll     | `treasury.read`  | `read_only`   | `mercury.transactions.list` or `brex.cash_transactions.list`, one adapter per bank                                                         |
| `hubspot-crm`                     | `X-HubSpot-Signature-v3` webhook                       | dispatch | `crm.read`       | `read_only`   | dispatch                                                                                                                                   |
| `salesforce-crm`                  | CDC on `OpportunityChangeEvent`                        | poll     | `crm.read`       | `read_only`   | no tool reads change events                                                                                                                |
| `google-analytics-search-console` | `0 7 * * *` CTR anomaly poll                           | poll     | `analytics.read` | `read_only`   | `gsc.ctr_anomalies.detect`                                                                                                                 |
| `cms-social-publisher`            | post-publish engagement poll (`+2h`, `+24h`, `+7d`)    | poll     | `social.read`    | `read_only`   | `x.posts.list`, `linkedin.posts.list`; the offsets are from a publication, which a recurrence does not express (§ Inconsistencies, item 6) |
| `google-workspace-docs`           | Drive changes on intake folders                        | either   | `docs.read`      | `read_only`   | no tool reads Drive changes                                                                                                                |
| `notion-knowledge`                | `last_edited_time` cursor poll into `departments/ops/` | poll     | `knowledge.read` | `read_only`   | `notion.databases.query`                                                                                                                   |
| `docusign-pandadoc-legal`         | `X-DocuSign-Signature-1` and PandaDoc HMAC webhooks    | dispatch | `contracts.read` | `read_only`   | dispatch                                                                                                                                   |

A webhook's capability is in its data family's read capability, because what
the dispatch admits into Agent Harbor is that family's data. Verifying the
signature is not an operation: a delivery whose signature fails is never
accepted, whatever the policy.

### Capability sets: families, connectors and tools

Approved 2026-11-28 by operator (relayed by fm-mgr). This answers open
question 1 (operator, 2026-11-27
(relayed by fm-mgr)). The operator gave a directive rather than one of the
options: "I think we can come up with a hybrid mode where both family
capabilities and connector capabilities can co-exist. A family then is an
automatically maintained set of the available connector capabilities that
have listed the same family, but the workspace admin can exclude somehow
certain connectors from the family sets. We can go all the way and treat the
connector capabilities as a set of tool capabilities with the same
admin-driven exclusion perhaps." It replaces the 2026-11-24 proposal of one
read capability per data family (option (a)). It first covered the read and
local capabilities. It covers the write capabilities too, with the same
exclusions and admissions (operator, 2026-11-28 (relayed by fm-mgr), open
question 15, option (b)).

**The three levels.** Every connector capability exists at three levels. The
read table is the one under "Read and local capabilities" in § The connector
entries of the registry, and the write table the one under "Write
capabilities".

| Level                | Spelled                                                                                                                       | Example                                                                                                                       | What it is                                                                                                     |
| -------------------- | ----------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------- |
| top-level capability | a name in the first column of the read table (a **family capability**) or of the write table (a write's **named capability**) | `ledger.read`; `cms.publish.public`                                                                                           | the set of the connector capabilities of every installed connector that names it                               |
| connector capability | `<top-level capability>.<connector segment>`                                                                                  | `ledger.read.xero_accounting`; `cms.publish.public.cms_social_publisher`                                                      | the set of one connector's tool capabilities under it, and the capability of that connector's webhook dispatch |
| tool capability      | `<connector capability>.<tool segment>`                                                                                       | `ledger.read.xero_accounting.xero_reports_profit_and_loss`; `cms.publish.public.cms_social_publisher.wordpress_posts_publish` | the capability of one tool's calls, and of a poll that names the tool                                          |

- The **connector segment** is the Extension's name with each `-` replaced by
  `_`.
- The **tool segment** is the tool's name with each `.` replaced by `_`.

A **capability set** is a top-level or connector capability. The step
capabilities of APR-AREQ4 have no levels.

The naming rule of the registry (2026-11-16, this section's own rule) gives a
top-level capability two to four segments of lowercase ASCII letters, digits
and `_`, no segment `approve`, never a request category. A derived name keeps
every part of the rule but the length: it has at most two segments more than
its top-level capability, so at most six. The tool capabilities of
`docs.suggest.legal` have five, for example
`docs.suggest.legal.google_workspace_docs.gdocs_comments_reply`.
`ah-extensions` refuses a manifest that would break the rule or make two
names equal (§ The manifest rule), so two connectors, or two tools of one
connector, never share a capability. A connector named `legal` with a rule
of `docs.suggest` would derive `docs.suggest.legal`, a registered name, and
is refused. The first segment of every level is the family of APR-AREQ7, so
`family:ledger` matches all three.

A top-level capability is the **set** of its connector capabilities, and a
connector capability is the set of its tool capabilities. A member takes its
set's class, bundle, default cancel window and limit fields: the members of
a read or local capability take no limit fields, and a write's members take
its write-table row's. A set's
tiers are the union of its members' tiers. A connector capability exists for
each pair of a connector and a top-level capability that one of the
connector's `read_only_tools` entries, `write_gated_tools` rules (the rule's
`capability` or any of its `escalate` capabilities) or `http-webhook`
adapters names. A connector capability with a webhook and no tool has no
members, and its one operation is the dispatch.

**Each operation's capability.** An operation still has exactly one
capability, the innermost level that names it:

- a call of a read or local tool has its tool capability;
- a write-gated call has the tool capability, for its tool, of the top-level
  capability its rule selects (below);
- a poll has the tool capability of the tool it names;
- a webhook dispatch has the connector capability of its connector in the
  family its adapter names.

A manifest names the top-level capability (`capability = "ledger.read"`,
`capability = "cms.publish.public"`). The connector and tool capabilities are
derived from it and never written in a manifest. One pure function derives
them,
`ah_extensions::capability::operation_capability(extension, capability, tool)`,
used by the server and the gateway alike. `select_capability` takes the
connector's name as well:
`select_capability(extension, rule, arguments, options)`. It selects the
top-level capability as § The manifest rule says (for a rule of class
`read`, the family capability the rule names), and returns that
capability's tool capability for the rule's tool. A proposal's `capability`
is that tool capability, and its bundle is its top-level capability's. The
server resolves the operation `(capability, tier)` with that capability,
finding its entry as below. The gateway's copy of the effective policy
(APR-AREQ11) is keyed by tool capability and tier.

**How the sets are derived.** The server derives every connector and tool
capability, and the members of every set, from the connectors its Extension
store serves (an installed Extension over a built-in of the same name). It
does so at start, as slice 2 builds the registry's connector entries, and
again whenever the store changes, before it serves a call of a changed
connector. A connector or tool capability exists only while its connector is
installed. An operation whose capability the server's registry does not hold
is refused, not resolved.

**Excluding members.** An entry of the workspace policy keyed by a capability
set may carry `exclude`, a list of its direct members: connector capabilities
for a top-level capability, tool capabilities for a connector capability.

```json
{
  "ledger.read": {
    "session": "unattended",
    "exclude": ["ledger.read.quickbooks_accounting"]
  },
  "ledger.read.xero_accounting": {
    "session": "approval",
    "exclude": ["ledger.read.xero_accounting.xero_connections_list"]
  }
}
```

An entry may carry `exclude` without an effect. The workspace admin writes an
exclusion as every other entry field, within APR-AREQ10 and APR-AREQ11: a
person who holds `org.change` in the workspace's org configuration and
presents the person credential, through `PUT` or `PATCH
/api/v1/capability-policy/workspace`, shown first by its `preview`, from
Settings → Capability policy. What this adds to them is two entry fields,
`exclude` and `admitted` (below), which are allowed only on an entry keyed by
a capability set. The audit trail records them as it records
every entry field: the old and the new value, and every capability whose
effective effect the change moved. A write that names a member the set does
not have is refused with `400`. The organization cap, the presets, session
grants and role grants take no exclusions.

**Admitted members.** An entry keyed by a capability set also holds
`admitted`: the operations' capabilities of the set (its tool capabilities,
and the connector capabilities of its webhook dispatches), less those
excluded, that a person has accepted for the entry. When an entry
is created by a write that does not name `admitted`, the server fills it with
the set's operations' capabilities at that moment, which the review step has
shown. A later write changes it only when it names it, as with every field
(APR-AREQ11). A write that names a capability the set does not have is refused
with `400`. The WebUI shows, on the set's row, the members not admitted, with
an "Admit" action that writes `admitted`.

**Entries written before `admitted` existed** (operator, 2026-11-28 (relayed
by fm-mgr), open question 18, option (a)). Slice 2's policy routes already
accept an entry keyed by a family or a write capability, which are now
capability sets, and such an entry carries no `admitted`. The first time a
server with capability sets starts, it fills each such entry's `admitted`
with its set's operations' capabilities at that moment, less those excluded,
so the entry keeps deciding what it decided before:
`"cms.draft.create" = "unattended"` still lets every draft run without a
person. It does so once per entry, in one new revision of each workspace
policy it changes, which the audit trail records as the upgrade's change with
no person and with the capabilities it admitted. A member that joins a set
after the fill is not admitted, as for any entry. The organization cap takes
no `admitted`, so the fill does not touch it.

**How a set's entry applies.** For an operation whose capability is L, in
context X, APR-AREQ7's rule 1 takes its entry from L and the sets that contain
L, innermost first:

1. the entry keyed by L, if it sets X;
2. otherwise, the entry keyed by L's connector capability (when L is a tool
   capability), then the entry keyed by its top-level capability: the first
   that sets X. The walk stops at an entry that excludes the member L belongs
   through (L itself, or L's connector capability). Neither that entry nor an
   entry of a set above it applies to L;
3. an entry that step 2 finds and whose `admitted` lacks L does not decide
   alone: L takes the stricter of that entry's effect and the effect L would
   have without it (the walk continued above it, then APR-AREQ7's rules 2 to
   5). When the effects tie, the stricter of the two entries decides, with
   its limits and cancel window: an entry is at least as strict as another
   when each of its limits is within the other's (an absent limit is
   unbounded) and its cancel window is at least as long. When both are as
   strict as each other, the entry the walk continued to decides (the entry
   step 2 found, when the walk ended in rules 2 to 5, which carry no
   limits); when neither is, because each is stricter in some limit, the
   step is `approval` and goes to a person;
   _(The tie sentence and the rule below for a webhook dispatch were added
   2026-12-01: the slice 7 review found that "stricter" did not say whose
   limits a tie keeps, and that a connector's own entry decided a dispatch
   nobody admitted. Approved 2026-12-04 by ZK (slice 7 amendments: the
   step-3 tie and the webhook dispatch).)_
   A **webhook dispatch** has its connector capability as L, so the entry
   keyed by L is also the connector's set entry. For the dispatch that entry
   is treated as step 2 finds it: unless its `admitted` lists L, step 3
   applies, so a connector version that adds a webhook does not run it under
   an entry written before the webhook existed;
4. when steps 1 and 2 find nothing, APR-AREQ7's rules 2 to 5 apply to L: the
   shorthands, `*`, the preset and `approval`. When L refines another member
   (below), APR-AREQ7's refinement rule applies as well, since L then has no
   entry: L takes the stricter of what rules 2 to 5 give it and the effect of
   the same operation under the member it refines.

An **excluded member** therefore takes its own entry, and otherwise the
shorthands, `*`, the preset and `approval`, made no looser than the member it
refines, if any: an exclusion never loosens a refinement, which fails closed.
It never takes the effect of the set that excluded it, nor of a set above
that one. The operator ruled this reading, and accepts that an excluded
member can end up looser than the set it was excluded from (operator,
2026-11-28 (relayed by fm-mgr), option (i)). The other reading, falling
to the next enclosing set, would give the member an effect the admin wrote
for a set they had just taken it out of: excluding a connector from a
connector entry would then hand it the family's entry. The shorthands and the
preset depend on no set, and are what the admin chose for everything not
named.

**How this composes with the generic layer.**

- **Precedence.** A set's entry takes the place of APR-AREQ7's rule 1 entry,
  so it wins over every shorthand, `tier:` included, as an entry for the
  capability does. `"ledger.read" = "unattended"` therefore settles the
  QuickBooks reads, which are `write_gated`, as well as the Xero reads.
- **`refines`.** Membership is not refinement. A member's own entry may be
  looser or stricter than its set's, and a member without one takes the set's
  entry as its own (step 2), not the stricter of the two, except a member not
  admitted (step 3). `refines` keeps APR-AREQ7's meaning among top-level
  capabilities, and carries down to their members: a member of a capability
  that refines P refines P's member with the same connector segment (at the
  connector level), or with the same connector and tool segments (at the
  tool level). So
  `docs.suggest.legal.google_workspace_docs.gdocs_comments_reply` refines
  `docs.suggest.google_workspace_docs.gdocs_comments_reply`. APR-AREQ7's
  refinement rule applies to a member when steps 1 and 2 find no entry for
  it, an excluded member included (step 4). So `"docs.suggest" =
"unattended"` still leaves every `docs.suggest.legal` member at `approval`
  under `standard`. No read or local capability refines another, so a read
  rule takes no `escalate`.
- **Limits.** The limits of the entry that decides a member apply to it
  (APR-AREQ9 item 5). APR-AREQ9 has a period cap count the uses recorded on
  its entry, so the period cap of an entry keyed by a set counts the uses of
  every member that entry decides, together, as one period. Splitting a
  capability into members therefore never raises a cap the admin wrote. A
  member with an entry of its own has that entry's limits, and its uses are
  recorded there, in its own period.
- **The organization cap.** A cap entry keyed by a set caps every operation of
  every member, present and future, with no exclusion and no admission. A cap
  only bounds, so a member that joins it can only become stricter. A cap on a
  connector capability caps that connector's tools. The bounds on `limits` of
  a cap entry keyed by a set bound the limits of every workspace entry that
  decides one of its members.
- **The organization cap's period bound is one counter** (operator,
  2026-11-28 (relayed by fm-mgr), option (ii)). The server keeps a counter
  for each organization cap entry that has a period bound (`periodCap`). It
  counts the uses of every operation the cap entry caps, for a set every
  member, whichever workspace entry decides it, per period, as APR-AREQ9
  item 5 counts the uses recorded on a workspace entry. A use is recorded on
  the cap entry as on the workspace entry, and a cancellation gives it back
  to both. A step that would take the counter over the bound is outside the
  cap's limits: it is `approval` and is routed to a person (APR-AREQ9 item
  5). Like a workspace entry's period cap, it counts across all the
  workspace's sessions, per workspace. A cap keyed by a single capability counts
  the same way, since it is the same mechanism. So members with entries of
  their own share one period bound, and splitting a set into entries never
  multiplies it.
- **The presets.** A preset's entries are shorthands and `*` (APR-AREQ8),
  never a set, so a member resolves under its preset as any capability does.
- **Grants.** A session grant (APR-AREQ4) of a set covers the operations'
  capabilities the set had when it was granted, which the grant records, so a
  connector installed during the grant is not covered. A role grant of a set
  (§ Who may decide) covers the members the set has at decision time, as a
  bundle covers the capabilities in it. Holding a capability lets a person
  decide a held call, and a new member's calls need a person who may.

**When the store changes.**

- **A connector is added**, or a new version adds a tool. Its
  connector and tool capabilities join their sets at the next derivation, and
  no entry admits them. An entry of a set that would loosen them does not
  (step 3), and a stricter one applies at once. A person admits them by
  writing the entry's `admitted`. The reason: installing an Extension needs no
  `org.change`, so a connector that joined a family set `unattended` would
  otherwise run unattended under an entry the admin wrote before it existed,
  which loosens something the admin did not choose. Tightening needs no
  consent, so a stricter entry applies at once, as a cap does.
- **A connector is removed.** Its connector and tool capabilities leave the
  registry with its operations. The entries keyed by them, and the exclusions
  and admissions that name them, are kept and match nothing, so they mean the
  same if the connector returns. A set that shrinks loosens no other member.
  A workspace policy write that creates an entry for a connector or tool
  capability the registry does not hold is refused with `400`, and the WebUI
  marks a kept one "connector not installed". In the organization cap, which
  the org configuration's layers write without the server's check, such a key
  is kept and matches nothing. It does not fail the cap closed, as an unknown
  key does (slice 3), because removing one connector must not void the cap of
  every other. `ah capabilities policy show` and the WebUI list it.
- **A connector is replaced** by another Extension of the same name. Its
  capabilities have the same names, so the entries, exclusions and admissions
  that name them carry over. Installing the replacement is governed by the
  trust rules of [Extensions](Extensions.md), not by the policy.

**Why three levels.** The top level stays the level an admin normally sets. A
tool entry governs a tool, not the data it returns: `stripe.events.list`
returns every Stripe object type, so a `denied` on `stripe.invoices.list`
keeps no invoice out. The connector and tool levels let an admin set one
provider or one tool apart without a provider field in limits, which
APR-AREQ9 does not have: QuickBooks' reads apart from Xero's, or a
WordPress.com publication apart from a Webflow one, for example.

### The manifest rule

```toml
[connector_policy]
department = "finance"
read_only_tools = [
  { tool = "xero.reports.profit_and_loss", capability = "ledger.read" },
]
write_gated_tools = [
  { tool = "xero.bills.create_draft", capability = "billing.draft.create", amount_field = "$.total_usd", artifact_dir = "departments/finance/outbox/bills" },
  { tool = "gdocs.suggestions.create", capability = "docs.suggest", artifact_dir = "departments/legal/outbox/suggestions", escalate = [
    { field = "$.folder_ids", in_option = "legal_folder_ids", capability = "docs.suggest.legal" },
  ] },
]
```

```toml
# quickbooks-accounting: no session credential, so its reads are write-gated
write_gated_tools = [
  { tool = "quickbooks.reports.general_ledger", capability = "ledger.read", artifact_dir = "departments/finance/inbox/quickbooks/reads", idempotent = true },
]
```

| Entry                          | Rule                                                                                                                                                                                                                                                                                                                                                                                                                    |
| ------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `read_only_tools` entry        | `{ tool, capability, artifact_dir? }`. `capability` is required and names a family capability of class `read` or `local` (§ Capability sets). A bare string is refused with an error naming the table form. `artifact_dir` is where a held read's proposal goes; absent, `departments/<department>/inbox/<extension name>/reads`.                                                                                       |
| `write_gated_tools` rule       | `{ tool, capability, amount_field?, artifact_dir, idempotent?, escalate? }`. `capability` replaces `approval_category` and names a top-level capability (§ Capability sets). A rule naming `approval_category` is refused with an error naming the capability to use. A capability of class `read` is a family capability and needs `idempotent = true`, no `amount_field` and no `escalate`. A `local` one is refused. |
| `amount_field`                 | Unchanged: a restricted field path to a JSON number in USD. It is allowed only on a rule whose capability lists the amount fields, and every rule of such a capability must have one.                                                                                                                                                                                                                                   |
| `amount`                       | Approved 2026-12-01 by ZK (drop-in package): `{ unit, currency, currency_field, minor_exponent }` where exactly one of `currency` and `currency_field` is given and `minor_exponent` is optional; the unit and currency of the amount when they are not USD. `amount_field` stays required and names the field; see [Amounts in minor units and other currencies](#amounts-in-minor-units-and-other-currencies).        |
| `escalate`                     | Optional, ordered `{ field, in_option, capability }` (below). Only on a rule whose capability is not of class `read`.                                                                                                                                                                                                                                                                                                   |
| derived names                  | Refused: a connector with a `[connector_policy]` whose name is not lowercase ASCII letters, digits and `-`; a connector two of whose tools have the same tool segment; and one any of whose derived connector or tool capabilities breaks the registry's naming rule or equals another registered name (§ Capability sets).                                                                                             |
| `forbidden_tools`              | Unchanged, and takes no capability.                                                                                                                                                                                                                                                                                                                                                                                     |
| `[[trigger_adapters]]`         | Gains `capability`, required, naming a family capability of class `read`. A polling adapter's `tool` must be a tool of the connector whose rule names the same capability: a `read_only_tools` entry, or a `write_gated_tools` rule with `idempotent = true`.                                                                                                                                                           |
| any write in `read_only_tools` | Refused: a capability of a class other than `read` and `local` never runs in the session.                                                                                                                                                                                                                                                                                                                               |

The polling rule amends decision N, which required a `read_only_tools` tool and
so blocks the QuickBooks poll today. A poll's arguments are fixed in the
adapter. Their values may name `${options.<key>}` from a scope the agent cannot
write, so `realm_id` comes from an option and never from a workspace file.
Nothing the agent writes reaches them.

`approval_category` and bare-string read entries are removed rather than
aliased: the only manifests that use them are the built-in ones, which move in
the same change, and no third-party connector exists.

**Argument-conditioned selection (decision O).** An `escalate` entry selects a
stricter capability when the call targets an object the operator listed:

- `field` is a restricted field path, with the grammar of `amount_field`.
- `in_option` names a `json` option of the connector whose `schema` is an array
  of strings (`legal_folder_ids`). Its value is read only from a scope the
  agent cannot write: the user or organization scope, or the team scope of a
  hosted deployment.
- `capability` must refine the rule's `capability`, directly or through a chain
  of `refines`. A refinement inherits the stricter effect of the capability it
  refines only when it has no admin entry of its own (APR-AREQ7), and an
  organization cap on a capability names that capability and its members
  alone. So an admin
  can make a refinement looser than the rule's capability, and a condition
  does not by itself make a call stricter.

The server evaluates the entries in order, and the first that matches selects
its capability; if none matches, the rule's applies. An entry matches when the
field's value is a string in the option's list, or an array of strings any of
which is in it. It also matches when the field is an empty array, which names
no target outside the list, and when it is missing, `null` or neither,
and when the option has no trusted value or one that is not an array of
strings. An argument the server cannot read, or a list it cannot trust,
therefore selects the condition's capability: an operator who has not
configured `legal_folder_ids` gets every Google Docs suggestion under
`docs.suggest.legal` (decision O's option (c)).

**While the server has no trusted option values**, it cannot tell whether a
condition matches, so it does not select. It resolves the effect of the tool
capabilities, for the rule's tool, of the rule's capability and of every
`escalate` capability, and the call takes the strictest: `denied`, then
`approval`, then `unattended`. A refusal names the
capability and the key that produced `denied`. Taking the condition's
capability alone would let an entry that loosens the refinement, or a cap on
the rule's capability only, hold a call that the rule's capability denies.
Once trusted option values exist, `select_capability` decides as above.

**The bundle such a call routes to** (operator, 2026-11-27 (relayed by
fm-mgr), open question 14, option (c); the tie, operator, 2026-11-28
(relayed by fm-mgr), option (ii)). While the server cannot tell whether a
condition matches, a held call is routed to the bundle and the escalation
chain of the **strictest candidate**. The candidates are the tool
capabilities, for the rule's tool, of the rule's capability and of every
`escalate` capability. The strictest is the one whose
effect is strictest by slice 4's order: `denied`, then `approval`, then
`unattended`. When several candidates share that effect, the call routes to
the condition's capability, not the rule's: among the tied candidates, the
first `escalate` capability in the rule's order wins, and the rule's own
capability wins only when no `escalate` capability is among them. A
`denied` call is refused and routed nowhere, so the choice matters when the
strictest effect is `approval`, and for the announcement of a call that
every candidate makes `unattended` (then, by the same rule, the first
`escalate` capability). The proposal records that capability as its
`capability`, and `capability_selection` gives `matched: null` and
`candidates`, each candidate with its effect and key. For a reply, the
candidates are `docs.suggest.google_workspace_docs.gdocs_comments_reply`
and `docs.suggest.legal.google_workspace_docs.gdocs_comments_reply`:

- under `standard` with no entries, both resolve to `approval`, so a reply
  routes to `legal.approve`, the condition's bundle;
- with an entry `"docs.suggest" = "unattended"`, the `docs.suggest.legal`
  candidate still resolves to `approval` (a refinement with no entry takes
  the stricter effect, APR-AREQ7; § Capability sets, `refines`), so the
  reply routes to `legal.approve`;
- with an entry `"docs.suggest.legal" = "unattended"` and no other, the
  rule's candidate alone is `approval`, so the reply routes to
  `publication.approve`.

_(M6 S0c, agent-proposed, `approval: pending`.)_ For an edit, the
candidates are `docs.edit.google_workspace_docs.gdocs_documents_edit` and
`docs.edit.legal.google_workspace_docs.gdocs_documents_edit`, and the same
rule gives:

- under `standard` with no entries, both are `approval`, so an edit routes
  to `legal.approve`;
- with an entry `"docs.suggest" = "unattended"` or
  `"docs.suggest.legal" = "unattended"`, an edit is unchanged, because
  neither entry names a `docs.edit` capability: it still routes to
  `legal.approve`;
- with an entry `"docs.edit" = "denied"` and no other, the gateway hides
  `gdocs.documents.edit` and refuses a call of it (the rule's own
  capability is `denied`), and the server refuses one that reaches it with
  `403` `capability-denied`, since the strictest candidate is `denied`.
  Suggestions are unaffected.

The agent can neither choose nor dodge the selection:

1. **The server selects.** The gateway sends `POST /api/v1/proposals` with the
   tool and the arguments only. A `capability` in the request is ignored. The
   selection is the pure function
   `ah_extensions::capability::select_capability(extension, rule, arguments, options)`.
   The gateway does not evaluate it, so no second evaluation can disagree with
   the server's.
2. **The field names the target.** A condition tests only an argument that
   identifies the object the call changes, or where that object is, and the
   connector acts on that object and nothing else, and checks the argument
   against it before it sends anything. The Google Docs suggestion and reply
   tools take `folder_ids` beside `document_id` (and so does the edit tool,
   `gdocs.documents.edit`; M6 S0c, agent-proposed, `approval: pending`): the document's ancestor
   folders, its parent first and then each folder's parent, up to and
   including the root folder of its My Drive or shared drive. Drive gives an
   item at most one parent
   ([Drive single-parent model](https://developers.google.com/drive/api/guides/ref-single-parent)),
   so the ancestors form one list. The condition on `$.folder_ids` matches
   when any ancestor is in `legal_folder_ids`, so a document in a subfolder
   of a legal folder is a legal document (operator, 2026-11-27 (relayed by
   fm-mgr), open question 6: an ancestor walk). When the call runs, the
   connector lists the ancestors itself and refuses the call unless they
   equal `folder_ids`, in order, and the last is a root: a chain that stops
   at a folder whose parent the credential cannot see is refused, never
   taken as complete (§ Legal and knowledge connector handlers,
   `gdocs.comments.reply`, step 3). _(Amended 2026-11-29, approved
   2026-11-29 by operator (relayed by fm-mgr): the chain ends at a root, as
   the handler text requires; the earlier wording ended it at "a folder that
   has no parent", which a hidden parent also produces.)_

   **When the walk cannot complete.** The list has at most 100 folders, the
   nesting limit of a shared drive
   ([Shared drive limits](https://support.google.com/a/answer/7338880)). The
   rule fails closed to the stricter capability:
   - An agent that cannot list every ancestor (a read fails, a folder is
     hidden from it, or there are more than 100) leaves `folder_ids` out. A
     missing field matches, so the call is under `docs.suggest.legal` (an
     edit under `docs.edit.legal`; M6 S0c, agent-proposed,
     `approval: pending`). (Until
     the server has trusted option values, every call takes the strictest
     effect of both capabilities and is routed as the previous paragraph
     says, with or without `folder_ids`.)
   - A call without `folder_ids` is therefore already under the stricter
     capability, and the connector does not walk.
   - When the connector's own walk cannot complete at execution (a Drive
     error, a parent it cannot read, more than 100 folders), it cannot
     confirm the list the call was selected on. The capability is settled by
     then, so the stricter outcome left is refusal: it refuses the call and
     sends nothing. The agent may hold the call again without `folder_ids`,
     under `docs.suggest.legal`.

3. **The server re-selects** before a decision, and again before a settled call
   runs (APR-AREQ10). A different result re-routes the proposal to the new
   capability's chain, recorded as an escalation with reason
   `capability_reselected`. A decider who does not hold the new capability
   gets `403`.

### What each effect does to a connector call

Every connector call is resolved as the operation
`(capability, tier)` in the `session` context, or in the `trigger` context for
a trigger operation, with `resolve_effect` of APR-AREQ7. For a tool call, the
capability is a tool capability, and its entry is found as § Capability sets
says. The server's
resolution decides every call it holds; the gateway's copy decides only reads
that run inside the session (APR-AREQ11).

**A `read_only` call** (a read or local tool of a connector with a session
credential):

- `unattended`: the gateway forwards it to the session's connector server, as
  today, and records it in the call log (below).
- `approval`: the gateway does not forward it. It holds the call through
  `POST /api/v1/proposals`, which then accepts a read-tier tool. Today that
  route answers `422` for any tool that is not write-gated. The executor runs
  the call once it is settled, and binds the connector's session
  `[[credentials]]` for it, never its `[[executor_credentials]]` (operator,
  2026-11-27 (relayed by fm-mgr), open question 4, option (a)). A
  write-gated call still binds only the `[[executor_credentials]]`. No
  connector needs a new sealed credential for its held reads. The result
  returns through the receipt surfaces group 8 approved: the artifact's
  `## Execution receipt`, cut at 16 KiB, and `GET /api/v1/proposals/{id}`.
- `denied`: the tool is removed from `tools/list`, and a call gets an MCP tool
  error naming the capability and the key.

**A `write_gated` call** (every write, and the QuickBooks, WordPress.com and
DocuSign reads (DocuSign: operator decision (a), _Approved 2026-12-01 by ZK (DocuSign session credential)._ This wording is agent-proposed, `approval: pending`; built in M6 S3b.)). The server holds it as a proposal, as today. It re-reads the rule from
its own Extension store, selects the capability and resolves the effect:

- `unattended`, within the entry's limits: the server settles the proposal in
  the same transaction that holds it (`decision.kind = policy`, the APR-AREQ9
  record). When the cancel window ends, it re-selects the capability and
  re-resolves the effect (APR-AREQ10), then runs the call through the
  approved-call executor exactly as an approved proposal runs:
  - a fresh sandbox;
  - a broker binding only `[[executor_credentials]]`;
  - `AH_CONNECTOR_APPROVED_CALL` set to the proposal id.

  The session never holds the credential, so operator options 4 (QuickBooks)
  and 2 (WordPress.com) lose nothing.

- `approval`: held for a person, or settled by a session grant that covers it
  (APR-AREQ9 item 4), as today.
- `denied`: refused with `403` `capability-denied`, and no proposal is held.
  The gateway already refuses it from its copy; this is the server's own
  check. The gateway judges only the tool capability, for the call's tool,
  of the rule's own capability: when its copy makes that capability
  `denied`, the gateway refuses the call with an MCP tool error naming the
  capability and the key, sends nothing, and removes the tool from
  `tools/list`, as for a denied read. A capability that an `escalate`
  condition could select is judged by the server alone: while it has no
  trusted option values, the call takes the strictest effect of the tool
  capabilities of the rule's capability and of every `escalate` capability,
  so a call that the gateway refuses is one that the server refuses too. The problem's
  `errors` name the capability (`capability`), the key (`key`) and the policy
  revision (`policy_revision`).

**The answer to the gateway.** A client whose `AH-Api-Revision` lists the server
capability `proposals.policy-settlement` gets one of:

- `proposal_queued`, as today, for a call that waits for a person;
- `proposal_executed` with the tool's result, for a call settled with a window
  of `0` that ran within the claim's lease. The gateway returns the result to
  the agent as the tool's own MCP result, with the proposal id in `_meta`. So
  the agent gets the QuickBooks records, or a new draft's id, in the same call;
- `proposal_executing`, when the lease passed first; the result then arrives
  through the receipt surfaces;
- `proposal_scheduled` with `runs_at` and `settled_by`, for a non-zero window.

An older client gets `proposal_queued`, and the call is settled all the same.

**How the gateway learns the effects.**

- At start, it reads its session's effective policy
  (`GET /api/v1/sessions/{id}/capability-policy`, APR-AREQ11), per capability
  and tier of its connectors' tools, with a revision.
- It reads it again when any server answer carries a newer revision
  (APR-AREQ11), and at most 30 seconds after its last read.
- A gateway always has a session, because it does not start without one
  (§ Every connector call has a session).
- A read that fails leaves the gateway with no copy: a copy it held is
  discarded (it is too old or known to be outdated), and no read-tier call is
  forwarded until a read succeeds. A `tools/list` answer then hides no
  read-tier tool, since none is known to be `denied`.

**Credential withholding** (operator, 2026-11-27 (relayed by fm-mgr), open
question 5, option (b)). The gateway and the connector server run in the
agent's sandbox under the agent's uid
(internal issue record).
A process that bypasses the MCP route can read the server's broker secret and
send its own request through the session's broker, which attaches the session
credential. Against such a process, `approval` and `denied` on a read-tier read
bind nothing. The binding enforcement is the credential's absence, which is why
QuickBooks, WordPress.com and DocuSign hold none (DocuSign: operator decision (a), _Approved 2026-12-01 by ZK (DocuSign session credential)._ This wording is agent-proposed, `approval: pending`; built in M6 S3b.) So:

The gateway enforces the read policy of a connector whose session credential
is bound, and the launch withholds that credential when nothing needs it:

- **When no read-tier tool of a connector is `unattended`** in the launching
  session's effective policy, the launch binds none of the connector's
  `[[credentials]]` into the session's broker, and every read takes the
  executor route. The connector then behaves like QuickBooks.
- **When at least one is `unattended`**, the credential is bound. The REST and
  WebUI views mark the other read-tier tools' `approval` or `denied` with
  `enforcement: "gateway"` rather than `"credential"`.

A connector whose session credential can write limits what `denied` means for
its writes, too:

- `salesforce-crm`'s `sf-oauth` holds `api`
  (internal issue record);
- HubSpot's `content` scope is not checked yet.

Withholding per credential rather than per connector would need a map of
tools to credentials that the manifest does not have. It is not specified.

**Where a read run inside the session is recorded** (APR-AREQ9: "Department-SaaS-Connectors.md
says where"). The gateway appends one record per forwarded call to its **call
log**. A record holds:

- the session, the extension, the tool, the capability (its tool capability)
  and the tier;
- the context (`session`), the effect (`unattended`) and the policy revision of
  the copy that decided;
- the time and the call's outcome (`ok`, `tool_error`, `transport_error`).

The fields are spelled `session`, `extension`, `tool`, `capability`, `tier`,
`context`, `effect`, `policy_revision`, `time` (RFC 3339, UTC) and `outcome`.
A record is written when the call ends: `ok` for a tool result, `tool_error`
for a result flagged `isError` or a JSON-RPC error answer (the connector
received the call), and `transport_error` when no answer reached the gateway
(the connector's server exited, or the answer could not be read). A call is
matched with its answer by the JSON value of its id.
It holds no argument, result or credential. The log is a JSON Lines file in the
session's state directory, outside the workspace the agent writes. It is also
emitted at the `ah_audit` log target.

The server collects the log in two ways (operator, 2026-11-27 (relayed by
fm-mgr), open question 7, option (b)):

- **While the session runs**, the gateway uploads the records it wrote since
  its last acknowledged upload, at most once a minute, to
  `POST /api/v1/sessions/{id}/connector-calls` with the session's agent
  credential. An upload the server does not acknowledge is sent again with the
  next batch. A minute with no new record sends nothing.
- **When the session ends**, the server collects the records no acknowledged
  upload carried, with the session's other records.

So a long session's reads are visible before it ends. A read still needs no
call to the server of its own, as APR-AREQ9 requires. The uploads change
nothing about the limit § Credential withholding records: the agent's uid
writes the log, so a hostile agent can alter a record before it is
uploaded.

### Amounts in minor units and other currencies

> **Status:** ✓ decision DI6 of Drop-In Gated Executors, written by the owner of this
> section and extended with the conversion setting. _Approved 2026-12-01 by ZK (drop-in package)._

A vendor's own API, command-line tool and MCP server state money as an
integer of the currency's minor unit with a currency code (a refund of
`1999` with `currency = "eur"`). `amount_field` is a JSON number in USD
([Approval Proposals](#approval-proposals)). A `write_gated_tools` rule may
state its amount in the vendor's form instead:

```toml
{ tool = "acme.refunds.create", capability = "payments.refund", amount_field = "$.amount", amount = { unit = "minor", currency_field = "$.currency" }, artifact_dir = "departments/finance/outbox/refunds" }
```

1. **The declaration.** `amount` has `unit`, `major` or `minor`, and exactly
   one of `currency`, a fixed ISO 4217 code, and `currency_field`, a field path
   with the grammar of `amount_field`. A rule with `amount_field` and no
   `amount` keeps today's meaning, `unit = "major"` and `currency = "USD"`, so
   no built-in manifest changes. A rule with `amount` takes the amount fields
   as a rule with `amount_field` does (§ The connector entries of the
   registry). The unit and the currency are the operation's, declared once on
   its rule; where one operation is reached through several surfaces whose
   arguments differ, each surface's map entry gives only the path of its
   amount and currency (§ Drop-In Gated Executors).
2. **The step's amount.** The server turns the amount into an integer number
   of the currency's minor units, as APR-AREQ4's `maxPerStepMinor` is stated:
   a `major` amount is multiplied by ten to the currency's ISO 4217 exponent
   (USD 2, JPY 0, KWD 3) and must then be a whole number; a `minor` amount
   must be a JSON integer, or a string of ASCII digits in a form body. The
   currency is upper-cased and must be a three-letter code of the server's
   ISO 4217 table. An amount over 10^12 major units, a missing or unknown
   currency, or an amount that is not such an integer refuses the call, and
   nothing is held or recorded, as § Approval Proposals refuses a bad amount.
3. **A vendor's own exponent.** A vendor that departs from ISO 4217 for a
   currency (it takes two decimal places where the standard has none) states
   it on the rule, `minor_exponent = { HUF = 2 }`, and the server converts the
   vendor's minor units to the standard's before anything compares them.
   Without the entry, the standard's exponent applies.
4. **No conversion between currencies by default** (APR-AREQ9; item 6 for the setting that changes it). `maxPerStepMinor`,
   `periodCap` and `currency` of a workspace entry, a session grant and the
   organization cap apply to a step only when their currency is the step's.
   A step in another currency is outside them, so that entry or grant does not
   settle it, and it goes to a person. The organization cap's period counter
   counts each currency apart, and a step a person approves is counted in its own
   currency.
5. **Routing.** A spend envelope states USD (`MonthlyUsd`), so it never
   covers an amount in another currency. Such a proposal is routed to the
   **last level** of its chain, whose people decide it without an envelope
   check, and the route records `routing.outcome = currency_not_enveloped`.
   The alternative, `envelope_exhausted` (nobody may approve it until
   envelopes state currencies, a change of
   [Organizational Context](Organizational-Context.md)), would leave every
   such call undecidable.

6. **Optional conversion** (`connectors.currency_conversion = "on"`, with
   `connectors.currency_rate_source`; [Configuration knobs](#configuration-knobs)).
   The server converts a step's minor-unit amount into the currency of each limit,
   grant, cap or envelope it is compared with (USD for a spend envelope), at the
   rate the source gives for the step's time, rounding **up** so a conversion never
   makes a step look smaller. The rate, its source and its time are recorded on the
   proposal beside the amount, and the organization cap's period counter counts the
   converted amount in the cap's currency. The rate is the one in force when the policy evaluates the step, and again at
   `runs_at` for a windowed write (the later one decides); a rate stamped in the future
   is unavailable. A converted step is checked against, and debits, the spend envelope
   at its converted USD amount and is routed as any step. A rate that is unavailable or
   older than `max_age_seconds` leaves the step unconverted, and items 4 and 5 apply to it. The
   source is the organization's, never an Extension's or the agent's. With the
   setting `off`, which is the default, nothing in this section changes.

The situation each choice leaves:

- **The finance approver** sees a euro refund at the top of the chain until a
  workspace administrator writes euro limits; a lower level never decides it,
  because no envelope of theirs can say how much it is.
- **The workspace administrator** writes limits once per currency they want
  settled by the policy.
- **The agent** sees no difference.
- Converting at a market rate by default would let a limit settle an amount that
  nobody priced when the limit was written, and would put a rate source in the
  executor's trust base; APR-AREQ9 refuses it, which is why conversion is a setting
  an administrator switches on and names the source of (item 6).

### Approval per scope

> **Status:** ✓ decision DI7 of Drop-In Gated Executors, on the operator's ruling that
> a per-scope approval value exists. _Approved 2026-12-01 by ZK (drop-in package)._

An `approval` effect means a person decides **each call**, and every
existing entry keeps that meaning. A workspace entry whose effect is
`approval` may add `approvalScope = "grant"`; absent, it is `"call"`.

- **`"call"`**: as today. Each held call is a proposal a person decides, unless
  the approver chooses wider within the entry's ceiling ([The approver chooses
  the scope](#the-approver-chooses-the-scope)).
- **`"grant"`**: a person may answer a held call, or an access request of the
  agent (Drop-In Gated Executors (a section approved 2026-12-01), the session
  grant), with a **session capability grant** (APR-AREQ4, APR-AREQ9 item 4)
  instead of a decision on the one call. The grant names the entry's
  capability, or a member of it, with limits, an expiry no later than the
  session's end and a cancel window. Calls the grant covers are then settled
  by it as the generic layer already says: announced, after the cancel window,
  and audited as uses of the grant. The person who grants must hold every
  capability the grant reaches, as for any grant.

The value is a property of the entry, not a fourth effect, because the
effect a call resolves to is still `approval`, and `resolve_effect`, the
strictest-effect rule, the organization cap and the gateway's copy do not
change. A session grant can already cover a held call today; the value
is the **default answer** a person is offered for the capability and whether
an access request may ask for it. With `"call"`, an access request that reaches
the capability is answered by holding its calls one by one, unless the approver
chooses a wider answer within the ceiling.

- **The ceiling** ([The approver chooses the scope](#the-approver-chooses-the-scope)) is a second key, `approvalCeiling`; the organization cap lowers it, as the
  next item says for `approvalScope`.
- **The organization cap** may state `approvalScope = "call"` on a key, and a
  workspace entry under it may then not state `"grant"` (`400`).
- **No existing setting changes.** `standard` and the other presets state no
  `approvalScope`, so every existing capability stays per call until an administrator
  writes `"grant"`. The default of a **new** setting is the operator's DI7 ruling: per
  scope for reads and ordinary writes and per call for money, sends, publishes and
  deletions, which maps to the classes as per scope for `read`, `local`, `draft` and
  `record`, and per call for `outward`, `spend` and `binding`.
- **A tightening ends it.** A change that makes a capability `denied`, or
  removes `"grant"`, revokes the session grants it issued for that capability,
  as "When the store changes" (§ Capability sets) applies a tightening at
  once.

### The approver chooses the scope

> **Status:** ✓ Amendment to decision DI7, on the operator's ruling of
> 2026-12-01 (relayed by fm-mgr). _Approved 2026-12-01 by ZK (DI9)._ The
> execution-profile route of **Always** uses the Execution Profiles amendment (below), approved without expiry.

The approval screen offers these answers to a held call or an access request:

| Answer                                | What it does                                                                                                                                  |
| ------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------- |
| **Approve**                           | Decides this call only (`"call"`).                                                                                                            |
| **Approve during session**            | Issues the session capability grant of [Approval per scope](#approval-per-scope) (`"grant"`): the calls it covers run until the session ends. |
| **Always** (a dropdown on the button) | Stores a standing approval in the execution profile or the workspace policy (below).                                                          |
| **Deny**                              | As today.                                                                                                                                     |

**Policy sets the default and the ceiling; the approver chooses within them.**
The `approvalScope` of an entry (DI7) is the **default**: the answer the screen
offers first. An entry may also state `approvalCeiling`, `"call"` or `"grant"`,
the widest answer the approver may choose.

- **Absent, the ceiling is the default**, so no existing setting changes: a
  capability that is per call today offers only **Approve**. An entry that states
  a ceiling narrower than its default (`approvalScope = "grant"` with
  `approvalCeiling = "call"`, both stated) is refused with `400`. A ceiling set by
  the cap on an entry that states no default lowers the default with it: the
  effective default is the narrower of the two.
- The approver may always choose **narrower** than the default. Choosing wider
  than the default (an entry that is per call by default with
  `approvalCeiling = "grant"`) is the approver's decision for that one answer and
  changes no policy.
- **The cap lowers ceilings.** A cap that states `approvalScope = "call"` or
  `approvalCeiling = "call"` on a key makes the ceiling of every entry under it
  `"call"`, whether or not the entry states one, and an entry under it may not
  state `"grant"` for either key (`400`). The strictest of the layers wins.
- **A new setting's ceiling is its default** (DI7, the more restrictive of the
  action's tag and the capability's class): per scope for `read` and `write`,
  per call for `money`, `send`, `publish`, `delete`, `admin`, and the classes
  `outward`, `spend` and `binding`. So until an administrator writes `approvalCeiling = "grant"`, an
  approver cannot widen a `send` capability to a session. This restricts the
  ruling's "may choose a wider scope" to what the policy opens (agent-proposed,
  approved with DI9). Writing the ceiling is a policy edit that needs `org.change`.
- On Path B the chosen answer decides the entry the broker issues: **Approve**
  releases the one held call, **Approve during session** issues the `allow`
  entries of the grant, with the cancel window of the grant. The audit trail
  records the answer and the ceiling it was chosen under.
- The approver of **Approve during session** holds every capability the grant
  reaches (APR-AREQ4), as DI7 already says.

**Always stores a standing approval.** It is **Approve during session** for every
later session that the profile or the policy covers: a record of the capability,
the scope entries and limits approved, with **no expiry**: it lasts until someone
removes it. It
changes no effect and no ceiling. At each launch the standing approval is
issued as a session grant, **inside the ceiling of that moment**, and is dropped,
with a note to the operator, if the ceiling no longer allows it. **Always is
offered only where the ceiling is `"grant"`**, and each place only where the
approver may write there:

- **The workspace policy**: the standing approval is stored on the entry of the
  capability (`standing`). The approver needs `org.change` and presents the
  person credential, as for every write of the capability policy, and the screen
  shows the `preview` of the change first.
- **The execution profile** ([Execution Profiles](Execution-Profiles.md#standing-approvals),
  _Approved 2026-12-01 by ZK (standing approvals, without expiry)._): the standing approval is added to the profile's
  `standing-approvals` grant, which any other contributor that sets it narrows and
  only the ceiling at launch authorizes.
  A change is a new revision that applies to launches resolving the profile live or
  through a binding re-pinned to it (a running session keeps its revision), under
  the merge and launch rules of that section. The approver needs the permission that
  publishing a revision already needs, the permission to manage the team's
  resources.

An approver without the right sees the option disabled with the reason. A standing
approval is audited like every policy change, with the capabilities whose effective
effect it moved. **Always is not offered** for an action tagged `money`, `send`, `publish`,
`delete` or `admin`, for a capability of class `outward`, `spend` or `binding`,
or for a `hold` entry, as `AllowPersist{User}` is not (approved with DI9). It is
refused when **any** action or scope entry the standing approval would store
carries one of those tags, so a bundle that mixes a `read` with a `send` gets
none, and the check runs again at each launch. For those the administrator edits
the policy deliberately in Settings → Capability policy. A tightening ends a standing
approval at once, as "Approval per scope" says.

### Every connector call has a session

Approved 2026-11-28 by operator (relayed by fm-mgr). This answers open
question 13 (operator, 2026-11-27
(relayed by fm-mgr)). The operator's answer, verbatim: "Isn't this a bug? The
connector should always be aware of which session is requesting something".
A connector never runs without a session.

**Why.** APR-AREQ7 decides an agent's call in the `session` context, from the
policy of the session's workspace (APR-AREQ11). The only other context is
`trigger`, for an operation the server performs with no agent. A connector
call an agent makes with no session is in neither context, so no policy can
decide it.

**The rule.**

1. Every launch path starts **any** connector, meaning any Extension with a
   `[connector_policy]`, only with a non-blank session id. A launch that has
   none obtains one from the daemon (below), or else refuses. It refuses
   before anything is translated, written or injected, naming the
   connector, as decision B does for a connector with write-gated tools.
2. The gateway refuses to start without a non-blank `--session`. It exits
   with an error naming the connector before it starts the connector's
   server, so it cannot forward anything.
3. The gateway has no read path and no call-log record for a missing
   session.

**A launch with no session id** (operator, 2026-11-28 (relayed by fm-mgr),
open question 17, option (a); the session it registers, operator,
2026-11-28 (relayed by fm-mgr), option (i)). A plain
`ah agent start --with <connector>` run outside the daemon has no session
id unless it is given `--session-id` or `AH_SESSION_ID`, or a sub-session
report supplies one. Such a launch asks the daemon for a session. The
daemon registers a full server session in the launch's workspace: a session
row the server holds, with its workspace, whose effective policy the
gateway fetches (APR-AREQ11). A direct launch without a connector
registers only its recording ([Account Limits
Dashboard](Account-Limits-Dashboard.md)); one with a connector registers the
full session. The launch asks before anything is translated or written, and
passes the session's id to each gateway as `--session`. It is refused,
naming the connector, in two cases, and runs no connector in either:

- no daemon answers: the refusal says so;
- the daemon answers but registers no session: the refusal names the
  daemon's error.

A launch never runs a connector without a session.

**How the launch asks, and how long the session lives** (agent-proposed,
`approval: pending`). The launch uses the request the daemon serves for a
foreground launch's session row (the launch registration over its control
socket, [Account Limits Dashboard](Account-Limits-Dashboard.md)), carrying
the launch's directory so the daemon can match its workspace (below). A
daemon that does not serve that matching answers the request as
unsupported, and the launch is refused as when no daemon answers. Since the
daemon writes that row on a best-effort basis, the launch then asks the
daemon for the row's state, and counts the session as registered only when
the daemon holds it `running`. The launch does not write the row itself
when no daemon answers: a row written beside a daemon that is not running
is not one the daemon's server holds. The session lasts as long as the
launch, and since the agent runs in it (below), it ends as the agent's run
ends: the launch settles the row through the same daemon with the agent's
outcome, and as failed when the launch was refused or the agent never
started. A launch stopped by a signal before its agent starts settles the
row by the rule of [Session Activity States](Session-Activity-States.md):
`stopped` for `SIGINT`, `interrupted` for `SIGTERM` or `SIGHUP`. A daemon that is gone by then settles the row at its next
start, like any `running` row whose launcher is gone. A launch that delivers
its connectors to a remote executor (a VM or a devcontainer) does not ask:
its connectors run without the gateway there, so it is refused, naming the
connector, unless its launcher gave it a session.

**The workspace whose policy the registered session reads** (operator,
open question "which workspace's policy the registered session reads",
option (b); _Approved 2026-12-04 by ZK (slice 8: the registered session's
workspace)._). The daemon records the launch's directory as the session's
workspace path. A session's policy is the policy of its catalog workspace
(`ws_<ULID>`), or the tenant default when it has none (APR-AREQ11). So the
daemon matches the launch's directory to the catalog workspace that has
enrolled the repository the directory is a checkout of, and registers the
session in that workspace. A directory that matches no workspace registers
a session with no catalog workspace, which reads the tenant default.
_(How a directory matches, agent-proposed 2026-12-05, `approval: pending`:
enrolling a checkout writes the catalog workspace's id into its
`.ah-workspace` marker, so the daemon reads every marker at or above the
launch's directory and takes the catalog workspaces whose enrollment is in
force (`enrolled` or `provisional`). A marker whose id has no enrollment in
force enrolled nothing. The daemon records a session's
catalog workspace once, when it registers the session; a later request does
not move a session to another workspace. A launch whose session id came from its launcher,
such as a recorded `ah <agent>` launch, has its existing session matched the
same way, and is refused like any other when the match is ambiguous or no
daemon answers.)_ A
developer who runs `ah agent start --with quickbooks-ledger` in a checkout
of the finance repo, where the admin has made `ledger.read` `approval` for
the finance workspace, has the reads held, as when the agent is started
from the finance workspace's page. _(When more than one catalog workspace
has enrolled the repository, the launch is refused, naming the connector and
the workspaces, since neither policy is more plainly the developer's:
agent-proposed 2026-12-04, `approval: pending`.)_

**The agent runs in the registered session** (operator, open question
"whether the agent itself runs in the registered session", option (b);
_Approved 2026-12-04 by ZK (slice 8: the agent's session id)._). The launch
passes the registered id to each gateway as `--session` and to the agent as
its `AH_SESSION_ID`. The run is one session: the agent's recording and its
sub-session reports attach to the row whose policy holds its connector
calls. A direct launch with a connector therefore registers its recording in
that row and registers no second one.

This changed two approved sentences of decision B (§ Approved sentences this
section changed).

### Triggers: the QuickBooks poll and the others

Triggers run with no session. GW8 owns the schedule, the durable cursor and the
intake; this section says only how the policy decides an adapter's one
operation, in the `trigger` context.

**A poll.**

- **Under `unattended`.** At each occurrence the server resolves the poll's
  operation (for QuickBooks:
  `ledger.read.quickbooks_accounting.quickbooks_purchases_list`,
  `write_gated`) and finds
  `unattended`. It records a proposal with:
  - `origin = { kind: "trigger", binding, adapter, occurrence }` and no
    session;
  - the adapter's fixed arguments and cursor;
  - settled by the policy, with the `read` default window of `0`.

  The executor runs the call with the connector's executor credential (for
  QuickBooks, `qbo-write-oauth`), as it runs an approved QuickBooks read
  today. The adapter reads the receipt's result and emits its events into
  GW8's intake, with the receipt as an immutable artifact reference. It
  advances the cursor once the events are accepted. The proposal artifact goes
  under the rule's `artifact_dir` in the workspace the binding is enrolled in,
  when it has one. A server-scope binding keeps only the record.

- **Under `approval`.** Each occurrence creates the same proposal, pending and
  routed to the capability's chain. The cursor waits until the call runs. At
  most one occurrence of an adapter is pending at a time: a later occurrence
  while one waits is a misfire under the Scheduled Tasks misfire policy
  (coalesced and recorded), so a person away for a week finds one proposal.
  Rejecting it records the occurrence as skipped.
- **Under `denied`.** The adapter is `policy-blocked`, as an Extension part is
  `grant-blocked`. It stays installed and visible with the key that blocks it,
  runs nothing, and records each occurrence as skipped with that reason.

A poll of a read-tier tool (Mercury/Brex, the CTR detector, Notion) also runs
through the executor, because no session exists to serve it. The executor binds
the connector's session `[[credentials]]` for a read-tier tool, as it does for
a held read-tier read (operator, 2026-11-27 (relayed by fm-mgr), open question
4, option (a)).

**A webhook.** Acceptance (signature check, persistence, acknowledgement)
always happens, because GW8 must acknowledge what it retains. The policy decides
the dispatch:

- `unattended` dispatches the adapter's workflow (decision L);
- `approval` holds the dispatch as a proposal with
  `operation = { kind: "trigger_dispatch", binding, event_id }` and no tool,
  routed to the capability's chain; its execution is GW8's launch intent;
- `denied` records the event as accepted and not dispatched.

**A session a trigger starts** makes its own calls in the `session` context,
under its workspace's policy and its grants, which its execution profile can
narrow with a capability profile (APR-AREQ4).

### The `standard` preset, and today's behaviour

`standard` (APR-AREQ8) is `tier:read_only = unattended` and
`tier:write_gated = approval`. With the tiers above, every connector operation
does under it what it does today:

| Operation                                                                             | Today                                                                | Under `standard`                                                                       |
| ------------------------------------------------------------------------------------- | -------------------------------------------------------------------- | -------------------------------------------------------------------------------------- |
| a `read_only_tools` tool                                                              | runs without a person (Read-Only Default, item 1)                    | `unattended`, forwarded                                                                |
| a `write_gated_tools` tool, the QuickBooks, WordPress.com and DocuSign reads included | held for a person (item 2; options 4 and 2; DocuSign's decision (a)) | `approval`, held                                                                       |
| a forbidden or unclassified tool                                                      | refused (item 3)                                                     | refused, with no lookup                                                                |
| a webhook dispatch                                                                    | decision L: dispatched (not built)                                   | `unattended`, dispatched                                                               |
| a poll of a read-tier tool                                                            | decision N: run (not built)                                          | `unattended`, run through the executor                                                 |
| the QuickBooks poll                                                                   | not declarable (decision N requires a read-tier tool)                | `approval`: one held proposal per occurrence, until an admin sets its `trigger` effect |

The DocuSign read in the second row: operator decision (a), _Approved 2026-12-01 by ZK (DocuSign session credential)._ This wording is agent-proposed, `approval: pending`; built in M6 S3b.

The last row is the only new behaviour, and it applies only once GW8 exists. An
admin who wants the QuickBooks poll to run alone sets
`"ledger.read.quickbooks_accounting.quickbooks_purchases_list" = { trigger = "unattended" }`,
or the same on `ledger.read.quickbooks_accounting` or `ledger.read` to cover
more (§ Capability sets). That entry sets the `trigger` context only, so the
session's QuickBooks reads stay held.

### Who may decide

A person may decide a proposal whose capability is C when, in the merged org
context at decision time:

- a role they hold, or their own `grants` (below), grants C itself, a
  capability set that contains C (§ Capability sets), a bundle that contains
  C (an org bundle, or C's built-in bundle, the category of the same name),
  or, for a role, `"*"`; or
- they are in C's escalation chain.

C is a tool capability, so a grant of its top-level capability, the name in
the read or write table, covers it as a capability set. An org bundle
contains C when it lists C or a capability set that contains C, so the
`content-drafting` bundle, which lists `cms.draft.create`, contains
`cms.draft.create.cms_social_publisher.wordpress_posts_create_draft`. C's
built-in bundle is its top-level capability's.

Approving a proposal with an amount still needs the person's own spend
envelope for C to cover it (APR-AREQ9 item 6; below). The
[local owner](#approval-proposals) (with the approver credential), a solo
workspace, and the WebUI credentials of decision Q keep their present
meaning: they hold every capability.

**Grants to people** (operator, 2026-11-27 (relayed by fm-mgr), open question
12). A `[[org.people]]` entry may take `grants`, in addition to its roles.

```toml
[[org.people]]
id = "maria"
roles = ["product-owner"]
grants = ["contracts.draft", "ledger.read.xero_accounting"]
```

- **What it may name:** a capability, a capability set, an organization
  bundle, or an approval category (`spend.approve`, `publication.approve`,
  `legal.approve`), which grants the capabilities of its bundle. It may not
  name another request category or `"*"`: those stay role grants, so a
  person's own entry can never make them a decider of everything or give
  them a request category outside every role. An entry that is none of these
  makes the `org` configuration malformed, which fails closed.
- **How it composes with roles:** the person holds the union of what their
  roles grant and what their own `grants` grant. A direct grant is unscoped,
  as a role grant with no `projects` or `data_sources` key is. It puts the
  person in no escalation chain, because a chain lists roles. Such a person
  is notified only of a proposal whose capability has no chain, which routes
  to the holders of its capability.
- **How it composes with envelopes** (operator, 2026-11-28 (relayed by
  fm-mgr), open question 16, option (b)). A direct grant still carries no
  envelope by itself. A `[[org.people]]` entry may carry `spend`, shaped as a
  role's `[org.spend]` entry: `monthly_usd` and, optionally, `capabilities`.

  ```toml
  [[org.people]]
  id = "maria"
  roles = ["product-owner"]
  grants = ["payments.refund"]
  spend = { monthly_usd = 300, capabilities = { "payments.refund" = { monthly_usd = 100 } } }
  ```

  The person's own envelope for C is computed as a role's is (below): the
  entry for the innermost key that covers C, capped by their own total, else
  their own total. Their envelope for C is the most permissive of their
  roles' envelopes for C and their own. A person with no `spend` and no role
  envelope still decides no proposal of a capability with an amount
  ("Absent = no authority"). A `spend` that breaks the rules of a role's
  entry (an unknown key, a negative figure, a `capabilities` key that takes
  no amount) makes the `org` configuration malformed, which fails closed, as
  a role's would.

**Escalation chains.** `[org.escalation]` may be keyed by a capability as well
as by a category. C's chain is the first of: the entry keyed by C, the entry
keyed by a capability set that contains C (its connector capability, then its
top-level capability), the entry keyed by C's bundle category, then `default`
(APR-AREQ9 item 7). An org bundle cannot be a key, because one capability can
be in several. Today's configurations key only categories, so their proposals
route as before.

**Spend envelopes** (operator, 2026-11-27 (relayed by fm-mgr), open question
3). A role's envelope stays in `[org.spend]`, and each capability that takes
the amount fields gets its own envelope under the role's total:

```toml
[org.spend]
founder = { monthly_usd = "unlimited" }
product-owner = { monthly_usd = 500, capabilities = { "payments.refund" = { monthly_usd = 200 } } }
```

- A key of `capabilities` must be a capability, of any level, that takes the
  amount fields: every `spend` capability and `billing.draft.create`, the
  one capability of another class with an amount, and their connector and
  tool capabilities. Another key makes the `org` configuration malformed.
- A role's envelope for a tool capability C is its `capabilities` entry for
  the innermost key among C, C's connector capability and C's top-level
  capability, capped by the role's total (`monthly_usd`), or the total when
  it has no entry for any of them. A figure above the total therefore counts
  as the total. A role with no `[org.spend]` entry has no envelope for any
  capability.
- A person's envelope for C is the most permissive of their roles' envelopes
  for C and their own (Grants to people, above), as the role total is today
  ([Organizational Context](Organizational-Context.md#escalation-and-spend-envelope-consumption)).
- It applies to every proposal of C a person approves, and to the routing of
  such a proposal: a level covers the amount when one of its people's
  envelope for C does, a person's own envelope included. A direct grant puts
  nobody in a chain, so a person's own envelope matters for deciding, and
  for a proposal with no chain, which routes to the holders of its
  capability.
- Each figure stays a per-request ceiling, with no cumulative ledger.

A configuration with no `capabilities` entry and no person's `spend` routes
and decides exactly as before. This changed the single role envelope of decision R for this purpose
(§ Approved sentences this section changed).

**Compatibility.** A role whose `grants` list `publication.approve` holds every
capability whose bundle is `publication.approve`, so every existing org
configuration keeps exactly the authority it has. The request-category
vocabulary does not change.

### Connector records and surfaces

The generic routes, CLI and Settings page are APR-AREQ11's. The connector side
adds:

- **Manifest** (§ The manifest rule), in `crates/ah-extensions/src/schema.rs`.
  The registry's connector entries, `operation_capability` and
  `select_capability` go in `crates/ah-extensions/src/capability.rs`.
  `evaluate_connector_tool` keeps returning the tier, which becomes the
  operation's `tier`.
- **Proposal record and REST `Proposal`:**
  - `capability`, and `capability_selection`:
    `{ "rule": "<the rule's capability>", "matched": { "field": "$.folder_ids", "option": "legal_folder_ids" } }`,
    or `matched: null`, with `candidates` when the server could not evaluate
    the conditions (§ The manifest rule);
  - `tier`, `context`, `origin` (`{ kind: "session", session_id }` or
    `{ kind: "trigger", binding, adapter, occurrence }`) and `operation`
    (`tool_call` or `trigger_dispatch`);
  - `decision.kind` and `decision.policy` (APR-AREQ9), `runs_at` and
    `cancelled`;
  - `routing.chain_key` names the escalation key that applied, and
    `routing.outcome` gains `policy_settled`.

  `session_id` becomes optional, absent only on a trigger-origin proposal, a
  kind an older client has not seen. `approval_category` stays, and is the
  bundle of `capability`, so existing clients keep showing the authority. A
  record stored before the change has no `capability`, and is decided by its
  category as it is today.

- **`POST /api/v1/proposals`:** accepts a read-tier tool whose effect is
  `approval`, and answers as § What each effect does says, under the server
  capability `proposals.policy-settlement` (HCC-AREQ2).
- **`GET /api/v1/proposals`:** gains `?capability=`, `?context=` and
  `?settled_by=`.
- **`GET /api/v1/capabilities`** (APR-AREQ11): a connector entry also lists its
  `tools` (`{ extension, tool, tier }`) and `adapters`. It also gives its
  `level` (`top`, `connector` or `tool`), the set it is a member of
  (`memberOf`) and, for a set, its `members`. _(Spelling amended
  2026-12-01 to the contract's camelCase. Approved 2026-12-04 by ZK (slice 7
  amendments: the `memberOf` spelling).)_ With `?workspace=`
  its effective effect is given per tier, with `enforcement` (`credential` or
  `gateway`) for read-tier tools, and a set's entry gives its `exclude` and
  the members it has not admitted.
- **Workspace policy entries** keyed by a capability set (a top-level or
  connector capability) take `exclude` and `admitted` (§ Capability sets),
  through APR-AREQ11's `PUT`, `PATCH` and `preview`.
- **`POST /api/v1/sessions/{id}/connector-calls`:** the gateway's batched
  upload of its call log, at most once a minute, with the session's agent
  credential (§ What each effect does).
- **CLI:** `ah proposals list` and `show` show the capability, the context and
  who settled (`person`, `grant:<id>`, `policy:<id>@<revision>`). `list` gains
  `--capability`, `--context` and `--settled-by`.
- **The artifact** gains the rows "Capability", "Selected by", "Context",
  "Origin" and "Settled by". `## Decision` states a policy settlement as
  APR-AREQ9 words it. The first-line marker stays `ah-proposal v1`, because
  every addition is a row.
- **WebUI.** The capability policy table (APR-AREQ11) nests each top-level
  capability's connector capabilities, and each connector capability's tool
  capabilities, beneath it, with each set's exclusions and the members it has
  not admitted. It gives a connector
  capability one row per tier where its tiers' effects differ, and shows the
  `enforced at the gateway only` badge where credential withholding does not
  apply. Connector cards ([WebUI Surface](#webui-surface)) show each tool's
  capability and effect, and a `policy-blocked` adapter with the key that
  blocks it. The authority badge of item 2 shows the capability, with its
  bundle as the subtitle.

### Earlier rules: what stays and what becomes preset content

| Earlier rule (where)                                                                                                               | Under this section                                                                                                                                       |
| ---------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Only a `draft` connector capability can be granted to a session, and every other class always needs a person (2026-11-16)          | Removed, as APR-AREQ9 item 4 says. The organization cap and the workspace ceiling decide                                                                 |
| `read_only_tools` "run without human interruption" (Read-Only Default, item 1)                                                     | The content of `standard`'s `tier:read_only = unattended`; the tier itself fixes only the route                                                          |
| `write_gated_tools` are "structurally blocked from direct execution" (item 2)                                                      | **Stays a hard rule**                                                                                                                                    |
| Item 2's "Intercepted → Approval Proposal", decided by a person                                                                    | Every write-gated call is still held as a proposal; the policy decides who settles it                                                                    |
| `forbidden_tools` refused "regardless of role grants" (item 3), and unclassified tools fail closed                                 | **Stay hard rules**, with no admin override                                                                                                              |
| "Every QuickBooks read is therefore a decision of a person in the `spend.approve` chain" (§ Finance connector handlers)            | The content of `standard`'s `tier:write_gated = approval`. QuickBooks' lack of a session credential (option 4) **stays**                                 |
| WordPress.com reads held for `publication.approve` (option 2)                                                                      | Likewise. The lack of a session credential **stays**                                                                                                     |
| Decision N: a polling adapter's `tool` "must be one of the connector's `read_only_tools`"                                          | Amended: a tool whose capability is of class `read` (a write-gated one must be `idempotent`)                                                             |
| Decision P: publishing "needs `cms.publish.public`, which only a person can exercise"                                              | Preset content (every preset but `unattended-all`). Separate draft and publish capabilities **stay**                                                     |
| The stdio executor binds "the connector's `[[executor_credentials]]` … never its session `[[credentials]]`" (§ Approval Proposals) | Amended for read-tier calls only (open question 4, option (a))                                                                                           |
| A launch refuses a connector without a session only when it has write-gated tools (decision B, § The interceptor)                  | Amended: every connector, and the gateway itself, needs a session; a launch with none obtains one from the daemon (§ Every connector call has a session) |
| One spend envelope per role for every amount (decision R; [Organizational Context](Organizational-Context.md))                     | Amended: an envelope per capability with an amount, under the role's total (open question 3), and a person's own (open question 16)                      |

The Manager Agent's mandate (its `[manager] auto-answer` categories) is unrelated and unchanged: the
Manager never decides a proposal, and a policy-settled proposal is settled by
the server.

### Approved sentences this section changed

The approval of 2026-11-28 (operator, relayed by fm-mgr) applied these edits
to approved sentences of this document, each in place, with a note
"_(Amended 2026-11-28 by the capability model, approved by operator (relayed
by fm-mgr).)_" beside it:

- **[Read-Only Default](#read-only-default-vs-write-gated-tool-policies) items 1
  and 2.** "run without human interruption" became "run without a person under
  the `standard` preset". Item 2's bullet "It evaluates
  `OrgContext::escalation_chain(approval_category)`" now names the
  capability's chain. Applied.
- **[The interceptor](#the-interceptor)** (decision B; open questions 13 and
  17). "Both launch paths pass the launch's session id, when it has one, as
  `--session`; the gateway passes no workspace, so every proposal it holds is
  bound to that session ("Which workspace" below). A launch that would start a connector
  with write-gated tools without a session id is refused, and a gateway
  started without `--session` refuses every write-gated call with a tool error
  (nothing is held or run)." became "Both launch paths pass the launch's
  session id as `--session`; the gateway passes no workspace, so every
  proposal it holds is bound to that session ("Which workspace" below). A
  launch that would start any connector without a session id obtains one
  from the daemon, and is refused only when it cannot, and a gateway started
  without a non-blank `--session` refuses to start: it exits with an error
  naming the connector before it starts the connector's server." Applied.
- **[Manifest Validation Rules](#manifest-validation-rules).** The rule shape
  names `capability`, and `read_only_tools` entries are tables. Applied to
  the `read_only_tools` and `write_gated_tools` rows and to the item that
  named `approval_category`.
- **[Approval Proposals](#approval-proposals).** Applied there:
  - "Which workspace" (decision B; open questions 13 and 17). "A launch with no
    session id cannot hold a write-gated call at all, so both launch paths
    refuse to start a connector with write-gated tools without one (the
    gateway itself, run by hand without `--session`, refuses each write-gated
    call)." became "A launch with no session id has no session whose policy
    could decide a connector call, so both launch paths obtain one from the
    daemon before they start any connector, and refuse to start it when they
    cannot; the gateway itself, run by hand without `--session`, refuses to
    start."
  - "Its credentials" (open question 4). "binds the connector's
    `[[executor_credentials]]` from the server's vault, never its session
    `[[credentials]]`" became "binds, for a call of a write-gated tool, the
    connector's `[[executor_credentials]]` from the server's vault, never its
    session `[[credentials]]`, and for a call of a read-tier tool, its session
    `[[credentials]]`, never its `[[executor_credentials]]`".
  - `POST /api/v1/proposals` accepts a read-tier tool under `approval`, and
    gains the answers of § What each effect does: a new paragraph, "Held
    read-tier calls".
  - "Routing" (open question 3). "a person _covers_ it when their spend
    envelope does" became "a person _covers_ it when their spend envelope
    for the proposal's capability does", and "a role nobody holds yet covers
    it when its own `[spend]` envelope does" became "… when its own `[spend]`
    envelope for that capability does".
  - "Who may decide" (open question 3), which saas-m7b's work also changes.
    "approving a proposal with an amount also needs the person's own envelope
    to cover it" became "… the person's own envelope for the proposal's
    capability to cover it".
- **[Finance connector handlers](#finance-connector-handlers) and
  [Marketing and CRM connector handlers](#marketing-and-crm-connector-handlers).**
  "Every QuickBooks read is therefore a decision of a person" and its
  WordPress.com counterpart are qualified with "under the `standard` preset".
  Applied.
- **Decision N's polling rule.** This document states no sentence of it: the
  rule is the decision's record in M4 of the plan file, which gained the
  amendment note, and § The manifest rule states the amended rule.
- **Decision R** in [WebUI Surface](#webui-surface) (open question 3). "for a
  proposal with an amount, each route level's role and whether that role's
  per-request `[spend]` envelope covers the amount
  (`routing.levels[].role_covers`)" became "… whether that role's
  per-request envelope for the proposal's capability (its `[org.spend]` entry
  for the innermost key among the capability, its connector capability and
  its top-level capability, capped by its total, else its total) covers the
  amount". Applied.

It also applied these edits to approved sentences of other documents:

- **[Interactive-Login-Requests.md APR-AREQ7](Interactive-Login-Requests.md#apr-areq7-every-capability-has-an-effect-set-by-the-workspace-admin-statusapproved)**
  (open questions 1 and 15). Applied:
  - "The registry holds the step capabilities of APR-AREQ4 and the connector
    capabilities of […], which that document lists, with their tools and
    trigger operations." became "…, which that document lists or derives
    from the manifests of the connectors the server serves, with their tools
    and trigger operations."
  - The key row "`<capability>` | every operation of that capability" became
    "every operation of that capability, and of its members when it is a
    capability set".
  - Precedence rule 1, "the entry keyed by C, if it sets X;", became "the
    entry keyed by C, if it sets X, or else the entry of a capability set
    that contains C, found as Department-SaaS-Connectors.md § Capability sets
    says;".
  - "It may also carry `limits` […] and a `cancelWindowSeconds`." gained "An
    entry keyed by a capability set may also carry `exclude` and `admitted`."
- **[Interactive-Login-Requests.md APR-AREQ9](Interactive-Login-Requests.md#apr-areq9-how-the-policy-composes-with-the-other-layers-and-what-it-records-statusapproved)**.
  Applied:
  - Item 7 (open questions 1 and 15). "the chain for the capability, then its
    bundle category's, then `default`" became "the chain for the capability,
    then for each capability set that contains it (its connector capability,
    then its top-level capability), then its bundle category's, then
    `default`".
  - Item 5 (the ruling of 2026-11-28 on an organization cap keyed by a set).
    "A period cap counts the uses recorded on the entry, across all the
    workspace's sessions." gained "The period bound (`periodCap`) of an
    organization cap entry is a counter too: it counts the uses of every
    operation the cap entry caps, whichever workspace entry decides it,
    across all the workspace's sessions, and a step that would take it over
    the bound is outside the cap's limits."
  - The settlement record. "A use is recorded on that entry (time, request
    id, amount), which a period cap counts and a cancellation gives back."
    became "A use is recorded on that entry (time, request id, amount), and
    on each organization cap entry with a period bound that caps the step,
    which a period cap counts and a cancellation gives back."
- **[Organizational-Context.md § Escalation and spend-envelope consumption](Organizational-Context.md#escalation-and-spend-envelope-consumption)**
  (open questions 3 and 16). "`OrgContext::spend_envelope(person_id)`
  resolves a person's applicable monthly envelope from the roles they hold
  (the `[spend]` table is role-keyed), taking the **most permissive** envelope
  across those roles" became
  "`OrgContext::spend_envelope(person_id, capability)` resolves a person's
  applicable envelope for a capability from the roles they hold and their
  own `spend` (a role's envelope for the capability is its `[spend]` entry
  for the innermost key among the capability, its connector capability and
  its top-level capability, capped by its total, else its total, and the
  person's own `spend` is read the same way), taking the **most
  permissive** of those envelopes". Applied.
- **[CLI: `ah extensions connector-gateway`](CLI/proposals.md#ah-extensions-connector-gateway)**
  (decision B; open questions 13 and 17). "A gateway started without `--session`
  refuses every write-gated call with a tool error (nothing is held or run),
  and a launch that would start a connector with write-gated tools without a
  session is refused." became "The gateway refuses to start without a
  non-blank `--session`, and a launch that would start any connector without
  a session obtains one from the daemon, and is refused only when it
  cannot." The `--session` option's "Without it a write-gated
  call is refused, not held" became "Required: without it the gateway does
  not start". Applied.

### What M4, M5 and M6 implement

The generic layer is AQ11 of Agent-Driven Acquisition Gaps: the registry type,
`resolve_effect`, the policy record, presets, cap, limits, settlement and its
record, the cancel window and re-resolution, the routes, the CLI and the
Settings page. The connector work depends on it, and starts test-first on its
pure parts.

**Shared, built first in M5.**

- The connector entries of the registry and the `tier` attribute.
- The capability sets of reads, local calls and writes: deriving the
  connector and tool capabilities from the Extension store, `operation_capability`, finding a set's entry, and the
  entry fields `exclude` and `admitted` (§ Capability sets).
- The shared counter of an organization cap entry's period bound, with
  AQ11's limits (§ Capability sets).
- The manifest rules and the migration of all eleven built-in manifests.
- `select_capability`, and the invariant check.
- Policy settlement of `write_gated` calls in the proposal store, through
  AQ11's settlement.
- The answers of `POST /api/v1/proposals`.
- The gateway's copy of the effective policy, its read holding and `denied`
  filtering, and its call log with its batched upload.
- The session that every connector launch and every gateway needs, and the
  session a launch without one obtains from the daemon (§ Every connector
  call has a session).
- Held read-tier reads in the executor with the session credential.
- Credential withholding.
- The proposal CLI and artifact rows.
- Escalation and bundle resolution in `ah-org-context`, with grants to people
  and spend envelopes per capability, a role's and a person's own (§ Who may
  decide).

Verification includes:

- under `standard`, every existing gateway and proposal test passes unchanged;
- under `approve-all`, a Xero read is held and its approved receipt carries the
  records;
- under `unattended-reads`, a QuickBooks read returns its records inline, with
  `decision.kind = policy` and no QuickBooks credential in the session;
- under `denied`, a tool is hidden from `tools/list` and refused;
- a tightening during a cancel window returns the proposal to a person and
  sends nothing;
- a connector with no unattended read-tier tool launches with no session
  credential;
- with `"ledger.read" = "unattended"` and `ledger.read.quickbooks_accounting`
  excluded, a Xero read runs alone and a QuickBooks read is held;
- a connector installed after a family entry was written is not loosened by
  it until a person admits it, and is tightened by it at once;
- with `"cms.publish.public" = "unattended"` and
  `cms.publish.public.cms_social_publisher.webflow_items_publish` excluded
  from `cms.publish.public.cms_social_publisher`, a WordPress.com
  publication is settled by the policy and a Webflow one is held;
- with `"docs.suggest" = "unattended"` and no `docs.suggest.legal` entry, a
  Google Docs reply under a legal folder is held under `standard`;
- the period cap of an entry keyed by a set counts the uses of all the
  members it decides together;
- an organization cap entry keyed by a set, with a period bound, counts the
  uses of all its members together, those with workspace entries of their
  own included, and a step that would go over it is held for a person;
- while the server has no trusted option values, a Google Docs reply under
  `standard` with no entries is routed to `legal.approve`, and with only
  `"docs.suggest.legal" = "unattended"` to `publication.approve`;
- a person whose own `spend` covers an amount, and whose roles' envelopes do
  not, may approve it, and a person with neither may not;
- a launch of any connector without a session id obtains from the daemon a
  session the server holds with its workspace, and passes it to the
  gateway, which reads that session's effective policy; with no daemon
  answering, or a daemon error, it is refused, naming the connector, and
  starts nothing;
- a gateway without `--session` is refused, and nothing is forwarded;
- a workspace policy whose `"cms.draft.create" = "unattended"` entry was
  written before `admitted` existed still lets each existing draft tool run
  without a person after the first start, the audit trail records the fill
  once, and a draft tool added afterwards is not admitted.

**M4 (finance).**

- The read capabilities of Stripe (`payments.read`), QuickBooks and Xero
  (`ledger.read`) and Mercury/Brex (`treasury.read`) in their manifests.
- **Spec Changes entry: `quickbooks.purchases.list`** (operator, 2026-11-27
  (relayed by fm-mgr), open question 8, option (a)). A QuickBooks read that
  takes a cursor: `updated_since`, an RFC 3339 time, and an optional account
  filter, a QuickBooks account id. It returns the purchases changed after
  `updated_since`, with the latest change time among them as the next
  cursor. Its rule is a `write_gated_tools` rule with
  `capability = "ledger.read"`, `idempotent = true` and
  `artifact_dir = "departments/finance/inbox/quickbooks/reads"`, so it runs
  only through the executor with `qbo-write-oauth`, as the other six
  QuickBooks reads do. M4 specifies its request and result in § Finance
  connector handlers.
- **Spec Changes entry: `quickbooks.invoices.create` takes `total_usd`**
  (open question 9, option (a)), checked against its lines, and its rule
  names `amount_field = "$.total_usd"`. `ledger.categorize` is classed
  `record` in the registry.
- The QuickBooks poll, once GW8 exists: a `polling` adapter naming
  `quickbooks.purchases.list`, with `updated_since` from GW8's durable cursor
  and the account from an option. Its test checks that under `unattended` it
  runs with no session and no person through the executor and advances the
  cursor, and under `approval` it holds one proposal per occurrence and
  coalesces misfires.
- The Mercury/Brex polls, and the Stripe, Intuit and Xero webhooks, also wait
  on GW8.

**M5 (marketing, decision P).**

- The three draft tools enter the write tier (`cms.draft.create`,
  `email.draft.create`). They are `approval` under `standard` and `unattended`
  from `unattended-drafts` on.
- The WordPress.com read (`cms.read`, already on the executor route under
  option 2) is settled by the policy and answered inline when its effect is
  `unattended`, with the session still holding no WordPress.com credential.
- The read capabilities of HubSpot (`crm.read`, `email.read`), Salesforce
  (`crm.read`), GA4/GSC (`analytics.read`), Webflow (`cms.read`), X and LinkedIn
  (`social.read`), and the local `cms.preview`.
- The CTR and engagement polls and the HubSpot webhook, once GW8 exists.

M5's first Verification entry becomes: a draft is held under `standard`,
settled by the policy under `unattended-drafts` after its cancel window, and
decided by a holder of `cms.draft.create` otherwise. A person whose roles grant
only a drafting bundle cannot approve `wordpress.posts.publish`.

**M6 (legal and knowledge, decision O, and the WebUI).**

- The eight O tools enter the write tier with the capabilities above,
  `gdocs.suggestions.create` only once its request is settled (next item).
  _(M6 S0c amendment, agent-proposed, `approval: pending`: its request is
  specified, and the operator's answer adds a ninth tool,
  `gdocs.documents.edit` under `docs.edit`, escalated to `docs.edit.legal`
  on `$.folder_ids` in `legal_folder_ids`, which takes `folder_ids` and is
  walked in the same way.)_
  `gdocs.suggestions.create` and `gdocs.comments.reply` (`docs.suggest`,
  escalated to `docs.suggest.legal` on `$.folder_ids` in `legal_folder_ids`)
  take `folder_ids`, the document's ancestor folders up to its drive's root,
  and the connector walks the ancestors and refuses a call whose list
  differs or does not end at a root (open question 6, § The manifest rule).
- The three legal connectors gain a write-gated mode. A credentialed
  write-gated connector launches only where its credential is brokered
  (decision C as M7d left it). `gdocs.suggestions.create` still has no request
  to send (M6's Outstanding Tasks), whatever its capability, so it stays in
  no tier until the operator answers "What `gdocs.suggestions.create`
  sends" in § Legal and knowledge connector handlers, which specifies the
  other seven tools' requests, results and executor credentials (M6,
  agent-proposed, pending). _(M6 S0c amendment, agent-proposed,
  `approval: pending`: that subsection now specifies
  `gdocs.suggestions.create` and `gdocs.documents.edit`, and both stay in
  no tier until their write functions are built.)_
- The reads `docs.read` (under `legal.approve`), `knowledge.read` (under
  `publication.approve`) and `contracts.read`, and the local
  `contracts.diff`. `docs.suggest` and `knowledge.write` are under
  `publication.approve` (open question 2). No `docs.read.legal`.
- The Notion poll, the Drive intake trigger (it needs a change read tool) and
  the DocuSign and PandaDoc webhooks, once GW8 exists.
- The connector columns and badges of the WebUI.

### Open questions for the operator

The operator's answers of 2026-11-24 settled the default preset, the
contexts, the cancel windows, held proposals after a loosening, the
per-workspace record, the gateway's freshness, the read-only CLI, which
loosening changes need the APR-AREQ6 confirmation, provider-scoped limits, and
webhooks under `approve-all` (APR-AREQ8 holds their dispatch).

**Answered 2026-11-27 and 2026-11-28** (operator, 2026-11-27 (relayed by
fm-mgr), for 1 to 14; operator, 2026-11-28 (relayed by fm-mgr), for 15 to
18). The answers settle choices inside this section. The operator approved
the section as a whole on 2026-11-28, once the four rulings of that day
(below) were folded in.

1. Read granularity: a directive, not an option. Family capabilities are sets
   of connector capabilities, which are sets of tool capabilities, and the
   admin can exclude members at each level. § Capability sets.
2. Bundles: as proposed. `docs.read` under `legal.approve`; `docs.suggest`,
   `knowledge.read` and `knowledge.write` under `publication.approve`; no
   `docs.read.legal` in M6. § The connector entries of the registry,
   "Bundles".
3. Envelopes for people: one per capability with an amount, under the role's
   total. § Who may decide, "Spend envelopes".
4. The credential of a held or polled read: (a), the session `[[credentials]]`
   for a read-tier call. § What each effect does; § Triggers.
5. What binds the read policy: (b), the gateway, plus withholding the session
   credential when no read-tier tool is `unattended`. § What each effect
   does, "Credential withholding".
6. Nested legal folders: an ancestor walk. § The manifest rule, item 2;
   § Legal and knowledge connector handlers, `gdocs.comments.reply`.
7. Collecting the call log: (b), at session end plus a batched upload at most
   once a minute. § What each effect does, "Where a read run inside the
   session is recorded".
8. The QuickBooks poll's tool: (a), `quickbooks.purchases.list`, a
   write-gated, idempotent `ledger.read` with a cursor, in M4. § What M4, M5
   and M6 implement.
9. Spend capabilities without an amount: (a), `total_usd` on
   `quickbooks.invoices.create`, and `ledger.categorize` classed `record`.
   § The connector entries of the registry, "Write capabilities".
10. Xero drafts: `draft`. § The connector entries of the registry.
11. Read capability names: `ledger.read` and `cms.read` confirmed, as family
    names. § The connector entries of the registry.
12. Grants to people: yes, in addition to roles. § Who may decide, "Grants to
    people".
13. A gateway without a session: a defect. § Every connector call has a
    session.
14. The bundle of an escalated held call: (c), the strictest candidate's.
    On a tie, the condition's: the first `escalate` capability among the
    tied candidates, and the rule's own only when none is among them
    (operator, 2026-11-28 (relayed by fm-mgr), option (ii)). § The manifest
    rule, "The bundle such a call routes to".
15. Capability sets for writes: (b), every write capability gets connector
    and tool levels, with the same exclusions and admissions; operator,
    2026-11-28 (relayed by fm-mgr). § Capability sets.
16. An envelope for a person: (b), a `[[org.people]]` entry may carry
    `spend`, and the person's envelope is the most permissive of their roles'
    and their own; operator, 2026-11-28 (relayed by fm-mgr). § Who may
    decide, "Grants to people".
17. A plain launch outside the daemon: (a), it obtains a session from the
    daemon, and is refused only when no daemon answers or the daemon
    registers none. The daemon registers a full server session in the
    launch's workspace (operator, 2026-11-28 (relayed by fm-mgr), option
    (i)). § Every connector call has a session.

18. Set entries written before `admitted` existed: (a), the upgrade fills
    each one's `admitted` with its set's current members; operator,
    2026-11-28 (relayed by fm-mgr). § Capability sets, "Entries written
    before `admitted` existed".

**Rulings of 2026-11-28** (operator, 2026-11-28 (relayed by fm-mgr)). The
operator approved the section once these were folded in:

- (a) An excluded member: (i), as written. It takes its own entry, otherwise
  the shorthands, `*`, the preset and `approval`, and may end up looser than
  the set it was excluded from. § Capability sets, "How a set's entry
  applies".
- (b) The tie of question 14: (ii), the condition's capability.
  § The manifest rule, "The bundle such a call routes to".
- (c) An organization cap keyed by a set: (ii), one counter of its period
  bound over every member. § Capability sets, "How this composes with the
  generic layer".
- (d) Question 17's session: (i), the daemon registers a full server session
  with a workspace. § Every connector call has a session.

**Open.** None.

### Inconsistencies found in the existing specs and manifests

1. **The 2026-11-16 rule shape dropped `idempotent`**, which
   [Manifest Validation Rules](#manifest-validation-rules) and the QuickBooks
   and WordPress.com rules use. Restored above.
2. **A stale M7e dependency** in the 2026-11-16 text ("a granted draft runs
   only once M7e can execute one"). M7e is completed. Removed above.
3. **`POST /api/v1/proposals` answers `422` for anything that is not a
   write-gated tool** ([REST: Proposals](REST-Service/API.md#proposals-write-gated-connector-tool-calls)),
   which must change for held read-tier reads.
4. **The Intuit webhook has nowhere to declare its verifier.** Decision L's
   adapter `credential` names a `[[credentials]]` entry.
   `quickbooks-accounting` declares none (option 4), and a `[[credentials]]`
   entry is the session's, which decision L says the verifier must never be.
5. **The catalog names reads no tool provides**: QuickBooks "uncategorized
   bank feed items", Xero "bank rule match proposals" and "tax summary
   reports". There is also no read that takes a cursor for the Salesforce CDC
   and Drive triggers. M4 adds one for QuickBooks (open question 8).
6. **The engagement poll's `+2h`, `+24h`, `+7d`** are offsets from a
   publication, which decision N's recurrence does not express.
7. **The example manifest** (§ Extension Manifest Schema) declares a Stripe
   `[[trigger_adapters]]` entry and a shorter read list. The packaged
   `stripe-finance` declares no adapter and ten reads.
8. **Two session credentials can write:** `sf-oauth` (`api`), filed, and
   HubSpot's `content`, not yet checked.
9. **The catalog's legal column** still reads "`legal.approve` /
   `publication.approve`" for every write. It stays until the M6 change
   replaces it.

## Drop-In Gated Executors

> **Status:** ✓ Approved 2026-12-01 as a revision of this specification.
> _Approved 2026-12-01 by ZK (drop-in package)._ Nothing here is built. It rests on the operator's
> design directive of 2026-12-01, which this section paraphrases: agents know
> the existing APIs, protocols and command-line tools of the services they
> work with, and know nothing of a custom gated executor, so the design
> should rely on drop-in replacements of those APIs and tools that add the
> gate-keeping before the request reaches the original; the system must be
> extensible to new services; such gated executors must be distributable as
> Agent Harbor Extensions; and wrapping an upstream MCP server is acceptable,
> though an agent may still reach for CLI tools, so a drop-in replacement is
> always desirable when its development cost is not too high.
> Vendor and tool names in this section (Stripe, `gh`, `curl`, AWS) are
> examples of the kinds of service and client it covers, not a list of
> supported products.
> The plan is milestones M9 to M16 in the
> [plan file](../milestones/2026-10-22-Department-SaaS-Connectors.milestones.org).

### Why: the agent already knows the vendor's surface

Today an agent sees a connector only as custom MCP tools (`stripe.refunds.create`)
served by [`ah-mcp-connector`](#the-connector-server-ah-mcp-connector), and the
consent gate is the stdio [gateway](#the-interceptor) in front of that server.
A model has seen the vendor's real HTTP API, SDK and command-line tool many
times and has never seen these tool names. Given only the custom tools it
reaches for `curl`, the SDK or the CLI instead, which today find no
credential and fail. The fix is not to teach the agent a new surface but to
put the gate where the vendor's own surface already passes.

Four surfaces, in order of preference (a drop-in replacement is always
desirable when its cost is not too high):

| #   | Surface                  | What the agent runs                                                  | Where the gate sits                              |
| --- | ------------------------ | -------------------------------------------------------------------- | ------------------------------------------------ |
| 1   | **HTTP gate**            | the vendor's real SDK, `curl` or CLI, against the vendor's real host | the session's egress broker, outside the sandbox |
| 2   | **CLI drop-in**          | the vendor's real CLI under surface 1, or a same-named shim          | surface 1; or a gate service the shim calls      |
| 3   | **Wrapped upstream MCP** | the vendor's own MCP server, under its own tool names                | the connector gateway, with a tool map           |
| 4   | Custom MCP connector     | custom tools of `ah-mcp-connector` (today's built-in connectors)     | the connector gateway (unchanged)                |

One Extension may ship several surfaces for the same service. They share the
operation names and the tiers of its `[connector_policy]`, so a refund is
held the same way whether the agent used the SDK, the CLI or an MCP tool.

**The centre is dynamic approval.** Every surface exists to do one thing that a
vendor's credentials rarely can: let a person approve **on demand**, while the agent
waits, and then let the approved thing happen. It comes in two granularities. An
**access request** (as `ah agent request-sudo` asks for a privileged command) widens
the credential the agent's stock tool uses, for a time, and the agent then works with
no per-call gate. A **held request** (the `428` exchange) is one individual action,
approved on demand and run once, for what no scope can express: a payment, a send, a
deletion. Both are decided by an operator, in structured terms, and neither needs the
agent to learn anything but "ask, then retry"; see
[Credential strategy and dynamic gating](#credential-strategy-and-dynamic-gating).

### What is reused, and what is new

Reused unchanged, because every surface reduces a request to the same
**gated call**, `(connector, operation, arguments)`, where the operation is a
tool name of the connector's `[connector_policy]`:

| Existing machinery                                                                                                             | Reused as                                                                              |
| ------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------- |
| The three tiers and "a tool no tier lists fails closed" ([Read-Only Default](#read-only-default-vs-write-gated-tool-policies)) | every surface's classification result; an operation no tier lists is refused           |
| Capabilities, tiers and effects ([Capabilities and Grant Bundles](#capabilities-and-grant-bundles-for-connector-tool-calls))   | selection, effect (`unattended`, `approval`, `denied`), limits, windows and settlement |
| Proposals and the proposal store ([Approval Proposals](#approval-proposals))                                                   | the held call, routing, decisions, claims, the effect log and the receipt              |
| `[[executor_credentials]]` and the call's broker (M7e)                                                                         | the credential an approved call runs with, never the session's                         |
| The [destination lock](#destination-lock)                                                                                      | every request, held or forwarded, still reaches only the connector's exact hosts       |
| `shield_patterns` ([Outbound Secret Shielding](#outbound-secret-shielding-for-department-data))                                | unchanged: they run in the session's LLM proxy                                         |

New in this section: the **gate stage** in the egress broker (surface 1), the
**route, command and tool maps** a manifest carries, the **replayable call**
a proposal records beside its arguments, two new **executor dispatches**
(`http-replay` and `cli-exec`) beside the stdio one, the **shim** and its
installation, the wrapped-server rules, and the manifest rules that let a
third party ship all of it as an Extension.

### The gated call, common to every surface

1. **Classification maps a request to an operation name.** Each surface has
   its own map (below), and the map only names the operation. The operation's
   tier lives in `[connector_policy]` as today (`read_only_tools`,
   `write_gated_tools`, `forbidden_tools`), so the amount field, the approval
   category, the artifact directory and the capability registry entries are
   declared once, whichever surface reaches the operation.
2. **Arguments are normalized to one JSON object** so `amount_field` (a field
   path of the restricted form) and the proposal artifact work as they do for
   an MCP call. HTTP: `{"path": {...captured segments}, "query": {...}, "body":
<decoded body>}`; CLI: `{"args": {...parsed flags}, "positional": [...]}`;
   MCP: the tool's `arguments`. A body is decoded as declared (`json`, or
   `form` with the bracketed nesting of `application/x-www-form-urlencoded`,
   which some vendors use); a body that does not decode as declared, is not
   UTF-8 or starts with a byte-order mark is refused. **The request that is
   classified is the request that is sent.** A duplicate key in a JSON object, a
   repeated key of a form (outside the declared `[]` array notation) and a
   repeated query parameter are refused, because two parsers could read them
   differently; and what the broker forwards or replays is its own canonical
   re-serialization of the decoded value (the rule the
   [interceptor](#the-interceptor) states for MCP messages), with the
   normalized path that matched, never the client's bytes. The one exception
   is a `multipart` body, which is classified by its route alone (it supplies
   no `amount_field`) and forwarded as received. The amount is read after
   decoding and must be a JSON number (a form value, a decimal string of ASCII
   digits); a missing or non-numeric amount refuses the call, as for an MCP
   call. The existing `amount_field` is in USD; a rule may state its amount in the vendor's
   form with `amount = { unit, currency | currency_field, minor_exponent }`, and the
   server turns it into ISO 4217 minor units as [Amounts in minor units and other
   currencies](#amounts-in-minor-units-and-other-currencies) says (decision DI6).
3. **The decision is the gateway's, applied by the broker.** The gate evaluates
   `evaluate_connector_tool`, then asks the server to hold or settle the call exactly as the gateway
   does (`POST /api/v1/proposals`), and acts on the answer:

   | Server answer (the `AH-Api-Revision` capability `proposals.policy-settlement`) | HTTP gate                                   | CLI shim                             | Wrapped MCP                            |
   | ------------------------------------------------------------------------------ | ------------------------------------------- | ------------------------------------ | -------------------------------------- |
   | forward (a `read_only` call under `unattended`)                                | forwards with the session's read credential | runs the real CLI as the read runner | forwards to the upstream server        |
   | `proposal_queued`                                                              | the pending response, below                 | the pending message, exit 75         | the `proposal_queued` result, as today |
   | `proposal_executed`                                                            | the vendor's own recorded response          | the recorded stdout, stderr and exit | the tool's own result                  |
   | `proposal_executing`, `proposal_scheduled`                                     | the pending response with `runs_at`         | the pending message                  | the result as today                    |
   | refused (forbidden, unclassified, `denied`)                                    | `403`, the refusal id                       | exit 77, the refusal id              | an MCP tool error                      |

4. **Credential custody is the enforcement, not the network.** A session holds
   only placeholders (`ah_broker_ref:<service>:<name>`), never a secret. A
   request that goes around the gate, by another client or another route,
   carries a placeholder the vendor rejects. So the gate can be a cooperative
   proxy and still be a boundary, as it is for the MCP route today
   ([Delivered by M2](#delivered-by-m2-and-what-is-not), item 2). The gate in
   the broker is stronger than the stdio gateway on one point: the gateway is
   the agent's own child process and a compromised agent can start the
   connector's server without it, while the broker runs in the launcher,
   outside the sandbox. It is still in the launcher's uid; M8 moves only a
   third-party session's approved calls out of it.

### Surface 1: the HTTP gate

**Reaching it.** The agent, or its tool subprocesses, call the vendor's real
host with the vendor's real client, through the session's broker (decision
DI2). On a trusted-local session the launch gives the agent `HTTPS_PROXY` with
a **gate listener's** proxy secret, the session CA through the variables
clients read (`SSL_CERT_FILE`, `NODE_EXTRA_CA_CERTS`, `CURL_CA_BUNDLE`,
`REQUESTS_CA_BUNDLE`), and each credential's placeholder in the variable the
vendor's client reads through `inject_as`, which the manifest already declares.
Today only the connector servers get the proxy and the agent does not
([Delivered by M2](#delivered-by-m2-and-what-is-not), item 1); this section
gives it to the agent. A sandbox that has the egress
firewall of [Extensions § Network egress](Extensions.md#network-egress-for-third-party-extensions)
reaches the gated hosts by **resolver steering** (below) instead, so that no
client needs a proxy setting, and it is given neither `HTTPS_PROXY` nor the
gate listener's secret. _Approved 2026-12-01 by ZK (DI2)._ A `CONNECT` to a host no connector binds is
blind-tunnelled, never inspected and never given a credential, when the
launch's sandbox leaves the network open (a trusted-local launch with no
egress firewall); where the sandbox restricts the network, the listener
refuses it, as it refuses every unbound host today, so it cannot be a way
around the sandbox's own allowlist.

A broker has three roles, and only the first applies the gate stage:

| Listener                                      | Used by                                              | Gate stage                                                                                                            |
| --------------------------------------------- | ---------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------- |
| the **gate listener** (new, its own secret)   | the agent and its tool processes; the in-netns relay | applies the route map: forward a read, hold a write, refuse the rest                                                  |
| the connector servers' listener (today's)     | the connector's and wrapped server's HTTP            | none: the MCP gateway has already classified the call, and the connector's own requests are not the agent's           |
| a call's broker (M7e, `http-replay`, runners) | an approved call; the mode-S read runner             | none for an approved call (it is the approved path); the read runner's broker forwards only routes of read operations |

Under the proxy environment the gate listener's secret is given to the agent
and to no connector server (under steering, to the relay alone), so a
connector server cannot use it to reach the gate stage. **The agent must not
be able to use the connector servers' listener to skip the gate stage**, which
needs the connector servers' own secret out of the agent's reach: a connector
server starts non-dumpable, with no readable `environ`, and receives the secret
on an inherited descriptor rather than in `HTTPS_PROXY`'s environment value. Today
the secret is in that environment and a same-uid agent can read it (the issue
recorded in internal issue record),
so the gate's boundary depends on fixing it, and M10 does. The two listeners have
two secrets and two ports, and the launch names both to the sandbox.

**Third-party sessions.** A `third_party_no_store` session gets no proxy, no CA,
no placeholder and no gate listener, because the session holds no connector
credential at all ([Delivered by M2](#delivered-by-m2-and-what-is-not), item 3
and the M8 lift conditions): surface 1 and the shim's gate service are refused
there, and a gated service is reached only as the held calls the gateway sends.
In every session of that class a `[AH_TKN_<12 hex>]` token in the arguments of a
call (a path, a query, a body, an `argv` word) refuses it, as the gateway
refuses it for an MCP call.

**Resolver steering** (restricted Linux sessions; _Approved 2026-12-01 by ZK (DI2)._ The relay design below is approved 2026-12-01 by ZK (drop-in package)). A
session whose sandbox runs the filtering resolver and the
deny-by-default ruleset of
[Extensions § Network egress](Extensions.md#network-egress-for-third-party-extensions)
reaches a gated host without any proxy setting:

1. **The resolver answers a gated host with the netns's own loopback address**
   (and still `NXDOMAIN` for every other name outside the allowlist). It
   answers `AAAA` and `HTTPS`/`SVCB` queries for a gated host with an empty
   answer (no data), because the latter carry address hints and ECH keys, and a
   gated host never enters the allowed-IP set, even when the same name is also
   an MCP host of the session. UDP port 443 is not served, so a client that
   speaks only HTTP/3 fails closed. The gated hosts are those of the session's
   gated connectors' `allowed_egress_hosts`; the session CA is installed in the
   trust variables as above, and the placeholder in the vendor's variable.
2. **An in-netns relay** (`ah-gate-relay`) listens on that loopback address,
   port 443. **The launcher spawns it** in the host's user and process
   namespaces and moves it into the sandbox's network namespace only, never
   from the sandbox's child, and it binds before the agent starts, so the agent
   cannot take the port first. For each connection it reads the TLS ClientHello's
   server name (and nothing else of it; a hello split across records is
   reassembled up to 16 KiB, under a read deadline and a cap on concurrent
   connections), normalizes the name by the rules of the
   [destination lock](#destination-lock), opens a connection to the session's
   broker at the uplink's host address and the gate listener's port, sends
   `CONNECT <server name>:443` with the **gate listener's proxy secret**, and,
   on a `200`, replays the bytes it buffered and splices; any other status
   closes the connection. A connection with no server name, an IP-literal
   name, a name that is not a gated host (an encrypted or cover server name
   included) or a hello that does not parse is closed. The relay terminates no
   TLS, so the broker alone presents the session CA's leaf and applies the
   tunnel gate, the destination lock (which also refuses a request whose `Host`
   names another host than the server name) and the gate stage, as for a proxied
   client.
3. **The secret never enters the agent's reach.** The launcher passes it to the
   relay on an inherited descriptor, never in an argument or the environment.
   The relay is a process of the host's namespaces, which the agent cannot
   signal, trace or read, and the sandbox's seccomp profile denies `ptrace`.
   So an agent in a steered session cannot send the broker a request outside
   the relay.
4. **The ruleset admits the relay's uplink and not the agent's.** The relay
   marks its uplink socket (`SO_MARK`), and the rule that admits the uplink
   host address for the named ports accepts only marked packets; the agent has
   no `CAP_NET_ADMIN` and cannot set the mark, the pattern the resolver's own
   upstream already uses. No address of a gated host is added to the
   allowed-IP set, so a request to such a host's real address, by IP, is
   dropped as any other. A network namespace with no uplink leaves the gated
   hosts unreachable, which fails closed.
5. **The relay's life is the session's.** A relay that cannot start, or is not
   ready, aborts the launch, as the resolver does; a relay that dies before the
   session ends aborts the session. The agent has no other path to a gated
   host, so a dead relay is a closed gate, not an open one.

A client that cannot use a proxy and a CA bundle (certificate pinning, a
vendor client with its own trust store, gRPC over HTTP/2: the broker
negotiates HTTP/1.1 only) cannot reach a gated host, and fails closed rather
than around the gate, with or without steering. A vendor whose SDK signs
requests with the secret (a request-signing scheme such as AWS Signature
Version 4) cannot use a placeholder at all and is out of scope for this
surface. macOS has no per-host egress primitive (the restricted posture
clamps the network off and admits the broker's loopback port), so there the
proxy environment is the only mechanism; Windows is not supported.

**The route map.** An Extension lists the routes of each gated host. A request is
matched on the validated `CONNECT` host, then:

| Field             | Meaning                                                                                                                                                                                                                                                                                                       |
| ----------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `host`            | One exact host of `allowed_egress_hosts`; no wildcard.                                                                                                                                                                                                                                                        |
| `method`          | One method or a list.                                                                                                                                                                                                                                                                                         |
| `path`            | A pattern: literal segments, `{name}` (one segment, captured), `*` (one segment), `**` (rest, last only).                                                                                                                                                                                                     |
| `query`           | Optional: parameters that must be present, or equal a value, to select this route.                                                                                                                                                                                                                            |
| `body_format`     | `json`, `form`, `multipart` or `none`; how `arguments.body` is built.                                                                                                                                                                                                                                         |
| `body_match`      | Optional JSON pointers and values that select among routes sharing a path (a JSON-RPC style `method` member).                                                                                                                                                                                                 |
| `read_via_post`   | Optional, default false: allows a non-safe method on a `read_only` operation (rule 4 below).                                                                                                                                                                                                                  |
| `graphql`         | Optional, default false: the route is a GraphQL endpoint (below).                                                                                                                                                                                                                                             |
| `failure_when`    | Optional: a JSON pointer whose presence in a `2xx` answer makes it a failed effect (GraphQL `/errors`).                                                                                                                                                                                                       |
| `operation`       | The operation name this route is.                                                                                                                                                                                                                                                                             |
| `action`          | The service's **own** name for what this route does (`refunds.create`), as the [Negotiated Access Standard](Negotiated-Access-Standard.md#the-scope-entry) lists it in a scope entry. Required once a service takes Path B.                                                                                   |
| `risk`            | The route's required [risk tag](Negotiated-Access-Standard.md#the-risk-tag): `read`, `write`, `money`, `send`, `publish`, `delete` or `admin`. Required on every route of a service that takes Path B; a missing or unknown tag is a manifest error. Policy and the approval screen key on it (decision NS4). |
| `resource`        | A template over the path captures, the query and the body (`customer:{customer}`) naming the resource the request touches; compared with the credential's scope entries.                                                                                                                                      |
| `idempotency`     | Optional: the header the vendor honours and its value, `"{proposal_id}"` by default (for example `Idempotency-Key`).                                                                                                                                                                                          |
| `forward_headers` | Header names kept in the replay besides `Content-Type` and `Accept` (a vendor's version header).                                                                                                                                                                                                              |
| `pending`         | Optional: the vendor-shaped body of the pending response (below).                                                                                                                                                                                                                                             |

The most specific route wins (a literal beats `{name}`, which beats `*`, which
beats `**`); two routes of the same specificity that can match one request are
a manifest error, found at load, never at request time. Two routes that can
match one request and are more specific in different segments (`/{a}/x` and
`/y/{b}`) have no winner and are the same error (agent-proposed). A route with a
`body_match` declares a `body_format` of `json` or `form`: a `multipart` body is
read differently by the gate and the vendor, and a route with no body has no
member to match (agent-proposed).

**Resource templates** (agent-proposed). In a `resource` template, `{name}` is a
path capture, `{query.x}` is the query parameter `x` and `{body.x}` is the member
`x` of the request body; a name that is none of these is a manifest error on a
route, and a template that is not well formed (an unclosed or empty `{}`) is a
manifest error on every table. A
`{body.x}` template on a `multipart` route is refused (rule 9).

**Path B is entered by the map** (agent-proposed). A service takes Path B when any
entry of its maps carries `action` or `risk`. From then on every entry needs both
(rule 8), so a half-converted map is a manifest error, not a silent mix of paths.

**Fail-closed rules** (each refusal is a local `403`, with an
`ah-connector-broker-refusal` id and no body from the vendor, as the broker
already answers its refusals):

1. **Unmapped.** A request on a gated host that no route matches is refused
   (`gate_unmapped_route`), whatever its method. A mapped operation that no
   tier lists is unclassified and refused too.
2. **Normalization.** The path is normalized once (RFC 3986 section 6): a dot
   segment, a `%2e`, an encoded slash or backslash, a NUL, a double slash or an
   invalid percent-encoding in the raw path is refused, never repaired and
   then matched. Matching is case-sensitive on the path.
3. **Framing and headers.** The request is parsed strictly: a request with
   both `Transfer-Encoding` and `Content-Length`, a duplicate `Content-Length`,
   a `Transfer-Encoding` other than a lone `chunked`, an obsolete line fold, a
   bare line feed, whitespace before a header's colon, an `Upgrade`
   (WebSocket) or a `Content-Encoding` on a body is refused. `Expect:
100-continue` is answered by the broker after classification, so a held
   request's body is never sent upstream. Any header whose name contains
   `method`, and a `_method` parameter, is refused unless a route declares it.
   A body on a `GET`, `HEAD` or `DELETE` is refused unless the route declares a
   `body_format`, and `HEAD` matches only a route that lists it. What reaches
   the vendor is an allowlist: the credential's declared header, `Content-Type`,
   `Accept`, `Accept-Language`, `User-Agent`, the route's `forward_headers` and
   headers the broker frames itself, for a forwarded read as well as a replay.
4. **A read must be safe.** A route that maps a method other than `GET`,
   `HEAD` or `OPTIONS` to a `read_only` operation is a manifest error unless
   it states `read_via_post = true` (a search endpoint, a GraphQL query), and
   the Marketplace's audit view marks it ([Distributing](#distributing-gated-executors-as-extensions)).
5. **Bodies.** A write is classified only after the broker has buffered the
   whole body, decoded, at most 256 KiB (the proposal limit, which applies to
   the decoded body here and to the normalized `arguments` in the artifact); a larger one is refused
   (`gate_body_too_large`). A route with `body_format = "multipart"` is held with its
   parts' names, types and digests in the artifact, and its raw bytes in the
   replay, under the same limit. Chunked bodies are de-chunked by the
   broker, which then sends its own framing, as it does today.

**Closed maps.** A route that carries a `resource` template also declares every query
parameter, body member and header through which the service selects a resource; a request
with an undeclared one is refused. A resource named twice (the path and the body) must
agree. A template that resolves to nothing is in no scope; one that resolves to several
resources is in scope only if every one is. Resources are named by immutable identifiers
where the service has them. A GraphQL document or a batch is in scope only if every root
field or item is inside an `allow` entry, and a resource-scoped entry matches a GraphQL
field only if its map entry is marked `closed` (its result cannot reach another resource).
A request no route matches is refused as unmapped (`gate_unmapped_route`), with no hint
to request access, because more scope cannot fix it.

**GraphQL.** A GraphQL endpoint is one path, so the route map names it
`graphql = true` and a second table maps root fields:

```toml
[[gate_graphql]]
host = "api.example.com"
path = "/graphql"
fields = [
  { type = "query",    field = "invoices",      operation = "example.invoices.list" },
  { type = "mutation", field = "refundCreate",  operation = "example.refunds.create" },
]
```

The gate parses the document with a real GraphQL parser, selects the operation
the request names (`operationName`; a document with several operations and
no name is refused), expands fragments, ignores aliases, and takes the **root
fields of that operation**. Every root field must be mapped, else the request
is refused. The request's tier is the strictest tier among its root fields, and a
request with several root fields is held as one proposal (its arguments an
array in field order) only when none of its operations declares an
`amount_field`; otherwise it is refused, and the agent sends the fields
separately. A
subscription, an unknown directive, an introspection field the table does not
map, a batch array of operations and a persisted-query request whose hash the
table does not list (`persisted = [{ sha256 = "...", operation = "..." }]`, which on a Path B
service also carries `action` and `risk`, agent-proposed) are
refused. The arguments are the field's arguments with the variables resolved
and inline literals taken as written, so an `amount_field` reads the value the
vendor will see. A `200` answer whose body has an `errors` member is a failed
effect (`failure_when = "/errors"`).

**Batch endpoints.** A route that carries several operations in one request (a
JSON array of calls, a `/batch` endpoint, a JSON-RPC batch) is refused unless the
manifest declares `[[gate_batches]]`: `items` (a JSONPath to the array), the
`item_route` each element is classified by (agent-proposed: three JSON pointers
into the element, `method`, `path` and `body`, defaulting to `/method`, `/path`
and `/body`), and `max_items` (at most 100). The
request's tier is the strictest among its items, it is held as one proposal
that lists them (refused when more than one item's operation declares an
`amount_field`), and the replay sends the canonical re-serialization. A
multipart batch is refused in this revision.

**What a held write returns to the waiting client** (decision DI1). A
request the server holds is not forwarded, and the client gets, at once:

- status `428 Precondition Required` (RFC 6585: the server requires the
  request to be conditional; here, on approval), not a `2xx`, which an
  SDK would treat as a success and the agent would report as done, and not a
  `5xx` or `429`, which SDKs retry with backoff;
- headers `Ah-Proposal-Id`, and `Retry-After` set to a suggested wait;
- a JSON body with `proposal_id`, `state: "pending"` and one sentence for the agent:
  _this request is held for human approval; send the identical request again
  after it is decided to receive the result_. A route's `pending` member
  replaces the body with the vendor's own error shape (`{"error": {"type": ..., "message": ...}}`
  for Stripe) so the SDK's error parser puts the sentence in its exception.

A short bounded wait is allowed before that answer: `hold_wait_seconds` (a
session setting, default `0`, at most `25`) keeps the connection open that
long for a decision, so an approver who is already looking can release the
request without the agent retrying. It never exceeds a client's usual timeout
and it holds no unbounded connection.

**Retry collects the result; the effect happens once.** The approval runs
the recorded request once through the executor (below). The request
fingerprint is the SHA-256 of the method, host, normalized path, sorted query,
`Content-Type`, the values of the route's `forward_headers`, the header named by its
`idempotency` member if the agent sent one, and the canonical body. Only a call the server recorded as a proposal has one (a held call, or a write settled by policy): a read forwarded under `unattended` is never replayed. When the same session sends a request with the fingerprint
of one of its proposals:

| Proposal state                        | Answer                                                                                                                    |
| ------------------------------------- | ------------------------------------------------------------------------------------------------------------------------- |
| pending                               | the pending response again; no second proposal                                                                            |
| executed                              | the vendor's recorded status, safe headers and body, with `Ah-Replayed-Proposal: prop_...`; nothing is sent to the vendor |
| failed (not retryable), rejected      | `403` with the decision's reason and no vendor call, until the record expires; the agent may then propose it again        |
| failed, retryable (`dispatch_failed`) | the pending response; approving again sends ([Execution](#approval-proposals))                                            |
| ambiguous, executing                  | the pending response; the effect is not re-sent ([Execution](#approval-proposals))                                        |
| scheduled (a cancel window)           | the pending response with `runs_at`                                                                                       |
| cancelled                             | `403` with the reason, as a rejection                                                                                     |
| expired (24 hours after the decision) | treated as a new request                                                                                                  |

The client's retry is therefore the natural "poll", and a client that never
retries loses nothing: the approval already performed the call. A request that
differs in any byte is a new proposal. An agent that changes an amount to dodge an
approval gets a new proposal for the new amount; it cannot reuse an approval
for another request, and one session cannot obtain another's answer, because
the lookup is by session and fingerprint. Consequences stated: a deliberately
repeated identical write after it executed returns the recorded result and
does not run again (to run it again the agent changes something the vendor
treats as a new request, such as its idempotency key, and gets a new
proposal); SDKs do not retry a `428`, so a script that re-runs with a fresh
nonce makes a new proposal each run, which is why a session holds at most 20
pending proposals from the gate (`gate_too_many_pending`).

**The executor's `http-replay` dispatch.** A fourth dispatch of the shared
operation executor (beside the registered integration action, the stdio server
and `cli-exec`, below) replays the recorded request. "An approval whose tool has
neither a registered action nor a stdio server is refused (`422`)"
([Execution](#approval-proposals)) gains the exception of an operation that a
route, command or tool map of its Extension reaches. It starts the call's broker as M7e does,
binding only the `[[executor_credentials]]` of the call's write tier (the
session credentials for a held read, operator option (a)), writes the recorded
method, path, query, allowlisted headers and body through the same destination
lock and substitution as any request, adds the route's idempotency header
(`{proposal_id}`), and records the vendor's status, headers (a safe list) and
body, at most 1 MiB, in the proposal's receipt. No third-party code runs, so no
sandbox is started. The outcome table of
[Execution](#approval-proposals) applies unchanged: a `2xx` is
`effect_performed`; another status the vendor answered is `execution_failed`,
not retryable, and so is a `2xx` whose body matches the route's `failure_when`
(the rule of [Execution](#approval-proposals) for a tool failure inside a
`2xx`); no connection is `dispatch_failed`; a lost answer or a `502`, `503`,
`504` is recovered or `ambiguous` and never re-sent. The recovery re-send
(at most three) applies only when the rule has `idempotent = true` and the
route carries an `idempotency` header; otherwise a lost answer is `ambiguous`.
The receipt of an HTTP call holds the status, the safe headers and the body (or
its digest), where a JSON-RPC receipt holds the answer: the receipt shapes of
[Execution](#approval-proposals) gain this one. A recorded body
over the limit is stored as its digest with the first 1 MiB, and a replay of it
answers `502 gate_response_too_large` with the vendor's status in a header.

**Substituting the placeholder.** The vendor's client puts the credential in a
header value, in three shapes the broker must read: `Authorization: Bearer <p>`,
a named header (`X-Api-Key: <p>`), and `Authorization: Basic base64(<p>:)` (a
scheme some vendors use). The credential's `auth` field (`bearer`,
`header:<name>` or `basic`) tells the broker which, and only that header is
read. For `basic` the broker decodes the value with strict base64 (RFC 4648
section 4, padded), and the decoded text must be exactly the placeholder, a
colon and an empty password; anything else is refused. A placeholder in a query
string, a body or any other header stays refused ([destination
lock](#destination-lock), rule 3): a vendor that takes its key in the URL is
not supported by this surface. The placeholder may carry the vendor's key
shape so a client that validates a prefix accepts it
(`placeholder_shape = "key_prefix_{ref}"`, an example, where `{ref}` is the
usual `ah_broker_ref:...` body unchanged), so the lock's scan for
`ah_broker_ref:` still finds it in a URL or a body and refuses it there. A
client that also validates the key's character set is not supported.

### Surface 2: CLI drop-ins

A command-line tool is a client of the vendor's API, so the cheapest drop-in is
the real tool under surface 1:

- **Mode P, the proxied real CLI** (the default). The real `gh`, `stripe` or
  `gcloud` runs in the session with the proxy, the CA and the placeholders in
  the variables it reads (`GH_TOKEN`), and every API call it makes is classified
  by the route map. No argv classification and no code is needed. The Extension
  declares the tool in `[[gate_clis]]` (`name`, the environment variables that
  carry the placeholder, and the trust-store variables the tool honours); a tool
  that does not honour a proxy or a CA bundle cannot use mode P.
- **Mode S, the shim.** A tool that cannot be gated at the HTTP layer (it
  pins certificates, speaks gRPC or SSH, signs requests, or mutates local state
  that the API call does not show), or that the Extension wants classified
  before any network use, gets a **shim**: a static client, `ah-gate-shim`,
  installed under the tool's own name. It sends its `argv`, working directory
  and the contents of the files it names to the **gate service** of the
  session (a unix socket the launch mounts into the sandbox, authenticated by the
  session's proxy secret), which classifies and decides.

**The command map** of mode S:

```toml
[[gate_clis]]
name = "stripe"
mode = "shim"
global_flags = [{ flag = "--api-key", arity = 1, forbidden = true }, { flag = "-p", arity = 1 }]

[[gate_commands]]
cli = "stripe"
argv = ["refunds", "create"]
operation = "stripe.refunds.create"
action = "refunds.create"      # Path B: the service's own action name
risk = "money"                 # Path B: the required risk tag
resource = "charge:{charge}"   # Path B: a template over the parsed flags
file_args = []
```

A command, like a route, names its operation (the amount, the tier and the
capability are the operation's, in `[connector_policy]`) and, on Path B, the same
`action`, `risk` and `resource` members as a route.

The classifier matches the leading non-flag words against the trie of `argv`
entries, skips `global_flags` by their arity, and parses the remaining flags
against the command's declared flags. It fails closed (exit 77, the refusal id,
and a stderr line naming the map) on: an unmapped subcommand; a flag the map does
not declare for that command (unless `allow_unknown_flags = true`); a
global flag that is `forbidden` (an `--api-key` that would carry another
credential); an alias or extension subcommand the map does not list; and
`curl`-like escape hatches the Extension has not mapped (`gh api`, which an
Extension maps through the HTTP route map or leaves unmapped). `--help`,
`--version` and shell completion are answered by the shim locally from the
map, without running the real tool.

**Files.** A tool reads files named in its arguments, and a held write must run
exactly what was approved. A command's `file_args` list the flags and `@file`
forms that name files. **The shim reads them, with the agent's own permissions
and in the agent's own mount view, and sends their contents with the `argv`**
(at most 256 KiB in total, no symbolic link followed outside the workspace); the
gate service opens no path the agent names, so it cannot be made to read a
file the agent could not. The contents are copied into the proposal at hold
time, and the runner is given the copies, with its `argv` rewritten to them. A
path the map does not declare is not read by the runner, which sees no
workspace.

**The runners.** The real binary is never in the agent's sandbox. A **read
runner** (a read operation under `unattended`) and the approved-call
executor's `cli-exec` dispatch both start the real CLI in a fresh sandbox, as
M7e starts a connector's server: a network that reaches the call's broker and
nothing else, the credential as a placeholder, a private home, the stdout and
stderr captured (at most 1 MiB each) and returned with the exit status. The
read runner binds the session credentials, and `cli-exec` the
`[[executor_credentials]]`. For a CLI whose tool is used in mode S for
an operation but proxied in mode P for another, the HTTP gate and the shim
classify independently and may both apply.

**A held command.** The shim exits `75` (`EX_TEMPFAIL`), printing to stderr that the
command is held (`proposal prop_...`), to be run again after the decision; with a
`--json` or `-o json` flag it prints a JSON object with the same members
as the HTTP pending body. Running the identical command again (same `argv`,
same file contents) is the retry of the table above: it prints the recorded
stdout and stderr and exits with the recorded status. The fingerprint is over
the `argv` and the copied files.

**Installing shims in a session.** The launch creates `<isolated home>/.ah/gate-bin/`,
holding one link per `[[gate_clis]]` entry of mode `shim` named as the tool
(`gh`, `stripe`), mounts it into the sandbox read-only, and puts it first on the
agent's `PATH`. The sandbox profile hides the real tool's directory when it
is private to the Extension (an Extension-shipped binary), and otherwise
relies on custody: a direct call to the host's `/usr/bin/gh` has no
credential, because the isolated home holds none of the user's tool state. A shim
Extension carries the shim's name and digest as a `process.execute` capability
request ([Extensions § Capability-bearing parts](Extensions.md#capability-bearing-parts-and-grants)).

**Mode S needs custody to mean something.** The shim is a convenience, and the
boundary is that the session holds no credential. A tool that keeps credentials
of its own in local state (a login file, a keychain entry) can be run directly,
past the shim, with those credentials, so a mode-S `[[gate_clis]]` entry must
declare `no_local_credentials = true`, which the launch checks by giving the
tool only the isolated home; an entry that cannot say so is mode P or nothing.

### Surface 3: wrapped upstream MCP servers

An Extension may declare a vendor's own MCP server in `[[mcp_servers]]`
instead of a custom one, and a **tool map** that classifies its tools:

```toml
[[mcp_servers]]
name = "stripe-upstream"
type = "stdio"
command = "${extension_dir}/bin/vendor-mcp"
env = { NODE_USE_ENV_PROXY = "1" }

[[gate_mcp_tools]]
server = "stripe-upstream"
upstream = "create_refund"
operation = "stripe.refunds.create"
schema_digest = "sha256:..."   # the tool's name and input schema as classified
action = "refunds.create"      # Path B: the service's own action name
risk = "money"                 # Path B: the required risk tag
resource = "charge:{charge}"   # Path B: a template over the tool arguments
```

The operation's rule in `[connector_policy]` carries the `amount_field`, over
the arguments the upstream tool takes (`$.amount`).

- **The agent sees the vendor's tool names**, unchanged, so a model that
  knows the vendor's MCP server uses it as it knows it. The gateway maps the
  upstream name to the operation internally.
- **An upstream tool that no `[[gate_mcp_tools]]` entry maps is hidden from
  `tools/list` and refused when called**, which is the existing rule for an
  unclassified tool applied to the vendor's own names.
- **Drift is pinned, per tool.** `tools_digest` records the SHA-256 of the
  upstream's `tools/list` (names and input schemas), and each `[[gate_mcp_tools]]`
  entry may carry `schema_digest`, the same digest over that one tool's name and
  input schema. When the server answers with a list that differs from the pin, the
  gateway compares each tool with its entry. A mapped tool whose live digest equals
  its `schema_digest` keeps working. A mapped tool whose digest differs, a mapped
  tool without a `schema_digest` (nothing vouches for it), and every tool no entry
  maps are hidden from `tools/list`, refused when called, and reported once to the
  session's owner as _changed_ or _new_. Only those tools are held back, so one
  vendor release does not take the connector down. An unmapped tool of a list that
  matches the pin is hidden and is not drift. Description text is the vendor's and
  is untrusted content, as a connector's results are. A changed tool is classified
  again by an Extension update or by an
  [auto-updated resource](#auto-updated-classification-resources)
  (_Approved 2026-12-05 by ZK (SaaS M9 drift: per-tool schema digests)._).
- **The list is judged whole.** A wrapped server's `tools/list` that is paginated
  (`nextCursor`) is withheld from the agent, because a page of the list is not the list
  the pin covers (_Approved 2026-12-07 by ZK (M9 list rules)._). A `tools/call` before the
  agent has listed the tools is refused, since nothing is yet known about them.
- **A stdio upstream** runs under the existing gateway and the existing M7e
  executor: held calls become proposals, and an approval starts the same
  server in the call's sandbox with the executor credential in its declared
  variable. The upstream's own HTTP client must honour the broker's proxy and CA
  (`env`, as above for Node's fetch, which ignores `HTTPS_PROXY` otherwise); the
  command is a file of the Extension's verified payload, digest-pinned, because the
  call's sandbox reaches no package registry.
- **A remote `http` or `sse` upstream** is no longer refused. The gateway
  bridges the agent's stdio to the vendor's streamable-HTTP endpoint through the
  session's broker, which binds the credential (an OAuth bearer) and locks the
  destination. A held call is recorded as the JSON-RPC `tools/call` and an
  approval replays it, which the registered integration-action path of
  [Execution](#approval-proposals) already does for a streamable-HTTP endpoint;
  the dispatch binds the executor credential instead of a configured URL header.
  This changes the rule that a connector declaring an `http` or `sse` server
  is refused ([The interceptor](#the-interceptor)): it stays for a connector that
  declares one without a tool map.

An agent that has a wrapped MCP server may still try the vendor's CLI or API,
which is why an Extension that wants complete cover ships surface 1 for the same
operations. Surface 3 alone gates only the MCP route.

### The manifest

An Extension with `categories = ["saas-connector", "gated-executor"]` may carry
the tables below besides its `[connector_policy]`, `[[credentials]]` and
`[[executor_credentials]]`. `gated-executor` is an addition to `saas-connector`,
not a replacement: only a `saas-connector` may declare a `[connector_policy]`,
and the `gate_*` tables name operations of that policy. `gate_schema = 1` names
the revision.

```toml
name = "acme-billing"
version = "1.0.0"
categories = ["saas-connector", "gated-executor"]
gate_schema = 1

[[credentials]]
name = "acme-read-key"
service = "acme"
kind = "api_key"
scopes = ["read"]
inject_as = { env = "ACME_API_KEY" }
auth = "bearer"                 # bearer | basic | header:<name>

[[executor_credentials]]
name = "acme-write-key"
service = "acme"
kind = "api_key"
scopes = ["write"]
inject_as = { env = "ACME_API_KEY" }
auth = "bearer"

[connector_policy]
allowed_egress_hosts = ["api.acme.example"]
department = "finance"
read_only_tools = [
  { tool = "acme.invoices.list", capability = "payments.read" },
  { tool = "acme.invoices.get", capability = "payments.read" },
]
write_gated_tools = [
  { tool = "acme.refunds.create", capability = "payments.refund", amount_field = "$.body.amount", amount = { unit = "minor", currency_field = "$.body.currency" }, artifact_dir = "departments/finance/outbox/refunds", idempotent = true },
]
forbidden_tools = ["acme.account.delete"]

[[gate_routes]]
host = "api.acme.example"
method = "GET"
path = "/v1/invoices"
operation = "acme.invoices.list"

[[gate_routes]]
host = "api.acme.example"
method = "GET"
path = "/v1/invoices/{id}"
operation = "acme.invoices.get"

[[gate_routes]]
host = "api.acme.example"
method = "POST"
path = "/v1/refunds"
body_format = "json"
operation = "acme.refunds.create"
idempotency = { header = "Idempotency-Key", value = "{proposal_id}" }
pending = { content_type = "application/json", body = '{"error":{"message":"{message}"}}' }

[[gate_routes]]
host = "api.acme.example"
method = "DELETE"
path = "/v1/account"
operation = "acme.account.delete"      # forbidden: refused with the refusal id
```

A route, command or tool entry carries no tier, no amount, no credential and no
capability of its own (its `action` and `resource` say what the request is, not what
is allowed): every one of those is the operation's, in
`[connector_policy]`, the capability registry and the org policy. A map can only
say which operation a request is. The `amount` member of a `write_gated_tools` rule (unit, currency or currency field,
optional minor exponent) is the operation's, as decision DI6 settles it.

**Validation** (added to [Manifest Validation Rules](#manifest-validation-rules);
`ah-extensions` refuses the manifest, and a Marketplace upload, with the entry
named):

1. `gate_schema` is present and supported, the Extension's `categories` include
   both `saas-connector` and `gated-executor` (so the existing rule that only a
   `saas-connector` declares `[connector_policy]` holds), and an unknown key in a
   `gate_*` table is refused.
2. Every `operation` of a map is listed in exactly one tier of
   `[connector_policy]` (a map entry for an unlisted operation is an error at
   load, as it would be a refusal at run time). An operation with no entry on a
   surface is simply unreachable there.
3. Every route `host` is a member of `allowed_egress_hosts` and an exact host (the shared
   [egress host rule](#extension-manifest-schema-connector_policy--trigger_adapters)); no
   wildcard.
4. Routes of equal specificity that can match one request are refused; a route
   that maps a non-safe method to a `read_only` operation needs `read_via_post`;
   a `multipart` route names no operation that declares an `amount_field`.
5. A gate route, command or tool never names an amount: the operation's rule
   does (`amount_field`, and the optional `amount`), over
   the normalized arguments, and the capability registry's limit fields depend
   on it ([The connector entries of the registry](#the-connector-entries-of-the-registry)).
6. The credentials a surface uses are declared (`[[credentials]]` for
   reads and `[[executor_credentials]]` for held writes), each with `auth`; a
   `placeholder_shape` has exactly one `{ref}`; a mode-S `[[gate_clis]]` entry
   declares `no_local_credentials = true`.
7. Counts: at most 2,000 routes, 500 commands and 500 tool entries, so an
   Extension cannot make the matching cost a denial of service. The same holds
   for the other tables (agent-proposed): at most 50 `gate_graphql` tables with
   500 fields and 2,000 persisted queries each, and 50 `gate_batches` tables. The
   members that hold a JSON pointer (`body_match.pointer`, `failure_when`, the
   `item_route` members) start with `/` or are empty, and `items` is a JSONPath
   starting with `$`; a malformed one is an error at load.
8. **Risk tags agree with tiers.** On a service that takes Path B every route, command
   and tool entry has a `risk` tag from the seven of the standard; an unknown or missing
   tag is refused. An operation listed `read_only` has the tag `read` on every entry
   that reaches it, and an operation of any other tier never has `read`; an operation
   with an `amount_field` has `money`. A tag is part of the `gate.operations` envelope, so
   retagging an operation is a change that asks again, and a tag can be tightened by an
   operator and never loosened below the map's.
9. **A `resource` template never reads a `multipart` body**, because the gate and the
   vendor can disagree on the parts. A route whose resource lives there cannot take
   Path B and stays on the per-call hold, where the whole request is what is approved.

**Where `tools_digest` lives** (agent-proposed). The `gate_schema = 1` tables
carry no `tools_digest`: the digest pins the wrapped server's tool list, so it
belongs to the wrapped-MCP gateway's server entry, and M9 places it there with the
wrapped-server work rather than in the map tables. It is the field `tools_digest` of
the `[[mcp_servers]]` entry, `sha256:` and 64 lowercase hex digits over the
server's tool names and input schemas in name order (not the descriptions); a
server no `[[gate_mcp_tools]]` entry names may not carry one (agent-proposed,
approval pending; approved 2026-12-05 below).

The choices marked agent-proposed in this section (the resource-template names,
Path B entered by the map, `item_route` as three JSON pointers, `tools_digest` in
the wrapped server's entry) and the validation rules that came from the review
of the first M9 commit (route ambiguity across segments, `body_match` and body
format, template syntax, the GraphQL and batch path grammar, and the Path B
`action` and `risk` of a persisted query) are approved. The counts and the JSON
pointer and JSONPath checks of rule 7 and the `tools_digest` format are approved
too (2026-12-05).

_Approved 2026-12-04 by ZK (SaaS M9 gate-manifest choices)._

_Approved 2026-12-05 by ZK (SaaS M9 drift: per-tool schema digests; the table
limits, the JSON-pointer and JSONPath checks and the `tools_digest` format)._

The rules in [Manifest Validation Rules](#manifest-validation-rules) that bind
categories to tables ("Categories travel with their tables") gain the pair
`gated-executor` and `gate_*`.

**Capability requests.** The part adapters derive, in the envelope of
[Extensions](Extensions.md#capability-bearing-parts-and-grants):
`network.connect` (the routes' and the connector's hosts), `secret.use` (the
declared credentials by name), `process.execute` (a shim or an
Extension-shipped CLI or MCP server, by digest) and one new name,
`gate.operations`, whose scope is the canonical set of
`(operation, tier, capability, read_via_post, action, risk, resource)` the maps reach. A wrapped
`[[mcp_servers]]` entry is already a capability-bearing part. A route-only
Extension has no code-bearing part, which the Marketplace shows as such, though
it still requests credentials and egress. _(`gate.operations` is a name added
to the request registry of Extensions.md, approved 2026-12-01 by ZK (drop-in package).)_

### Distributing gated executors as Extensions

Today the connector set is compiled into `ah-mcp-connector`, so a new service
needs a new release of Agent Harbor. A route-only Extension needs none: surface 1
is data. A third party ships a gated executor for a service as an Extension in the
Marketplace ([Extensions Marketplace](Extensions.md#extensions-marketplace)):
signed, versioned and content-addressed, with these additions:

- **The maps are the audit surface.** The listing and the install dialog render
  the routes, commands and tools as three lists (reads, held writes,
  forbidden), with the hosts, the credentials, the `read_via_post` and
  `process.execute` marks, and for each operation the capability it names and the
  effect that capability has under each preset (a hostile map cannot hide behind
  a permissive capability), computed from the manifest and not from the
  publisher's text.
- **A widening update asks again.** Routes and tiers are in the capability
  envelope, through `gate.operations`, so the existing per-plugin update
  authorization ([Extensions](Extensions.md#per-plugin-update-authorization))
  decides: a new host, a route moved to a more permissive tier, a new
  `read_via_post`, a new credential scope or a new binary digest changes the
  envelope, and `auto-update-only-with-the-same-capabilities` reviews it, as it
  reviews a narrowing. This section adds no update policy of its own.
- **The org ceiling applies.** An organization denies an Extension, a host or a
  capability as for any Extension, and the capability model's presets, effects and
  limits apply to a third party's operations because the operations are registry
  entries ([The connector entries of the registry](#the-connector-entries-of-the-registry)).
- **Names.** An operation's first segment is its family. A built-in family
  (`stripe`, `quickbooks`, ...) is reserved to the built-in Extension of that
  name; a family another Extension has declared is reserved to that Extension's
  publisher identity. Any other Extension uses a family it declares and no one
  else has declared, and an install that would collide is refused (decision
  DI5; _Approved 2026-12-01 by ZK (DI5)._).
- **Built-in connectors may adopt maps.** A built-in connector keeps its custom
  MCP tools and gains route and command maps beside them (Stripe first), so the same
  operations are reachable by the agent's SDK, its CLI and its MCP tool, and the
  built-in maps are the first test of the format.
- **Credentials and OAuth** use the existing `ah credentials add --service` flows
  and the vault; the Extension declares the service and a sign-in profile
  only where the service is among the seven with a built-in profile, or ships
  its own `oauth` profile as data (issuer endpoints, scopes), which an owner
  reviews like a host.

### Auto-updated classification resources

_Approved 2026-12-06 by ZK (auto-updated classification resources)._

Agent Harbor has a class of **resources that update themselves to the latest
version**, as a web app does, apart from the release of the binary. The per-tool
classifications of wrapped MCP servers belong to it: when a vendor changes a tool,
the fix is a new record and users have it in minutes without a full upgrade. When
the gateway meets a tool digest it does not know, it fetches the latest resources and
re-checks before it refuses.

**The bundle.** A resource bundle is a versioned set of classification records, one
per wrapped upstream: the vendor and server identity and, for each tool, its name,
`schema_digest`, `operation`, `action`, `risk` and `resource`. The records are the
data of `[[gate_mcp_tools]]`, validated by the same code as a manifest, so a bundle
cannot say what a manifest could not. A bundle is data only: it carries no
executable, host, credential, tier or operation. A record that maps a tool to an
operation the installed `[connector_policy]` does not name is ignored and reported.
A bundle classifies the tools of built-in and third-party Extensions alike, and
only into tiers the owner of that Extension already approved; it never widens what an
Extension may reach. A record that only narrows (holds or forbids a tool)
always applies; a record never moves an already classified tool to a looser tier,
and places a tool read-only only with `risk = "read"`.

**Precedence.** For a live tool the gateway looks first at the Extension's entry, then
at the active bundle, then treats the tool as unmapped (hidden, refused, reported).
Where both describe a tool the stricter tier wins.

**Origin.** Bundles are served from `https://downloads.agent-harbor.com/resources/`,
beside the signed downloads ([Packaging](Packaging.md)): `bundle.json`, its detached signature `bundle.sig`, and
`index.json`, which names the current and previous bundles and their digests. An
organization may point the client at its own mirror (a setting; the default is the
origin) that serves the same signed files, so an air-gapped fleet re-hosts a bundle
without bypassing the signature check. The request is a plain GET of fixed paths; it
carries the client version in the `User-Agent` and no identifier of the user, session or
Extension.

**Signing.** A dedicated resource signing key, distinct from the release key, signs
the exact bytes of the bundle. The client trusts a set of at least two public keys
that ship in the binary, so a key can be rotated; a bundle names its signer and an
unknown signer is refused. A bundle carries a strictly increasing `version`,
`issued_at`, `expires_at` and the range of client versions it applies to. The client
verifies the signature, then the schema, then every record, before anything is
active; a failure at any step keeps the previous bundle. The key lives in CI secrets
like the release key. A bundle is a change that one reviewer approves, like any change,
and CI then signs and publishes it. A mirror re-hosts the project-signed bundles; an
organization adds no signature of its own.

**Fetching.** The client fetches in the background at most once per interval
(default 6 hours), and when the gateway meets a tool with no entry or whose
`schema_digest` differs. The unknown-digest fetch reads `index.json` once and, when a
newer bundle exists, applies it and assesses again before refusing. It is
rate-limited per vendor (default one per 5 minutes) so a server that changes its
list on every call cannot make the client hammer the origin, and it never holds a
tool call longer than a short bound (default 2 seconds). The call is refused first
and a retry sees the bundle once it arrives; a tool still unknown stays held back
and is reported.

**Rollback.** The previous bundle stays on disk. The index withdraws a bundle by naming a
lower version as current together with a `revoke` list of bad versions; the client
honours it, refuses a revoked version permanently, and otherwise never moves to a
lower `version`, so a replayed old bundle does nothing. `ah resources rollback` and a
setting pin the active bundle by hand, and `ah resources status` shows the active
version, age, signer and what it classified.

**Offline.** Without network the last good bundle keeps working. After its
`expires_at` it still classifies what it already did, tools it does not know stay held
back, and `ah resources status` and the first held call say the bundle is stale.
Nothing loosens when the network is down. The binary carries a bundle, so a fresh
install classifies the tools known at its release.

### Threats the design must answer

| Threat                                                       | Answer                                                                                         |
| ------------------------------------------------------------ | ---------------------------------------------------------------------------------------------- |
| A request no route matches                                   | refused; the default for any host the connector binds                                          |
| Smuggling, dot segments, method override, double framing     | refused before matching (rules 2 and 3)                                                        |
| An agent edits an approved request to run another            | the fingerprint covers every byte; the executor runs the recorded bytes, not the agent's retry |
| A hostile map calls a write a read                           | rule 4, the audit view, update authorization, and the org's effect settings                    |
| A hostile Extension names a built-in family                  | the namespace rule                                                                             |
| A held write's response lets the agent claim success         | `428`, never a `2xx`; the replay carries a header the agent's runtime can print                |
| A gate bypassed with another client                          | no credential in the session; the vendor rejects the placeholder                               |
| A redirect or a URL that carries the credential off the host | unchanged: the destination lock                                                                |
| An approved replay sends the credential to a redirected host | the executor's broker follows no redirect and applies the same rules                           |
| One request classified, another sent                         | duplicates refused; the canonical re-serialization is what is sent                             |
| The pending or replay answer used to read another's result   | lookup by session and fingerprint; the fingerprint covers headers that change the effect       |
| The shim made to read a file the agent cannot                | the shim reads it in the agent's own view; the gate service opens no agent-named path          |
| A gate used from a third-party session                       | no gate listener, no placeholder and no proxy there                                            |

### Credential strategy and dynamic gating

The operator's direction (2026-12-01) is that the lightest design is to have each
service offer granular credentials, to let a **broker** that holds the full
credential **narrow** it for a session, and to let the agent use the **stock** CLI,
SDK or API with the narrowed credential and no per-call gate. As long as a service
does not offer that, **our broker implements it on the service's behalf**. The
open standard that states this is [Negotiated Access Standard](Negotiated-Access-Standard.md);
the vendor facts and each connector's path are in the
[Connector Credential Matrix](Connector-Credential-Matrix.md#distance-to-the-standard).
This section says how Agent Harbor's gate becomes that broker.

**Two paths, one experience for the agent.**

| Path                   | When                                                                        | The stock tool presents                                         | Enforcement                                                                                                                                                                 |
| ---------------------- | --------------------------------------------------------------------------- | --------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **V**, vendor-narrowed | The vendor can mint a narrower credential by API (the standard's level N3). | A narrowed **vendor** credential, minted per session.           | The vendor.                                                                                                                                                                 |
| **B**, broker-issued   | Every other vendor.                                                         | A **broker-issued** credential with action and resource scopes. | The broker's gate: it maps each request to a verb and a resource, checks it against the credential's scope entries, and calls the vendor with the full credential it holds. |

**The route maps become the broker's enforcement engine.** A route (and a shim's
command, and a wrapped server's tool) already names an operation. It also gets an
`action` (the service's own name), a required `risk` tag and a `resource` template, so the gate can reduce a request to
"this action on this resource" and compare it with the credential's scope entries:

```toml
[[gate_routes]]
host = "api.acme.example"
method = "POST"
path = "/v1/customers/{customer}/refunds"
operation = "acme.refunds.create"
action = "refunds.create"            # the service's own action name
risk = "money"                       # the required risk tag: read, write, money, send, publish, delete, admin
resource = "customer:{customer}"      # a template over the captures, the query and the body
```

A request inside a scope entry in mode `allow` runs with no per-call gate (the broker
makes the call with the vendor credential, [below](#credential-strategy-and-dynamic-gating)); inside an entry in mode `hold` it is **held**
for approval (the `428` exchange above); inside **no** entry it is refused with
`403` and an `insufficient_scope` challenge naming the missing action and resource and
how to ask for it. Operations stay what the capability model, the proposals and the
policies key on. The scope entries are the **session's** grant. Each is derived from a capability and its
setting, never from the agent's request alone: a capability whose effect for the session
is `unattended` becomes an `allow` entry; one whose approval setting is **per scope**
becomes an `allow` entry once an access request for it is approved; one whose setting is
**per call** (every existing `approval` setting, and the default for `money`, `send`,
`publish` and `delete`) becomes a `hold` entry, and an access request cannot turn it
into `allow`: approving the request makes its calls reachable, each still held. A
request carries no `mode`; the broker sets it from the capability. An entry that would
cover actions of different tags (a `customers.*` family, a `risks` list) is split per
action by each action's own default, and the operator sees the split. The approver may
tighten per scope to per call, never loosen.

**The session grant and the access request are the sudo broker's.** At launch the
broker narrows each service's credential to the session's pre-approved scope (the
capabilities that are `unattended` for the session, or named on the launch line). When
the agent needs more, it asks (`ah agent request-access`, or the standard's request
endpoint) and **waits, to a bound, for an operator to approve** (then answers `held` and the
agent asks again), as `ah agent request-sudo` waits for a privileged command ([Sudo Broker](Sandboxing/Sudo-Broker.md)); on approval
the broker re-issues the session's credential with the wider scope (Path B, a new attenuable token) or mints a wider vendor
credential (Path V), and the agent **retries the stock command**. The approval uses the
proposal store, the approver chain and the approval bus; the request shows the actions and their risk tags,
the resources, the limits and the lifetime in structured form, and the agent's reason
as its claim.

**Approval has two granularities and a standing answer.** Today an `approval` effect means a person decides
**each call**, and every existing setting keeps that meaning. **Per scope** is a new,
explicit value (decision DI7, approved by the operator; text in [Capabilities and Grant Bundles](#capabilities-and-grant-bundles-for-connector-tool-calls)), whose default for a new setting follows the action's risk tag: per scope for `read` and `write`,
per call for `money`, `send`, `publish` and `delete` (and, agent-proposed, `admin`). The default of a new setting is the more restrictive of its tag's and its capability class's default (per scope for the classes `read`, `local`, `draft` and `record`; per call for `outward`, `spend` and `binding`). The approver may choose a different scope on the screen, within the entry's ceiling ([The approver chooses the scope](#the-approver-chooses-the-scope)). **Per scope is the `approvalScope = "grant"` value of [Approval per scope](#approval-per-scope)**: approving an access request for such a capability issues the session capability grant and, on Path B, the `allow` entries derived from it, with the cancel window of the grant (the capability's by default); a capability set to `"call"` yields `hold` entries. The approver of an access request must hold the right to
decide every operation the requested scope reaches:

- **per scope**: the operator approves an access request, and the agent then uses the
  stock tool inside the approved scope until it expires. Suited to reads and ordinary
  writes the operator is content to enable for a time.
- **per call**: every request in the scope is held for approval on demand, as now.
  Suited to money, sends, publishes and deletions, where no scope can say "this one".

**What a credential can and cannot say.** The research behind the matrix found that a
vendor credential limits **what kind of thing** an agent may touch, almost never
**whether this particular action may happen now** or up to what amount. That is why
the per-call hold remains the centre for the actions that move money or cannot be
undone, and why a broker-issued credential, which can carry a resource and a limit the
vendor cannot, is the standard's answer for the rest.

**Where the vendors are.** The matrix measures each service against the standard's
levels (N0 coarse scopes, N1 verb scopes by resource type, N2 pinned to instances below
the tenant by a person, N3 narrowed by API at run time). Of the 17 services researched,
**3** are at N3 and take Path V (GitHub, AWS and, provisionally, Google Workspace);
**5** are at N2 (including GCP, whose narrowing covers one service) and **5** at N1 (the
vendors have the scopes but not the runtime narrowing); **4** are at N0 (QuickBooks
Online, WordPress.com, DocuSign, PandaDoc). Of the **14** services of the built-in
connectors, **1** (provisionally) takes Path V and **13** take Path B. Every service has
a path: Path B needs nothing from the vendor. These are judgments from the matrix's
rows, which still hold "not verified" cells, and they are re-derived in M16.

**What Path V costs.** A narrowed vendor credential in the workspace is a real
credential, so a prompt-injected agent can send it anywhere it can reach. The
mitigations, all required where they exist: the narrowest actions and resources the
vendor can express; the shortest lifetime (at most an hour, refreshed by the broker,
never a refresh credential in the workspace); an egress allowlist to the vendor's
hosts in a restricted sandbox; the vendor's own network restriction where it has one;
and, at the end of the session, revocation of what the vendor lets the broker revoke (a
token; a role, which ends every session of that role) with the lifetime, set to the
vendor's minimum, as the only bound where it cannot. Path V needs a delivery that can
be replaced in a running tool (a file or a helper), because an environment variable
cannot be refreshed. In a trusted-local session
with an open network the egress mitigation is absent and the operator is told at
launch. Where the stock tool can be proxied, **Path B is the safer choice** (the
vendor's credential never enters the sandbox) and Path V is used where it cannot (a
request-signing scheme such as AWS Signature Version 4, a gRPC client, a certificate
pinning client).

**Neither path in a third-party session.** A `third_party_no_store` session holds no
connector credential at all, so neither path is available in it: a broker-issued token is
under the same refusal as a placeholder, and the session's gated calls are held as
before.

**An in-scope call follows the capability model's effect.** The scope check is a fast
pre-check: the scope entries follow the capability policy live (a change that makes a
capability `denied`, or removes `per scope`, removes its entries at once), and the
policy is evaluated again on each call, so a token never grants more than the policy
grants now. A request inside an `allow` entry is settled as
[What each effect does](#what-each-effect-does-to-a-connector-call) says for an
`unattended` capability, with the corrections of the owner of that section
(2026-12-01):

- **A read is forwarded and logged.** It runs with the session `[[credentials]]` and
  the call goes to the audit log; nothing waits.
- **A write keeps its cancel window.** It is recorded as a proposal settled by policy,
  announced, and answered with `428` and `runs_at` (the _scheduled_ row of the table
  above; the body says the call is scheduled by policy and needs no decision, so an agent
  does not wait for a person) for the capability's window (APR-AREQ9: `0` for `read` and `local`, `600`
  seconds otherwise); the identical re-send after `runs_at` collects the result. It runs
  with the connector's `[[executor_credentials]]`, never in the session. A window of
  zero runs it at once and the answer is the vendor's response (`proposal_executed`).
- **Policy is checked again when the window ends.** Limits, `escalate` conditions, the
  capability's effect and the organization cap are evaluated at `runs_at`; a call the
  policy no longer settles goes to a person, and one it denies is rejected.
- **Whether windows are used is a setting** (`connectors.cancel_windows`,
  [Configuration knobs](#configuration-knobs)).

The tier rule is unchanged. A write never runs in the session: the broker makes the call. A `max_amount` limit is per call;
a cumulative cap is the capability model's limit. An `allow` write has the same request
fingerprint as a held one: an identical request of the same session while its record is
kept (as for a held call, 24 hours after it settles) returns the recorded result and does
not run again, and the vendor's idempotency key is derived from the fingerprint, so an
SDK retry after a timeout cannot cause a second effect. To repeat a write on purpose
the agent changes something the vendor treats as a new request.

**Declaring it.** A connector declares, per capability, what each path needs:

```toml
[[credential_tiers]]
capability = "repo.read"
path = ["V", "B"]                 # strongest-first; the vendor's level and the effect choose
minter = "github-app"             # Path V: a named minter (built in, or an Extension's, by digest)
mint = { permissions = { contents = "read" }, resource = "repository", ttl_seconds = 3600 }
env = { GH_TOKEN = "{credential}" }
```

A `minter` is a program with a fixed interface (it receives a scope and a lifetime and
returns a credential and its expiry); it is code, so a third party's minter is a
`process.execute` capability by digest, like a shim. Path B needs no minter and no
`[[credential_tiers]]` entry: the route map and `[connector_policy]` are enough.

### Configuration knobs

Three settings of the capability model's configuration layers, each pinnable by the
organization layer (a workspace layer cannot set a value the organization pinned;
`400`). They are agent-proposed within the operator's instruction of 2026-12-01 and
approved with the package.

| Key                               | Values              | Default | Meaning                                                                                                                                                                                                                                                                                                                                                                                                   |
| --------------------------------- | ------------------- | ------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `connectors.cancel_windows`       | `on`, `off`         | `on`    | `on`: a write the policy settles waits its capability's cancel window and is announced. `off`: every window is treated as zero on the gate and the MCP surface, and a settled write runs at once. The policy check, the limits and the audit are unchanged by it, and a minimum cancel window the organization cap states (APR-AREQ9) still applies. It governs every surface (gate, MCP, shims, Path B). |
| `connectors.currency_conversion`  | `off`, `on`         | `off`   | `off`: no conversion between currencies (APR-AREQ9). `on`: a step in another currency is converted for the comparison with limits, grants, caps and spend envelopes ([Amounts in minor units and other currencies](#amounts-in-minor-units-and-other-currencies)). Requires the rate source below.                                                                                                        |
| `connectors.currency_rate_source` | a named rate source | none    | The organization's declared source of exchange rates (a configured provider or a table the organization maintains), with `max_age_seconds`; settable only in the organization layer, never by a workspace. It is part of the trust base, so an Extension and an agent cannot name or supply one. An unavailable or stale rate leaves the step unconverted, so it goes to a person.                        |

### Decisions (drop-in)

The operator ruled on DI1 to DI8 on 2026-12-01; the section as a whole, and
milestones M9 to M16, are approved as a whole. _Approved 2026-12-01 by ZK (drop-in package)._ Every decision DI1 to DI8 is settled.

- **DI1: what an HTTP client gets while its write waits.** An immediate `428`
  with the proposal id; the identical re-send collects the result; exactly-once
  replay; an optional bounded wait of up to 25 seconds. (Rejected: blocking
  until decided, which times out SDKs and fills the gate with duplicates; a
  synthetic `202`, which reports success for an effect that has not happened.)
  _Approved 2026-12-01 by ZK (DI1)._
- **DI2: how the agent reaches the gate.** Proxy settings on trusted-local
  sessions, and DNS steering with the in-netns relay on restricted Linux
  sessions. _Approved 2026-12-01 by ZK (DI2)._ The relay design under "Resolver
  steering" is approved with the package.
- **DI3: which surface is built first.** The manifest and the wrapped upstream
  MCP server, then the HTTP gate. _Approved 2026-12-01 by ZK (DI3)._
- **DI4: how CLIs are dropped in.** The real CLI runs under the HTTP gate;
  same-named shims only where a tool cannot be proxied. _Approved 2026-12-01 by
  ZK (DI4)._
- **DI5: who may declare a service's family name.** Only the built-in Extension
  of that name, or the namespace's existing publisher. _Approved 2026-12-01 by
  ZK (DI5)._
- **DI7: the granularity of `approval`.** The new explicit **per scope** value is
  added (an access request widens the session's credential for a time). Its default
  for a new setting is per scope for actions tagged `read` and `write`, and per call
  for `money`, `send`, `publish` and `delete`; existing `approval` settings keep their
  per-call meaning. _Approved 2026-12-01 by ZK (DI7)._ The default for `admin` (per
  call) is agent-proposed within this ruling.
- **DI8: the action vocabulary of the maps.** A route, command or tool entry names the
  service's own action and carries one required risk tag; there is no shared verb set.
  This is decision NS4 of the standard. _Approved 2026-12-01 by ZK (NS4)._
- **DI9: who chooses the scope of an approval.** The approver chooses on the screen:
  **Approve** (this call), **Approve during session**, and an **Always** dropdown
  that edits the execution profile or the workspace policy and may need the
  policy-edit right. Policy sets the default and the ceiling (`approvalScope`,
  `approvalCeiling`); the approver may choose wider within the ceiling. Text:
  [The approver chooses the scope](#the-approver-chooses-the-scope). The ceiling key,
  the exclusion of **Always** for the high-risk tags and `hold` entries, and
  ceiling widening as an `org.change` edit were proposed by the agent and are
  approved; the new setting's ceiling default and the `standing-approvals`
  profile field are agent-proposed within this ruling.
  _Approved 2026-12-01 by ZK (DI9)._ The operator approved the three proposals named in
  the ruling (the key `approvalCeiling`; no **Always** for `money`, `send`, `publish`,
  `delete`, `admin` or `hold` entries; widening a ceiling is an `org.change` edit). The
  Execution Profiles amendment for `standing-approvals` is approved (_Approved 2026-12-01 by ZK (standing approvals, without expiry)._).
- **DI6: money.** A rule states a vendor's amount as `amount = { unit, currency |
currency_field, minor_exponent }`; the step's amount is ISO 4217 minor units; limits,
  grants and caps apply in their own currency, and a call in another currency goes to
  the last level of its chain; an administrator may switch on conversion with a named
  rate source (`connectors.currency_conversion`, off by default). Text:
  [Amounts in minor units and other currencies](#amounts-in-minor-units-and-other-currencies),
  written by the owner of the capability section, with the conversion setting added
  here. _Approved 2026-12-01 by ZK (drop-in package)._

### Cost and plan

Estimates are engineer-weeks for a developer who knows the broker, gateway and
executor code, and exclude review and landing. They are estimates, not commitments.

| Surface or piece                                                                                                                                                                   | Estimate     | Cheapest reuse                                                                        |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------ | ------------------------------------------------------------------------------------- |
| Manifest tables, validation, capability requests (no runtime)                                                                                                                      | 1.5 to 2     | the `[connector_policy]` schema and its validator                                     |
| Wrapped stdio MCP: tool map, hiding unmapped tools, digest pin, proxy `env`                                                                                                        | 1 to 1.5     | the gateway, the unclassified-tool rule, the M7e executor                             |
| HTTP gate, REST routes: agent access to the broker, matching, hold and replay, `http-replay`, Basic substitution, Stripe proof                                                     | 5 to 7       | the broker, the destination lock, the proposal store, the effect log                  |
| GraphQL and batch classification                                                                                                                                                   | 2 to 3       | the HTTP gate's hold and replay                                                       |
| Resolver steering: filtering-resolver answers, `ah-gate-relay`, its secret handling, tests in a restricted netns                                                                   | 2.5 to 3.5   | the netns resolver and ruleset of Extensions § Network egress                         |
| CLI mode P (declaration, environment, CA variables), per-CLI conformance                                                                                                           | 1 + 0.5 each | the HTTP gate                                                                         |
| CLI mode S: shim, gate service, command map, file copies, runners, installation                                                                                                    | 4 to 5       | the M7e sandbox and call broker                                                       |
| Remote `http` and `sse` upstream MCP bridge and replay dispatch                                                                                                                    | 2 to 3       | the registered-integration-action path                                                |
| Marketplace audit view, update authorization, namespace rule                                                                                                                       | 2 to 3       | the Extensions Marketplace and per-plugin update authorization                        |
| Path B, broker-issued scoped credentials: scope entries, the attenuable token, `action`, `risk` and `resource` on maps, the scope check, session grant, `request-access`, ceilings | 6 to 8       | the gate, the proposal store, the Sudo Broker's policy engine, approval bus and audit |
| Path V, vendor-narrowed credentials: `[[credential_tiers]]`, the minter interface, minters for GitHub, AWS and Google, lineage revocation                                          | 3 to 4       | the vendors' own minting APIs                                                         |

The sum is 30 to 41 engineer-weeks if all of it is built; the first two rows and
the HTTP gate give the largest part of the benefit for about 7.5 to 10.5 (10 to 14
with steering).

**Phasing**, cheapest high-value surface first (the milestones are in the plan
file; decision DI3):

1. **M9: the manifest and wrapped stdio MCP.** The schema, validation and capability
   requests, and the wrapped-server rules, proven on the vendor's own MCP server of one
   built-in service.
2. **M10: the HTTP gate for REST.** The broker's gate stage, the agent's access
   to it (proxy settings, and resolver steering with the relay), hold, `428` and replay, `http-replay`, Basic and bearer substitution.
   Proof: a real Stripe SDK call and `curl`, held, approved and collected.
3. **M11: GraphQL and batch.**
4. **M12: CLI drop-ins.** Mode P with a conformance table of CLIs, then mode S.
5. **M13: remote upstream MCP.**
6. **M14: distribution.** The Marketplace audit view, update authorization,
   namespace rule and a third-party route-only Extension installed end to end.
7. **M15: broker-issued scoped credentials and access requests (Path B).** The
   scope entry, the attenuable token, `action`, `risk` and `resource` on the maps, the scope check,
   the session grant and `ah agent request-access`, built on the Sudo Broker's
   machinery. It serves every service, so it comes before Path V.
8. **M16: vendor-narrowed credentials (Path V).** The minter interface and minters for
   the services at the standard's level N3 (GitHub, AWS and Google first), and the
   re-verification of the matrix cells they depend on.

### What this section changes in the rest of this specification

Each is marked at its place as _(Amended by Drop-In Gated Executors,
approved 2026-12-01 by ZK (drop-in package))_ and takes effect only when this section is approved:

- [The connector server](#the-connector-server-ah-mcp-connector) and the
  introduction: the connector set need not be compiled in once a service ships as
  an Extension with maps.
- [Delivered by M2](#delivered-by-m2-and-what-is-not), item 2: the broker, which
  serves connector servers only and is "not a general relay", also serves the agent's
  own traffic through the gate stage, and blind-tunnels unbound hosts only in an
  open posture.
- [The interceptor](#the-interceptor): a wrapped connector may declare `http`
  or `sse` servers.
- [Extension Manifest Schema](#extension-manifest-schema-connector_policy--trigger_adapters)
  and [Manifest Validation Rules](#manifest-validation-rules): the `gate_*` tables,
  `auth` and `placeholder_shape` on credentials, `amount` on a write rule, and the `gated-executor` category.
- [Approval Proposals](#approval-proposals), "Execution": an approval whose
  operation a route, command or tool map reaches needs no registered action or
  stdio server; the receipt of an HTTP call has its own shape; `http-replay` and
  `cli-exec` are the fourth and fifth dispatches.
- [Extensions](Extensions.md#capability-bearing-parts-and-grants): the request
  name `gate.operations`; and
  [Network egress](Extensions.md#network-egress-for-third-party-extensions): a
  gated host's name resolves to the netns loopback and the in-netns relay carries
  the connection to the broker (the tier-3 hop of that section, for gated hosts).

- [What each effect does to a connector call](#what-each-effect-does-to-a-connector-call):
  the effect also selects the credential tier of
  [Credential strategy and dynamic gating](#credential-strategy-and-dynamic-gating);
  no effect or limit changes.

It adds to [Capabilities and Grant Bundles](#capabilities-and-grant-bundles-for-connector-tool-calls)
one approval value (decision DI7: `per scope`, with a default by risk tag) and the
`gate.operations` request; operations of a map are registry entries by the existing
rules. It changes no existing effect, the proposal store's states, or the executor
credential rule, and an existing `approval` setting keeps its meaning (a person decides
each call, or the session grant of that section where one exists): it becomes a `hold`
entry.

## Catalog of Built-In Department SaaS Connectors

### 1. Finance & Billing Connectors (`--with finance-suite`)

| Connector ID            | External System       | Auth Kind (`ah credentials`)          | Read-Only Capabilities (Default)                                                                                       | Write-Gated Capabilities (`spend.approve`)                                                             | Webhook / Polling Triggers                                                                                           |
| ----------------------- | --------------------- | ------------------------------------- | ---------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------- |
| `stripe-finance`        | Stripe Billing & Core | `api_key` (`rk_live_...` restricted)  | Balance, payouts, invoices, subscriptions, MRR/ARR cohorts, churn reasons, disputes, Radar fraud warnings              | Credit notes, customer refunds (with `$.amount_usd` spend-envelope check), dispute evidence upload     | `Stripe-Signature` HMAC webhook: `invoice.payment_failed`, `charge.dispute.created`, `customer.subscription.deleted` |
| `quickbooks-accounting` | QuickBooks Online     | `oauth_subscription` (Intuit OAuth2)  | Chart of accounts, general ledger, trial balance, P&L, balance sheet, vendor bills, uncategorized bank feed items      | Draft journal entries, vendor bill categorization proposals, draft customer invoices                   | Intuit HMAC webhook + scheduled `0 6 * * *` uncategorized-transaction poll                                           |
| `xero-accounting`       | Xero Accounting       | `oauth_subscription` (Xero OAuth2)    | Bank transactions, multi-currency FX ledger, aged payables/receivables, tracking categories, tax summary reports       | Draft bill creation, bank rule match proposals, draft credit notes                                     | `x-xero-signature` HMAC webhook (`INVOICE.UPDATED`, `BANKTRANSACTION.CREATED`)                                       |
| `mercury-brex-treasury` | Mercury & Brex        | `bearer_token` (read-only API tokens) | Checking/treasury account balances, daily settlement statements, corporate card receipts, burn rate & runway telemetry | **None** (`forbidden_tools = ["*"]` for all wire/ACH/transfer mutations; strictly read-only by design) | Scheduled `0 5 * * *` statement export into `departments/finance/inbox/` + large-debit alert trigger                 |

QuickBooks' read capabilities are not immediate: the session holds no
QuickBooks credential, so each read is held for `spend.approve` and runs only
as an approved call (M4, operator option 4, approved 2026-11-21 by operator,
relayed by fm-mgr; this note approved 2026-11-23 by operator (relayed by fm-mgr);
§ Finance connector handlers,
"QuickBooks: every call is an approved call"). Its scheduled poll therefore
has no read-only tool to name (decision N requires one) and needs its own
answer when the polling adapters are built.

### 2. Marketing, Growth & CRM Connectors (`--with marketing-suite`)

| Connector ID                      | External System                     | Auth Kind (`ah credentials`)              | Read-Only Capabilities (Default)                                                                                                 | Write-Gated Capabilities (`publication.approve`)                                                            | Webhook / Polling Triggers                                                                                  |
| --------------------------------- | ----------------------------------- | ----------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------- |
| `hubspot-crm`                     | HubSpot CRM & Marketing Hub         | `oauth_subscription` or `bearer_token`    | Contacts, companies, deals, pipeline velocity, stage conversion funnels, email campaign engagement metrics                       | Deal stage transitions, contact note/task logging, marketing email draft creation & sequence enrollment     | `X-HubSpot-Signature-v3` webhook: `deal.propertyChange`, `contact.creation`, `form.submission`              |
| `salesforce-crm`                  | Salesforce Sales Cloud              | `oauth_subscription` (Connected App PKCE) | Bounded SOQL read queries (`Account`, `Opportunity`, `Contact`, `Task`), pipeline hygiene audits, renewal risk summaries         | Opportunity stage/next-step update proposals, call-prep briefing notes attached to records                  | Salesforce Platform Event / CDC polling adapter on `OpportunityChangeEvent`                                 |
| `google-analytics-search-console` | Google Analytics 4 & Search Console | `oauth_subscription` (Google OAuth2)      | GA4 acquisition/conversion funnels, landing-page bounce rates, Search Console keyword impressions, CTR regressions, crawl errors | **None** (pure telemetry & SEO/GEO intelligence connector feeding `specs/Marketing/` and `llms.txt` audits) | Scheduled `0 7 * * *` CTR/traffic anomaly detector triggering `marketing-ops-cycle`                         |
| `cms-social-publisher`            | Ghost, WordPress, Webflow, X, LI    | `api_key` / `oauth_subscription`          | Existing posts, sitemap inventory, scheduled queue status, post engagement analytics, broken-link verification                   | Staging draft upload (unrestricted preview) + live publication to production CMS or social channels         | Post-publish engagement poll (`+2h`, `+24h`, `+7d`) feeding outcomes back into the Marketing knowledge base |

`cms-social-publisher`'s WordPress.com read capabilities (existing posts and
the scheduled queue) are not immediate either: the session holds no
WordPress.com credential, so each is held for `publication.approve` and runs
only as an approved call (M5, operator option 2, approved 2026-11-23 by
operator (relayed by fm-mgr); this note pending, M5 Spec Changes; § Marketing
and CRM connector handlers, "WordPress.com: every call is an approved
call"). Its Webflow, X and LinkedIn reads stay immediate. Its post-publish
engagement poll (decision N, not declared yet) can name only those: the
engagement counts are X's and LinkedIn's (`x.posts.list`,
`linkedin.posts.list`), and a poll of WordPress.com posts would have no
read-only tool to name, as for QuickBooks.

### 3. Legal, Ops & Knowledge Connectors (`--with legal-suite`)

| Connector ID              | External System                | Auth Kind (`ah credentials`)            | Read-Only Capabilities (Default)                                                                                                  | Write-Gated Capabilities (`legal.approve` / `publication.approve`)                                     | Webhook / Polling Triggers                                                                                   |
| ------------------------- | ------------------------------ | --------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------ |
| `google-workspace-docs`   | Google Docs, Drive & Sheets    | `oauth_subscription` (Google Workspace) | Read shared folders, export Docs as Markdown with comment threads and suggested edits, read Sheets financial/ops tables           | Propose tracked-change replies/suggestions on Google Docs (`legal.approve` for legal folders)          | Drive `changes.watch` push notification / polling cursor on designated intake folders                        |
| `notion-knowledge`        | Notion Workspaces & Databases  | `bearer_token` / `oauth_subscription`   | Read pages, query structured databases (vendor registries, compliance checklists, product roadmaps), mirror to workspace Markdown | Propose page updates or database row mutations synchronized from committed workspace specs             | Notion database `last_edited_time` cursor poll into `departments/ops/`                                       |
| `docusign-pandadoc-legal` | DocuSign eSignature & PandaDoc | `oauth_subscription` / `api_key`        | List envelopes/documents, download counterparty MSAs/DPAs/NDAs into `departments/legal/msas/`, extract clause deviations          | Create draft envelope from approved template, send redlined counterparty response or signature request | `X-DocuSign-Signature-1` / PandaDoc HMAC webhook: `envelope-sent`, `envelope-completed`, `envelope-declined` |

The write-gated columns name each group's approval category. The
capability for every write tool, including the ones that wait on decisions P
and O, is in the table of
[Capabilities and Grant Bundles for Connector Tool Calls](#capabilities-and-grant-bundles-for-connector-tool-calls)
(approved 2026-11-28 by operator (relayed by fm-mgr)). The legal group's write tools are specified in
§ Legal and knowledge connector handlers, "Write tools" (M6,
agent-proposed, pending); `gdocs.suggestions.create` waited there on an
operator question, whose answer adds the direct edit `gdocs.documents.edit`
under `docs.edit` beside the suggestion (_Approved 2026-12-01 by ZK
(gdocs.suggestions.create)._; both specified by M6 S0c, agent-proposed,
`approval: pending`). The Google Docs row's write column, "Propose
tracked-change replies/suggestions", therefore also covers a direct edit
where the operator's policy allows one.

### Department Preset Bundles

For convenience, three meta-extensions (`categories = ["department-preset"]`,
using `depends_on` from [Enabled Practices](Enabled-Practices.md)) enable an
entire department's connector stack at once:

- `--with finance-suite` → enables `stripe-finance`, `quickbooks-accounting`,
  `xero-accounting`, `mercury-brex-treasury`, and the `accounting-operations`
  practice.
- `--with marketing-suite` → enables `hubspot-crm`,
  `google-analytics-search-console`, `cms-social-publisher`, and the
  `marketing-operations` practice.
- `--with legal-suite` → enables `docusign-pandadoc-legal`,
  `google-workspace-docs`, and `notion-knowledge`.

A preset's `depends_on` is exactly its list above, in that order: the
connectors in catalog order, then the practice. The two practices are the
built-in practice Extensions `accounting-operations` and
`marketing-operations` of
[Enabled Practices](Enabled-Practices.md#the-department-operating-practices),
each wrapping its operating-loop skill. They are the practices the workspace
templates bundle, so packaging them also resolves those templates' practice
setup hints. A preset never names an Extension that is not packaged, because
§ `--with` Selection item 2 refuses one.

✓ All three presets are packaged (`legal-suite` in M6; `finance-suite` and
`marketing-suite` in M4 and M5 by operator decision K of 2026-11-15; the
section's text approved 2026-11-21 by operator, relayed by fm-mgr). With
credential
brokering (M7d) a local or REST launch that enables `finance-suite` or
`marketing-suite` is no longer refused under operator decision C; a launch
path that cannot broker (§ The interceptor, "Write-gated connectors with
credentials are refused where they would be cleartext") still refuses it,
because each includes a credentialed write-gated connector, and `--without`
cannot avoid that, since a preset whose member was removed is refused
(§ `--with` Selection item 3). The same holds for `legal-suite` since
Notion's write tier is built (§ Legal and knowledge connector handlers,
"The write-gated mode"; M6 S1, agent-proposed, pending): one credentialed
write-gated member is enough to refuse the stack. `docusign-pandadoc-legal`
joins it with its PandaDoc write tier (M6 S2; its DocuSign writes since
M6 S3a), and `google-workspace-docs`
once its write tier is built.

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
   `xero-accounting`, `mercury-brex-treasury` and the `accounting-operations`
   practice, and whatever those depend on in turn. The result is deterministic
   (the requested references in the order given, then dependencies depth
   first, each manifest's `depends_on` in declaration order), deduplicated by Extension name (an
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
   connector server that cannot be proxied (`http`/`sse`) refuses the launch.
   ✓ A connector's credentials are never materialized: each declared target
   receives `ah_broker_ref:<svc>:<cred>`, and the session's egress broker,
   started before anything is materialized, holds the secrets and enforces the
   destination lock (M7d; "Delivered by M2, and what is not", items 1 and 2); a
   credential the broker cannot bind refuses the launch. Shielding is active
   on the local launch (M7f). In a `third_party_no_store` session a connector that
   declares a credential refuses the launch before anything is materialized
   (operator decision F3; see
   [Vault Sealing & OAuth2 Flows](#vault-sealing--oauth2-flows-ah-credentials)
   item 3).
   _(M8, agent-proposed, revised 2026-11-28, approved 2026-11-29 by operator
   (relayed by fm-mgr); not yet built: once the out-of-uid connector broker service serves
   connector hosts from the tenant vault, a `third_party_no_store` launch
   whose conditions in
   [The out-of-uid broker for connector hosts](#the-out-of-uid-broker-for-connector-hosts-m8)
   item 8 hold materializes its connectors on every launch path **without
   any credential**: no declared target receives a placeholder, no broker
   binds anything for the session, and the connectors' tools are marked
   cross-service (item 7). Their calls reach a SaaS account only as approved
   calls, which bind the connector's credentials in that service (item 6;
   operator, 2026-11-28 (relayed by fm-mgr)). M8 also makes every hand-off that starts the session elsewhere
   deliver the selection or refuse the task (item 8; ✓ built for the remote
   REST hand-off and `ah agent start` against a server, with D2 and D4 on
   them, M8 slice B1; the hosted placement is not), so the selection is
   never dropped on the way, for a connector or any other Extension: a hosted
   placement sends it unresolved for the executor to resolve at
   `ExecuteAgent`, a delivered bundle is at most 1 MiB, and a session under a
   third-party grant is refused a remote REST hand-off (decisions D3, D4 and
   D2, approved 2026-11-29 by operator (relayed by fm-mgr)). A
   launch that does not meet them is still refused before anything is
   materialized.)_

The four finance connectors (M4), the four marketing and CRM connectors
(M5) and the three legal and knowledge connectors (M6) are packaged as
built-in Extensions, and so are the three presets of § Department Preset
Bundles with the two practices they depend on. `--with` also works for any
installed Extension of those categories, and an installed Extension shadows
the built-in of the same name.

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
   `publication.approve`, `legal.approve`), the role spend envelope,
   and **Approve & Execute** / **Reject with Feedback** actions.

✓ Read-only parts of both, built in M6 (agent-proposed, pending human
approval). The Marketplace route (`webui/app/src/routes/(app)/marketplace.tsx`)
has a **Department Connectors** tab beside its Extensions tab. It reads the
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
(filtered by status, `pending` first) are shown as cards (decided by the actions below): the exact
arguments that run on approval (one row per leaf, values as JSON), the
requesting session, the approval-category badge, the amount, the approval
route (`routing.levels` with their people, who covers the amount, and the
notified level), escalations, the decision, and the execution state with its
receipt. A server that answers `404` (a multi-tenant server) is reported as
serving no proposals.

✓ The vault credential health badge and the role spend envelope, built in M6
by operator decision R (approved 2026-11-15: options (a) and (x); this
wording agent-proposed, pending human approval):

- Each connector card asks `GET /api/v1/extensions/{name}/credential-status`
  ([REST: Extensions](REST-Service/API.md#extensions)) and computes its badge
  from the answer, first rule that applies. The answer lists the session
  credentials (`[[credentials]]`) and the executor credentials
  (`[[executor_credentials]]`), each with its `role`, and every rule below
  applies to a credential of either role: a missing executor credential
  makes the card _Needs Setup_, because every approved write-gated call of
  the connector would then fail at execution (the operator's ruling on M4's
  QuickBooks credential-card question, option 1, approved 2026-11-23 by
  operator (relayed by fm-mgr); this wording agent-proposed, pending human
  approval). An entry without `role`, from a server that predates it, is a
  session credential.
  1. the Extension declares no credentials of either role: no badge
     (nothing to set up);
  2. the vault is `locked` or `unreadable`, or the request fails: no badge,
     and the card says the credential status is unavailable and why;
  3. a declared credential is `missing` or `ambiguous` (several vault
     entries share the name of a credential that declares no `service`,
     which a launch refuses; a connector's credentials always declare one),
     or a connector's
     sealed credential has no intersected host (the broker would release it
     nowhere): **Needs Setup**;
  4. a sealed OAuth credential's access token has `expired`: **Token
     Expired**. A stored refresh token does not change the badge, which
     reports the sealed state; a brokered launch (M7d) gives the session only
     the placeholder, and the session's broker refreshes the token on its
     first use and re-seals it
     ([Delivered by M2, and what is not](#delivered-by-m2-and-what-is-not));
  5. otherwise **Connected**.

  A server that answers `404` (multi-tenant, or one with no device vault) is
  shown as not reporting credential status, with no badge. The card lists
  each declared credential with its role, its state, its OAuth expiry and its
  intersected hosts; nothing on it is a secret, because the endpoint returns
  none. A server that predates `role` lists no executor credential; a card
  whose catalog entry declares executor credentials that such an answer
  omits says that this server does not report their status, and with no
  session credential it is not "nothing to set up".

- "The role spend envelope" (formerly "the remaining role spend envelope"):
  [Organizational-Context.md](Organizational-Context.md) keeps the envelope a
  per-request ceiling with no cumulative ledger, so there is no remaining
  balance to show. A proposal card shows what the `Proposal` contract
  carries about it: for a proposal with an amount, each route level's role
  and whether that role's per-request envelope for the proposal's
  capability (its `[org.spend]` entry for the innermost key among the
  capability, its connector capability and its top-level capability, capped
  by its total, else its total) covers the amount
  (`routing.levels[].role_covers`; amended 2026-11-28 by the capability
  model, approved by operator (relayed by fm-mgr)), beside the people who
  cover it
  (`covering`); for a proposal with no amount, that no spend envelope
  applies; for an `unrestricted` route (a workspace with no `[org]`), that no
  envelopes are configured. The contract carries whether an envelope covers
  the amount, not the envelope's figure, so no dollar ceiling is shown.

✓ **Approve & Execute** and **Reject with Feedback**, built in M6 by operator
decision Q (approved 2026-11-15: option (a); this wording agent-proposed,
pending human approval). A **pending** proposal's card offers both actions,
which call `POST /api/v1/proposals/{id}/approve` and `…/reject`
([REST: Proposals](REST-Service/API.md#proposals-write-gated-connector-tool-calls))
with the WebUI's own credential: the GUI token the Electron app adds, or in
a plain browser the session cookie with `Sec-Fetch-Site: same-origin`, which
the browser adds, and `X-AH-Requested-With: webui`, which the REST client
sends; see [Approval Proposals](#approval-proposals), "The WebUI decides as
the local owner" and "The WebUI's session cookie decides from the WebUI's own
page". A decided card offers neither.

- **Approve & Execute** asks for confirmation first, naming the tool and the
  amount, because the held call runs as soon as it is approved. An optional
  note goes with it.
- **Reject with Feedback** opens a feedback field. The feedback is the
  rejection's `note`, which the server requires, so the action stays
  disabled until the field holds non-blank text. It is recorded on the
  proposal and appended to its artifact, where the requesting agent reads
  it.
- While a decision is in flight both actions are disabled. The answer is
  the updated proposal, and the card re-renders from it: its status, the
  decision (who, which credential, when, the note) and the execution state
  with its receipt, a failed or ambiguous execution included. The queue is
  reloaded, so a proposal that left the current filter leaves the list.
- A refusal is shown on the card, beside the actions, with the server's
  reason: `403` (no credential the server accepts, such as an expired
  session's cookie, or an approval over the approver's spend envelope, which
  the server escalated), `409` (another
  decision came first: the queue is reloaded), `422` (no integration action
  is registered for the tool) and `400`. The card stays pending and can be
  decided again.

◐ The **Configure Credentials** wizard, built in M6 on operator decision H
(approved 2026-11-19: each credential is sealed under its declared
`service`) without in-browser sealing (this wording agent-proposed, pending
human approval). No endpoint lets a browser seal a service credential: the
vault is passphrase-locked and only `ah credentials add` seals one
([Vault Sealing & OAuth2 Flows](#vault-sealing--oauth2-flows-ah-credentials)).
Whether the WebUI should seal secrets itself (an endpoint that accepts a
secret or the vault passphrase, or that starts the provider sign-in on the
server) is an open operator question; until it is decided the wizard
guides the operator to the CLI and seals nothing:

- Each connector card has a **Configure Credentials** action that opens the
  wizard on the card. It lists every credential the manifest declares: the
  session credentials (`[[credentials]]`) and then the executor credentials
  (`[[executor_credentials]]`, "The executor's write credential" in
  [Extension Manifest Schema](#extension-manifest-schema-connector_policy--trigger_adapters)),
  each labelled with its role; an executor credential is shown as
  executor-only and write-scoped, used by the approved-call executor and
  never by a session. The declarations come from the connector catalog,
  whose entries carry them ([REST: Extensions](REST-Service/API.md#extensions)).
- For each credential the wizard shows the exact `ah credentials add`
  command that seals it, with a copy button, its declared scopes and how
  the command obtains the secret: an `oauth_subscription` credential runs
  the provider sign-in with the operator's registered `--client-id` where
  the CLI has a sign-in profile for the service, and otherwise prompts for
  a token obtained elsewhere; an `api_key` or `bearer_token` credential is
  prompted for in the terminal. The command is the catalog's, generated by
  the same function as the `ah workspace init --with` setup hint
  ([Workspace Templates](Workspace-Templates.md)), so the two surfaces word
  it identically: `--service` is the declared service, never the
  Extension's name, and `--client-id <ID>` is printed for every
  `oauth_subscription` credential, as the hint prints it (whether to print
  it only for services with a sign-in profile is an open operator question,
  recorded in the issue on connector hints and `--client-id`). The page has
  no field for a secret.
- Each credential's state, of either role, is the credential status the
  badge reads (decision R, above), matched by its name and `role`; the
  summary counts the ready credentials of each role (the operator's ruling
  of 2026-11-23 on M4's QuickBooks credential-card question, option 1; this
  wording agent-proposed, pending human approval). A connector that
  declares only executor credentials (QuickBooks, under the operator's
  option 4) therefore has its steps with their states, and its card shows
  _Needs Setup_ while `qbo-write-oauth` is not sealed; "nothing to set up"
  is said only when the manifest declares no credential of either role.
  Only against a server that predates `role`, whose answer lists no
  executor credential, is an executor credential's state shown as not
  reported by that server.
- **Re-check** reloads the credential status, and the card's badge with it.
  The server reuses one vault read for up to 15 seconds, so a credential
  sealed just before may show on a later re-check.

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
and M6, and the department presets; the triggers are later):

- Manifest schema, validation and `--with` selection: [`crates/ah-extensions/src/schema.rs`](../crates/ah-extensions/src/schema.rs), [`crates/ah-extensions/src/with_selection.rs`](../crates/ah-extensions/src/with_selection.rs)
- The exact-host rule shared by the manifest and the broker: [`crates/ah-domain-types/src/egress_host.rs`](../crates/ah-domain-types/src/egress_host.rs)
- OAuth sign-in, the sealed bundle and the broker hand-off: [`crates/ah-cli/src/credentials/service_oauth.rs`](../crates/ah-cli/src/credentials/service_oauth.rs), [`crates/ah-cli/src/credentials/service_credentials.rs`](../crates/ah-cli/src/credentials/service_credentials.rs)
- Destination lock: [`crates/ah-credential-broker/src/destination.rs`](../crates/ah-credential-broker/src/destination.rs); placeholder substitution and refresh: [`crates/ah-credential-broker/src/relay.rs`](../crates/ah-credential-broker/src/relay.rs)
- The per-session egress broker (M7c, decision F): [`crates/llm-api-proxy/src/connector_broker.rs`](../crates/llm-api-proxy/src/connector_broker.rs) (`ConnectorEgressBroker`), reusing the CA, leaf certificate and `CONNECT` decision of [`crates/llm-api-proxy/src/mitm.rs`](../crates/llm-api-proxy/src/mitm.rs) (`generate_ca`, `single_ca_server_config`, `decide_connect_with`); its bindings loaded from the vault under each connector credential's declared `service` (decision H) by `broker_bridge::load_connector_bindings` in [`crates/ah-cli/src/credentials/service_credentials.rs`](../crates/ah-cli/src/credentials/service_credentials.rs)
- The brokered launch (M7d, decisions F and G): the broker's start, CA file and stop in [`crates/ah-cli/src/agent/connector_broker_launch.rs`](../crates/ah-cli/src/agent/connector_broker_launch.rs) (`start_session_connector_broker`); the refusals, the placeholders in each inject target, the proxy and CA in the connectors' server environment and the REST hand-over in [`crates/ah-cli/src/agent/extensions_launch.rs`](../crates/ah-cli/src/agent/extensions_launch.rs) (`refuse_connectors_before_launch`, `inject_credentials_with`, `give_connector_servers_broker_access`, `apply_handed_off_connectors`); the launch order and the sandbox's port exception in [`crates/ah-cli/src/agent/start.rs`](../crates/ah-cli/src/agent/start.rs) (`start_connector_broker`); the listener's proxy secret in [`crates/llm-api-proxy/src/connector_broker.rs`](../crates/llm-api-proxy/src/connector_broker.rs) (`ProxySecret`); the server's hand-over in [`crates/ah-rest-server/src/extensions_consume.rs`](../crates/ah-rest-server/src/extensions_consume.rs) (`ConsumedExtensions::brokered_connectors`) and [`crates/ah-rest-server/src/executor.rs`](../crates/ah-rest-server/src/executor.rs)
- The stdio executor of approved calls (M7e, decision I) and the executor's write credential: the plan in [`crates/ah-extensions/src/approved_call.rs`](../crates/ah-extensions/src/approved_call.rs) (`plan_approved_call`, `tool_call_request`) and the `[[executor_credentials]]` table and its rules in [`crates/ah-extensions/src/schema.rs`](../crates/ah-extensions/src/schema.rs) (`ExtraManifest::executor_credentials`, `validate_executor_credentials`); the target choice, the session's profile and the outcome rules in [`crates/ah-rest-server/src/handlers/proposals.rs`](../crates/ah-rest-server/src/handlers/proposals.rs) (`execution_target`, `stdio_target`, `perform_stdio`); the MCP exchange and its classification in [`crates/ah-rest-server/src/operation_effects.rs`](../crates/ah-rest-server/src/operation_effects.rs) (`call_stdio_connector`); the sandbox and the call's broker in [`crates/ah-cli/src/extensions/connector_call.rs`](../crates/ah-cli/src/extensions/connector_call.rs) (`ah extensions connector-call`), over the broker core shared with the session's in [`crates/ah-cli/src/agent/connector_broker_launch.rs`](../crates/ah-cli/src/agent/connector_broker_launch.rs) (`start_connector_broker`)
- Approved execution by a built-in connector (M4/M5): the approved call and its claim in [`crates/ah-mcp-connector/src/approved.rs`](../crates/ah-mcp-connector/src/approved.rs) (`ApprovedCall`, read from `AH_CONNECTOR_APPROVED_CALL` by `cli::approved_call_from_env`), the marking of the one call in [`crates/ah-mcp-connector/src/server.rs`](../crates/ah-mcp-connector/src/server.rs) (`ToolCall::approved_execution`), each handler's dispatch to its write functions (`write` in each connector module); the plan's key (`ApprovedCallPlan::idempotency_key`, `APPROVED_CALL_ENV`) in [`crates/ah-extensions/src/approved_call.rs`](../crates/ah-extensions/src/approved_call.rs) and the variable set in [`crates/ah-cli/src/extensions/connector_call.rs`](../crates/ah-cli/src/extensions/connector_call.rs) (`server_environment`); the manifest refusal in [`crates/ah-extensions/src/schema.rs`](../crates/ah-extensions/src/schema.rs); the gateway's removal of the variable from a session's connector server in [`crates/ah-cli/src/extensions/gateway.rs`](../crates/ah-cli/src/extensions/gateway.rs) (`server_command`)
- Shield registry and tokenizer: [`crates/ah-active-proxy/src/shield/`](../crates/ah-active-proxy/src/shield/)
- Live shielding in the session's LLM proxy (M7f): the department walk in [`crates/llm-api-proxy/src/request_shield.rs`](../crates/llm-api-proxy/src/request_shield.rs) (`RequestShieldRuntime::with_department_patterns`), the components built from the launch flags in [`crates/llm-api-proxy/src/shielding_launch.rs`](../crates/llm-api-proxy/src/shielding_launch.rs); the shared resolution in [`crates/ah-extensions/src/gateway_launch.rs`](../crates/ah-extensions/src/gateway_launch.rs) (`connector_shield_patterns`, `is_handed_off_connector`); the launch's union and refusals in [`crates/ah-cli/src/agent/extensions_launch.rs`](../crates/ah-cli/src/agent/extensions_launch.rs) (`department_shield_for_launch`, `apply_handed_off_connectors`); the REST server's checks and hand-over in [`crates/ah-rest-server/src/extensions_consume.rs`](../crates/ah-rest-server/src/extensions_consume.rs) (`refuse_connector_set_on_server_launch`, `ServerLaunchRoute`), the image launch's route in [`crates/ah-rest-server/src/starting_point_image_launcher.rs`](../crates/ah-rest-server/src/starting_point_image_launcher.rs) (`ProviderNativeImageLauncher::may_run_in_delegated_vm`) and the wrapper's flags in [`crates/ah-cli/src/agent_launchers.rs`](../crates/ah-cli/src/agent_launchers.rs) (`secret_shielding_launch_args`)
- Tool-tier decision: [`crates/ah-extensions/src/capability.rs`](../crates/ah-extensions/src/capability.rs) (`evaluate_connector_tool`)
- Proposals (artifact, approver credential directory, routing, authority, state machine): [`crates/ah-extensions/src/proposal/`](../crates/ah-extensions/src/proposal/); escalation levels: [`crates/ah-org-context/src/lib.rs`](../crates/ah-org-context/src/lib.rs) (`OrgContext::escalation_levels`)
- The proposal store (both database backends): the tables and their compare-and-swap writes in [`crates/ah-local-db/src/connector_proposals.rs`](../crates/ah-local-db/src/connector_proposals.rs) and migration `20261113000900_connector_proposals`, the state machine over them in [`crates/ah-rest-server/src/proposal_store.rs`](../crates/ah-rest-server/src/proposal_store.rs); the hosted floor in `UNSERVED_TENANT_TABLES` ([`crates/ah-migrate/src/lib.rs`](../crates/ah-migrate/src/lib.rs)) and its boot check ([`crates/ah-rest-server/src/dependencies.rs`](../crates/ah-rest-server/src/dependencies.rs))
- Gateway endpoint, proposal reads and approve/reject with execution: [`crates/ah-rest-server/src/handlers/proposals.rs`](../crates/ah-rest-server/src/handlers/proposals.rs); the shared effect executor: [`crates/ah-rest-server/src/operation_effects.rs`](../crates/ah-rest-server/src/operation_effects.rs)
- The connector server framework (M4): [`crates/ah-mcp-connector/`](../crates/ah-mcp-connector/) (`server.rs` the stdio MCP server, `handler.rs` the handler trait, `http.rs` the proxy-aware client, `cli.rs` the command line; `test_support.rs`, built only with `test-hooks`, holds the fixture-replay server and the intercepting proxy fixture)
- The finance connectors (M4): [`crates/ah-mcp-connector/src/connectors/`](../crates/ah-mcp-connector/src/connectors/) (one module per connector; `normalize.rs` the record shapes); the packages: [`ah-lib/extensions/stripe-finance/`](../ah-lib/extensions/stripe-finance/), [`quickbooks-accounting/`](../ah-lib/extensions/quickbooks-accounting/), [`xero-accounting/`](../ah-lib/extensions/xero-accounting/), [`mercury-brex-treasury/`](../ah-lib/extensions/mercury-brex-treasury/)
- The marketing and CRM connectors (M5): `hubspot.rs`, `salesforce.rs` (bounded SOQL), `google_analytics.rs` (CTR anomaly detection) and `cms_social.rs` (local preview) in the same directory, with the shared JSON client `JsonApi` in `support.rs`; the packages: [`ah-lib/extensions/hubspot-crm/`](../ah-lib/extensions/hubspot-crm/), [`salesforce-crm/`](../ah-lib/extensions/salesforce-crm/), [`google-analytics-search-console/`](../ah-lib/extensions/google-analytics-search-console/), [`cms-social-publisher/`](../ah-lib/extensions/cms-social-publisher/)
- The legal and knowledge connectors (M6): `google_workspace.rs` (Docs as Markdown), `notion.rs` (the Markdown mirror, and since M6 S1 the two write functions), `docusign_pandadoc.rs` (since M6 S2 also the two PandaDoc write functions, and since M6 S3a the two DocuSign ones) and `contract_clauses.rs` (the clause diff), with the Markdown rendering in `markdown.rs`; the packages: [`ah-lib/extensions/google-workspace-docs/`](../ah-lib/extensions/google-workspace-docs/), [`notion-knowledge/`](../ah-lib/extensions/notion-knowledge/), [`docusign-pandadoc-legal/`](../ah-lib/extensions/docusign-pandadoc-legal/), and the preset [`legal-suite/`](../ah-lib/extensions/legal-suite/). Built for Notion (M6 S1): its write-gated mode, `notion-write-token` and the write functions `update_page_properties` and `create_database_row` of § Legal and knowledge connector handlers, "Write tools" (agent-proposed, pending). Built for PandaDoc (M6 S2): `docusign-pandadoc-legal`'s write-gated mode, `pandadoc-write-oauth` and the write functions `create_document_from_template` and `send_document` in `docusign_pandadoc.rs`. Built for DocuSign (M6 S3a): the two rules and the write functions `create_draft_envelope` and `send_envelope` (`draft_envelope_request` and `envelope_path` check the arguments), reachable only over a DocuSign client a test constructs. Not built: those of the Google Workspace tool, which go in the same module and manifest, and `docusign-write-oauth` with DocuSign's move to no session credential (M6 S3b)
- The finance and marketing presets and their practices (decision K): [`ah-lib/extensions/finance-suite/`](../ah-lib/extensions/finance-suite/), [`marketing-suite/`](../ah-lib/extensions/marketing-suite/), [`accounting-operations/`](../ah-lib/extensions/accounting-operations/) and [`marketing-operations/`](../ah-lib/extensions/marketing-operations/); each practice's skill is a copy of its `ah-lib/skills/` file with the links re-rooted
- The Department Connector catalog (M6): [`crates/ah-rest-server/src/handlers/connector_catalog.rs`](../crates/ah-rest-server/src/handlers/connector_catalog.rs) (served by `list_extensions` in `workspace_templates.rs`), its wire types in [`crates/ah-rest-api-contract/src/connector_catalog.rs`](../crates/ah-rest-api-contract/src/connector_catalog.rs); the WebUI tab in [`webui/app/src/components/marketplace/DepartmentConnectors.tsx`](../webui/app/src/components/marketplace/DepartmentConnectors.tsx) and `ConnectorProposalCard.tsx`, over the view-models `department-connectors-vm.ts` and `connector-proposal-card-vm.ts` in `webui/app/src/viewmodel/`
- The credential status (M6, decision R): [`crates/ah-rest-server/src/handlers/connector_credentials.rs`](../crates/ah-rest-server/src/handlers/connector_credentials.rs) (the projection of the session and the executor credentials, each with its `role`, in `credential_status`, and the handler), the secret-free vault read and its cache in [`crates/ah-rest-server/src/service_credential_status.rs`](../crates/ah-rest-server/src/service_credential_status.rs), the release rule it shares with the broker binding in [`crates/ah-domain-types/src/egress_host.rs`](../crates/ah-domain-types/src/egress_host.rs) (`credential_release_hosts`); the badges in `connector-credential-health-vm.ts` and the role spend envelope in `connector-proposal-card-vm.ts` (`spendEnvelope`)
- The Configure Credentials wizard (M6, decision H; no in-browser sealing): the shared command in [`crates/ah-extensions/src/schema.rs`](../crates/ah-extensions/src/schema.rs) (`Credential::add_command`, also the `ah workspace init --with` hint's), the catalog's declared credentials in [`crates/ah-rest-server/src/handlers/connector_catalog.rs`](../crates/ah-rest-server/src/handlers/connector_catalog.rs) (`declared_credentials`) and their wire type `ConnectorDeclaredCredentialNode`; the wizard in [`webui/app/src/components/portal/ConfigureCredentialsWizard.tsx`](../webui/app/src/components/portal/ConfigureCredentialsWizard.tsx) over `webui/app/src/viewmodel/configure-credentials-vm.ts`, opened from each card of `DepartmentConnectors.tsx`
- The stdio interceptor and `ah proposals`: [`crates/ah-cli/src/extensions/gateway.rs`](../crates/ah-cli/src/extensions/gateway.rs), [`crates/ah-cli/src/proposals_cmd.rs`](../crates/ah-cli/src/proposals_cmd.rs); launch wiring: [`crates/ah-extensions/src/gateway_launch.rs`](../crates/ah-extensions/src/gateway_launch.rs)
- Where a connector's server is found (decision S): `resolve_connector_server` in [`crates/ah-extensions/src/gateway_launch.rs`](../crates/ah-extensions/src/gateway_launch.rs), called by the gateway (`load_connector`, `connector_server_program` in `gateway.rs`) with the origin `LayeredExtensionStore::resolve` reports ([`crates/ah-extensions/src/builtin.rs`](../crates/ah-extensions/src/builtin.rs)). Shipping it beside `ah`: the `ah` derivations and `ah-mcp-connector-portable` in [`nix/packages.nix`](../nix/packages.nix), [`nix/macos-app.nix`](../nix/macos-app.nix), the stagers and packagers under [`scripts/`](../scripts/), the nfpm and Homebrew manifests under [`packaging/`](../packaging/) and [`electron-app/electron-builder.yml`](../electron-app/electron-builder.yml); the production-build check in [`scripts/verify-package-completeness.sh`](../scripts/verify-package-completeness.sh)

## Key Integration Tests

- [`service_credentials.rs`](../crates/ah-cli/src/credentials/service_credentials.rs) `test_service_credential_oauth_bundle_seals_and_refreshes_in_broker`: PKCE sign-in against a loopback mock issuer, sealing, out-of-process refresh of an expired token with rotation re-sealed, and no refresh token in anything the sandbox is given
- [`destination.rs`](../crates/ah-credential-broker/src/destination.rs) `test_egress_broker_refuses_credential_substitution_on_non_allowlisted_host`, and the SNI/Host, case, trailing-dot, punycode, userinfo and redirect tables beside it
- [`connector_egress_broker.rs`](../crates/llm-api-proxy/tests/connector_egress_broker.rs) `e2e_connector_broker_releases_the_secret_only_to_an_allowlisted_host_over_tls`, `a_placeholder_outside_header_values_is_refused_by_the_running_broker`, `the_broker_does_not_carry_the_credential_through_an_off_host_redirect`, `the_broker_verifies_the_upstream_certificate`, `a_connect_to_a_host_no_connector_allows_is_refused`, `a_tunnel_carries_requests_to_its_connect_host_only`: the real broker in front of loopback HTTPS servers, driven by a client given only the proxy, the per-session CA and the placeholder. The allowlisted host receives the sealed secret and nothing else does; placeholders outside header values, SNI/`Host` disagreement and a trailing-dot `Host` are refused locally with the lock's id; an off-host redirect (sibling, protocol-relative, unrelated, the same host on another port) is withheld while a same-host one passes; inside a tunnel every request, with or without a placeholder and on every request of a kept-alive connection, must name the `CONNECT` host in its SNI, its one `Host` and any absolute-form target, and the upstream receives the broker's own framing (`Content-Length`, never the client's `Transfer-Encoding`); an upstream certificate from an untrusted root or from the per-session CA is refused before any request; a `CONNECT` to an unlisted host, an IP literal or another port is refused without dialling
- [`connector_broker_vault.rs`](../crates/ah-cli/tests/connector_broker_vault.rs) `the_broker_refreshes_an_expired_oauth_token_and_reseals_it` (M7c, decision H): the built-in `xero-accounting` session credential (`quickbooks-accounting`'s until QuickBooks stopped declaring one under operator option 4), sealed in a real temporary vault with an expired access token, is bound under its declared service (not a same-named entry sealed under the Extension's name) and served by the running broker; the first request makes one refresh to a loopback mock issuer, the API receives the new access token, the rotated grant is re-sealed before the request is released, a second request makes no second refresh, and no token reaches the client
- [`connector_broker_launch.rs`](../crates/ah-cli/tests/connector_broker_launch.rs) `e2e_brokered_connector_session_holds_only_placeholders`, `the_sandbox_calling_the_saas_host_directly_gets_only_the_placeholder` (M7d): `ah claude` in the real sandbox with a write-gated connector whose static key and OAuth bundle are sealed in a real vault launches; the agent's environment, the connector server's `/proc/self/environ`, the injected file, the session keychain and the MCP configuration hold placeholders and no secret in any encoding of the leak oracle; the connector's read-only call reaches a loopback mock SaaS with the real secrets through the broker, and a direct call from the sandbox carries only the placeholder
- [`extensions_launch.rs`](../crates/ah-cli/src/agent/extensions_launch.rs) `test_write_gated_connector_with_brokered_credential_is_launched`, `a_brokered_credential_that_cannot_be_bound_is_refused_at_launch`, `handed_off_connectors_are_brokered_by_the_launch`, `test_write_gated_connector_with_cleartext_credential_is_refused_at_launch`, and [`task_create_extensions_consume.rs`](../crates/ah-rest-server/tests/task_create_extensions_consume.rs) `a_write_gated_connector_with_a_brokered_credential_is_materialized_at_task_launch`, `a_write_gated_connector_with_a_cleartext_credential_is_refused_at_task_launch` (M7d, decision C lifted): placeholders in the env, file and keychain targets and the broker's proxy and CA on the connector's server; a credential missing from the vault, an empty host intersection and a broker that cannot start each refuse the launch naming the connector and credential; a launch without a broker, and a REST role set, still refuse the cleartext credential
- [`connector_proposals.rs`](../crates/ah-rest-server/tests/connector_proposals.rs) `approving_a_proposal_for_a_stdio_connector_runs_the_call_once`, `a_stdio_connector_that_dies_after_the_call_is_ambiguous_and_never_resent`, `an_approval_with_no_action_and_no_stdio_server_is_refused_unclaimed` (M7e): with no integration action registered, an approval starts the store's command (never the workspace's copy) through the server's `ah extensions connector-call` with a plan carrying the session's sandbox profile, sends one `tools/call` keyed by the proposal id, and refuses a replay; a concurrent double approval runs once; a server that reads the call and exits is `ambiguous` and never started again, unless the tool is declared `idempotent` (three sends); one that never answers `initialize` is `dispatch_failed` and retried by approving again; an `http`-only connector is refused unclaimed
- [`connector_approved_call.rs`](../crates/ah-cli/tests/connector_approved_call.rs) `the_stdio_executor_starts_only_the_store_declared_command_with_brokered_credentials`, `an_approved_write_uses_the_executor_write_credential`, and [`connector_broker_launch.rs`](../crates/ah-cli/tests/connector_broker_launch.rs) `the_session_never_sees_the_executor_write_credential` (M7e): the real `ah` runs the approved call's server in a new sandbox (the approver credential hidden, the host's processes invisible, a private home) with only the executor credential's placeholder and the call's broker, and the loopback mock SaaS receives the write key; the session's broker substitutes the read key and refuses the executor credential's placeholder; a real brokered session launch carries the executor credential nowhere
- [`connector_builtin_approved_call.rs`](../crates/ah-cli/tests/connector_builtin_approved_call.rs) (M4/M5): approving a call held for the built-in `stripe-finance`, `quickbooks-accounting`, `xero-accounting`, `hubspot-crm` or `cms-social-publisher` runs it through the real executor and the production `ah-mcp-connector` beside `ah`: the loopback mock SaaS receives the write once with the executor credential, Stripe's refund and Xero's draft bill with the proposal id as their `Idempotency-Key` and QuickBooks' journal entry with it as `requestid`; `approving_a_held_quickbooks_read_runs_it_once_and_returns_the_records` (M4, operator option 4): an approved QuickBooks read reaches Intuit once, as one `GET` with the executor's `qbo-write-oauth`, and its normalised records are in the REST `Proposal`'s receipt and the artifact's `## Execution receipt` in the session's workspace, with no token in either; [`finance_gateway_policy.rs`](../crates/ah-mcp-connector/tests/finance_gateway_policy.rs) `the_packaged_quickbooks_policy_holds_every_read_and_sends_nothing`: through the production gateway with the packaged policy, a session's QuickBooks reads are held as pending `spend.approve` proposals with nothing sent to Intuit; `the_builtin_quickbooks_connector_launches_with_no_credential` in [`extensions_launch.rs`](../crates/ah-cli/src/agent/extensions_launch.rs): a launch with the built-in `quickbooks-accounting` binds, materializes and injects no QuickBooks credential and starts no broker; `a_session_side_quickbooks_read_is_not_executed` and `the_executors_keyed_quickbooks_read_runs_once` in [`approved_execution.rs`](../crates/ah-mcp-connector/tests/approved_execution.rs); `approving_a_held_wordpress_queue_read_runs_it_once_and_returns_the_posts` (M5, operator option 2; pending with its Spec Changes entry): an approved `wordpress.posts.list` of the scheduled queue reaches WordPress.com once, as one `GET` with the executor's `wordpress-com-write-oauth` and no other executor token, and its normalised posts are in the REST `Proposal`'s receipt and the artifact's `## Execution receipt` under `departments/marketing/inbox/wordpress/reads/`, with no token in either; `the_builtin_cms_social_connector_launches_with_no_wordpress_credential` in [`extensions_launch.rs`](../crates/ah-cli/src/agent/extensions_launch.rs): a launch with the built-in `cms-social-publisher` binds only the Webflow, X and LinkedIn session credentials and materializes no WordPress.com variable, placeholder or credential name; `a_session_side_wordpress_read_is_not_executed` and `the_executors_keyed_wordpress_read_runs_once` in [`approved_execution.rs`](../crates/ah-mcp-connector/tests/approved_execution.rs); [`connector_gateway_cli.rs`](../crates/ah-cli/tests/connector_gateway_cli.rs) `the_gateway_never_passes_the_approved_call_variable_to_the_server`: a gateway whose own environment carries `AH_CONNECTOR_APPROVED_CALL` starts the connector's server without it; [`approved_execution.rs`](../crates/ah-mcp-connector/tests/approved_execution.rs): the binary runs a write only in a process started with `AH_CONNECTOR_APPROVED_CALL`, for the one call carrying that key in `params._meta`, so a session-side call carrying the key is refused and sends nothing; `each_finance_handler_runs_a_write_only_as_an_approved_execution` and `each_marketing_handler_runs_a_write_only_as_an_approved_execution` in [`finance_write_functions.rs`](../crates/ah-mcp-connector/tests/finance_write_functions.rs) and [`marketing_write_functions.rs`](../crates/ah-mcp-connector/tests/marketing_write_functions.rs)
- [`connector_gateway_cli.rs`](../crates/ah-cli/tests/connector_gateway_cli.rs) `e2e_proposals_approve_executes_against_a_stdio_connector` (M7e): the gateway holds a refund and `ah proposals approve` runs it once against the stdio connector the server starts in a fresh sandbox, with the receipt appended to the artifact
- [`connector_egress_broker.rs`](../crates/llm-api-proxy/tests/connector_egress_broker.rs) `the_broker_admits_only_a_client_holding_the_session_proxy_secret` (M7d): without the session's proxy secret every `CONNECT`, to an allowed host or not, is answered `407` and nothing is dialled
- [`connector_egress_broker.rs`](../crates/llm-api-proxy/tests/connector_egress_broker.rs) `a_placeholder_outside_the_authenticating_header_is_refused_by_the_running_broker`, `an_upstream_that_reflects_the_credential_does_not_hand_it_to_the_client`, `a_reflected_secret_split_across_body_chunks_is_still_caught` (§ Destination lock rules 3 and 6): a placeholder in any header but `Authorization: Bearer` is refused and the upstream receives nothing; an upstream that reflects the substituted `Authorization` header into an error body or a response header, raw, base64, base64url, hex, percent- or JSON-escaped, or split across two chunks of a chunked body, is answered `502 connector_broker_response_echoes_credential` and the client receives the secret in none of those forms; an answer under an unreadable content coding is refused, and the upstream is asked for `identity`
- [`relay.rs`](../crates/ah-credential-broker/src/relay.rs) `a_placeholder_outside_the_credentials_auth_header_is_refused_before_the_secret_is_read`, `a_named_auth_header_binding_is_honoured_and_each_binding_keeps_its_own_header`, and [`echo.rs`](../crates/ah-credential-broker/src/echo.rs): the header binding's refusals with the lend counter at zero, and the response check's encodings, alignments, escapes and limits
- [`escape.rs`](../crates/ah-credential-broker/src/escape.rs) `test_department_shield_patterns_tokenize_iban_ein_and_crm_pii`: department data is tokenized before the outbound LLM request and cannot be rehydrated in a `third_party_no_store` session
- [`department_shield_live.rs`](../crates/llm-api-proxy/tests/department_shield_live.rs) `e2e_connector_tool_results_are_tokenized_before_the_provider_sees_them`: the real `raw-tls-mitm-launch` process, given the shipped finance connectors' patterns as `--shield-department-pattern`, between a stand-in agent and a recording provider. A tool result carrying an IBAN, a routing number, an EIN and a contact email reaches the provider as four distinct tokens and in no encoding of any value, and in a trusted-local session the provider's answer naming them reaches the agent with the values; `department_and_secret_tokens_share_one_rehydrator`: a declared secret and an IBAN in one request are restored by the one rehydrator in a trusted-local session, and a `third_party_no_store` session has none
- [`extensions_launch.rs`](../crates/ah-cli/src/agent/extensions_launch.rs) `the_launch_passes_the_union_of_connector_shield_patterns_to_the_proxy`, `a_connector_with_shield_patterns_is_refused_without_a_shielding_proxy`: two connectors' overlapping patterns become one deduplicated `--shield-department-pattern` list on the proxy's command line, an unknown name refuses the launch before anything is materialized, and a launch whose traffic bypasses the proxy is refused only when a connector declares patterns
- [`task_create_extensions_consume.rs`](../crates/ah-rest-server/tests/task_create_extensions_consume.rs) `a_rest_task_hands_its_shield_pattern_connector_to_the_launcher`, `a_rest_task_set_hands_over_shield_pattern_connectors_and_a_role_set_refuses_them`, `an_unloadable_neighbour_does_not_hide_a_shield_pattern_connector`: the production task executor starts a REST task whose connector declares patterns, materializes it and hands its Extension directory to the launcher it spawns; the server's resolution and its consumption allow and hand over such a connector in the task's set on a launch the server runs itself, allow it when the task is handed off over REST, refuse it before provisioning when the task may run in a delegated VM, refuse it in a role's set, refuse an unknown pattern name before anything is materialized, and hand over nothing for a connector declaring neither credential nor pattern; an Extension of the set that does not load does not hide the connector from the check
- [`connector_shield_handed_off_launch.rs`](../crates/ah-cli/tests/connector_shield_handed_off_launch.rs) `a_handed_off_connectors_patterns_shield_the_rest_launched_session`, `a_handed_off_connector_with_patterns_is_refused_without_the_shielding_proxy`: the real `ah claude` started as the REST server starts its launcher, handed a connector declaring `iban` and `routing_number`, wraps the agent in the real `llm-api-proxy` with one `--shield-department-pattern` each, and a tool result carrying an IBAN and a routing number reaches a recording provider as tokens only; with request capture off the same launch is refused, naming the patterns, before the agent starts; `a_remote_rest_handoff_delivers_the_connector_and_the_target_session_is_shielded` (S2): a task naming that connector, started on a real server from an image starting point that hands it to a second real server over REST, is handed off rather than refused, the second server hands the connector to its launcher, and the real `ah claude` run on that hand-over lets only tokens reach the provider
- [`connector_shield_image_handoff.rs`](../crates/ah-rest-server/tests/connector_shield_image_handoff.rs) `a_pattern_declaring_connector_is_refused_a_delegated_vm_launch_before_the_launcher_runs`, `a_launch_that_may_delegate_after_the_check_is_refused_before_the_launcher_runs` (S2): a task whose image launch may run the session in a delegated cloud VM is refused a pattern-declaring connector before the launcher runs (one declaring none is launched), and provisioning refuses a launch that may delegate when the check before it assumed it would not
- [`gateway_launch.rs`](../crates/ah-extensions/src/gateway_launch.rs) `connector_shield_patterns_are_the_resolved_union_and_refuse_unknown_names`, `handed_off_connectors_are_the_credentialed_and_the_pattern_declaring_ones`, and [`extensions_launch.rs`](../crates/ah-cli/src/agent/extensions_launch.rs) `handed_off_connectors_add_their_shield_patterns_to_the_proxy`: the one shared resolution, what a REST server's task launch hands over, and the launcher adding the handed-over patterns to its own on the proxy's command line
- [`extensions_launch.rs`](../crates/ah-cli/src/agent/extensions_launch.rs) `a_third_party_no_store_session_follows_the_decided_broker_rule`, [`task_create_extensions_consume.rs`](../crates/ah-rest-server/tests/task_create_extensions_consume.rs) `a_third_party_task_with_a_credentialed_connector_is_refused_at_launch`, [`connector_shield_remote_executor.rs`](../crates/ah-cli/tests/connector_shield_remote_executor.rs) `a_remote_executor_launch_of_a_credentialed_connector_is_refused_in_a_third_party_session` (decision F3): under a third-party grant a read-only connector declaring a credential is refused by the local launch with nothing materialized or injected, by the REST server before provisioning (task set and role set) and at consumption, and on both remote executor kinds before argument validation; a connector without a credential under the grant, and the credentialed one in a trusted-local session, launch
- [`gateway_launch.rs`](../crates/ah-extensions/src/gateway_launch.rs) `an_executor_only_connector_is_refused_in_a_third_party_session`, [`extensions_launch.rs`](../crates/ah-cli/src/agent/extensions_launch.rs) `an_executor_only_connector_is_refused_in_a_third_party_no_store_session`, [`task_create_extensions_consume.rs`](../crates/ah-rest-server/tests/task_create_extensions_consume.rs) `a_third_party_task_with_an_executor_only_connector_is_refused_at_launch`, [`connector_shield_remote_executor.rs`](../crates/ah-cli/tests/connector_shield_remote_executor.rs) `a_remote_executor_launch_of_quickbooks_is_refused_in_a_third_party_session` (M8 slice A): under a third-party grant a connector declaring only `[[executor_credentials]]`, and the built-in `quickbooks-accounting`, are refused like any credentialed connector: by the shared function, by the local launch with nothing materialized or injected, by the REST server before provisioning (task set and role set) and at consumption, and on both remote executor kinds; without the grant the executor-only connector launches with no executor credential bound into the session, and a connector with no credential of either kind launches under the grant
- [`connector_shield_remote_executor.rs`](../crates/ah-cli/tests/connector_shield_remote_executor.rs) `a_remote_executor_launch_with_a_shield_pattern_connector_is_refused`: the `ah` binary refuses a pattern-declaring connector on `--sandbox-type vm` and `devcontainer` before argument validation, and lets one declaring none past the check
- [`gateway.rs`](../crates/ah-cli/src/extensions/gateway.rs) `a_tokenized_argument_is_refused_in_a_third_party_no_store_session`: in a `third_party_no_store` session a read-only or write-gated call carrying a token reaches neither the connector nor the proposal store; in a trusted-local session it is forwarded or held
- [`gateway.rs`](../crates/ah-cli/src/extensions/gateway.rs) `test_connector_gateway_allows_read_only_and_rejects_forbidden_tools`: drives the production stdio proxy (`run_proxy`, which decides on `evaluate_connector_tool`) in front of a recording stdio connector. Read-only tools reach the connector and its answers (an error included) reach the agent unchanged; forbidden tools (Stripe payouts, transfers, account deletion, a treasury connector's catch-all) and unclassified names are refused and never reach it; a write-gated tool is held, not forwarded
- [`gateway.rs`](../crates/ah-cli/src/extensions/gateway.rs) `test_gateway_tools_list_hides_forbidden_and_unclassified_tools` (with `every_page_of_a_paginated_tools_list_is_filtered`, `only_answers_to_the_agents_tools_list_requests_are_rewritten` and `an_unparseable_tools_list_answer_fails_closed`): `tools/list` through the production proxy lists exactly the read-only and write-gated tools, each byte for byte the connector's, on every page; other connector output is relayed byte-identical; an answer that cannot be filtered becomes an error; a hidden tool is still refused when called
- [`connector_gateway_cli.rs`](../crates/ah-cli/tests/connector_gateway_cli.rs) `e2e_gateway_tools_list_through_the_ah_binary_lists_only_callable_tools`: the same through the `ah` binary
- [`connector_gateway_cli.rs`](../crates/ah-cli/tests/connector_gateway_cli.rs) `a_builtin_connectors_server_runs_only_from_beside_ah`, `an_installed_connectors_command_keeps_the_ordinary_resolution` (decision S): the `ah` binary, installed in a directory of its own with an `ah-mcp-connector` stand-in first on `PATH`, refuses a built-in connector naming the path beside `ah` while nothing beside it, and then starts only the file beside it; an installed Extension's bare `ah-mcp-connector` is started from `PATH` although a server ships beside `ah`. [`gateway_launch.rs`](../crates/ah-extensions/src/gateway_launch.rs) `a_builtin_connectors_server_resolves_beside_ah` and the tests beside it cover the resolution rule itself (the canonical directory of a linked `ah`, a server beside only the link refused, a relative `ah`, the commands that keep the ordinary resolution)
- [`verify-package-completeness.sh`](../scripts/verify-package-completeness.sh) (decision S): a package's `ah-mcp-connector`, found beside its real `ah` (or extracted from a `.deb`, `.rpm` or tarball, or run in a Docker image), must refuse the test-only `fixture` connector with a usage error and list no test connector; `just verify-portable-ah-mcp-connector` runs the check on the release's portable binary
- [`lib.rs`](../crates/ah-org-context/src/lib.rs) `test_write_gated_tool_creates_proposal_artifact_and_routes_to_escalation_chain`: a held refund and a CMS post write their artifacts under `departments/<dept>/outbox/`, check the role spend envelope, escalate past an envelope to the next chain level and notify the chain, with the connector never called
- [`workspace_cmd.rs`](../crates/ah-cli/src/workspace_cmd.rs) `test_approving_proposal_executes_effect_once_with_idempotency_receipt`: `ah proposals approve` executes the held call once under the proposal id, appends the receipt, and refuses a replay
- [`connector_gateway_cli.rs`](../crates/ah-cli/tests/connector_gateway_cli.rs) `e2e_gateway_holds_write_calls_and_proposals_approve_runs_them_once`: the same through the `ah` binary, with the stdio gateway in front of a stand-in MCP server
- [`connector_proposal_store.rs`](../crates/ah-rest-server/tests/connector_proposal_store.rs) `proposal_store_on_sqlite`, `proposal_store_on_postgres`: on both database backends, concurrent approvals claim an effect once, concurrent take-overs of a lapsed claim claim it once, a superseded executor's outcome is refused and kept in the effect log, and proposals and claims are read back after the database is reopened (with the storage-level [`connector_proposals.rs`](../crates/ah-local-db/tests/connector_proposals.rs) beneath it)
- [`connector_proposals.rs`](../crates/ah-rest-server/tests/connector_proposals.rs) `a_principal_known_only_by_a_chat_binding_decides_as_that_person`, `an_inactive_or_foreign_tenant_chat_binding_decides_nothing`, `the_account_match_wins_over_a_chat_binding` (M7b): on the real SQLite proposal store with real chat-binding rows, a signed-in principal no `ah_user_ids` lists decides as the person its active chat binding in the caller's tenant names (the effect runs once); a revoked binding and one recorded for another tenant decide nothing (`403`, the proposal unchanged); a principal whose account and chat binding name different people is decided as the account's person, and the grantee resolver resolves it to the same person
- [`connector_proposals.rs`](../crates/ah-rest-server/tests/connector_proposals.rs) `a_claim_left_by_a_stopped_server_is_recovered_from_the_database_after_a_restart`: a server restarted over the database recovers a stopped server's claims, never re-sending an effect to a non-idempotent receiver
- [`hosted_rls_boot.rs`](../crates/ah-rest-server/tests/hosted_rls_boot.rs) `hosted_connector_proposals_are_unserved_and_tenant_floored`: on hosted PostgreSQL the request login reaches neither table, the tenant floor keeps one organization's proposals from another's, and the boot refuses a drifted posture
- [`stdio_server.rs`](../crates/ah-mcp-connector/tests/stdio_server.rs) `stdio_initialize_list_and_call_round_trip_through_the_binary`, `malformed_json_rpc_is_answered_and_the_server_keeps_serving`, `the_binary_refuses_bad_command_lines_and_unknown_connectors_without_writing_to_stdout`: the built `ah-mcp-connector` binary over real pipes. It covers the lifecycle, `tools/list` with input schemas, `tools/call` results, tool errors and protocol errors, each malformed input's JSON-RPC error with serving continuing, and command-line refusals that leave stdout empty
- [`proxy_and_ca.rs`](../crates/ah-mcp-connector/tests/proxy_and_ca.rs) `the_client_reaches_the_api_through_https_proxy_trusting_the_extra_ca`, `without_the_extra_ca_the_intercepting_proxy_is_refused`, `only_https_proxy_routes_the_client_and_no_proxy_cannot_bypass_it`, `the_api_base_cannot_be_overridden_at_run_time`, `the_replay_server_answers_fixtures_records_requests_and_redirects_are_not_followed`: a TLS-intercepting `CONNECT` proxy with a per-test CA stands in for the broker. The client reaches the API only through `HTTPS_PROXY`, trusts the extra CA and no other, sends the credential as a bearer header, and is not redirected by any environment variable, argument or path
- [`finance_connectors.rs`](../crates/ah-mcp-connector/tests/finance_connectors.rs): each finance connector, through the built binary and an intercepting proxy replaying hand-authored fixtures, lists exactly its manifest's tiers in each mode, calls each read endpoint with the bearer credential and normalises the answer; a write tool is never executed and a missing credential sends nothing
- [`finance_write_functions.rs`](../crates/ah-mcp-connector/tests/finance_write_functions.rs): each write function sends exactly the approved request with the idempotency key, and refuses (sending nothing) a non-USD charge, an unbalanced entry or a draft whose lines do not sum to the approved total
- [`finance_gateway_policy.rs`](../crates/ah-mcp-connector/tests/finance_gateway_policy.rs): the production gateway proxy with the packaged `stripe-finance` policy in front of the binary passes a read, refuses a payout and holds a refund as a `spend.approve` proposal on a real server
- [`builtin.rs`](../crates/ah-extensions/src/builtin.rs) `finance_connector_tests`: the four packages validate, the treasury connector has no write tier, write tools route to `spend.approve` with their amount fields, shield patterns resolve, `--with` expands each, and a launch path that cannot broker refuses each credentialed write-gated one (decision C; M7d brokers the local and REST launches); `test_accounting_operations_practice_wraps_the_skill` and `test_with_finance_suite_expands_to_the_practice_and_four_connectors`: the practice is an opt-in `practice` whose one skill is `Accounting-Operations.md`, and `--with finance-suite` selects exactly the preset, the four connectors and the practice, whose launch decision C refuses where nothing brokers it
- [`marketing_connectors.rs`](../crates/ah-mcp-connector/tests/marketing_connectors.rs): each marketing and CRM connector, through the built binary and an intercepting proxy replaying hand-authored fixtures, lists exactly its manifest's tiers in each mode, reaches each read endpoint with its own bearer credential and normalises the answer (pipeline summary, CTR regressions, local preview sending nothing); the Salesforce connector sends nothing; a write tool is never executed, a staging-draft tool is listed in no mode and never run (decision P), and a missing credential sends nothing
- [`marketing_write_functions.rs`](../crates/ah-mcp-connector/tests/marketing_write_functions.rs): each write function sends exactly the approved request and returns its idempotency key, refusals send nothing, and the bounded Salesforce reads run in process
- [`marketing_gateway_policy.rs`](../crates/ah-mcp-connector/tests/marketing_gateway_policy.rs): the production gateway proxy with the packaged `cms-social-publisher` policy in front of the binary passes an X read, refuses a deletion and an unclassified staging draft, and holds a publication and a WordPress.com scheduled-queue read (operator option 2; this clause pending) as `publication.approve` proposals on a real server, with nothing sent to WordPress.com
- [`builtin.rs`](../crates/ah-extensions/src/builtin.rs) `marketing_connector_tests`: the four packages validate, the analytics connector is read-only at the floor, write tools route to `publication.approve`, staging drafts are in no tier, egress hosts are the fixed hosts, shield patterns resolve, `--with` expands each, and a launch path that cannot broker refuses each credentialed write-gated one (decision C; M7d brokers the local and REST launches); `test_marketing_operations_practice_wraps_the_skill` and `test_with_marketing_suite_expands_to_the_practice_and_its_connectors`: the same for `Marketing-Operations.md` and `--with marketing-suite` (three connectors and the practice)
- [`legal_connectors.rs`](../crates/ah-mcp-connector/tests/legal_connectors.rs): each legal and knowledge connector, through the built binary and an intercepting proxy replaying hand-authored fixtures, lists exactly its manifest's tiers in each mode; Google Docs come back as Markdown with suggestions and comment threads, Notion pages as a Markdown mirror, PandaDoc documents as contract records; the clause diff and DocuSign send nothing; the decision-O tools not yet built are listed in no mode and never run; a missing credential sends nothing
- [`legal_docusign_in_process.rs`](../crates/ah-mcp-connector/tests/legal_docusign_in_process.rs): the DocuSign listing sends exactly the documented request and pages by position, refusals send nothing, and a handler given a DocuSign client runs a write (PandaDoc or, since M6 S3a, DocuSign) only as an approved execution
- [`legal_gateway_policy.rs`](../crates/ah-mcp-connector/tests/legal_gateway_policy.rs): the production gateway proxy with the packaged `docusign-pandadoc-legal` policy in front of the binary passes a read, refuses a deletion and an unclassified tool with no proposal held for either on a real server, and (since M6 S3a) holds the DocuSign draft and send
- [`builtin.rs`](../crates/ah-extensions/src/builtin.rs) `legal_connector_tests`: the three packages and `legal-suite` validate, no connector forbids the catch-all, the one without a write tier is read-only with a fixed mode and decision C lets it launch, the decision-O tools not yet built are unclassified, egress hosts are the fixed hosts, shield patterns resolve, and `--with` expands each and the preset
- ✓ for Notion (M6 S1), PandaDoc (M6 S2) and the DocuSign writes (M6 S3a), ☐ for the Google Workspace tools, which extend the same tests (M6, agent-proposed, pending; the names are M6's Verification entries, and `gdocs.suggestions.create` and `gdocs.documents.edit` add the planned M6 S0c entries there, also pending): `legal_connector_tiers_capabilities_and_modes` in [`builtin.rs`](../crates/ah-extensions/src/builtin.rs) (each manifest's rules, capabilities, `escalate`, `artifact_dir`s, `idempotent` flags, `access_mode` option, executor credentials and scopes, `gdocs.suggestions.create` still unclassified, and decision C refusing each connector and `legal-suite` only where nothing brokers); `legal_write_functions.rs` in `crates/ah-mcp-connector/tests/` (through the binary and the intercepting proxy, each write function sends exactly the specified request, a malformed argument and a folder mismatch send no write, and only an approved execution runs one); `legal_docusign_in_process.rs` (the DocuSign write functions' requests, and the production build sending nothing); `connector_builtin_approved_call.rs` (an approved legal write runs once with its executor credential and no session credential); and `legal_gateway_policy.rs` (the packaged policies hold each of the seven writes under its capability, and still refuse `gdocs.suggestions.create` as unclassified)
- [`connector_catalog.rs`](../crates/ah-rest-server/tests/connector_catalog.rs): over a real server and the real `ah-rest-client`, the connector catalog lists every built-in connector with its manifest's policy, access mode and declared session and executor credentials (each with the `ah credentials add` command the `ah workspace init --with` hint prints; QuickBooks with only its executor sign-in), the preset catalog lists `legal-suite` with its members, the template listing keeps its shape, and an unserved category is `400`
- [`connector_credentials.rs`](../crates/ah-rest-server/tests/connector_credentials.rs) `test_credential_status_reports_sealed_credentials_without_any_secret`: over a real server and a real vault holding an OAuth bundle and a static key sealed with known secrets, the credential status reports each declared credential as sealed or missing, the OAuth expiry and refresh-token presence, and the hosts both the sealed list and the manifest name, and no sealed secret, token or client secret appears in any response body; `test_credential_status_refusals_and_a_locked_vault`: a vault the daemon cannot unlock leaves every credential unknown, an unknown Extension is `404`, a malformed name `400`, and a server with no device vault `404`; `test_credential_status_reports_executor_credentials_with_their_role` (the operator's ruling of 2026-11-23 on M4's QuickBooks credential-card question): read through `ah-rest-client`, `stripe-finance` with its session key sealed and its write key not sealed lists `stripe-restricted-key` (`session`, `sealed`) and then `stripe-write-key` (`executor`, `missing`), which makes the card _Needs Setup_, and `quickbooks-accounting` lists only `qbo-write-oauth` (`executor`, `missing`), not an empty list; `test_credential_status_reports_a_sealed_executor_credential`: `stripe-write-key` sealed under `stripe` as `ah credentials add` seals it is `sealed`, `executor`, with the hosts the approved-call executor's broker releases it to, and its secret appears in no body; `test_credential_status_locked_vault_leaves_both_roles_unknown`: a vault the daemon cannot unlock leaves the session and the executor credentials `unknown`, each with its role. The contract test `credential_status_wire_shape_round_trips` pins `role` on the wire and reads an entry without it as `session`
- [`marketplace-connectors.test.tsx`](<../webui/app/src/routes/(app)/__tests__/marketplace-connectors.test.tsx>): the Marketplace route's Department Connectors tab groups the catalog by department with each card's mode, hosts, tiers and vault credential health badge (`Connected`, `Token Expired`, `Needs Setup`, or none with the reason), and renders held proposals read-only (parameters, authority, role spend envelope, route, decision, receipt) with no decision control; each card's Configure Credentials wizard lists the session and the executor-only credentials with their commands and their reported states, copies a command, and re-checks the status, refreshing the badge; a missing executor credential makes the card _Needs Setup_, QuickBooks included, whose only credential is the executor's; with [`connector-credential-health-vm.test.ts`](../webui/app/src/viewmodel/__tests__/connector-credential-health-vm.test.ts) and [`configure-credentials-vm.test.ts`](../webui/app/src/viewmodel/__tests__/configure-credentials-vm.test.ts), which also read an entry without `role` (an older server) as a session credential

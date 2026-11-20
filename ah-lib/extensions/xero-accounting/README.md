# xero-accounting — Agent Harbor Extension

<!-- cspell:words xero -->

The built-in Xero accounting connector
([Department SaaS Connectors](../../../specs/Department-SaaS-Connectors.md),
"Finance & Billing Connectors"). It gives a finance agent bank transactions
(with currency and FX rate), invoices, currencies, tracking categories, aged
payables and receivables, profit and loss and the balance sheet, and lets it
_propose_ draft bills and draft credit notes for human approval.

## Contents

- `extension.toml` — the connector manifest: the `xero` MCP server
  (`ah-mcp-connector xero --mode <access_mode>`), the `xero-oauth` credential
  and the `[connector_policy]` tool tiers.
- `skills/xero-bookkeeping.md` — how the agent ingests, reconciles and
  proposes.

## Tool tiers

| Tier        | Tools                                                                                                                                |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------ |
| Read-only   | connections, bank transactions, invoices, currencies, tracking categories, aged payables/receivables, profit and loss, balance sheet |
| Write-gated | `xero.bills.create_draft`, `xero.credit_notes.create_draft` (`spend.approve`, amount `$.total_usd`)                                  |
| Forbidden   | payments, bank transfers, batch payments                                                                                             |

The token is sent only to `api.xero.com`.

## Setup

```sh
ah credentials add --service xero --credential xero-oauth --kind oauth_subscription --client-id <ID>
ah credentials add --service xero --credential xero-write-oauth --kind oauth_subscription --client-id <ID>
```

Grant `xero-oauth`, the session's sign-in, only the read scopes
(`accounting.transactions.read`, `accounting.reports.read`,
`accounting.contacts.read`, `accounting.settings.read`). `xero-write-oauth`
is a second sign-in with `accounting.transactions`: only the server's executor
of an approved proposal receives it, never the agent's session.

## Current limits

- A launch with this connector is refused while its credential would reach
  the sandbox in cleartext (credential brokering, milestone M7d).
- An approved proposal is run by the server against this connector's own
  server in a fresh sandbox with `xero-write-oauth`, once, with the proposal
  id as Xero's `Idempotency-Key` (M4). The connector server runs a write for
  nothing else.
- The `x-xero-signature` webhook trigger is not declared yet.

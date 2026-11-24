# quickbooks-accounting — Agent Harbor Extension

<!-- cspell:words quickbooks intuit -->

The built-in QuickBooks Online accounting connector
([Department SaaS Connectors](../../../specs/Department-SaaS-Connectors.md),
"Finance & Billing Connectors"). It gives a finance agent the chart of
accounts, vendor bills and the balance sheet, profit and loss, general ledger
and trial balance, and lets it _propose_ journal entries, bill
categorizations and invoices for human approval.

## Contents

- `extension.toml` — the connector manifest: the `quickbooks` MCP server
  (`ah-mcp-connector quickbooks --mode <access_mode>`), the `qbo-oauth`
  credential and the `[connector_policy]` tool tiers.
- `skills/quickbooks-bookkeeping.md` — how the agent ingests, reconciles and
  proposes.

## Tool tiers

| Tier        | Tools                                                                                                                                                         |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Read-only   | accounts, bills, balance sheet, profit and loss, general ledger, trial balance                                                                                |
| Write-gated | `quickbooks.journal_entries.create` (`spend.approve`, amount `$.total_usd`), `quickbooks.bills.categorize` and `quickbooks.invoices.create` (`spend.approve`) |
| Forbidden   | bill payments, payments, transfers, company deletion                                                                                                          |

The token is sent only to `quickbooks.api.intuit.com`.

## Setup

```sh
ah credentials add --service quickbooks --credential qbo-oauth --kind oauth_subscription --client-id <ID>
ah credentials add --service quickbooks --credential qbo-write-oauth --kind oauth_subscription --client-id <ID>
```

`qbo-write-oauth` is the sign-in only the server's executor of an approved
proposal receives, never the agent's session. Intuit has no read-only scope:
both sign-ins carry `com.intuit.quickbooks.accounting`, so the session's
`qbo-oauth` could write if it reached the API directly. The Connector Tool
Gateway, which holds every write a session sends, is then the only barrier
(an open decision of milestone M4).

## Current limits

- A launch with this connector is refused while its credential would reach
  the sandbox in cleartext (credential brokering, milestone M7d).
- An approved proposal is run by the server against this connector's own
  server in a fresh sandbox with `qbo-write-oauth`, once, with the proposal
  id as Intuit's `requestid` (M4). The connector server runs a write for
  nothing else.
- Every tool takes the company id (`realm_id`) as an argument.
- The Intuit webhook and the scheduled uncategorized-transaction poll are not
  declared yet.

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
```

## Current limits

- A launch with this connector is refused while its credential would reach
  the sandbox in cleartext (credential brokering, milestone M7d).
- Approved proposals are held but not yet executed (M7e).
- Every tool takes the company id (`realm_id`) as an argument.
- The Intuit webhook and the scheduled uncategorized-transaction poll are not
  declared yet.

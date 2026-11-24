# quickbooks-accounting — Agent Harbor Extension

<!-- cspell:words quickbooks intuit -->

The built-in QuickBooks Online accounting connector
([Department SaaS Connectors](../../../specs/Department-SaaS-Connectors.md),
"Finance & Billing Connectors"). It gives a finance agent the chart of
accounts, vendor bills and the balance sheet, profit and loss, general ledger
and trial balance, and lets it _propose_ journal entries, bill
categorizations and invoices for human approval.

Every QuickBooks call, a read included, is a proposal a person approves.
Intuit has no read-only scope, so a QuickBooks sign-in in the agent's
session could also write; the session therefore holds no QuickBooks
credential at all, and the server runs each approved call with its own
sign-in.

## Contents

- `extension.toml` — the connector manifest: the `quickbooks` MCP server
  (`ah-mcp-connector quickbooks --mode write-gated`), the `qbo-write-oauth`
  executor credential and the `[connector_policy]` tool tiers.
- `skills/quickbooks-bookkeeping.md` — how the agent requests, reconciles and
  proposes.

## Tool tiers

| Tier                 | Tools                                                                                                                                                                     |
| -------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Read-only            | none                                                                                                                                                                      |
| Write-gated (reads)  | accounts, bills, balance sheet, profit and loss, general ledger, trial balance (`spend.approve`, no amount; proposals under `departments/finance/inbox/quickbooks/reads`) |
| Write-gated (writes) | `quickbooks.journal_entries.create` (`spend.approve`, amount `$.total_usd`), `quickbooks.bills.categorize` and `quickbooks.invoices.create` (`spend.approve`)             |
| Forbidden            | bill payments, payments, transfers, company deletion                                                                                                                      |

The token is sent only to `quickbooks.api.intuit.com`.

## Setup

```sh
ah credentials add --service quickbooks --credential qbo-write-oauth --kind oauth_subscription --client-id <ID>
```

`qbo-write-oauth` is the only QuickBooks sign-in. Only the server's executor
of an approved proposal receives it, never the agent's session.

## Current limits

- Each approved call is run by the server against this connector's own
  server in a fresh sandbox with `qbo-write-oauth`, once; a write carries the
  proposal id as Intuit's `requestid`. The connector server runs a call for
  nothing else.
- A read's records come back in the proposal's execution receipt: in the
  proposal file under `departments/finance/inbox/quickbooks/reads/` (the
  answer cut at 16 KiB) and whole in `ah proposals show <id> --json`.
- Every tool takes the company id (`realm_id`) as an argument.
- The credential status card in the WebUI lists `qbo-write-oauth` as this
  connector's executor credential and shows _Needs Setup_ until it is sealed.
- The Intuit webhook and the scheduled uncategorized-transaction poll are not
  declared yet.

---
name: treasury-telemetry
description: Read Mercury and Brex balances and bank and card transactions through the read-only mercury-brex-treasury connector to reconcile settlements and report burn rate and runway. Use when a finance task needs cash positions, bank movements or card spend. This connector can never move money.
---

# Treasury telemetry

This skill is the treasury step of the `accounting-operations` loop. The
connector's MCP server is `mercury-brex`; every call goes through the
Connector Tool Gateway. It is **read-only by design**: there is no wire,
ACH, transfer or card tool, and any tool it does not list is refused.

## Acquire

| Need                                         | Tool                                            |
| -------------------------------------------- | ----------------------------------------------- |
| Mercury accounts and balances                | `mercury.accounts.list`, `mercury.accounts.get` |
| A Mercury account's transactions             | `mercury.transactions.list` (`start`, `end`)    |
| Brex cash accounts and balances              | `brex.cash_accounts.list`                       |
| A Brex cash account's transactions           | `brex.cash_transactions.list`                   |
| Brex card accounts, limits, statement period | `brex.card_accounts.list`                       |
| Brex card transactions                       | `brex.card_transactions.list`                   |

A day's Mercury transactions (`start` = `end` = that day) are that day's
settlement statement. Page Mercury with `offset` (`page.next_offset`) and
Brex with `cursor` (`page.next_cursor`) while `page.has_more` is true.
Records carry no account or routing numbers.

Save each pull as JSON under `${options.artifact_inbox_dir}/` (for example
`mercury-<account>-2026-10-31.json`) exactly as returned, so every figure
traces to its `source_id`.

## Report

Reconcile Stripe payouts and other expected deposits against the bank
transactions, then compute burn rate and runway into
`departments/finance/ledgers/`, stating the period and the balances used:

- **Burn rate** is the average monthly net outflow over the last three full
  calendar months (outflows minus inflows, per month, averaged). Leave out
  transfers between the company's own Mercury and Brex accounts, and count
  card spend once: the card transactions, not the card repayments from the bank.
- **Runway** is the total cash balance divided by the monthly burn rate, in
  months. When the burn rate is zero or negative, report "not burning" and no
  runway figure.

Flag any large or unexpected debit with its transaction id. Anything that
would move money is a request to a human, never a tool call.

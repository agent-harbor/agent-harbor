---
name: xero-bookkeeping
description: Read Xero bank transactions, invoices, currencies, tracking categories and reports through the xero-accounting connector, reconcile them into the department ledgers, and propose draft bills and draft credit notes for human approval. Use when a finance task needs Xero data or a Xero-side document.
---

# Xero bookkeeping

This skill is the Xero step of the `accounting-operations` loop
(acquire → reconcile → report → approve → file → learn). The connector's MCP
server is `xero`; every call goes through the Connector Tool Gateway.

Start with `xero.connections.list`: it lists the organisations the token was
granted, and every other tool takes one of their ids as `tenant_id`.

## Acquire

| Need                                    | Tool                                                          |
| --------------------------------------- | ------------------------------------------------------------- |
| Bank transactions, with FX rate         | `xero.bank_transactions.list`                                 |
| Sales invoices and bills                | `xero.invoices.list`                                          |
| Currencies the organisation trades in   | `xero.currencies.list`                                        |
| Tracking categories                     | `xero.tracking_categories.list`                               |
| Aged payables / receivables per contact | `xero.reports.aged_payables`, `xero.reports.aged_receivables` |
| Profit and loss, balance sheet          | `xero.reports.profit_and_loss`, `xero.reports.balance_sheet`  |

Lists page with `page`; continue with `page.next_page` while `page.has_more`
is true. Reports come back flattened (`columns`; `rows` with `section`,
`type` and `cells`).

Save what you ingest as JSON under `${options.artifact_inbox_dir}/` exactly as
returned, and post reconciled figures to `departments/finance/ledgers/`,
citing each `source_id`. Record foreign-currency transactions with their
`currency` and `currency_rate`.

## Propose (never act)

Draft documents are **write-gated**:

- `xero.bills.create_draft`: a supplier `contact_id`, `total_usd` and
  `line_items` (tax-inclusive amounts that sum to `total_usd`);
- `xero.credit_notes.create_draft`: the same for a customer credit note.

Calling one holds it as a `spend.approve` proposal under
`departments/finance/outbox/`; `total_usd` is checked against the approver's
spend envelope, and once approved the document is created in Xero as a
draft, in US dollars. Payments and bank transfers are forbidden.

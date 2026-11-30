---
name: quickbooks-bookkeeping
description: Request the QuickBooks Online chart of accounts, vendor bills and financial reports through the quickbooks-accounting connector (each read is approved by a person), reconcile them into the department ledgers, and propose journal entries, bill categorizations and invoices for human approval. Use when a finance task needs QuickBooks data or a QuickBooks-side correction.
---

# QuickBooks bookkeeping

This skill is the QuickBooks Online step of the `accounting-operations` loop
(acquire → reconcile → report → approve → file → learn). The connector's MCP
server is `quickbooks`; every call goes through the Connector Tool Gateway.

**Every QuickBooks call is a proposal, reads included.** Intuit has no
read-only scope, so your session holds no QuickBooks credential: each call
is a `spend.approve` proposal that the server runs once it is approved.
Under the default `standard` policy a person approves each one; a workspace
policy that lets reads run unattended (`unattended-reads`) settles a read
itself, and the read returns its records at once. Ask for exactly what the task needs, in as few calls as
you can, and say in your reply which approvals you are waiting on.

Every tool takes `realm_id`, the QuickBooks company id. Use the one the
entity's books configuration names (accounting-operations, "Authority and
boundaries"); when it names none, or a task names a different company, ask
the operator. Never guess one.

## Acquire

| Need                           | Tool                                 |
| ------------------------------ | ------------------------------------ |
| Chart of accounts and balances | `quickbooks.accounts.list`           |
| Vendor bills and their lines   | `quickbooks.bills.list`              |
| Balance sheet as of a date     | `quickbooks.reports.balance_sheet`   |
| Profit and loss for a period   | `quickbooks.reports.profit_and_loss` |
| General ledger for a period    | `quickbooks.reports.general_ledger`  |
| Trial balance for a period     | `quickbooks.reports.trial_balance`   |

A held read answers `{"status": "proposal_queued", "proposal_id": ..., "artifact_path": ...}`
at once. Once it is approved and run, its result is in the proposal's
execution receipt: `ah proposals show <proposal_id> --json` prints it whole
(`execution.receipt.response.result.structuredContent`, while
`execution.state` is `executed`), and the `## Execution receipt` section of
the file at `artifact_path` (under `departments/finance/inbox/quickbooks/reads/`)
carries it too, cut at 16 KiB. A proposal still `pending` has not run; a
`rejected` one never will. One whose `execution.state` is `failed` or
`ambiguous` returned no data: report that source as not read (propose the read again
when the failure says it can be retried), never as empty. A pull that needs several
reads is complete only when every one of them is `executed`.

Lists page with `start_position` and `max_results`; continue from
`page.next_start_position` while `page.has_more` is true. Reports come back
flattened: `columns`, and `rows` that each carry their `section` path, a
`type` (`data` or `summary`) and `cells` (an account cell carries its `id`).
Take figures from `data` rows; a `summary` row is the subtotal of its section, used to check
the sum of that section's `data` rows and never added to them. Cite a report figure by its pull
file, `section` path, row (the account `id` of a `data` row, or `summary`) and column title.

Save what you ingest (the `structuredContent` of each executed read) as JSON under `${options.artifact_inbox_dir}/` (one file
per pull, named by `realm_id`, report, period and the pull's UTC time, for example
`9130-balance-sheet-2026-10-31-20261101T0900Z.json`) exactly as returned, never
replacing an earlier pull, and post the reconciled
figures to `departments/finance/ledgers/`, each citing its `source_id` or,
for a report figure, its citation as above.

## Reconcile

Tie the trial balance to the ledger, check that the balance sheet balances,
and match vendor bills to their supporting invoices in
`departments/finance/inbox/`. Flag every difference with its evidence.

## Propose (never act)

Journal entries, bill categorizations and invoices are **write-gated**:

- `quickbooks.journal_entries.create`: `total_usd` and `lines` whose debits
  and credits each sum to `total_usd` (an unbalanced entry is refused);
- `quickbooks.bills.categorize`: `bill_id` and the `lines` to re-point to
  another account;
- `quickbooks.invoices.create`: `customer_id` and the invoice `lines`.

Calling one holds it as a `spend.approve` proposal under
`departments/finance/outbox/` for a human to approve; a journal entry's
`total_usd` is checked against the approver's spend envelope. Amounts are US
dollars. Payments, transfers and company deletion are forbidden.

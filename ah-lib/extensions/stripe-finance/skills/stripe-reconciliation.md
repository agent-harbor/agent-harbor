---
name: stripe-reconciliation
description: Reconcile Stripe balance transactions, payouts, invoices, subscriptions and disputes into the finance department's books through the stripe-finance connector, and propose refunds, credit notes and dispute evidence for human approval. Use when a finance task needs Stripe data or a Stripe-side correction.
---

# Stripe reconciliation

This skill is the Stripe step of the `accounting-operations` loop
(acquire → reconcile → report → approve → file → learn). The connector's MCP
server is `stripe`; every call goes through the Connector Tool Gateway.

## Acquire

Read with the read tools; each returns normalised records whose `source_id`
is the Stripe object id, amounts as decimal strings with their currency, and
a `page` to continue from:

| Need                              | Tool                                             |
| --------------------------------- | ------------------------------------------------ |
| Available and pending balance     | `stripe.balance.get`                             |
| Charges, fees, refunds as entries | `stripe.balance_transactions.list`               |
| What a payout settled             | `stripe.balance_transactions.list` with `payout` |
| Payouts to the bank               | `stripe.payouts.list`                            |
| Invoices (one with lines)         | `stripe.invoices.list`, `stripe.invoices.get`    |
| Subscriptions and MRR             | `stripe.subscriptions.list`                      |
| Disputes and their deadlines      | `stripe.disputes.list`                           |
| Radar early fraud warnings        | `stripe.radar.early_fraud_warnings.list`         |
| Recent account events             | `stripe.events.list`                             |
| One customer                      | `stripe.customers.get`                           |

Page with `starting_after` set to the previous `page.next_cursor` until
`page.has_more` is false. `stripe.subscriptions.list` reports MRR for the
page it returned (`page_metrics`): sum the pages yourself.

Save what you ingest as JSON under `${options.artifact_inbox_dir}/`, one file
per pull, named by account, object kind, period and the pull's UTC time (for
example `acct_1Nq-balance-transactions-2026-10-20261101T0900Z.json`), keeping the records exactly as the tool
returned them. Never edit an ingested file; a correction is a new file.

## Reconcile

Match each payout's balance transactions against the bank deposit that
`mercury-brex-treasury` (or the bank statement in `departments/finance/inbox/`)
shows, and post the result to the ledger under `departments/finance/ledgers/`.
Every ledger line cites the `source_id` it came from. Post each effect once,
from the record the books rules name for it (accounting-operations,
Reconcile): unless they say otherwise, the balance transactions post revenue
and fees to the Stripe clearing account, the payout moves the clearing
balance to the bank, and the deposit is matched to the payout, never posted
as income. A rerun skips every `source_id` already in the ledger. Flag a payout without a
matching deposit, a deposit without a payout, and fees that do not match the
balance transactions.

## Propose (never act)

Refunds, credit notes and dispute evidence are **write-gated**:

- `stripe.refunds.create` with `charge` (or `payment_intent`), `amount_usd`
  and an optional `reason`;
- `stripe.credit_notes.create` with `invoice` and `amount_usd`;
- `stripe.disputes.submit_evidence` with `dispute` and `evidence` fields.

Calling one does not perform it: the gateway holds it as a `spend.approve`
proposal (under `departments/finance/outbox/`), the amount is checked against
the approver's spend envelope, and it runs once, after a human approves it.
Cite the supporting documents in the call's `_meta` `ah.supportingDocuments`
so the approver sees them. Refunds and credit notes are in US dollars and
apply only to USD charges and invoices. Payouts, transfers and account
deletion are forbidden and always refused.

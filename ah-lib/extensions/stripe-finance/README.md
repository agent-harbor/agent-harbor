# stripe-finance — Agent Harbor Extension

The built-in Stripe Finance & Billing connector
([Department SaaS Connectors](../../../specs/Department-SaaS-Connectors.md),
"Finance & Billing Connectors"). It gives a finance agent Stripe's ledger,
payouts, invoices, subscriptions (with MRR), disputes and Radar warnings, and
lets it _propose_ refunds, credit notes and dispute evidence for human
approval.

## Contents

- `extension.toml` — the connector manifest: the `stripe` MCP server
  (`ah-mcp-connector stripe --mode <access_mode>`), the
  `stripe-restricted-key` credential and the `[connector_policy]` tool tiers.
- `skills/stripe-reconciliation.md` — how the agent ingests, reconciles and
  proposes.

## Tool tiers

| Tier        | Tools                                                                                                                                                  |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Read-only   | balance, balance transactions, customers, invoices, subscriptions, disputes, events, payouts, Radar early fraud warnings                               |
| Write-gated | `stripe.refunds.create` and `stripe.credit_notes.create` (`spend.approve`, amount `$.amount_usd`), `stripe.disputes.submit_evidence` (`spend.approve`) |
| Forbidden   | `stripe.payouts.create`, `stripe.transfers.create`, `stripe.accounts.delete`                                                                           |

The credential is sent only to `api.stripe.com` and `files.stripe.com`.

## Setup

```sh
ah credentials add --service stripe --credential stripe-restricted-key --kind api_key --egress-host api.stripe.com
ah credentials add --service stripe --credential stripe-write-key --kind api_key --egress-host api.stripe.com
ah claude --with stripe-finance "Reconcile October payouts"
```

Use a Stripe **restricted** key with read permissions only for
`stripe-restricted-key`, the session's credential. `stripe-write-key` is a
second restricted key with the `refunds:write`, `credit_notes:write` and
`disputes:write` permissions: only the server's executor of an approved
proposal receives it, never the agent's session.

## Current limits

- A launch with this connector is refused while its credential would reach
  the sandbox in cleartext: write-gated connectors with credentials wait for
  credential brokering (Department SaaS Connectors milestone M7d).
- An approved proposal is run by the server against this connector's own
  server in a fresh sandbox with `stripe-write-key` (M7e), once, with the
  proposal id as Stripe's `Idempotency-Key` (M4). The connector server runs
  a write for nothing else.
- The `Stripe-Signature` webhook trigger is not declared yet.

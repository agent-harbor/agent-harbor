# finance-suite — Agent Harbor Extension

<!-- cspell:words xero -->

The built-in Finance & Billing department preset
([Department SaaS Connectors](../../../specs/Department-SaaS-Connectors.md),
"Department Preset Bundles"). `--with finance-suite` enables the four Finance
& Billing connectors and the practice they serve at once:

- `stripe-finance` — balances, payouts, invoices, subscriptions and disputes;
  refunds and credit notes proposed under `spend.approve`;
- `quickbooks-accounting` — QuickBooks Online ledger and reports; draft journal
  entries, bill categorization and draft invoices proposed;
- `xero-accounting` — Xero bank transactions, ledgers and reports; draft bills
  and draft credit notes proposed;
- `mercury-brex-treasury` — Mercury and Brex balances, transactions and card
  receipts (read-only);
- `accounting-operations` — the practice whose loop the connector skills are
  steps of.

```sh
ah claude --with finance-suite "Reconcile October Stripe payouts against Mercury settlements"
```

## Current limits

- A launch with this preset is refused while the credentials of
  `stripe-finance`, `quickbooks-accounting` and `xero-accounting` would reach
  the sandbox in cleartext (credential brokering, milestone M7d). Removing one
  with `--without` does not help: a preset whose member was removed is
  refused.

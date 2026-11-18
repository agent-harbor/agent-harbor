# accounting-operations — built-in practice

The built-in **practice** for running a continuous, human-approved accounting
function ([Enabled Practices](../../../specs/Enabled-Practices.md#the-standard-practice-set)).
It is opt-in.

It contributes one skill, `skills/accounting-operations.md`: the
acquire → reconcile → report → approve → file → learn loop of
[`Accounting-Operations.md`](../../skills/Accounting-Operations.md), packaged so
that it can be enabled like any other Extension. The packaged copy differs from
that file only in its links, which are re-rooted for this directory.

The `finance-suite` preset depends on it, and the `solo-full-company`,
`finance-and-legal` and `zero-human-company` workspace templates enable it.
The finance connectors' skills (`stripe-finance`, `quickbooks-accounting`,
`xero-accounting`, `mercury-brex-treasury`) are steps of this loop.

## Turning it on

```sh
ah extensions enable accounting-operations --scope repo   # or user, repo-user
ah claude --with finance-suite "Reconcile October Stripe payouts"
```

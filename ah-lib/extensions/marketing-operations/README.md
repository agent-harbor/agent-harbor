# marketing-operations — built-in practice

The built-in **practice** for running continuous, human-approved marketing and
PR ([Enabled Practices](../../../specs/Enabled-Practices.md#the-standard-practice-set)).
It is opt-in.

It contributes one skill, `skills/marketing-operations.md`: the monitor →
draft → approve → post → learn loop of
[`Marketing-Operations.md`](../../skills/Marketing-Operations.md), packaged so
that it can be enabled like any other Extension. The packaged copy differs from
that file only in its links, which are re-rooted for this directory.

The `marketing-suite` preset depends on it, and the `solo-full-company`,
`marketing-and-docs` and `zero-human-company` workspace templates enable it.
The marketing connectors' skills (`hubspot-crm`, `salesforce-crm`,
`google-analytics-search-console`, `cms-social-publisher`) are steps of this
loop.

## Turning it on

```sh
ah extensions enable marketing-operations --scope repo   # or user, repo-user
ah codex --with marketing-suite "Audit Search Console CTR regressions"
```

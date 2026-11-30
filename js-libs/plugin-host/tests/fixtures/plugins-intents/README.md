# plugins-intents

Fixture plugins for `tests/intents-run.test.ts` (protocol 1.5, the intents
layer of `specs/Intents.md`). Each registers one web panel and, on the panel
action `run` (whose value is `{ "url": ..., "viewer": ... }`), calls
`ctx.intents.run(url, { viewer })` and renders the outcome as
`data-ok="true"` or `data-error="<code>"`.

- `intents-probe`: a tenant-tier plugin.
- `intents-shared`: a shared-tier plugin, which the host refuses before it
  asks the core.

Neither declares any capability: whether an intent runs is the core's
decision from the Extension's grants, which these host tests answer in the
core's place.

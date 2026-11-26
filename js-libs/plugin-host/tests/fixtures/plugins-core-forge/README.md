# Core forge provider fixtures

Two consumer plugins for `tests/core-providers.test.ts` (protocol 1.5 core
providers, PMON-M4). Each lists the `forge.provider` providers for a GitHub
repository, calls `core:github`'s `compareRefs` through the broker, and pushes
one web frame: the JSON of its tenant, the providers it was offered, the
call's value or its error code, and what `ctx.secret('github_token')` gave it.

- `refs-consumer` consumes `forge.provider` at `"1.1"`: it is offered the core
  provider.
- `caret-consumer` consumes `forge.provider` at `"^1"`, as a consumer written
  against 1.0 does: it is offered no core provider, and a call naming one is
  refused `not-granted`.

Both bodies are `probe.mjs`.

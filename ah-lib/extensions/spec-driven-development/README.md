# spec-driven-development — built-in practice

The built-in **practice** for Spec-Driven Development
([Enabled Practices](../../../specs/Enabled-Practices.md#the-standard-practice-set)).
It is enabled by default.

It adds prompt fragments to every session's assembled prompt:

- after the base prompt of each tier: specifications are authoritative and
  are consulted or updated before code; specs describe target reality; specs
  and milestone files stay separate; the research → spec → plan workflow;
  greppable milestone IDs; and the
  [`Spec-Driven-Development.md`](../../guides/Spec-Driven-Development.md)
  guide;
- after the `implementation` and `planning` role prompts: the spec-first rules
  of those roles.

The milestone closure gate (`ah milestone check` / `ah milestone complete`,
never a hand-edited `:status:`) is not part of this practice. It is a workflow
protocol rule of Agent Harbor's milestone tooling and stays in the base
prompts, so disabling the practice removes the methodology and keeps the gate.

## Turning it off

```sh
ah extensions disable spec-driven-development --scope user   # or repo, repo-user
ah extensions enable spec-driven-development --scope user --clear   # back to the default
```

Sessions created afterwards are assembled without the fragments; running and
resumed sessions keep the prompt they were started with.

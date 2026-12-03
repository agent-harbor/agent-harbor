# plugins-repositories

<!-- cspell:words nogrant -->

Fixture plugins for the `repositories.read` capability (protocol 1.7,
`specs/Plugin-Framework.md` § Host Capabilities, "Repositories read"), used by
`tests/repositories-read.test.ts`.

Each renders one web frame per `ctx.repositories.query`, saying what came
back: `data-state` holds the answer as JSON, or `data-error` names the
refusal's `code`. At activation it asks about `git@github.com:acme/widget.git`
with one `ahead-behind` relation of `main` and `dev`; an `action` event named
`query` asks again, its `value` a JSON object with the `url` and `relations`
to ask for. An `action` event named `register` registers interest in its
`value` (a URL) through `ctx.repositories.registerInterest`, and renders
`data-registered` with the canonical form, or `data-error`.

Protocol 1.8: a `query` event's `value` may also carry a `branchPrefix`. An
`action` event named `compare` compares through `ctx.repositories.compare`,
its `value` a JSON object with the `url`, the `base` and the `heads` or the
`branchPrefix`, and renders `data-compare` with the answer, or `data-error`.
Every `repositories/changed` notice `ctx.repositories.onChanged` delivers is
rendered as a frame with `data-changed` holding the notice as JSON.

- `repositories-probe` declares `"capabilities": { "repositories": ["read"] }`.
- `repositories-nogrant` declares `sessions.read`, `data.read` and network
  egress, none of which implies the capability, and is refused.
- `repositories-shared` declares the capability but its only panel runs in
  the shared tier, which has no tenant, and is refused.

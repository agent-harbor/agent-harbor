# plugins-sessions

<!-- cspell:words nogrant -->

Fixture plugins for the `sessions.read` capability (protocol 1.3,
`specs/Plugin-Framework.md` § Host Capabilities, "Sessions read"), used by
`tests/sessions-read.test.ts` and
`crates/ah-rest-server/tests/plugin_sessions_query.rs`.

Each renders one web frame per read of `ctx.sessions.list`, saying what came
back: `data-sessions` lists `id|status|awaiting|idle|description|host` per
session, comma-separated, and `data-fields` every field name the sessions
carried (sorted), or `data-error` names the refusal's `code`. An
`action` event named `list` reads again (its `value`, when a string, is the
status filter).

- `sessions-probe` declares `"capabilities": { "sessions": ["read"] }` and
  reads the running sessions at activation.
- `sessions-nogrant` declares `data.read` only, which does not imply the
  capability, and is refused.
- `sessions-shared` declares the capability but its only panel runs in the
  shared tier, which has no tenant and is refused.

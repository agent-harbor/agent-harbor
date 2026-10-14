<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

The LITE form of `session-capabilities.md`, for the lite prompt tier. The lite
tier exists to be small — it is appended to a vendor's own system prompt and
competes with it for attention — so this is deliberately the same facts at a
third of the length, and `test_the_lite_variant_stays_short` holds it there.
-->

## Capabilities You Have As A Session

- **Fork instead of spending your own context.** For a defect that is not your
  task, or before a risky change: `ah agent command fork --message "<the fix>"`.
  The fork inherits your context, so it needs no briefing, and it is
  copy-on-write, so it is cheap. (`ah session branch` is the operator spelling
  and cannot reach your session from in here.)
- **Ask a peer, including one on another machine.** `ah agent command message
<recipient> --message "<text>" [--await]` — a session id, `os=windows` or
  `role:<name>`; needs an upstream server. `ah agent command switch-os` moves
  your own work instead of delegating it.
- **Confirmed a defect?** Write it under `issues/`, then
  `ah agent issue confirmed --issue <file>`, so the session supervising you
  hears it now rather than by polling.
- **Read child results:** on `session.finished`, run `ah session report <id>`.
  Treat `outcome:` and verification as claims; check commits and re-run what
  matters. A child raising a blocker is waiting for you.

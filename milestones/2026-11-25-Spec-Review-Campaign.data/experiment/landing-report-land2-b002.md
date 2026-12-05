<!-- cspell:disable -->

# land2-b002 report (host nixos-ci-bare-002, 2026-11-29)

Session handle: `nixos-ci-bare-002:confirm-land2-b002@spec-review`. I registered without `--manager` and without `--unverified`.
Both branches landed on the first try. There were no bounces and nothing was force-pushed. No hook was skipped
(no `--no-verify`) and no attribution trailers were added. Record store: `<work>/.repro/records`,
the `latest` clone that land-b002 set up. I fast-forwarded it before each registration.

## r4ah1: `~/spec-review-filing/r4ah1/work/agent-harbor`

- Branch: `campaign/spec-review-r4ah1` at `fa2dfd3df`. This is land-b002's merge of origin/agents 825037185.
  The tree was clean. origin/agents had not moved when I fetched, and the base was from today, so no new merge was needed.
- Diff check: docs only. It has 6 files under `issues/*.org`, `specs/Durable-Execution-State-and-HA.md` and
  `milestones/Durable-Execution-State-and-HA.milestones.org`.
- Registration: `registered agent-harbor campaign/spec-review-r4ah1 -> nixos-ci-bare-002:confirm-land2-b002@spec-review`.
  It came with the expected warning: "the hub macbook-2012 knows no session … it is a tmux window on this host …".
- Push: the pre-push gate (`repro check`) passed. The lock-coherence notes are advisory only.
- Landed: `fa2dfd3dfe80` as **`5db76de3739f`** ("Merge campaign/spec-review-r4ah1 (fa2dfd3dfe80) into agents")
  at 2026-11-29T19:09:23Z.
- These are now ancestors of origin/agents: f33efb822 7cc4241a8 54fcef230 367a673e6 59244064d b416646e1 8b2b950d8 fa2dfd3df.

## y4ah8: `~/spec-review-filing/y4ah8/work/agent-harbor`

- Branch: `campaign/spec-review-y4ah8`. The tree was clean. origin/agents had moved to ccb157cc8 and further,
  so I merged it again with no conflicts. The new merge commit is `f9629f54e`.
- Diff check: docs only. It has 4 files under `issues/*.org`, plus `specs/Credentials-Management.md` and `specs/Session-Lifecycle.md`.
- Registration: `registered agent-harbor campaign/spec-review-y4ah8 -> nixos-ci-bare-002:confirm-land2-b002@spec-review`,
  with the same expected warning.
- Push: the pre-push gate passed.
- Landed: `f9629f54ecfc` as **`7102926adcbe`** ("Merge campaign/spec-review-y4ah8 (f9629f54ecfc) into agents")
  at 2026-11-29T19:35:45Z.
- These are now ancestors of origin/agents (0dfbac334 at the time of the check): e19cdd613 47e6a4a42 2dc64359b 4f60eb59e c4c3dcc1d f9629f54e.

## Follow-ups

- The r4ah1 and y4ah8 rows in `pending-push.md` can be cleared. The r4ap1 and y4ap9 rows are on other hosts.
- The clones and the `campaign/spec-review-*` branches on origin are still in place.

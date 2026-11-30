<!-- cspell:disable -->

# land-b002 report (host nixos-ci-bare-002, 2026-11-29)

Session handle: `nixos-ci-bare-002:confirm-land-b002@spec-review` (tmux pane %236).
Manager handle given: `m4:claude:b0913c73`.

## Result: BLOCKED on registration (both agent-harbor clones). Nothing was pushed

`land_queue.py register` refused the manager handle for both branches:

```
land-queue: the hub macbook-2012 knows no session nixos-ci-bare-002:confirm-land-b002@spec-review (the session); it is a tmux window on this host, so the queue's notices reach it only through its --remote-notify route (fleet-campaign send), not the hub
land-queue: not registered: the hub macbook-2012 knows no session m4:claude:b0913c73 (the manager), so the queue's notices could not reach it. Give the handle `ah session show --server macbook-2012 <handle>` finds, or pass --unverified to register a session that does not exist yet.
```

`ah session show --server macbook-2012 m4:claude:b0913c73` (and `b0913c73` on its own) returns
HTTP 404 Session Not Found. The session handle only got a warning: it is a local tmux window, so it
is reachable through `--remote-notify` and not through the hub. I did not use `--unverified`.
To continue, I need a manager handle that the hub resolves, or permission to register without `--manager`.

## r4ah1: `~/spec-review-filing/r4ah1/work/agent-harbor`

- Pre-checks passed. The tree was clean and exactly the 7 commits were ahead (f33efb822 7cc4241a8
  54fcef230 367a673e6 59244064d b416646e1 8b2b950d8). The diff touches `issues/` and
  `specs/Durable-Execution-State-and-HA.md`, plus one docs file outside the listed dirs:
  `milestones/Durable-Execution-State-and-HA.milestones.org` (+6 lines, org text). I treated it as docs.
- I merged `origin/agents` (825037185, which contains be610611c7) with no conflicts. Merge commit: `fa2dfd3df`.
  The merge did not touch the submodules.
- Local branch `campaign/spec-review-r4ah1` is at fa2dfd3df. It is **not registered and not pushed**.
- Landing commit on agents: none. On origin: nothing new.

## y4ah8: `~/spec-review-filing/y4ah8/work/agent-harbor`

- Pre-checks passed. The tree was clean and exactly 4 commits were ahead (e19cdd613 47e6a4a42 2dc64359b
  4f60eb59e). The diff touches only `issues/` and `specs/`. The clone has 4 commits, not the "five" its
  earlier report mentions.
- I merged `origin/agents` (825037185) with no conflicts. Merge commit: `c4c3dcc1d`. The merge did not touch the submodules.
- Local branch `campaign/spec-review-y4ah8` is at c4c3dcc1d. It is **not registered and not pushed**.
- Landing commit on agents: none. On origin: nothing new.

## Platform clones

None of the platform clones with pending commits is on this host. They are r4ap1 on bare-003 and y4ap9
on bare-001. `r4ah1/work/platform` is on `main` and has no commits ahead, so I left it alone.

## Setup added to the two workspaces (needed before a first push, per AGENTS.md "Landing on agents")

- `<work>/.repro/records`: a clone of agent-harbor-manifests on branch `latest`, which is the record store.
- `<work>/reprobuild-llm-agent-packages`: a sibling clone.
- `repro hooks ensure --vcs .`, run in each checkout.
- Submodules not initialised. The diffs do not touch `public-repo/api/openapi.json`.

The next step after registration: `git push origin campaign/spec-review-<slug>` from each clone, then
`just land-status --branch <b>`.

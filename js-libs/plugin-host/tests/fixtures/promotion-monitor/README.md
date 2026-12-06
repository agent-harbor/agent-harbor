# Promotion monitor fixtures

Recorded GitHub GraphQL responses for the promotion monitor's phase model
(`plugins/promotion-monitor/phases.mjs`), used by
`tests/promotion-monitor-phases.test.ts`. See PMON-M1 in
`milestones/2026-11-04-Promotion-Monitor.milestones.org`.

Since PMON-M4 (2026-11-22, the operator's decision (2)) the monitor reads the
forge through `forge.provider@1.1` and holds no token, so these responses sit
behind the provider boundary: the server's provider `core:github`
(`crates/ah-rest-server/src/plugin_forge_github.rs`) replays them in its tests,
and the plugin host offers a recorded `core:github`
(`src/core-services.ts`) over them in the host's tests. Both answer the
monitor's calls exactly as `core-github-2026-11-04.json` records.

## `captured-2026-11-04/`: real responses

Captured once, on 2026-11-04 between 13:06:21Z and 13:07:16Z, with
`gh api graphql` (account `zah`). The query was the one dotfiles
`bin/promotion-status` sends: 8 repositories per query, each under an alias
`r<j>` with the fields of its `REPO_FIELDS` (the reader's `REPO_FIELDS` at the
time; PMON-M3 later added the pull request head commit's `committedDate`, which
these responses therefore lack: see `derived/inbox-deltas.json`). The repositories are the 99 product repositories of that day's
promotion campaign, as listed in the campaign's cut log
(`~/.local/state/promotions/cut.log` on high-mem-server; no `campaigns.json`
existed on that host). Bare names are in `metacraft-labs`.

- `batch-NN.json`: the response body of one query, unedited except that it is
  pretty-printed. Only the body is kept; the HTTP headers are not. Neither
  holds a credential.
- `index.json`: for each batch, its file, its capture time and its repositories
  in alias order. `expected` maps each repository to the phase, stabilisation
  branch and pull request number that promotion-status's `classify` computed
  for it, with its clock frozen at the batch's capture time. The tests compare
  the port against these values, so the expectations do not come from the
  code under test.

What the capture holds, by phase: `stale-stabilising` 35, `to-promote` 22,
`pr-red` 14, `stabilising` 13, `step5-owed` 5, `in-sync` 4,
`no-agents-branch` 3, `anomaly-several-open` 1, `pr-pending` 1, `unknown` 1.
`agent-harbor` is `unknown` because it lives in the `agent-harbor`
organisation, not in `metacraft-labs`, and the cut log names it bare.

## `derived/`: the two phases the capture lacks

No campaign repository had a green or a closed-without-merging pull request on
an existing stabilisation branch at capture time. Each file is one real
repository node from the capture with one field edited, named in its `edit`
property. Its `expected` value was computed the same way, by promotion-status.

| File                      | Source                                   | Edit                                                       |
| ------------------------- | ---------------------------------------- | ---------------------------------------------------------- |
| `pr-green.json`           | `nim-everywhere` (`batch-09.json`, `r7`) | PR #14's `statusCheckRollup.state`: `FAILURE` -> `SUCCESS` |
| `pr-closed-unmerged.json` | `nim-libvterm` (`batch-10.json`, `r1`)   | PR #12's `state`: `OPEN` -> `CLOSED`                       |

## `derived/inbox-deltas.json`: synthetic edits for the inbox items

Used by `tests/promotion-monitor-inbox.test.ts` (PMON-M3). Nothing in it was
read from GitHub, and no response was captured again: GitHub reads with the
host's `gh` login were allowed only for the one-time PMON-M1 capture above.
Each named delta lists a captured repository and the fields it sets or
removes in that repository's node (paths relative to the node), with the
reason; the test applies deltas in order to a copy of the captured node and
reads the result through the host's recorded `core:github` and the monitor's
real forge reader at the capture's last clock (`2026-11-04T13:07:16Z`).

| Delta                      | Repository            | Edit                                                                                    | Phase after            |
| -------------------------- | --------------------- | --------------------------------------------------------------------------------------- | ---------------------- |
| `pr-red-quiet`             | `codetracer-launcher` | PR #13's head `committedDate` := its branch tip's (`2026-10-26T22:22:20Z`, same commit) | `pr-red`, quiet 9 d    |
| `pr-red-fix-just-pushed`   | `codetracer-launcher` | branch tip oid and date, and PR #13's head date := `2026-11-04T12:47:16Z`               | `pr-red`, quiet 20 min |
| `pr-red-head-only-fresh`   | `codetracer-launcher` | only PR #13's head date := `2026-11-04T12:47:16Z` (not a state GitHub returns)          | `pr-red`, quiet 20 min |
| `pr-red-turns-green`       | `codetracer-launcher` | PR #13's rollup `FAILURE` -> `SUCCESS`                                                  | `pr-green`             |
| `pr-closed-unmerged`       | `nim-libvterm`        | PR #12's `state` `OPEN` -> `CLOSED` (as `pr-closed-unmerged.json`)                      | `pr-closed-unmerged`   |
| `pr-closed-branch-retired` | `nim-libvterm`        | its branch `agents-to-dev-2026-11-04` removed from the branch listing                   | `to-promote`           |
| `anomaly-one-retired`      | `nixos-modules`       | branch `agents-to-dev-2026-11-03` removed from the listing                              | `pr-pending`           |
| `step5-merged-back`        | `io-mon`              | `dev.compare.behindBy` 4 -> 0                                                           | `in-sync`              |
| `pr-green`                 | `nim-everywhere`      | PR #14's rollup `FAILURE` -> `SUCCESS` (as `pr-green.json`)                             | `pr-green`             |

The head commit dates come from the capture where it holds them (a pull
request's head is the tip of its branch, whose `committedDate` the capture
has) or are set relative to the clock (20 minutes before it) to model a push
just made. The test checks that each delta yields the phase in this table.

## `promotion-status-2026-11-04.json`: the operator's snapshot

The output of dotfiles `bin/promotion-status --json` over the 83 repositories
of the 2026-11-04 campaign, as the operator provided it for the PMON-P1
StoryBook prototypes (copied unedited from
`~/ah/promotion-monitor/fixtures-input/` on high-mem-server; SHA-256
`98e7610a6759e7de68c3da25b4cdd76531df48e109efcbf669efe29587b63ba3`). It is
promotion-status's own classification, not this plugin's, with the owning
session of each repository from the campaign file: no running hub session
carried a matching description, so every session has `"id": null` ("not on
hub by description").

By phase: `stale-stabilising` 40, `to-promote` 13, `stabilising` 12, `pr-red`
10, `step5-owed` 3, `pr-green` 2, `anomaly-several-open` 1, `pr-pending` 1,
`in-sync` 1 (nine phases; no `pr-closed-unmerged`).

The snapshot records no capture time. The stories use 2026-11-04T21:17Z, the
input file's modification time, which agrees with the branch ages: the oldest
age of a branch named `agents-to-dev-2026-11-04` is 21.3 h, i.e. 21:18Z within
promotion-status's 0.1 h rounding.

`panel-state.mjs` `fromPromotionStatus` turns it into a panel state; the
renderer tests (`tests/promotion-monitor-render.test.ts`) and the WebUI
stories (`webui/app/src/stories/promotion-monitor/`) use it.

## `live/`: the recording the live tests replay

When the plugin host's environment sets `AH_PLUGIN_HTTP_FIXTURES` to `live/`
(a test, never a tenant), two files there take effect. Neither holds a
response of its own.

- `live/core-github.json` (`{ "index": "../captured-2026-11-04/index.json" }`)
  makes the host offer `core:github` itself, answered from the capture above
  repository by repository (`src/core-services.ts`
  `recordedCoreServicesFromEnv`), instead of asking the server. Until PMON-M4
  the monitor read this capture itself; now it reads it through the broker as
  it reads the server's provider.
- `live/promotion-monitor.json` (`{ "clock": "2026-11-04T13:07:16Z" }`, the
  last batch's capture time) is the clock the monitor classifies at
  (`plugins/promotion-monitor/fixture-reader.mjs`), so the phases are the ones
  the capture had.

Used by `tests/promotion-monitor-live.test.ts`,
`crates/ah-tui/tests/tui_dashboard_pty_promotion_monitor.rs` and
`webui/e2e-tests/tests/plugin-promotion-monitor.spec.ts` (PMON-M2), all
unchanged by the move. `tests/promotion-monitor-live.test.ts` "asks the core
for every forge call" uses only the clock file, and answers the host's
`service/invoke` lines itself, in the server's place.

## `core-github-2026-11-04.json`: the provider's answers

What `forge.provider@1.1`'s `core:github` answers for the monitor's four calls
(`getBranches(["agents"])`, `compareRefs(dev, agents)`,
`listBranches("agents-to-dev-", first 30, compareTo dev)`,
`listPullRequestHeads(dev, last 5)`) on each of the 99 captured repositories, a
failed call as `{ "error": <code> }`. Derived from the capture, not read from
GitHub (no recapture was made; PMON-M1's capture was the one GitHub read
allowed). Written by `tests/forge-provider-refs.test.ts` with
`BLESS_GOLDENS=1` from the host's recorded provider, then formatted with
Prettier; that test and `crates/ah-rest-server/tests/plugin_core_forge.rs`
(the server's provider over a replay of the same batches) both compare their
answers to it, so the two normalizations of the same GraphQL fields cannot
drift apart. A call the capture cannot answer (another branch, ref or base)
is answered "not recorded" by both, never invented.

## `field-check-2026-11-21/`: the PMON-M4 field check

Evidence for PMON-M4, read by no test. Two reads of the 83 repositories of the
2026-11-04 campaign map (`~/.local/state/promotions/campaigns.json` on
high-mem-server, its bare names as `metacraft-labs/<name>`), taken back to
back on 2026-11-21:

- `promotion-status.json`: dotfiles `bin/promotion-status --json` (dotfiles
  `babfae2`), unedited, run from 18:46:00Z to 18:48:13Z, with the campaign
  file's owning sessions from the hub's read-only `ah session list`.
- `panel-rows.json`: the rows of the monitor's web frame from the real plugin
  host (`src/serve.ts`, live GitHub reads) read just before (frame
  18:45:59Z) and just after (frame 18:48:46Z) it, as repository, phase,
  agents ahead, dev ahead, the stabilisation branches shown, the pull request
  (number, state, checks verdict) and the Session cell; and each read's
  comparison with `promotion-status.json` (no difference in either).

The host has no secret store that reaches the monitor (see
`issues/2026-11-21-the-plugin-host-gives-the-promotion-monitor-no-github-token-so-the-live-panel-never-reads-github.org`),
so for these reads the host's `gh` token was handed to the monitor worker's
`secrets` by a preload wrapping `LiveServiceHost.spawn`; nothing else was
changed.

## `repositories-read-2026-11-04.json`: the fetcher's answers

What `repositories.read` (protocol 1.8, the Repository State Fetcher's model
read through the plugin capability) answers for the monitor's two calls since
PMON-M6, `query(url, { branchPrefix: "agents" })` and
`compare(url, "dev", { branchPrefix: "agents" })`, on each of the 99 captured
repositories, keyed by canonical form (`github.com/metacraft-labs/<name>`,
lower case). Derived from the capture, not read from a fetcher (the
repositories have moved on since 2026-11-04): `tests/helpers.ts`
`repositoriesReadFromCapture` maps each GraphQL field to the field the
fetcher answers, and `tests/promotion-monitor-phases.test.ts` checks the file
against it (`BLESS_GOLDENS=1` rewrites it).

- `query`: one remote, `state: "ok"`, confirmed at the batch's capture time,
  with `agents` and every `agents-to-dev-*` branch and its tip.
- `compare`: `baseTip` when the capture has `dev`. The capture does not hold
  `dev`'s tip, so it is the placeholder `devTipPlaceholder` (40 `d`s); the
  monitor reads only whether it is set. Per branch, in name order: `agents`
  with `ahead`/`behind` from `dev.compare`; each stabilisation branch with
  `ahead` from its `toDev.behindBy` (the commits `dev` lacks) and
  `committedAt` from its tip's `committedDate`; its `behind` is not captured
  and is left out. Without `dev` every branch is `known: false`.
- `agent-harbor`, which GitHub did not return, is not in the model:
  `fetched: false`, no remote. The monitor reads it from the forge.

Used by `tests/promotion-monitor-phases.test.ts` ("promotion monitor phases
from repository state") and `tests/promotion-monitor-live.test.ts`
("promotion monitor live refresh on branch change").

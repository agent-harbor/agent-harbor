# Promotion monitor fixtures

Recorded GitHub GraphQL responses for the promotion monitor's phase model
(`plugins/promotion-monitor/phases.mjs`) and its reader
(`plugins/promotion-monitor/github-graphql.mjs`), used by
`tests/promotion-monitor-phases.test.ts`. See PMON-M1 in
`milestones/2026-11-04-Promotion-Monitor.milestones.org`.

## `captured-2026-11-04/`: real responses

Captured once, on 2026-11-04 between 13:06:21Z and 13:07:16Z, with
`gh api graphql` (account `zah`). The query was the one dotfiles
`bin/promotion-status` sends: 8 repositories per query, each under an alias
`r<j>` with the fields of its `REPO_FIELDS` (the same selection as the reader's
`REPO_FIELDS`). The repositories are the 99 product repositories of that day's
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

# Fleet summary fixtures

The simulated fleet that drives the WebUI's fleet pulse stories
(`webui/app/src/stand-ins/fleet-sim.ts` and `fleet-sim-balance.ts`), exported
as the API's own response bodies, so every presentation of the
[fleet summary](../Fleet-Summary.md) (the WebUI strip and dialog, the tray
popup) can render the same cases. What each read carries and which reads are
still gaps on a real server:
[Fleet-Summary.md → Data sources and gaps](../Fleet-Summary.md#data-sources-and-gaps).
What is safe to build from them:
[Fleet-Summary.md → Design status for implementers](../Fleet-Summary.md#design-status-for-implementers).

**Generated, never edited by hand.** The exporter is
`webui/app/src/stand-ins/fleet-fixtures.ts`; the test
`webui/app/src/stand-ins/__tests__/fleet-fixtures.test.ts` fails when a
committed file differs from its output (compared as JSON), when a file is
missing or extra, when a file below is not named here, or when a balance
snapshot lacks a required field of
[`fleet-balance-snapshot.v1`](../../Schemas/fleet-balance-snapshot.v1.schema.json)
or has one it does not allow. To regenerate after changing the simulation or
the exporter, from `webui/app`:

```sh
FLEET_FIXTURES_UPDATE=1 npx vitest run src/stand-ins/__tests__/fleet-fixtures.test.ts
```

## Scenarios

Every scenario runs at seed `11` and starts 2026-11-24 09:00 UTC; the
simulation warms up two hours, so the first point is 11:00 UTC.

| Directory        | The fleet                                                                                                                                                                                                                                                         | What limits it                                    |
| ---------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------- |
| `calm/`          | Few arrivals, quick answers, little ready work, six machines, five accounts                                                                                                                                                                                       | Ready work (backlog)                              |
| `busy/`          | Many arrivals, answers in about five minutes, four accounts                                                                                                                                                                                                       | The operator and accounts, changing over the hour |
| `overloaded/`    | Expensive sessions on five machines: CPU past the ideal, PSI pressure                                                                                                                                                                                             | Machines (compute)                                |
| `limit/`         | At its end state on its five owned machines, nothing rented: the manager resolves about 86 % of blocked sessions, the operator is active long hours, the manager runs away-hours work and the interview is taken; `operator.near_limit` is `near-practical-limit` | The operator, near the practical limit            |
| `remedies-left/` | The `limit` fleet before its end state, with rent-01 rented and idling: the away hours go unused, the delegation and the interview are open; `operator.near_limit` is `remedies-left`, the away-hours remedy first                                                | The operator, with remedies left                  |
| `capped/`        | The `busy` fleet whose workspace caps acquisition: `inference.acquisition` is `capped` (reason `policy`), no subscription offered                                                                                                                                 | Accounts, at the workspace's limit                |
| `away/`          | The operator answers nothing: sessions pile up waiting                                                                                                                                                                                                            | The operator                                      |
| `today/`         | The `busy` fleet on a server of today: only the reads that exist are served; `gaps.json` lists the others                                                                                                                                                         | Unknown (the balance is a gap)                    |

## Points in time

Snapshot files carry the point in their name: `.t00` is 11:00 UTC (after the
warm-up), `.t15` and `.t30` are 15 and 30 minutes later. History files have
no point: they are read at `.t30`, the last point, and cover the window named
below ending then.

## Files

`tNN` is `t00`, `t15` or `t30`. Times are RFC 3339 in UTC; fractional numbers
are rounded to three decimals.

| File                                   | Endpoint                                                                    | Read | Shape                                                                                                                                                                                                        |
| -------------------------------------- | --------------------------------------------------------------------------- | ---- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `metrics-tokens.frame.tNN.json`        | `GET /api/v1/metrics/tokens?scope=fleet` (SSE): one frame's `data:` payload | A1   | The tray activity frame                                                                                                                                                                                      |
| `account-limits.tNN.json`              | `GET /api/v1/account-limits`                                                | A2   | `AccountLimitsList` (rest-client), one `rolling_5h` window per account, synthetic names                                                                                                                      |
| `inbox.tNN.json`                       | `GET /api/v1/inbox`                                                         | A4   | `InboxResponse` (rest-client): one item per waiting session, oldest first                                                                                                                                    |
| `executors-summary.tNN.json`           | `GET /api/v1/executors/summary`                                             | A5   | `ExecutorSummaryResponse` (rest-client)                                                                                                                                                                      |
| `metrics-tokens-history.json`          | `GET /api/v1/metrics/tokens/history?from=&to=&step=15s&scope=fleet`         | G1   | `{"samples": [{"at", "activeAgents", "tokensPerSec", "targetTokensPerSec", "waiting"}]}`, the last hour                                                                                                      |
| `fleet-balance.tNN.json`               | `GET /api/v1/fleet/balance`                                                 | G2   | `fleet-balance-snapshot.v1`                                                                                                                                                                                  |
| `fleet-balance-history.json`           | `GET /api/v1/fleet/balance/history?from=&to=&step=5m&pool=any`              | G3   | `{"from", "to", "step_seconds", "pool", "samples": […], "waste": []}`, the last 24 h                                                                                                                         |
| `fleet-executors-cpu.tNN.json`         | `GET /api/v1/fleet/executors/cpu`                                           | G4   | `{"at", "executors": [{"executor", "cores", "cpu_util", "load1", "psi_cpu_some", "steal", "online"}]}`                                                                                                       |
| `fleet-executors-cpu-history.json`     | `GET /api/v1/fleet/executors/cpu/history?from=&to=&step=60s`                | G4   | `{"steps": [{"at", "online", "total", "mean", "min", "max", "overloaded"}]}`, the last hour                                                                                                                  |
| `fleet-balance-history-executors.json` | `GET /api/v1/fleet/balance/history?…&detail=executors`                      | G4   | `{…, "executors": [{"executor", "ownership", "cores", "samples": [{"at", "busy_cores", "sessions"}]}]}`, the last hour                                                                                       |
| `fleet-remedies.tNN.json`              | `GET /api/v1/fleet/remedies?status=offered`                                 | G5   | `{"items": [{"id", "kind", "action", "pool", "summary", "runs_inline", "href"}]}`                                                                                                                            |
| `inbox-response-times.tNN.json`        | `GET /api/v1/inbox/response-times?window=24h`                               | G6   | `{"window_seconds", "count", "median_seconds", "p90_seconds"}`                                                                                                                                               |
| `inbox-response-times-history.json`    | `GET /api/v1/inbox/response-times/history?from=&to=&step=1h`                | G7   | `{"from", "to", "step_seconds", "target_seconds", "steps": [{"at", "count", "median_seconds", "p90_seconds", "present_median_seconds", "by_responder"}]}`, the last 7 days                                   |
| `operator-attention.json`              | `GET /api/v1/operator/attention?from=&to=&step=1h` (the local daemon only)  | G8   | Below, the last 7 days                                                                                                                                                                                       |
| `operator-policies-codified.json`      | `GET /api/v1/operator/policies/codified?from=&to=`                          | G9   | `{"from", "to", "count", "by_destination": {"behavior_file", "spec", "knowledge_base"}}`, the last 7 days                                                                                                    |
| `metrics-tokens-by-model.json`         | `GET /api/v1/metrics/tokens/by-model?from=&to=`                             | G10  | `{"from", "to", "models": [{"model", "provider", "billing", "tokens_per_sec_now", "input_tokens", "output_tokens", "cache_read_tokens", "cache_write_tokens", "api_rate_equivalent_usd"}]}`, the last 7 days |
| `sessions-breakdown.json`              | `GET /api/v1/sessions/breakdown?group_by=project,agent`                     | G11  | `{"at", "groups": [{"project", "agent", "working", "waiting"}]}`, now                                                                                                                                        |
| `inbox-response-times-histogram.json`  | `GET /api/v1/inbox/response-times/histogram?window=7d`                      | G12  | `{"window_seconds", "buckets": [{"le", "count"}]}`: the `ah_operator_response_seconds` buckets, not cumulative, `le` `null` for the last                                                                     |
| `operator-git-activity.json`           | `GET /api/v1/operator/git-activity?from=&to=`                               | G13  | `{"from", "to", "repositories": [{"repository", "commits", "by_language": [{"language", "added", "edited", "removed"}]}]}`, the last 7 days                                                                  |
| `gaps.json` (`today/` only)            | —                                                                           | —    | `{"GET <path>": <status>}`: the reads a server of today answers without a body (`404`)                                                                                                                       |

**G8's shape** (proposed with the gap, 2026-11-24; the fixtures fix the
field names): `{"from", "to", "step_seconds", "steps": [{"at", "surfaces":
[{"surface", "front_end", "active_seconds", "input_characters": {"typed",
"dictated", "pasted"}, "words_spoken", "input_events": {"answer", "approve",
"reject", "message", "review_comment", "interrupt", "dismiss",
"remedy_accept", "other"}, "read_words_estimated": {"viewport", "gaze"}}]}]}`,
with the surfaces, modes, actions and methods of
[Operator-Capacity.md → S4 to S6](../Operator-Capacity.md#s4-time-in-surfaces);
`gaze` is `null` where eye tracking is not enabled, and a step with no
activity has no surfaces.

**Before the simulation ran.** The 24-hour balance history (G3) and the week
of the operator's answers and attention (G7, G8) are older
than the simulation's two hours: their earlier samples follow each scenario's
typical day (the operator away from 22:00 to 07:00 UTC), and the recorded
samples follow from 09:00 UTC on.

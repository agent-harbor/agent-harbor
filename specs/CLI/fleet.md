# AH CLI: Fleet Balance (`ah fleet`)

[← Back to CLI Overview](README.md)

---

> **Status:** ☐ Proposed, 2026-11-09. Nothing here is implemented. Behaviour is
> specified in the [Fleet Balance](../Fleet-Balance/Fleet-Balance.md) suite; this
> page is the command surface. `ah fleet capacity` is specified with its signals
> in [Fleet-Capacity.md → Surfaces](../Fleet-Capacity.md#surfaces).

`ah fleet` reads the balance of inference, compute and backlog across the
fleet, and lists, accepts and dismisses the remedies Agent Harbor proposes. It
reads the server the caller is connected to. `ah fleet economics` prices the
fleet from what the operator pays. Visibility follows `ah executor
list`. Prices are printed only by `ah fleet remedy show`
([Remedies.md → Prices](../Fleet-Balance/Remedies.md#prices)).

Every command takes:

```text
OPTIONS
  --server <NAME|URL>     Target server (default: the configured hub; for
                          ah fleet balance, this machine's daemon)
  --json                  Machine-readable output: the REST resource's JSON
```

`ah fleet balance` without `--server` or `--api-base-url` asks this
machine's daemon, whatever hub the configuration, `AH_REMOTE_SERVER`,
`AH_REST_BASE_URL` or the hub-token variables name (choices of 2026-12-13
and 2026-12-16, below). `--api-base-url` and `AH_API_BASE_URL` select the
server, as [Remote-Mode.md §4](../Remote-Mode.md) says for every command.

## `ah fleet balance`

```text
ah fleet balance [OPTIONS]

DESCRIPTION: The balance of inference, compute, backlog and operator
             capacity per capacity pool: sustainable sessions of each
             resource, throughput, the binding resource and the deficit,
             work waiting on the operator, the operator verdict, and the
             largest perishable surplus.

OPTIONS:
  --pool <POOL>           Only this pool (e.g. any, macos-arm64)
  --accounts              Add one row per account (its sustainable sessions)
  --executors             Add one row per executor (its sustainable sessions)
  --operator              Add the operator block: verdict, basis, attention per
                          session-hour, attention available, median present
                          latency against the target, oldest wait
  --history <RANGE>       Samples and waste events over RANGE (e.g. 7d, 2026-10)
  --step <DURATION>       Sample step for --history (default: 1h)
  --watch                 Stay attached and reprint on every balance event
```

Default output:

```text
POOL          INFERENCE  COMPUTE  BACKLOG  OPERATOR  THROUGHPUT  STATE     DEFICIT  ON YOU
any                  22       14        6        16           6  backlog         8  6
macos-arm64          18        2        5         8           2  compute         3  0

Operator: ok · answers in 6m50s (median, present; target 15m) · oldest wait 21m
Perishable: 31.5 session-hours of quota on acc_01H… reset unused at 2026-11-10 07:00
Backlog low: since 11:20 (ready work 0.55 × room, after 61 h of plenty) · conversation c_01J…
```

Sessions are shown rounded to whole numbers. The `OPERATOR` column and the
`Operator:` line are proposed (2026-11-24,
[Operator-Capacity.md](../Fleet-Balance/Operator-Capacity.md)). The
`Backlog low:` line, printed only while the
[`fleet.backlog_low`](../Fleet-Balance/Backlog-Remedies.md#the-low-backlog-condition-fleetbacklog_low)
alert holds, is proposed (2026-11-26); its data is
`GET /api/v1/fleet/backlog-low`.

_Choices made in implementation, 2026-12-13 (decided by agent-upgrades for
FBAL-M4; ☐ not yet approved by the operator):_

- Without `--server`, `ah fleet balance` asks this machine's daemon, which
  computes the balance, not the configured hub.
- Exit status: 0 on success, 1 when the command fails for another reason
  (2026-12-14, below), 2 for usage errors, 3 when the server does not compute
  the balance (`501`), 4 when the server cannot be reached, and 5 when it
  refuses the caller (`401`, `403`).
- The table shows whole numbers, and `-` for an unknown operator or backlog
  supply and for a pool with no deficit. `ON YOU` is the pool's work waiting
  on the operator, all kinds together. The `Operator:` and `Perishable:`
  lines appear only when the snapshot has an operator block or perishable
  surplus. `--json` prints the REST body. `--history` and `--watch` are not
  served yet and are refused as usage errors; the `Backlog low:` line waits
  for its endpoint.

_Choices made in implementation, 2026-12-14 (decided by agent-upgrades for
FBAL-M4; ☐ awaiting the operator):_

- `--operator` adds one line under `Operator:`, with the basis, the attention
  one session-hour needs, the attention available per hour, and `capped` when
  `O` was capped at `fleet.balance.operator.max-sessions`:

  ```text
    basis measured · attention 3.0 min per session-hour · 18.5 min available per hour
  ```

- `--accounts` and `--executors` print one line per account or executor
  under the table: `Account <id>: <n> sessions`, `Executor <id>: <n> sessions`.
- Exit status 1 means the command failed for any other reason: a server
  error, a snapshot that does not read, or anything the statuses above do not
  cover. Every status but 0 prints its reason on stderr.

_Choices made in implementation, 2026-12-15 (decided by agent-upgrades
2026-12-15, ☐ awaiting the operator):_

- `--step` is a later option, served with `--history`. Until then it is
  refused as a usage error (exit 2), as `--history` is.
- `--json` honours `--pool`: it prints that pool's object from the
  snapshot's `pools`, not the whole body.
- `--remote-server` names a server as `--server` does: either one makes the
  command ask that server instead of this machine's daemon.
- _Decided by agent-upgrades 2026-12-16, ☐ awaiting the operator; reverses
  2026-12-15 (2):_ `AH_API_BASE_URL`, whether from the environment or set
  by `ah` from `--api-base-url`, makes `ah fleet balance` ask that server
  and never this machine's daemon, exactly as
  [Remote-Mode.md §4](../Remote-Mode.md) says for every command (and, as
  there, before `--server`). The local-daemon default of 2026-12-13
  concerns only a hub set in the configuration (`remote-server`),
  `AH_REMOTE_SERVER`, `AH_REST_BASE_URL` and the hub-token variables
  (`AH_API_KEY`, `AH_JWT`, `AH_BEARER`, `AH_REST_TOKEN`, `AH_REST_BEARER`):
  those do not redirect the command, and the default stays this machine's
  daemon. `--server` and `--remote-server` still select a server.
- `--api-key` or `--bearer-token` without a server (`--server`,
  `--remote-server`, `--api-base-url` or `AH_API_BASE_URL`) is a usage
  error (exit 2): the daemon is asked with its own GUI token, and the key
  would be dropped.
- `--pool` with a name the snapshot does not know is a usage error (exit 2),
  in table and `--json` mode alike; stderr says `unknown pool <name>` and
  lists the known pools. A known pool without data yet (`any`, which every
  server knows, before the server has a row for it) prints the header, or
  with `--json` an object naming the pool with every other member `null`,
  and exits 0.
- The `ah_fleet_balance_sessions` HELP text stays as
  [Fleet-Observability.md §5.2](../Fleet-Observability.md#52-fleet-balance-and-operator-capacity-metrics)
  gives it; that an unknown supply has no series is stated in
  [Balance-Model.md → Interfaces](../Fleet-Balance/Balance-Model.md#interfaces).

Known limitations:

- When this machine's daemon refuses to mint the GUI token, the command
  exits 4, as when the daemon cannot be reached: `webui::cli_ui_credential`
  does not report which of the two happened
  (`issues/2026-12-15-ah-fleet-balance-cannot-tell-a-refused-gui-token-from-an-unreachable-daemon.org`).

## `ah fleet remedy`

```text
ah fleet remedy list [OPTIONS]
ah fleet remedy show <ID> [OPTIONS]
ah fleet remedy accept <ID> [--option <N>] [OPTIONS]
ah fleet remedy dismiss <ID> [--snooze <DURATION> | --never] [OPTIONS]
ah fleet remedy rules [--remove <RULE-ID>] [OPTIONS]

DESCRIPTION: Remedies for the fleet's deficits and perishable surplus.

SUBCOMMANDS:
  list                    Open remedies, ranked, with kind, pool, action and effect
  show                    One remedy: options, effect, time to effect, price and
                          its source, autonomy, status and evidence
  accept                  Accept an option (default 0). A priced option needs the
                          spend.approve grant within the caller's envelope
  dismiss                 Snooze the same action for the same pool (default 24h),
                          or record a rule never to offer it again (--never)
  rules                   List or remove dismissal rules

OPTIONS (list):
  --status <STATUS>       offered (default), accepted, in_progress,
                          waiting_on_person, done, all
  --kind <KIND>           inference, compute, backlog, operator, release
```

Exit status: 0 on success, 2 for usage errors, 3 when a remedy is not found or
not visible, 4 when the server cannot be reached, and 5 when an accept is refused
for lack of authority. The refusal message names the missing grant.

Automatic renting is not a remedy subcommand. It is a configuration policy,
for example `ah config set fleet.remedies.rent.policy automatic --scope user`
([Compute-Remedies.md → Rental policy](../Fleet-Balance/Compute-Remedies.md#rental-policy)).

## `ah fleet away`

☐ Proposed 2026-11-25 ([Away-Hours.md](../Fleet-Balance/Away-Hours.md)).

```text
ah fleet away [OPTIONS]

DESCRIPTION: Capacity while the operator is away: the away condition now
             (fleet.away_spare) and the away-capacity-unused evidence over a
             span: away hours, compute and inference offered and unused, the
             session-hours worked by origin, ready work that waited, quota
             reset unused, and whether the evidence holds.

OPTIONS:
  --span <DURATION>       The evidence's span (default: fleet.balance.away.span, 7d)
  --windows               Add one row per away window of the span
  --now                   Only the away condition now
```

Default output:

```text
Away now: no (present since 08:05)
Last 7d: 71.5 h away · unused: compute 82 % (331 sh), inference 64 % (121 sh), both 41 sh
Worked while away: operator 60 sh, manager 3.5 sh · quota reset unused 12 sh
Evidence: holds (raise at 50 %, clear under 30 %) · remedy rem_01J… offered
```

`sh` is session-hours. The data is `GET /api/v1/fleet/away` and
`GET /api/v1/fleet/away/evidence`.

## `ah fleet hunt`

```text
ah fleet hunt start --workspace <WS> [--kind <KIND>] [--budget <SESSION-HOURS>] [OPTIONS]
ah fleet hunt list [OPTIONS]
ah fleet hunt stop <CAMPAIGN-ID> [OPTIONS]

DESCRIPTION: Issue-hunting campaigns, started by hand or listed with the
             ones the fleet manager's hunting triggers started.

OPTIONS (start):
  --workspace <WS>        Workspace to hunt in
  --kind <KIND>           spec-review, conformance-audit, review-sweep, test-gap,
                          qa-session, confirmation (default: chosen by yield)
  --budget <HOURS>        Session-hours the campaign may spend (default: the
                          execution profile's budget, else
                          fleet.balance.hunt.campaign-budget, 8)
  --scope <PATH>...       Restrict to these spec sections, modules or PRDs; for
                          a confirmation campaign, to these issues
  --confirm <WHEN>        inline: confirm each finding as soon as it is filed;
                          deferred: file only, and leave the tests to a
                          confirmation campaign or to the fix session
                          (default: fleet.balance.hunt.confirm)
  --finder <AGENT>[:<MODEL>][@<EFFORT>]
                          Agent, model and effort that hunt
  --checker <AGENT>[:<MODEL>][@<EFFORT>]
                          Agent, model and effort of the independent check
  --confirmer <AGENT>[:<MODEL>][@<EFFORT>]
                          Agent, model and effort that write the adversarial
                          tests
```

The three role flags override `fleet.balance.hunt.finder`, `.checker` and
`.confirmer`
([Issue-Hunting-Campaigns.md → Who does each step, and when](../Fleet-Balance/Issue-Hunting-Campaigns.md#who-does-each-step-and-when)).

`list` prints each campaign's kind, workspace, budget spent, filed, confirmed
and rejected findings, findings awaiting a decision, yield and precision, the
agent and model of each role with what it spent, and its stop reason once
stopped
([Issue-Hunting-Campaigns.md → Yield and stopping](../Fleet-Balance/Issue-Hunting-Campaigns.md#yield-and-stopping)).

## `ah fleet economics`

```text
ah fleet economics [OPTIONS]
ah fleet economics set <EXECUTOR|ACCOUNT> <KEY>=<VALUE>... [OPTIONS]
ah fleet economics review [--pool <POOL>] [OPTIONS]

DESCRIPTION: Cost per session-hour of every owned host, rental and
             subscription, the cost of waste, unmet demand per capacity pool,
             and the latest acquisition review.

OPTIONS:
  --period <RANGE>        Period to report (default: 90d)
  --pool <POOL>           Only this pool
  --csv                   Export every input and measure as CSV

SUBCOMMANDS:
  set                     Record cost inputs, e.g. purchase-price=2400
                          purchase-date=2025-03-01 service-life=36m
                          power-watts=85 tariff=0.21 upkeep=10
  review                  Start an acquisition review now: an agent session that
                          reads the measurements and the workspace's compute
                          acquisition document (fleet.compute-acquisition.guide-path)
                          and files a recommendation
```

Amounts of money are printed only for callers who hold `spend.approve`. Others
get utilization and session-hours
([Fleet-Economics.md → Report and visibility](../Fleet-Balance/Fleet-Economics.md#report-and-visibility)).

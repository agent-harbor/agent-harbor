<!-- cspell:ignore underutilization -->

# AH CLI: Account Limits (`ah account-limits`)

[← Back to CLI Overview](README.md)

---

> **Status:** ⚠ Implemented (milestone AL42 in
> [2026-11-04-Account-Limits-Dashboard-Hub-and-Later.milestones.org](../../milestones/2026-11-04-Account-Limits-Dashboard-Hub-and-Later.milestones.org),
> operator decision of 2026-10-30; the verb itself is AL34's): the hub as the
> source, the hub options, the exit statuses, `view`, and the dense table. Its
> tests pass; the live check on the operator's workstation has not run yet.
> Behaviour is specified in [Account-Limits-Dashboard.md](../Account-Limits-Dashboard.md),
> § "Hub as the source of truth" and § CLI, "`ah account-limits`" (with its
> "As implemented (AL42)"); this page is the command surface.

`ah account-limits` is the account limits dashboard on the command line: every
account's limit windows, reset times, bankable resets and the age of its newest
reading, for the operator's whole fleet. It reads the **hub**, the Agent Harbor
server every collection point pushes its observations to, so it shows the same
values as the WebUI, the Electron app and the TUI at the same moment. It never
prints a secret.

It keeps AL34's form, `ah account-limits [ACCOUNT] [OPTIONS]`: no ACCOUNT prints
the table, an ACCOUNT the one-account detail, and `ACCOUNT --history <WINDOW>`
one window's history. It differs from
[`ah credentials status`](credentials.md#ah-credentials-status), which stays
the credential-centric view and, from AL42, reads the hub through the same
reader: `ah account-limits` prints the columns of the WebUI's dense table, in
the WebUI's default order (Account-Limits-Dashboard.md Open Question 22).

## Hub selection and the local copy

Every form takes these options:

```text
OPTIONS
  --hub <NAME>                  The hub, as a name of the user configuration's
                                [servers.<name>] catalog. Default: the catalog name
                                in credentials.account-limits.sync-server. A URL
                                (any value containing "://") is refused with exit
                                status 2: only a catalog entry carries the hub's
                                credential (Account-Limits-Dashboard.md AL16)
  --local                       Read this device's local copy instead of the hub:
                                the device daemon's store (its own readings merged
                                with the rows it last pulled from the hub)
  --no-fallback                 Never read the local copy: when the hub cannot be
                                read, print nothing and exit 4. Conflicts with
                                --local
  --hub-timeout <DURATION>      How long to wait for the hub before the fallback
                                (default: credentials.account-limits.hub-timeout,
                                3s; 1s to 60s)
  --json                        Machine-readable output (below)
```

The hub is read directly, with the catalog entry's credential
(`server_access::resolve_server_access`: the stored `ah login` session, else the
entry's API key); a read needs no daemon and never starts one (only `--refresh`
asks the local daemon, starting it). With no hub
configured and no `--hub`, the local daemon is the whole view, as before
AL42 (found or started, else its database read-only), and the command says
"This device's data only (no hub configured)"; `--no-fallback` then prints
nothing and exits 4.

When the hub cannot be read (not reachable, no answer within the timeout, a
refused credential, a `5xx`, or a server that does not serve account limits),
the command reads the local copy instead: the daemon's routes with `view=local`,
or, when no daemon answers, the daemon database read-only. It then prints, on
stderr, a line that names the hub and the copy's time, and exits 3:

```text
Hub hub-a unreachable since 13:02; showing this device's local copy as of 12:58
```

When the copy last merged the hub's rows longer ago than
`credentials.account-limits.fallback-max-age` (default 24 h), only this
device's own readings are shown, and the line says so ("… showing this device's
own readings only (the fleet copy is older than 24 h)"). `--json` carries the
same facts in `view` (below), so a script never takes the local copy for the
hub's view.

## Exit status

| Status | Meaning                                                                                                         |
| ------ | --------------------------------------------------------------------------------------------------------------- |
| 0      | The hub's view was printed; or the local copy, asked for with `--local` or because no hub is configured         |
| 1      | An error: an unknown or ambiguous ACCOUNT, an unreadable answer, a `--refresh` no daemon could make             |
| 2      | A usage error, a URL given to `--hub`, a `--hub` name the catalog does not have, a `--hub-timeout` out of range |
| 3      | The hub could not be read, and the local copy was printed in its place, marked                                  |
| 4      | Nothing could be printed: the hub could not be read and `--no-fallback` was given, or no local copy exists      |

`--watch` ends with status 0 on Ctrl-C, whatever the origin was meanwhile.

## The `view` object

Every `--json` answer, and the first NDJSON event of a watch, carries `view`
(Account-Limits-Dashboard.md § "The `view` object"):

```json
{
  "origin": "local_fallback",
  "hub": "hub-a",
  "as_of_ms": 1793450280000,
  "hub_unreachable_since_ms": 1793450520000,
  "reason": "unreachable",
  "scope": "fleet"
}
```

`origin` is `hub`, `local_fallback`, `local` (`--local`) or `local_only` (no hub
configured). `reason` comes from a fixed vocabulary (`unreachable`, `timeout`,
`refused`, `unavailable`, `unsupported`, `forced_local`, `not_configured`, and
from AL49, for a hub whose catalog entry names several addresses,
`all_addresses_unreachable` and `all_addresses_timeout`), never from response
text. `hub` is the catalog name, never its URL or any of its addresses. A hub
answering through one of its `fallback_urls` is `origin: hub`, with no line
(`specs/Account-Limits-Dashboard.md` § "As implemented (AL49)").

## ah account-limits

```text
ah account-limits [ACCOUNT] [OPTIONS]

DESCRIPTION
  Without ACCOUNT: the fleet's accounts, one row per account, in the columns
  and the default order of the WebUI dashboard's dense table. With ACCOUNT: that
  account's detail, what the WebUI shows when its row is opened. With ACCOUNT
  and --history: one window's stored history. Read from the hub.

ARGUMENTS
  [ACCOUNT]                     <agent>:<name>, a registry name or an alias (a
                                name several agents share selects each). No
                                match is an error (exit 1)

OPTIONS
  --provider <P>                Only accounts of this limit provider
  --agent <A>                   Only accounts of this agent
  --sort <ORDER>                underutilization (default), nearest-reset,
                                alphabetical, age, availability, provider
  --watch                       Keep the view live over the hub's event stream
                                until Ctrl-C; redrawn on every event and every
                                second. Origin changes are shown as they happen
  --json                        The list ({now_ms, accounts, view}), or one
                                account in the REST shape with view; with
                                --watch, NDJSON events {"event": <name>,
                                "data": <payload>}, starting with "snapshot" and
                                including "view"
  --refresh                     Ask the local daemon to refresh the listed
                                accounts (starting it when it is not running),
                                wait for each refresh to finish and to reach the
                                hub (refresh_pushed), then print the hub's view.
                                As `ah credentials status --refresh` (AL34)
  --timeout-seconds <N>         The longest wait for --refresh (default 120,
                                1-3600)
  --history <WINDOW>            The hub's stored history of one window of
                                ACCOUNT (requires ACCOUNT; a name several agents
                                share is refused). WINDOW is a window kind: 5h
                                (or rolling_5h), weekly, daily, monthly,
                                per_minute, credits, overage, other
  --since <DURATION|RFC3339>    With --history: only readings observed since
                                then (90m, 36h, 7d, 2w, or an RFC 3339 time)
  --scope <SCOPE>               With --history: the window's scope (opus,
                                sonnet, ...); the account-wide window when
                                omitted
  --limit <N>                   With --history: at most N rows, the newest
                                (1-5000, default 1000)
  (and the options of "Hub selection and the local copy")
```

`--provider`, `--agent`, `--json`, `--watch`, `--refresh`, `--timeout-seconds`,
`--history`, `--since`, `--scope` and `--limit` are AL34's, with the spelling
and defaults of `ah credentials status`. AL42 adds the sort orders other than
`availability` and `provider`, makes `underutilization` the default (AL34's is
`provider`), and adds the hub options.

### The table

`underutilization` is the 5-hour underutilization score
(Account-Limits-Dashboard.md § "Pacing and the underutilization score"):
accounts using their 5-hour window most slowly against linear pacing first, then
accounts with no 5-hour reading, then depleted ones: weekly-depleted accounts by
their weekly reset, soonest first (none stated last), then 5h-depleted ones by
their 5-hour reset (AL45, operator request 2026-11-02); ties by account id. The
score is evaluated at the command's clock, as the WebUI evaluates it at its
render time. The other orders are the WebUI's. `provider` groups by limit
provider and, within one, lists the weekly-depleted accounts, then the
5h-depleted ones, in the same reset order, then the rest by weekly remaining
share, most first; it is evaluated at the command's clock too.

Invented example:

```text
Fleet view from hub hub-a · 6 accounts
ACCOUNT             5H         WEEKLY     RESETS IN     RESETS        DATA
claude:work-a  max  5% under   40% under  4h40m · 3d6h  1 available?  fresh · 2m · api
codex:team-1        30% under  55% over   2h14m · 18h   3 banked      fresh · <1m · proxy
claude:fresh-b      —          —          —             —             no data yet
codex:team-2        81% over   62% over   1h05m · 2d    0 banked      stale · 3h · proxy
claude:work-c  pro  100% full  71% over   48m · 4d2h    —             fresh · 5m · proxy
amp:main            -          -          -             -             no limit source
```

- **ACCOUNT** is `<agent>:<name>`, then the plan when one is known (with the
  `Family · Tier` of the subscription model when it is served; for Claude,
  from AL48, `Pro`, `Max`, `Ultra` or `Max or Ultra`).
- **5H** and **WEEKLY** are the account-wide `rolling_5h` and `weekly` windows:
  the used share and how it compares with the ideal-burn marker
  (`expected_pct`): `under` at or below it, `over` above it, `full` for a
  depleted window (limited, or 100 % used). A window whose reset passed since it
  was observed reads its reset time only, `reset at 14:05` (the friendly local
  clock), with no share or pace word (milestone AL51); the order still reads it
  as freshly reset. `—` is no data yet, `-` a
  window the account does not have. An account whose 5-hour limit is absent
  (a verified Ultra account, AL48) reads `no 5h cap` in 5H.
- **RESETS IN** is the time to the 5-hour reset, then to the weekly one (the
  WebUI's "Resets in"); `-` for a side with no reset ahead.
- **RESETS** is the banked-reset reading's label (`3 banked`, `1 available`,
  `next: 18:00`), `?` after an unconfirmed one (Claude's mapping) and `stale`
  after a stale one; `—` for a Claude or Codex account whose count was not
  observed yet and `-` for a provider without the feature. It is the WebUI's
  "Resets" column, named "Bankable" before AL44's rename (the operator's
  request).
- **DATA** is the freshness, age and source of the newest reading, or
  `refreshing…` while some device refreshes the account.

On a terminal the table is fitted to its width, dropping DATA's source first,
then DATA, then the plan; the windows, the reset times and the reset count stay. Off a
terminal it is unstyled and never truncated. Color, where used, always comes
with the words above.

A list without accounts is the same table: the header line, then `No accounts.`
in the rows' place (one adaptive layout, Account-Limits-Dashboard.md § WebUI
dashboard, "One adaptive layout"; before the AL44 addendum of 2026-11-02 the
line was printed alone). `--json` is unchanged.

☐ **Planned (AL54, AL55).** On a terminal, with `NO_COLOR` unset or empty, the
share in 5H and WEEKLY (`42% under`) is coloured by severity: green below 75 %,
amber from 75 % or on a provider `warning`, red from 90 % and for `full`
(Account-Limits-Dashboard.md § Numeric usage coloured by severity). The cell
keeps its pace word and draws no bar. Off a terminal or under `NO_COLOR` the
output is unchanged byte for byte. Dead accounts (retired, or a login expired
or signed out for 7 days; Account-Limits-Dashboard.md § Dead accounts) are left
out of the table, and a one-line footer counts them:
`2 dead accounts not shown; --dead to list them`. `--dead` lists only them with
a REASON column, `--all` lists every account, and `--json` still carries every
account as served. Against the hub's fleet view, a retired copy is not told
apart and an account that no device holds stays listed, until AL55-hub.
Invented example of `--dead`:

```text
ACCOUNT          REASON
codex:lab-old    login expired Oct 21
claude:ci-tmp-7  signed out, no reading since Oct 28
```

☐ **Pending (AL55-hub, blocked until the operator assigns its owner).** A dead
account that no live device holds would be forgotten on the hub, reversibly:

```text
ah account-limits forget <ACCOUNT> [--undo] [--json]
```

It would be refused (exit 1) for an account a live device still holds, naming
the devices and the credential verb to run there. Who may run it is Open
Question 31 of Account-Limits-Dashboard.md, open with the ownership.

### One account

The detail lists every window (kind, scope, status, used share and raw numbers,
absolute reset, source, age and device), the 5-hour pace (`5h pace: 0.40× ideal
pace`),
the availability, the banked resets with their as-of time, each device's
collector state and last refresh ("dev-desk: last refresh 2m ago via provider
API"), and the credential and session badges of `ah credentials status`. Times
are local.

### History

The table and its rules are those of `ah credentials status --history`
([credentials.md](credentials.md#ah-credentials-status)), read from the hub's
`GET /api/v1/account-limits/{account_id}/history`, which holds every device's
readings, oldest first. In the fallback the local copy's history holds this
device's readings and the other devices' readings it pulled while it was in
sync, not necessarily all of them; the fallback line says so ("… showing this
device's local history as of 12:58").

## ah account-limits plan-worth

```text
ah account-limits plan-worth [--json]

DESCRIPTION
  What each priced subscription plan of the server's accounts is worth a month
  in API-equivalent dollars, one row per account, model class and speed mode
  the plan-cost oracle prices, with the estimate's state and interval
  (Account-Limits-Dashboard.md AL-AREQ12). Read from the local daemon.

OPTIONS
  --json                        The listing as the server serves it:
                                {now_ms, rows: [PlanWorthRow]}
```

`plan-worth` takes the place of ACCOUNT, which it can never be: an account id
holds `:`. It reads `GET /api/v1/account-limits/plan-worth`
([REST-Service/API.md § Plan worth](../REST-Service/API.md#plan-worth)) from the
server the CLI's REST target resolves to with no target given: this machine's
daemon, found as an observer. It does not read the hub, and the options of "Hub
selection and the local copy" and the other options of `ah account-limits` are
accepted and have no effect on it
(issues/2026-11-24-ah-account-limits-plan-worth-reads-the-local-daemon-not-the-hub.org).

**Output.** A header and one line per row, in the server's order (each
account's series with a prior first, then its observed series):

```text
ACCOUNT                  PLAN                            CLASS       MODE      STATE                 K USD/WEEK   K 90% INTERVAL   WORTH/MONTH   PRICE/MO  WORTH/$  OBS
claude:work              claude-max (assumed tier)       opus        standard  prior (unrescaled)           775   520-1316                3371        100    33.71    0
```

| Column           | Meaning                                                                                                                                             |
| ---------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ACCOUNT`        | `<agent>:<name>`                                                                                                                                    |
| `PLAN`           | the prior rows' plan; `(assumed tier)` when the plan-tier mapping is assumed, not confirmed by the operator (Credentials-Management.md § Plan cost) |
| `CLASS`          | the model class: `opus`, `sonnet`, `sol`, ...                                                                                                       |
| `MODE`           | `standard` or `fast`                                                                                                                                |
| `STATE`          | the estimate's state, `prior`, `blended` or `measured`; `(unrescaled)` on a `prior` row whose prior is not rescaled to the account's cache mix      |
| `K USD/WEEK`     | the estimate of `K`, API-equivalent USD of one full weekly window                                                                                   |
| `K 90% INTERVAL` | its 90% interval                                                                                                                                    |
| `WORTH/MONTH`    | `K` × 4.35, API-equivalent USD                                                                                                                      |
| `PRICE/MO`       | the plan's price per month, USD                                                                                                                     |
| `WORTH/$`        | worth per dollar of the price; `-` for a plan priced at 0                                                                                           |
| `OBS`            | usable window observations behind the measurement                                                                                                   |

With no priced row it prints the header and `(no priced plan: no account has a
priced plan tier)`. `--json` prints the listing with every field of the REST
row, `mapping_source`, `provider` and `prior_derived` among them.

**Exit status.** 0 when the listing was printed (an empty one included); 1 when
no daemon answered or its answer was an error or not a listing; 2 for a usage
error.

## Examples

```sh
ah account-limits
ah account-limits --agent claude --watch
ah account-limits --sort nearest-reset --json
ah account-limits claude:work-a
ah account-limits claude:work-a --history 5h --since 36h
ah account-limits --hub hub-b --no-fallback --json
ah account-limits --local
ah account-limits plan-worth
ah account-limits plan-worth --json
```

---

[← Back to CLI Overview](README.md)

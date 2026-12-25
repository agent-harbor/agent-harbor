<!-- cspell:ignore rollover rollovers backtest backtests backtested recompute recomputes -->

# Loss Metrics: Unspent Limits Loss and Cold Cache Loss

> **Status:** 🚧 Proposed. Milestones LSM1-LSM9 in
> [2026-11-15-Loss-Metrics.milestones.org](../milestones/2026-11-15-Loss-Metrics.milestones.org).
> The requirements are `[status:proposed]` until the operator confirms the definitions and the numbers
> (the 5% unspent threshold, the six-hour reading rule and the cold-turn rule). The operator asked for both
> losses to be tracked in Prometheus on 2026-11-15; the choices the operator did not answer are recorded in
> [Decisions](#loss-decisions) as the manager's recommendations.

## Overview

Two costs of running a fleet of subscription accounts stay invisible today:

- **Unspent Limits Loss (ULL).** A limit window resets and the quota left in it is gone. The recorded fleet
  series (2026-11-02 to 2026-11-14) show 4 of 47 completed weekly windows that ended with more than 5%
  unspent and were never limited (0.76 account-weeks; 7 of the 47 ended below 100% and were never limited at any
  unspent share, [LD-7](#loss-decisions)). Quota unspent at the weekly boundary is forfeited
  ([MAS-AREQ7](Credentials-Management.md#mas-areq7)), and nothing counted it.
- **Cold Cache Loss (CCL).** A turn that had to write its provider prompt cache again, because the cache
  expired in a gap or because the session moved to another account, paid for a prefix a cache read would have
  served at a fraction of the price. The working definition is the operator's
  `docs/development-economics/losses.md` in the dotfiles repository; this spec takes it over and the dotfiles
  document links here.

This spec defines both, the Prometheus series that carry them, and the rules that keep the numbers honest. It
changes no selection behavior. Selection (the expiry preference, admission) reads other series; these are
observations.

**Related:** [Credentials-Management.md](Credentials-Management.md) (the weekly boundary, MAS-INV29: the hub
holds no state outside its database), [Account-Limits-Dashboard.md](Account-Limits-Dashboard.md) (window
readings and their retention, AL18),
[Credentials-Management.md → Session-to-Account Affinity and Persistence](Credentials-Management.md#session-to-account-affinity-and-persistence-)
(RAR1 cache affinity and the account cache ledger).

<a id="loss-decisions"></a>

## Decisions and open points

| ID    | Decision                                                                                                                                                                                                                                                                                                                                                                                                                                                      | Source                                                                                                                                                                                                                                                                                                   |
| ----- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| LD-1  | The loss-window threshold is 5% unspent.                                                                                                                                                                                                                                                                                                                                                                                                                      | Manager's recommendation, 2026-11-15; the operator did not object.                                                                                                                                                                                                                                       |
| LD-2  | The rules in the infra repository only record. No alert is added.                                                                                                                                                                                                                                                                                                                                                                                             | Manager's recommendation, 2026-11-15.                                                                                                                                                                                                                                                                    |
| LD-3  | The definitions live here, in `specs/Loss-Metrics.md`, not in `Credentials-Management.md`.                                                                                                                                                                                                                                                                                                                                                                    | Manager's recommendation, 2026-11-15.                                                                                                                                                                                                                                                                    |
| LD-4  | The Codex part of ULL starts when the Codex limit series are live again (they have been flat 0 since about 2026-11-03; the operator and another manager are fixing that).                                                                                                                                                                                                                                                                                     | Operator, 2026-11-15.                                                                                                                                                                                                                                                                                    |
| LD-5  | The campaign's drivers run pinned to one Claude account that resets on 2026-11-16 (`fleet-campaign launch --account`), so their work burns its unspent quota.                                                                                                                                                                                                                                                                                                 | Operator, 2026-11-15.                                                                                                                                                                                                                                                                                    |
| LD-6  | An account whose standing is not good is not pinned for the campaign's manual depletion, and its windows are not ULL (coordinator, 2026-11-15; the operator named `account-A` and `account-B`).                                                                                                                                                                                                                                                               | Coordinator, 2026-11-15.                                                                                                                                                                                                                                                                                 |
| LD-7  | The recorded baseline at the 5% threshold (LD-1) is 4 of 47 completed weekly windows (0.76 account-weeks). The original 7 was the count of windows that ended below 100% and were never limited, at any unspent share.                                                                                                                                                                                                                                        | Manager, 2026-11-16: the original 7 was the count of windows ended below 100% and never limited at any unspent share; at the 5% threshold the baseline is 4 of 47, 0.76 account-weeks.                                                                                                                   |
| LD-8  | Money is shown only where the model's price is known. The loss series carry no model label (LOSS-INV3), so a per-model price cannot be applied to them in the dashboard. Until a per-model cost model, with the per-model token stats it needs, exists (the operator's cost model in dotfiles `docs/development-economics/` is the source to build it from), the dashboard shows tokens and no dollar panel; a model label on the loss series is not the way. | Operator, 2026-11-17: "The price depends on the model. We can show tokens when we don't have the stats and the cost model fully populated".                                                                                                                                                              |
| LD-9  | A gauge reading the account has none of yet (`account_unspent_ratio`, `account_hours_to_reset`) is NaN, not absent, so every served account is on every per-account series ([LOSS-INV1](#loss-invs), [LOSS-AREQ2](#loss-areq2)); an aggregate drops the NaN first.                                                                                                                                                                                            | Operator, 2026-12-19 (q-20261219T122751-c001fe).                                                                                                                                                                                                                                                         |
| LD-10 | ULL has at most 1000 series, so every served account has its weekly and 5-hour account-windows on both families from the first scrape ([LOSS-INV3](#loss-invs)).                                                                                                                                                                                                                                                                                              | Operator, 2026-12-19 (q-20261219T110902-42a05e, q-20261219T122751-c001fe).                                                                                                                                                                                                                               |
| LD-11 | CCL names at most 64 `(agent, account)` pairs (585 series, bound 600; [LOSS-INV3](#loss-invs)).                                                                                                                                                                                                                                                                                                                                                               | Operator, 2026-12-19 (q-20261219T122751-c001fe).                                                                                                                                                                                                                                                         |
| LD-12 | Utilization only rises within one window, so a last reading with at most 5% unspent holds to the window's end whatever its age, and a limit recorded in the window makes it `limited` without a fresh reading. The six-hour rule keeps applying to a last reading with more than 5% unspent ([LOSS-AREQ1](#loss-areq1)).                                                                                                                                      | Manager, 2026-12-24: in 7 days 21 of 24 ended weekly windows were `unknown`, nearly all of accounts used up days earlier, which get no requests and so no late reading.                                                                                                                                  |
| LD-13 | A reading is current only for the window it was taken in: once that window's reset has passed, the unspent gauge is NaN until a reading of the next window arrives ([LOSS-AREQ2](#loss-areq2)). A weekly window nobody read is counted `unknown`, not left out ([LOSS-AREQ1](#loss-areq1)).                                                                                                                                                                   | Manager, 2026-12-24: one account's gauge showed the previous window's 0 through a whole week without traffic.                                                                                                                                                                                            |
| LD-14 | The standing recorded by `ah accounts disable` (`MAS-AREQ8`) is a standing source of the detector ([LOSS-INV5](#loss-invs)).                                                                                                                                                                                                                                                                                                                                  | Manager, 2026-12-24: a window of an account disabled with a recorded reason was counted as a loss of 0.75.                                                                                                                                                                                               |
| LD-15 | One window of an account stands at a time and is counted once, with one outcome ([LOSS-AREQ1](#loss-areq1), [LOSS-AREQ7](#loss-areq7)).                                                                                                                                                                                                                                                                                                                       | Milestone LSM9, 2026-12-24, on agent-harbor issue 728: one refresh counted 26 weekly window ends for one account whose reset had not moved.                                                                                                                                                              |
| LD-16 | A window that another reset ended more than five minutes before its own, or that cut another one short and either lasted at most six hours or saw an ended window's reset read again, is never a `loss` ([LOSS-AREQ1](#loss-outcome-rules)). The cost: quota lost to a real early reset is not counted. A window ended by a banked-reset claim keeps its own rule and cause.                                                                                  | Manager, 2026-12-25: [LOSS-INV1](#loss-invs) decides it; one stray reading of another account's reset had been enough to count a loss. Confirmed the same day: the five-minute margin (without it an ordinary rollover would become `unknown`) and the rule on a reset read again; both only undercount. |

Open, for the operator: where the per-model split of the cold-cache loss would come from (LD-8): a recording rule fed by the proxy's own per-model token counters and joined at the proxy, not a label on the loss series, which LOSS-INV3 forbids. Not decided here.

Open, for the operator (LSM8): which earlier turn a turn continues. [LOSS-AREQ3](#loss-areq3) pairs a turn with the
previous served turn of its AH session. An agent interleaves side requests (a sub-agent, a title or summary
call) between the turns of its main conversation, so the predecessor of a main turn is often another
conversation and the turn is classified `new_prefix`. Proposed: the predecessor is the most recent of the
session's last 8 served turns whose full-prefix fingerprint is in this turn's chain, else the previous served
turn as today. Not adopted until the offline report of [LOSS-AREQ4](#loss-areq4) over the production ledger
shows how many `new_prefix` turns it would change.

Open: the cold-turn rule and the cache-lifetime table ([LOSS-AREQ3](#loss-areq3)) await the operator's
confirmation; `unknown` stays `unknown` until they do.

<a id="loss-areqs"></a>

## Requirements

<a id="loss-areq1"></a>

### LOSS-AREQ1: Unspent limits are counted `[status:proposed]`

- _Outcome_: For every account and limit window kind the product measures (weekly, rolling 5-hour, other), the
  quota left at the reset is counted once per window, per account. For one window, at the moment it resets,
  `unspent = 1 - u_end`, where `u_end` is the last utilization reading before the reset (a percent-only
  reading, no units). A window is a **loss window** when `unspent > 0.05` and no limit was recorded in it. ULL
  is the sum of `unspent` over loss windows, in account-weeks for weekly windows. How a window's
  outcome follows from its readings is the table [Outcome of a window](#loss-outcome-rules); in short, a last
  reading with at most 5% unspent and a recorded limit hold to the window's end whatever their age, and a last
  reading with more than 5% unspent that is older than six hours at the end makes the window `unknown`, never
  a loss. A weekly window nobody read is `unknown` too, and is counted. Each window is counted once. A window ended early by a banked-reset claim
  is reported with `cause="claimed"` and is not a loss. A window of an account whose standing is not good at
  the rollover (suspended, disabled, payment-expired, credential revoked, or unusable for an unknown reason, for example `account-A` after its payment method
  expired, and `account-B` while it is suspended) is **not** a loss: its unspent quota
  was unreachable, not wasted. It is reported with `outcome="unreachable"`; `ah credentials status`
  names the standing (`suspended`, `payment_expired`, `disabled`, `credential_revoked`, `unknown`). The standing is the
  account's standing record in force at the window's end (`MAS-AREQ8`, written by `ah accounts disable`; Design,
  "Standing"), when its state is not `active`. Otherwise a window is unreachable when an observed account fault held
  the account back at the rollover: a 403 account-suspended or organization-refused episode that the second
  channel confirmed.
- _Measure_: on the recorded fleet series (EWS2 fixture and a fresh Prometheus export) the detector reports 47
  completed weekly windows and 4 loss windows at the 5% threshold (0.76 account-weeks; shares 0.31, 0.22, 0.15 and
  0.08, each within 0.005), and 7 windows that ended below 100% and were never limited at any unspent share
  ([LD-7](#loss-decisions), [LOSS-T-13](#loss-tests)). After a proxy or hub restart the detector's totals over
  the hub's history are unchanged ([LOSS-INV2](#loss-invs)); the exported counters count from 0 in each process
  ([LOSS-AREQ7](#loss-areq7)). A running `serve-remote` whose service token may read the hub's history exports
  both families from it ([LOSS-T-19](#loss-tests)). The rules of
  the outcome table hold one by one ([LOSS-T-26 to LOSS-T-31, LOSS-T-33 to LOSS-T-36, LOSS-T-39](#loss-tests)).
- _Rationale_: quota unspent at the boundary is lost, and the loss concentrates in the last day or two of a
  window; without a count the expiry preference of MAS-AREQ7 cannot be shown to work.
- _Observation_: `ah_llm_proxy_account_unspent_limit_loss_ratio_total{agent,account,window,cause}` (counter, in
  fractions of one window) and `ah_llm_proxy_account_windows_ended_total{agent,account,window,outcome}` with
  `outcome` in `loss`, `spent`, `limited`, `unknown`, `unreachable`; `ah credentials status` shows the last window's unspent
  share.

<a id="loss-outcome-rules"></a>

**Outcome of a window.** The first row that applies decides. The end is the reset, or earlier when a claim or
the provider ended the window.

| #   | At the window's end                                                                                                           | Outcome                                                                 |
| --- | ----------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------- |
| 1   | The account's standing was not good                                                                                           | `unreachable`                                                           |
| 2   | A limit was recorded in the window, however long ago                                                                          | `limited`                                                               |
| 3   | The last reading leaves at most 5% unspent, however old it is                                                                 | `spent`                                                                 |
| 4   | The last reading leaves more than 5% unspent and is at most six hours old, and no other reset cut the window short (below)    | `loss`, or `spent` with `cause="claimed"` when a claim ended the window |
| 5   | Anything else: an older reading with more than 5% unspent, no reading of the window, or a window that another reset cut short | `unknown`                                                               |

- _The last reading, not the highest._ Rows 3 and 4 read the last utilization before the end. A provider that
  gives quota back without moving the reset shows as a lower later reading, and that reading decides.
- _An early provider reset._ A window whose account reads a different reset while it still stands ended at the
  first such reading, and rows 1 to 5 apply at that moment, so a window used up before the early reset is
  `spent` or `limited` there and the new window is judged by its own readings. What it left unspent is not
  called lost (next point). An early reset that no reading shows cannot be seen: the old window keeps its last
  reading to its announced reset.
- _Another reset is no proof of a loss_ ([LD-16](#loss-decisions)). One stray reading of another account's
  reset, followed by six hours without a reading, looks the same as an early provider reset. So a window that
  another reset ended more than five minutes (the tolerance within which two resets are the same) before its own
  is never a `loss`: it is `unknown`, with no share, unless rows 1 to 3 apply. The same holds for a window that
  cut another one short in this way, even when it reached its own reset, if it lasted at most six hours or the
  reset of a window that had ended was read again before it ended. Quota lost to a real early reset is not
  counted. A claim is an event of its own and proves the end: a claimed window keeps row 4 and its cause, and
  the window after it is judged as any other.
- _Known limits._ A stray reading taken while no window stands (or in the last five minutes of one), at most six
  hours before the reset it announces, cannot be told from a window's last reading, and can still count as a
  `loss`. So can stray readings of one reset that go on into its last six hours, when the real window is not read between
  the first of them and that reset.
- _One window stands at a time._ A reading that returns to the first reset proves that the window never ended:
  the readings of other resets in between are not windows and count nothing. That holds for each reading, so a
  reset whose every reading lies between two readings of some other reset is no window. (A real window can be
  missed this way when stale readings surround two early resets in a row: this rule may undercount.) An early
  end is therefore counted only once the new reset has stood for six hours, or the old reset has passed, without
  such a return. Without a return either, a reset that displaced a standing window and was itself displaced
  within six hours of its first reading, before it passed, never stood: it is not a window and counts nothing,
  unless a claim ended it. The window it displaced ends at the first reading of the next reset that did stand.
- _A reported window is final._ Only what was read before a window's end became certain decides that end and
  the outcome: a displacement shows that a reset never stood only when it comes before the reset of the window
  that was displaced, and a return counts only when it is read before the window it returns to was certain to
  have ended. The end is certain at the reset, at a claim, or six hours into an early provider reset, if that is
  before the old reset. Later readings may add later windows; they never change, move or remove a reported one,
  so a restart judges every window as before ([LOSS-INV2](#loss-invs)). Of several readings taken at one moment,
  that of the standing window counts last.
- _The limit of that rule._ A reset first read in the last six hours of a window, and displaced only after that
  window's reset, is reported as one short extra window (under six hours) although it may never have stood. It
  is never a `loss`, since another reset cut it short. So the rule may undercount and may add one ended window.
  After a late return the account's readings of the old reset belong to no window, and the window that displaced
  it is judged without them, as a rule `unknown`.
- _A weekly window nobody read._ After a weekly window has ended, each further seven days without a reading of
  a weekly window, up to the first reading of the next one, is one ended window, with its outcome by the same
  table: `unreachable` by row 1, `limited` by row 2 when the account's own record holds a limit in that week,
  else `unknown`. A week once counted stays counted, also when the next window turns out to have begun before
  the week was over. At most 52 such weeks in a row are counted: an account nobody has read for longer adds no
  more windows until it is read again. A
  5-hour window starts only with a request, so none is assumed. An account never read has no window to count
  from; its gauges are NaN ([LOSS-AREQ2](#loss-areq2)).

<a id="loss-areq2"></a>

### LOSS-AREQ2: The unspent quota at risk is visible before the reset `[status:proposed]`

- _Outcome_: While a window runs, the share still unspent and the hours to its reset are visible per account,
  so the share at risk (unspent in accounts within N hours of the reset) is a PromQL expression and a
  recording rule, not an exporter parameter.
  A reading is shown only for the window it was taken in: once its reset has passed, or, for a reading that
  names no reset, once a whole window length has passed since it was taken, the unspent share is NaN until a
  reading of the next window arrives.
- _Measure_: the gauge equals one minus the reading, is NaN while the account has no reading of the current
  window ([LOSS-T-32](#loss-tests)), and counts
  the hours down on a fake clock; a window past its reset reports zero hours and the loss counter, once
  ([LOSS-T-7, LOSS-T-8](#loss-tests)).
- _Rationale_: the loss counter is a rear-view number; the operator acts on the gauge.
- _Observation_: `ah_llm_proxy_account_unspent_ratio{agent,account,window}` and
  `ah_llm_proxy_account_hours_to_reset{agent,account,window}`.

<a id="loss-areq3"></a>

### LOSS-AREQ3: Cold cache turns are counted by cause `[status:proposed]`

- _Outcome_: For a completed turn, the loss is the prefix cost paid minus the prefix cost of a cache read of the
  same prefix, counted only when the turn is **cold**: this turn **continues** the previous turn of the same
  session, and this turn read no cached tokens and wrote the cache again. A turn continues its predecessor when
  the cache entry the predecessor wrote could be read by this request: either the predecessor's whole request
  is the start of this one (its full-prefix fingerprint is found in the fingerprint chain of this request), or
  the two share the cacheable prefix before their last block (equal `prefix_fingerprint`, a resend). A
  follow-up turn that appends the assistant's answer and a new user message therefore continues its
  predecessor; a turn whose earlier content was edited, or that inserts a block where the predecessor's last
  block was, does not, because its chain diverges there. The cause is `gap` (the gap since the previous request exceeded the cache lifetime of the provider and
  tier), `account_switch` (the account changed, `cross_account_cache_cold_reset` in the account cache ledger)
  or `unknown`. The first turn of a session, a turn with a new prefix (one that does not continue its predecessor) and a turn
  whose predecessor left nothing cached are not losses. Under a subscription
  the loss is spent quota and is counted in input-token equivalents; money is never applied in the proxy, and
  the dashboard shows it only where the model's price is known (LD-8).
- _Measure_: over the recorded account cache ledger fixtures every cause and every non-loss class is
  classified as stated, a follow-up turn is recognised as a continuation, and the loss in input-token
  equivalents matches a hand-computed value ([LOSS-T-9..LOSS-T-12, LOSS-T-15](#loss-tests)); a running
  `serve-remote` exports the three series after a turn ([LOSS-T-16](#loss-tests)).
- _Rationale_: cache cost is the largest loss of an account switch; without a count the cost of switching
  accounts is a guess.
- _Observation_: `ah_llm_proxy_cold_cache_turns_total{agent,account,cause}`,
  `ah_llm_proxy_cold_cache_write_tokens_total{agent,account,cause}` and
  `ah_llm_proxy_cold_cache_loss_input_token_equivalents_total{agent,account,cause}`, using the price ratios
  (read 0.1, 5-minute write 1.25, 1-hour write 2.0) from a table in the library, not a label. Every
  account the proxy serves has its series in the three families at 0, for each of the three causes, from the
  first scrape ([LOSS-AREQ7](#loss-areq7)): Prometheus' `increase()` ignores a series' first value, so a series
  born at its first cold turn would lose that turn. Only served accounts are declared and only the fixed cause
  set, so no label comes from user input. The three families together carry at most 600 series
  ([LOSS-INV3](#loss-invs)): 9 per served account for the first 64, and 9 for the `other` pair once more are
  served, 585 at most.

<a id="loss-areq4"></a>

### LOSS-AREQ4: The cold-cache count can be diagnosed and its ledger stays bounded `[status:proposed]`

- _Outcome_: Why a turn is or is not counted cold is visible in production, and the account cache ledger the
  counters derive from stays within a fixed size while the counters keep surviving a restart
  ([LOSS-INV2](#loss-invs)). Every completed turn the proxy classifies is counted under its class: `cold`,
  `not_served`, `first_turn`, `new_prefix`, `nothing_was_warm`, `cache_read`, `no_cache_write` (the classes of
  [LOSS-AREQ3](#loss-areq3)). The proxy keeps the ledger as a checkpoint of the classifier's state plus the
  entries recorded since it; when the entries pass a size bound it writes a new checkpoint and starts a new
  segment, and it keeps at most one older segment. A restart loads the checkpoint and replays only the newer
  entries, reading them line by line. A session whose latest turn (served or refused) is older than a retention period
  (proposed: 7 days) leaves the checkpoint; its next turn is then a `first_turn`, never a loss
  ([LOSS-INV1](#loss-invs)). An offline report over a ledger and its checkpoint prints the same classes, the
  cold turns by cause, and how many `new_prefix` turns would continue an earlier served turn of the same
  session other than the immediately preceding one.
- _Measure_: on a ledger with interleaved conversations the class counts and the report agree with a
  hand-count; a ledger driven past the size bound keeps at most two segments and one checkpoint, and a restart
  after the rotation restores the same lifetime counters ([LOSS-T-17, LOSS-T-18](#loss-tests)), which it
  exports per process ([LOSS-AREQ7](#loss-areq7)).
- _Rationale_: on macbook-2012 (2026-11-25) the proxy had written a 756 MB ledger in 25 days and exported no
  cold-cache series after 65,724 successful requests: nothing shows whether no turn was cold or every turn was
  excluded by one rule, and the file grows without bound and is read whole at every start.
- _Observation_: `ah_llm_proxy_cold_cache_classified_turns_total{class}` (counter; the seven classes exist
  from the first scrape at 0; no agent, account or session label) and the report
  `llm-api-proxy cold-cache-ledger report --state-dir <dir>`.

<a id="loss-areq5"></a>

### LOSS-AREQ5: The limit history can come from a time-series database `[status:proposed]`

- _Outcome_: The unspent-limits-loss detector reads its windows through one contract, `LimitHistorySource`:
  for an account and a window kind, the readings (observed-at time, reset time, used share, limited flag),
  the banked-reset claims and the account's faults. The hub's history route is one implementation. A second
  reads a time-series database through the PromQL HTTP API (`GET /api/v1/query_range`), which Prometheus,
  VictoriaMetrics, Thanos and Mimir all serve, so the proxy's own exported series can feed the detector
  where the hub's history is not reachable or not kept long enough. Another database is supported by an
  adapter written when it is needed. The operator, 2026-11-25: "We can consider supporting other
  time-series databases as well, especially if they support our use cases better than Prometheus."
- _Measure_: one test suite of the source contract (the same readings in, the same windows out, including a
  window with no reading in its last six hours, a limited window, a claim and a fault) runs against the hub
  source and against the PromQL source over Prometheus and over VictoriaMetrics, both started as single
  binaries in CI; the detector's totals agree across the three.
- _Rationale_: the hub keeps full readings for 48 hours, hourly ones to 30 days and daily ones to 180 days;
  a time-series database scraped every minute may keep more detail for longer, and a fleet that already runs
  one should not need the hub's history to see its losses.
- _Observation_: none new beyond the inputs below; the detector's outputs are the series of
  [LOSS-AREQ1](#loss-areq1).
- _Inputs the PromQL source needs, which do not exist today:_
  - the observed-at time of each reading. The window gauges carry the used share and the reset time, not when
    the reading was made, so the six-hour freshness rule of LOSS-AREQ1 cannot be applied to them; a gauge
    `ah_llm_proxy_account_window_observed_timestamp_seconds{agent,account,window,scope}` is needed;
  - the banked-reset claims, which no series exports; a counter of claims per account and window is needed;
  - readings the remote proxy did not see: a TSDB holds only what its scrape targets export, so accounts used
    only through other devices or collectors are missing, where the hub merges every device's readings.
- _Retention against the hub's tiers_ (full 48 h, hourly to 30 d, daily to 180 d):

  | Backend              | API         | Retention and downsampling                                                                                 |
  | -------------------- | ----------- | ---------------------------------------------------------------------------------------------------------- |
  | Prometheus           | PromQL HTTP | One retention for every series (the fleet plans 180 d); no downsampling, so 180 d at the 1-minute scrape.  |
  | VictoriaMetrics      | PromQL HTTP | Same API, better compression; retention and downsampling per series filter only in the enterprise edition. |
  | Thanos, Mimir        | PromQL HTTP | Raw, 5-minute and 1-hour tiers, each with its own retention (compactor).                                   |
  | TimescaleDB          | SQL         | Continuous aggregates and retention policies, in the hub's own Postgres; an adapter of its own.            |
  | InfluxDB, ClickHouse | their own   | An adapter per backend, written on demand.                                                                 |

<a id="loss-areq6"></a>

### LOSS-AREQ6: The exporter never waits on the hub `[status:proposed]`

- _Outcome_: A scrape of the proxy's `/metrics` (and its status document) never waits on a read of the hub's
  limit history. The exporter serves the loss counters it computed last and, when they are older than the
  refresh interval (5 minutes), starts one refresh in the background; a second scrape during that refresh
  starts no other. Before the first refresh has finished the two ULL families carry only the series
  [LOSS-AREQ7](#loss-areq7) declares at 0. Each history read has its own timeout (5 s) and at most 8 run at once, so a
  refresh over `n` account-windows ends within `ceil(n / 8) x 5` seconds however slow the hub is; a read that
  times out is skipped like any failed read. Serving the last values never lowers a counter, because the
  exporter keeps the windows it counted ([LOSS-AREQ7](#loss-areq7)). A hub outage stays visible: the exporter carries the time of
  the last refresh in which a history was read, and counts every read by its result.
- _Measure_: with a history source that never answers, a scrape after the cache has expired returns within
  200 ms with the values of the last refresh, and no second refresh starts while the first runs; a read that
  stalls is cut at its timeout while the other accounts are counted, and the read counter and the refresh
  timestamp show it ([LOSS-T-21, LOSS-T-22](#loss-tests)).
- _Rationale_: on 2026-12-01 the hub answered slowly from 01:47:58, the proxy logged `failed=48` timeouts at
  each refresh, and every `ah_llm_proxy_*` series dropped out of Prometheus for 2 to 3 minutes about every 6
  minutes: the render awaited the refresh while holding the cache lock, so each scrape after the cache
  expired waited for 48 reads of up to 10 s each, eight at a time, and the probe's 3-second scrape gave up.
  A slow or dead hub hid the proxy's own health.
- _Observation_: `ah_llm_proxy_loss_last_refresh_timestamp_seconds` (gauge, the Unix time, in seconds, at
  which the last refresh that read at least one history began; absent until then) and
  `ah_llm_proxy_loss_history_reads_total{result}` (counter; `result` is `ok`, `timeout` or `failed`; the three
  series exist at 0 once a history source is set).

<a id="loss-areq7"></a>

### LOSS-AREQ7: The loss counters start at 0 in every process `[status:proposed]`

- _Outcome_: The two ULL counter families count the windows whose end becomes certain while the proxy process runs. From the
  first scrape after the proxy starts, before any history has been read, every account-wide window of every
  account the proxy knows has its series at 0: `cause="expired"` and every `outcome` (`loss`, `spent`,
  `limited`, `unknown`, `unreachable`), then `cause="claimed"`, as far as the series bound allows
  ([LOSS-INV3](#loss-invs)). A window counts when its end became certain at or after the start of the process
  (the time `serve-remote` started its exporter). The end is certain when it happens, except for an early
  provider reset: that is certain once the new reset has stood for six hours or the old one has passed
  ([LOSS-AREQ1](#loss-areq1)), so a proxy restarted in between counts it, and the one before it did not. A return to the
  old reset after that moment changes nothing, in this process or the next. A window
  whose end was certain before the start is not exported, however much of the account's history the hub still
  holds, and also when the hub later thins the history that dated its end: a process remembers the windows it
  has seen and did not count. (One that could not read the history before the hub thinned it, 48 hours later,
  can count such a window.) Each window is counted once in a process, with the outcome it had when it was first counted: a later
  refresh that judges it otherwise (a late reading, an account enabled again) moves no counter. The one
  exception is a week counted `unknown` whose readings reach the hub later with another reset: windows are told
  apart by their reset, so that window counts too. The histories
  of the weekly and 5-hour windows of every account the proxy serves are read, also of an account the process
  has seen no traffic of. A restart therefore starts every series at 0 again, which Prometheus reads as a counter reset, and
  no series is born at a value. The lifetime totals are the hub's: today the detector over its limit history, as
  `ah credentials status` runs it (history retention prunes it); the window-outcome rows of the Design
  ("Window outcomes are kept", not built yet) once they exist. The exported counters are per process. They are a stated lower bound: a window that ends while no proxy runs, or after a process's
  last refresh before it stops, is never in them, so
  `increase()` over 7 or 14 days under-counts across restarts and outages. The recording rules' comment and
  the dashboard note say so, and `loss_last_refresh_timestamp_seconds` and `loss_history_reads_total`
  ([LOSS-AREQ6](#loss-areq6)) together with the process start time show a reader whether such a gap
  happened.
- The cold-cache families and the class counter ([LOSS-AREQ3](#loss-areq3), [LOSS-AREQ4](#loss-areq4)) are
  exported the same way: at start the proxy restores its classifier and the lifetime counters from the
  checkpoint and the ledger, and exports each counter minus the value it restored, so every restored series
  is 0 at the first scrape and only rises. The accounts the proxy serves are declared at 0 for every cause from
  the first scrape ([LOSS-AREQ3](#loss-areq3)), so on a fresh state directory too the first cold turn is a rise
  from 0. A cold turn of an account the proxy does not serve (one only the ledger names) is still born at its
  first value.
- _Measure_: with a hub that holds an account's past loss of 0.38, a new feed exports 0 for every series of
  the account at its first scrape and after its first refresh; a window that ends after the start adds 1 to
  `outcome="loss"` and 0.38 to `cause="expired"`, which `increase()` sees whole; a second feed (a restart)
  exports 0 again ([LOSS-T-23](#loss-tests)); a cold-cache feed reopened over a ledger with one cold turn
  exports that series and every class at 0, then 1 after one more cold turn ([LOSS-T-24](#loss-tests)).
- _Rationale_: OBS-M13 found on 2026-12-01, with the families live since 08:49Z on the 25.3 proxy, that each
  series' first sample was its lifetime count (a weekly loss sum of 7 to 9, `limited` 19 to 21). Prometheus'
  `increase()` ignores a series' first sample, so the 7-day and 14-day loss rules read 0 while losses existed,
  and a series that reappeared after a restart or a missed scrape was counted again.
- _Observation_: the two ULL families of [LOSS-AREQ1](#loss-areq1); their `increase()` over a range that
  contains a restart is the sum of each process' counts.

<a id="loss-invs"></a>

## Invariants

| ID          | Invariant                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | Test                                      |
| ----------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------- |
| `LOSS-INV1` | No loss figure is invented: a window whose last reading leaves more than 5% unspent and is over six hours old at the end, that has no reading, or that another reset cut short, is `unknown` (the known limits are in [LOSS-AREQ1](#loss-outcome-rules)); a gauge without a reading of the current window is NaN; and a cache lifetime that is not configured gives `cause="unknown"`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | LOSS-T-3, LOSS-T-12, LOSS-T-27, LOSS-T-32 |
| `LOSS-INV2` | The loss record survives a proxy or hub restart: the ULL verdicts derive from the hub database ([MAS-INV29](Credentials-Management.md)), from window-outcome rows that history retention does not prune, so a restart loses no window's verdict. The exported ULL counters count from 0 in each process ([LOSS-AREQ7](#loss-areq7)), so a restart is a counter reset, never a series born at its lifetime value. The CCL series derive from the proxy's persisted account cache ledger, which a restart replays; they too are exported per process, minus what the restart restored.                                                                                                                                                                                                                                                                                                                                                          | LOSS-T-4, LOSS-T-12, LOSS-T-16            |
| `LOSS-INV3` | No label carries a session id, a prompt, a model or a repository path. The label sets are `agent`, `account`, `window`, `outcome` or `cause`. ULL has at most 1000 series, so every account served has its weekly and 5-hour account-windows on both families from the first scrape. CCL has at most 600 series **as a whole**: the three families together, not each. The proxy names at most 64 `(agent, account)` pairs in the CCL series, in the order each was first declared (the accounts it serves, at 0) or first paid a cold-turn loss, and folds every later pair into `agent="other", account="other"`; the fold adds to the same counters, so no loss leaves the totals and no named series disappears (64 x 3 causes + 3 = 195 label sets, 585 series). With the class counter (7 series) and the refresh families of LOSS-AREQ6 (4), the loss and cold-cache families together carry at most 1000 + 585 + 7 + 4 = 1596 series. | LOSS-T-6                                  |
| `LOSS-INV5` | Unreachable is not wasted: a window of an account whose standing was not good at the rollover, as LOSS-AREQ1 determines standing, adds nothing to the loss counter, and is counted under `outcome="unreachable"` so it stays visible.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | LOSS-T-14, LOSS-T-31, LOSS-T-37           |
| `LOSS-INV4` | ULL is a share of a window, never converted to tokens or money in the product; CCL is counted in input-token equivalents, never in money in the product, and the dashboard shows money only where the model's price is known (LD-8).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | LOSS-T-5, LOSS-T-11                       |

Every counter never decreases.

<a id="loss-design"></a>

## Design

- **ULL** is computed by a rollover detector in `ah-credentials` (next to `replay.rs`, which the EWS2 backtest
  uses), over the hub's limit history. A window has ended when its reset time
  passes, a claim ends it, or its account reads a different reset and does not return
  ([Outcome of a window](#loss-outcome-rules)). The proxy's exporter calls the detector.
- **Window outcomes are kept.** Each ended window's verdict (account, window kind, reset time, `outcome`,
  `cause`, `unspent`) is a row of the hub database, keyed by the account, the window kind and the reset time,
  so a detector that sees the same rollover again writes nothing new. History retention prunes readings, never
  these rows. The lifetime ULL totals are sums over the rows, so a restart after the readings of a window have
  aged out keeps the same totals in the hub ([LOSS-INV2](#loss-invs)). The exporter counts only the windows
  whose end becomes certain while its process runs ([LOSS-AREQ7](#loss-areq7)).
- **CCL** is classified by the proxy from the account cache ledger (`account_cache.rs`): the previous turn of
  the session, the gap since it, whether the account changed, and the cache tokens read and written. The cache
  lifetime per provider and tier is a configured table with `unknown` as the fallback, never a guess. A turn
  that both changed account and followed a gap longer than the lifetime has the cause `account_switch`:
  providers partition caches by account, so the switch explains the miss whatever the gap was. Each cold turn
  has one cause and its loss is counted once.
- **Continuation.** The ledger records, per turn, `prefix_fingerprint` (the chain entry through the
  second-to-last block, what a follow-up can reuse) and the tail of the request's fingerprint chain
  (`prefix_chain_tail`: the last 32 entries, whose last entry is the fingerprint of the request's own full
  prefix, its tip). The chain is a hash chain, so entry `i` depends only on blocks `0..=i`: a request that
  extends the previous one contains the previous turn's tip, and a request whose earlier content was edited
  does not. A turn continues its predecessor when the predecessor's tip is in its chain tail, or when the two
  have equal `prefix_fingerprint`. A turn that appended more than 31 blocks since its predecessor, or a ledger
  written before the tail existed, is classified by equal fingerprints only: it can miss a continuation, never
  invent one ([LOSS-INV1](#loss-invs)). The loss is never counted for a turn whose predecessor left nothing
  cached.
- **Production wiring.** `serve-remote` records every inference exchange of every capture session in an
  account cache ledger on a file in its state directory (`cold-cache-ledger.jsonl`, owner-only), keyed by the
  AH session and the account the last attempt was presented as, and classifies the entry at once. At start it
  replays the file, so the classifier's state and the lifetime counters survive a restart
  ([LOSS-INV2](#loss-invs)); it exports the counters minus what it restored ([LOSS-AREQ7](#loss-areq7)). The served accounts' series exist at 0 from the
  first scrape. A ledger file that cannot be read leaves the file untouched and
  the counters in memory only, with an error in the log.
- **Hub history read.** The exporter reads each window's history with `GET
/api/v1/account-limits/{account_id}/history`, authenticated with the proxy's service token. The token
  needs the `account-limits:read` scope (`ah servers proxy service-token mint --scope account-limits:read`).
  The hub admits a service token on that route only (`GET` and `HEAD`), checks the token is active (`401`
  otherwise) and carries the scope (`403` otherwise), and reads under the token's organization. An
  `account-limits:write` token does not read, and the scope opens no other route of the
  [`account-limits` source](Account-Limits-Dashboard.md#rest-api). Without the scope the reads fail, the
  windows are skipped and logged, and their series stay at 0 (milestone LSM2b). A `404` that says the
  hub knows no such account is an answer, an empty history (`ok`); any other `404` is a failed read.
- **Background refresh** ([LOSS-AREQ6](#loss-areq6)). `LossFeed::collect`, which the status document and
  `/metrics` call, returns the last computed status without waiting and, when it is stale and no refresh is
  running, spawns one; the running refresh is marked by a flag that a drop guard clears, so a refresh that
  fails or panics never blocks the next one. `LossFeed::refresh_now` waits for the refresh and is for tests
  and offline use. The per-read timeout is the exporter's, independent of the HTTP client's.
- **Standing.** The detector reads each account's standing record (`MAS-AREQ8`) from the registry of the host it
  runs on: the proxy's for the exporter, read at each scrape as the served accounts are, and the device's for
  `ah credentials status`. The registry receives the record from the vault
  ([Account-Onboarding.md](Account-Onboarding.md)), so a record that has not reached the proxy's host is not
  seen there. The record holds the present state and since when, not earlier ones, and each change of it, of its
  detail alone too, begins it anew. The exporter therefore keeps the records every scrape has read while it runs; scrapes read the registry one
  at a time, so the records are kept in order, and those of an account no longer in the registry stay, until it
  is added again. The one
  in force at the window's end is the last that had begun by then: a non-active one makes the window
  unreachable, and any other, or none, says nothing about that moment, which leaves the observed account faults
  to decide. A record changed after the window's end that nobody had read before hides the earlier one, so the
  window can be counted as a `loss`: in the exporter when no scrape read the registry between the two records, and in
  `ah credentials status`, which reads the registry once, after every such change. An account whose fault the proxy did not
  observe and that nobody disabled is counted as a `loss`, so the loss counter is an upper bound on wasted
  quota and the `unreachable` count a lower bound on unreachable quota. A registry that cannot be read never
  reads as "every account is active": the exporter logs it and judges no window until it can read it again, since an account may have been disabled
  meanwhile. A scrape that has waited a second for another one's read, or whose own read takes longer than that, counts
  the registry as unread; `ah credentials status` says that the registry cannot be read and shows
  `standing unknown` where it would show `lost`.
- **Classifier counters and ledger retention** ([LOSS-AREQ4](#loss-areq4)). The classifier counts every turn
  under its class. The ledger lives in the state directory as `cold-cache-checkpoint.json` (the classifier's
  state: totals, named pairs, class counts, last sequence number, each live session's last served turn and
  last activity, and the account cache tracker's state), the segment being written,
  `cold-cache-ledger.jsonl`, and one older segment, `cold-cache-ledger.1.jsonl`. When the segment being
  written reaches 64 MiB, the proxy writes a checkpoint without the sessions idle for 7 days, atomically (a
  temporary file renamed over the old one, then the directory synced), then forgets those sessions in
  memory, moves the segment over the older one (deleting it) and starts a new one; nothing in memory changes
  unless the checkpoint is on disk. A rotation that fails is logged and tried again once the segment has grown
  another eighth of the bound (at least 1 MiB), not on every request. A start loads the checkpoint and replays the entries after it, line by line; an entry the
  checkpoint already covers (a rotation cut between its two steps) is skipped. A ledger written before the
  checkpoint existed is the first segment as it is: read once in full, then rotated at once when it is past
  the bound. An older segment without a checkpoint means the checkpoint was lost: the proxy refuses it (its
  counters would start low without a word) and keeps counting in memory, with an error in the log, and the
  report refuses it too. The offline
  report reads the same files: its class counts and cold turns are the checkpoint's plus the newer entries,
  as the exporter counts them, and its `new_prefix` diagnosis covers the entries still on disk.
- **Series bound.** The proxy names at most 64 `(agent, account)` pairs, in the order each was first declared (the
  served accounts, at every scrape) or first paid a loss,
  and folds every later pair into `agent="other", account="other"` ([LOSS-INV3](#loss-invs)). Admission
  follows ledger order, so a rebuild reproduces the names; a named pair keeps its series, so no counter
  disappears or decreases.
- **Backtest (LOSS-X1).** ULL is replayed over the EWS2 recorded fixture and a fresh Prometheus export; CCL is
  backtested on the account cache ledger fixtures only, because the proxy has no history of it before the
  campaign.
- **Rules.** Recording rules and a dashboard in the infra repository (`ah:unspent_at_risk_ratio:24h`,
  `ah:unspent_limit_loss:7d`, `ah:cold_cache_loss:1d`). They record; they do not alert (LD-2).

**Honest limits.** Limits are percent-only readings with no units. Whether a provider's cache-write count tells
a cold resume from a legitimately new prefix is an open point of `losses.md`; the prefix fingerprint chain makes the
common case decidable and anything else is `cause="unknown"`. Sessions that interleave several conversations
(sub-agents) are tracked as one session: a turn's predecessor is the previous turn of the AH session, so an
interleaved conversation is a new prefix and not a loss.

<a id="loss-tests"></a>

## Tests

| ID        | Verifies                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | Fixture                                                                                                       |
| --------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------- |
| LOSS-T-1  | A window that resets at 14:00 with `u_end` 0.62 and no limit reports one loss of 0.38.                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | recorded limit history, fake clock                                                                            |
| LOSS-T-2  | A limited window and a window with `u_end` 0.97 each report their own outcome and no loss.                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | same                                                                                                          |
| LOSS-T-3  | A window with no reading in its last six hours whose last reading leaves more than 5% unspent is `unknown`, not a loss.                                                                                                                                                                                                                                                                                                                                                                                                                                          | same                                                                                                          |
| LOSS-T-4  | A restart between the last reading and the reset gives the same totals.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | same, rebuilt from the hub database                                                                           |
| LOSS-T-5  | A window ended by a claim reports `cause="claimed"` with its share and no loss, where the same window without the claim is `unknown`; the counter never decreases.                                                                                                                                                                                                                                                                                                                                                                                               | same                                                                                                          |
| LOSS-T-6  | The exporter text carries the series with TYPE lines, no session id, prompt or path in a label, at most 1000 series for ULL, and at most 600 series for CCL across its three families at the worst case (67 accounts x 3 causes), with the totals across series equal to the unbounded totals.                                                                                                                                                                                                                                                                   | the real exporter over the recorded fixture                                                                   |
| LOSS-T-7  | The unspent gauge equals one minus the reading and is NaN with no reading of the current window.                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | fake clock                                                                                                    |
| LOSS-T-8  | The hours-to-reset gauge counts down; a window past its reset reports zero hours and the loss once.                                                                                                                                                                                                                                                                                                                                                                                                                                                              | fake clock                                                                                                    |
| LOSS-T-9  | A turn after an expired gap that rewrites the same prefix is a `gap` loss.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | recorded ledger exchanges                                                                                     |
| LOSS-T-10 | The first turn on a new account after a switch is an `account_switch` loss.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | same                                                                                                          |
| LOSS-T-11 | A turn that appends a new file (new prefix) and a turn inside the lifetime that reads its cache are no loss; the loss in token equivalents matches a hand-computed value.                                                                                                                                                                                                                                                                                                                                                                                        | same                                                                                                          |
| LOSS-T-12 | An unconfigured cache lifetime gives `cause="unknown"`; the counters survive the ledger being rebuilt.                                                                                                                                                                                                                                                                                                                                                                                                                                                           | same                                                                                                          |
| LOSS-T-13 | Over the EWS2 fixture the detector reports 47 completed weekly windows and 4 loss windows at the 5% threshold (0.76 account-weeks; 7 at any unspent share), and reports the 4-of-47 baseline both with and without the windows of accounts that were unreachable at the rollover; all 47 windows are visited.                                                                                                                                                                                                                                                    | EWS2 recorded fixture                                                                                         |
| LOSS-T-14 | A window of a suspended, payment-expired or disabled account ends with 0.60 unspent and no limit: it reports `outcome="unreachable"` with the standing as cause and adds nothing to the loss counter; the same window of an active account is a loss; with no standing source, an observed 403 account-suspended fault at the rollover gives the same result.                                                                                                                                                                                                    | recorded limit history plus a standing fixture                                                                |
| LOSS-T-15 | A real follow-up turn (the previous request plus the assistant's answer and a new user message) after an expired gap that rewrites the cache is a `gap` loss; one that rewrites it on another account is an `account_switch` loss; a turn whose earlier content was edited is a new prefix and no loss; a follow-up inside the lifetime that reads its cache is no loss; a ledger written without the fingerprint chain still classifies by equal fingerprints.                                                                                                  | recorded ledger exchanges, real appended conversation                                                         |
| LOSS-T-16 | A running `serve-remote` that completes turns exports all three CCL series with TYPE lines on its `/metrics`, exports the served account's series at 0 before any turn, and after a restart on the same state directory exports every restored series at 0 before any new turn.                                                                                                                                                                                                                                                                                  | the real `serve-remote` binary, a simulated provider answering with cache usage                               |
| LOSS-T-17 | Over a ledger with two interleaved conversations in one session, every class is counted as a hand-count says, the seven class series exist at 0 before any turn, and the offline report prints the same counts and the number of `new_prefix` turns that continue an earlier turn of the session.                                                                                                                                                                                                                                                                | recorded ledger exchanges, the real exporter and report                                                       |
| LOSS-T-18 | A ledger driven past the segment bound keeps at most two segments and one checkpoint; a restart after the rotation restores the same lifetime counters; a session idle past the retention period starts again with `first_turn`.                                                                                                                                                                                                                                                                                                                                 | the real feed on a temporary state directory, a fake clock                                                    |
| LOSS-T-19 | A real `serve-remote` with a hub verifier and a service token with `account-limits:read` exports both ULL families from the hub's history after the proxy reported a window that ended; with a write-only token both stay at 0.                                                                                                                                                                                                                                                                                                                                  | the real `serve-remote` binary and the real hub in process                                                    |
| LOSS-T-20 | A restart after the hub has pruned every reading of a loss window keeps the same ULL totals in the hub; the same rollover seen twice writes one window-outcome row.                                                                                                                                                                                                                                                                                                                                                                                              | the hub database with its retention run on a fake clock, the real exporter                                    |
| LOSS-T-21 | With a history source that stalls, a scrape after the cache expired returns within 200 ms with the last refresh's values, starts one background refresh however many scrapes follow, and the counters fill once the source answers again.                                                                                                                                                                                                                                                                                                                        | a history source that blocks until released, the real exporter                                                |
| LOSS-T-22 | One account's read stalls: the refresh ends at the read timeout, the other accounts are counted, `reads_total{result="timeout"}` counts the stalled read and the refresh timestamp advances; with every read failing it does not.                                                                                                                                                                                                                                                                                                                                | same, with a paused tokio clock                                                                               |
| LOSS-T-23 | With a hub that holds a past loss of 0.38, a new feed exports every series of the account at 0 at its first scrape and after its first refresh; a window that ends after the start adds 1 and 0.38, which `increase()` sees; a restarted feed exports 0 again.                                                                                                                                                                                                                                                                                                   | scripted hub history, the real exporter                                                                       |
| LOSS-T-24 | A cold-cache feed reopened over a ledger that holds a cold turn exports that series (three families) and every class at 0 at its first scrape, and 1 after one more cold turn; the lifetime counters it restored are the ones it held before.                                                                                                                                                                                                                                                                                                                    | a ledger file in a temporary directory, the real feed                                                         |
| LOSS-T-25 | On a fresh state directory the first scrape exports every served account's cold-cache series (three families, three causes) at 0 and the first cold turn then rises by 1, which `increase()` sees; 65 served accounts give 585 series, 64 by name and `other`.                                                                                                                                                                                                                                                                                                   | a ledger file in a temporary directory, the real feed                                                         |
| LOSS-T-26 | A window whose last reading, four days before the reset, leaves 2% unspent is `spent`; exactly 5% too; the window adds nothing to the loss counter.                                                                                                                                                                                                                                                                                                                                                                                                              | recorded limit history, fake clock                                                                            |
| LOSS-T-27 | A window whose last reading, more than six hours before the reset, is 40% used stays `unknown`, with no share.                                                                                                                                                                                                                                                                                                                                                                                                                                                   | same                                                                                                          |
| LOSS-T-28 | A limit recorded four days before the reset, with a last reading of 40% used just as old, or with none, makes the window `limited`.                                                                                                                                                                                                                                                                                                                                                                                                                              | same                                                                                                          |
| LOSS-T-29 | A window read at 98% used, then a reading of a later reset while it stood: it ended at that reading as `spent`, the new window is judged by its own readings, and nothing is counted before the new reset has stood for six hours. The same with 40% used and a fresh reading ends at that moment as `unknown`, and adds nothing to the loss counter.                                                                                                                                                                                                            | same                                                                                                          |
| LOSS-T-30 | A history in which readings of 26 other resets lie between readings of one standing window reports no ended window before that window's reset and one after it; the exported counters rise by one in total. The same burst with no return ends the standing window once, at the first reading of the last reset, and counts no other. A reset read once inside one window and again inside the next is no window either.                                                                                                                                         | synthetic history of the shape of issue 728, the real exporter                                                |
| LOSS-T-31 | The standing record of an account disabled before the window's end makes the window `unreachable` through the running `serve-remote`; a record that began after the end does not; a later refresh, the account gone from the registry, adds no second outcome.                                                                                                                                                                                                                                                                                                   | the real registry, the real `serve-remote` binary and hub in process; the real exporter over scripted history |
| LOSS-T-32 | After the reset the unspent gauge is NaN until a reading of the new window arrives, then one minus it; a reading without a reset turns NaN after one window length.                                                                                                                                                                                                                                                                                                                                                                                              | fake clock, the real exporter                                                                                 |
| LOSS-T-33 | An account with one read weekly window and then no reading for two weeks counts two more `unknown` weekly windows and no 5-hour window; a reading in the third week does not change them; the account is read although this process saw no traffic of it.                                                                                                                                                                                                                                                                                                        | scripted hub history, the real exporter                                                                       |
| LOSS-T-34 | A window that resets an hour after a second reset was first read keeps its end and outcome when a third reset is read after its reset. Over histories generated from a fixed seed, judged at every reading and around every certain end with only what was read by then, a window once reported is the same at every later moment.                                                                                                                                                                                                                               | generated and hand-made histories, fake clock                                                                 |
| LOSS-T-35 | A return to the first reset read before the early end was certain: one window, ended at its reset. Read at that moment or later: the reported end stays, and no second window with that reset appears.                                                                                                                                                                                                                                                                                                                                                           | hand-made history, fake clock                                                                                 |
| LOSS-T-36 | After the last read weekly window 52 unread weeks are counted, and no more however late the clock is; a reading starts the count again. An unread week stays counted when the next window began in it.                                                                                                                                                                                                                                                                                                                                                           | same                                                                                                          |
| LOSS-T-37 | A standing record changed, or cleared, after a window's end and before the refresh that judges it leaves the window `unreachable` when the exporter had read the earlier record; an account enabled before the end counts as any other. The same holds when two scrapes overlap while the record changes, and when the account has left the registry. A registry read that hangs holds the next scrape one second at most. While the registry cannot be read no window is counted; once it can, a window whose account was disabled in between is `unreachable`. | scripted hub history, the real exporter                                                                       |
| LOSS-T-38 | An early end counted by one process is not counted by the next one, started after the end was certain, when the hub then drops the reading that dated it.                                                                                                                                                                                                                                                                                                                                                                                                        | same                                                                                                          |
| LOSS-T-39 | One stray reading of another reset, then six hours without a reading, adds no loss: not when the stray reset lies beyond the window's own, not when it passes two hours after it was read, not when it is the first reading of all, and not when it is read again before it passes while the real window is read too. A next reset first read up to five minutes before the old one leaves the window a `loss`.                                                                                                                                                  | hand-made histories, fake clock                                                                               |

**Falsifying mutations.** Each test names one that must turn it red.

| ID          | Mutation                                                                                                   | Turns red                       |
| ----------- | ---------------------------------------------------------------------------------------------------------- | ------------------------------- |
| LOSS-MUT-1  | `u_end` read after the reset.                                                                              | LOSS-T-1, LOSS-T-13             |
| LOSS-MUT-2  | An unknown window counted as a loss.                                                                       | LOSS-T-3                        |
| LOSS-MUT-3  | A session id added as a label.                                                                             | LOSS-T-6                        |
| LOSS-MUT-4  | The gauge reports utilization instead of its complement.                                                   | LOSS-T-7                        |
| LOSS-MUT-5  | Every cache write counted as a loss.                                                                       | LOSS-T-11                       |
| LOSS-MUT-6  | The gap compared against the wrong lifetime tier.                                                          | LOSS-T-9                        |
| LOSS-MUT-7  | The standing ignored: an unreachable window counted as a loss.                                             | LOSS-T-14                       |
| LOSS-MUT-8  | The fingerprint chain ignored: only equal `prefix_fingerprint` values count as a continuation.             | LOSS-T-15, LOSS-T-16            |
| LOSS-MUT-9  | A class not counted (`new_prefix` dropped from the class counter).                                         | LOSS-T-17                       |
| LOSS-MUT-10 | The checkpoint omits the totals: a restart after rotation starts the counters from zero.                   | LOSS-T-18                       |
| LOSS-MUT-11 | The segment never rotates.                                                                                 | LOSS-T-18                       |
| LOSS-MUT-12 | The ULL totals are summed over the retained readings instead of the window-outcome rows.                   | LOSS-T-20                       |
| LOSS-MUT-13 | `collect` awaits the refresh when the cache is stale.                                                      | LOSS-T-21                       |
| LOSS-MUT-14 | Neither the single-flight flag nor the refresh lock: every stale scrape reads the hub.                     | LOSS-T-21                       |
| LOSS-MUT-15 | No per-read timeout.                                                                                       | LOSS-T-22                       |
| LOSS-MUT-16 | The refresh timestamp advances after a refresh in which every read failed.                                 | LOSS-T-22                       |
| LOSS-MUT-17 | The exporter counts every window the hub holds (the lifetime totals).                                      | LOSS-T-23                       |
| LOSS-MUT-18 | Only read account-windows are seeded: the first scrape has no series.                                      | LOSS-T-23                       |
| LOSS-MUT-19 | The reopened cold-cache feed exports the restored lifetime counters.                                       | LOSS-T-24                       |
| LOSS-MUT-20 | The served accounts are not declared: a series is born at its first cold turn.                             | LOSS-T-25, LOSS-T-16            |
| LOSS-MUT-21 | The six-hour rule applied to a last reading with at most 5% unspent.                                       | LOSS-T-26                       |
| LOSS-MUT-22 | The six-hour rule dropped for every reading.                                                               | LOSS-T-27, LOSS-T-3             |
| LOSS-MUT-23 | The freshness check made before the limit check.                                                           | LOSS-T-28                       |
| LOSS-MUT-24 | An early reset ignored: the window ends only at its announced reset.                                       | LOSS-T-29                       |
| LOSS-MUT-25 | A return to the first reset ignored: every other reset ends the window.                                    | LOSS-T-30                       |
| LOSS-MUT-26 | The exporter judges without the standing records.                                                          | LOSS-T-31                       |
| LOSS-MUT-27 | The counters count a window again at each refresh that judges it.                                          | LOSS-T-31                       |
| LOSS-MUT-28 | The gauge does not compare the reading's reset with the clock.                                             | LOSS-T-32                       |
| LOSS-MUT-29 | Weekly windows without a reading are not counted.                                                          | LOSS-T-33                       |
| LOSS-MUT-30 | A reset displaced within six hours of its first reading counts as a window.                                | LOSS-T-30                       |
| LOSS-MUT-31 | A displacement read after the displaced window's reset still shows that a reset never stood.               | LOSS-T-34                       |
| LOSS-MUT-32 | A return read after the end was certain still counts.                                                      | LOSS-T-35, LOSS-T-34            |
| LOSS-MUT-33 | Unread weeks are counted without a bound.                                                                  | LOSS-T-36                       |
| LOSS-MUT-34 | The next window's start, not its first reading, ends the unread weeks.                                     | LOSS-T-36                       |
| LOSS-MUT-35 | A window that another reset ended early is judged by its readings like any other.                          | LOSS-T-29, LOSS-T-34, LOSS-T-39 |
| LOSS-MUT-36 | The exporter forgets the standing records of its earlier scrapes.                                          | LOSS-T-37                       |
| LOSS-MUT-37 | A window whose end was certain before the start is left out, not remembered.                               | LOSS-T-38                       |
| LOSS-MUT-38 | The counted windows are told apart by class instead of kind.                                               | LOSS-T-5                        |
| LOSS-MUT-39 | Two scrapes read the registry without waiting for each other.                                              | LOSS-T-37                       |
| LOSS-MUT-40 | The registry read, and the wait for it, have no bound.                                                     | LOSS-T-37                       |
| LOSS-MUT-41 | The records of an account no longer in the registry are dropped.                                           | LOSS-T-37                       |
| LOSS-MUT-42 | A window that cut another one short and lasted at most six hours is judged by its readings like any other. | LOSS-T-39                       |
| LOSS-MUT-43 | A claimed end is treated as another reset's.                                                               | LOSS-T-5                        |
| LOSS-MUT-44 | A late reading of the window cut short says nothing about the one that did it.                             | LOSS-T-39                       |

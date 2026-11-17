<!-- cspell:ignore rollover rollovers backtest backtests backtested recompute recomputes -->

# Loss Metrics: Unspent Limits Loss and Cold Cache Loss

> **Status:** 🚧 Proposed. Milestones LSM1-LSM7 in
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
[Repository-Account-Routing-and-Session-Affinity.md](Repository-Account-Routing-and-Session-Affinity.md)
(RAR1 cache affinity and the account cache ledger).

<a id="loss-decisions"></a>

## Decisions and open points

| ID   | Decision                                                                                                                                                                                                                   | Source                                                                                                                                                                                 |
| ---- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| LD-1 | The loss-window threshold is 5% unspent.                                                                                                                                                                                   | Manager's recommendation, 2026-11-15; the operator did not object.                                                                                                                     |
| LD-2 | The rules in the infra repository only record. No alert is added.                                                                                                                                                          | Manager's recommendation, 2026-11-15.                                                                                                                                                  |
| LD-3 | The definitions live here, in `specs/Loss-Metrics.md`, not in `Credentials-Management.md`.                                                                                                                                 | Manager's recommendation, 2026-11-15.                                                                                                                                                  |
| LD-4 | The Codex part of ULL starts when the Codex limit series are live again (they have been flat 0 since about 2026-11-03; the operator and another manager are fixing that).                                                  | Operator, 2026-11-15.                                                                                                                                                                  |
| LD-5 | The campaign's drivers run pinned to one Claude account that resets on 2026-11-16 (`fleet-campaign launch --account`), so their work burns its unspent quota.                                                              | Operator, 2026-11-15.                                                                                                                                                                  |
| LD-6 | An account whose standing is not good is not pinned for the campaign's manual depletion, and its windows are not ULL (coordinator, 2026-11-15; the operator named `simeon-paunov` and `zahary-karadjov-agent-harbor-dev`). | Coordinator, 2026-11-15.                                                                                                                                                               |
| LD-7 | The recorded baseline at the 5% threshold (LD-1) is 4 of 47 completed weekly windows (0.76 account-weeks). The original 7 was the count of windows that ended below 100% and were never limited, at any unspent share.     | Manager, 2026-11-16: the original 7 was the count of windows ended below 100% and never limited at any unspent share; at the 5% threshold the baseline is 4 of 47, 0.76 account-weeks. |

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
  is the sum of `unspent` over loss windows, in account-weeks for weekly windows. A window with no reading in
  its last six hours before the reset is `unknown`, never a loss. A window ended early by a banked-reset claim
  is reported with `cause="claimed"` and is not a loss. A window of an account whose standing is not good at
  the rollover (suspended, disabled or payment-expired, for example `simeon-paunov` after its payment method
  expired, and `zahary-karadjov-agent-harbor-dev` while it is suspended) is **not** a loss: its unspent quota
  was unreachable, not wasted. It is reported with `outcome="unreachable"` and the recorded standing as
  `cause` (`suspended`, `payment_expired`, `disabled`). ULL takes the account's standing as an input, from the
  account-standing work of the Model-Access plan. Until that exists, a window counts as unreachable when the
  account was limited by fault or unreachable at the rollover: observed 403 account-suspended faults
  (`classify_upstream_fault`) with health `second_channel` confirmed; LSM2 verifies those names in the code.
- _Measure_: on the recorded fleet series (EWS2 fixture and a fresh Prometheus export) the detector reports 47
  completed weekly windows and 4 loss windows at the 5% threshold (0.76 account-weeks; shares 0.31, 0.22, 0.15 and
  0.08, each within 0.005), and 7 windows that ended below 100% and were never limited at any unspent share
  ([LD-7](#loss-decisions), [LOSS-T-13](#loss-tests)). After a proxy or hub restart the totals are unchanged
  ([LOSS-INV2](#loss-invs)).
- _Rationale_: quota unspent at the boundary is lost, and the loss concentrates in the last day or two of a
  window; without a count the expiry preference of MAS-AREQ7 cannot be shown to work.
- _Observation_: `ah_llm_proxy_account_unspent_limit_loss_ratio_total{agent,account,window,cause}` (counter, in
  fractions of one window) and `ah_llm_proxy_account_windows_ended_total{agent,account,window,outcome}` with
  `outcome` in `loss`, `spent`, `limited`, `unknown`, `unreachable`; `ah credentials status` shows the last window's unspent
  share.

<a id="loss-areq2"></a>

### LOSS-AREQ2: The unspent quota at risk is visible before the reset `[status:proposed]`

- _Outcome_: While a window runs, the share still unspent and the hours to its reset are visible per account,
  so the share at risk (unspent in accounts within N hours of the reset) is a PromQL expression and a
  recording rule, not an exporter parameter.
- _Measure_: the gauge equals one minus the reading, disappears while the account has no reading, and counts
  the hours down on a fake clock; a window past its reset reports zero hours and the loss counter, once
  ([LOSS-T-7, LOSS-T-8](#loss-tests)).
- _Rationale_: the loss counter is a rear-view number; the operator acts on the gauge.
- _Observation_: `ah_llm_proxy_account_unspent_ratio{agent,account,window}` and
  `ah_llm_proxy_account_hours_to_reset{agent,account,window}`.

<a id="loss-areq3"></a>

### LOSS-AREQ3: Cold cache turns are counted by cause `[status:proposed]`

- _Outcome_: For a completed turn, the loss is the prefix cost paid minus the prefix cost of a cache read of the
  same prefix, counted only when the turn is **cold**: the previous turn of the same session continued the
  same prefix (matching `prefix_fingerprint`), and this turn read no cached tokens and wrote the cache again.
  The cause is `gap` (the gap since the previous request exceeded the cache lifetime of the provider and
  tier), `account_switch` (the account changed, `cross_account_cache_cold_reset` in the account cache ledger)
  or `unknown`. The first turn of a session and a turn with a new prefix are not losses. Under a subscription
  the loss is spent quota and is counted in input-token equivalents; money prices are applied in the
  dashboard, never in the proxy.
- _Measure_: over the recorded account cache ledger fixtures every cause and every non-loss class is
  classified as stated, and the loss in input-token equivalents matches a hand-computed value
  ([LOSS-T-9..LOSS-T-12](#loss-tests)).
- _Rationale_: cache cost is the largest loss of an account switch; without a count the cost of switching
  accounts is a guess.
- _Observation_: `ah_llm_proxy_cold_cache_turns_total{agent,account,cause}`,
  `ah_llm_proxy_cold_cache_write_tokens_total{agent,account,cause}` and
  `ah_llm_proxy_cold_cache_loss_input_token_equivalents_total{agent,account,cause}`, using the price ratios
  (read 0.1, 5-minute write 1.25, 1-hour write 2.0) from a table in the library, not a label.

<a id="loss-invs"></a>

## Invariants

| ID          | Invariant                                                                                                                                                                                           | Test                |
| ----------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------- |
| `LOSS-INV1` | No loss figure is invented: a window without a reading in its last six hours is `unknown`, and a cache lifetime that is not configured gives `cause="unknown"`.                                     | LOSS-T-3, LOSS-T-12 |
| `LOSS-INV2` | The loss series survive a proxy or hub restart: they derive from the hub database ([MAS-INV29](Credentials-Management.md)), so a restart recomputes them and loses no loss that happened before it. | LOSS-T-4            |
| `LOSS-INV3` | No label carries a session id, a prompt, a model or a repository path. The label sets are `agent`, `account`, `window`, `outcome` or `cause`, at most 400 series for ULL and 300 for CCL.           | LOSS-T-6            |
| `LOSS-INV5` | Unreachable is not wasted: a window of an account whose standing was not good at the rollover adds nothing to the loss counter, and is counted under `outcome="unreachable"` so it stays visible.   | LOSS-T-14           |
| `LOSS-INV4` | ULL is a share of a window, never converted to tokens or money in the product; CCL is counted in input-token equivalents, never in money.                                                           | LOSS-T-5, LOSS-T-11 |

Every counter never decreases.

<a id="loss-design"></a>

## Design

- **ULL** is computed by a rollover detector in `ah-credentials` (next to `replay.rs`, which the EWS2 backtest
  uses), over the hub's limit history. A window has ended when its reset timestamp advances or its reset time
  passes. The proxy's exporter calls the detector.
- **CCL** is classified by the proxy from the account cache ledger (`account_cache.rs`): the previous turn of
  the session, the gap since it, whether the account changed, and the cache tokens read and written. The cache
  lifetime per provider and tier is a configured table with `unknown` as the fallback, never a guess.
- **Backtest (LOSS-X1).** ULL is replayed over the EWS2 recorded fixture and a fresh Prometheus export; CCL is
  backtested on the account cache ledger fixtures only, because the proxy has no history of it before the
  campaign.
- **Rules.** Recording rules and a dashboard in the infra repository (`ah:unspent_at_risk_ratio:24h`,
  `ah:unspent_limit_loss:7d`, `ah:cold_cache_loss:1d`). They record; they do not alert (LD-2).

**Honest limits.** Limits are percent-only readings with no units. Whether a provider's cache-write count tells
a cold resume from a legitimately new prefix is an open point of `losses.md`; the prefix fingerprint makes the
common case decidable and anything else is `cause="unknown"`.

<a id="loss-tests"></a>

## Tests

| ID        | Verifies                                                                                                                                                                                                                                                                                                                                                      | Fixture                                        |
| --------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------- |
| LOSS-T-1  | A window that resets at 14:00 with `u_end` 0.62 and no limit reports one loss of 0.38.                                                                                                                                                                                                                                                                        | recorded limit history, fake clock             |
| LOSS-T-2  | A limited window and a window with `u_end` 0.97 each report their own outcome and no loss.                                                                                                                                                                                                                                                                    | same                                           |
| LOSS-T-3  | A window with no reading in its last six hours is `unknown`, not a loss.                                                                                                                                                                                                                                                                                      | same                                           |
| LOSS-T-4  | A restart between the last reading and the reset gives the same totals.                                                                                                                                                                                                                                                                                       | same, rebuilt from the hub database            |
| LOSS-T-5  | A window ended by a claim reports `cause="claimed"` and no loss; the counter never decreases.                                                                                                                                                                                                                                                                 | same                                           |
| LOSS-T-6  | The exporter text carries the series with TYPE lines, no session id, prompt or path in a label, and at most 400 series.                                                                                                                                                                                                                                       | the real exporter over the recorded fixture    |
| LOSS-T-7  | The unspent gauge equals one minus the reading and disappears with no reading.                                                                                                                                                                                                                                                                                | fake clock                                     |
| LOSS-T-8  | The hours-to-reset gauge counts down; a window past its reset reports zero hours and the loss once.                                                                                                                                                                                                                                                           | fake clock                                     |
| LOSS-T-9  | A turn after an expired gap that rewrites the same prefix is a `gap` loss.                                                                                                                                                                                                                                                                                    | recorded ledger exchanges                      |
| LOSS-T-10 | The first turn on a new account after a switch is an `account_switch` loss.                                                                                                                                                                                                                                                                                   | same                                           |
| LOSS-T-11 | A turn that appends a new file (new prefix) and a turn inside the lifetime that reads its cache are no loss; the loss in token equivalents matches a hand-computed value.                                                                                                                                                                                     | same                                           |
| LOSS-T-12 | An unconfigured cache lifetime gives `cause="unknown"`; the counters survive the ledger being rebuilt.                                                                                                                                                                                                                                                        | same                                           |
| LOSS-T-13 | Over the EWS2 fixture the detector reports 47 completed weekly windows and 4 loss windows at the 5% threshold (0.76 account-weeks; 7 at any unspent share), and reports the 4-of-47 baseline both with and without the windows of accounts that were unreachable at the rollover; all 47 windows are visited.                                                 | EWS2 recorded fixture                          |
| LOSS-T-14 | A window of a suspended, payment-expired or disabled account ends with 0.60 unspent and no limit: it reports `outcome="unreachable"` with the standing as cause and adds nothing to the loss counter; the same window of an active account is a loss; with no standing source, an observed 403 account-suspended fault at the rollover gives the same result. | recorded limit history plus a standing fixture |

**Falsifying mutations.** Each test names one that must turn it red.

| ID         | Mutation                                                       | Turns red           |
| ---------- | -------------------------------------------------------------- | ------------------- |
| LOSS-MUT-1 | `u_end` read after the reset.                                  | LOSS-T-1, LOSS-T-13 |
| LOSS-MUT-2 | An unknown window counted as a loss.                           | LOSS-T-3            |
| LOSS-MUT-3 | A session id added as a label.                                 | LOSS-T-6            |
| LOSS-MUT-4 | The gauge reports utilization instead of its complement.       | LOSS-T-7            |
| LOSS-MUT-5 | Every cache write counted as a loss.                           | LOSS-T-11           |
| LOSS-MUT-6 | The gap compared against the wrong lifetime tier.              | LOSS-T-9            |
| LOSS-MUT-7 | The standing ignored: an unreachable window counted as a loss. | LOSS-T-14           |

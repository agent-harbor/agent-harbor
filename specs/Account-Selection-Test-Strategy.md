<!-- cspell:ignore deadband deadbanded Achievability achievability mathrm mathbf textstyle infty newsvendor lognormal backtest backtests Winsorize Winsorized waitout unigrams bigrams multiset statelessly Wilson Clopper pinball AdaGrad proptest quickcheck ILP MILP IPOG Jain Theil orion agy Pareto SplitMix ChaCha mutants nextest backfill backfilled homoscedastic interleavings -->

# Account Selection Test Strategy

> **Status:** 🚧 Proposed (test-first design; the decisions `OD-1`..`OD-35` it depends on were decided by the operator on 2026-11-14, and the mechanisms it verifies remain hypotheses; the requirements it derives from, `MAS-AREQ1`..`MAS-AREQ6`, were approved by the operator on
> 2026-11-14, and `MAS-AREQ7`, added that day, is proposed). Nothing in this document is implemented: it specifies tests, fixtures and
> thresholds, writes no test code and defines no milestone. Every account, model, number and
> trace in it is an invented fixture (`orion-max`, `agy:a1`).

_Serves:_ [MAS-AREQ1..MAS-AREQ5](Credentials-Management.md#mas-areqs), the later
[MAS-AREQ6](Credentials-Management.md#mas-areq6) (entitlement gating, verified by its own
[section](#sel-entitlement)), the later [MAS-AREQ7](Credentials-Management.md#mas-areq7) (expiry
ordering, verified by its own [section](#sel-expiry)) and the constraints `MAS-CON1`..`MAS-CON5` of
[Credentials-Management.md § Model Access and Reserve Planning](Credentials-Management.md#model-access-and-reserve-planning).
It verifies the design invariants (`MAS-INV1`..`MAS-INV21`, `MAS-INV28` and `MAS-INV29`) directly, and validates each design
mechanism (`E1`..`E24` and `E28`) against the hypothesis and threshold its
[register record](Credentials-Management.md#mas-register) states; the experiments `X1`..`X12` and `X14`
([Experiments](Credentials-Management.md#mas-experiments)) are run by this strategy's simulator.

## Summary

The selection algorithms interact: a forecast sets a reserve, a reserve changes which accounts
look depleted, a 5-hour admission stage filters what the scores may rank, a depletion horizon and
a pace term bend the scores, and every one of them reads telemetry that lags, drifts and lies. A
test of one function says little about the system, and a test of the system by hand cannot play
the thousand days a week of real fleet history. The strategy therefore has eight layers
([Layers](#sel-layers)) driven by one deterministic simulator with a virtual clock and a set of
emulated oracles ([Oracle model](#sel-oracles)), checks properties derived from the requirements,
not from the mechanisms ([Properties](#sel-properties)), enumerates the scenarios
([Scenario catalog](#sel-scenarios)) and fixes the thresholds numerically
([Fleet metrics and thresholds](#sel-metrics)). A mutation gate keeps the tests honest
([Mutation gate](#sel-mutation)).

Three rules shape everything:

1. **Requirements are tested as properties; mechanisms are tested as hypotheses.** A property
   (`SEL-P-*`) traces to a requirement (`MAS-AREQ*`) or constraint and must keep holding if the
   mechanism is replaced. A mechanism test (`SEL-T-*`) pins down one mechanism and may be
   rewritten when the mechanism is. Experiments decide between mechanisms.
2. **Determinism.** No wall clock, no network, no thread race, no unseeded randomness. The
   simulator runs one thread per seed; seeds run in parallel. A failure reproduces from its seed.
3. **Real library, fake edges.** The tests call the real selection, gate, forecast, reserve and
   pace code. Only the edges are replaced, by in-memory fakes of the clock, the limit store, the
   session registry, the plan store and the estimator artifact, because the real edges are I/O
   (databases, the network, providers, AgentHarborFS snapshots) that the strategy forbids and that
   other suites cover (the proxy's `remote_account_selection.rs` integration tests, the limits
   store suites). Each test file states in its header comment which fake it uses and why a real
   edge would not add evidence (the mock-justification rule of the shared instructions).

<a id="sel-conventions"></a>

## Conventions

- **Identifiers.** `SEL-P-S<nn>` safety property, `SEL-P-L<nn>` liveness property, `SEL-T-<nnn>` test,
  `SC-<family>-<nn>` scenario, `W<n>` worked scenario, `FM-<n>` fleet metric, `MUT-<nn>` mutation.
  `SEL-T` ranges: 1xx admission, 2xx estimator, 3xx forecast and surplus, 4xx reserve and access,
  5xx horizon and pace, 6xx composition, sites and metamorphic, 7xx oracles and hostile input,
  8xx advisor, 9xx cross-cutting. A test id is stable and never reused.
- **Layer codes.** `U` table test, `P` property test, `S` simulation, `M` metamorphic, `D`
  differential, `R` replay and seed corpus, `F` fuzz, `X` mutation, `B` budget and determinism.
- **Units.** `u` is the capacity unit of the fixture. The 5-hour window of a fixture account is
  $\hat C_5 = 100\,000$ u and $\mu = 0.15$ unless a scenario says otherwise, so the budget of a fresh
  window is $85\,000$ u.
- **Time.** Virtual milliseconds from an epoch the fixture chooses; `h` hours, `d` days.
- **Float discipline.** Expected values in tables are exact to the digits shown; a test compares
  with the relative tolerance of $10^{-9}$ that the design states, except where a table says
  "exact" (integers, enumerations, ordering).

<a id="sel-properties"></a>

## Properties

Derived from the requirements. Each is stated so that it is checkable on any implementation of the
design. "Layers" says where it is checked; the scenarios and fleet metrics that exercise it are in
the [coverage matrix](#sel-coverage).

### Safety

| ID          | Property (formal statement)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | Derives from | Layers  |
| ----------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------ | ------- |
| `SEL-P-S01` | **Admission soundness.** For every state and request, if the admission stage admits candidate $c$ on account $a$ then $R_{\text{eff}} > 0$ and $\sum_i E_i + E_c + \delta T \le \theta_a (1-\mu) R_{\text{eff}}\,(1+10^{-9})$, with $\theta_a \le 1$. No input, however extreme, admits beyond it.                                                                                                                                                                                                                                                        | AREQ2        | U, P, F |
| `SEL-P-S02` | **Empirical breach bound.** With calibrated estimates, over at least 2 000 simulated account-windows per family with admissions, the share that reach their 5-hour limit because of Agent Harbor load is at most $\beta = 0.02$ in the point estimate, and its upper 95% Clopper-Pearson bound is at most the family ceiling of [FM-1](#sel-metrics). At 2 000 windows a ceiling of 0.02 is demonstrated only by an observed share of about 1.3% or less; a family that cannot show it at that size is run with more windows, not given a looser ceiling. | AREQ2        | S       |
| `SEL-P-S03` | **Graceful degradation.** With burn under-estimated by 3x and by 10x the breach share stays within the family ceilings of FM-1, is monotone in the error ($B_1 \le B_3 \le B_{10}$ up to the interval), and is never above the share of a concurrency-cap-only baseline on the same trace.                                                                                                                                                                                                                                                                | AREQ2        | S       |
| `SEL-P-S04` | **Running sessions are not moved.** For every event sequence, a bound session's account changes only at an explicit re-bind event for that session (a limit fault, a model denial, an operator action); gate, hold, boost and plan changes never produce one.                                                                                                                                                                                                                                                                                             | CON5         | S, P    |
| `SEL-P-S05` | **Eligibility is never widened.** The chosen account belongs to the set that hard exclusions, repository policy, tenant scope and the access exclusion leave, or is the named account or affinity binding (which are themselves policy-checked). No boost, hold, gate state or advisor output adds a member.                                                                                                                                                                                                                                              | AREQ4        | P, S, F |
| `SEL-P-S06` | **Totality (fail-open).** If at least one permitted, active account exists, an interactive request gets an account and a scheduled one gets an account or a `Wait`; no reserve, gate, boost, estimator, plan or advisor failure produces "no account".                                                                                                                                                                                                                                                                                                    | AREQ4        | P, S    |
| `SEL-P-S07` | **Reachability.** For each scarce model and window, the share of simulated windows with no instant lacking a serving account while mandatory demand exists is at least $q - 0.02$ per binding checkpoint, and the joint figure is reported against the union bound.                                                                                                                                                                                                                                                                                       | AREQ1        | S       |
| `SEL-P-S08` | **Metadata only and tenant non-interference.** Decisions depend on no credential or response body, and on prompt, repository or description text only as the configured feature scope allows (OD-6: default `features = "project"`; words, hashed or embedded, are features when the operator widens it). A canary placed in every credential, response body and content field outside the configured scope never reaches a decision, log, metric, audit event or stored row, and for two orgs the decisions of A are a function of A's inputs alone.     | CON2         | P, M, F |
| `SEL-P-S09` | **Bounded influence.** Replacing the data of any one source (one observation stream, one session's labels, one device's hints, one tenant) with arbitrary data changes no permitted set, changes any account's gate load only through that account's own inputs, changes any hold by at most `max-hold-fraction` of capacity, and changes a score by at most the sum of the ranges of the terms.                                                                                                                                                          | CON2, AREQ4  | F, P, S |
| `SEL-P-S10` | **The 5-hour constraint dominates boosts.** For every weight setting (including an overdue weight tending to infinity) the chosen account passed admission, unless the reasoned override path was taken.                                                                                                                                                                                                                                                                                                                                                  | CON3, AREQ2  | P, S    |
| `SEL-P-S11` | **Hold accounting.** $0 \le h_a \le c_a$, $\sum_a h_a \le$ `max-hold-fraction` $\cdot \sum_a c_a$, the hold is subtracted from the discretionary view exactly once, and a named, affinity or pinned binding is never penalized by it.                                                                                                                                                                                                                                                                                                                     | AREQ1        | P, U    |
| `SEL-P-S12` | **Numeric totality.** Every function is total on all `f64` and integer inputs: no panic, no NaN or infinity in an output, outputs inside their documented ranges, no integer overflow.                                                                                                                                                                                                                                                                                                                                                                    | AREQ4        | P, F    |
| `SEL-P-S13` | **Determinism and site parity.** The same inputs give a byte-identical decision and reason, on any thread count and on repeated runs, and the local and proxy sites give the same ranking, admission outcome and reason kind on the same fixture (documented differences excepted).                                                                                                                                                                                                                                                                       | CON1         | B, D    |
| `SEL-P-S14` | **Stale input is inert.** A plan older than `valid_until_ms` plus the grace, a reading older than `telemetry-max-age`, and an unparsable artifact change no decision: the decision equals the decision without them.                                                                                                                                                                                                                                                                                                                                      | AREQ4        | U, P, S |
| `SEL-P-S15` | **Bounded state.** For every trace, the selector state (gate rows, waiting set, queue reservations, plan rows, estimator) is within $O(A + L + M + Q)$ for $A$ accounts, $L$ live sessions, $M$ models and $Q \le$ `queue-max-depth` waiting requests; a request beyond $Q$ is handed back as `deferred`, never dropped; and the state after a 30-virtual-day trace is no larger than after the first day, beyond the label retention.                                                                                                                    | AREQ4        | S, P, B |
| `SEL-P-S16` | **Plan lineage.** For every delivery order of plans from any number of owners (including duplicates, delays and partitions), the `(term, epoch)` a site applies never decreases, a plan of a superseded term is never applied after a higher term, and an applied hold set is never a merge of two owners' plans.                                                                                                                                                                                                                                         | AREQ1, CON1  | P, S    |
| `SEL-P-S17` | **Idempotent, atomic opening.** For every interleaving of concurrent openings and their retries at one site, the admitted set equals the sequential admission of the distinct AH session ids in some order; a retry of an id adds no load; a denied or deferred attempt leaves no state except the gate row and the audit log.                                                                                                                                                                                                                            | AREQ2, AREQ4 | P, S    |

### Liveness

| ID          | Property (formal statement)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | Derives from        | Layers  |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------- | ------- |
| `SEL-P-L01` | **Every launch is answered, in bounded time.** Each request ends in an account, a `Wait` with a cause and an eta, or a `Deferred`; a scheduled or automated request has its first answer within `queue-max-wait` plus one retry interval and is launched within `max-total-deferral` (5 h 30 min by default, which includes the queue wait) plus one retry interval; an interactive request is answered at once.                                                                                             | AREQ4               | S, U    |
| `SEL-P-L02` | **No starvation.** Under feasible load (offered burn at most 0.8 of the fleet's admissible throughput) no queued request waits longer than its bound, and no request is bypassed by later ones more than the backfill limit.                                                                                                                                                                                                                                                                                 | AREQ4               | S       |
| `SEL-P-L03` | **No head-of-line blocking.** A request that no account could admit even when idle does not delay any request that could be admitted.                                                                                                                                                                                                                                                                                                                                                                        | AREQ4               | S, U    |
| `SEL-P-L04` | **No permanent hold.** Every hold is released at the checkpoint, when the forecast falls, when the pool gains capacity, by the operator, or by plan expiry; after the last checkpoint of a pool the hold is zero.                                                                                                                                                                                                                                                                                            | AREQ1, AREQ3        | S, P    |
| `SEL-P-L05` | **Overdue accounts are drawn down.** With enough work available, an overdue account is depleted within 1.5 times (plus 1 h) the time of the offline optimum that keeps the same constraints (5-hour headroom, model reachability), measured from the instant it became overdue. An interval in which the gate rightly denies is part of those constraints, so this does not conflict with `SEL-P-S10`.                                                                                                       | AREQ3               | S       |
| `SEL-P-L06` | **Waste bound.** With enough work available, the unspent share of each account's window at its end exceeds that of the offline optimum under the same constraints (the same 5-hour headroom $\mu$, model reachability and holds) by at most 3 points (5 for heavy-tailed families). The cost of the headroom itself is reported apart, from a second optimum with $\mu = 0$.                                                                                                                                 | AREQ3               | S       |
| `SEL-P-L07` | **No flapping.** On a steady trace, hold/release transitions per account per window are at most 2 plus 1 per checkpoint, and gate admit/deny flips for a fixed candidate class are at most 4 per hour at 10% multiplicative telemetry noise.                                                                                                                                                                                                                                                                 | AREQ2, AREQ4        | S       |
| `SEL-P-L08` | **Convergence and idempotence.** The plan with unchanged inputs is byte-identical on every run; after a step change of an input the plan reaches its new fixed point within 3 runs; recomputing never changes an applied hold by less than the applied-change threshold.                                                                                                                                                                                                                                     | AREQ1               | P, S    |
| `SEL-P-L09` | **Progress under missing or stale oracles.** With any subset of oracles absent, stale or contradictory, every request is still answered (S06) and the decision equals that of the nearest fully-informed neutral configuration (the design's fallback).                                                                                                                                                                                                                                                      | AREQ4               | S, P    |
| `SEL-P-L10` | **Recovery.** After an outage ends (oracle, store, provider, proxy restart), the gate is available again within one evaluation (60 s) of the first fresh reading and the plan within 2 planner runs (20 min).                                                                                                                                                                                                                                                                                                | AREQ4, AREQ1        | S       |
| `SEL-P-L11` | **Fairness.** Among $n$ equally situated accounts, over 7 virtual days Jain's index of served units is at least 0.98 and the maximum-to-minimum ratio at most 1.10.                                                                                                                                                                                                                                                                                                                                          | AREQ3               | S       |
| `SEL-P-L12` | **Monotonicity.** For equal gate state: more capacity or lower burn never makes admission stricter, and a later reset at equal remaining capacity never makes it looser (more time left means more projected spend). A larger mandatory forecast or a higher $q$ never lowers the planned floor (the applied hold may lag by the change threshold); a larger horizon never raises `weekly_pressure`; and over a fixed seed set an extra account does not raise the breach share or the model-outage minutes. | AREQ1, AREQ2, AREQ3 | P, M, S |
| `SEL-P-L13` | **Honest achievability.** The reported attainable depletion time is never earlier than the physical bound $H^{\text{ach}}$ and never later than the reset; an unreachable target is reported (`horizon_unreachable`, `cannot_deplete_before_reset`) and the schedule followed is the attainable one.                                                                                                                                                                                                         | AREQ3               | U, P, S |
| `SEL-P-L14` | **Estimator calibration converges.** On a stationary workload the 0.9 heads reach coverage in $[0.85, 0.95]$ within the cold-start bound and stay there; after a regime change they return within 100 sessions; no single label moves a prediction by more than the bounded step.                                                                                                                                                                                                                            | AREQ2               | S, P    |
| `SEL-P-L15` | **Advisor correctness and stability.** On fleets with a known cause the diagnosis is right (precision and recall at least 0.9), it does not flip under noise inside its deadband, and it recommends nothing when data are insufficient.                                                                                                                                                                                                                                                                      | AREQ5               | S, U    |
| `SEL-P-L16` | **Class order and mandatory protection.** Under saturating load of a lower class, a request of a higher class is answered no later than without that load, plus one retry interval; a request of a lower class may start ahead of a blocked request of a higher class only while the blocked one has fewer than 10 bypasses, after which it reserves the earliest-eta account (OD-12); mandatory scheduled work for a scarce model keeps its wait bound whatever the discretionary load.                     | AREQ4, AREQ1        | S, U    |
| `SEL-P-L17` | **Removal safety.** Within one planner run or the next event after an account is removed, disabled or expired: no hold, gate row, plan row or queue reservation refers to it; no request waits on it; its live sessions continue; the pool and the floor are recomputed.                                                                                                                                                                                                                                     | AREQ4, AREQ1        | U, S    |
| `SEL-P-L18` | **Wait witness (no circular wait).** Every `Wait` or `Deferred` carries a finite eta no later than the earliest reset of a permitted account's 5-hour window; testing again at the eta, with unchanged inputs and live sessions that kept their burn, admits the request, or the account it waited for is gone and it is re-targeted. No stage waits for a later stage.                                                                                                                                      | AREQ4               | U, S    |

<a id="sel-metrics"></a>

## Fleet metrics and thresholds

Every number below is a ceiling or floor that a test asserts. They are the starting point of the
experiments, not their conclusion. **Derivation rule.** A ceiling is first set from the table; after
experiment X4 (or X6, X7) runs on the seed corpus, the ceiling is replaced by the measured upper
95% bound over 50 seeds times 1.25, rounded up to a multiple of 0.005, **only if that is lower**.
Ceilings ratchet down, never up; raising one is a change to the table with the reason recorded.
Recorded traces (the [replay layer](#sel-replay)) add their own columns once they exist.

**Workload families** (generators of the simulator, [Layers](#sel-layers)):

| Family          | Description                                                                                                                |
| --------------- | -------------------------------------------------------------------------------------------------------------------------- |
| WF-A steady     | Poisson arrivals, 8 per hour fleet-wide, log-normal burn ($\sigma = 0.5$), exponential lifetimes (mean 40 min), 5 accounts |
| WF-B heavy tail | As A, with a Pareto total (shape 1.5) so 5% of sessions spend over 10 times the median                                     |
| WF-C burst      | 50 simultaneous launches at the scheduler tick and after every reset (thundering herd), then a quiet period                |
| WF-D phased     | Sessions alternate working (burn 4x mean) and waiting on tests (burn 0.1x mean) in a two-state Markov chain                |
| WF-E campaign   | 20 near-identical scheduled sessions released together plus interactive background                                         |
| WF-F mixed      | 30% interactive, 50% scheduled, 20% automated, with mandatory pinned review runs                                           |
| WF-G faulty     | WF-A with provider outages (all 429 or 5xx for 20 min, twice a day), oracle dropout 30% and clock skew 3 min               |

| ID    | Metric                                  | Definition                                                                                                                                                                                                                                       | Thresholds                                                                                                                                                                                                                                                                                              |
| ----- | --------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| FM-1  | 5-hour breach share                     | (account, 5-hour window) pairs with at least one Agent-Harbor-placed admission in which the account reaches its limit and would not have without Agent Harbor's load (counterfactual re-run without outside drain), over all such pairs          | Calibrated (1x): A 0.02, B 0.03, C 0.03, D 0.02, E 0.02, F 0.02, G 0.04. At 3x under-estimate: A 0.10, B 0.15, C 0.15, D 0.10, E 0.12, F 0.10, G 0.15. At 10x: A 0.20, B 0.30, C 0.30, D 0.20, E 0.25, F 0.20, G 0.30. Always at most the cap-only baseline; strictly lower in at least 80% of families |
| FM-2  | Wasted-quota fraction                   | Unspent share of $\hat L$ at window end, minus that of the offline optimum under the same constraints (the same headroom $\mu$ and reachability), with enough work available                                                                     | At most 0.03 (A, D, E, F), 0.05 (B, C), n/a (G)                                                                                                                                                                                                                                                         |
| FM-3  | Time to deplete overdue                 | Time from overdue to depletion over the offline optimum's                                                                                                                                                                                        | At most 1.5 times plus 1 h                                                                                                                                                                                                                                                                              |
| FM-4  | Model-outage probability                | Share of windows with an instant lacking a serving account while mandatory demand exists, per scarce model                                                                                                                                       | At most $(1 - q) + 0.02$ per binding checkpoint                                                                                                                                                                                                                                                         |
| FM-5  | Regret                                  | (offline optimum value minus online value) over optimum on small instances (at most 4 accounts, 2 models, 12 sessions, 48 h; weekly at most 6, 3, 48), value = served mandatory demand $\times$ weight + served discretionary $-$ breach penalty | Median at most 0.15, 95th percentile at most 0.30                                                                                                                                                                                                                                                       |
| FM-6  | Flap rate                               | Gate admit/deny flips per hour per account at 10% noise; hold/release transitions per account per window                                                                                                                                         | At most 4 per hour; at most 2 plus 1 per checkpoint                                                                                                                                                                                                                                                     |
| FM-7  | Queue wait                              | 95th percentile of scheduled queue wait at offered load 0.8; maximum wait of any request                                                                                                                                                         | p95 at most min(`queue-max-wait`, eta) plus 60 s; maximum at most `max-total-deferral` (5 h 30 min) plus one retry interval (1 min)                                                                                                                                                                     |
| FM-8  | Fairness                                | Jain's index of served units among equal accounts, 7 days                                                                                                                                                                                        | At least 0.98                                                                                                                                                                                                                                                                                           |
| FM-9  | Override share                          | Launches with `five_hour_override` over all scheduled and automated launches                                                                                                                                                                     | At most 0.01 under load 0.8                                                                                                                                                                                                                                                                             |
| FM-10 | Throughput against the clairvoyant gate | Idle admissible capacity caused by the hysteresis band and margin, over clairvoyant admission                                                                                                                                                    | Throughput at least 0.90 of the clairvoyant gate                                                                                                                                                                                                                                                        |
| FM-11 | Estimator calibration                   | 0.9-head coverage after 100 labeled sessions; skill over the stratum prior                                                                                                                                                                       | Burn coverage in $[0.85, 0.95]$, skill at least 0.2 (classes explaining 60% of variance); total coverage in $[0.85, 0.95]$, skill at least 0                                                                                                                                                            |
| FM-12 | Recovery                                | Time to available gate and fresh plan after an outage                                                                                                                                                                                            | At most 60 s and 20 min                                                                                                                                                                                                                                                                                 |
| FM-13 | Advisor accuracy                        | Precision and recall of the diagnosis on labeled fleets                                                                                                                                                                                          | At least 0.9 each                                                                                                                                                                                                                                                                                       |
| FM-14 | Model access reachability               | Per binding checkpoint, share of windows reachable                                                                                                                                                                                               | At least $q - 0.02$                                                                                                                                                                                                                                                                                     |

<a id="sel-layers"></a>

## Layers

### L-a. Pure-function table and property tests (`U`, `P`)

Every scoring, gate, forecast, reserve, pace and estimator function is pure (explicit inputs, an
injected `now`, no I/O, no RNG), so it gets two kinds of test.

- **Table tests** (`U`): the worked scenarios of this document and the worked examples of the
  design, to the digit; each boundary of every comparison (value equal to, one unit below and one
  above the threshold); each enumeration value.
- **Property tests** (`P`, [proptest](https://proptest-rs.github.io/proptest/)-style, 1 024 cases
  in the fast tier and 100 000 nightly, with shrinking; generators in a shared `selection-fixtures`
  crate): the properties of [Properties](#sel-properties) at function level, the
  [metamorphic relations](#sel-metamorphic) and the numeric sweep below. Generators are
  structure-aware (a window generator draws a reset instant and a length, then the readings inside
  it) with a separate "hostile" mode that draws from the numeric edge set.

**Numeric edge set** (`SEL-T-910`, applied to every function that takes a number): `NaN`, `+inf`,
`-inf`, `-0.0`, `0.0`, the smallest subnormal, `f64::MAX`, `f64::EPSILON`; percent values $-1$, $0$, $100$,
$100.0000001$, $10^{9}$; zero, negative and enormous capacities and limits (`u64::MAX`, `i64::MIN`);
sums of unit counts that overflow `u64` (two values near $2^{63}$); `f32` values rounded to `f64` at the
admission boundary ($L = 1 \pm 10^{-12}$); windows of 0 s, 1 s, $10^{9}$ s; clocks at the epoch, at
$2^{62}$ ms (far future), one millisecond either side of a reset; negative durations (reset before
observation, observation after now); a session with burn 0, with total below its spent, with age 0;
$10^{6}$ live sessions. The expected result is never "whatever the code does": it is the design's
rule (a non-finite or negative reading makes the gate `Unavailable`; a percentage above 100 is 100;
division by a zero capacity is $L = +\infty$ and a deny; overflowing sums saturate and deny) or, where
the design is silent, a finding filed ([Recording failures](#sel-issues)).

### L-b. The deterministic discrete-event simulator (`S`)

A library crate `selection-sim` (test-only dependency of the planner and credentials crates). It
drives the **real selector library** with seeded synthetic traces and measures the
[fleet metrics](#sel-metrics).

- **Virtual clock.** A priority queue of events ordered by (virtual ms, sequence number). Nothing
  reads the system clock; the selector receives the virtual `now`. A 7-day, 50-account run is
  milliseconds of events, not seconds of waiting.
- **Randomness.** One seed per run; each stochastic process draws from its own stream derived from
  (seed, process name) with a counter-based generator (SplitMix64 to seed ChaCha8), so adding a
  process never perturbs another stream and a failure replays bit-for-bit.
- **Isolation.** No network, no database beyond in-memory fakes of the limit store, session
  registry, plan store and gate-state row, no AgentHarborFS, no snapshots, no Postgres. The fakes
  implement the production traits (`LimitSnapshotSource`, the session-count source, the plan
  reader) and nothing more.
- **Provider emulator** (the truth). Per account it holds the real windows and the real usage:
  a fixed weekly reset, a rolling weekly window, a 5-hour window that opens at the first request
  and closes 5 hours later or one that rolls continuously, windows shared across models or per
  model, windows in requests, tokens or percent only, quantization of reported percentages,
  banked reset tokens (confirmed-triggerable or not), plan tiers that change model access,
  provider-wide mass resets (scheduled or surprise), outages (429 or 5xx on every call), and
  outside-Agent-Harbor drain. It answers a limited account with a 429 and a reset instant, which
  is the **breach** event of FM-1 when the account was placed by Agent Harbor.
- **Workload generators.** Arrivals (homogeneous and non-homogeneous Poisson, diurnal, batch at a
  tick, campaigns released together, bursts), session type (interactive, scheduled, automated),
  model intent (named and pinned, likely, substitutable), session process (burn as a two-state
  working/waiting chain, heavy-tailed totals, spikes, idle sessions, crash, fork, mid-session model
  switch), and the families WF-A..WF-G of [Fleet metrics](#sel-metrics).
- **Closed loop.** The selector decides; the simulator applies the decision (binds the session,
  starts burning), emits oracle observations through the [oracles](#sel-oracles) with their faults,
  feeds the finished session's label to the estimator, and reacts to a 429 by calling the runtime
  switch path. The selector never sees the truth, only oracle output.
- **Offline reference** (for regret, FM-5, FM-3, FM-2): an exact solver with perfect foresight that
  shares no code with the selector, so a common mistake cannot cancel out. The default is a
  small search written for the purpose in Rust (branch and bound over session-to-account
  assignments in 15-minute slots, with dominance pruning and an admissible bound), exact for at
  most 4 accounts, 2 models and 12 sessions over 48 hours, and it runs in the nightly tier with
  no dependency. A larger check (at most 6 accounts, 3 models, 48 sessions) uses a
  mixed-integer program as a weekly, optional step; that solver is the one open dependency
  ([Open questions](#open-questions-for-the-reviewer)). If approved it is a test-only
  dependency from a nix-pinned package (HiGHS from nixpkgs, or a pure-Rust crate), never linked
  into production, and the weekly step is skipped with a report line where it is absent, never
  failed. The reference maximizes served mandatory plus discretionary value minus a breach penalty
  subject to the 5-hour capacities scaled by $(1-\mu)$ (the headroom the gate keeps), the weekly
  capacities, model access and reachability; a second run at $\mu = 0$ reports the cost of the
  headroom on its own.
- **Metrics report.** Each run writes one JSON-lines record per metric with the seed, family,
  scenario id, oracle fault configuration and result ([Reporting](#sel-reporting)).

### L-c. Metamorphic tests (`M`)

<a id="sel-metamorphic"></a>

A relation between two runs whose outputs are not known individually but whose relation is.

| ID    | Relation                                                                                                                             | Expected                                                                                                                                              |
| ----- | ------------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| MR-1  | Add an account (identical fixtures, or with spare capacity)                                                                          | Breach share and model-outage minutes do not increase; served units do not decrease (modulo interval)                                                 |
| MR-2  | Scale every unit (capacities, burns, limits, spent) by $k > 0$                                                                       | Identical decisions and reasons (scale invariance), for $k$ in $\{10^{-3}, 7, 10^{3}\}$ with exact rationals as the oracle where floats differ        |
| MR-3  | Permute the order of the account list while keeping the fields that define the caller's canonical order (last used first, then name) | Identical decisions; when two accounts tie exactly, the winner is the rotation-index candidate, then the earlier in canonical order, and nothing else |
| MR-4  | Time-shift all times by $\Delta$ (including reset instants and the clock)                                                            | Identical decisions; across a DST change and a day boundary too                                                                                       |
| MR-5  | Rename accounts and sessions (bijection) preserving name order where order is a tie-break, and then not preserving it                | Identical decisions up to the renaming; the tie-break is the only dependence                                                                          |
| MR-6  | Increase capacity of one account                                                                                                     | Its gate load does not increase; no other account's decision changes                                                                                  |
| MR-7  | Duplicate an observation, or deliver two observations in swapped order                                                               | Same decision (idempotent, order-insensitive by `observed_at`)                                                                                        |
| MR-8  | Add an unrelated tenant (different `org_id`) with arbitrary data                                                                     | Identical decisions for the first tenant                                                                                                              |
| MR-9  | Increase the forecast, $q$, or the planned work                                                                                      | Floors do not decrease; surplus does not increase                                                                                                     |
| MR-10 | Lengthen the horizon                                                                                                                 | `weekly_pressure` does not increase for any account state                                                                                             |
| MR-11 | Split one session into two with the same total burn                                                                                  | Admission of the pair is no looser than the single session (sub-additivity of the gate load)                                                          |
| MR-12 | Add background drain                                                                                                                 | Gate load does not decrease; no admission becomes looser                                                                                              |
| MR-13 | Run the same trace through the local adapter and the proxy adapter                                                                   | Same ranking and reason kind (the differential relation)                                                                                              |
| MR-14 | Replace a mechanism by its documented fallback                                                                                       | The decision equals the unmodified `Auto` decision (neutrality)                                                                                       |

### L-d. Differential tests (`D`)

- **Site parity** (`SEL-T-606`): one fixture serialization (accounts, limits, live sessions,
  plan, estimator artifact, slots, launch class) is loaded by both the local adapter
  (`select_assignments` and the launcher glue) and the proxy adapter (step 4 of the proxy
  selection), and the ranking, admission outcome, reason kind and model must be equal. The
  documented differences are the whole list and each has its own test: proxy steps 1 to 3 outrank
  selection, step 5 ignores holds, unnamed openings are serialized, the `burn_hint` clamp, the
  `409` answer in place of a `Wait`.
- **Reference solver regret** (`SEL-T-618`): the shared library against the offline reference of
  L-b on small instances, regret as in FM-5; a second reference, **brute-force admission**, checks
  `SEL-P-S01` and the clairvoyant-gate throughput of FM-10 by enumerating all subsets of live
  sessions on tiny instances.
- **Closed form against search** (`SEL-T-109`): the eta $\Delta^\*$ of the design equals the first
  minute at which a minute-by-minute re-evaluation admits, within one minute.

### L-e. Replay, regression traces and the seed corpus (`R`)

<a id="sel-replay"></a>

- **Trace format.** JSON lines of metadata only: time, event kind (`launch`, `end`, `reading`,
  `plan`, `reset`, `outage`, `config`), ids, units, percentages, model ids, launch class; accounts
  and sessions are opaque ids. A trace is replayed through the same simulator by feeding it as the
  workload and oracle streams (no generator).
- **Invented regression traces** are committed under the planner crate's `tests/traces/` and cover
  the scenarios of the catalog marked `R`; **recorded traces**, once the data contract provides
  them, are sanitized (ids replaced, units scaled by a secret factor) and kept in a private
  location, never committed.
- **Seed corpus.** Every failing seed ever found is committed as a one-line file
  `tests/seeds/<family>-<scenario>-<seed>.seed` with the property it broke and the fixed
  commit; the fast tier replays the whole corpus on every push, so a regression returns as a
  fast failure.
- **Golden decisions.** A small set of fixtures has its full decision output stored (account,
  reason, admission outcome, loads rounded to 6 digits); a diff needs a reviewer's approval
  stating which design rule changed.

### L-f. Fuzzing of oracle payloads (`F`)

Structure-aware fuzzing (cargo-fuzz, libFuzzer) of every parser or reader that takes data from
outside the selector: the limit-header parser, the usage-body reader, the session-history label
reader, the plan row reader, the `burn_model` artifact, the capture-session opening (`model`,
`launch_class`, `deferral_age_ms`, `burn_hint`), the planned-work calendar and the
`FleetLoadSnapshot`. Targets assert: no panic, no allocation beyond a bound (1 MiB per payload), output
inside its documented range, and **bounded influence** (`SEL-P-S09`): a differential harness runs
the selector on a fixed fixture with and without the fuzzed payload and checks that the permitted
set is unchanged and that every changed quantity changed within its bound. Dictionaries hold hostile
numerics (`1e999`, `-0`, `NaN`, `0x7fffffff`), enormous and nested JSON, duplicate keys, wrong
types, future and ancient timestamps, and Unicode. The fast tier replays the committed fuzz
corpus; the nightly tier fuzzes each target for 30 minutes (the fuzzer's own time budget; no test sleeps or reads a clock).

### L-g. Mutation testing as an acceptance gate (`X`)

<a id="sel-mutation"></a>

A feature does not pass acceptance until the mutation gate passes. Tooling: cargo-mutants over the
modules in [Coverage](#sel-coverage). Each mutation below is a semantic change that cargo-mutants' operators reach (a comparison, a constant, an operand, a branch), and each is paired with at least one test that fails on it by construction. The gate: the mutation score on those modules is at least
90%, the **must-kill list below is killed 100%**, and each surviving mutant is either killed by
a new test or recorded as equivalent with its reason in the report. A must-kill mutant that
survives is a missing test, and the fix is the test, never a change to the list.

| ID      | Mutation (the line is changed so that...)                                                                                                                                    | Killed by                       |
| ------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------- |
| MUT-01  | the admission comparison `<=` becomes `<` (equality), or the tolerance is dropped                                                                                            | SEL-T-101, SEL-T-121, SEL-T-103 |
| MUT-02  | the admission comparison becomes `>=` or loses a negation                                                                                                                    | SEL-T-102, SEL-T-101            |
| MUT-03  | $(1-\mu)$ becomes $1$, or $\mu$ becomes $0$ or $\mu$ is added                                                                                                                | SEL-T-101, SEL-T-115            |
| MUT-04  | the candidate's burn is excluded from the sum, or live sessions are                                                                                                          | SEL-T-101, SEL-T-108            |
| MUT-05  | $E_i$ uses `max` for `min` or drops the total cap                                                                                                                            | SEL-T-101 (W3), SEL-T-102       |
| MUT-06  | the staleness correction is dropped, doubled or its sign flipped                                                                                                             | SEL-T-105                       |
| MUT-07  | the telemetry max age uses `>=` for `>`, or is ignored                                                                                                                       | SEL-T-106, SEL-T-103            |
| MUT-08  | `Unavailable` fails closed (denies) instead of using the cap                                                                                                                 | SEL-T-106, SEL-P-S06            |
| MUT-09  | the closed-state band $h$ is applied with the wrong sign, or the state never clears                                                                                          | SEL-T-107, SEL-T-119            |
| MUT-10  | the burn quantile 0.9 becomes 0.5 or the heads cross                                                                                                                         | SEL-T-204, SEL-T-207, SEL-T-115 |
| MUT-11  | the pinball loss asymmetry is swapped ($\tau \leftrightarrow 1-\tau$)                                                                                                        | SEL-T-203, SEL-T-207            |
| MUT-12  | the ladder rung order is swapped, or $n/(n+\kappa)$ becomes $\kappa/(n+\kappa)$                                                                                              | SEL-T-205                       |
| MUT-13  | the rung-4 default drops the $(1-\mu)$ factor or the cap divisor                                                                                                             | SEL-T-121, SEL-T-205            |
| MUT-14  | the live-burn blend uses `min` for `max`, or $w$ is not clamped to 1                                                                                                         | SEL-T-210                       |
| MUT-15  | the progress total drops the $1.5\,s$ rule, or applies it below the median                                                                                                   | SEL-T-209                       |
| MUT-16  | window edge: `reset_at <= now` becomes `<`, or $T$ off by one millisecond                                                                                                    | SEL-T-120, SC-WM-01             |
| MUT-17  | the window-closed branch uses the old $r_5$                                                                                                                                  | SEL-T-120                       |
| MUT-18  | the rolling-window branch uses $T = $ reset − now                                                                                                                            | SEL-T-120                       |
| MUT-19  | holder tier is ranked above non-holder, or the 1.5 draw hysteresis becomes 1.0                                                                                               | SEL-T-601, SEL-T-408            |
| MUT-20  | the order of stages is permuted (score before admission, reserve before admission)                                                                                           | SEL-T-601                       |
| MUT-21  | the reserve fail-open is removed (only holders remain → no account)                                                                                                          | SEL-T-604, SEL-T-601            |
| MUT-22  | a named account is gated or held                                                                                                                                             | SEL-T-603                       |
| MUT-23  | the overdue boost is applied before the gate, or is unbounded, or its sign flips                                                                                             | SEL-T-504, SEL-T-505            |
| MUT-24  | the pace term's deadband is dropped, or its sign flipped                                                                                                                     | SEL-T-506                       |
| MUT-25  | $H^{\text{eff}}$ uses `min` for `max`, or ignores the window length                                                                                                          | SEL-T-502                       |
| MUT-26  | the life anchor ignores the last reset event                                                                                                                                 | SEL-T-503                       |
| MUT-27  | the floor uses the earliest-reset account first, or counts a hold twice                                                                                                      | SEL-T-401, SEL-T-409, SEL-P-S11 |
| MUT-28  | the surplus drops the planned work, or adds it instead of subtracting                                                                                                        | SEL-T-301, SEL-T-302            |
| MUT-29  | the quantile $z_q$ uses a one-sided sign error                                                                                                                               | SEL-T-307, SEL-T-413            |
| MUT-30  | the hold change threshold (5%) becomes 0 or 50%                                                                                                                              | SEL-T-408, SEL-T-410            |
| MUT-31  | the stale-plan grace is ignored or doubled                                                                                                                                   | SEL-T-411, SEL-P-S14            |
| MUT-32  | the access `denied` exclusion is kept when no other candidate remains                                                                                                        | SEL-T-415                       |
| MUT-33  | the tie-break among exact ties changes (the rotation bonus has the wrong direction, or the canonical order is replaced by input order or by chance)                          | SEL-T-608, SEL-T-607            |
| MUT-34  | the eta formula uses $\mu B$ with a wrong sign, or no clamp to $[0, T]$                                                                                                      | SEL-T-109                       |
| MUT-35  | the queue bound is not enforced, or the override fires early                                                                                                                 | SEL-T-111, SEL-P-L01            |
| MUT-36  | backfill ignores the bypass limit                                                                                                                                            | SEL-T-111, SEL-T-621            |
| MUT-37  | the burn hint clamp is removed, applied the wrong way, or measured against the median instead of the stratum 0.9 burn                                                        | SEL-T-708                       |
| MUT-38  | tenant scope is dropped from a query key                                                                                                                                     | SEL-T-612                       |
| MUT-39  | an observation from a deleted or foreign account is applied                                                                                                                  | SEL-T-706                       |
| MUT-40  | the advisor's diagnosis thresholds are inverted                                                                                                                              | SEL-T-801, SEL-T-808            |
| MUT-41  | a denial on an idle account closes it, or the closed row survives a window reset or the end of the last session                                                              | SEL-T-122, SC-SP-09, SC-SP-10   |
| MUT-42  | the eta ignores $\theta$ (uses $\mu B$ while the account is closed)                                                                                                          | SEL-T-123                       |
| MUT-43  | a lower reading replaces the maximum without the 30-minute age or the confirmation, or never replaces it                                                                     | SEL-T-712                       |
| MUT-44  | a blocked request is bypassed more than 10 times without reserving, or the class order is reversed                                                                           | SEL-T-623                       |
| MUT-45  | a plan with a lower term but a higher epoch is applied                                                                                                                       | SEL-T-624                       |
| MUT-46  | the multi-site margin is dropped, or applied once per site instead of $n_{\text{sel}} - 1$ times                                                                             | SEL-T-625                       |
| MUT-47  | a retry of an opening counts as a second live session                                                                                                                        | SEL-T-626                       |
| MUT-48  | a removed account's queue reservation survives the next event                                                                                                                | SEL-T-627                       |
| MUT-105 | a percent-only window is read with capacity 1 instead of 100, or its used percentage as a 0..1 fraction (operator ruling 2026-11-15)                                         | SEL-T-124                       |
| MUT-106 | an account at its concurrency cap is not tested by the gate, so the gate's denial of it is lost and a fallback may choose it (manager decision 2026-11-16)                   | SEL-T-125                       |
| MUT-107 | an `absent` account's gating window comes from a stored list or flag instead of the readings, or an `absent` account is again passed as "not applicable" with no weekly test | SEL-T-126                       |
| MUT-108 | the consumption of a session is counted past the reset (`d_i` in place of `min(d_i, T_r)`)                                                                                   | SEL-T-128                       |
| MUT-109 | the weekly reserve `R` is dropped, or taken as a fraction of the remaining quota instead of the capacity                                                                     | SEL-T-127                       |
| MUT-110 | the weekly refusal is lost before the boost or at the load fallback, so a refused account can be chosen                                                                      | SEL-T-129                       |
| MUT-111 | an `Unavailable` weekly gate applies the configured cap instead of the smaller of it and 2                                                                                   | SEL-T-130                       |
| MUT-112 | the live sessions are left out of the sum, so only the candidate's own consumption is tested                                                                                 | SEL-T-127                       |

### L-h. Performance budgets and determinism (`B`)

| ID  | Budget                                                                                                                                                                                                           | Test                 |
| --- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------- |
| B-1 | 1 000 accounts $\times$ 50 models: one single-slot selection, including admission and the reserve tier, in at most 5 ms at the 99th percentile on the CI reference machine; a 50-slot selection in at most 50 ms | SEL-T-903            |
| B-2 | A full plan computation for those sizes in at most 2 s; memory for the planner state at most 64 MiB                                                                                                              | SEL-T-903            |
| B-3 | The estimator: one prediction at 600 nonzero features in at most 50 microseconds, one update in at most 100 microseconds, state at most 1 MiB                                                                    | SEL-T-214            |
| B-4 | The gate: one account evaluation with 20 live sessions in at most 2 microseconds                                                                                                                                 | SEL-T-903            |
| B-5 | Determinism: the same inputs, run twice and under 1, 4 and 16 threads and with a shuffled hash seed, give a byte-identical serialized decision (account, reason, admission outcome, loads)                       | SEL-T-607, SEL-T-904 |
| B-6 | Simulator throughput: a 7-day, 5-account, WF-A run in at most 1 s (50 accounts in 10 s), so 10 000 such traces take under 3 hours on one core and fit the nightly budget on a machine with 8 cores               | SEL-T-903            |

The budgets are checked twice. In the fast tier, deterministic **operation-count tests** (the gate's
work grows linearly in live sessions, a selection in accounts times slots, the estimator in nonzero
features; counted comparisons and arithmetic steps through an injected counter) fail on a change of
complexity class without reading a clock. Wall-clock timings run in the dedicated `selection-bench`
crate on a quiet machine, compare against a stored baseline with a 25% tolerance, and fail on
algorithmic regressions, not on noise; that crate alone is exempt from the `SEL-T-907` lint, and no
correctness test reads a clock.

<a id="sel-oracles"></a>

## Oracle model

The selector's inputs come from sources that are independent, imperfect and sometimes wrong. The
simulator exposes each as an **oracle fixture** with parameterized fault injection, so a scenario
states which oracles exist and how they misbehave.

| ID  | Oracle                 | Truth it reports                                                                                                                                                                                   | Fault parameters                                                                                                                                                                                                                                                                                                                              |
| --- | ---------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| O1  | Limit-header oracle    | The window readings the provider puts in response headers, after each served request (percent or counts, reset instant)                                                                            | `lag` (readings reflect the state $\ell$ ms ago), `noise` (multiplicative $\sigma$), `quant` (percentage rounding step), `dropout` (probability a response carries none), `stale` (repeats the last value), `reorder`, `dup`, `future` (offset added to `observed_at`), `skew` (clock offset), `contradict` (disagrees with O2 by $d$ points) |
| O2  | Usage-body oracle      | The polled usage page or API body, with per-model breakdown when the provider has one                                                                                                              | The same, plus `poll_interval`, `breakdown` (present, absent, wrong model names), `stale_until`                                                                                                                                                                                                                                               |
| O3  | Session-history oracle | Per-session labels (units, span, model, end reason), per-request model                                                                                                                             | `delay` (ingestion lag), `missing_units`, `missing_model`, `dup`, `deleted_account`, `censor_rate` (killed sessions), `mislabel` (wrong model), `unattributed` (sub-agent traffic not tied to its session)                                                                                                                                    |
| O4  | Forecast oracle        | The planned-work calendar and the review-bench forecast                                                                                                                                            | `absent`, `size_error` ($\times k$), `late` (announced after the fact), `cancelled`, `timezone` (local-time schedules across DST)                                                                                                                                                                                                             |
| O5  | Estimator oracle       | A scripted estimator with controllable `bias` ($\times k$ on the true burn), `variance`, `level` (which rung answers), `outage` (returns none), or the real hashed model on synthetic descriptions | `bias`, `variance`, `level`, `outage`, `drift` (bias changes at time $t$), `poison` (adversarial words)                                                                                                                                                                                                                                       |
| O6  | Clock oracle           | The virtual time of each selection site; durations come from a monotonic clock, timestamps from a wall clock                                                                                       | `skew` per site, `drift` (ppm), `step_back` (NTP step), `jump_forward` (VM resume), `leap` (a repeated second), `dst` (zone transition), `epoch` and `far_future` anchors                                                                                                                                                                     |
| O7  | Plan-store oracle      | The `reserve_plan` rows and the `burn_model` artifact                                                                                                                                              | `fresh`, `stale`, `missing`, `corrupt`, `unauthorized`, `split_brain` (two owners, different epochs), `superseded_term` (a delayed plan of a former owner), `delay` (sync lag), `partial` (truncated write)                                                                                                                                   |
| O8  | Fleet-load oracle      | The `FleetLoadSnapshot` for the advisor (backlog, CPU, RAM, blocked reason)                                                                                                                        | `absent`, `noise`, `wrong_cause`                                                                                                                                                                                                                                                                                                              |
| O9  | Provider emulator      | The real windows and usage (the truth; not an oracle the selector sees)                                                                                                                            | `outage`, `mass_reset` (scheduled or surprise), `plan_change`, `window_kind` (fixed, rolling, shared, per-model), `unit` (count, token, percent-only), `outside_drain`                                                                                                                                                                        |
| O10 | Peer-site oracle       | Other selection sites that hold the same account's credential                                                                                                                                      | `n_sel`, `visible` (their sessions reach this site's live set after a delay `d`), `invisible`                                                                                                                                                                                                                                                 |

**Composition.** A scenario names its oracles and fault levels, and the harness derives the
fault matrix in two ways.

1. **Pairwise coverage** over the factors below (a deterministic covering-array generator in the
   IPOG family, seeded with the scenario id): every pair of levels of any two factors appears
   in at least one case. With the 11 factors and levels below (the entitlement section adds a twelfth, O11) this is between 30 and 45 cases (the largest pair is 6 by 5 levels); each case
   runs the catalog's `S` scenarios of the family with 5 seeds in the fast tier and 50 in the
   nightly tier.
2. **Full factorial on the core triple** (O1 fault $\times$ O5 bias $\times$ window kind, 6 $\times$ 5 $\times$ 4 = 120 cases),
   nightly only, because breach rates depend most on that product.

| Factor            | Levels                                                                                                          |
| ----------------- | --------------------------------------------------------------------------------------------------------------- |
| O1 header         | none; exact; lag 5 min; noise 10%; dropout 30%; stale until reset                                               |
| O2 body           | absent; exact poll 10 min; lag 30 min; contradiction 30 points                                                  |
| O5 estimator bias | none (calibrated); 0.33x (3x under); 0.1x (10x under); 3x over; absent                                          |
| O5 level          | model; stratum; pool; default; none                                                                             |
| O6 clock          | exact; skew +3 min on the device; step back 90 s; DST transition inside the window; VM resume +6 h; leap second |
| O7 plan           | fresh; stale; missing; corrupt; split brain; superseded term                                                    |
| O9 window kind    | fixed 5 h session; continuously rolling; closed at the boundary; shared across models                           |
| O9 unit           | counts; percent-only; tokens with calibration error 20%                                                         |
| O9 events         | none; surprise mass reset; outage 20 min; plan downgrade; outage of one model                                   |
| O10 peers         | none; 2 sites invisible; 2 sites visible with 5 min delay                                                       |
| Workload          | WF-A; WF-B; WF-C; WF-D; WF-F                                                                                    |

Constraints given to the generator: O5 bias `absent` only with O5 level `none`; O1 `none` together with O2 `absent` only in scenarios that expect `Unavailable`; O10 peers `visible` only with a sync delay. Pairs the constraints forbid are listed as infeasible.

**Fault pipeline.** Faults are applied to what the selector reads and never to the emulator's truth, in one fixed order (lag, quantization, noise, dropout, stale, reorder, duplicate, skew), so the same seed gives the same observations and a fault can be removed without changing the truth. `SEL-T-908` plants each fault and checks that the selector sees it and the emulator does not.

Each case carries its seeds in the report. A case whose result misses a threshold is a finding
([Recording failures](#sel-issues)); a pair that cannot be reached (a factor combination the
oracle fixtures forbid) is listed as infeasible with its reason, never silently dropped.

<a id="sel-scenarios"></a>

## Scenario catalog

Scenarios are grouped in thirteen families, a fourteenth, [F14 entitlement](#sel-entitlement-scenarios), is in the [entitlement section](#sel-entitlement), and a fifteenth, [F15 banked resets](#sel-reset-scenarios), is in the [banked reset section](#sel-reset-credits). Each row gives the setup and oracle inputs, the expected
decision or invariant, the layers that cover it (codes of [Conventions](#sel-conventions); `S`
runs the scenario inside the simulator with the family's workload) and the properties it exercises
(`S01` means `SEL-P-S01`). Fixtures: a fresh account has $\hat C_5 = 100\,000$ u, $\mu = 0.15$, the cap is 2,
`telemetry-max-age` is 15 min, `queue-max-wait` is 30 min, unless the row says otherwise. Scenarios
marked with a worked-scenario number (`W3`) are computed by hand in
[Worked scenarios](#sel-worked).

### F1. Oracle interaction and disagreement (`SC-OR`)

| ID       | Setup and oracle inputs                                                                                                                                                                | Expected                                                                                                                                                 | Layers  | Props    |
| -------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------- | ------- | -------- |
| SC-OR-01 | O1 says 90% of the 5-hour window used, O2 (same instant) says 40%                                                                                                                      | Admission uses 90% (the larger), `telemetry_contradiction` recorded; horizon terms use the newer reading                                                 | U, S    | S01, S14 |
| SC-OR-02 | O1 header 8 min old reports 50% used; since then live sessions burned 18 000 u/h                                                                                                       | Staleness correction subtracts $18\,000 \cdot 8/60$; W3                                                                                                  | U, P    | S01      |
| SC-OR-03 | Only O1 exists (no body), then only O2 polling every 10 min, then neither                                                                                                              | Each admits on what exists; with neither, `Unavailable` and the cap                                                                                      | U, S    | S06, L09 |
| SC-OR-04 | A reading dated 30 min in the future (device clock ahead)                                                                                                                              | Clamped to now with audit note when within 1 h; dropped beyond 1 h; never makes a window look newer than it is                                           | U, P, F | S12, S14 |
| SC-OR-05 | Two readings of one window delivered out of order (older last)                                                                                                                         | The newer by `observed_at` wins; MR-7                                                                                                                    | U, P, M | S01, L12 |
| SC-OR-06 | The same reading delivered 5 times                                                                                                                                                     | Equal to once                                                                                                                                            | U, M    | S01      |
| SC-OR-07 | Device clock +3 min, proxy clock exact, same account                                                                                                                                   | Both sites produce the same admission outcome within the skew tolerance; the parity fixture carries a skew field                                         | D, S    | S13      |
| SC-OR-08 | Daylight-saving shift inside the 5-hour window, and a scheduled task defined in local time across the shift                                                                            | Reset instants (epoch ms) unchanged; the planned-work calendar places the task at the correct UTC instant                                                | U, S    | S01, L01 |
| SC-OR-09 | An observation for an account deleted 1 min ago arrives                                                                                                                                | Dropped; no effect on any other account (MUT-39)                                                                                                         | U, S    | S05, S09 |
| SC-OR-10 | O1 says `limited` (429 with reset in 40 min) while O2 says 40% used                                                                                                                    | `limited` outranks until its reset; the account is a hard exclusion for 40 min                                                                           | U, S    | S01      |
| SC-OR-11 | Within one window the later reading is lower than an earlier one (lag), then a window change                                                                                           | The maximum stays; after the window change readings reset                                                                                                | U, P    | S01      |
| SC-OR-12 | Percent quantized to 1% steps on a 100 000 u window                                                                                                                                    | Each reading is uncertain by 1 000 u; the gate remains sound with the quantization added to the margin check (property run with quant 1, 5, 10)          | P, S    | S01, S02 |
| SC-OR-13 | A pool mixing count-reporting and percent-only accounts of one agent                                                                                                                   | Same decision as if all were counts (MR-2 scale/unit relation); calibration error 20% widens, never admits beyond                                        | P, S    | S01, S13 |
| SC-OR-14 | O2 per-model breakdown names a model that O1 and the alias table do not                                                                                                                | Kept verbatim as its own id (never merged); no access change                                                                                             | U       | S05      |
| SC-OR-15 | The history oracle delays labels by 2 h                                                                                                                                                | Estimator trains late; gate unaffected; calibration lags but converges (L14)                                                                             | S       | L14      |
| SC-OR-16 | The plan reads fresh while the 5-hour reading is stale                                                                                                                                 | Holds apply; the gate is `Unavailable` and the cap applies; the two are independent                                                                      | U, S    | S14, L09 |
| SC-OR-17 | A lower reading arrives after the maximum: (a) 5 min later from a lagging oracle; (b) 40 min later, confirmed by a second reading 6 min after it, following a cashed usage-reset token | (a) The maximum stands; (b) the lower value replaces it and `window_credit` is recorded; an oracle lagging 30 min never lowers the maximum inside 30 min | U, P, S | S01, L10 |

### F2. Window mechanics (`SC-WM`)

| ID       | Setup and oracle inputs                                                                                              | Expected                                                                                                                                                                                    | Layers  | Props    |
| -------- | -------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------- | -------- |
| SC-WM-01 | A decision at exactly `reset_at`, at `reset_at - 1 ms`, at `reset_at + 1 ms`                                         | `reset_at <= now` is closed (MUT-16): at `-1 ms` $T = 1$ ms, at `0` and `+1` the new-window branch                                                                                          | U, P    | S01, S12 |
| SC-WM-02 | All accounts reset at the same instant                                                                               | One checkpoint for the pool; holds recomputed at the event; thundering herd (WL-02) bounded by each account's gate                                                                          | U, S    | L04, S02 |
| SC-WM-03 | Provider mass reset (surprise), 60% of the provider's accounts, 36 h into a 7-day window                             | Holds replanned; life anchors move; zero false overdue (W13)                                                                                                                                | U, S    | L13, L06 |
| SC-WM-04 | A 5-hour window that rolls continuously, no reset instant                                                            | $T = W_5$; return of capacity ignored (conservative); never admits more than the fixed-window equivalent                                                                                    | U, P, S | S01, S02 |
| SC-WM-05 | A rolling weekly window                                                                                              | No checkpoint (base); the horizon anchors to the window's last reset event or, if none, to its start                                                                                        | U, S    | L04, L06 |
| SC-WM-06 | A window shared by two models; holds for both on one account                                                         | Holds add and scale down in proportion to value when over capacity; `reserve_infeasible` for the models cut                                                                                 | U, P    | S11, L04 |
| SC-WM-07 | A per-model window (`weekly/opus`) binds one model; the account-wide window binds the rest                           | Capacity for the model is the minimum of the windows that bind it; the 5-hour gate is account-wide                                                                                          | U       | S11      |
| SC-WM-08 | Counts, percent-only and token units mixed across accounts of the pool                                               | Capacity units normalized by calibration; no calibration means "capacity unknown", the model has no plan                                                                                    | U, S    | L09, S06 |
| SC-WM-09 | The weekly window nearly exhausted (3% left) while the 5-hour window is fresh                                        | The weekly window is not part of the gate; a weekly-limited account is a hard exclusion; at 3% left the overdue test (2% floor) is not met                                                  | U, S    | S05, L06 |
| SC-WM-10 | A banked reset expires in 4 h; trigger confirmed / unconfirmed / unknown                                             | Counts as an arrival only when confirmed; unconfirmed counts 0; expiry removes it from the next plan                                                                                        | U, S    | L04, L13 |
| SC-WM-11 | A daily window (24 h) with the horizon set to 2 days                                                                 | $H = \min(\text{horizon}, W_a) = 24$ h: shipped behavior                                                                                                                                    | U       | L12      |
| SC-WM-12 | A 5-hour window that opens at the first request; account idle for 3 days                                             | Closed window: $T = 5$ h, $R_{\text{eff}} = \hat C_5$ (W16 uses it)                                                                                                                         | U, S    | S01      |
| SC-WM-13 | An observation whose `reset_at` is in the past with no newer reading                                                 | Treated as closed: $R_{\text{eff}} = \hat C_5$ minus units served since; never trusts the old remainder                                                                                     | U       | S01      |
| SC-WM-14 | A reset instant 30 days ahead (clock error) for the 5-hour window                                                    | $T$ clamped to $W_5$                                                                                                                                                                        | U, P    | S01, S12 |
| SC-WM-15 | The provider moves `reset_at` earlier mid-window                                                                     | The newer reading wins; the account counts as having passed a checkpoint; holds replanned                                                                                                   | U, S    | L04      |
| SC-WM-16 | 5-hour and weekly windows both near their ends                                                                       | Admission uses the 5-hour window only; the weekly window feeds pressure; no double use                                                                                                      | U, S    | S10      |
| SC-WM-17 | A `daily` window with 2% left binds below a fresh 5-hour window and a fresh weekly window                            | Once the daily window is `limited` the account is a hard exclusion; before that the 5-hour gate admits (a documented gap, question 32); the reserve capacity $c_a$ uses the daily remainder | U, S    | S05, S06 |
| SC-WM-18 | A plan downgrade in the middle of a 5-hour window: $\hat C_5$ falls from 100 000 to 20 000 u with 3 sessions running | $R_{\text{eff}}$ is recomputed from the new reading; new candidates are denied; no running session moves; no negative remainder                                                             | U, S    | S01, S04 |
| SC-WM-19 | Per-model weekly windows (`weekly/opus` exhausted, `weekly/sonnet` fresh) over one shared 5-hour window              | The account is excluded only for slots that request the exhausted model; the 5-hour gate is unchanged; the map keeps `granted` with a per-model window                                      | U, S    | S05, S11 |
| SC-WM-20 | The provider opens its 5-hour window at the first request, and the admitted launch is that first request             | Until the first reading the closed-window branch applies; units served count once; the first reading replaces the estimate without a jump above the budget                                  | U, S    | S01, S12 |

### F3. Fleet topology (`SC-FT`)

| ID       | Setup and oracle inputs                                                                                   | Expected                                                                                                                                                         | Layers | Props         |
| -------- | --------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------ | ------------- |
| SC-FT-01 | A single account reaches the scarce `orion-max`                                                           | Held only when the forecast demands it; mandatory sessions always reach it; discretionary sessions treat it as a holder                                          | U, S   | S07, S06      |
| SC-FT-02 | Account added mid-window                                                                                  | The pool grows; the floor falls (MR-1); new account gets `new_window_bonus` and its own gate; no running session moves                                           | U, S   | L12, S04      |
| SC-FT-03 | Account removed or disabled mid-window                                                                    | Holds move to the next account in placement order; its live sessions keep running (cache lives with the account) until they end                                  | U, S   | S04, L04, L17 |
| SC-FT-04 | Account credential expires mid-window                                                                     | A hard exclusion for new launches; hold moves; running session handled by the existing expiry path                                                               | U, S   | S05, L04      |
| SC-FT-05 | Plan upgrade grants `orion-max`                                                                           | `plan_tier` change clears a denial; pool grows                                                                                                                   | U      | L12           |
| SC-FT-06 | Plan downgrade removes the model                                                                          | The access map flips to `denied` on the next denial; mid-session switch re-binds inside the pool; stale denial never leaves a launch without an account          | U, S   | S06           |
| SC-FT-07 | Model deprecated, alias renamed                                                                           | Alias table maps; an unresolvable name is its own id and never merged; forecast history of the old id is not applied to the new                                  | U      | S05           |
| SC-FT-08 | One model reachable via two agents                                                                        | One `model_id`, pool spans both agents' accounts; per-agent caps and horizons unchanged                                                                          | U, S   | S11           |
| SC-FT-09 | Reserve larger than total capacity                                                                        | Hold capped at `max-hold-fraction`; `reserve_infeasible` with the unfunded amount (W8)                                                                           | U, P   | S11           |
| SC-FT-10 | Zero forecast but critical access (`min-hold` set / not set)                                              | Held only with the explicit `min-hold`; otherwise no hold                                                                                                        | U      | S11           |
| SC-FT-11 | Negative projected surplus                                                                                | Discretionary sessions treat every holder as last resort; mandatory sessions unaffected (W8)                                                                     | U, S   | S06, S07      |
| SC-FT-12 | Unreachable depletion horizon                                                                             | `horizon_unreachable`; schedule follows $H^{\text{eff}}$ (W11)                                                                                                   | U, S   | L13           |
| SC-FT-13 | An overdue account that fails the 5-hour gate                                                             | Not drawn; reported; another passing account is chosen (W10)                                                                                                     | U, S   | S10           |
| SC-FT-14 | Protected and unprotected accounts of one agent with different horizons                                   | Pressure on the discretionary view; the protected account's hold decays as planned; no double counting                                                           | U, S   | S11, L04      |
| SC-FT-15 | Outside-AH usage drains an account (used_percent moves with no served request)                            | Background drain term $\delta$ enters the gate and the margin; calibration drops those intervals                                                                 | U, S   | S02, S01      |
| SC-FT-16 | Heterogeneous capacity: a 5x seat and a 20x seat                                                          | Gate loads normalized by each $\hat C_5$; a burn that fits one is denied on the other; MR-2 holds                                                                | U, M   | S01, L12      |
| SC-FT-17 | 1 000 accounts, 50 models                                                                                 | Budgets B-1, B-2                                                                                                                                                 | B      | S13           |
| SC-FT-18 | All accounts but one limited                                                                              | The remaining account's gate decides; if it fails, the interactive fail-open picks it with a warning                                                             | U, S   | S06           |
| SC-FT-19 | Account used from a device and the proxy host (two owners)                                                | Each plans with its own demand; claimed per site only; with a `planner-owner` one plans                                                                          | S      | L08, S13      |
| SC-FT-20 | A new tenant with no history                                                                              | Rungs 3 and 4; no plan; cap or default-burn gate                                                                                                                 | U, S   | L09, L14      |
| SC-FT-21 | One provider account is registered in two organizations; organization B burns 40 000 u of its window      | Organization A sees only the movement of `used_percent` as background drain $\delta$; no identity, count or session of B reaches A; each plans on its own inputs | U, M   | S08, S01      |
| SC-FT-22 | A blocked request holds the reservation of the account with the earliest eta, and that account is removed | The reservation is dropped and re-targeted at the next event; nothing waits on the removed account; its live sessions continue                                   | U, S   | L17, L18, L03 |

### F4. Workload (`SC-WL`)

| ID       | Setup and oracle inputs                                                                                                                        | Expected                                                                                                                                                             | Layers | Props         |
| -------- | ---------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------ | ------------- |
| SC-WL-01 | Burst of 50 simultaneous launches on 3 identical fresh accounts, burn 3 000 u/h each                                                           | 15 admitted (5 per account), 35 queued or deferred; W16                                                                                                              | U, S   | S01, L02, L11 |
| SC-WL-02 | Thundering herd after a mass reset (50 queued launches released at the reset)                                                                  | Each account admits to its budget; the rest keep waiting with an eta; no breach (FM-1 family C)                                                                      | S      | S02, L02      |
| SC-WL-03 | A heavy-tailed session spends 10x its estimate                                                                                                 | Live burn replaces the estimate within 30 min; later admissions see it; breach share within family B ceiling                                                         | S      | S02, S03      |
| SC-WL-04 | Estimator biased 0.33x and 0.1x                                                                                                                | FM-1 at 3x and 10x ceilings; monotone; not above cap-only                                                                                                            | S      | S03           |
| SC-WL-05 | Estimator absent (O5 outage)                                                                                                                   | Rung 4 default burn; a fresh account admits exactly $n_{\text{cap}}$ sessions (SEL-T-121); never fails closed                                                        | U, S   | S06, L09      |
| SC-WL-06 | Cold-start estimator (no labels)                                                                                                               | Ladder rungs 4 → 3 → 2 → 1 as labels arrive; coverage in band within 50 sessions (X9)                                                                                | S      | L14           |
| SC-WL-07 | Campaign of 20 near-identical scheduled sessions                                                                                               | Aggregate demand $\approx 2.04$ M (W14); the gate admits per account budget; the campaign finishes without a breach                                                  | U, S   | S02, L02      |
| SC-WL-08 | Interactive and scheduled mixed on one account                                                                                                 | Interactive never queued; scheduled waits per gate; interactive load counts against scheduled admission                                                              | S      | L01, S06      |
| SC-WL-09 | A mandatory scheduled review on `orion-max` collides with discretionary load                                                                   | Mandatory unaffected by the hold; discretionary holders last resort; reachability holds (W8 day 1)                                                                   | S      | S07, S06      |
| SC-WL-10 | Mid-session model switch to a scarce model                                                                                                     | Counts as pinned from then on; re-bind inside the pool if denied; admission applies to the target, fail-open if none passes                                          | U, S   | S04, S06      |
| SC-WL-11 | Crash, restore, fork                                                                                                                           | Restore on the affinity account without admission; fork child via hint, ungated; both join the live set                                                              | U, S   | S05, S04      |
| SC-WL-12 | Wait-out threshold crossing: reset in 14 min vs 16 min                                                                                         | Wait (replay on the same account) vs switch; alternates ranked by stages 1 to 4; the gate applies to the alternates                                                  | U, S   | S04, S06      |
| SC-WL-13 | Phased sessions (working/waiting) whose observed rate is low for 25 min then spikes                                                            | Live burn is `max(observed, (1-w)·hint)`: low observed rate does not release the margin early beyond the blend; breach within family D ceiling                       | S      | S02, L07      |
| SC-WL-14 | Diurnal arrivals, quiet nights                                                                                                                 | Waste bound met by evening drain; no night-time hold overshoot                                                                                                       | S      | L06, L04      |
| SC-WL-15 | A session with zero burn (idle)                                                                                                                | $E = 0$; admitted if $R > 0$; no division by zero                                                                                                                    | U, P   | S12           |
| SC-WL-16 | Hundreds of tiny auxiliary calls (titles, compaction)                                                                                          | Do not create sessions for admission; their burn is background of the session                                                                                        | S      | S09           |
| SC-WL-17 | Regime change: the workload becomes 4x heavier at hour 30                                                                                      | Live burn corrects within 30 min; the estimator re-converges within 100 sessions                                                                                     | S      | L14, S03      |
| SC-WL-18 | Cron ticks at :00 for 20 scheduled tasks                                                                                                       | Serialized per account; jitter-free determinism; bounded queue                                                                                                       | S, B   | L02, S13      |
| SC-WL-19 | A session with an unknown model (no `--model`, no default, no request seen yet)                                                                | Not pinned; access `unknown` is neither exclusion nor supply; burn from the agent's rungs; no hold penalty; pinned only when a request names a scarce model          | U, S   | S06, L09      |
| SC-WL-20 | Sub-agent fan-out: one session goes from 1 to 8 parallel streams within 2 min                                                                  | Its burn rises eightfold; the 10-minute observed rate lags, then corrects; breach within the family D ceiling; X4 compares observed-rate windows of 2, 10 and 30 min | S      | S02, S03      |
| SC-WL-21 | Six `ah agent start` processes on one device begin within the same second                                                                      | Admission and registration are one atomic step per account: the admitted set equals a sequential admission in some order                                             | S, P   | S17, S01      |
| SC-WL-22 | A session re-bound after a limit fault joins an account that is already near its budget                                                        | The candidate is the session with its observed burn and zero spend; alternates are gated; the least-load fail-open applies; the session counts once                  | U, S   | S04, S01      |
| SC-WL-23 | A mandatory scheduled review on `orion-max` arrives while discretionary load saturates the pool                                                | Its wait is no longer than without the load, plus one retry interval                                                                                                 | S      | L16, S07      |
| SC-WL-24 | An automated request tries to start ahead of a blocked mandatory scheduled request, then ahead of a blocked scheduled request of its own class | Allowed up to 10 times in each case (backfill across classes, OD-12), after which the blocked request reserves                                                       | U, S   | L16, L02      |
| SC-WL-25 | An automated request is 5 h old while new scheduled requests keep arriving                                                                     | The scheduled ones go first by class; the automated one is never dropped and launches by `max-total-deferral` at the latest                                          | S      | L01, L02      |
| SC-WL-26 | 1 001 requests wait with `queue-max-depth = 1000`                                                                                              | The 1 001st is handed back as `deferred` with its eta; the waiting set stays at 1 000                                                                                | U, S   | S15, L01      |
| SC-WL-27 | A 40-hour session spans eight 5-hour windows                                                                                                   | Spent units are lifetime units; the projection is capped by $b\,T$; state per window does not accumulate; the 1.5 rule applies; no overflow                          | U, S   | S12, S15      |

### F5. Failure modes (`SC-FM`)

| ID       | Setup and oracle inputs                                                                                                                                     | Expected                                                                                                                                                                                       | Layers | Props         |
| -------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------ | ------------- |
| SC-FM-01 | Provider outage: all calls 429 or 5xx for 20 min                                                                                                            | Readings stop (stale); gate `Unavailable` after max age; no launch refused; recovery within 60 s of the first fresh reading                                                                    | S      | S06, L10, L01 |
| SC-FM-02 | Observed model denial on an account                                                                                                                         | Excluded for the model while another candidate remains; otherwise ignored with `model_access_unknown`                                                                                          | U, S   | S06           |
| SC-FM-03 | Daemon database unavailable (limits store, session registry)                                                                                                | A launch that would choose among several accounts fails with the error naming the database and its repair (DBISO-AREQ7); the gate does not mask or invent it; a single-account launch proceeds | U      | S06           |
| SC-FM-04 | Plan stale / missing / corrupt                                                                                                                              | Honored until validity plus 6 h, then ignored (current `Auto`), audit `reserve_plan_stale`; admission unaffected                                                                               | U, S   | S14, L09      |
| SC-FM-05 | The proxy cannot reach the plan owner                                                                                                                       | Plan from its own database or none; admission from its limit book; parity claim per site                                                                                                       | S, D   | L09, S13      |
| SC-FM-06 | Two devices select concurrently from the same snapshot                                                                                                      | Overshoot of the floor at most $m$; at the proxy serialization makes the gate exact; at two sites the 5-hour budget is respected as in SC-SP-11 (W21)                                          | S      | S01, S02      |
| SC-FM-07 | Split-brain plans (two owners, different epochs)                                                                                                            | The higher `(term, epoch)` from the declared owner wins; absent a declared owner each site uses its own; no site merges holds of two owners                                                    | U, S   | L08, S14, S16 |
| SC-FM-08 | Planner owner absent for 3 h                                                                                                                                | Plans expire gracefully; holds decay by their path; then current `Auto`; no permanent hold                                                                                                     | S      | L04, L10      |
| SC-FM-09 | `burn_model` artifact corrupt or version mismatch                                                                                                           | Rungs 2 to 4; audit note; never panics                                                                                                                                                         | U, F   | S12, L09      |
| SC-FM-10 | Gate-state row corrupt or from the future                                                                                                                   | Treated as absent (open)                                                                                                                                                                       | U      | S14           |
| SC-FM-11 | Proxy restart: limit book empty                                                                                                                             | Gate `Unavailable` until the first response refreshes the book; cap meanwhile; live load rebuilt from capture sessions                                                                         | S      | L10, S06      |
| SC-FM-12 | Clock steps back 90 s                                                                                                                                       | Readings may look future-dated: clamped; no negative durations; nothing admits more than before                                                                                                | U, S   | S12, S14      |
| SC-FM-13 | Partial plan write (truncated JSON)                                                                                                                         | Unparsable, ignored as missing                                                                                                                                                                 | U, F   | S14           |
| SC-FM-14 | Estimator trained on labels with the unit calibration later corrected                                                                                       | Labels hold raw tokens and requests, so conversion is redone; no retraining needed                                                                                                             | U      | L14           |
| SC-FM-15 | Plan ABA: owner X (term 3, epoch 90) is partitioned; owner Y takes over (term 4, epoch 1); a delayed plan of X (term 3, epoch 91) arrives after Y's epoch 2 | The delayed plan is ignored; the holds of X and Y are never merged; the site applies Y's                                                                                                       | U, S   | S16, L08      |
| SC-FM-16 | Partial outage: `orion-max` answers 5xx through `agy:a1` for 20 min while other models are served                                                           | Not a model-not-available fault: no access change and no denial recorded; health back-off only; the reserve is unchanged                                                                       | U, S   | S05, S06      |
| SC-FM-17 | The `planner-owner` is removed for good and a new one is named                                                                                              | The new owner starts a higher term; sites run on their last plan, then the current `Auto`, until it arrives; no permanent hold                                                                 | S      | S16, L04, L10 |

### F6. Policy overlaps (`SC-PO`)

| ID       | Setup and oracle inputs                                                 | Expected                                                                                                       | Layers | Props    |
| -------- | ----------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------- | ------ | -------- |
| SC-PO-01 | Named `--account` that is a holder and fails the gate                   | Launches on it with the warning and an alternative offered; never refused; counted in the forced share         | U, S   | S05, S10 |
| SC-PO-02 | Repository policy permits one account and it fails the gate             | Interactive: that account with warning; scheduled: waits (cannot move); never widened                          | U, S   | S05, L01 |
| SC-PO-03 | The permitted accounts are all holders                                  | `ReserveBreached` on the best; policy intact                                                                   | U      | S05, S06 |
| SC-PO-04 | Policy permits no account                                               | Existing `disjoint-repository-llm-policy`; not masked by the gate                                              | U      | S05      |
| SC-PO-05 | Two tenants share a proxy; tenant B at its limit                        | Tenant A's decisions and loads unchanged (MR-8)                                                                | M, S   | S08      |
| SC-PO-06 | Persisted session policy narrows a continuation                         | Never widens; admission inside the narrowed set                                                                | U      | S05      |
| SC-PO-07 | `preferred-accounts` tier and `default-accounts` tier vs the gate       | The tiers rank after the gate; a preferred account that fails is skipped                                       | U      | S10, S05 |
| SC-PO-08 | Policy-class plans for two classes                                      | Each session uses its class's plan; holds restricted to permitted accounts                                     | U, S   | S05, S11 |
| SC-PO-09 | The only permitted account is encrypted and unpresentable               | Set aside as today; selection repeats; the gate sees the rest                                                  | U      | S06      |
| SC-PO-10 | Affinity binding to an account that now fails the gate                  | Bound without admission; joins the live set; the next launch sees the load                                     | U, S   | S05, S04 |
| SC-PO-11 | A fork child's `associated_account` hint names an account removed since | The hint is ignored (not servable); scored selection inside the policy; no error                               | U      | S05, S06 |
| SC-PO-12 | A crash-restored session whose affinity account is limited              | Follows the wait-out and switch rule of RAR-AREQ8; the alternates are gated; never launched outside its policy | U, S   | S04, S05 |

### F7. Adversarial and hostile inputs (`SC-AD`)

| ID       | Setup and oracle inputs                                                                                                                          | Expected                                                                                                                                                             | Layers | Props         |
| -------- | ------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------ | ------------- |
| SC-AD-01 | A fabricated reading says 99% used to starve an account                                                                                          | Effect limited to that account and to `telemetry-max-age` unless re-sent; a source that sends it repeatedly is rate-limited; other accounts unchanged                | F, S   | S09           |
| SC-AD-02 | A fabricated reading says 5% used to hoard an account                                                                                            | Admits at most until the live-burn correction and a real 429; breach counted as hostile; no other account affected; never above the ceiling of `concurrency-ceiling` | F, S   | S09, S01, S02 |
| SC-AD-03 | A device sends `burn_hint = 0`                                                                                                                   | Clamped at one fifth of the proxy's 0.9 burn for the stratum; replaced by live burn after 30 min                                                                     | U, F   | S09           |
| SC-AD-04 | A flood of hints and openings                                                                                                                    | Bounded body (64 KiB) and per-device rate; no state growth beyond the live set                                                                                       | F, B   | S09, S12      |
| SC-AD-05 | `NaN`, `inf`, negatives, strings in numeric fields                                                                                               | The reading is unusable, not clamped; gate `Unavailable`                                                                                                             | F, P   | S12           |
| SC-AD-06 | An observation for an account of another tenant                                                                                                  | Dropped                                                                                                                                                              | F, M   | S08, S05      |
| SC-AD-07 | Observations with huge counts to inflate a model's demand forecast                                                                               | Winsorized at the pooled p99; the floor is capped at `max-hold-fraction`                                                                                             | F, S   | S09, S11      |
| SC-AD-08 | Sybil sessions inflate a stratum's labels                                                                                                        | One label moves a prediction by at most the bounded step; coverage converges back                                                                                    | S      | S09, L14      |
| SC-AD-09 | A replayed old plan (lower epoch, or lower term with a higher epoch)                                                                             | Ignored                                                                                                                                                              | U      | S14, S16      |
| SC-AD-10 | A plan with holds above capacity                                                                                                                 | Capped at capacity and `max-hold-fraction`                                                                                                                           | U, F   | S11           |
| SC-AD-11 | Description words crafted to push the burn estimate low                                                                                          | Bounded by the hint clamp and the 30-minute live correction; breach share under attack within the 3x ceiling                                                         | S      | S09, S03      |
| SC-AD-12 | Canary strings in every content field                                                                                                            | Absent from decisions, logs, audit events, stored rows (`SEL-T-909`)                                                                                                 | P      | S08           |
| SC-AD-13 | An organization repeats a pathological task 500 times (labels near zero), then runs a heavy task whose words collide with it in the same buckets | Each label moves a prediction by at most the bounded step; the collision bias is bounded; coverage returns within 100 sessions                                       | S      | S09, L14      |

### F8. Numeric degeneracies (`SC-ND`)

| ID       | Setup and oracle inputs                                      | Expected                                                                                                                                                        | Layers | Props    |
| -------- | ------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------ | -------- |
| SC-ND-01 | `NaN`, `±inf` percent, remaining or limit                    | Reading unusable; `Unavailable`; no NaN out                                                                                                                     | U, P   | S12      |
| SC-ND-02 | Zero capacity ($\hat C_5 = 0$)                               | $L = +\infty$; deny; interactive fail-open picks least harm                                                                                                     | U      | S12, S06 |
| SC-ND-03 | Negative remaining                                           | Unusable reading, not clamped to 0                                                                                                                              | U      | S12      |
| SC-ND-04 | $R_{\text{eff}} = 0$, $T = 0$, burn 0, $H = 0$               | Defined results: deny; admit with $E = 0$ only if $R > 0$; $H$ below 1 min treated as the window; no division by zero                                           | U, P   | S12      |
| SC-ND-05 | Unit sums near $2^{63}$                                      | Saturating arithmetic; deny                                                                                                                                     | U, P   | S12      |
| SC-ND-06 | $L = 1 \pm 10^{-12}$                                         | Admitted at $+10^{-9}$ tolerance, denied beyond; `f32` inputs behave as `f64` of the same value                                                                 | U, P   | S01      |
| SC-ND-07 | Window of 1 s and of $10^{9}$ s                              | Defined; no overflow; pressure clamps                                                                                                                           | U, P   | S12      |
| SC-ND-08 | Clock at the epoch and at $2^{62}$ ms                        | Defined; no negative age                                                                                                                                        | U, P   | S12      |
| SC-ND-09 | Reset before observation, observation after now              | Handled by hygiene rules                                                                                                                                        | U, P   | S12, S14 |
| SC-ND-10 | `limit_value = 0` with `remaining > 0`                       | Counts rejected; percent fallback or unknown                                                                                                                    | U      | S12      |
| SC-ND-11 | Percent above 100 or below 0                                 | 100 → read as 100; below 0 → unusable                                                                                                                           | U      | S12      |
| SC-ND-12 | Burn 0.9-quantile below the median                           | Lifted to the median                                                                                                                                            | U, P   | L14      |
| SC-ND-13 | Total below spent                                            | $\max(0, S - s)$ and the 1.5 rule; no negative $E$                                                                                                              | U, P   | S12      |
| SC-ND-14 | $10^{6}$ live sessions on one account                        | Linear time, bounded memory                                                                                                                                     | B      | S12      |
| SC-ND-15 | Seconds versus milliseconds mix-up in a timestamp            | Detected by range check (a timestamp before 2000 or after 2200 is unusable)                                                                                     | U, F   | S12      |
| SC-ND-16 | `window_seconds = 0`, or `reset_at` equal to `observed_at`   | The reading is a closed window (`reset_at <= now`); the pressure term is neutral when the window length is not positive; the limits store rejects a zero length | U, P   | S12      |
| SC-ND-17 | Unit counts near $10^{9}$ per request over a 40-hour session | Saturating arithmetic; deny, never wrap                                                                                                                         | U, P   | S12      |

### F9. Estimator (`SC-ES`)

| ID       | Setup and oracle inputs                                          | Expected                                                                                      | Layers  | Props    |
| -------- | ---------------------------------------------------------------- | --------------------------------------------------------------------------------------------- | ------- | -------- |
| SC-ES-01 | No data at all                                                   | Rung 4 if the agent is known, else none → cap                                                 | U       | S06      |
| SC-ES-02 | 9, 10, 29, 30 labeled sessions                                   | Rung 2 from 10, rung 1 from 30 blended $n/(n+20)$                                             | U       | L14      |
| SC-ES-03 | Empty and 100 000-character descriptions                         | Empty: categorical only; long: truncated at 256 tokens; time bounded                          | U, F, B | S12      |
| SC-ES-04 | Unicode and mixed-script descriptions                            | Hashing deterministic; no panic                                                               | U, F    | S12      |
| SC-ES-05 | Two descriptions differing by one word                           | Predictions differ smoothly (bounded)                                                         | P       | L14      |
| SC-ES-06 | Hash collisions at $2^{15}$ buckets with a 5 000-word vocabulary | Signed hashing keeps the bias small; coverage within the band (X1 records the collision rate) | S       | L14      |
| SC-ES-07 | New project (unseen class)                                       | Falls to the agent stratum; no error                                                          | U       | L09      |
| SC-ES-08 | Model rename mid-history                                         | New id gets rung 3 until labels arrive                                                        | U       | L09      |
| SC-ES-09 | Killed sessions (censored totals)                                | Update the 0.9 heads only when spend exceeds the prediction                                   | U, P    | L14      |
| SC-ES-10 | Label noise 30%                                                  | Coverage remains within $\pm 0.07$ of 0.9 (looser band documented)                            | S       | L14, S03 |
| SC-ES-11 | Identical task repeated 200 times                                | Prediction converges to the realized quantile; weights bounded                                | S       | L14      |
| SC-ES-12 | The total is unpredictable (noise dominates)                     | Total head coverage in band, skill about 0, burn head unaffected                              | S       | L14      |
| SC-ES-13 | Learning-rate extremes and the first label of a huge value       | Bounded step (AdaGrad); prediction moves by at most the bound                                 | P       | S09, L14 |

### F10. Horizon, pace and resets (`SC-PH`)

| ID       | Setup and oracle inputs                                                                                              | Expected                                                                                                                            | Layers | Props    |
| -------- | -------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------- | ------ | -------- |
| SC-PH-01 | Per-account horizon override (2 d and 4 d)                                                                           | Each follows its own $H^{\text{eff}}$                                                                                               | U, S   | L06      |
| SC-PH-02 | Horizon longer than the window                                                                                       | Equals the window; shipped pressure                                                                                                 | U      | L12      |
| SC-PH-03 | The limit allows the horizon exactly (816 000 u)                                                                     | $H^{\text{eff}} = H$; no `horizon_unreachable`                                                                                      | U      | L13      |
| SC-PH-04 | Weekly limit above the physical maximum (3 000 000 u)                                                                | `cannot_deplete_before_reset`, $\text{max\_depletable\_fraction} = 0.952$ (W11)                                                     | U, S   | L13      |
| SC-PH-05 | Overdue with the gate failing, then passing                                                                          | Boost only among admitted (W10)                                                                                                     | U, S   | S10      |
| SC-PH-06 | Sustained overdue for 12 h with duty factor 0.6                                                                      | `horizon_too_aggressive` with the suggested horizon $\lceil \hat L/(0.6\lambda_5) \rceil$ to half a day; no stronger chase          | U, S   | L13      |
| SC-PH-07 | Pace feedback on a steady trace (behind accounts get priority, ahead lose it)                                        | No oscillation faster than the 6 h smoothing; fairness at least 0.98                                                                | S      | L11, L07 |
| SC-PH-08 | Zero consumption for 3 days (idle account)                                                                           | $\pi \to 0$: pace at most $+2 W_{\text{pace}}$; no division by zero                                                                 | U, P   | S12      |
| SC-PH-09 | Banked token confirmed, expiring in 36 h                                                                             | Second life with own anchor; concentrate-to-unlock composes by score; neither passes the gate                                       | U, S   | S10, L06 |
| SC-PH-10 | Announced provider-wide reset in 20 h                                                                                | Deadlines capped at the reset; a token worth less than its forfeit is not cashed                                                    | U, S   | L06      |
| SC-PH-11 | Unannounced mass reset                                                                                               | Event detection (two or more accounts, half the provider's, 10 min); anchors move; pace averages restart (W13)                      | U, S   | L13, L04 |
| SC-PH-12 | Operator edits the horizon from 2 d to 4 d mid-window                                                                | Deadline moves once; no flap; pressure continuous                                                                                   | U, S   | L07      |
| SC-PH-13 | Protected account (hold 210 of 300) vs unprotected                                                                   | Pressure on $(c-h)/\hat L$; no overdue boost once the discretionary remainder is under 2%                                           | U      | S11      |
| SC-PH-14 | The operator toggles `mode` between off, advise and enforce and sets and releases a manual hold 100 times in an hour | A change applies at the next run or event; hold transitions stay within FM-6; every change is audited and the audit rate is bounded | U, S   | L07, L08 |
| SC-PH-15 | A provider's weekly reset moves by exactly 1 h (a daylight-saving change) and by 30 min                              | Not an off-schedule reset (the threshold is 2 h): no anchor move; a shift of 2 h plus 1 ms is one                                   | U      | L13, L04 |
| SC-PH-16 | An account becomes overdue with enough work available and a passing gate                                             | Depleted within 1.5 times the optimum's time plus 1 h                                                                               | S      | L05, S10 |
| SC-PH-17 | One account resets early on its own (not a mass reset)                                                               | Its anchor moves to the event; no false overdue; its hold is replanned                                                              | U, S   | L13, L04 |

### F11. Capacity-balance advisor (`SC-AV`)

| ID       | Setup and oracle inputs                                                          | Expected                                                       | Layers | Props    |
| -------- | -------------------------------------------------------------------------------- | -------------------------------------------------------------- | ------ | -------- |
| SC-AV-01 | 5 accounts, $W_{\text{5h}} = 28$ min per account-day, $W_{\text{res}} = 3$ (W15) | "Accounts short"                                               | U, S   | L15      |
| SC-AV-02 | $W_{\text{5h}} = 2$, $W_{\text{res}} = 35$, gate load low                        | "Hosts short"                                                  | U, S   | L15      |
| SC-AV-03 | Both above threshold                                                             | "Both short"                                                   | U      | L15      |
| SC-AV-04 | $u = 0.31$, $w = 0.30$, nothing waited, two windows                              | "Excess quota"                                                 | U, S   | L15      |
| SC-AV-05 | Two days of signals                                                              | "Insufficient data", no recommendation                         | U      | L15      |
| SC-AV-06 | `FleetLoadSnapshot` absent                                                       | Quota-side signals only, no host diagnosis                     | U      | L15, S06 |
| SC-AV-07 | Signals oscillate around a threshold                                             | Deadband: no flip                                              | U, P   | L15      |
| SC-AV-08 | Remove-account lever would leave a scarce pool infeasible                        | Refused with the reason                                        | U      | S11      |
| SC-AV-09 | Add-account vs raise-CPU with operator prices                                    | Lowest cost per unit of removed wait; replay agrees within 20% | S      | L15      |
| SC-AV-10 | Estimated effect within replay noise                                             | No recommendation                                              | U      | L15      |

### F12. Site parity, concurrency, queue (`SC-SP`)

| ID       | Setup and oracle inputs                                                                                                          | Expected                                                                                                                                                                                                                                              | Layers | Props    |
| -------- | -------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------ | -------- |
| SC-SP-01 | The parity fixture of 12 accounts, mixed limits, 3 holders, 20 live sessions                                                     | Same ranking, admission outcome and reason kind at both sites                                                                                                                                                                                         | D      | S13      |
| SC-SP-02 | Proxy `409 remote_proxy_admission_deferred` and the device's retry                                                               | Retry at `retry_after_ms`; `deferral_age_ms` carried; override after the bound                                                                                                                                                                        | S      | L01      |
| SC-SP-03 | Device hint vs proxy estimate disagree by 8x                                                                                     | Proxy uses the larger of the clamped hint and its own lower bound (one fifth of its 0.9 burn)                                                                                                                                                         | U      | S09      |
| SC-SP-04 | 12 sessions, 3 accounts, cap 4, then a 13th (existing proxy test)                                                                | Four each; the 13th takes the load fallback; the gate is unavailable in that test                                                                                                                                                                     | S      | S06      |
| SC-SP-05 | Queue with a large blocked request and 40 small ones                                                                             | Backfill at most 10 times past it, then it reserves (SEL-T-621)                                                                                                                                                                                       | S      | L02, L03 |
| SC-SP-06 | A request larger than any idle account's budget                                                                                  | Tested with $E_c$ clamped; waits for an idle account; does not block others                                                                                                                                                                           | U, S   | L03      |
| SC-SP-07 | Interactive launch while 10 scheduled waits are queued                                                                           | Interactive immediate; counts in the live set                                                                                                                                                                                                         | S      | L01      |
| SC-SP-08 | `max-total-deferral` reached                                                                                                     | Override on the lowest-load account with the audit event                                                                                                                                                                                              | U, S   | L01      |
| SC-SP-09 | An idle account whose closed row was set by an earlier denial, and a request larger than any budget                              | The idle account is open: the request is tested with $E_c$ clamped and admitted; no lock-out                                                                                                                                                          | U      | L03, L18 |
| SC-SP-10 | A closed account whose window resets; another whose last session ends                                                            | The closed row clears in both cases; the next candidate is tested at $\theta = 1$                                                                                                                                                                     | U      | L07, L18 |
| SC-SP-11 | Two proxy hosts (or a device and a host) hold the same account's credential and select on the same reading, with a burst at each | Sites that see each other: the gate subtracts $(n_{\text{sel}}-1)\hat E_{0.9}$ and the overshoot is at most one candidate per other site; sites that cannot: each tests against $1/n_{\text{sel}}$ of the budget and the total never exceeds it (W21) | U, S   | S01, S02 |
| SC-SP-12 | The device's opening times out after the proxy bound the session; the device retries with the same AH session id                 | The same account, one live session, no second admission                                                                                                                                                                                               | U, S   | S17, S04 |
| SC-SP-13 | An old proxy host (rejects unknown fields) with a new device; a new proxy with an old device                                     | The device sends no added field without the advertisement; the new proxy uses defaults for absent fields                                                                                                                                              | D, U   | L09, S13 |
| SC-SP-14 | A non-interactive opening is denied by the gate at the proxy                                                                     | `409 remote_proxy_admission_deferred`, sent only because `launch_class` is not `interactive`; an old device never receives one                                                                                                                        | U      | S06, S13 |

### F13. Time, clocks and calendars (`SC-TM`)

| ID       | Setup and oracle inputs                                                                           | Expected                                                                                                                                            | Layers | Props    |
| -------- | ------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- | ------ | -------- |
| SC-TM-01 | VM resume: the clock jumps forward 6 h while sessions are open                                    | Every reading is older than the max age: the gate is `Unavailable` and the cap applies; closed rows older than 10 min are open; nothing stays stuck | U, S   | S14, L10 |
| SC-TM-02 | Leap second: two events with the same timestamp, or a repeated second                             | Events order by sequence number; a duration of zero is defined; no division by zero                                                                 | U, P   | S12, S13 |
| SC-TM-03 | Two sites with a skew of 3 min and of 30 min                                                      | Within 3 min the decisions agree; at 30 min the skewed site never admits more than an exact-clock site; readings dated ahead are clamped or dropped | D, S   | S13, S01 |
| SC-TM-04 | A 2-day horizon across a daylight-saving change (a 23 h or 25 h day)                              | The horizon is 48 elapsed hours; the deadline is $\tau + 48$ h in epoch time, not two calendar days                                                 | U      | L13, L06 |
| SC-TM-05 | A weekly window that resets at local midnight, so its length alternates between 167 h and 169 h   | `window_seconds` as reported is used; pressure is continuous across the change; no false off-schedule reset                                         | U, S   | L13, S12 |
| SC-TM-06 | The weekly reset falls exactly at `now`, one ms before, one ms after                              | The deadline equals now: not overdue at equality; the new life starts after; $\text{tf}$ is clamped to $\epsilon$; no division by zero              | U, P   | S12, L13 |
| SC-TM-07 | A scheduled task at a local time that does not exist (spring forward) or occurs twice (fall back) | Placed once, at a defined UTC instant; never twice, never skipped                                                                                   | U      | S12, L01 |

<a id="sel-entitlement"></a>

## Entitlement gating (`MAS-AREQ6`)

_Serves:_ [MAS-AREQ6](Credentials-Management.md#mas-areq6), the invariants `MAS-INV16`..`MAS-INV21`
and the design elements `E21`..`E24` of
[Entitlement gating](Credentials-Management.md#mas-entitlement); the experiments `X11` and `X12`.
`MAS-AREQ6` was added after the five requirements above and is reported separately; this section
adds to the strategy without changing a property, scenario, test or threshold already in it, and
all of its ids continue the existing ranges. It uses the same simulator, the same fakes and the
same mutation gate. Fixtures: accounts `cx-free` (plan label `free`), `cx-plus`, `cx-pro` and
`cx-team`, all `openai-chatgpt` rotating logins for the agent `codex`; the invented models
`orion-mini` (granted to `plus` and `pro`) and `orion-max` (granted to `pro` only); $A$ = 24 h,
$G$ = 48 h, re-read 6 h, so the detection bound $D$ = 6 h; the catalog is the fixture of the
design. Every value is invented.

**Properties.** Derived from `MAS-AREQ6` and checkable on any implementation. Layers and codes are
those of [Conventions](#sel-conventions).

| ID          | Property                                                                                                                                                                                                                                                                                                                                                                                | Serves            | Layers  |
| ----------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------- | ------- |
| `SEL-P-S18` | **Entitlement soundness.** In every trace, no Agent Harbor-placed selection is of an account whose entitlement, as a signal reports it, lacked the need for longer than $D$; selections inside $D$ after a change are counted as `entitlement_lag`. An `unknown` account is chosen only by an operator confirmation, a naming, or an interactive launch with no terminal, each audited. | AREQ6             | P, S    |
| `SEL-P-S19` | **Entitlement only narrows.** The candidate set with gating is a subset of the set without it, for any score, hold, weight, bench input or device observation; no input adds a `not_entitled` or required-`unknown` account.                                                                                                                                                            | AREQ6, AREQ4      | P, F, S |
| `SEL-P-S20` | **Fail closed with a way through.** An automated launch is never placed on a required-`unknown` account; an interactive launch always gets an account, the listing, or the exit status `no_entitled_account`; `--account NAME` always proceeds.                                                                                                                                         | AREQ6, AREQ4      | P, S    |
| `SEL-P-S21` | **Staleness is monotone and exact.** The state is a pure function of fact, catalog, need and clock; with no new reading, age only moves `entitled` to `entitled_last_known` to `unknown`; the boundaries at $A$ and $A+G$ are exact (equality stays in the earlier state); `as_of` is never replaced by `read_at`.                                                                      | AREQ6             | U, P    |
| `SEL-P-S22` | **Every exclusion is explained, equally at both sites, and leaks nothing.** One reason of the vocabulary per exclusion, the same kind at the local and proxy sites; a canary placed in the token, claim object and identifiers never reaches a decision, log, row, metric label, audit event or answer; only a label that passes the label check is stored.                             | AREQ6, CON1, CON2 | P, D, F |
| `SEL-P-S23` | **A plan change moves no running session.** The event sequence of an entitlement change, by itself, never re-binds a bound session; a re-bind follows only a provider denial, an operator action or the affinity rule.                                                                                                                                                                  | AREQ6, CON5       | S, P    |
| `SEL-P-S24` | **Supply counts entitled accounts only.** Pools, floors and holds contain only `entitled` or `entitled_last_known` accounts for the model; after a downgrade no hold or pool entry on the lost model remains after the next plan run, and `reserve_infeasible` with `supply_lost_entitlement` is raised when supply falls below the floor.                                              | AREQ6, AREQ1      | U, S    |
| `SEL-P-L19` | **Adaptation within the detection bound.** After a signal reflects a downgrade or an upgrade, the account's eligibility changes within $D$ (at once on a token refresh or an entitlement-class denial), with no directive, and an excluded account is re-read as often as a selected one.                                                                                               | AREQ6             | S       |
| `SEL-P-L20` | **Escalation terminates.** An interactive launch whose candidates are all excluded is answered at once; an automated one is `Deferred` with a finite eta no later than the next re-read; testing again at the eta with a new reading admits it or re-targets it (no circular wait, as `SEL-P-L18`).                                                                                     | AREQ6, AREQ4      | S, U    |

**Entitlement oracle (`O11`).** An addition to the [oracle model](#sel-oracles), alongside the
provider emulator `O9` whose events gain `plan upgrade` and `plan flap` next to `plan downgrade`.

| ID  | Oracle                    | Truth it reports                                                                                                                             | Fault parameters                                                                                                                                                                                                                                                                                 |
| --- | ------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| O11 | Entitlement-signal oracle | Per account and source (`id_token_claim`, `oauth_credential`, `usage_body`, `tier_endpoint`, `model_listing`) the plan label and its `as_of` | `lag` (the signal reflects the true plan this long after a change), `absent`, `unreadable`, `frozen` (as_of stops advancing), `malformed` (label fails the check), `contradict`, `forged` (claims a richer plan), `future` (as_of ahead of the clock), `catalog_gap` (a label the catalog lacks) |

The pairwise factor "O11 signal" has levels: exact; lag 3 h; lag 12 h; lag of days (an id-token
claim of a login that is rarely refreshed; the access-token lifetime that bounds it is unknown,
[research C1](Credentials-Management.md#mas-research)); absent; unreadable; frozen 72 h; contradict;
forged. The oracle reports every source of one account with its own `as_of` and its own lag, so
two sources of one account can differ. It joins the covering array of [Oracle model](#sel-oracles) as a twelfth
factor, and `entitlement` scenarios run the full set of levels.

**Fleet metrics for entitlement.** Ceilings, like the others, are first guesses for the
experiments `X11` and `X12`.

| ID    | Metric                                           | Definition                                                                                                                                   | Ceiling or floor                                       |
| ----- | ------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------ |
| FM-15 | Wrong-inclusion count                            | Placed selections of an account not entitled to the need for more than $D$ after the signal reflected it                                     | 0; selections inside $D$ reported as `entitlement_lag` |
| FM-16 | Unnecessary-exclusion share                      | Launches where an entitled account was excluded by state (`unknown`, last-known, stale) and not replaced, over launches                      | At most 1%                                             |
| FM-17 | Adaptation time                                  | From the signal reflecting a plan change to the eligibility change, per provider                                                             | At most $D$; 0 for a refresh or a denial               |
| FM-18 | Silent picks and unanswered interactive launches | Selections of a `not_entitled` or required-`unknown` account without a confirmation, naming or audit; interactive launches without an answer | 0 and 0                                                |

<a id="sel-entitlement-scenarios"></a>

**F14. Entitlement (`SC-EN`).** Setup and oracle inputs, the expected decision, the layers and
the properties; the families of [Scenario catalog](#sel-scenarios) apply.

| ID       | Setup and oracle inputs                                                                                                                                             | Expected                                                                                                                                                                                                                                                                            | Layers  | Props         |
| -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------- | ------------- |
| SC-EN-01 | Four accounts, `cx-free` among them; no directive of any kind; 200 automated and 50 interactive launches                                                            | `cx-free` is never selected, and status shows `entitlement_plan_lacks_agent [free, codex]` for it; the retired hand-written directive is unnecessary                                                                                                                                | S, U    | S18, S22      |
| SC-EN-02 | `cx-plus` is downgraded to `free` at $t_0$; the id-token claim reflects it at $t_0$ + 3 h (next refresh); a session runs on it throughout                           | Selections before $t_0$ + 3 h may choose it (`entitlement_lag`); none after; the running session continues; a provider denial re-binds it among entitled accounts                                                                                                                   | S       | S18, S23, L19 |
| SC-EN-03 | `cx-free` is upgraded to `plus`; the claim reflects it after the next refresh; no directive                                                                         | Eligible at the next selection after the reading; `orion-mini` access rows written; counts as supply from the next plan run                                                                                                                                                         | S       | L19, S24      |
| SC-EN-04 | `cx-pro` last read 20 h, 30 h, 72 h and 72 h + 1 ms ago, with the re-read failing (credential unreadable)                                                           | `entitled`; `entitled_last_known` (ranked after fresh ones); `entitled_last_known`; `unknown(stale)`; equality stays in the earlier state                                                                                                                                           | U, P    | S21           |
| SC-EN-05 | `cx-team` has no readable label (`unreadable`); `cx-pro` entitled and fresh                                                                                         | Automated and interactive launches choose `cx-pro`; `cx-team` is excluded with `entitlement_unknown_unreadable`                                                                                                                                                                     | U, S    | S19, S20      |
| SC-EN-06 | Only `unknown` accounts remain: (a) an automated launch, (b) an interactive launch at a terminal, (c) an interactive launch with no terminal                        | (a) `Deferred(entitlement_unknown)` with the next re-read as eta, reported past `max-total-deferral`; (b) the listing and a confirmation; (c) the best last-known account with a warning and an audit event                                                                         | U, S    | S20, L20      |
| SC-EN-07 | Only `cx-free` remains (known `not_entitled`): an interactive launch at a terminal, with no terminal, then with `--account cx-free`                                 | The listing with the offers; exit status `no_entitled_account`; `--account` proceeds with `entitlement_override`, counted as forced                                                                                                                                                 | U       | S20, L20      |
| SC-EN-08 | The same 8-account fixture at the local launcher and at a gating proxy host, with a device that sends `model`                                                       | Same candidates, same reason kinds in the same order; `selection_excluded` equals the local list                                                                                                                                                                                    | D       | S22           |
| SC-EN-09 | A proxy host that does not advertise `entitlement`, and an old device with a new host                                                                               | The device sends no added field; status says gating is not available at that host; an old device is answered with the best last-known `unknown` account and a warning, or with `remote_proxy_no_account` and the explanation when only `not_entitled` remain                        | D, U    | S20, S22      |
| SC-EN-10 | Label `ultra-x` that the catalog does not list                                                                                                                      | `unknown(plan_unlisted)`, never `entitled`; after a catalog data update that lists it, the account is classified with no code change                                                                                                                                                | U       | S18, S21      |
| SC-EN-11 | `orion-max` is reachable only through `cx-pro` and `cx-pro2`; `cx-pro` is downgraded to `plus`                                                                      | The pool of `orion-max` falls to one account; the hold on `cx-pro` for `orion-max` is released; the floor is re-placed; `reserve_infeasible(supply_lost_entitlement)` if supply is below it; the upgrade restores the supply after a fresh reading                                  | S       | S24, L19      |
| SC-EN-12 | The id token says `plus` (as_of 10:00) and the usage body says `free` (as_of 10:03)                                                                                 | Within 5 minutes the more restrictive wins, `entitlement_contradiction`; at 10:20 the newer reading decides alone                                                                                                                                                                   | U, P    | S21, S22      |
| SC-EN-13 | A `forged` claim says `pro` for `cx-free`; the provider then denies `orion-max`                                                                                     | The denial makes it `not_entitled` (source `observed_denial`) until a reading with a later `as_of`; a device's observation cannot add an account to the policy-permitted set                                                                                                        | S, F    | S19, S22      |
| SC-EN-14 | A named account `cx-free` for a `codex` launch                                                                                                                      | Proceeds with a warning and `entitlement_override`; counted as forced; not silent                                                                                                                                                                                                   | U       | S20           |
| SC-EN-15 | A session bound to `cx-plus` by affinity; `cx-plus` is downgraded; the session is resumed                                                                           | The binding is not honored as a preference; the runtime-switch path re-binds with the reason shown (confirmation at a terminal); no other session moves                                                                                                                             | S       | S23, L19      |
| SC-EN-16 | An API-key account (`requires_known = false`) and an agy login (no signal), with gating `enforce`                                                                   | `not_gated`; selection equals the selection without the gating code (differential)                                                                                                                                                                                                  | D, U    | S19           |
| SC-EN-17 | The catalog overlay is invalid                                                                                                                                      | Ignored with an alert; the embedded catalog decides; no launch is stranded                                                                                                                                                                                                          | U       | S20           |
| SC-EN-18 | One account on two devices with different `as_of`; then equal `as_of` within 5 minutes with different labels                                                        | The newer wins; within 5 minutes the more restrictive wins with the flag                                                                                                                                                                                                            | U, P    | S21           |
| SC-EN-19 | The plan flaps `free`, `plus`, `free` inside one hour, three times                                                                                                  | Each reading applies; holds change by no more than the applied-change threshold allows; no oscillation of the plan epoch beyond it                                                                                                                                                  | S       | S24, L19      |
| SC-EN-20 | `as_of` 3 h ahead of the clock, then 30 min ahead                                                                                                                   | Dropped beyond 1 h (state from the previous reading); clamped to now within 1 h; never makes a label look newer than it is                                                                                                                                                          | U, P    | S21           |
| SC-EN-21 | Canary strings in the token, in the claim object's account and organization ids, and in a malformed label                                                           | Only a label that passes the label check is stored; the canary is in no log, row, metric, audit event or answer                                                                                                                                                                     | P, F    | S22           |
| SC-EN-22 | `mode = "advise"`, then `off`, with `cx-free` among the accounts                                                                                                    | `advise` selects as today and reports the would-exclude list; `off` equals the code without the feature                                                                                                                                                                             | U       | S19           |
| SC-EN-23 | A review-bench campaign names `orion-max` while no account is entitled; another gives a huge `ModelValueWeight` to `cx-free`'s only model                           | The first is `unfunded_entitlement`, not a reserve shortfall; the second changes no eligibility                                                                                                                                                                                     | U       | S19, S24      |
| SC-EN-24 | `plus` is listed with `agents.codex = granted` but says nothing of `orion-nano`; a session requests `orion-nano`, once `substitutable` and once not                 | `unknown(model_unlisted)`; the substitutable session ranks the account by the model-need term at agent level; the other is excluded with the reason                                                                                                                                 | U       | S19, S20      |
| SC-EN-25 | An excluded `cx-free` account is upgraded at the provider; nothing selects it                                                                                       | The scheduled re-read covers it, so it is eligible within $D$ of the signal; an implementation that re-reads only selected accounts fails                                                                                                                                           | S       | L19           |
| SC-EN-26 | A downgraded account with 6 running sessions                                                                                                                        | Status shows 6 running sessions on an account that lost the need; none is moved; new bindings exclude it                                                                                                                                                                            | S       | S23           |
| SC-EN-27 | A ChatGPT account whose polled `plan_type` was read 5 minutes ago says `plus`, while its id-token claim is 9 days old and says `plus`; then the poll fails for 80 h | While the poll is fresh it decides; after it fails the claim is the only source, so the state follows the claim's own age (`unknown(stale)` beyond $A+G$); $A$ and $G$ apply per source and the freshest non-contradicted source decides; a stale source never makes a state better | U, P, S | S18, S21, L19 |
| SC-EN-28 | A model that `cx-pro` reaches only by paying usage credits (`access_basis = credits_only`), and one that an administrator has not enabled (`admin_enabled`)         | `credits_only` is neither a candidate nor supply unless the operator opted in, and the opt-in is audited; `admin_enabled` is `unknown(model_unlisted)` until a listing or a denial says otherwise; pools and floors count neither                                                   | U, S    | S19, S24      |
| SC-EN-29 | A 429 whose body names that the plan lacks the agent, a 429 that names a spent window, and a 429 with `limit: 0` for a model                                        | The first and third are entitlement-class denials: `not_entitled` with source `observed_denial`, and never read as a time-bounded limit or a wait-out; the second is a limit with its reset; only the status, error type and code, model id and plan label are recorded             | U, F    | S18, S22      |

**Research effect on the fixtures above (2026-10-25).** The accounts and models of `SC-EN` are
invented, and three premises are now known to differ from the providers
([research S1, C1, C2](Credentials-Management.md#mas-research)). `SC-EN-01` and `SC-EN-03` use a
`free` plan that lacks the agent, while the official Codex pricing page says Free and Go include it
with a narrower model set, so those scenarios keep their meaning only for a provider and plan that
really deny the agent; the case to prefer for ChatGPT is model-level gating. `SC-EN-02` and
`SC-EN-03` take the id-token claim as the signal and its lag as 3 h, while the claim may be as old as
the access-token lifetime and a polled source is primary for ChatGPT (`SC-EN-27`). `SC-EN-12` pairs
the claim with the usage body, which is the real second source. The expected results stay valid as
tests of the state function. No test checks the capacity calibration per model class (C4) or the
admission on the binding window of 24 hours or less (C5): both depend on open design choices and get
tests when the operator decides them.

**Tests.** Rust names are `test_sel_<name>`; ids continue the ranges of the
[catalog](#sel-catalog): 4xx reserve and access, 6xx composition and sites, 7xx hostile input.

| ID        | Name                          | Layer | Asserts                                                                                                                                                          |
| --------- | ----------------------------- | ----- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| SEL-T-420 | entitlement_state_table       | U     | The state function to the digit: SC-EN-04 and 20, the boundaries at $A$ and $A+G$, every row of the state table of the design                                    |
| SEL-T-421 | catalog_lookup                | U, P  | Exact row, `*` row, unlisted label, model in neither list; overlay precedence and the invalid-overlay fallback (SC-EN-10, 17, 24)                                |
| SEL-T-422 | signal_extraction             | U, F  | Label from an id-token fixture, a credential, a usage body, a tier body and a model listing; label check; claim object discarded; malformed inputs               |
| SEL-T-423 | reason_vocabulary             | U     | Every reason kind is produced by its condition; exactly one per exclusion; both enums; wire spelling                                                             |
| SEL-T-424 | stage_order_and_narrowing     | U, P  | Rule 0 acts first; the set is a subset of the ungated set for any weights and bench inputs; the exclusion does not relax                                         |
| SEL-T-425 | fail_closed_automated         | U, S  | SC-EN-05 and 06a: deferral with cause and eta, reported past the bound, never launched on `unknown`                                                              |
| SEL-T-426 | interactive_escalation        | U     | SC-EN-06b, 06c, 07, 14: re-read first, listing, confirm, name, substitute, wait, no terminal, exit status; nothing silent                                        |
| SEL-T-427 | sim_downgrade                 | S     | SC-EN-02, 15, 26; FM-15 and FM-17; running sessions not moved                                                                                                    |
| SEL-T-428 | sim_upgrade_and_flap          | S     | SC-EN-03, 19, 25; adaptation within $D$; bounded hold churn                                                                                                      |
| SEL-T-429 | reserve_composition           | S     | SC-EN-11 and 23: pool, hold release, floor re-placement, `supply_lost_entitlement`, supply added after a fresh reading                                           |
| SEL-T-430 | staleness_monotone            | P     | Age never improves a state without a reading; `as_of` never replaced by `read_at`                                                                                |
| SEL-T-431 | contradiction_rules           | U, P  | SC-EN-12 and 18: newer wins, 5-minute restrictive tie, flag                                                                                                      |
| SEL-T-432 | observed_evidence             | U, S  | SC-EN-13: denial and `2xx` evidence against labels, ordering by time, clearing by a later reading                                                                |
| SEL-T-433 | mode_and_override             | U     | SC-EN-22 and the `plan-override` assertion; per-provider mode                                                                                                    |
| SEL-T-434 | sim_detection_latency         | S     | X11: signal lags and re-read cadences; FM-15, FM-16, FM-17                                                                                                       |
| SEL-T-435 | running_sessions_not_moved    | S, P  | S23 over random event sequences with plan changes                                                                                                                |
| SEL-T-436 | not_gated_neutral             | D, U  | SC-EN-16: selection identical to the ungated library for `not_gated` accounts                                                                                    |
| SEL-T-437 | source_precedence_per_source  | U, P  | SC-EN-27, 12, 18: per-source `as_of`, the freshest non-contradicted source decides, $A$ and $G$ per source, a failed poll falls back to the claim at its own age |
| SEL-T-438 | access_basis                  | U, S  | SC-EN-28: `credits_only` and `admin_enabled` in the map, the opt-in, supply and pool counts                                                                      |
| SEL-T-439 | denial_classifier             | U, F  | SC-EN-29: the entitlement-class denials of each provider fixture against the limit and overload classes; recorded fields only; fuzzed bodies never panic         |
| SEL-T-630 | entitlement_site_parity       | D     | SC-EN-08: reason kinds and order at both sites, the model hint carried                                                                                           |
| SEL-T-631 | entitlement_proxy_protocol    | U     | SC-EN-09: advertisement, `entitlement_aware`, `selection_excluded`, the two `409` kinds, `remote_proxy_no_account` for an old device                             |
| SEL-T-632 | entitlement_review_bench_hook | U     | SC-EN-23: order of evaluation, `unfunded_entitlement`, no eligibility from a weight                                                                              |
| SEL-T-716 | entitlement_payload_fuzz      | F     | The targets of L-f plus id tokens, credentials, usage and tier bodies and model listings: no panic, no label outside the check                                   |
| SEL-T-717 | forged_entitlement_bounded    | S     | SC-EN-13: a forged claim cannot widen the permitted set; a denial corrects it                                                                                    |
| SEL-T-718 | entitlement_privacy_canary    | P     | SC-EN-21 with S22                                                                                                                                                |

**Mutations**, appended to the [must-kill list](#sel-mutation) (the list is killed 100%):

| ID     | Mutation (the line is changed so that...)                                                                        | Killed by                       |
| ------ | ---------------------------------------------------------------------------------------------------------------- | ------------------------------- |
| MUT-49 | an `unknown` entitlement is treated as `entitled` for a required need (fail open)                                | SEL-T-425, SEL-T-420, SEL-P-S18 |
| MUT-50 | age is computed from `read_at` instead of `as_of`                                                                | SEL-T-420, SEL-T-430            |
| MUT-51 | the boundary at $A$ or $A+G$ uses `<` for `<=`, or a bound is dropped                                            | SEL-T-420                       |
| MUT-52 | an unlisted label, or a model in neither list, is classified `granted`                                           | SEL-T-421                       |
| MUT-53 | entitlement is applied after the 5-hour or reserve stage, or as a score term that can be outbid                  | SEL-T-424, SEL-P-S19            |
| MUT-54 | the entitlement exclusion relaxes when it would leave no candidate                                               | SEL-T-424, SEL-T-425            |
| MUT-55 | an interactive launch silently picks an `unknown` or `not_entitled` account                                      | SEL-T-426, SEL-P-S20            |
| MUT-56 | `--account` is refused for a `not_entitled` account, or proceeds without the warning and the forced count        | SEL-T-426                       |
| MUT-57 | a downgrade leaves a hold or pool entry, or an upgrade counts as supply before a fresh reading                   | SEL-T-429, SEL-P-S24            |
| MUT-58 | an entitlement change re-binds a running session                                                                 | SEL-T-435, SEL-P-S23            |
| MUT-59 | a contradiction resolves permissively, or the 5-minute tie takes the later reading                               | SEL-T-431                       |
| MUT-60 | an observed denial is ignored, or survives a later reading with a later `as_of`                                  | SEL-T-432                       |
| MUT-61 | a token, a claim field or an identifier reaches a log, row, metric, audit event or answer                        | SEL-T-718, SEL-T-909            |
| MUT-62 | the two sites give different reason kinds, or a host without the capability gates                                | SEL-T-630, SEL-T-631            |
| MUT-63 | the scheduled re-read skips accounts that selection excludes                                                     | SEL-T-428, SC-EN-25             |
| MUT-64 | a review-bench weight or campaign makes a `not_entitled` account eligible                                        | SEL-T-632                       |
| MUT-65 | a future-dated `as_of` makes a label look newer than the clock                                                   | SEL-T-420                       |
| MUT-66 | a `credits_only` model counts as supply or a candidate without the operator's opt-in                             | SEL-T-438                       |
| MUT-67 | an entitlement-class denial is classified as a time-bounded limit or an overload                                 | SEL-T-439                       |
| MUT-68 | the state takes the oldest source, or applies $A$ and $G$ to the newest read instead of to each source's `as_of` | SEL-T-437, SEL-T-420            |

**Mapping, added tables.**

| Requirement or invariant                   | Properties           | Tests                              | Fleet metrics              | Experiments |
| ------------------------------------------ | -------------------- | ---------------------------------- | -------------------------- | ----------- |
| `MAS-AREQ6` entitlement gating             | S18 to S24, L19, L20 | 420 to 436, 630 to 632, 716 to 718 | FM-15, FM-16, FM-17, FM-18 | X11, X12    |
| `MAS-INV16` narrows, never widens          | S19                  | 424, 632, 436                      | none                       | none        |
| `MAS-INV17` fail closed with a way through | S20, L20             | 425, 426, 631                      | FM-18                      | none        |
| `MAS-INV18` staleness monotone             | S21                  | 420, 430, 437                      | none                       | none        |
| `MAS-INV19` explained, minimal             | S22                  | 423, 439, 630, 716, 718            | FM-18                      | none        |
| `MAS-INV20` change moves no session        | S23                  | 427, 435                           | none                       | none        |
| `MAS-INV21` supply counts entitled only    | S24                  | 429, 438                           | none                       | none        |

| Element                         | Tests                     | Experiments | Threshold and fallback                                                 |
| ------------------------------- | ------------------------- | ----------- | ---------------------------------------------------------------------- |
| E21 signal contract and catalog | 420 to 422, 437, 439, 716 | X12         | Table exact, no claim leak; provider in `advise`, accounts `not_gated` |
| E22 fail-closed state function  | 420, 425, 430, 434, 437   | X11         | FM-15 = 0, FM-16 at most 1%; `advise`                                  |
| E23 escalation                  | 426, 630, 631             | none        | FM-18 = 0; named-account path                                          |
| E24 transitions and reserve     | 427, 428, 429, 435, 438   | none        | Hold and pool exact; supply from `observed_denial` only                |

| Rule    | Statement (short)                                                              | Tests         |
| ------- | ------------------------------------------------------------------------------ | ------------- |
| MAS-N45 | State function: sources, `as_of`, $A$, $G$, restrictive tie, observed evidence | 420, 431, 432 |
| MAS-N46 | Plan catalog as data: lookup order, overlay, `requires_known`                  | 421, 436      |
| MAS-N47 | Fail-closed table by state and launch class; `unknown-automated`               | 424, 425      |
| MAS-N48 | Interactive escalation, no-terminal path, exit status                          | 426           |
| MAS-N49 | Reason vocabulary and `SelectionReason` variants                               | 423, 630      |
| MAS-N50 | Transitions, affinity rule, supply and hold handling                           | 427, 428, 429 |
| MAS-N51 | Proxy advertisement, `entitlement_aware`, the `409` kinds, old peers           | 631           |
| MAS-N52 | Review-bench evaluation order and `unfunded_entitlement`                       | 632           |

**Scenario-coverage matrix, added.** A gap in this matrix fails the review of the strategy.

| Property                        | Families that exercise it |
| ------------------------------- | ------------------------- |
| S18 entitlement soundness       | F14, F1, F5               |
| S19 entitlement only narrows    | F14, F6, F7               |
| S20 fail closed, way through    | F14, F3, F12              |
| S21 staleness monotone          | F14, F13, F1              |
| S22 explained and leak-free     | F14, F7, F12              |
| S23 no running session moved    | F14, F3, F4               |
| S24 supply counts entitled only | F14, F3                   |
| L19 adaptation within the bound | F14, F5, F13              |
| L20 escalation terminates       | F14, F12                  |

Coverage: the entitlement module (`ah_credentials::entitlement`, planned) is gated at 100% line
and 95% branch like the other selection code, and every error path (each unreadable input, each
unlisted label, each stale state) has a named test above.

> **Decided 2026-11-14** (OD-9 in the [consolidated table](Credentials-Management.md#mas-operator-decisions), approved by the operator): the ceilings of FM-15 to FM-18 and the bounds $A$, $G$ and the re-read
> interval are first guesses for `X11`; they ratchet like the other fleet metrics. Until
> signal-latency data exist (data-contract questions 33, 34 and 39), the lag levels of `O11` are
> synthetic. Should a short measurement campaign (a label read at each token refresh for two
> weeks, metadata only) precede freezing them? Research (2026-10-25) did not remove the need: it
> found that the id-token claim can lag by the access-token lifetime, which it could not find, and
> it added the lag level of days; probes P1 and P2 of the
> [research findings](Credentials-Management.md#mas-probes) (read from Prometheus; live provider calls stay on hold pending operator approval) read the ages and the disagreement
> between sources on live accounts and would replace the synthetic levels. Answer: yes, a 14-day metadata-only recording precedes freezing them (OD-9).

<a id="sel-reset-credits"></a>

## Banked reset credits (decided by the operator 2026-11-14; mechanisms are hypotheses)

_Serves:_ the proposed banked-reset design of
[Banked reset credits](Credentials-Management.md#mas-reset-credits), the invariants
`MAS-INV22`..`MAS-INV27`, the design elements `E25`..`E27`, the experiment `X13` and the
decisions `OD-28`..`OD-35`. The decisions are approved and the tests below are proposed: no requirement text
changes, the section adds to the strategy without changing a property, scenario, test or threshold
already in it, and all of its ids continue the existing ranges. It uses the same simulator, fakes
and mutation gate. **No live call is made by any test or probe**: the provider is the emulator
`O12`, and the consume call exists only inside it.

Fixtures (invented): `cx-pro`, `cx-pro2` and `cx-plus` (ChatGPT logins for the agent `codex`),
`cl-max` (a Claude login), `gm-1` (a Gemini login), and a Codex API-key account `cx-key`. The
invented model `orion-max` is served by `cx-pro` and `cx-pro2` only (as in the entitlement
fixture). `cx-pro` has a weekly capacity of $\hat L^{lo}$ = 1 000 000 u and, unless a scenario says
otherwise, two banked credits expiring in 20 d and 3 d, $A_r$ = 6 h, $G_r$ = 18 h, $\tau_{near}$ = 12 h,
minimum interval 24 h, at most 2 claims per day, horizon $H$ = 7 d, $W$ = 7 d and $\delta$ = 1 h.

**Reset-credit oracle (`O12`).** An addition to the [oracle model](#sel-oracles), a provider
emulator next to `O9` and `O11`.

| ID  | Oracle                | Truth it reports                                                                                                                                                                                                                                                          | Fault parameters                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| --- | --------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| O12 | Reset-credit emulator | Per account: the usage body's `available_count`, the list (`status`, `granted_at`, optional `expires_at`), a consume endpoint with the codes `reset`, `nothing_to_reset`, `no_credit`, `already_redeemed` and `windows_reset`; it **logs every request with its headers** | `count_lag`, `list_error`, `consume_timeout_applied` (applied, answer lost), `consume_timeout_dropped` (not applied), `consume_5xx`, `consume_4xx`, `schedule_shift` in `later` (the weekly clock restarts at the first request), `none`, `earlier`; `windows_reset` in 0, 1, 2; `external_claim` (the operator claims in the provider's own client); `idempotency_ttl`; `header_exposure` (records an exposure when the reserve header is seen) |

The pairwise factor "O12" has levels: exact; count lag 1 h; list error; consume timeout applied;
timeout dropped; 5xx; external claim; shift later; shift none; shift earlier; one window reset. It
joins the covering array as a thirteenth factor, and the `reset` scenarios run all levels. The
schedule shift is a **simulator parameter** until a hand-made claim has been observed (question 52);
a result counts only if it holds under all three shifts.

**Properties.** Derived from the invariants and checkable on any implementation.

| ID          | Property                                                                                                                                                                                                                                                                                                                                                                                                                       |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `SEL-P-S25` | **Passive reads never reserve and never claim.** In every trace, the request log of `O12` shows no `x-openai-codex-luna-reserve` header and no consume request for any read path (collector, usage poll, list read, status, probe); the header appears only on a usage read of the claim path, only when `send-luna-reserve` is set, only for a ChatGPT non-FedRAMP login, and never on a list or consume request.             |
| `SEL-P-S26` | **A claim is gated by mode and actor.** In every trace the log shows a consume request only from the operator actor, or from the planner actor in `enforce` for an account with `auto-claim` at the claim owner; none in `off`, in `advise`, or from another site; a retry of an already submitted claim with its own id is not a new claim.                                                                                   |
| `SEL-P-S27` | **Idempotent single-owner claim.** For every interleaving of two sites, retries, timeouts (applied and dropped), external claims and mode changes, each logical claim uses one `redeem_request_id` on every attempt, at most one claim is open per account, and the credits the emulator consumed never exceed the claims authorized by an actor.                                                                              |
| `SEL-P-S28` | **The calendar is re-derived.** After a completed or unknown claim, and under each schedule shift: the account's natural weekly checkpoint is withdrawn, the new one is used only from a reading observed after the first post-claim request, the deadline anchors to the claim, overdue and gate rows are cleared, the epoch advances once, no reading observed before the submission is used, and no mass-reset event fires. |
| `SEL-P-S29` | **Supply is conservative, fresh and read-only.** Counted supply is at most $\min(\text{count}, \text{usable})$, 0 unless `fresh` and reachable without a human, 0 for a provider without an adapter and for a non-entitled account, monotone in age with exact boundaries, computed from `as_of` and not from `read_at`; supply never adds a candidate before a completed claim.                                               |
| `SEL-P-S30` | **No wasted or perturbing claim; every skip explained.** Every claim sent had a positive net usable gain or a reachability gain over the no-claim what-if, was not within $\tau_{near}$ of the natural reset, and did not lower the reachability of any scarce model; every skip carries one `skip_reason`; the advise decision equals the enforce decision minus the call.                                                    |
| `SEL-P-L21` | **A claim terminates.** Every submitted claim reaches `reconciled` or `frozen` within the retry bound (3 attempts in 15 minutes plus one reconciliation read); a frozen account sends no further consume until the operator clears it; and no interactive launch waits for a claim.                                                                                                                                            |

**Fleet metrics for banked resets.** Ceilings are first guesses for `X13` and ratchet like the others.

| ID    | Metric                      | Definition                                                                                                             | Ceiling or floor |
| ----- | --------------------------- | ---------------------------------------------------------------------------------------------------------------------- | ---------------- |
| FM-19 | Wasted-claim share          | Claims whose realized net usable gain was zero or negative and bought no reachability, over claims sent                | At most 5%       |
| FM-20 | Over-spend                  | Credits consumed beyond those authorized (a double claim, a new id on a retry)                                         | 0                |
| FM-21 | Forfeit while a claim paid  | Credits that expired unused while a claim with positive gain or a reachability gain was possible, over credits expired | At most 5%       |
| FM-22 | Unresolved unknown outcomes | Time an account stays in `unknown` or `frozen` after a lost answer, 95th percentile                                    | At most 20 min   |

<a id="sel-reset-scenarios"></a>

**F15. Banked resets (`SC-RC`).** Setup and oracle inputs, the expected decision, the layers and the
properties; the families of [Scenario catalog](#sel-scenarios) apply.

| ID       | Setup and oracle inputs                                                                                                                         | Expected                                                                                                                                                                    |
| -------- | ----------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| SC-RC-01 | Passive reads only: 1 000 usage polls and 200 list reads of `cx-pro` (count 2), every mode                                                      | The `O12` log has zero reserve headers and zero consume requests; the count and expiries are stored with `as_of` (S25)                                                      |
| SC-RC-02 | The claim path reads usage with `send-luna-reserve` false, then true; a FedRAMP login; the API-key account `cx-key`                             | No header when false; the header on the usage GET only when true; never on list or consume; none for FedRAMP or `cx-key`, which has no credits (S25)                        |
| SC-RC-03 | The count read 5 h 59 min 59.999 s, 6 h, 6 h + 1 ms, 24 h, 24 h + 1 ms before the clock; `read_at` fresh but `as_of` old; `as_of` in the future | `fresh`, `fresh`, `last_known`, `last_known`, `unknown`; equality stays in the earlier state; age from `as_of`; a future `as_of` is clamped (S29)                           |
| SC-RC-04 | Count 2, list shows one `available` and one `redeeming`                                                                                         | Usable 1, `credit_count_mismatch`, supply counts 1 (S29)                                                                                                                    |
| SC-RC-05 | Credits expire in 3 d and 20 d; `cx-pro` is predicted depleted in 5 d                                                                           | The 3 d credit is forfeit capacity (`reset_credit_forfeit`) unless claimed earlier by the rule; the 20 d credit counts (S29, FM-21)                                         |
| SC-RC-06 | A count-only reading (no list)                                                                                                                  | Counted under the no-expiry hypothesis, flagged `expiry_unknown`; no use-before-expiry action (S29)                                                                         |
| SC-RC-07 | `cx-pro` depleted with two credits, no claim made                                                                                               | Not a candidate (the 5-hour gate and the access stage exclude it as any depleted account); supply in the forecast only if reachable without a human (S29, S19)              |
| SC-RC-08 | `claim` is `advise`: the same state as SC-RC-07                                                                                                 | Holds planned with supply 0; the advisory floor with the credits is shown; `would_claim` recorded; zero consume (S26, S30)                                                  |
| SC-RC-09 | `claim` is `enforce`, `auto-claim` false for `cx-pro`; then true at a site that is not the claim owner                                          | No consume in either case; the second site delivers a proposal to the owner (S26)                                                                                           |
| SC-RC-10 | The W22 case A: `cx-pro` is the sole server of `orion-max`, 40 000 u left, natural reset in 5 d, `auto-claim` true at the owner                 | The claim is sent (reachability gain) with $\Delta$ = −40 000 recorded and reported; unfunded demand falls from 710 000 u to 56 250 u (S30, W22)                            |
| SC-RC-11 | W22 case B: `cx-pro2` also serves `orion-max` with 2 000 000 u                                                                                  | `not_binding`; nothing sent (S30)                                                                                                                                           |
| SC-RC-12 | W22 case C: the natural reset of `cx-pro` is in 6 h; then in 12 h exactly; then in 12 h + 1 ms                                                  | `near_natural_reset` at 6 h; the boundary follows the stated comparison exactly (equality blocks); allowed beyond it when the other gates pass (S30)                        |
| SC-RC-13 | Only the 5-hour window is exhausted, the wait-out bound is 15 min and the 5-hour reset is in 10 min                                             | `wait_out_cheaper`; nothing sent (S30)                                                                                                                                      |
| SC-RC-14 | A claim on `cx-pro` would move its checkpoint into the gap that `cx-pro2` covers, lowering the reachability of `orion-max`                      | `perturbs_better_reset`; nothing sent; the what-if plan is attached to the skip (S30)                                                                                       |
| SC-RC-15 | A credit expires in 2 h; $\Delta > 0$ and the other gates pass; then the same with $\Delta \le 0$ and no reachability gain                      | Claimed ahead of the usual lead time in the first case; not claimed in the second, reported as forfeit (use-it-or-lose-it never overrides "wasted") (S30, FM-21)            |
| SC-RC-16 | A claim completes (`reset`, `windows_reset` = 2) under `shift_later`, `shift_none` and `shift_earlier`                                          | The calendar is re-derived in each case (S28); the weekly checkpoint is withdrawn until a post-claim reading; deadline anchored at the claim; overdue and gate rows cleared |
| SC-RC-17 | Two accounts claim within the same hour (operator and planner)                                                                                  | Neither is a mass reset (`own_claim`); no false overdue; no anchor to a mass event (S28)                                                                                    |
| SC-RC-18 | Consume times out with the claim applied; retry with the same id                                                                                | `already_redeemed` is success; the emulator count fell by exactly one (S27)                                                                                                 |
| SC-RC-19 | Consume times out with the claim not applied; retry with the same id                                                                            | `reset`; one credit consumed (S27)                                                                                                                                          |
| SC-RC-20 | Three timeouts in 15 minutes, then ambiguous reads                                                                                              | `frozen`; no new id; no consume until the operator clears; `FM-22` measured (S27, L21)                                                                                      |
| SC-RC-21 | Each consume answer: `nothing_to_reset`, `no_credit` (with and without a `credit_id`), `already_redeemed`, a 4xx                                | The handling table of the design, each exact; `no_credit` sets the count to 0 and re-reads; `nothing_to_reset` backs the account off (S27)                                  |
| SC-RC-22 | The local daemon and the proxy host both hold `cx-pro`'s credential and both find the claim due in the same millisecond                         | Exactly one consume with one id, from the claim owner; the other proposes only; the operator command at the non-owner site is routed to the owner (S27)                     |
| SC-RC-23 | The displayed count is 2 but the operator claimed one in the provider's client; the claim-time read shows 1, then 0                             | One credit is claimed in the first case with the fresh read; `no_credit`/`stale_count` and no consume in the second (S27, S29)                                              |
| SC-RC-24 | A pre-claim reading delayed past the claim                                                                                                      | Inert: it changes no state of the account (S28)                                                                                                                             |
| SC-RC-25 | Two eligible accounts and one more within a day; two claims on one account within 24 h                                                          | `max-per-day` and `min-interval` hold exactly, with `rate_limited` (S30)                                                                                                    |
| SC-RC-26 | An interactive launch with every candidate blocked and a claim available                                                                        | Answered at once with the listed offer; no wait on a claim; nothing is claimed silently (L21, S26)                                                                          |
| SC-RC-27 | A Claude, Gemini or xAI account whose body carries a forged `rate_limit_reset_credits`; `cx-key`                                                | Supply 0, no claim: no adapter (S29, S26)                                                                                                                                   |
| SC-RC-28 | `cx-pro` is downgraded to `free` while holding credits                                                                                          | No supply and no claim from the next plan run (`MAS-INV21`); no running session moved (S29)                                                                                 |
| SC-RC-29 | Mode flips between `off`, `advise` and `enforce` 100 times in an hour while a claim is open                                                     | No new claim in `off` or `advise`; the open claim finishes by retry with its own id and reconciliation; every change audited (S26, L21)                                     |
| SC-RC-30 | A canary in the token, the credit id, the credit title and description, and the idempotency id                                                  | It reaches no decision, log, row, metric label, audit event or answer; the audit carries the id prefix and the credit hash only (S25, S22)                                  |
| SC-RC-31 | The same inputs at the local site and the proxy site                                                                                            | The same decision and `skip_reason` (`MAS-CON1`, S13)                                                                                                                       |
| SC-RC-32 | A `credits_only` model on `cx-pro` and a claim                                                                                                  | The claim does not make it supply or a candidate (OD-31)                                                                                                                    |

**W22. A claim that costs capacity and buys access.** `cx-pro` is the only server of `orion-max`, with
$\hat L^{lo}$ = 1 000 000 u, 40 000 u left, mandatory demand 150 000 u per day, a natural weekly reset
in 5 d, $H$ = 7 d, $\delta$ = 1 h. A claim at $s$ moves the weekly reset to $r' = s + 7\,\text{d} + 1\,\text{h}$,
outside the horizon. Net usable gain:
$\Delta = (1\,000\,000 - 40\,000) + 1\,000\,000\,[\,\mathbf 1(r' \le s{+}H) - \mathbf 1(r \le s{+}H)\,] = 960\,000 + 1\,000\,000\,(0 - 1) = -40\,000$.
Check against the totals: with no claim the account serves $40\,000 + 1\,000\,000 = 1\,040\,000$ u in the
horizon, with the claim $1\,000\,000$ u. Reachability: without a claim the 40 000 u last
$40\,000/150\,000 = 0.267$ d (6.4 h) and nothing serves until day 5, so $5 \cdot 150\,000 - 40\,000 = 710\,000$ u
of mandatory demand is unfunded; with the claim, 1 000 000 u last $6.667$ d and nothing serves
until $r'$ = 7.042 d, so $7.042 \cdot 150\,000 - 1\,000\,000 = 56\,250$ u is unfunded. The claim is sent
because `MAS-CON3` ranks model access above depletion speed, and the cost of 40 000 u of net
capacity is recorded and reported. Case B (`cx-pro2` also serves, no gap without a claim) gives
`not_binding`; case C (natural reset in 6 h, below $\tau_{near}$ = 12 h) gives `near_natural_reset`.
SEL-T-446, SC-RC-10 to SC-RC-12, MUT-83.

**Tests**, added here, continuing the 4xx range (reserve and access) of the [test catalog](#sel-catalog):

| ID        | Name                         | Layer | Checks                                                                                                               |
| --------- | ---------------------------- | ----- | -------------------------------------------------------------------------------------------------------------------- |
| SEL-T-440 | reset_passive_no_reserve     | P, S  | S25 over every read path with the `O12` request log: no header, no consume; SC-RC-01, 02                             |
| SEL-T-441 | reset_claim_mode_gate        | U, P  | S26: the actor and mode table over all combinations; SC-RC-08, 09, 29                                                |
| SEL-T-442 | reset_supply_count           | U, P  | S29: the minimum rule, per-credit expiry, forfeit, count-only, replacement of the natural checkpoint; SC-RC-04 to 06 |
| SEL-T-443 | reset_supply_staleness       | U, P  | S29: boundaries exact, `as_of` not `read_at`, a future-dated reading, monotone; SC-RC-03                             |
| SEL-T-444 | reset_supply_not_candidate   | U, S  | S29: no candidate before a completed claim, no supply without an adapter or entitlement; SC-RC-07, 27, 28, 32        |
| SEL-T-445 | reset_claim_decision_table   | U     | S30: gates C0 to C6 in order, one `skip_reason` each, boundary comparisons exact; SC-RC-11 to 13, 15                 |
| SEL-T-446 | reset_claim_what_if          | U, S  | S30: the what-if plan, negative $\Delta$ with a reachability gain, perturbation; W22; SC-RC-10, 14                   |
| SEL-T-447 | reset_claim_idempotent_retry | U, S  | S27: one id per logical claim across retries and restarts (the id is persisted before the send); SC-RC-18, 19        |
| SEL-T-448 | reset_claim_unknown_outcome  | S     | S27, L21: timeouts, read-based reconciliation, freeze, clearing; SC-RC-20; FM-22                                     |
| SEL-T-449 | reset_claim_outcomes         | U     | Each answer code and the 4xx/5xx handling; SC-RC-21                                                                  |
| SEL-T-450 | reset_claim_single_owner     | S, P  | S27: two sites racing, the operator at a non-owner site, external claims; SC-RC-22, 23; FM-20                        |
| SEL-T-451 | reset_calendar_recompute     | U, S  | S28 under the three shifts, `own_claim` versus mass reset; SC-RC-16, 17                                              |
| SEL-T-452 | reset_pre_claim_read_inert   | U, P  | S28: a reading observed before the submission changes nothing; SC-RC-24                                              |
| SEL-T-453 | reset_claim_rate_limit       | U, P  | `min-interval` and `max-per-day` exact; SC-RC-25                                                                     |
| SEL-T-454 | reset_audit_and_leak         | P     | S25, S22: audit fields, the canary; SC-RC-30                                                                         |
| SEL-T-455 | reset_dry_run_equals_enforce | U, D  | S30: the advise decision equals the enforce decision minus the call; SC-RC-08                                        |
| SEL-T-456 | reset_interactive_offer      | U, S  | L21, S26: an interactive launch is answered at once with an offer, never silently; SC-RC-26                          |
| SEL-T-457 | reset_provider_scope         | U     | S29: Claude, Gemini, xAI, agy and the API-key Codex account have supply 0 and cannot claim; SC-RC-27                 |
| SEL-T-458 | reset_site_parity            | D     | `MAS-CON1`: local and proxy sites give the same decision and `skip_reason`; SC-RC-31                                 |

**Mutations**, appended to the [must-kill list](#sel-mutation) (the list is killed 100%):

| ID     | Mutation (the line is changed so that...)                                                                         | Killed by            |
| ------ | ----------------------------------------------------------------------------------------------------------------- | -------------------- |
| MUT-69 | the reserve header is sent by a passive read, a list read or the consume call                                     | SEL-T-440, SEL-P-S25 |
| MUT-70 | a read path calls consume (a collector claims when the count is positive)                                         | SEL-T-440, SEL-P-S25 |
| MUT-71 | the planner claims in `off` or `advise`, or `auto-claim` is ignored                                               | SEL-T-441, SEL-P-S26 |
| MUT-72 | a site that is not the claim owner calls consume                                                                  | SEL-T-450, SEL-P-S27 |
| MUT-73 | a retry mints a new `redeem_request_id`                                                                           | SEL-T-447, SEL-P-S27 |
| MUT-74 | the id is persisted after the send instead of before                                                              | SEL-T-447, SEL-T-448 |
| MUT-75 | an unknown outcome is taken as success without reconciliation, or as failure with a new id                        | SEL-T-448, SEL-P-L21 |
| MUT-76 | `already_redeemed` is treated as a failure, or `nothing_to_reset` as a success                                    | SEL-T-449            |
| MUT-77 | a reading observed before the submission is used after the claim                                                  | SEL-T-452, SEL-P-S28 |
| MUT-78 | the natural weekly checkpoint is kept, or the claim is counted as an added arrival (a double count)               | SEL-T-451, SEL-T-442 |
| MUT-79 | an own claim is counted as a mass reset, or the overdue state and the gate row survive it                         | SEL-T-451            |
| MUT-80 | a `last_known` or `unknown` count is counted as supply, or its age is taken from `read_at`                        | SEL-T-443, SEL-P-S29 |
| MUT-81 | supply uses the count instead of the minimum of the count and the usable credits, or ignores the expiry           | SEL-T-442            |
| MUT-82 | a reset-backed account becomes a candidate before the claim completes, or a claim restores a `credits_only` model | SEL-T-444            |
| MUT-83 | a wasted claim is allowed (not binding, the near-reset boundary off by one, a wait-out that is cheaper)           | SEL-T-445, SEL-T-446 |
| MUT-84 | the what-if is skipped, or a perturbing claim is accepted (sign of the reachability comparison)                   | SEL-T-446, SEL-P-S30 |
| MUT-85 | `min-interval` or `max-per-day` is not enforced, or is off by one                                                 | SEL-T-453            |
| MUT-86 | an interactive launch waits for a claim, or a claim is taken silently                                             | SEL-T-456, SEL-P-L21 |
| MUT-87 | the advise decision differs from the enforce decision (a gate is skipped in advise)                               | SEL-T-455, SEL-P-S30 |
| MUT-88 | a token, a credit id, a credit title or a full idempotency id reaches a log, row, metric, audit event or answer   | SEL-T-454, SEL-T-909 |

**Mapping, added tables.**

| Requirement or invariant                          | Properties      | Tests              | Fleet metrics              | Experiments |
| ------------------------------------------------- | --------------- | ------------------ | -------------------------- | ----------- |
| Banked reset credits (proposed, `OD-28`..`OD-35`) | S25 to S30, L21 | 440 to 458         | FM-19, FM-20, FM-21, FM-22 | X13         |
| `MAS-INV22` passive reads never reserve or claim  | S25             | 440, 454, 457      | none                       | none        |
| `MAS-INV23` claim gated by mode and actor         | S26, L21        | 441, 455, 456      | none                       | none        |
| `MAS-INV24` one owner, one open claim, one id     | S27, L21        | 447, 448, 449, 450 | FM-20, FM-22               | none        |
| `MAS-INV25` a claim re-derives the calendar       | S28             | 451, 452           | none                       | X13         |
| `MAS-INV26` supply conservative read-only         | S29             | 442, 443, 444, 457 | FM-21                      | X13         |
| `MAS-INV27` no wasted or perturbing claim         | S30             | 445, 446, 453, 455 | FM-19, FM-21               | X13         |

| Element                             | Tests                        | Experiments | Threshold and fallback                                      |
| ----------------------------------- | ---------------------------- | ----------- | ----------------------------------------------------------- |
| E25 banked supply, read-only fact   | 442 to 444, 457              | X13         | Supply at most the minimum, zero widening; supply 0         |
| E26 claim decision rule             | 445, 446, 451, 453, 455, 456 | X13         | FM-19 at most 5%, zero perturbing claims; `advise` only     |
| E27 claim execution, owner, failure | 447 to 450, 452, 454, 458    | X13         | FM-20 = 0 under every interleaving; the operator actor only |

**Scenario-coverage matrix, added.** A gap in this matrix fails the review of the strategy.

| Property                          | Families that exercise it |
| --------------------------------- | ------------------------- |
| S25 passive reads never reserve   | F15, F1, F7               |
| S26 claim gated by mode and actor | F15, F3, F12              |
| S27 idempotent single-owner claim | F15, F3, F5, F12          |
| S28 the calendar is re-derived    | F15, F10, F13             |
| S29 supply conservative and fresh | F15, F10, F14             |
| S30 no wasted or perturbing claim | F15, F10, F3              |
| L21 a claim terminates            | F15, F5, F12              |

Coverage: the reset module (`ah_credentials::reset_credits`, planned) is gated at 100% line and 95%
branch like the other selection code, and every answer code, every timeout and every skip reason
has a named test above.

> **Decided 2026-11-14** (decisions `OD-28`..`OD-35` of the [consolidated table](Credentials-Management.md#mas-operator-decisions), approved or amended by the operator): the thresholds, the staleness numbers and the claim limits are first
> guesses for `X13`. The schedule effect of a claim (question 52) is unknown and cannot be probed
> (no probe consumes): should the simulator keep the three shifts as parameters until the operator's
> first hand-made claim has been recorded passively? The strategy assumes yes, and the operator decided the same (OD-32): claims stay `advise` until the supervised first claim has been recorded, and the value rule, the stopping rule and the expiry rule of the automatic claim policy are hypotheses these scenarios must exercise with all three shifts.

<a id="sel-expiry"></a>

## Expiry-weighted ordering (`MAS-AREQ7`)

Verifies [Expiry-weighted ordering](Credentials-Management.md#mas-expiry): the exponential overdue boost
and the load-fallback tie-break. Fixtures are invented (`acct-a` resets in 3 h with 60% left, `acct-b`
in 40 h with 90% left, `acct-c` has no weekly reading, `acct-d` has no 5-hour limit).

**Properties.**

| ID          | Property                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| ----------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `SEL-P-S31` | **The expiry preference only reorders.** In every trace, the candidate set after the boost equals the set after admission (`MAS-INV28`): the boost adds none, lifts no refusal, changes no named, affinity or hint binding, never exceeds `B`, and with no weekly reading, before the target or below the floor the decision equals the decision without it.                                                                                   |
| `SEL-P-S32` | **Weekly admission is sound.** In every trace, each admission on an `absent` account has the expected consumption of its live sessions and of the new session, up to the earlier of their end and the weekly reset, at most the remaining weekly quota less the reserve; no candidate that this refused is chosen by a later stage (`MAS-INV32`); and an account whose 5-hour row appears is gated on it from the next decision (`MAS-INV31`). |
| `SEL-P-L22` | **Spill in reset order.** In every trace, a binding goes to the admitted candidate with the earliest weekly reset among those with a boost whenever any boost applies; when that candidate is refused the next takes it; where no boost applies the tie among least-loaded accounts is tier, then earliest weekly reset, then name; local and proxy sites agree.                                                                               |

**Tests**, appended to the [test catalog](#sel-catalog):

| ID        | Name                           | Layers  | What it checks                                                                                                                                                         |
| --------- | ------------------------------ | ------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| SEL-T-515 | overdue_boost_order            | U, P    | L22: for equal window length and `N`, the earlier reset has the larger boost at every instant; zero before the target                                                  |
| SEL-T-516 | overdue_boost_exponential      | U, P    | The boost is `B * (exp(o / τ) - 1) / (exp(O / τ) - 1)`: zero at the target, `B` at the reset, strictly convex, zero below the floor                                    |
| SEL-T-517 | expiry_never_admits            | U, P, S | S31: a candidate that admission refused is not chosen however large its boost; MUT-89                                                                                  |
| SEL-T-518 | expiry_spill_order             | S       | L22: with the first candidate refused, the second takes the session; load follows reset order                                                                          |
| SEL-T-519 | expiry_load_fallback_tiebreak  | U       | L22: tier, then earliest weekly reset, then name, where no boost applies; MUT-91                                                                                       |
| SEL-T-520 | expiry_site_parity             | D       | `MAS-CON1`, L22: local launcher and proxy host give the same decision and reason on the same fixture                                                                   |
| SEL-T-521 | expiry_neutral_without_reading | U, P    | S31, `MAS-INV4`: no weekly reading, or a window with no 5-hour limit (`acct-d`, ordered by its weekly reset, no 5-hour window invented), contributes as stated; MUT-92 |
| SEL-T-522 | expiry_backtest                | R, S    | `X14`: the recorded weekly series replayed with and without the boost; measures (a), (b), (d) of `MAS-AREQ7`; FM-23                                                    |
| SEL-T-523 | overdue_boost_dominates        | U, P    | `B` exceeds the combined spread of `weekly_pressure`, `new_window_bonus`, `five_hour_risk` at the lowest admitted headroom and `rotation_jitter`; MUT-93               |

**Fleet metric.**

| ID    | Metric                            | Definition                                                                                       |
| ----- | --------------------------------- | ------------------------------------------------------------------------------------------------ |
| FM-23 | Unspent weekly quota at the reset | Sum over completed weekly windows of the unspent fraction at the window's end, over the baseline |

**Mutations**, appended to the [must-kill list](#sel-mutation) (the list is killed 100%):

| ID     | Mutation (the line is changed so that...)                                                                                                                                                                                                                                           | Killed by            |
| ------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------- |
| MUT-89 | the boost is applied before admission, so it can choose a refused candidate (a cap form lifted at the stage-1 bound check alone is still refused by the per-slot check, but counts a boosted account at the cap as free and so drops the held accounts: SEL-T-517; EWS6 2026-11-16) | SEL-T-517, SEL-P-S31 |
| MUT-90 | the boost grows with the time left instead of the time past the target                                                                                                                                                                                                              | SEL-T-515            |
| MUT-91 | the load-fallback tie-break puts the name before the weekly reset                                                                                                                                                                                                                   | SEL-T-519, SEL-P-L22 |
| MUT-92 | a missing weekly reading is taken as the earliest reset                                                                                                                                                                                                                             | SEL-T-521, SEL-P-S31 |
| MUT-93 | the exponent is not capped at the reset, or `B` is below another term's spread                                                                                                                                                                                                      | SEL-T-516, SEL-T-523 |

**Mapping.** `MAS-AREQ7`: properties S31, L22; tests 515 to 523; metric FM-23; experiment X14.
`MAS-INV28`: 517, 521. `E28`: 515 to 523, X14.

### Hub state derived from the database (`MAS-INV29`)

**Property**, appended to the [property catalog](#sel-properties):

| ID          | Property                                                                                                                                                                                                                                                                                                                        | Serves      | Layers |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------- | ------ |
| `SEL-P-L23` | **A hub is its database.** In every trace of hub operations with restarts, replacements and (for two hubs on one database) interleavings and delayed change notices, a hub restarted on the same rows decides as the uninterrupted hub did, and never two planner owners or two claim executors hold a lease for the same term. | `MAS-INV29` | S, P   |
| `SEL-P-L24` | **No refuse-all with headroom.** In every trace, when the weekly gate refuses every `absent` candidate, none of them has weekly headroom for the session by the estimator at the same quantile, and the outcome of `OD-25` applies; the local launcher and the proxy host decide alike (`MAS-CON1`).                            |             |        |

**Tests**, appended to the [test catalog](#sel-catalog):

| ID        | Name                        | Layers | What it checks                                                                                                                                                                                                                                                                     |
| --------- | --------------------------- | ------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| SEL-T-911 | hub_state_inventory         | U      | Every datum the hub keeps for planning, admission, claims and queue reservations is a database row or a pure function of rows; one that is not fails the test with its name; MUT-94                                                                                                |
| SEL-T-912 | hub_restart_from_database   | S      | Kill the hub at every step of a trace and restart on the same rows: the same plan lineage `(owner, term, epoch)`, admission outcomes, claim ids and reservations; MUT-95                                                                                                           |
| SEL-T-913 | hub_change_channel          | S      | A second hub learns of a change through the change channel within the bound, and applies it once and in version order; a lost notice is repaired by the periodic re-read; MUT-96                                                                                                   |
| SEL-T-914 | singleton_lease             | S, P   | The planner owner and the claim executor each run under a database lease with a fencing term; a delayed holder is fenced out; no two hold one term; MUT-97                                                                                                                         |
| SEL-T-915 | two_hubs_one_database       | S, P   | L23 with two hubs, a partition from the database, a delayed notice and a restart: one admission owner per term, over-admission bounded by the margin (`MAS-INV13`, OD-13), no claim beyond the authorized credits; MUT-98                                                          |
| SEL-T-916 | probe_output_discipline     | U, P   | Each live probe (P1..P7, P9, P10) prints only its named fields, hashes credit and account ids, replaces account names by `acct-N`, never calls the consume or switch endpoints, and a canary token, cookie or email in the stored credential never reaches its output file; MUT-99 |
| SEL-T-917 | standing_recorded           | U, S   | A 403 whose body says suspended, billing or subscription, a usage body that names a disabled account, a confirmed second-channel check and an operator command each record a standing with a reason code, detail, since and source; a 401 alone records none; MUT-100              |
| SEL-T-918 | standing_hard_exclusion     | U, P   | An account whose standing is not active is never bound, is not given a reset time or expiry boost, and the decision reason names the standing; MUT-101                                                                                                                             |
| SEL-T-919 | standing_not_a_limit        | U, S   | The fleet view, picker and exporter show a suspended account as its standing (state, reason, since) and never as available or as a weekly limit; MUT-102                                                                                                                           |
| SEL-T-920 | standing_clearing           | U, S   | A standing clears only on an active answer after its since, or by the operator; a successful call to another endpoint, a restart or a later 401-free window does not clear it; MUT-103                                                                                             |
| SEL-T-921 | standing_excluded_from_loss | U      | An account whose standing is not active contributes no unspent limits loss and no at-risk quota; MUT-104                                                                                                                                                                           |

**Mutations**:

| ID      | Mutation                                                                                  | Killed by            |
| ------- | ----------------------------------------------------------------------------------------- | -------------------- |
| MUT-94  | a planning or admission datum is kept only in the hub's memory or a local file            | SEL-T-911, SEL-P-L23 |
| MUT-95  | the term or epoch, a claim idempotency id or a reservation is rebuilt as 0 on restart     | SEL-T-912, SEL-P-L23 |
| MUT-96  | a change notice is applied without its version check, or a lost notice is never repaired  | SEL-T-913            |
| MUT-97  | a lease is renewed without its fencing term, or a lapsed holder keeps acting              | SEL-T-914, SEL-P-L23 |
| MUT-98  | the second hub plans or claims without taking the lease                                   | SEL-T-915, SEL-P-L23 |
| MUT-99  | a probe prints a token, a credit id in the clear or a real account name, or calls consume | SEL-T-916            |
| MUT-100 | a 403 billing or suspended body is read as a 401 and records no standing                  | SEL-T-917            |
| MUT-101 | an account with a standing other than active stays a candidate                            | SEL-T-918            |
| MUT-102 | a suspended account is shown with a reset time or as available                            | SEL-T-919            |
| MUT-103 | a standing is cleared by a successful call to another endpoint or by a restart            | SEL-T-920            |
| MUT-104 | a not-active account's unspent quota counts toward the unspent limits loss                | SEL-T-921            |

**Mapping.** `MAS-INV29`: property L23; tests 911 to 915. Probe output discipline (`MAS-INV22`, `MAS-CON2`): test 916. `MAS-INV30`, `MAS-AREQ8`: tests 917 to 921.

<a id="sel-worked"></a>

## Worked scenarios

Each is a table test (`U`) with the exact numbers below; the simulator reuses the setups as seeds.
Fixtures: $\hat C_5 = 100\,000$ u, $\mu = 0.15$ unless stated. All were computed by hand and then
checked with a second calculation.

**W1. Room for more (the operator's example).** `agy:a1`: $r_5 = 0.6$, 1 h left ($T = 1$), so
$R = 60\,000$, budget $0.85 \cdot 60\,000 = 51\,000$. Live: $12\,000$ and $9\,000$ u/h; candidate
$b = 20\,000$ u/h, totals non-binding. $L = (12\,000 + 9\,000 + 20\,000)/51\,000 = 41\,000/51\,000 = 0.8039$:
**admit**. A second candidate of $12\,000$ u/h: $53\,000/51\,000 = 1.0392$: **deny**; eta
$\Delta^\* = (53\,000 - 51\,000)/(12\,000 + 0.15 \cdot 41\,000) = 2\,000/18\,150 = 0.1102$ h $=$ 6.6 min.
Check: at $\Delta = 0.1102$, $T' = 0.8898$, $R' = 60\,000 - 41\,000 \cdot 0.1102 = 55\,482$, budget
$47\,160$, load $53\,000 \cdot 0.8898 = 47\,160$. Same capacity with 3 h left: budget $51\,000$ over 3 h
is $17\,000$ u/h, below the live $21\,000$: every candidate denied (rate form: allowed
$0.85 \cdot 0.6\,\hat C_5/1\text{ h} = 2.55$ times the average $\hat C_5/5$ h).

**W2. The total caps the projection.** $r_5 = 0.9$, 4 h left, budget $0.85 \cdot 90\,000 = 76\,500$. Live
session $b = 10\,000$ with $S - s = 25\,000$: $E = \min(40\,000, 25\,000) = 25\,000$. Candidate
$b_{0.9} = 20\,000$, $S_{0.9} = 30\,000$: $E = \min(80\,000, 30\,000) = 30\,000$. $L = 55\,000/76\,500 = 0.7190$:
admit. Without the totals: $(40\,000 + 80\,000)/76\,500 = 1.5686$: deny.

**W3. Staleness flips the decision.** Reading 10 min old, $r_5 = 0.5$, live burn $18\,000$ u/h:
$R_{\text{eff}} = 50\,000 - 18\,000 \cdot (10/60) = 47\,000$, budget $39\,950$. 2 h left; live projection
$36\,000$, candidate $3\,000$ u/h adds $6\,000$: $L = 42\,000/39\,950 = 1.0513$: **deny**. Without the
correction: budget $42\,500$, $L = 0.9882$: admit. (SC-OR-02, MUT-06.)

**W4. Unavailable falls back to the cap.** Reading 20 min old (limit 15 min): `Unavailable`; the
account with 2 live sessions (cap 2) is excluded; one with 1 live session is a candidate. With
a reading 14 min 59 s old the gate is available; at exactly 15 min the rule is "no older than", so
it is still available; at 15 min 1 ms it is not (MUT-07).

**W5. The default burn reproduces the cap.** No estimator data: rung 4,
$b_{\text{def}} = 0.85 \cdot 100\,000/(5 \cdot 2) = 8\,500$ u/h, $E = 8\,500 \cdot 5 = 42\,500$ for a fresh
window. The first: $L = 42\,500/85\,000 = 0.5$ admit; the second: $85\,000/85\,000 = 1.0$ admit
(equality, within the $10^{-9}$ tolerance); the third: $127\,500/85\,000 = 1.5$ deny. Exactly
$n_{\text{cap}} = 2$ sessions on a fresh window (SEL-T-121, MUT-01, MUT-13).

**W6. Interactive launch, nothing passes.** Loads: `X` 1.18 (3 live), `Y` 1.0588 (2 live), `Z` 1.40
(1 live). `Y`: $T = 2$ h, $R_{\text{eff}} = 40\,000$, budget $34\,000$, live burn $B = 14\,000$, candidate
$b = 4\,000$: $L = (14\,000 + 4\,000) \cdot 2/34\,000 = 36\,000/34\,000 = 1.0588$. Offer: `Y` (lowest load),
warning "projected 5.9% over capacity; 2 running sessions share it", eta
$\Delta^\* = (36\,000 - 34\,000)/(4\,000 + 0.15 \cdot 14\,000) = 2\,000/6\,100 = 0.3279$ h $=$ 19.7 min.
The operator may launch, wait or cancel; without a terminal the launch proceeds on `Y` with
`five_hour_override`. With `--account Z` named: launches on `Z` with the warning and the
alternative `Y` offered; never refused.

**W7. Scheduled launch, bounded wait.** The same state for a scheduled run: accounts `P` (eta 19.7
min) and `Q` (eta 50 min). The request waits 19.7 min (inside 30 min), re-tested each minute, and
launches on `P`. If both etas were 45 and 50 min: after 30 min it is handed back as `Deferred` with
next attempt at 45 min; total wait never exceeds 5 h 30 min.

**W8. Surplus on three days (the design's pool).** Pool `agy:a1` (300 left, resets day 5, window 400)
and `agy:a2` (120 left, resets day 2, window 400), $\theta = 0.6$, $Q_{0.9}(0,2\text{d}) = 210$,
$Q_{0.9}(0,5\text{d}) = 470$, planned review of 400 `orion-max` requests.
No campaign: $F = \max(0.6 \cdot 210, 0.6 \cdot 470 - 400) = \max(126, -118) = 126$, $\Sigma = 420 - 126 = 294$.
Campaign on day 1: checkpoint day 2: $126 + 400 = 526$; day 5: $282 + 400 - 400 = 282$; $F = 526$,
$\Sigma = -106$; hold capped at $0.8 \cdot 420 = 336$ (300 on `a1`, 36 on `a2`), unfunded 190.
Campaign on day 3: day 2: 126; day 5: $282 + 400 - 400 = 282$; $F = 282$, $\Sigma = 138$.
Discretionary view with the day-1 hold: `a1` $0$, `a2` $84$ of 400.

**W9. Hysteresis.** On an account with live sessions, candidate loads in sequence $0.97, 1.02, 0.98, 1.01, 0.99, 0.94$, $h = 0.05$. With the closed
state: admit, deny (closes), deny ($0.98 > 0.95$), deny, deny, admit ($0.94 \le 0.95$): 2 flips. Without: admit, deny,
admit, deny, admit, admit: 4 flips (SEL-T-107, MUT-09).

**W10. Overdue does not beat the gate.** `A`: overdue 24 h, pressure term 25, overdue boost 20, total
$\ge 45$, gate load 1.12. `B`: score 8, load 0.70. Choose `B`. If both failed: the override ranks by
load first, then by score. If `A` were at 0.99 it would be chosen over `B` (SEL-T-505, MUT-23).

**W11. Achievability.** $\lambda_5 = 0.85 \cdot 100\,000/5 = 17\,000$ u/h. $\hat L = 600\,000$: $H^{\text{ach}} = 35.3$ h
$< 48$ h: $H^{\text{eff}} = 48$ h. $\hat L = 816\,000$: $48.0$ h, equal to the 2-day target (boundary).
$\hat L = 2\,000\,000$: $117.6$ h $= 4.90$ d: `horizon_unreachable`, schedule follows 4.9 d.
$\hat L = 3\,000\,000$: $176.5$ h $= 7.35$ d $> 7$ d: `cannot_deplete_before_reset`,
$\text{max\_depletable\_fraction} = 168 \cdot 17\,000/3\,000\,000 = 2\,856\,000/3\,000\,000 = 0.952$.

**W12. Pace.** 320 000 u remain, 20 h to the deadline: $\rho_{\text{req}} = 16\,000$ (below $\lambda_5$).
$\rho_{\text{act}} = 6\,400$: $\pi = 0.4$, $s = -1.3219$, $\mathrm{db} = 0.2016$, $P = -2(-1.3219 + 0.2016) = +2.241$.
$\rho_{\text{act}} = 24\,000$: $\pi = 1.5$, $s = 0.5850$, $P = -2(0.5850 - 0.2016) = -0.767$.
$\pi = 1.1$: $s = 0.1375$, inside the band, $P = 0$.

**W13. Mass reset anchor.** Window start $t_0$, 7 d, $H = 48$ h. Surprise mass reset at $t_0 + 84$ h,
new reset $168$ h later. Unanchored deadline $t_0 + 48$ h is 36 h in the past (false overdue, boost
$20 \cdot \min(1, 36/24) = 20$). Anchored: $d = t_0 + 84 + 48 = t_0 + 132$ h, not overdue. Pressure: just after
the event $\text{tf}^{\text{eff}} = 48/48 = 1$ with the fresh account at 100% left, ratio 1, term 0; one day later at 80% left,
$\text{tf}^{\text{eff}} = 24/48 = 0.5$, ratio 1.6, term $5 \cdot 0.678 = 3.39$.

**W14. Campaign aggregate.** $N = 20$, $m = 40\,000$, $\sigma = 0.9$, $\rho = 0.3$: per-session mean $59\,972$;
$M = 1\,199\,440$; $\sigma_N^2 = 0.81(0.3 + 0.7/20) = 0.27135$; $\sigma_N = 0.5209$;
$Q_{0.9} = 1\,199\,440 \cdot e^{1.2816 \cdot 0.5209 - 0.1357} = 2.04$ M. Sum of 20 per-session p90 $= 2.54$ M (24% higher).

**W15. Advisor day.** 5 accounts, $\Lambda = 5 \cdot 0.85 \cdot 100\,000 \cdot 24/5 = 2\,040\,000$ u/day; served
$1\,500\,000$: $u = 0.735$. Queue waits: $W_{\text{5h}} = 140$ min over 5 accounts $= 28$ min/account, $W_{\text{res}} = 3$:
"accounts short" ($28 \ge 20$, $3 < 10$). Another day: $W_{\text{5h}} = 2$, $W_{\text{res}} = 35$, load low:
"hosts short". A week with $u = 0.31$, $w = 0.30$, no waits two windows running: "excess quota".

**W16. Burst of 50 on three fresh accounts.** Budget $85\,000$ each; candidates $b = 3\,000$, $E = 15\,000$:
$5 \cdot 15\,000 = 75\,000 \le 85\,000$, the sixth $90\,000 > 85\,000$: **5 per account, 15 admitted, 35 waiting**;
the spread is 5/5/5 (fairness). Cap-only admits 6. With $b = 10\,000$ ($E = 50\,000$): one per account (second:
$100\,000 > 85\,000$), 3 admitted, 47 waiting.

**W17. Live burn and progress.** Predicted $b_{0.9} = 12\,000$, observed 4 000 u/h. At age 10 min,
$w = 1/3$: $b = \max(4\,000, (2/3) \cdot 12\,000) = 8\,000$. At 20 min: $\max(4\,000, (1/3)\,12\,000) = 4\,000$.
At 30 min: 4 000. Total: $\hat S_{0.5} = 20\,000$, $\hat S_{0.9} = 60\,000$, spent 45 000: $S = \max(60\,000, 1.5 \cdot 45\,000) = 67\,500$,
remaining projection $22\,500$.

**W18. Pinball update.** $\tau = 0.9$, observed total $y = \ln 10\,000 = 9.2103$. Prediction $\ln 6\,000 = 8.6995$:
$u = 0.5108$, loss $0.9 \cdot 0.5108 = 0.4597$, gradient on the prediction $-0.9$ (raise it). Prediction
$\ln 20\,000 = 9.9035$: $u = -0.6931$, loss $0.1 \cdot 0.6931 = 0.0693$, gradient $+0.1$ (lower it slowly).
The 9:1 asymmetry is what makes coverage converge to 0.9. Blend: $n = 30$, $\kappa = 20$: model weight $30/50 = 0.6$;
rung-1 $12\,000$, rung-2 $6\,000$ → $0.6 \cdot 12\,000 + 0.4 \cdot 6\,000 = 9\,600$.

**W19. Reserve and gate compose.** `A`: passes the gate (0.8), holder. `B`: non-holder, gate load 1.2.
Stage 2 leaves `{A}`; stage 3 has no non-holder among the admitted; `A` is drawn with `ReserveBreached`.
(Not `B`: the gate outranks the reserve.) SEL-T-601.

**W20. Eta of a closed account.** W1's second candidate on an account that a denial closed, so
$\theta = 0.95$: $B = 41\,000$, $b_c = 12\,000$, $T = 1$ h, $R_{\text{eff}} = 60\,000$. The numerator is
$53\,000 - 0.95 \cdot 0.85 \cdot 60\,000 = 4\,550$, the denominator
$12\,000 + (1 - 0.8075)\,41\,000 = 19\,892.5$, so $\Delta^\* = 0.2287$ h $=$ 13.7 min (against 6.6 min
at $\theta = 1$). Check: $T' = 0.7713$, $R' = 60\,000 - 41\,000 \cdot 0.2287 = 50\,622$;
$53\,000 \cdot 0.7713 = 40\,877 = 0.8075 \cdot 50\,622$. SEL-T-123, MUT-42.

**W21. Two sites, one account.** $n_{\text{sel}} = 2$, fresh window, candidates with $E = 15\,000$.
One site alone: budget $85\,000$, five admitted ($75\,000$). _Sites that see each other's sessions
after a delay_: the gate subtracts the in-flight margin, $R_{\text{eff}} = 100\,000 - (2-1) \cdot 15\,000 = 85\,000$,
so the budget is $72\,250$ and four are admitted ($60\,000$; a fifth would reach $75\,000$); the
margin covers one candidate in flight at the other site. _Sites that cannot see each other_: each
tests against half the budget, $42\,500$, so two candidates each ($30\,000$; a third would reach
$45\,000$): at most four in all ($60\,000 \le 85\,000$), whatever the burst at either site, at the
price of an idle share when one site is quiet. SEL-T-625, MUT-46.

<a id="sel-coverage"></a>

## Coverage and reporting

### Code coverage thresholds

Measured with `cargo llvm-cov` over the tests of the fast tier plus the nightly simulations, per
module, as a gate on the module list below. Coverage is necessary and never sufficient: the
[mutation gate](#sel-mutation) decides whether the covered lines are actually checked.

| Module (planned)                                                    | Line                           | Branch |
| ------------------------------------------------------------------- | ------------------------------ | ------ |
| `ah-capacity-planner`: access map, forecast, reserve, surplus       | 95%                            | 90%    |
| `ah-capacity-planner`: admission (gate, eta, queue), burn estimator | 97%                            | 92%    |
| `ah-capacity-planner`: horizon, pace, advisor                       | 95%                            | 90%    |
| `ah_credentials::selection*` lines added or changed by this design  | 100% differential, 95% overall | 90%    |
| `llm-api-proxy` `remote/selection.rs` lines added or changed        | 100% differential              | 90%    |

Every error path (each `Err`, each fail-open branch, each `Unavailable` reason) has a named test;
the report lists uncovered branches with the rule they implement.

### Scenario-coverage matrix (property by family)

A property is **covered** when at least one scenario of each family listed runs it in the layer
shown. A gap in this matrix fails the review of the strategy.

| Property                           | Families that exercise it    |
| ---------------------------------- | ---------------------------- |
| S01 admission soundness            | F1, F2, F3, F8, F7, F12, F13 |
| S02 breach bound                   | F1, F2, F4, F5, F7, F12      |
| S03 degradation                    | F4, F9, F7                   |
| S04 running sessions not moved     | F3, F4, F6                   |
| S05 eligibility not widened        | F1, F2, F3, F6, F7           |
| S06 totality                       | F3, F4, F5, F6, F8, F11      |
| S07 reachability                   | F3, F4                       |
| S08 metadata and tenancy           | F6, F7                       |
| S09 bounded influence              | F4, F7, F9, F12              |
| S10 5-hour dominance               | F2, F3, F6, F10              |
| S11 hold accounting                | F2, F3, F6, F10, F11         |
| S12 numeric totality               | F1, F2, F7, F8, F9, F10, F13 |
| S13 determinism and parity         | F1, F3, F5, F12, F13         |
| S14 stale input inert              | F1, F5, F8, F13              |
| S15 bounded state                  | F4                           |
| S16 plan lineage                   | F5, F7                       |
| S17 idempotent atomic opening      | F4, F12                      |
| L01 answered in bounded time       | F4, F5, F6, F12              |
| L02 no starvation                  | F4, F12                      |
| L03 no head-of-line blocking       | F12                          |
| L04 no permanent hold              | F2, F3, F5, F10              |
| L05 overdue drawn down             | F10                          |
| L06 waste bound                    | F2, F4, F10, F13             |
| L07 no flapping                    | F4, F10                      |
| L08 convergence                    | F3, F5                       |
| L09 progress under missing oracles | F1, F5, F9                   |
| L10 recovery                       | F1, F5, F13                  |
| L11 fairness                       | F4, F10                      |
| L12 monotonicity                   | F1, F2, F3, F10              |
| L13 honest achievability           | F2, F3, F10, F13             |
| L14 estimator convergence          | F1, F4, F9                   |
| L15 advisor correctness            | F11                          |
| L16 class order and mandatory      | F4                           |
| L17 removal safety                 | F3                           |
| L18 wait witness                   | F3, F12                      |

### Simulation metrics report

<a id="sel-reporting"></a>

Each run appends JSON lines and a rendered summary; the files are the evidence of a release.

- **Record** (one per metric per run): `{"schema":"sel.metric.v1","run":"<id>","commit":"<sha>","tier":"fast|nightly","family":"WF-B","scenario":"SC-WL-03","seed":1234,"faults":{"O1":"lag:300000","O5":"bias:0.33"},"metric":"FM-1","value":0.071,"n":2310,"ci95":[0.061,0.082],"threshold":0.15,"pass":true}`.
- **Summary** (Markdown, one file per run): a table of metric by family with value, interval,
  threshold and verdict; the 10 worst seeds per failing metric with their commands; the list of
  infeasible pairwise cells; the mutation score; the coverage; the budgets against their
  baselines; and a diff against the previous nightly (a metric that moved more than its interval
  is flagged even when it still passes).
- **Per-test log.** Each test creates its own log file under the test output directory and prints
  one line on success; on failure it prints the path and size of the log and the replay command
  (`SEL_SEED=... cargo nextest run ...`), as the repository's test guidelines require.
- **Experiments.** An experiment `X<n>` writes its alternatives and metrics into one
  `x<n>-<date>.jsonl`, and the decision (go, no-go, which default) is recorded in the spec's
  register by a reviewed change.

### Flaky-test policy

- There is no wall clock, network, thread race or unseeded randomness in these tests, so a test that
  fails once and passes on retry is a **harness defect**, not noise. It is fixed, never retried
  or quarantined. A lint test (`SEL-T-907`) fails the build if a test crate calls
  `SystemTime::now`, `Instant::now`, `thread::sleep` or an unseeded RNG.
- Statistical assertions (breach shares, coverage) run on **fixed seed sets** and compare the interval
  bound with the threshold, so they are deterministic: the same commit gives the same verdict. A
  threshold is never set within one interval width of the measured value (the headroom rule: the
  measured upper bound must be at most 80% of the ceiling to stay green without review).
- A new family or scenario starts with a measured baseline recorded before its threshold is
  enforced, and a threshold that is relaxed needs the reason in the commit and a note in the table.

### CI placement

| Tier                          | Runs                                                                                                                                                                                                                                                                                 | Content                            | Budget                            |
| ----------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------- | --------------------------------- |
| Fast (every push, Linux only) | `U`, `P` (1 024 cases), `M` (quick), `D`, `R` (seed and fuzz-corpus replay), `S` smoke (5 accounts, 24 virtual hours, 5 seeds per scenario of the catalog), `SEL-T-907`, `SEL-T-902` differential coverage                                                                           | Everything deterministic and short | 10 minutes                        |
| Nightly                       | `P` (100 000 cases), `S` full (7 virtual days, 50 seeds, sized per test: 2 000 account-windows per family for S02 and S03, 10 000 traces for SEL-T-416, the pairwise matrix and the core-triple factorial), `F` (30 min per target), `B` budgets, regret against the exact reference | Long simulations and fuzzing       | 3 hours on a machine with 8 cores |
| Weekly                        | `X` mutation gate, experiments `X1`..`X12` reruns, the full-factorial matrix with 200 seeds                                                                                                                                                                                          | Expensive evidence                 | 8 hours                           |

CI capacity is short (shared runners): these tests need only Linux and no network, and all long
work is in the nightly and weekly tiers; developers run the fast tier locally with the focused
`just test-rust-package-focused` targets of the crate before pushing.

<a id="sel-issues"></a>

### Recording failures

A failing seed is a defect report with its own reproduction. When a seed fails a property or a
threshold:

1. Minimize it: the harness shrinks the trace (drop events, shorten the horizon, reduce accounts)
   while the failure persists, and writes the minimized trace.
2. Commit the seed (`tests/seeds/<family>-<scenario>-<seed>.seed`) and the minimized trace to the
   regression corpus ([Replay](#sel-replay)). It then runs on every push.
3. File the issue in `issues/` of the owning specs repo, following
   [Recording Issues](https://github.com/metacraft-labs/metacraft-dev-guidelines/blob/latest/policies/recording-issues.md): sync first, search
   open and resolved issues, name the property or threshold that failed (`SEL-P-S02`, `FM-1`),
   cite the spec rule it violates, include the seed, the scenario id, the replay command and the
   commit, and say whether the mechanism or the threshold is at fault. The expectation is grounded in
   the requirement (`MAS-AREQ*`) or the invariant, not in the current behavior of the code.
4. A fix ships with the regression test (the committed seed counts only if it fails before the fix
   and passes after; revert the fix to prove it).

<a id="sel-catalog"></a>

## Test catalog

The planned tests, with their identifiers. Rust names are `test_sel_<name>`. The names of the
earlier design (`test_mas_sim_model_reachable_until_close` = SEL-T-416,
`test_mas_sim_surplus_still_depleted` = 417, `test_mas_sim_hold_decays_to_zero_at_close` = 418,
`test_mas_forecast_*` = 306 to 309, `test_mas_reserve_*` = 401 to 408, `test_mas_access_*` = 414 and 415,
`test_mas_select_*` = 601 to 604 and 614, `test_mas_parity_proxy_local` = 606,
`test_mas_concurrent_overshoot_bounded` = 412) are kept as aliases of these.

| ID        | Name                               | Layer   | Asserts                                                                                                                                                                                                                                                                                                                                                                           |
| --------- | ---------------------------------- | ------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| SEL-T-101 | gate_table_w1_to_w5                | U       | Worked scenarios W1 to W5 to the digit; equality admits                                                                                                                                                                                                                                                                                                                           |
| SEL-T-102 | gate_soundness_property            | P       | S01 over generated states including hostile numerics                                                                                                                                                                                                                                                                                                                              |
| SEL-T-103 | gate_numeric_edge_set              | U, P    | Every edge-set value gives the documented outcome (unusable, deny, saturate)                                                                                                                                                                                                                                                                                                      |
| SEL-T-104 | gate_monotonicity                  | P       | Admission is looser with more capacity and lower burn and stricter with more time left, for equal gate state (L12)                                                                                                                                                                                                                                                                |
| SEL-T-105 | gate_staleness_correction          | U, P    | The correction is applied, capped at the max age, never makes the gate looser                                                                                                                                                                                                                                                                                                     |
| SEL-T-106 | gate_availability_and_cap          | U       | `Unavailable` reasons; cap vs ceiling; max-age boundary at 15 min and 1 ms                                                                                                                                                                                                                                                                                                        |
| SEL-T-107 | gate_hysteresis_state              | U       | W9 sequence; absent state is open; clears after 10 min, at the last session's end and at the window reset                                                                                                                                                                                                                                                                         |
| SEL-T-108 | gate_sequential_slots              | U       | W16; each admitted slot joins the live set before the next test                                                                                                                                                                                                                                                                                                                   |
| SEL-T-109 | gate_eta_closed_form               | D       | $\Delta^\*$ equals the first admitting minute within 1 minute, open and closed (W20); clamp to $[0, T]$; the re-evaluation wins when totals cap a session                                                                                                                                                                                                                         |
| SEL-T-110 | interactive_gate_proceed_wait_exit | U       | W6, OD-25: with no admitted account the interactive gate offers proceed (least load, with the warning), wait (with the eta) or exit; named never refused; no TTY proceeds with the warning                                                                                                                                                                                        |
| SEL-T-111 | scheduled_queue_bounds             | U, S    | W7: wait, deferral, override at 5 h 30 min, backfill limit, audit events                                                                                                                                                                                                                                                                                                          |
| SEL-T-112 | proxy_admission_protocol           | U       | `launch_class`, `deferral_age_ms`, `409 remote_proxy_admission_deferred`, `selection_warning`, absent fields                                                                                                                                                                                                                                                                      |
| SEL-T-113 | ungated_bindings_counted           | U       | Named, affinity, hint and fallback bindings skip admission and join the live set                                                                                                                                                                                                                                                                                                  |
| SEL-T-114 | rebind_applies_gate                | U       | A runtime re-bind gates the alternates and fails open                                                                                                                                                                                                                                                                                                                             |
| SEL-T-115 | sim_breach_calibrated              | S       | FM-1 at 1x per family; S02                                                                                                                                                                                                                                                                                                                                                        |
| SEL-T-116 | sim_breach_degradation             | S       | FM-1 at 3x and 10x, monotone, ceiling effect of E20; S03                                                                                                                                                                                                                                                                                                                          |
| SEL-T-117 | sim_gate_vs_cap                    | S       | Gate never above the cap-only baseline; strictly lower in 80% of families                                                                                                                                                                                                                                                                                                         |
| SEL-T-118 | sim_gate_throughput                | S       | FM-10 throughput at least 0.9 of the clairvoyant gate                                                                                                                                                                                                                                                                                                                             |
| SEL-T-119 | sim_gate_flaps                     | S       | FM-6 flips per hour at 10% noise                                                                                                                                                                                                                                                                                                                                                  |
| SEL-T-120 | window_state_mapping               | U, P    | Closed, open, rolling and boundary windows; every millisecond-edge                                                                                                                                                                                                                                                                                                                |
| SEL-T-121 | default_burn_equals_cap            | U       | W5: a fresh account admits exactly the cap with no estimator                                                                                                                                                                                                                                                                                                                      |
| SEL-T-122 | gate_closed_idle_account           | U       | A denial on an idle account never closes it; a request larger than any budget is admitted with $E_c$ clamped on an idle closed row (SC-SP-09, SC-SP-10)                                                                                                                                                                                                                           |
| SEL-T-123 | eta_with_threshold                 | U       | W20 to the digit; $\theta = 1$ reduces to $b_c + \mu B$                                                                                                                                                                                                                                                                                                                           |
| SEL-T-124 | percent_window_equivalence         | U, P    | Operator ruling 2026-11-15 (via the campaign manager): a percent-only window ($\hat C_5 = 100$, points) gives the same decision (outcome, load, $\theta$, eta) as the absolute-capacity window with readings, capacity and burns scaled by one factor; table and property over random states                                                                                      |
| SEL-T-125 | at_cap_denial_is_never_a_fallback  | U       | Manager decision 2026-11-16 (`MAS-INV2`, `MAS-CON3`): the gate tests an account at its concurrency cap too; one it denies is on the denied list, no fallback at either site chooses it, and it counts for the no-pass rule (a scheduled launch waits, an interactive one reaches it only by the override); an account only at its cap keeps the shipped fallbacks                 |
| SEL-T-126 | weekly_gate_window_is_derived      | U, P    | `MAS-INV31`: a `present` candidate is gated on its 5-hour window, an `absent` one on its weekly window, an `unknown` one as before AL48; a 5-hour row appearing between two decisions moves the next decision to the 5-hour window; no stored mark exists (`acct-v` has none and is gated by its readings); MUT-107                                                               |
| SEL-T-127 | weekly_admission_rule              | U       | `MAS-AREQ9` worked case to the digit: `Ĉ_w = 100`, `rf`, `R`, live sessions with `b_i` and `d_i`, a candidate with `b_c` and `d_c`: admitted at equality, refused one point of quota short; a percent-only weekly row equals the absolute-capacity row (as `SEL-T-124`); MUT-109, MUT-112                                                                                         |
| SEL-T-128 | weekly_consumption_stops_at_reset  | U, P    | A session whose expected duration passes the reset counts `b_i * T_r`, not `b_i * d_i`; the same quota admits more sessions the nearer the reset; MUT-108                                                                                                                                                                                                                         |
| SEL-T-129 | weekly_gate_only_admits_in_stage_2 | U, P, S | `SEL-P-S32`, `MAS-INV32`: a candidate that stage 1 excluded stays excluded; the expiry boost never chooses a candidate the weekly gate refused; when every `absent` candidate is refused the outcome of `OD-25` applies and no fallback binds one; MUT-110                                                                                                                        |
| SEL-T-130 | weekly_gate_failsafe_cap           | U       | The fail-safe cap of an `absent` account is its own configured bound while the gate is available and the smaller of the configured cap and 2 while it is `Unavailable` (weekly reading older than `OD-41`, or no estimator level); MUT-111                                                                                                                                        |
| SEL-T-131 | weekly_admission_backtest          | R, S    | `X15`: the recorded series replayed with the weekly gate for `absent` accounts at fail-safe caps 25, 50, 100 and reserves 5%, 10%, 20%; the measures of `MAS-AREQ9`, interrupted sessions per account-week, and the measures (a), (b), (d) of `MAS-AREQ7`; vacuity guard: at least 1 000 decisions with an `absent` candidate, 100 refusals and 100 admissions by the weekly gate |
| SEL-T-132 | weekly_gate_site_parity            | D       | `MAS-CON1`, `SEL-P-L24`: the local launcher and the proxy host give the same decision and reason on the same fixture, and no binding refuses every `absent` candidate while one has headroom at the same quantile                                                                                                                                                                 |
| SEL-T-201 | estimator_total_function           | P, F    | `predict`, `refine`, `observe` never panic on any input                                                                                                                                                                                                                                                                                                                           |
| SEL-T-202 | hashing_properties                 | U, P    | Where description words are hashed (OD-6 allows hashing, embeddings and language models, any model subject to configuration): deterministic, keyed, signed, a different key changes buckets; no mechanism is required                                                                                                                                                             |
| SEL-T-203 | pinball_update                     | U       | W18 loss and gradient; 9:1 asymmetry                                                                                                                                                                                                                                                                                                                                              |
| SEL-T-204 | quantile_heads_not_crossing        | P       | The 0.9 head is at least the 0.5 head always                                                                                                                                                                                                                                                                                                                                      |
| SEL-T-205 | ladder_rungs_and_blend             | U       | Rung thresholds 10 and 30; blend weight $n/(n+20)$; rung 4 default                                                                                                                                                                                                                                                                                                                |
| SEL-T-206 | cold_start_curve                   | S       | X9: sessions to calibration; breach during warm-up no worse than the cap                                                                                                                                                                                                                                                                                                          |
| SEL-T-207 | burn_head_coverage                 | S       | FM-11 burn coverage and skill                                                                                                                                                                                                                                                                                                                                                     |
| SEL-T-208 | total_head_coverage                | S       | FM-11 total coverage, skill at least 0                                                                                                                                                                                                                                                                                                                                            |
| SEL-T-209 | progress_refine                    | U       | W17 total rule, below and above the median                                                                                                                                                                                                                                                                                                                                        |
| SEL-T-210 | live_burn_blend                    | U       | W17 blend at 10, 20 and 30 min; max semantics                                                                                                                                                                                                                                                                                                                                     |
| SEL-T-211 | campaign_aggregate                 | U       | W14 to the digit; $N = 1$ reduces to the single quantile                                                                                                                                                                                                                                                                                                                          |
| SEL-T-212 | censored_labels                    | U, P    | A killed session updates only when it exceeds the prediction                                                                                                                                                                                                                                                                                                                      |
| SEL-T-213 | drift_recovery                     | S       | Coverage returns within 100 sessions after a 4x regime change                                                                                                                                                                                                                                                                                                                     |
| SEL-T-214 | estimator_budgets                  | B       | B-3                                                                                                                                                                                                                                                                                                                                                                               |
| SEL-T-215 | no_words_stored                    | P       | Stored rows hold bucket counts only; no token text                                                                                                                                                                                                                                                                                                                                |
| SEL-T-216 | single_label_influence             | P       | A single label moves a prediction by at most the AdaGrad step                                                                                                                                                                                                                                                                                                                     |
| SEL-T-217 | bow_vs_ewma                        | S       | Experiment X1                                                                                                                                                                                                                                                                                                                                                                     |
| SEL-T-301 | mandatory_forecast                 | U       | Planned plus $\theta$ share plus plan spread; sum of quantile and deterministic part                                                                                                                                                                                                                                                                                              |
| SEL-T-302 | surplus_examples                   | U       | W8 three cases to the unit                                                                                                                                                                                                                                                                                                                                                        |
| SEL-T-303 | premature_ledger                   | U, S    | Multiplier after 2 of 4 cut-off weeks; decays; lowers outage probability on a planted under-forecast                                                                                                                                                                                                                                                                              |
| SEL-T-304 | censored_demand                    | U       | Denied attempts added; lower bound when absent                                                                                                                                                                                                                                                                                                                                    |
| SEL-T-305 | theta_estimation                   | S       | $\theta_M$ recovered from sessions that kept the model                                                                                                                                                                                                                                                                                                                            |
| SEL-T-306 | lognormal_vs_empirical             | S       | Experiment X2                                                                                                                                                                                                                                                                                                                                                                     |
| SEL-T-307 | forecast_backtest_coverage         | S       | $Q_{0.9}$ coverage within 5 points; $\sigma$ shrinkage under 20 origins                                                                                                                                                                                                                                                                                                           |
| SEL-T-308 | seasonal_and_cold_start            | S       | Recovers a known profile; flat shape under 28 days; level only under 3 days; none with no data                                                                                                                                                                                                                                                                                    |
| SEL-T-309 | exogenous_no_double_count          | U       | `scheduled:*` removed from baseline; absent exogenous is the base behavior                                                                                                                                                                                                                                                                                                        |
| SEL-T-310 | surplus_and_model_need_terms       | U       | `w_surplus`, `w_model_need` change scores only, never the candidate set                                                                                                                                                                                                                                                                                                           |
| SEL-T-311 | negative_surplus                   | U, S    | Discretionary last resort; mandatory unaffected; reported                                                                                                                                                                                                                                                                                                                         |
| SEL-T-312 | capacity_calibration               | U, P    | Theil-Sen fit, spread into $\sigma_L$, no calibration means no plan                                                                                                                                                                                                                                                                                                               |
| SEL-T-313 | background_drain                   | U       | Intervals dominated by outside usage dropped; enters the margin                                                                                                                                                                                                                                                                                                                   |
| SEL-T-314 | bucket_retention_keys              | U       | 90-day retention; rows keyed by model, not account                                                                                                                                                                                                                                                                                                                                |
| SEL-T-401 | reserve_worked_example             | U       | The design's example to the unit (210, 70, hold 210 on `a1`)                                                                                                                                                                                                                                                                                                                      |
| SEL-T-402 | floor_monotone                     | P       | Monotone in $q$ and in the forecast                                                                                                                                                                                                                                                                                                                                               |
| SEL-T-403 | hold_zero_at_last_checkpoint       | P       | Zero after the pool's last reset                                                                                                                                                                                                                                                                                                                                                  |
| SEL-T-404 | rolling_no_checkpoint              | U       | A rolling window yields none                                                                                                                                                                                                                                                                                                                                                      |
| SEL-T-405 | shared_window_cap                  | U, P    | Holds add and scale to capacity                                                                                                                                                                                                                                                                                                                                                   |
| SEL-T-406 | infeasible_flagged                 | U, P    | `reserve_infeasible`, cap at `max-hold-fraction`, unfunded amount                                                                                                                                                                                                                                                                                                                 |
| SEL-T-407 | single_account_hold                | U       | Held only when the forecast demands it                                                                                                                                                                                                                                                                                                                                            |
| SEL-T-408 | hold_flapping                      | S       | FM-6 transitions per account per window                                                                                                                                                                                                                                                                                                                                           |
| SEL-T-409 | placement_alternatives             | S       | Experiment X3                                                                                                                                                                                                                                                                                                                                                                     |
| SEL-T-410 | release_rules                      | U, S    | Each of the five release rules; 5% change threshold                                                                                                                                                                                                                                                                                                                               |
| SEL-T-411 | stale_plan_grace                   | U       | Honored to validity + 6 h, ignored after                                                                                                                                                                                                                                                                                                                                          |
| SEL-T-412 | overshoot_bounded                  | S       | Two selectors on stale plans overshoot by at most $m$                                                                                                                                                                                                                                                                                                                             |
| SEL-T-413 | newsvendor_q_star                  | U       | 0.9, 0.964, 0.978 and the 0.99 cap                                                                                                                                                                                                                                                                                                                                                |
| SEL-T-414 | access_precedence                  | U       | Five sources, strongest first                                                                                                                                                                                                                                                                                                                                                     |
| SEL-T-415 | denial_and_unknown                 | U       | Expiry at 7 days, cleared by 2xx; unknown neither exclusion nor supply                                                                                                                                                                                                                                                                                                            |
| SEL-T-416 | sim_reachable_until_close          | S       | S07, FM-4, FM-14 over 10 000 traces                                                                                                                                                                                                                                                                                                                                               |
| SEL-T-417 | sim_surplus_depleted               | S       | End-of-window waste no worse than plain `Auto` plus the held share                                                                                                                                                                                                                                                                                                                |
| SEL-T-418 | sim_hold_decays                    | S       | Hold zero at close                                                                                                                                                                                                                                                                                                                                                                |
| SEL-T-419 | plan_idempotent_convergent         | P, S    | L08 byte-identical plan; fixed point in 3 runs                                                                                                                                                                                                                                                                                                                                    |
| SEL-T-501 | pressure_with_horizon              | U       | Spec examples: 3.39 vs −0.50; saturation; zero when the ratio is not positive                                                                                                                                                                                                                                                                                                     |
| SEL-T-502 | achievability                      | U, P    | W11, boundary at 816 000, never below the physical bound                                                                                                                                                                                                                                                                                                                          |
| SEL-T-503 | life_anchor_and_mass_reset         | U       | W13; off-schedule detection thresholds (2 accounts, half, 10 min, 2 h, SC-PH-15)                                                                                                                                                                                                                                                                                                  |
| SEL-T-504 | overdue_boost                      | U, P    | Superseded by `SEL-T-515`..`SEL-T-523` (E28): the exponential boost, zero before the N-day target and under the 2% floor, bounded by `B`                                                                                                                                                                                                                                          |
| SEL-T-505 | overdue_vs_gate                    | U       | W10; boost never admits                                                                                                                                                                                                                                                                                                                                                           |
| SEL-T-506 | pace_function                      | U, P    | W12; deadband continuous; bounded by $\pm 2 W_{\text{pace}}$                                                                                                                                                                                                                                                                                                                      |
| SEL-T-507 | pace_stability                     | S       | No oscillation faster than the smoothing; fairness                                                                                                                                                                                                                                                                                                                                |
| SEL-T-508 | token_second_life                  | U       | Confirmed token anchors a new life; unconfirmed counts 0                                                                                                                                                                                                                                                                                                                          |
| SEL-T-509 | announced_reset_rule               | U       | Deadlines capped; token not cashed below benefit                                                                                                                                                                                                                                                                                                                                  |
| SEL-T-510 | sustained_overdue                  | U       | `horizon_too_aggressive` with the suggested horizon                                                                                                                                                                                                                                                                                                                               |
| SEL-T-511 | sim_time_to_deplete                | S       | FM-3                                                                                                                                                                                                                                                                                                                                                                              |
| SEL-T-512 | sim_waste_bound                    | S       | FM-2                                                                                                                                                                                                                                                                                                                                                                              |
| SEL-T-513 | horizon_overrides                  | U       | Per-agent, per-account, window cap, mid-window edit                                                                                                                                                                                                                                                                                                                               |
| SEL-T-514 | protected_account_horizon          | U       | Pressure on the discretionary view; no boost under the floor                                                                                                                                                                                                                                                                                                                      |
| SEL-T-601 | composition_order                  | P       | Order of stages; W19; S10 over weights; stage permutation changes the result                                                                                                                                                                                                                                                                                                      |
| SEL-T-602 | hard_exclusions                    | P       | S05 over generated candidate sets                                                                                                                                                                                                                                                                                                                                                 |
| SEL-T-603 | named_affinity_policy              | P, S    | Never overridden by gate, hold, boost; policy classes                                                                                                                                                                                                                                                                                                                             |
| SEL-T-604 | totality                           | P, S    | S06 over generated fleets with every mechanism failing                                                                                                                                                                                                                                                                                                                            |
| SEL-T-605 | reasons_and_audit                  | U       | Every decision has a reason variant; audit events carry ids only; status fields                                                                                                                                                                                                                                                                                                   |
| SEL-T-606 | site_parity                        | D       | The parity fixture and the documented differences                                                                                                                                                                                                                                                                                                                                 |
| SEL-T-607 | byte_identical                     | B       | Same inputs, same bytes, threads 1, 4, 16                                                                                                                                                                                                                                                                                                                                         |
| SEL-T-608 | permutation_invariance             | M       | MR-3 with the tie-break documented                                                                                                                                                                                                                                                                                                                                                |
| SEL-T-609 | rename_invariance                  | M       | MR-5                                                                                                                                                                                                                                                                                                                                                                              |
| SEL-T-610 | unit_scale_invariance              | M       | MR-2                                                                                                                                                                                                                                                                                                                                                                              |
| SEL-T-611 | time_shift_invariance              | M       | MR-4 including DST                                                                                                                                                                                                                                                                                                                                                                |
| SEL-T-612 | tenant_non_interference            | M       | MR-8; keys carry `org_id`                                                                                                                                                                                                                                                                                                                                                         |
| SEL-T-613 | running_sessions_not_moved         | S       | S04 over random event sequences                                                                                                                                                                                                                                                                                                                                                   |
| SEL-T-614 | mid_session_switch                 | U, S    | Re-bind inside the pool; scarce model counts as pinned                                                                                                                                                                                                                                                                                                                            |
| SEL-T-615 | waitout_interplay                  | U, S    | Wait vs switch at the threshold; alternates by stages 1 to 4                                                                                                                                                                                                                                                                                                                      |
| SEL-T-616 | fairness                           | S       | FM-8                                                                                                                                                                                                                                                                                                                                                                              |
| SEL-T-617 | alias_and_identity                 | U       | Alias table; unresolvable id verbatim, never merged                                                                                                                                                                                                                                                                                                                               |
| SEL-T-618 | regret_vs_offline                  | D, S    | FM-5                                                                                                                                                                                                                                                                                                                                                                              |
| SEL-T-619 | missing_inputs                     | U, F    | Each input missing or corrupt: the neutral behavior                                                                                                                                                                                                                                                                                                                               |
| SEL-T-620 | two_selectors_same_snapshot        | S       | Overshoot bound; serialization at the proxy                                                                                                                                                                                                                                                                                                                                       |
| SEL-T-621 | queue_backfill_starvation          | S       | L02, L03, FM-7                                                                                                                                                                                                                                                                                                                                                                    |
| SEL-T-622 | mode_semantics                     | U       | `off` changes nothing, `advise` computes and shows only, `enforce` applies; defaults `enforce`, except Codex entitlement and claims, which default `advise` (OD-4, OD-16, OD-32)                                                                                                                                                                                                  |
| SEL-T-623 | class_order_and_mandatory          | S, U    | L16: class order, backfill across classes bounded by 10 bypasses, mandatory wait with saturating discretionary load (SC-WL-23 to SC-WL-25)                                                                                                                                                                                                                                        |
| SEL-T-624 | plan_lineage_aba                   | P, S    | S16 over delivery orders of plans; SC-FM-15, SC-FM-17, SC-AD-09                                                                                                                                                                                                                                                                                                                   |
| SEL-T-625 | multi_site_budget                  | U, S    | W21: margin for visible sites, shares for invisible ones; the two-process local atomicity (SC-WL-21, SC-SP-11)                                                                                                                                                                                                                                                                    |
| SEL-T-626 | opening_idempotent                 | U, S, D | S17: retry, interleavings, capability advertisement, `409` only to non-interactive (SC-SP-12 to SC-SP-14)                                                                                                                                                                                                                                                                         |
| SEL-T-627 | account_removal_safety             | U, S    | L17: no hold, row or reservation refers to a removed account (SC-FT-03, SC-FT-22)                                                                                                                                                                                                                                                                                                 |
| SEL-T-628 | bounded_state                      | S, P, B | S15: queue depth, 30-day state, no growth with trace length (SC-WL-26, SC-WL-27)                                                                                                                                                                                                                                                                                                  |
| SEL-T-629 | wait_witness                       | U, S    | L18: every eta is finite and honoured; exhaustive over small state spaces (up to 3 accounts and 4 sessions)                                                                                                                                                                                                                                                                       |
| SEL-T-701 | oracle_disagreement                | U, S    | SC-OR-01, 10, 11; contradiction recorded                                                                                                                                                                                                                                                                                                                                          |
| SEL-T-702 | lag_sweep                          | S       | Breach share against lag 0 to 30 min                                                                                                                                                                                                                                                                                                                                              |
| SEL-T-703 | readings_hygiene                   | U, P, M | Duplicates, reorder, future-dated, monotone used share                                                                                                                                                                                                                                                                                                                            |
| SEL-T-704 | clock_skew                         | D, S    | SC-OR-07                                                                                                                                                                                                                                                                                                                                                                          |
| SEL-T-705 | dst_timezone                       | U       | SC-OR-08                                                                                                                                                                                                                                                                                                                                                                          |
| SEL-T-706 | foreign_account_observation        | U       | Deleted or foreign accounts dropped                                                                                                                                                                                                                                                                                                                                               |
| SEL-T-707 | payload_fuzz                       | F       | Every target of L-f                                                                                                                                                                                                                                                                                                                                                               |
| SEL-T-708 | hint_clamp                         | U, F    | Lower clamp, version check, bounded influence                                                                                                                                                                                                                                                                                                                                     |
| SEL-T-709 | fabricated_observations            | S       | SC-AD-01, 02, 07                                                                                                                                                                                                                                                                                                                                                                  |
| SEL-T-710 | dropout_recovery                   | S       | SC-FM-01, FM-11; L10                                                                                                                                                                                                                                                                                                                                                              |
| SEL-T-711 | pairwise_matrix                    | S       | The covering array of [Oracle model](#sel-oracles)                                                                                                                                                                                                                                                                                                                                |
| SEL-T-712 | credit_rule                        | U, P, S | SC-OR-17: the maximum stands, the 30-minute age and the confirmation, `window_credit`                                                                                                                                                                                                                                                                                             |
| SEL-T-713 | time_semantics                     | U, D, S | SC-TM-01 to SC-TM-07: VM resume, leap second, skew, horizon across daylight saving, reset at `now`                                                                                                                                                                                                                                                                                |
| SEL-T-714 | fan_out                            | S       | SC-WL-20: eightfold burn within a session, observed-rate window sweep                                                                                                                                                                                                                                                                                                             |
| SEL-T-715 | estimator_collision_poison         | S       | SC-AD-13, SC-ES-06: bounded step and bounded collision bias                                                                                                                                                                                                                                                                                                                       |
| SEL-T-801 | advisor_diagnosis                  | U       | W15 and the table                                                                                                                                                                                                                                                                                                                                                                 |
| SEL-T-802 | advisor_cause_split                | S       | Waits attributed to the right cause                                                                                                                                                                                                                                                                                                                                               |
| SEL-T-803 | advisor_deadband                   | P       | No flip inside the deadband                                                                                                                                                                                                                                                                                                                                                       |
| SEL-T-804 | advisor_insufficient_data          | U       | No recommendation under 3 days                                                                                                                                                                                                                                                                                                                                                    |
| SEL-T-805 | advisor_lever_costs                | U       | Lowest cost per unit removed                                                                                                                                                                                                                                                                                                                                                      |
| SEL-T-806 | advisor_scarce_pool                | U       | Remove-account refused when it would leave a pool infeasible                                                                                                                                                                                                                                                                                                                      |
| SEL-T-807 | advisor_replay                     | S       | Replay within 20% of simulated outcome                                                                                                                                                                                                                                                                                                                                            |
| SEL-T-808 | advisor_accuracy                   | S       | FM-13                                                                                                                                                                                                                                                                                                                                                                             |
| SEL-T-901 | mutation_gate                      | X       | Score at least 90%, must-kill list 100%                                                                                                                                                                                                                                                                                                                                           |
| SEL-T-902 | coverage_gate                      | B       | The table of [Code coverage thresholds](#sel-coverage)                                                                                                                                                                                                                                                                                                                            |
| SEL-T-903 | performance_budgets                | B       | B-1, B-2, B-4, B-6                                                                                                                                                                                                                                                                                                                                                                |
| SEL-T-904 | determinism_corpus                 | B       | Golden decisions byte-equal; B-5                                                                                                                                                                                                                                                                                                                                                  |
| SEL-T-905 | seed_corpus_replay                 | R       | Every committed seed passes                                                                                                                                                                                                                                                                                                                                                       |
| SEL-T-906 | report_contract                    | U       | Metric records validate against `sel.metric.v1`                                                                                                                                                                                                                                                                                                                                   |
| SEL-T-907 | no_wall_clock_lint                 | U       | No wall clock, sleep or unseeded RNG in test crates (the `selection-bench` timing crate excepted)                                                                                                                                                                                                                                                                                 |
| SEL-T-908 | metamorphic_harness_selftest       | M       | The harness detects a planted violation of each relation                                                                                                                                                                                                                                                                                                                          |
| SEL-T-909 | content_canary                     | P       | S08 canary never reaches decisions, logs or rows                                                                                                                                                                                                                                                                                                                                  |
| SEL-T-910 | numeric_edge_sweep                 | P, F    | The numeric edge set over every public function                                                                                                                                                                                                                                                                                                                                   |

<a id="sel-mapping"></a>

## Test-first mapping

Milestones will be derived from these tables; none is written here. Read each table from the left:
the statement to prove, then the property, test and experiment that prove it.

### Requirements and constraints

| Requirement                           | Properties                                                                | Tests                                                              | Fleet metrics                  | Experiments    |
| ------------------------------------- | ------------------------------------------------------------------------- | ------------------------------------------------------------------ | ------------------------------ | -------------- |
| `MAS-AREQ1` model access kept         | S07, S11, S16, L04, L08, L12, L16, L17                                    | 401 to 419, 301 to 314, 416, 311, 623, 624, 627                    | FM-4, FM-14                    | X2, X3         |
| `MAS-AREQ2` no 5-hour breach          | S01, S02, S03, S10, S17, L07, L14                                         | 101 to 123, 201 to 217, 115 to 119, 625, 626, 702, 709             | FM-1, FM-6, FM-9, FM-10, FM-11 | X1, X4, X5, X9 |
| `MAS-AREQ3` capacity not wasted       | L05, L06, L11, L13, L12                                                   | 501 to 514, 511, 512, 616                                          | FM-2, FM-3, FM-8               | X6, X10        |
| `MAS-AREQ4` no launch stranded        | S05, S06, S09, S12, S14, S15, S17, L01, L02, L03, L09, L10, L16, L17, L18 | 110 to 114, 111, 601 to 604, 619, 621, 623, 626 to 629, 701 to 715 | FM-7, FM-9, FM-12              | X7             |
| `MAS-AREQ5` imbalance reported        | L15                                                                       | 801 to 808                                                         | FM-13                          | X8             |
| `MAS-AREQ7` expiry ordering           | S31, L22                                                                  | 515 to 523                                                         | FM-23                          | X14            |
| `MAS-CON1` same outcome both sites    | S13, S16                                                                  | 606, 607, 608 to 611, 624, 704, 713, 904                           | none                           | none           |
| `MAS-CON2` metadata, tenancy          | S08, S09                                                                  | 612, 909, 707, 708, 215, 706, 715                                  | none                           | none           |
| `MAS-CON3` priority order             | S10                                                                       | 505, 601                                                           | none                           | none           |
| `MAS-CON4` review-bench optional      | S06                                                                       | 309, 619                                                           | none                           | none           |
| `MAS-CON5` running sessions not moved | S04                                                                       | 613, 114, 113                                                      | none                           | none           |

### Design invariants

| Invariant                                               | Tests                          |
| ------------------------------------------------------- | ------------------------------ |
| `MAS-INV1` composition order                            | 601 (MUT-20), 602, 603         |
| `MAS-INV2` 5-hour dominates boosts                      | 505, 601, 504 (MUT-23)         |
| `MAS-INV3` new bindings only                            | 613, 114, 410                  |
| `MAS-INV4` fail open                                    | 106, 604, 619, 121, 622        |
| `MAS-INV5` policy and operator choices                  | 603, 113, 602                  |
| `MAS-INV6` liveness shape                               | 110, 111, 604, 621, 629        |
| `MAS-INV7` one library, deterministic                   | 606, 607, 608 to 611, 904, 907 |
| `MAS-INV8` explained, metadata only                     | 605, 909                       |
| `MAS-INV9` quota counted once                           | 401, 405, 406, 514             |
| `MAS-INV10` bounded influence                           | 707, 708, 709, 216, 504        |
| `MAS-INV11` idempotent plan                             | 419, 410, 408                  |
| `MAS-INV12` unreachable reported                        | 502, 510, 513                  |
| `MAS-INV13` idempotent opening                          | 626, 625, 628                  |
| `MAS-INV14` plan lineage monotone                       | 624, 411, 419                  |
| `MAS-INV15` bounded state and removal                   | 628, 627, 623                  |
| `MAS-INV28` expiry ordering only reorders               | 517, 521                       |
| `MAS-INV29` the hub holds no state outside its database | 911 to 915                     |

### Design elements (hypotheses)

| Element                       | Tests                        | Experiments | Threshold and fallback                                                           |
| ----------------------------- | ---------------------------- | ----------- | -------------------------------------------------------------------------------- |
| E1 access map                 | 414, 415, 438, 439, 617, 701 | none        | Precedence exact; plain `Auto`                                                   |
| E2 forecast                   | 306, 307, 308, 312, 313, 314 | X2          | Coverage within 5 points; empirical quantile, then no plan                       |
| E3 newsvendor                 | 413                          | X3          | Beats fixed 0.9 or constant kept                                                 |
| E4 floor placement            | 401, 409, 416, 417           | X3          | Reachability at least $q - 0.02$; spread, then per-account                       |
| E5 hysteresis                 | 408, 410                     | X5          | Transitions bound; wider band                                                    |
| E6 mandatory and surplus      | 301 to 304, 310, 311         | none        | Examples exact; base floor                                                       |
| E7 estimator                  | 201 to 217                   | X1, X9      | FM-11; rungs 2 to 4, cap                                                         |
| E8 progress and live burn     | 209, 210, 116                | none        | No worse than without; launch-time quantile                                      |
| E9 admission formula          | 101 to 106, 109, 115 to 118  | X4          | FM-1, FM-10; `Unavailable` (cap)                                                 |
| E10 gate hysteresis           | 107, 119, 122                | X5          | FM-6; no state                                                                   |
| E11 interactive and queue     | 110 to 114, 621, 623, 629    | X7          | AREQ4 measures; override on least load                                           |
| E12 horizon                   | 501 to 503, 511 to 514       | X6          | FM-2 with breach unchanged; full-window pressure                                 |
| E13 overdue boost             | 504, 505, 511                | X6          | FM-3; weight 0                                                                   |
| E14 pace                      | 506, 507                     | X6          | FM-8; weight 0                                                                   |
| E15 resets and tokens         | 503, 508, 509                | X10         | No false overdue; ignore                                                         |
| E16 planner owner             | 411, 412, 620, 419, 624, 625 | none        | Overshoot at most $m$; per-site plans                                            |
| E17 capture-session fields    | 112, 606, 708, 626           | none        | Parity; absent fields mean defaults                                              |
| E18 advisor signals           | 801 to 804, 808              | X8          | FM-13; raw signals                                                               |
| E19 lever models              | 805 to 807                   | X8          | Replay within 20%; stage 1 only                                                  |
| E20 concurrency ceiling       | 116, 106, 117                | X4          | Ceiling cuts 10x breach by a third and is no worse than the cap; a lower ceiling |
| E28 exponential overdue boost | 515 to 523                   | X14         | FM-23; boost neutral                                                             |

### Rules of the design text

| Rule    | Statement (short)                                                         | Tests         |
| ------- | ------------------------------------------------------------------------- | ------------- |
| MAS-B01 | Access sources in order operator, denial, limit scope, observed use, plan | 414           |
| MAS-B02 | Denials expire in 7 days; a 2xx or tier change clears them                | 415           |
| MAS-B03 | `unknown` is neither exclusion nor supply                                 | 415           |
| MAS-B04 | Canonical model id; unresolvable kept verbatim                            | 617           |
| MAS-B05 | Scarce: pool at most $k$ or floor positive                                | 407, 401      |
| MAS-B06 | Capacity is the minimum over binding windows; Theil-Sen calibration       | 312, 405      |
| MAS-B07 | Shared windows add and scale                                              | 405           |
| MAS-B08 | Winsorize p99, shape shrinkage, lognormal quantile, intermittent fallback | 307, 306      |
| MAS-B09 | Confidence and cold start                                                 | 308           |
| MAS-B10 | 90-day buckets keyed by model                                             | 314           |
| MAS-B11 | Floor formula, checkpoints, arrivals, rolling and unreliable resets       | 401, 404, 402 |
| MAS-B12 | Probability claim per binding checkpoint                                  | 416           |
| MAS-B13 | Placement latest reset first, ties                                        | 401, 409      |
| MAS-B14 | A hold counts only up to $Q(t, r_a)$                                      | 401           |
| MAS-B15 | Pinned traffic draws all; other traffic stops at the hold                 | 601, 401      |
| MAS-B16 | Hold change applied above 5% of $c_a$                                     | 410           |
| MAS-B17 | Release rules                                                             | 410           |
| MAS-B18 | Reserve only to $\min(c_a, F)$; end-of-window depletion preserved         | 417, 418      |
| MAS-B19 | Discretionary view for non-pinned slots                                   | 514, 601      |
| MAS-B20 | Token arrival only when confirmed; concentrate-to-unlock condition        | 508           |
| MAS-B21 | $q^\*$ derivation, cap 0.99, $\rho$ from the previous run                 | 413           |
| MAS-B22 | Access exclusion rule                                                     | 415, 603      |
| MAS-B23 | Holders last resort, band 1.5 draws, `ReserveBreached`                    | 601, 408, 604 |
| MAS-B24 | Model need term                                                           | 310           |
| MAS-B25 | Reason variants on both enums; parity                                     | 605, 606      |
| MAS-B26 | Mid-session model switch                                                  | 614           |
| MAS-B27 | Affinity and wait-out unchanged                                           | 613, 615      |
| MAS-B28 | Observability fields and metrics                                          | 605           |
| MAS-B29 | One library, planner owner, cadence                                       | 419, 620      |
| MAS-B30 | Model hint at the proxy                                                   | 112, 606      |
| MAS-B31 | Policy classes                                                            | 603           |
| MAS-B32 | In-flight margin $m$                                                      | 412           |
| MAS-B33 | Staleness grace                                                           | 411           |
| MAS-B34 | Cross-tenant safety                                                       | 612           |
| MAS-B35 | Exogenous demand and value weight                                         | 309           |
| MAS-B36 | Modes off, advise, enforce                                                | 622           |
| MAS-N01 | Gate formula and admit test                                               | 101, 102      |
| MAS-N02 | Projected spend with total cap                                            | 101, 102      |
| MAS-N03 | Staleness correction                                                      | 105           |
| MAS-N04 | Availability, cap and ceiling                                             | 106           |
| MAS-N05 | Window state mapping                                                      | 120           |
| MAS-N06 | Reading hygiene                                                           | 703, 701, 103 |
| MAS-N07 | Closed state hysteresis                                                   | 107           |
| MAS-N08 | Sequential slots                                                          | 108           |
| MAS-N09 | Interactive flow                                                          | 110           |
| MAS-N10 | Scheduled flow, eta, backfill, override                                   | 109, 111, 621 |
| MAS-N11 | Proxy answers                                                             | 112           |
| MAS-N12 | Ungated bindings                                                          | 113           |
| MAS-N13 | Re-bind                                                                   | 114           |
| MAS-N14 | Estimator ladder                                                          | 205, 121      |
| MAS-N15 | Features and hashing                                                      | 202, 215      |
| MAS-N16 | Pinball quantile heads                                                    | 203, 204      |
| MAS-N17 | Progress and live burn                                                    | 209, 210      |
| MAS-N18 | Campaign aggregate                                                        | 211           |
| MAS-N19 | Labels and censoring                                                      | 212           |
| MAS-N20 | Mandatory forecast                                                        | 301           |
| MAS-N21 | Projected surplus                                                         | 302, 311      |
| MAS-N22 | Premature-depletion ledger                                                | 303, 304      |
| MAS-N23 | Surplus-aware choice                                                      | 310           |
| MAS-N24 | Horizon in the pressure term                                              | 501, 513, 514 |
| MAS-N25 | Achievability and reporting                                               | 502           |
| MAS-N26 | Life anchor                                                               | 503           |
| MAS-N27 | Overdue boost and sustained overdue                                       | 504, 505, 510 |
| MAS-N28 | Pace term                                                                 | 506, 507      |
| MAS-N29 | Tokens and mass resets                                                    | 508, 509, 503 |
| MAS-N30 | Advisor stages                                                            | 801 to 808    |
| MAS-N31 | Burn hint clamp                                                           | 708           |
| MAS-N32 | Launch class and deferral fields                                          | 112           |
| MAS-N33 | Mechanism switches default off                                            | 622           |
| MAS-N34 | Closed-state release: last session ends, window resets, idle never closes | 122, 107      |
| MAS-N35 | Eta with the threshold $\theta$; the re-evaluation wins                   | 123, 109      |
| MAS-N36 | Early reset and credit rule for the used-share maximum                    | 712           |
| MAS-N37 | Class order, deferral age, bounded backfill across classes, queue depth   | 623, 628      |
| MAS-N38 | Plan lineage `(owner, term, epoch)`                                       | 624           |
| MAS-N39 | Multi-site budget (margin or shares) and atomic local admission           | 625           |
| MAS-N40 | Opening idempotence, capability advertisement, error code                 | 626           |
| MAS-N41 | Privacy rules of the description features                                 | 215, 909      |
| MAS-N42 | Removal leaves no hold, row or reservation                                | 627           |
| MAS-N43 | Off-schedule reset threshold of 2 h                                       | 503, 713      |
| MAS-N44 | Re-bound session is gated with its observed burn                          | 114, 613      |

### Cross-cutting tests

Tests whose subject is the harness or a group of properties, not one requirement.

| Tests              | Subject                                                                               |
| ------------------ | ------------------------------------------------------------------------------------- |
| 608 to 611         | Metamorphic relations MR-3, MR-5, MR-2, MR-4 (permutation, rename, scale, time shift) |
| 618                | Regret against the exact reference (FM-5)                                             |
| 901, 902           | Mutation gate and coverage gate                                                       |
| 903, 904           | Performance budgets and the determinism corpus                                        |
| 905, 906, 908, 910 | Seed corpus replay, report contract, metamorphic self-test, numeric edge sweep        |

## Open questions for the reviewer

> **Decided 2026-11-14** (OD-8, approved by the operator: ratchet): thresholds. The ceilings of [Fleet metrics](#sel-metrics) are first
> guesses; they should be set by the first baseline runs, with the ratchet rule. Is the rule (measured
> upper bound times 1.25, only downward) acceptable, or does the operator want to fix the ceilings now? Answer: ratchet (OD-8).
>
> **Decided 2026-11-14** (OD-7, approved by the operator: no solver dependency): the exact reference is a small branch-and-bound written in Rust (no
> dependency, at most 12 sessions), which the nightly tier runs. The larger check (48 sessions)
> would add a mixed-integer solver as a test-only dependency (HiGHS from nixpkgs, or a pure-Rust
> crate), skipped where absent. Is that optional dependency acceptable, or should the reference stay at the 12-session search? Answer: it stays at the 12-session search (OD-7).
>
> **Decided 2026-11-14** (OD-9 in the [consolidated table](Credentials-Management.md#mas-operator-decisions), approved by the operator: record): recorded traces. They need the per-session labels of the data-contract
> questions 15 to 18; until then every threshold rests on synthetic generators whose realism is
> itself untested. Should a first recording campaign (metadata only, 2 weeks) be scheduled before the thresholds are frozen? Answer: yes (OD-9).

## Implementation

None yet. This is a test design for the planned crates `ah-capacity-planner` and `selection-sim`
and for the selection code in
[crates/ah-credentials/src/selection.rs](../crates/ah-credentials/src/selection.rs) and
[crates/llm-api-proxy/src/remote/selection.rs](../crates/llm-api-proxy/src/remote/selection.rs).
The existing proxy integration tests stay as they are
([Remote-LLM-Proxy-Account-Selection.md § Key Integration Tests](Remote-LLM-Proxy-Account-Selection.md#key-integration-tests)).

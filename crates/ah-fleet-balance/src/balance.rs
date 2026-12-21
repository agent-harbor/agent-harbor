// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The snapshot: the four supplies per capacity pool, the fleet total, the
//! perishable surplus and the popup's fleet rows, from one set of inputs
//! (Balance-Model.md, Capacity pools; The four supplies; Snapshot additions).

use std::collections::{BTreeMap, BTreeSet};

use ah_rest_api_contract::fleet_balance::{
    AccountRow, AccountVerdict, BalanceState, ExecutorOwnership, ExecutorRow, FleetAccounts,
    FleetBalanceSnapshot, FleetMachines, FleetRows, FleetWork, HostRoomStatus, MachineEntry,
    OperatorBlock, OperatorVerdict, PerishableSurplus, PoolBalance, RentedOwnership, TotalBalance,
    UnknownInputs, WaitingOnOperator,
};
use chrono::{DateTime, Utc};

use crate::compute::{HostThresholds, effective_verdict, executor_compute};
use crate::config::{BalanceConfig, hours, seconds};
use crate::inference::{account_sessions, contributes, quota_resetting_unused};
use crate::inputs::{AccountSignal, AccountStatus, BalanceInputs, ExecutorInput};
use crate::operator::{OperatorSupply, forecast_covers, operator_supply};
use crate::pools::RequirementClass;
use crate::state::{StateHysteresis, Supplies, classify, deficit_sessions};
use crate::{ModelError, round2};

/// `fleet.machines.executors` lists every executor only up to this many.
const MAX_LISTED_EXECUTORS: usize = 6;

/// The balance model: its configuration and the one piece of state it keeps
/// between snapshots, the per-pool state hysteresis.
///
/// Everything else is a pure function of the inputs and `now`, so the server
/// keeps one `BalanceModel` and calls [`BalanceModel::snapshot`] once per
/// sample.
#[derive(Debug, Clone)]
pub struct BalanceModel {
    config: BalanceConfig,
    hysteresis: StateHysteresis,
}

impl BalanceModel {
    /// A model with `config`, which is validated.
    pub fn new(config: BalanceConfig) -> Result<Self, ModelError> {
        config.validate()?;
        let hysteresis = StateHysteresis::new(config.window);
        Ok(Self { config, hysteresis })
    }

    /// The configuration.
    pub fn config(&self) -> &BalanceConfig {
        &self.config
    }

    /// The snapshot of `inputs` at `now`.
    ///
    /// The supplies and throughput are current; each pool's `state` is the
    /// one that has held for `fleet.balance.window`, and `deficit_sessions`
    /// is computed for that state from the current supplies. The breakdown
    /// arrays (`accounts`, `executors`) are always filled; a response passes
    /// the snapshot through `FleetBalanceSnapshot::with_detail`.
    ///
    /// Invalid inputs are refused before anything is recorded, so a refused
    /// sample does not advance the hysteresis.
    pub fn snapshot(
        &mut self,
        inputs: &BalanceInputs,
        now: DateTime<Utc>,
    ) -> Result<FleetBalanceSnapshot, ModelError> {
        let computed = compute(&self.config, inputs, now)?;
        let mut pools = Vec::with_capacity(computed.pools.len());
        for pool in computed.pools {
            let held = self.hysteresis.observe(&pool.id, pool.current_state, now);
            // An unknown backlog is reported at once: a held state such as
            // `backlog` cannot stand beside a `null` backlog, and no deficit
            // can be computed from it (Balance-Model.md, Backlog supply `B`,
            // decided 2026-11-27). The hysteresis still records the
            // observation, so the held state returns at once with the source.
            let state = if pool.supplies.backlog.is_none() {
                BalanceState::Unknown
            } else {
                held
            };
            pools.push(PoolBalance {
                deficit_sessions: deficit_sessions(state, &pool.supplies).map(round2),
                state,
                pool: pool.id,
                label: pool.label,
                compute: pool.supplies.compute,
                inference: pool.supplies.inference,
                backlog: pool.supplies.backlog,
                operator: pool.supplies.operator,
                throughput: pool.supplies.throughput(),
                waiting_on_operator: pool.waiting,
                unknown: pool.unknown,
            });
        }
        self.hysteresis.retain(pools.iter().map(|p| p.pool.as_str()));
        Ok(FleetBalanceSnapshot {
            at: now,
            horizon_hours: self.config.horizon_hours(),
            sample_interval_seconds: whole_seconds_at_least_one(self.config.sample_interval),
            pools,
            total: computed.total,
            perishable: computed.perishable,
            fleet: computed.fleet,
            accounts: Some(computed.account_rows),
            executors: Some(computed.executor_rows),
            operator: Some(computed.operator),
            inference: None,
            away_waste: None,
        })
    }
}

/// `interval` in whole seconds, rounded up and at least 1, as the snapshot
/// serves `sample_interval_seconds`: the schema's minimum is 1
/// (`specs/Schemas/fleet-balance-snapshot.v1.schema.json`), and the event
/// throttle reads 0 as no interval at all. A sub-second interval, which only
/// tests configure, is served as 1 (verifier finding F4, 2026-12-09).
/// `validate` refuses an interval whose seconds do not fit a `u32`.
fn whole_seconds_at_least_one(interval: chrono::Duration) -> u32 {
    let millis = interval.num_milliseconds().max(1);
    // `millis` is positive, so this is the ceiling of `millis / 1000`.
    let seconds = (millis + 999) / 1000;
    u32::try_from(seconds).unwrap_or(u32::MAX)
}

/// One pool before the hysteresis.
struct ComputedPool {
    id: String,
    label: String,
    supplies: Supplies,
    current_state: BalanceState,
    waiting: WaitingOnOperator,
    unknown: UnknownInputs,
}

struct Computed {
    pools: Vec<ComputedPool>,
    total: TotalBalance,
    perishable: Vec<PerishableSurplus>,
    fleet: FleetRows,
    account_rows: Vec<AccountRow>,
    executor_rows: Vec<ExecutorRow>,
    operator: OperatorBlock,
}

/// Per-pool accumulators.
#[derive(Default)]
struct PoolAcc {
    class: RequirementClass,
    /// The pool id, [`RequirementClass::pool_id`].
    id: String,
    running: u32,
    ready: u32,
    waiting: WaitingOnOperator,
    /// Running plus the exact (unrounded) share of spare sessions.
    compute: f64,
    /// Executors that are members of the pool, any verdict (see the
    /// membership rule in `compute`).
    executors: u32,
    unknown_executors: u32,
}

impl PoolAcc {
    /// The pools reported: `any`, and every class with ready, running or
    /// waiting work, or with a member executor.
    ///
    /// A pool whose only work waits on the operator is reported too, as
    /// Balance-Model.md, Capacity pools, says since the operator's decision
    /// of 2026-11-27, so `total.waiting_on_operator` and
    /// `fleet.work.waiting_on_operator` stay the sums over the pools (the
    /// contract checker's `check_total` in `ah-rest-api-contract`'s
    /// `fleet_balance_fixtures` test holds them equal). Such a pool has no
    /// supply, so its state is `balanced` by the ordinary rules.
    fn reported(&self) -> bool {
        self.class.is_any()
            || self.ready > 0
            || self.running > 0
            || waiting_sum(self.waiting) > 0
            || self.executors > 0
    }

    /// The weight of the pool's share of the fleet-wide supplies: its
    /// running and ready work, `B`. While the ready work is unknown its
    /// `ready` was not read (it is 0 here), so the weight is the running
    /// work alone, the part of `B` that is known; the pool's `backlog` is
    /// then reported as `null`, not as this weight ([`compute`]).
    fn work(&self) -> f64 {
        f64::from(self.running) + f64::from(self.ready)
    }
}

/// Everything but the hysteresis.
fn compute(
    config: &BalanceConfig,
    inputs: &BalanceInputs,
    now: DateTime<Utc>,
) -> Result<Computed, ModelError> {
    validate(inputs)?;
    let horizon = config.horizon_hours();
    let effective = effective_inputs(inputs, now, horizon);
    let inputs = &effective;
    let thresholds = HostThresholds {
        min_headroom: config.capacity.min_headroom,
        full_memory: config.capacity.full_memory,
    };

    let ready_known = inputs.ready_work_known;
    let mut pools = pools_of(inputs)?;

    // Compute: running sessions count in their own class's pool; spare
    // sessions are split across the pools the executor satisfies in
    // proportion to their ready work, so each executor is counted once.
    let mut executor_rows = Vec::with_capacity(inputs.executors.len());
    let mut unknown_executors_total = 0u32;
    for executor in &inputs.executors {
        // Membership is structural for every verdict (name, version,
        // attributes, scope; not health): it counts the executor in its
        // pools' executors and, when unknown or offline, `unknown.executors`,
        // the unknown-limit's denominator and numerator. Feature health gates
        // only where a `room` or `ok` executor's spare may go: a `Degraded`
        // or `Unavailable` feature takes no new work (the placement matcher
        // accepts only `Available`), so its pools receive none of the spare.
        let satisfied: Vec<usize> = pools
            .iter()
            .enumerate()
            .filter(|(_, p)| p.class.is_structurally_satisfied_by(&executor.features))
            .map(|(i, _)| i)
            .collect();
        let spare_targets: Vec<usize> = satisfied
            .iter()
            .copied()
            .filter(|&i| pools[i].class.is_satisfied_by(&executor.features))
            .collect();
        for &i in &satisfied {
            pools[i].executors += 1;
        }
        let contribution = executor_compute(
            executor,
            inputs.fleet_footprint.as_ref(),
            &config.footprint,
            &thresholds,
        );
        let sessions = match &contribution {
            Some(c) => {
                for (class, n) in &executor.running {
                    let i = pool_index(&pools, class)?;
                    pools[i].compute += f64::from(*n);
                }
                split_spare(&mut pools, &spare_targets, c.spare);
                f64::from(c.sessions())
            }
            None => {
                unknown_executors_total += 1;
                for &i in &satisfied {
                    pools[i].unknown_executors += 1;
                }
                0.0
            }
        };
        executor_rows.push(ExecutorRow {
            executor: executor.name.clone(),
            sessions,
            verdict: executor.verdict,
            ownership: executor.ownership,
        });
    }

    // Inference: once, fleet-wide.
    let mut inference_total = 0.0;
    let mut account_rows = Vec::new();
    for account in &inputs.accounts {
        // `effective_inputs` made every unreadable contributing account
        // unknown, so this is always a number.
        let sessions = account_sessions(account, now, horizon).unwrap_or(0.0);
        if account.status != AccountStatus::InRotation {
            continue;
        }
        inference_total += sessions;
        account_rows.push(AccountRow {
            account: account.account.clone(),
            sessions: round2(sessions),
            verdict: account_verdict(account.verdict),
        });
    }
    let in_rotation =
        count(inputs.accounts.iter().filter(|a| a.status == AccountStatus::InRotation));
    let unknown_accounts =
        count(inputs.accounts.iter().filter(|a| {
            a.status == AccountStatus::InRotation && a.verdict == AccountSignal::Unknown
        }));

    // Operator: once, fleet-wide. The latency cap's demand is "the running
    // sessions plus the sessions waiting on the operator" (Operator supply
    // `O`), and all work waiting on the operator is the operator supply's
    // demand (Backlog supply `B`), so every waiting kind counts, not only the
    // sessions blocked in the inbox.
    let running_total: u32 = pools.iter().fold(0, |s, p| s.saturating_add(p.running));
    let ready_total: u32 = pools.iter().fold(0, |s, p| s.saturating_add(p.ready));
    let waiting_total = pools.iter().fold(WaitingOnOperator::default(), |s, p| add(s, p.waiting));
    let demand = f64::from(running_total) + f64::from(waiting_sum(waiting_total));
    let operator = operator_supply(&inputs.operator, demand, horizon, &config.operator)?;
    let operator_unknown = u32::from(inputs.operator.verdict == OperatorVerdict::Unknown);
    let backlog_unknown = u32::from(!ready_known);

    // Only the reported pools take part from here on.
    pools.retain(PoolAcc::reported);

    // Fleet-wide supplies are rounded once and shared by running and ready
    // work, so the total is the fleet-wide supply exactly and the pools'
    // shares sum to it (Snapshot additions, `total` and `operator`); with no
    // work anywhere, the pool `any` holds them. While the ready work is
    // unknown the shares follow the running work alone (`PoolAcc::work`):
    // the spec gives no other basis, and every pool's state is `unknown`, so
    // no state or deficit is read from them.
    let work_total: f64 = pools.iter().map(PoolAcc::work).sum();
    let weights: Vec<f64> = pools
        .iter()
        .map(|p| {
            if work_total > 0.0 {
                p.work()
            } else if p.class.is_any() {
                1.0
            } else {
                0.0
            }
        })
        .collect();
    let inference_total = round2(inference_total);
    let inference = apportion(inference_total, &weights);
    let operator_total = operator.supply.map(round2);
    let operator_shares = operator_total.map(|o| apportion(o, &weights));
    // Compute is a sum of per-executor sessions, an integer, whose spare
    // part was split by fractions; apportioning its rounded total by the
    // exact pool values keeps the pools' sum equal to it.
    let compute_exact: Vec<f64> = pools.iter().map(|p| p.compute).collect();
    let compute_total = round2(compute_exact.iter().sum());
    let compute = apportion(compute_total, &compute_exact);

    let mut computed_pools = Vec::with_capacity(pools.len());
    for (k, pool) in pools.iter().enumerate() {
        let supplies = Supplies {
            compute: compute[k],
            inference: inference[k],
            backlog: ready_known.then(|| pool.work()),
            operator: operator_shares.as_ref().map(|o| o[k]),
        };
        let unknown = UnknownInputs {
            executors: pool.unknown_executors,
            accounts: unknown_accounts,
            operator: Some(operator_unknown),
            backlog: Some(backlog_unknown),
        };
        // The executors' share is per pool: of the executors that satisfy
        // this pool. The accounts' share is fleet-wide, as inference is. An
        // unknown operator verdict counts only once a source of the operator
        // signals exists (`OperatorInput::source_present`; Balance-Model.md,
        // Binding resource and state, design choice of agent-upgrades
        // 2026-12-07): without one it is reported under `unknown.operator`
        // alone, and the state is read from the other supplies (`O` is
        // `None`, so `classify` leaves it out).
        let too_many_unknown =
            exceeds(pool.unknown_executors, pool.executors, config.unknown_limit)
                || exceeds(unknown_accounts, in_rotation, config.unknown_limit)
                || (operator_unknown == 1 && inputs.operator.source_present)
                || backlog_unknown == 1;
        let current_state = if too_many_unknown {
            BalanceState::Unknown
        } else {
            classify(&supplies, config.tolerance)
        };
        computed_pools.push(ComputedPool {
            id: pool.id.clone(),
            label: pool.class.label(),
            supplies,
            current_state,
            waiting: pool.waiting,
            unknown,
        });
    }

    let total = TotalBalance {
        compute: compute_total,
        inference: inference_total,
        // `None` exactly when every pool's backlog is: they are known or
        // unknown together.
        backlog: computed_pools.iter().map(|p| p.supplies.backlog).sum(),
        operator: operator_total,
        throughput: round2(computed_pools.iter().map(|p| p.supplies.throughput()).sum()),
        waiting_on_operator: waiting_total,
        unknown: UnknownInputs {
            executors: unknown_executors_total,
            accounts: unknown_accounts,
            operator: Some(operator_unknown),
            backlog: Some(backlog_unknown),
        },
    };

    let mut perishable = quota_resetting_unused(&inputs.accounts, now);
    perishable.extend(rented_compute_idling(&inputs.executors, config, now));

    let fleet = FleetRows {
        machines: machines(&inputs.executors),
        accounts: accounts_row(inputs, in_rotation),
        work: FleetWork {
            running: running_total,
            ready: ready_known.then_some(ready_total),
            waiting_on_operator: waiting_sum(waiting_total),
        },
    };

    Ok(Computed {
        pools: computed_pools,
        total,
        perishable,
        fleet,
        account_rows,
        executor_rows,
        operator: operator_block(&inputs.operator, &operator, config),
    })
}

/// Splits `total` (a two-decimal value) across `weights` in hundredths by
/// the largest-remainder method, so every share has two decimals and the
/// shares sum to `total` exactly. Ties go to the earlier pool, so the split
/// is deterministic. All-zero weights give all-zero shares.
///
/// <https://en.wikipedia.org/wiki/Largest_remainder_method>
fn apportion(total: f64, weights: &[f64]) -> Vec<f64> {
    let sum: f64 = weights.iter().sum();
    if !sum.is_finite() || sum <= 0.0 || total <= 0.0 {
        return vec![0.0; weights.len()];
    }
    // `total` is a rounded supply far below 2^53 hundredths.
    let cents = (total * 100.0).round() as i64;
    let exact: Vec<f64> = weights.iter().map(|w| cents as f64 * w / sum).collect();
    let mut shares: Vec<i64> = exact.iter().map(|e| e.floor() as i64).collect();
    let mut left = cents - shares.iter().sum::<i64>();
    let mut order: Vec<usize> = (0..weights.len()).collect();
    order.sort_by(|&a, &b| {
        let fa = exact[a] - exact[a].floor();
        let fb = exact[b] - exact[b].floor();
        fb.total_cmp(&fa).then(a.cmp(&b))
    });
    for &i in order.iter().cycle().take(weights.len() * 2) {
        if left <= 0 {
            break;
        }
        if weights[i] > 0.0 {
            shares[i] += 1;
            left -= 1;
        }
    }
    shares.into_iter().map(|c| c as f64 / 100.0).collect()
}

/// Every requirement class the inputs name: `any`, each class with work and
/// each class a running session belongs to, with its work summed. `any`
/// first, then by identifier. [`PoolAcc::reported`] decides which of them
/// the snapshot shows.
///
/// A pool exists only for a class some work names: an executor alone does
/// not define a class, as it satisfies every subset of its features.
fn pools_of(inputs: &BalanceInputs) -> Result<Vec<PoolAcc>, ModelError> {
    let mut by_class: BTreeMap<RequirementClass, PoolAcc> = BTreeMap::new();
    let mut entry = |class: &RequirementClass| {
        by_class.entry(class.clone()).or_insert_with(|| PoolAcc {
            class: class.clone(),
            ..PoolAcc::default()
        });
    };
    entry(&RequirementClass::any());
    for executor in &inputs.executors {
        for class in executor.running.keys() {
            entry(class);
        }
    }
    for work in &inputs.work {
        entry(&work.class);
    }
    for work in &inputs.work {
        if let Some(acc) = by_class.get_mut(&work.class) {
            acc.running = acc.running.saturating_add(work.running);
            // Without a source of ready work the counts are not read
            // (`BalanceInputs::ready_work_known`): a class with only ready
            // work is then not reported, and spare compute is not split by
            // ready work no one counted (`split_spare` gives it to `any`).
            if inputs.ready_work_known {
                acc.ready = acc.ready.saturating_add(work.ready);
            }
            acc.waiting = add(acc.waiting, work.waiting);
        }
    }
    let mut pools: Vec<PoolAcc> = by_class.into_values().collect();
    // Ids depend only on each class (`RequirementClass::pool_id`).
    for p in &mut pools {
        p.id = p.class.pool_id();
    }
    pools.sort_by(|a, b| (!a.class.is_any(), &a.id).cmp(&(!b.class.is_any(), &b.id)));
    for pair in pools.windows(2) {
        if pair[0].id == pair[1].id {
            // Only a 32-bit hash collision between two distinct classes gets
            // here: impossible structure, not a bad reading.
            return Err(ModelError::input(
                "work",
                format!(
                    "requirement classes {:?} and {:?} derive the same pool id {}",
                    pair[0].class.requirements(),
                    pair[1].class.requirements(),
                    pair[0].id
                ),
            ));
        }
    }
    Ok(pools)
}

fn pool_index(pools: &[PoolAcc], class: &RequirementClass) -> Result<usize, ModelError> {
    // `pools_of` creates a pool for every running class, so this cannot
    // fail; it is an error rather than a guess if it ever does.
    pools.iter().position(|p| &p.class == class).ok_or_else(|| {
        ModelError::input(
            "executors.running",
            format!("no pool for {:?}", class.pool_id()),
        )
    })
}

/// Splits `spare` sessions across the `satisfied` pools by their ready
/// work. When none of them has ready work there is nothing to weigh by, and
/// the spare goes to `any`, which every executor satisfies, so it is still
/// counted exactly once.
fn split_spare(pools: &mut [PoolAcc], satisfied: &[usize], spare: u32) {
    if spare == 0 {
        return;
    }
    let spare = f64::from(spare);
    let ready: f64 = satisfied.iter().map(|&i| f64::from(pools[i].ready)).sum();
    if ready > 0.0 {
        for &i in satisfied {
            pools[i].compute += spare * f64::from(pools[i].ready) / ready;
        }
    } else if let Some(any) = pools.iter_mut().find(|p| p.class.is_any()) {
        any.compute += spare;
    }
}

/// "More than `fleet.balance.unknown-limit`": strictly above. No executors
/// (or accounts) at all is not a share above the limit.
fn exceeds(unknown: u32, of: u32, limit: f64) -> bool {
    of > 0 && f64::from(unknown) / f64::from(of) > limit
}

/// Rented executors with no session for at least `fleet.balance.window`.
/// Owned executors are never perishable.
///
/// The two measures follow the operator's decision of 2026-11-27
/// (Balance-Model.md, Perishable surplus): `idle_hours` is the elapsed idle
/// time only, and `projected_idle_hours` is `idle_hours` plus the time left
/// until the auto-stop (none once it has passed), `null` without an
/// auto-stop. Each is rounded to two decimals on its own, from the exact
/// durations. The entries are ordered by `idle_hours`, largest first, ties
/// by executor name (Snapshot additions, Perishable entries).
///
/// The gate is this crate's: an executor qualifies only once it has been
/// idle for at least the window, so a brief pause between sessions is not
/// reported as surplus. The popup applies its own "more than an hour" rule
/// on top.
fn rented_compute_idling(
    executors: &[ExecutorInput],
    config: &BalanceConfig,
    now: DateTime<Utc>,
) -> Vec<PerishableSurplus> {
    // (idle_hours, executor name, entry): sorted by the first two.
    let mut entries: Vec<(f64, &str, PerishableSurplus)> = Vec::new();
    for executor in executors {
        let ownership = match executor.ownership {
            ExecutorOwnership::Owned => continue,
            ExecutorOwnership::Managed => RentedOwnership::Managed,
            ExecutorOwnership::Cloud => RentedOwnership::Cloud,
        };
        let Some(idle_since) = executor.idle_since else {
            continue;
        };
        let idle = now - idle_since;
        if idle < config.window || seconds(idle) <= 0.0 {
            continue;
        }
        let elapsed = hours(idle);
        let projected_idle_hours =
            executor.auto_stop_at.map(|stop| round2(elapsed + hours(stop - now).max(0.0)));
        let idle_hours = round2(elapsed);
        entries.push((
            idle_hours,
            &executor.name,
            PerishableSurplus::RentedComputeIdling {
                executor: executor.name.clone(),
                ownership,
                idle_hours,
                projected_idle_hours,
                auto_stop_at: executor.auto_stop_at,
            },
        ));
    }
    entries.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    entries.into_iter().map(|(_, _, entry)| entry).collect()
}

fn machines(executors: &[ExecutorInput]) -> FleetMachines {
    let with = |status| count(executors.iter().filter(|e| e.verdict == status));
    FleetMachines {
        room: with(HostRoomStatus::Room),
        ok: with(HostRoomStatus::Ok),
        full: with(HostRoomStatus::Full),
        unknown: with(HostRoomStatus::Unknown),
        offline: with(HostRoomStatus::Offline),
        executors: (executors.len() <= MAX_LISTED_EXECUTORS).then(|| {
            executors
                .iter()
                .map(|e| MachineEntry {
                    name: e.name.clone(),
                    status: e.verdict,
                })
                .collect()
        }),
    }
}

fn accounts_row(inputs: &BalanceInputs, in_rotation: u32) -> FleetAccounts {
    let exhausted: Vec<Option<DateTime<Utc>>> = inputs
        .accounts
        .iter()
        .filter(|a| a.status == AccountStatus::InRotation)
        .filter_map(|a| match a.verdict {
            AccountSignal::Exhausted { resets_at } => Some(resets_at),
            _ => None,
        })
        .collect();
    FleetAccounts {
        in_rotation,
        exhausted: count(exhausted.iter()),
        soonest_reset_at: exhausted.iter().flatten().min().copied(),
        needs_login: count(inputs.accounts.iter().filter(|a| a.status == AccountStatus::SignedOut)),
    }
}

fn operator_block(
    input: &crate::inputs::OperatorInput,
    supply: &OperatorSupply,
    config: &BalanceConfig,
) -> OperatorBlock {
    OperatorBlock {
        verdict: input.verdict,
        basis: supply.basis,
        attention_per_session_minutes: round2(supply.attention_per_session_minutes),
        attention_available_minutes_per_hour: round2(supply.attention_available_minutes_per_hour),
        present_latency_p50_seconds: input.present_latency_p50_seconds,
        target_response_seconds: seconds(config.operator.target_response),
        oldest_wait_seconds: input.oldest_wait_seconds,
        capped: supply.capped,
        near_limit: None,
        // "null when the verdict is not away or the forecast does not say".
        away_until: Some(input.away_until.filter(|_| input.verdict == OperatorVerdict::Away)),
    }
}

fn account_verdict(signal: AccountSignal) -> AccountVerdict {
    match signal {
        AccountSignal::Surplus => AccountVerdict::Surplus,
        AccountSignal::Ok => AccountVerdict::Ok,
        AccountSignal::Exhausted { .. } => AccountVerdict::Exhausted,
        AccountSignal::Unknown => AccountVerdict::Unknown,
    }
}

fn add(a: WaitingOnOperator, b: WaitingOnOperator) -> WaitingOnOperator {
    WaitingOnOperator {
        specs: a.specs.saturating_add(b.specs),
        plans: a.plans.saturating_add(b.plans),
        initiatives: a.initiatives.saturating_add(b.initiatives),
        inbox: a.inbox.saturating_add(b.inbox),
        issues: a.issues.saturating_add(b.issues),
    }
}

fn waiting_sum(w: WaitingOnOperator) -> u32 {
    [w.specs, w.plans, w.initiatives, w.inbox, w.issues]
        .into_iter()
        .fold(0, u32::saturating_add)
}

fn count<T>(items: impl Iterator<Item = T>) -> u32 {
    u32::try_from(items.count()).unwrap_or(u32::MAX)
}

/// Refuses the only inputs that cannot be read as "unknown": two executors
/// with one id or two accounts with one id, which would count one machine or
/// one account twice. Everything else about one executor, account or the
/// operator is read by [`effective_inputs`], which reports what cannot be
/// read under `unknown` or falls back to the priors, so one bad reading never
/// aborts the snapshot (FBAL-M2: "each missing input is reported under
/// unknown rather than guessed"). An invalid configuration is refused by
/// [`BalanceModel::new`].
fn validate(inputs: &BalanceInputs) -> Result<(), ModelError> {
    let mut names = BTreeSet::new();
    for e in &inputs.executors {
        if !names.insert(e.name.as_str()) {
            return Err(ModelError::input(
                "executors",
                format!("two executors named {:?}", e.name),
            ));
        }
    }
    let mut ids = BTreeSet::new();
    for a in &inputs.accounts {
        if !ids.insert(a.account.as_str()) {
            return Err(ModelError::input(
                "accounts",
                format!("two accounts with id {:?}", a.account),
            ));
        }
    }
    Ok(())
}

/// The inputs as the model reads them:
///
/// - an executor whose verdict is `room`, `ok` or `full` but whose measures
///   are impossible is `unknown` ([`effective_verdict`]), everywhere the
///   snapshot reports it (`fleet.machines`, the executor rows, `unknown`);
/// - an account that would contribute but has a window that cannot be read
///   (no usable burn, no utilization) is `unknown`, counted under
///   `unknown.accounts`;
/// - an operator whose presence forecast does not cover the horizon or holds
///   non-probabilities is `unknown`: `A_H` cannot be computed and no prior
///   stands in for presence. Latency and wait readings that are negative or
///   not numbers are absent.
fn effective_inputs(inputs: &BalanceInputs, now: DateTime<Utc>, horizon: f64) -> BalanceInputs {
    let mut out = inputs.clone();
    for e in &mut out.executors {
        e.verdict = effective_verdict(e);
    }
    for a in &mut out.accounts {
        if contributes(a) && account_sessions(a, now, horizon).is_none() {
            a.verdict = AccountSignal::Unknown;
        }
    }
    let o = &mut out.operator;
    if o.verdict != OperatorVerdict::Unknown && !forecast_covers(&o.presence_forecast, horizon) {
        o.verdict = OperatorVerdict::Unknown;
    }
    let reading = |v: Option<f64>| v.filter(|v| v.is_finite() && *v >= 0.0);
    o.present_latency_p50_seconds = reading(o.present_latency_p50_seconds);
    o.oldest_wait_seconds = reading(o.oldest_wait_seconds);
    out
}

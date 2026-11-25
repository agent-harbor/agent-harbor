/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The balance of the simulated fleet (fleet-sim.ts), so the fleet dialog's
 * concepts run on live data that moves the way a fleet's does: the four
 * supplies in sustainable sessions (Balance-Model.md), computed from the
 * simulation's state each time they are read, a balance history whose last
 * hour is recorded from the simulation and whose earlier hours follow the
 * scenario's daily pattern, the offered remedies for whatever binds, and the
 * perishable surplus.
 *
 * - **Compute**: each online machine hosts `(ideal − base load) / session
 *   cost` sessions at the ideal CPU; the fleet's compute is their sum.
 * - **Inference**: about six sessions per usable account (not at a limit,
 *   signed in).
 * - **Backlog**: the work there is: sessions running or waiting, plus ready
 *   work.
 * - **Operator**: the sessions the operator keeps supplied at their pace:
 *   more when they answer well inside the 15-minute target, few while away.
 *
 * Stand-in only: the server's balance model (G2) replaces all of it.
 */

import { CPU_TARGET, cpuDemand } from '@agent-harbor/webui-shared/lib/fleet-summary/cpu-profile';
import type { AccountsSummary } from '@agent-harbor/webui-shared/lib/fleet-summary/accounts';
import type { CpuStat } from '@agent-harbor/webui-shared/lib/fleet-summary/cpu-series';
import {
  RANGE_MS,
  type ActivitySample,
  type BalanceHistory,
  type BalanceSample,
  type BalanceSnapshot,
  type Factor,
  type PerishableEntry,
  type RemedySummary,
  type SummaryRange,
} from '@agent-harbor/webui-shared/lib/fleet-summary/model';

import type { SimScenario, SimState } from './fleet-sim';

const SESSIONS_PER_ACCOUNT = 6;
const TARGET_RESPONSE_S = 900;
const ORDER: Factor[] = ['operator', 'inference', 'compute', 'backlog'];

type Supplies = Record<Factor, number>;

const round1 = (n: number) => Math.round(n * 10) / 10;

/** The four supplies now. */
export function simSupplies(s: SimState): Supplies {
  let compute = 0;
  for (const e of s.executors) {
    if (!e.online) continue;
    compute += Math.max(0, CPU_TARGET - 0.08) / (s.sessionCost * (16 / e.cores));
  }
  const usable = s.accounts.filter(a => a.limitedUntil <= s.t && !a.signedOut).length;
  const median = s.medianAnswerSeconds ?? 300;
  let operator = s.away
    ? 3
    : Math.min(40, Math.max(4, 16 * Math.pow(TARGET_RESPONSE_S / Math.max(90, median), 0.6)));
  // A queue older than the target says the operator is not keeping up now:
  // the sessions they keep supplied shrink with how far past the target it is.
  const oldest = s.oldestWaitSeconds ?? 0;
  if (oldest > TARGET_RESPONSE_S)
    operator = Math.min(
      operator,
      Math.max(3, (s.working + s.waiting) * Math.sqrt(TARGET_RESPONSE_S / oldest)),
    );
  return {
    compute: round1(compute),
    inference: usable * SESSIONS_PER_ACCOUNT,
    backlog: s.working + s.waiting + s.ready,
    operator: round1(operator),
  };
}

/** The binding state of four supplies: the factors within 5 % of the smallest, or balanced. */
export function stateOf(sup: Supplies): { state: string; throughput: number; next: number } {
  const values = ORDER.map(f => sup[f]);
  const throughput = Math.min(...values);
  const sorted = [...values].sort((a, b) => a - b);
  if (sorted[3]! <= throughput * 1.15 + 0.5)
    return { state: 'balanced', throughput, next: throughput };
  const binding = ORDER.filter(f => sup[f] <= throughput * 1.05 + 0.01).sort();
  const next = sorted.find(v => v > throughput * 1.05 + 0.01) ?? throughput;
  return { state: binding.join('+'), throughput, next };
}

/** The scenario's typical supplies, for the hours before the simulation recorded. */
const TYPICAL: Record<SimScenario, Supplies> = {
  calm: { compute: 27, inference: 30, backlog: 8, operator: 36 },
  busy: { compute: 27, inference: 22, backlog: 26, operator: 30 },
  overloaded: { compute: 15, inference: 34, backlog: 40, operator: 34 },
  away: { compute: 27, inference: 30, backlog: 22, operator: 3 },
  limit: { compute: 30, inference: 36, backlog: 30, operator: 14 },
  'remedies-left': { compute: 30, inference: 36, backlog: 30, operator: 14 },
  capped: { compute: 27, inference: 12, backlog: 26, operator: 30 },
};

function drift(t: number, seed: number): number {
  const h = t / 3_600_000;
  return (
    0.55 * Math.sin(h / 2.2 + seed) +
    0.3 * Math.sin(h / 0.7 + seed * 2.3) +
    0.15 * Math.sin(h * 3.1 + seed)
  );
}

/** A past sample of the scenario: its typical supplies with a daily rhythm (the operator away at night). */
export function syntheticSample(scenario: SimScenario, t: number): BalanceSample {
  const base = TYPICAL[scenario];
  const hour = new Date(t).getUTCHours();
  const night = hour < 7 || hour >= 22;
  // At its end state (`limit`) the manager runs away-hours work: the nights
  // need no operator, so the fleet runs and seldom waits on them.
  const awayWork = night && scenario === 'limit';
  const compute = round1(base.compute * (1 + 0.12 * drift(t, 1)));
  const inference = Math.max(0, Math.round(base.inference * (1 + 0.22 * drift(t, 2))));
  const sup: Supplies = {
    compute,
    inference,
    backlog: Math.max(0, Math.round(base.backlog * (1 + 0.25 * drift(t, 3)))),
    operator: round1(
      awayWork ? Math.min(compute, inference) : night ? 3 : base.operator * (1 + 0.2 * drift(t, 4)),
    ),
  };
  const st = stateOf(sup);
  const running = Math.max(0, Math.round(st.throughput * (0.85 + 0.1 * drift(t, 5))));
  const waitShare = awayWork ? 0.04 : night ? 0.4 : 0.12;
  return {
    t,
    ...sup,
    throughput: st.throughput,
    state: st.state,
    running,
    ready: Math.max(0, Math.round(sup.backlog - running)),
    waiting_on_operator: Math.round(running * waitShare),
  };
}

/** A past activity sample of the scenario (its typical day), for the hours before the simulation recorded. */
export function syntheticActivity(scenario: SimScenario, t: number): ActivitySample {
  const b = syntheticSample(scenario, t);
  const working = Math.max(0, b.running - b.waiting_on_operator);
  return {
    t,
    activeAgents: working,
    tokensPerSec: Math.round(working * 280 * (1 + 0.08 * drift(t, 6))),
    targetTokensPerSec: 3900,
    waiting: b.waiting_on_operator,
  };
}

/** A past CPU sample of the scenario: the fleet's loads follow its running sessions. */
export function syntheticCpu(scenario: SimScenario, t: number, machines: number): CpuStat {
  const b = syntheticSample(scenario, t);
  const busy = Math.min(1.6, 0.1 + (b.running / Math.max(1, b.compute)) * 0.7);
  const mean = Math.max(0.05, busy * (1 + 0.05 * drift(t, 7)));
  const max = Math.min(2, mean * (1.3 + 0.1 * drift(t, 8)));
  return {
    t,
    online: machines,
    total: machines,
    mean,
    min: mean * 0.55,
    max,
    overloaded: max > 1.25 ? 1 : 0,
  };
}

/** The balance sample of the simulation now. */
export function simSample(s: SimState): BalanceSample {
  const sup = simSupplies(s);
  const st = stateOf(sup);
  return {
    t: s.t,
    ...sup,
    throughput: st.throughput,
    state: st.state,
    running: s.working + s.waiting,
    ready: s.ready,
    waiting_on_operator: s.waiting,
  };
}

/** The perishable surplus now: quota resetting unused, a rented machine idling. */
function perishable(s: SimState, sup: Supplies, throughput: number): PerishableEntry[] {
  const out: PerishableEntry[] = [];
  const spare = sup.inference - throughput;
  if (spare >= 4) {
    // The weekly windows reset on Wednesday 07:00 UTC.
    const reset = Date.UTC(2026, 10, 25, 7, 0);
    const hours = Math.max(
      1,
      (reset > s.t ? reset - s.t : reset + 7 * 86_400_000 - s.t) / 3_600_000,
    );
    out.push({
      kind: 'quota_resetting_unused',
      account: s.accounts[1]?.name ?? 'team-pool-b',
      window: 'weekly',
      session_hours: round1(Math.min(spare, 12) * Math.min(hours, 24) * 0.25),
      resets_at: new Date(s.t + hours * 3_600_000).toISOString(),
    });
  }
  const rent = s.executors.find(e => e.executor.startsWith('rent-') && e.online);
  if (rent && rent.cpu_util < 0.12 && (s.perMachine[rent.executor] ?? 0) === 0) {
    out.push({
      kind: 'rented_compute_idling',
      executor: rent.executor,
      ownership: 'managed',
      idle_hours: 1.4,
      auto_stop_at: new Date(s.t + 2.6 * 3_600_000).toISOString(),
    });
  }
  return out;
}

export function simBalance(s: SimState): BalanceSnapshot {
  const sup = simSupplies(s);
  const st = stateOf(sup);
  const waiting = {
    specs: 1,
    plans: s.scenario === 'calm' ? 0 : 2,
    initiatives: 0,
    inbox: s.waiting,
    issues: 0,
  };
  const machines = { room: 0, ok: 0, full: 0, unknown: 0, offline: 0 };
  const list = s.executors.map(e => {
    const d = cpuDemand(e);
    const status = !e.online ? 'offline' : d.overloaded ? 'full' : d.underused ? 'room' : 'ok';
    machines[status]++;
    return { name: e.executor, status } as const;
  });
  const limited = s.accounts.filter(a => a.limitedUntil > s.t);
  const pool = {
    pool: 'any',
    label: 'Any',
    ...sup,
    throughput: st.throughput,
    state: st.state,
    deficit_sessions: st.state === 'balanced' ? null : round1(st.next - st.throughput),
    waiting_on_operator: waiting,
    unknown: { executors: 0, accounts: 0, operator: 0 },
  };
  return {
    at: new Date(s.t).toISOString(),
    horizon_hours: 5,
    sample_interval_seconds: 60,
    pools: [pool],
    total: {
      ...sup,
      throughput: st.throughput,
      waiting_on_operator: waiting,
      unknown: { executors: 0, accounts: 0 },
    },
    perishable: perishable(s, sup, st.throughput),
    // The capped fleet's workspace buys no more subscriptions (its policy).
    inference:
      s.scenario === 'capped'
        ? { acquisition: 'capped', reason: 'policy' }
        : { acquisition: 'open', reason: null },
    operator: {
      verdict: s.away ? 'away' : st.state.includes('operator') ? 'overwhelmed' : 'ok',
      basis: 'measured',
      attention_per_session_minutes: 1.2,
      attention_available_minutes_per_hour: s.away ? 0 : 28,
      present_latency_p50_seconds: s.medianAnswerSeconds,
      target_response_seconds: TARGET_RESPONSE_S,
      oldest_wait_seconds: s.oldestWaitSeconds,
      capped: false,
    },
    fleet: {
      machines: { ...machines, executors: list },
      accounts: {
        in_rotation: s.accounts.filter(a => a.limitedUntil <= s.t && !a.signedOut).length,
        exhausted: limited.length,
        soonest_reset_at: limited.length
          ? new Date(Math.min(...limited.map(a => a.limitedUntil))).toISOString()
          : null,
        needs_login: s.accounts.filter(a => a.signedOut).length,
      },
      work: { running: s.working + s.waiting, ready: s.ready, waiting_on_operator: s.waiting },
    },
  };
}

export function simAccounts(s: SimState): AccountsSummary {
  const limited = s.accounts.filter(a => a.limitedUntil > s.t && !a.signedOut);
  return {
    total: s.accounts.length,
    usable: s.accounts.filter(a => a.limitedUntil <= s.t && !a.signedOut).length,
    atLimit: limited.length,
    soonestAvailableAt: limited.length ? Math.min(...limited.map(a => a.limitedUntil)) : null,
    needsSignIn: s.accounts.filter(a => a.signedOut).length,
    unknown: 0,
  };
}

/** The balance history over `range` ending now: synthetic before `recorded[0]`, then the recorded samples. */
export function simHistory(
  scenario: SimScenario,
  range: SummaryRange,
  now: number,
  recorded: readonly BalanceSample[],
): BalanceHistory {
  const step = range === '1h' ? 60_000 : range === '24h' ? 300_000 : 3_600_000;
  const from = now - RANGE_MS[range];
  const firstRecorded = recorded[0]?.t ?? now;
  const samples: BalanceSample[] = [];
  for (let t = Math.ceil(from / step) * step; t < firstRecorded; t += step)
    samples.push(syntheticSample(scenario, t));
  let lastT = -Infinity;
  for (const r of recorded) {
    if (r.t < from || r.t - lastT < step) continue;
    samples.push(r);
    lastT = r.t;
  }
  return { from, to: now, step_seconds: step / 1000, pool: 'any', samples, waste: [] };
}

/** The remedies offered for what binds now, the perishable surplus first. */
export function simRemedies(
  b: BalanceSnapshot,
  s: SimState,
  away?: { summary: string } | null,
): RemedySummary[] {
  const pool = b.pools[0]!;
  const out: RemedySummary[] = [];
  // The away-hours remedy (Away-Hours.md): offered while the evidence
  // away-capacity-unused holds; accepting it opens a Manager conversation.
  // At the end state (`limit`) the steering-reduction remedies are
  // addressed: the interview taken, routine prompts delegated.
  const addressed = s.scenario === 'limit';
  // While the workspace caps acquisition only the free inference remedies
  // are offered (Inference-Remedies.md § Acquisition open or capped).
  const capped = b.inference?.acquisition === 'capped';
  const awayRemedy: RemedySummary | null = away
    ? {
        id: 'rem_away',
        kind: 'operator',
        action: 'operator.away_work',
        pool: 'any',
        summary: away.summary,
        runs_inline: true,
        href: '/',
      }
    : null;
  if (awayRemedy && pool.state.includes('operator')) out.push(awayRemedy);
  // The summary is "<outcome> by <doing what>" (Remedies.md § The summary line).
  const r = (
    id: string,
    kind: RemedySummary['kind'],
    action: string,
    summary: string,
    href: string,
    inline = false,
  ): RemedySummary => ({ id, kind, action, pool: 'any', summary, runs_inline: inline, href });
  for (const f of pool.state.split('+')) {
    if (f === 'operator') {
      if (s.waiting > 0)
        out.push(
          r(
            'rem_unblock',
            'backlog',
            'backlog.unblock',
            `Get ${s.waiting} session${s.waiting === 1 ? '' : 's'} moving again by answering ${s.waiting === 1 ? 'it' : 'them'}`,
            '/',
            true,
          ),
        );
      if (!addressed)
        out.push(
          r(
            'rem_delegate',
            'operator',
            'operator.delegate',
            'Make Agent Harbor more autonomous by letting the manager answer routine permission prompts',
            '/settings',
          ),
        );
      if (!addressed)
        out.push(
          r(
            'rem_interview',
            'operator',
            'operator.interview',
            'Make Agent Harbor more autonomous by taking the operator interview: 9 questions from last week',
            '/',
          ),
        );
    } else if (f === 'inference') {
      const signedOut = s.accounts.find(a => a.signedOut);
      if (signedOut)
        out.push(
          r(
            'rem_relogin',
            'inference',
            'inference.relogin',
            `Get more quota by signing in to ${signedOut.name} again`,
            '/portal/account-limits',
            true,
          ),
        );
      if (!capped)
        out.push(
          r(
            'rem_upgrade',
            'inference',
            'inference.upgrade_plan',
            'Get more quota by upgrading team-pool-a to the next plan',
            '/portal/account-limits',
          ),
        );
    } else if (f === 'compute') {
      out.push(
        r(
          'rem_rent',
          'compute',
          'compute.rent_managed',
          'Get more throughput by renting a managed executor (16 cores) for 4 h',
          '/portal/executors',
        ),
      );
      out.push(
        r(
          'rem_enroll',
          'compute',
          'compute.enroll_owned',
          'Get more throughput by enrolling the idle workstation ws-02',
          '/portal/executors',
        ),
      );
    } else if (f === 'backlog') {
      out.push(
        r(
          'rem_plan',
          'backlog',
          'backlog.plan',
          'Keep the fleet busy by planning the next milestone: 3 approved specs wait for a plan',
          '/',
        ),
      );
      out.push(
        r(
          'rem_hunt',
          'backlog',
          'backlog.hunt',
          'Keep the fleet busy by starting a spec-review hunt in agent-harbor',
          '/',
        ),
      );
    }
  }
  const idle = b.perishable.find(p => p.kind === 'rented_compute_idling');
  if (idle && idle.kind === 'rented_compute_idling')
    out.push(
      r(
        'rem_stop',
        'release',
        'release.stop_rented',
        `Stop paying for idle capacity by stopping ${idle.executor}, idle ${idle.idle_hours} h`,
        '/portal/executors',
      ),
    );
  if (awayRemedy && !pool.state.includes('operator')) out.push(awayRemedy);
  return out.slice(0, 3);
}

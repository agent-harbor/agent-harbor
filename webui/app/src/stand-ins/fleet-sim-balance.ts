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
 *   cost` sessions at the ideal CPU; the fleet's compute is their sum, less
 *   the CPU the sessions waiting for input hold (a sixth of a working one's
 *   each, as fleet-sim.ts draws it), at most 1.3 × the scenario's
 *   concurrency cap (the fleet never runs more sessions than its cap, so
 *   room beyond it is not capacity it can use). So an overloaded fleet's
 *   "can run" is below the sessions working, as its CPU above the ideal says.
 *   A sample's `spare_compute` is the CPU room at the ideal that no session
 *   uses: the compute less the sessions working (the waiting ones' CPU is
 *   already netted out of the compute), at least 0.
 * - **Inference**: about six sessions per usable account (not at a limit,
 *   signed in), at most 1.5 × the cap.
 *
 * The hours before the simulation recorded follow the scenario's typical
 * supplies, derived the same way from its own cap, machines and accounts
 * (all online and usable), so the away hours' unused capacity fits the
 * fleet on screen.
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
  fmtDuration,
  type ActivitySample,
  type BalanceHistory,
  type BalanceSample,
  type BalanceSnapshot,
  type Factor,
  type PerishableEntry,
  type RemedySummary,
  type SummaryRange,
} from '@agent-harbor/webui-shared/lib/fleet-summary/model';

import { simFleetShape, type SimScenario, type SimState } from './fleet-sim';

const SESSIONS_PER_ACCOUNT = 6;
/** Compute and inference beyond these multiples of the concurrency cap are room the fleet cannot use. */
const COMPUTE_CAP_FACTOR = 1.3;
const INFERENCE_CAP_FACTOR = 1.5;

/** The sessions a machine hosts at the ideal CPU. */
const machineSessions = (cores: number, sessionCost: number) =>
  Math.max(0, CPU_TARGET - 0.08) / (sessionCost * (16 / cores));
const TARGET_RESPONSE_S = 900;
const ORDER: Factor[] = ['operator', 'inference', 'compute', 'backlog'];

type Supplies = Record<Factor, number>;

const round1 = (n: number) => Math.round(n * 10) / 10;

/** The four supplies now. */
export function simSupplies(s: SimState): Supplies {
  let compute = 0;
  for (const e of s.executors) {
    if (!e.online) continue;
    compute += machineSessions(e.cores, s.sessionCost);
  }
  compute = Math.min(Math.max(0, compute - s.waiting / 6), s.cap * COMPUTE_CAP_FACTOR);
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
    inference: Math.min(usable * SESSIONS_PER_ACCOUNT, s.cap * INFERENCE_CAP_FACTOR),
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

/** The operator's typical supply per scenario (their pace, not the fleet's size); 3 at night. */
const TYPICAL_OPERATOR: Record<SimScenario, number> = {
  calm: 36,
  busy: 30,
  overloaded: 34,
  away: 3,
  limit: 14,
  'remedies-left': 14,
  capped: 30,
};

/**
 * The scenario's typical supplies, for the hours before the simulation
 * recorded: derived from its own cap, machines and accounts like the live
 * supplies (every machine online, every account usable), and its ready work
 * on top of the sessions a cap-bound fleet keeps running.
 */
function typical(scenario: SimScenario): Supplies {
  const f = simFleetShape(scenario);
  const machines = f.machines.reduce((n, m) => n + machineSessions(m.cores, f.sessionCost), 0);
  return {
    compute: round1(Math.min(machines, f.cap * COMPUTE_CAP_FACTOR)),
    inference: Math.min(f.accounts * SESSIONS_PER_ACCOUNT, f.cap * INFERENCE_CAP_FACTOR),
    backlog: Math.round(f.cap * 0.8 + f.readyBase),
    operator: TYPICAL_OPERATOR[scenario],
  };
}

function drift(t: number, seed: number): number {
  const h = t / 3_600_000;
  return (
    0.55 * Math.sin(h / 2.2 + seed) +
    0.3 * Math.sin(h / 0.7 + seed * 2.3) +
    0.15 * Math.sin(h * 3.1 + seed)
  );
}

/**
 * The hour (UTC) each scenario's operator starts the day: their own
 * schedule, so each fleet's bottleneck changes at its own time. `limit` and
 * `remedies-left` are the same fleet and share it. Everyone stops at 22:00.
 */
export const DAY_START_HOUR: Record<SimScenario, number> = {
  calm: 8,
  busy: 7,
  overloaded: 6,
  away: 7,
  limit: 8,
  'remedies-left': 8,
  capped: 9,
};

/** Whether the scenario's operator is away (asleep) in the hour holding `t`. */
export function simNight(scenario: SimScenario, t: number): boolean {
  const hour = new Date(t).getUTCHours();
  return hour < DAY_START_HOUR[scenario] || hour >= 22;
}

/** A past sample of the scenario: its typical supplies with a daily rhythm (the operator away at night). */
export function syntheticSample(scenario: SimScenario, t: number): BalanceSample {
  const base = typical(scenario);
  const night = simNight(scenario, t);
  // At its end state (`limit`) the manager runs away-hours work: the nights
  // seldom wait on the operator, so the fleet runs nearly as far as its
  // machines and inference allow; the operator (the manager on their
  // behalf) is still the bottleneck, as in `remedies-left`.
  const awayWork = night && scenario === 'limit';
  const compute = round1(base.compute * (1 + 0.12 * drift(t, 1)));
  const inference = Math.max(0, Math.round(base.inference * (1 + 0.22 * drift(t, 2))));
  const sup: Supplies = {
    compute,
    inference,
    backlog: Math.max(0, Math.round(base.backlog * (1 + 0.25 * drift(t, 3)))),
    operator: round1(
      awayWork
        ? 0.7 * Math.min(compute, inference)
        : night
          ? 3
          : base.operator * (1 + 0.2 * drift(t, 4)),
    ),
  };
  const st = stateOf(sup);
  const running = Math.max(0, Math.round(st.throughput * (0.85 + 0.1 * drift(t, 5))));
  const waitShare = awayWork ? 0.04 : night ? 0.4 : 0.12;
  const waiting = Math.round(running * waitShare);
  return {
    t,
    ...sup,
    throughput: st.throughput,
    state: st.state,
    running,
    ready: Math.max(0, Math.round(sup.backlog - running)),
    waiting_on_operator: waiting,
    spare_compute: round1(Math.max(0, compute - (running - waiting))),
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
  // A session waiting for input idles at a sixth of a working one's CPU (fleet-sim.ts).
  const sessions = b.running - b.waiting_on_operator + b.waiting_on_operator / 6;
  const busy = Math.min(1.6, 0.1 + (sessions / Math.max(1, b.compute)) * 0.7);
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
    spare_compute: round1(Math.max(0, sup.compute - s.working)),
  };
}

/**
 * Each scenario's account whose weekly window resets with quota unused, and
 * the hour (UTC, Wednesday) it resets: its own, so the fleets differ.
 * `limit` and `remedies-left` are the same fleet and share it.
 */
const QUOTA_RESET: Record<SimScenario, { account: number; hour: number }> = {
  calm: { account: 2, hour: 3 },
  busy: { account: 1, hour: 7 },
  overloaded: { account: 3, hour: 9 },
  away: { account: 4, hour: 5 },
  limit: { account: 0, hour: 8 },
  'remedies-left': { account: 0, hour: 8 },
  capped: { account: 1, hour: 6 },
};

/** The perishable surplus now: quota resetting unused, a rented machine idling. */
function perishable(s: SimState, sup: Supplies, throughput: number): PerishableEntry[] {
  const out: PerishableEntry[] = [];
  const spare = sup.inference - throughput;
  if (spare >= 4) {
    const q = QUOTA_RESET[s.scenario];
    const reset = Date.UTC(2026, 10, 25, q.hour, 0);
    const hours = Math.max(
      1,
      (reset > s.t ? reset - s.t : reset + 7 * 86_400_000 - s.t) / 3_600_000,
    );
    out.push({
      kind: 'quota_resetting_unused',
      account: s.accounts[q.account % s.accounts.length]?.name ?? 'team-pool-b',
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
      // Elapsed idle time; the projection adds the 2.6 hours left until the
      // auto-stop (Balance-Model.md, Perishable surplus, decided 2026-11-27).
      idle_hours: 1.4,
      projected_idle_hours: 4,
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

/**
 * The remedies offered for what binds now, ranked as Remedies.md § Ranking
 * and Away-Hours.md § Ranking say: while the operator binds, the remedies
 * that need none of the operator's time first (delegation, the other
 * capacities' remedies, a `release.*` of perishable surplus), then the
 * away-hours remedy (a few minutes of conversation), then those that need
 * the operator's time (answering, the interview). While another capacity
 * binds, its remedies, the release, then the away-hours remedy. The top
 * three are offered. (At `remedies-left` the dialog lists the away-hours
 * remedy first, operator-numbers.ts `remediesLeft`.)
 */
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
            `Get more quota by upgrading team-pool-a to the next plan (about ${SESSIONS_PER_ACCOUNT} more sessions)`,
            '/portal/account-limits',
          ),
        );
    } else if (f === 'compute') {
      out.push(
        r(
          'rem_rent',
          'compute',
          'compute.rent_managed',
          `Get more throughput by renting a managed 16-core machine for 4h (about ${Math.round(machineSessions(16, s.sessionCost))} more sessions)`,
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
          // A request to the fleet manager (Backlog-Remedies.md § Hunt, amended
          // 2026-11-26): it opens a Manager conversation, like the away hours'.
          'Keep the fleet busy by asking the manager to set up issue hunting',
          '/',
          true,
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
        `Stop paying for idle capacity by stopping ${idle.executor}, idle ${fmtDuration(idle.idle_hours * 3600)}`,
        '/portal/executors',
      ),
    );
  // Those that need the operator's time rank after the away-hours remedy.
  const needsOperator = (x: RemedySummary) =>
    x.action === 'backlog.unblock' || x.action === 'operator.interview';
  const ranked = [
    ...out.filter(x => !needsOperator(x)),
    ...(awayRemedy ? [awayRemedy] : []),
    ...out.filter(needsOperator),
  ];
  return ranked.slice(0, 3);
}

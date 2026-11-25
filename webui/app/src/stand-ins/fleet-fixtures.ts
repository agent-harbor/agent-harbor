/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet simulation (fleet-sim.ts) exported as the API's own response
 * bodies, so another presentation of the fleet summary (the Slint tray
 * popup) renders the same cases the WebUI's stories show
 * (specs/Fleet-Balance/fixtures/README.md names every file and its
 * endpoint). Each scenario runs at a fixed seed; the snapshots are taken at
 * three fixed points (`t00` after the two-hour warm-up, 2026-11-24 11:00 UTC,
 * then 15 and 30 minutes later), the histories at the last point. "today"
 * is the busy fleet on a server of today: the reads it serves, and
 * `gaps.json` with the status every other read answers.
 *
 * The shapes are the wire shapes of specs/Fleet-Balance/Fleet-Summary.md §
 * Data sources and gaps (G1 to G8), Balance-Model.md's
 * `fleet-balance-snapshot.v1`, and the REST client's types for the inbox,
 * the account limits and the executor summary. Pure: the same output on
 * every run; `__tests__/fleet-fixtures.test.ts` checks the committed files
 * against it and rewrites them with `FLEET_FIXTURES_UPDATE=1`.
 */

import type {
  AccountLimits,
  AccountLimitsList,
  ExecutorSummaryResponse,
  InboxItem,
  InboxResponse,
} from '@agent-harbor/rest-client';

import { createFleetSim, type FleetSim, type SimScenario } from './fleet-sim';
import { simHistory } from './fleet-sim-balance';
import { attentionSteps, policiesCodified, responseSteps, simOffer } from './fleet-sim-operator';
import {
  gitActivity,
  modelUsage,
  responseHistogram,
  sessionsBreakdown,
  subscriptionCost,
} from './fleet-detail-data';

export const FIXTURE_SEED = 11;
export const FIXTURE_SCENARIOS = [
  'calm',
  'busy',
  'overloaded',
  'away',
  'limit',
  'remedies-left',
  'capped',
  'today',
] as const;
export type FixtureScenario = (typeof FIXTURE_SCENARIOS)[number];
/** The snapshots' points: minutes after the warm-up. */
export const FIXTURE_POINTS = [
  ['t00', 0],
  ['t15', 15],
  ['t30', 30],
] as const;

const iso = (t: number) => new Date(t).toISOString().replace('.000Z', 'Z');
/** Numbers to three decimals, so the files read and diff well. */
const r3 = (v: number) => Math.round(v * 1000) / 1000;
function rounded<T>(value: T): T {
  return JSON.parse(
    JSON.stringify(value, (_k, v: unknown) =>
      typeof v === 'number' && !Number.isInteger(v) ? r3(v) : v,
    ),
  ) as T;
}

const OS: Record<string, string> = { 'mac-01': 'macos' };
const TITLES = [
  'Fix the flaky sync test',
  'Add retry to the uploader',
  'Review the cache eviction plan',
  'Port the parser to the new API',
  'Write the migration for accounts',
  'Profile the slow dashboard query',
  'Tidy the release notes',
  'Split the settings page',
];

/** A1: one `data:` payload of `GET /api/v1/metrics/tokens?scope=fleet`. */
function activityFrame(sim: FleetSim) {
  const { idleSinceMs, ...frame } = sim.frame();
  return { ...frame, idleSinceMs: idleSinceMs ?? null };
}

/** A4: `GET /api/v1/inbox`. */
function inbox(sim: FleetSim): InboxResponse {
  const waiting = sim
    .sessions()
    .filter(s => s.waiting)
    .sort((a, b) => a.since - b.since);
  const items: InboxItem[] = waiting.map((s, i) => {
    const n = Number(s.id.slice(4));
    const question = n % 3 !== 0;
    return {
      id: `inbox-${s.id}`,
      kind: question ? 'blocked_question' : 'ended_turn',
      session: {
        id: s.id,
        title: TITLES[n % TITLES.length]!,
        host: s.machine,
        agent: 'claude',
        status: 'running',
      },
      priority: 'normal',
      effectivePriority: 'normal',
      position: i + 1,
      explanation: question ? 'Asked a question' : 'Finished its turn',
      enteredAt: iso(s.since),
      ...(question ? { question: 'Which of the two approaches should I take?' } : {}),
    };
  });
  return { items, generatedAt: iso(sim.now()) };
}

/** A2: `GET /api/v1/account-limits`. */
function accountLimits(sim: FleetSim): AccountLimitsList {
  const s = sim.state();
  const accounts: AccountLimits[] = s.accounts.map((a, i) => {
    const limited = a.limitedUntil > s.t;
    return {
      account_id: `acct-${i + 1}`,
      agent: 'claude',
      name: a.name,
      limit_provider: 'anthropic',
      plan_tier: 'max',
      signed_in: a.signedOut ? 'no' : 'yes',
      availability: a.signedOut
        ? { state: 'unknown', available_at_ms: null, reason: 'signed_out', stale: false }
        : limited
          ? { state: 'at', available_at_ms: a.limitedUntil, reason: null, stale: false }
          : { state: 'now', available_at_ms: null, reason: null, stale: false },
      windows: [
        {
          window_kind: 'rolling_5h',
          scope: 'account',
          label: null,
          used_percent: limited ? 100 : r3(35 + ((i * 17) % 40)),
          used: null,
          limit_value: null,
          unit: null,
          status: limited ? 'limited' : 'ok',
          reset_at_ms: limited ? a.limitedUntil : s.t + (2 + i) * 3_600_000,
          window_seconds: 5 * 3600,
          observed_at_ms: s.t - 60_000,
          freshness: 'fresh',
          source: 'simulated',
          source_detail: null,
          device_id: 'sim-device',
        },
      ],
      credentials: [],
      collectors: [],
      no_limit_source: false,
      plan_tier_source: null,
    };
  });
  return { now_ms: s.t, accounts };
}

/** A5: `GET /api/v1/executors/summary`. */
function executorSummary(sim: FleetSim): ExecutorSummaryResponse {
  const rows = sim.executors();
  const byOs: ExecutorSummaryResponse['byOs'] = {};
  for (const e of rows) {
    const os = OS[e.executor] ?? 'linux';
    const entry = (byOs[os] ??= { total: 0, available: 0 });
    entry.total++;
    if (e.online) entry.available++;
  }
  return { total: rows.length, available: rows.filter(e => e.online).length, byOs };
}

/** G2: `GET /api/v1/fleet/balance` (`fleet-balance-snapshot.v1`). */
const balance = (sim: FleetSim, scenario: SimScenario) => simOffer(sim, scenario).snapshot;

/** G4: `GET /api/v1/fleet/executors/cpu`. */
function executorCpu(sim: FleetSim) {
  return { at: iso(sim.now()), executors: sim.executors() };
}

/** G5: `GET /api/v1/fleet/remedies?status=offered`. */
const remedies = (sim: FleetSim, scenario: SimScenario) => ({
  items: simOffer(sim, scenario).remedies,
});

/** G6: `GET /api/v1/inbox/response-times?window=24h`. */
const responseTimes = (sim: FleetSim) => sim.responseTimes();

/** G1: `GET /api/v1/metrics/tokens/history` over the last hour, a sample per 15 s. */
function activityHistory(sim: FleetSim) {
  return {
    samples: sim.history().map(s => ({
      at: iso(s.t),
      activeAgents: s.activeAgents,
      tokensPerSec: s.tokensPerSec,
      targetTokensPerSec: s.targetTokensPerSec,
      waiting: s.waiting ?? null,
    })),
  };
}

/** G3: `GET /api/v1/fleet/balance/history` over the last 24 h, a sample per 5 min. */
function balanceHistory(sim: FleetSim, scenario: SimScenario) {
  const h = simHistory(scenario, '24h', sim.now(), sim.balanceSamples());
  return {
    from: iso(h.from),
    to: iso(h.to),
    step_seconds: h.step_seconds,
    pool: h.pool,
    samples: h.samples.map(({ t, ...s }) => ({ at: iso(t), ...s })),
    waste: [],
  };
}

/** G4: `GET /api/v1/fleet/balance/history?…&detail=executors` over the last hour. */
function executorHistory(sim: FleetSim) {
  const samples = sim.executorSamples();
  return {
    from: iso(samples[0]?.t ?? sim.now()),
    to: iso(sim.now()),
    step_seconds: 60,
    pool: 'any',
    executors: sim.machines().map(m => ({
      executor: m.name,
      ownership: m.name.startsWith('rent-') ? 'managed' : 'owned',
      cores: m.cores,
      samples: samples.map(s => {
        const row = s.rows.find(r => r.executor === m.name)!;
        return {
          at: iso(s.t),
          busy_cores: row.busy_cores,
          pressure: row.pressure,
          sessions: row.sessions,
        };
      }),
    })),
  };
}

/** G4: `GET /api/v1/fleet/executors/cpu/history` over the last hour, a step per minute. */
function cpuHistory(sim: FleetSim) {
  return { steps: sim.cpuHistory().map(({ t, ...s }) => ({ at: iso(t), ...s })) };
}

/** G7: `GET /api/v1/inbox/response-times/history` over the last 7 days, a step per hour. */
function responseTimesHistory(sim: FleetSim, scenario: SimScenario) {
  const steps = responseSteps(sim, scenario, 168).map(({ t, ...s }) => ({ at: iso(t), ...s }));
  return { from: steps[0]!.at, to: iso(sim.now()), step_seconds: 3600, target_seconds: 900, steps };
}

/**
 * G8: `GET /api/v1/operator/attention` over the last 7 days, a step per hour
 * (the local daemon only): per surface, active seconds, input characters by
 * mode, input events by action and the reading estimate by method.
 */
function attention(sim: FleetSim, scenario: SimScenario) {
  const steps = attentionSteps(sim, scenario, 168).map(({ t, surfaces }) => ({
    at: iso(t),
    surfaces,
  }));
  return { from: steps[0]!.at, to: iso(sim.now()), step_seconds: 3600, steps };
}

/** G9: `GET /api/v1/operator/policies/codified?from=&to=` over the last 7 days. */
function policies(sim: FleetSim, scenario: SimScenario) {
  const to = sim.now();
  const from = to - 7 * 86_400_000;
  return { from: iso(from), to: iso(to), ...policiesCodified(scenario, from, to) };
}

const WEEK = 7 * 86_400_000;
const COMMITS: Record<SimScenario, number> = {
  calm: 6,
  busy: 18,
  overloaded: 22,
  away: 8,
  limit: 16,
  'remedies-left': 16,
  capped: 18,
};

/** G10: `GET /api/v1/metrics/tokens/by-model?from=&to=` over the last 7 days. */
function tokensByModel(sim: FleetSim) {
  const h = sim.history();
  const mean = h.length ? h.reduce((a, s) => a + s.tokensPerSec, 0) / h.length : 0;
  return {
    from: iso(sim.now() - WEEK),
    to: iso(sim.now()),
    models: modelUsage(mean, sim.frame().tokensPerSec, WEEK / 1000),
    subscription_cost_usd: subscriptionCost(WEEK / 1000),
  };
}

/** G11: `GET /api/v1/sessions/breakdown?group_by=project,agent`, now. */
function breakdown(sim: FleetSim) {
  const st = sim.state();
  return { at: iso(sim.now()), ...sessionsBreakdown(st.working, st.waiting) };
}

/** G12: `GET /api/v1/inbox/response-times/histogram?window=7d`. */
function histogram(sim: FleetSim, scenario: SimScenario) {
  const count = responseSteps(sim, scenario, 168).reduce((a, s) => a + s.count, 0);
  return responseHistogram(count, sim.responseTimes().median_seconds ?? 300, WEEK / 1000);
}

/** G13: `GET /api/v1/operator/git-activity?from=&to=` over the last 7 days. */
function git(sim: FleetSim, scenario: SimScenario) {
  return { from: iso(sim.now() - WEEK), to: iso(sim.now()), ...gitActivity(COMMITS[scenario], 7) };
}

/** The reads a server of today answers without a body, and their status. */
export const TODAY_GAPS: Record<string, number> = {
  'GET /api/v1/metrics/tokens/history': 404,
  'GET /api/v1/fleet/balance': 404,
  'GET /api/v1/fleet/balance/history': 404,
  'GET /api/v1/fleet/balance/history?detail=executors': 404,
  'GET /api/v1/fleet/executors/cpu': 404,
  'GET /api/v1/fleet/executors/cpu/history': 404,
  'GET /api/v1/fleet/remedies?status=offered': 404,
  'GET /api/v1/inbox/response-times': 404,
  'GET /api/v1/inbox/response-times/history': 404,
  'GET /api/v1/operator/attention': 404,
  'GET /api/v1/operator/policies/codified': 404,
  'GET /api/v1/metrics/tokens/by-model': 404,
  'GET /api/v1/sessions/breakdown': 404,
  'GET /api/v1/inbox/response-times/histogram': 404,
  'GET /api/v1/operator/git-activity': 404,
};

/** Every fixture file: its path under specs/Fleet-Balance/fixtures and its body. */
export function fleetFixtures(): Map<string, unknown> {
  const out = new Map<string, unknown>();
  for (const scenario of FIXTURE_SCENARIOS) {
    const today = scenario === 'today';
    const simScenario: SimScenario = today ? 'busy' : scenario;
    const sim = createFleetSim({ scenario: simScenario, seed: FIXTURE_SEED });
    let elapsed = 0;
    for (const [point, minutes] of FIXTURE_POINTS) {
      sim.advance((minutes - elapsed) * 60_000);
      elapsed = minutes;
      const put = (name: string, body: unknown) =>
        out.set(`${scenario}/${name}.${point}.json`, rounded(body));
      put('metrics-tokens.frame', activityFrame(sim));
      put('inbox', inbox(sim));
      put('account-limits', accountLimits(sim));
      put('executors-summary', executorSummary(sim));
      if (today) continue;
      put('fleet-balance', balance(sim, simScenario));
      put('fleet-remedies', remedies(sim, simScenario));
      put('fleet-executors-cpu', executorCpu(sim));
      put('inbox-response-times', responseTimes(sim));
    }
    const put = (name: string, body: unknown) => out.set(`${scenario}/${name}.json`, rounded(body));
    if (today) {
      put('gaps', TODAY_GAPS);
      continue;
    }
    put('metrics-tokens-history', activityHistory(sim));
    put('fleet-balance-history', balanceHistory(sim, simScenario));
    put('fleet-balance-history-executors', executorHistory(sim));
    put('fleet-executors-cpu-history', cpuHistory(sim));
    put('inbox-response-times-history', responseTimesHistory(sim, simScenario));
    put('operator-attention', attention(sim, simScenario));
    put('operator-policies-codified', policies(sim, simScenario));
    put('metrics-tokens-by-model', tokensByModel(sim));
    put('sessions-breakdown', breakdown(sim));
    put('inbox-response-times-histogram', histogram(sim, simScenario));
    put('operator-git-activity', git(sim, simScenario));
  }
  return out;
}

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
import { simBalance, simHistory, simRemedies } from './fleet-sim-balance';

export const FIXTURE_SEED = 11;
export const FIXTURE_SCENARIOS = ['calm', 'busy', 'overloaded', 'away', 'today'] as const;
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
const balance = (sim: FleetSim) => simBalance(sim.state());

/** G4: `GET /api/v1/fleet/executors/cpu`. */
function executorCpu(sim: FleetSim) {
  return { at: iso(sim.now()), executors: sim.executors() };
}

/** G5: `GET /api/v1/fleet/remedies?status=offered`. */
const remedies = (sim: FleetSim) => ({ items: simRemedies(simBalance(sim.state()), sim.state()) });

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
        return { at: iso(s.t), busy_cores: row.busy_cores, sessions: row.sessions };
      }),
    })),
  };
}

/** G4: `GET /api/v1/fleet/executors/cpu/history` over the last hour, a step per minute. */
function cpuHistory(sim: FleetSim) {
  return { steps: sim.cpuHistory().map(({ t, ...s }) => ({ at: iso(t), ...s })) };
}

/** Answers per hour before the simulation ran: the scenario's pace, nobody answering at night or while away. */
function pastAnswers(scenario: SimScenario, hourStart: number): { count: number; median: number } {
  const hour = new Date(hourStart).getUTCHours();
  if (scenario === 'away' || hour < 7 || hour >= 22) return { count: 0, median: 0 };
  const base = { calm: 4, busy: 9, overloaded: 11, away: 0 }[scenario];
  const median = { calm: 180, busy: 300, overloaded: 240, away: 0 }[scenario];
  return { count: base + (hour % 3), median: median * (1 + 0.1 * (hour % 4)) };
}

/** The hour steps of the last 24 h, ending at `now`. */
function hours(now: number): number[] {
  const end = Math.floor(now / 3_600_000) * 3_600_000;
  return Array.from({ length: 24 }, (_, i) => end - (23 - i) * 3_600_000);
}

/** G7: `GET /api/v1/inbox/response-times/history` over the last 24 h, a step per hour. */
function responseTimesHistory(sim: FleetSim, scenario: SimScenario) {
  const answers = sim.answers();
  const first = sim.history()[0]?.t ?? sim.now();
  const steps = hours(sim.now()).map(at => {
    const inStep = answers
      .filter(a => a.at >= at && a.at < at + 3_600_000)
      .map(a => a.seconds)
      .sort((a, b) => a - b);
    const q = (f: number) => inStep[Math.min(inStep.length - 1, Math.floor(f * inStep.length))]!;
    if (at + 3_600_000 <= first - 3_600_000) {
      const past = pastAnswers(scenario, at);
      return {
        at: iso(at),
        count: past.count,
        median_seconds: past.count ? past.median : null,
        p90_seconds: past.count ? past.median * 3.4 : null,
        present_median_seconds: past.count ? past.median * 0.85 : null,
        by_responder: { operator: past.count, manager: past.count ? 2 : 1, auto_answer: 1 },
      };
    }
    return {
      at: iso(at),
      count: inStep.length,
      median_seconds: inStep.length ? q(0.5) : null,
      p90_seconds: inStep.length ? q(0.9) : null,
      present_median_seconds: inStep.length ? q(0.5) * 0.85 : null,
      by_responder: { operator: inStep.length, manager: inStep.length ? 2 : 0, auto_answer: 1 },
    };
  });
  return {
    from: steps[0]!.at,
    to: iso(sim.now()),
    step_seconds: 3600,
    target_seconds: 900,
    steps,
  };
}

/**
 * G8: `GET /api/v1/operator/attention` over the last 24 h, a step per hour
 * (the local daemon only): per surface, active seconds, input characters by
 * mode, input events by action and the reading estimate by method, from the
 * answers given in that hour.
 */
function attention(sim: FleetSim, scenario: SimScenario) {
  const answers = sim.answers();
  const first = sim.history()[0]?.t ?? sim.now();
  const steps = hours(sim.now()).map(at => {
    const n =
      at + 3_600_000 <= first - 3_600_000
        ? pastAnswers(scenario, at).count
        : answers.filter(a => a.at >= at && a.at < at + 3_600_000).length;
    const surface = (name: string, perAnswer: number, front_end: string) => ({
      surface: name,
      front_end,
      active_seconds: Math.min(3600, Math.round(n * perAnswer)),
      input_characters: { typed: n * (name === 'inbox' ? 140 : 20), dictated: 0, pasted: 0 },
      words_spoken: 0,
      input_events: {
        answer: name === 'inbox' ? n : 0,
        approve: name === 'review' ? Math.floor(n / 4) : 0,
        reject: 0,
        message: name === 'session' ? Math.floor(n / 3) : 0,
        review_comment: name === 'review' ? Math.floor(n / 5) : 0,
        interrupt: 0,
        dismiss: 0,
        remedy_accept: 0,
        other: 0,
      },
      read_words_estimated: { viewport: n * (name === 'review' ? 220 : 90), gaze: null },
    });
    return {
      at: iso(at),
      surfaces: n
        ? [
            surface('inbox', 70, 'webui'),
            surface('session', 45, 'webui'),
            surface('review', 60, 'webui'),
          ]
        : [],
    };
  });
  return { from: steps[0]!.at, to: iso(sim.now()), step_seconds: 3600, steps };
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
      put('fleet-balance', balance(sim));
      put('fleet-remedies', remedies(sim));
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
  }
  return out;
}
